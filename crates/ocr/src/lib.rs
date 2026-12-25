//! Reads scanned pages of PDFs, whose text is only in a picture, with Tesseract 5
//! (vendor/README.md).
//!
//! `content::pdf` finds the pages, `dizzy_preview` draws them, and Tesseract reads the drawing. It
//! is much C++, given what a stranger's file draws, and takes about a second a page: only helper
//! processes run it, as they do all reading of documents (`content::pool`), whose time and memory
//! are limited and whose end costs one file. The helpers are the app's own program again, started
//! with [`prefix`] before what `content::pool` passes ([`serve_if_asked`]).
//!
//! The models, a file for each language, are not part of the app: whoever starts the helpers says
//! where they are.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use content::{worker, PdfData};
use dizzy_preview::pdf::Document;

mod tesseract;

pub use tesseract::Tesseract;

/// The first argument that makes a process a helper that reads scanned pages.
pub const ARG: &str = "--scan-worker";

/// Counted up when the same page and models give other text than they did.
pub const VERSION: u8 = 1;

/// How large pages are drawn, in dots per inch: what Tesseract's models were made with.
const DPI: f32 = 300.0;

/// The most scanned pages read of one file, which takes minutes: past them it is a scanned book.
const PAGES: usize = 300;

/// What `content::pool::Config::prefix` is to be for helpers that read with the models `names`, as
/// "rus+eng", in the folder `models`.
pub fn prefix(models: &Path, names: &str) -> Vec<OsString> {
    vec![ARG.into(), models.into(), names.into()]
}

/// Serves as a helper and exits if this process was started as one that reads scanned pages;
/// returns otherwise. Call it first in `main`.
pub fn serve_if_asked() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().map(|a| a.as_os_str()) != Some(ARG.as_ref()) {
        return;
    }
    let (Some(models), Some(names)) = (args.get(1), args.get(2).and_then(|n| n.to_str())) else {
        std::process::exit(2);
    };
    let setup = worker::start(&args[3..]);
    // Before any file, so that a model that is damaged is not taken for a file that is.
    let Some(engine) = Tesseract::open(&PathBuf::from(models), names) else {
        std::process::exit(4);
    };
    let engine = Arc::new(Mutex::new(engine));
    let scans = |file: PdfData| -> Box<dyn FnMut(usize) -> Option<String>> {
        let engine = engine.clone();
        // Opened for the first page to read: most files that are read once more have some, but
        // one may have changed.
        let mut document = None;
        let mut left = PAGES;
        Box::new(move |page| {
            left = left.checked_sub(1)?;
            let open = || Document::from_bytes(file.clone()).ok();
            let document = document.get_or_insert_with(open).as_ref()?;
            read_page(&mut engine.lock().unwrap(), document, page)
        })
    };
    let served = worker::pipes()
        .and_then(|(input, output)| worker::serve(input, output, &setup, &|_, _| (), Some(&scans)));
    std::process::exit(served.is_err() as i32);
}

/// The text of a page, drawn and read.
pub fn read_page(engine: &mut Tesseract, document: &Document, page: usize) -> Option<String> {
    let (width, _) = document.page_size(page)?;
    let drawn = document.render(page, (width / 72.0 * DPI) as u32).ok()?;
    // Smaller than asked for where the page is big.
    let dpi = (drawn.width as f32 / width * 72.0).clamp(70.0, 2400.0) as u32;
    let grey: Vec<u8> = drawn.rgba.as_chunks().0.iter().map(grey).collect();
    let (width, height) = (drawn.width, drawn.height);
    drop(drawn);
    engine.read(&grey, width, height, dpi)
}

/// How light a pixel is, as Rec. 601 has it.
fn grey(&[r, g, b, _]: &[u8; 4]) -> u8 {
    ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8
}
