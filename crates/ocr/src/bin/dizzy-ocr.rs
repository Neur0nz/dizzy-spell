//! Prints the text of PDFs' pages, every one read as if it were scanned: to try models and measure.
//!
//!     dizzy-ocr MODELS NAMES FILE.pdf...      # NAMES as "rus+eng", from MODELS/rus.traineddata
//!
//! It is also the helpers that this crate's tests start.

use std::time::Instant;

use dizzy_ocr::{read_page, Tesseract};
use dizzy_preview::pdf::Document;

fn main() {
    dizzy_ocr::serve_if_asked();
    content::worker::serve_if_asked();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [models, names, files @ ..] = &args[..] else {
        eprintln!("usage: dizzy-ocr MODELS NAMES FILE.pdf...");
        std::process::exit(2);
    };
    let Some(mut engine) = Tesseract::open(models.as_ref(), names) else {
        eprintln!("cannot read the models {names} in {models}");
        std::process::exit(1);
    };
    for file in files {
        let document = match Document::open(file.as_ref()) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("{file}: {e}");
                continue;
            }
        };
        for page in 0..document.pages() {
            let began = Instant::now();
            let text = read_page(&mut engine, &document, page);
            let took = began.elapsed().as_secs_f32();
            eprintln!("{file} page {}: {took:.2} s", page + 1);
            println!("{}", text.unwrap_or_default());
        }
    }
}
