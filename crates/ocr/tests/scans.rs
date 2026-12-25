//! A scanned PDF read by a helper process, from its picture to the index of words.
//!
//! The tests that read need models, which are not in the repository: `DIZZY_OCR_MODELS` names a
//! folder with `eng.traineddata`.
//!
//!     DIZZY_OCR_MODELS=... cargo test -p dizzy-ocr -- --ignored

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use content::index::{Id, Index, Told, Words};
use content::pool::{Config, Pool, Unread};
use content::session::{Asked, Learned, Scanner, Session};
use content::skip::SkipList;
use content::Text;
use dizzy_ocr::Tesseract;
use dizzy_preview::pdf::Document;
use testkit::TempDir;

/// A PDF of A4 pages: each one's content, and a picture `/I` that all have, `width` pixels wide.
fn pdf(pages: &[&str], picture: &[u8], width: usize) -> Vec<u8> {
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 2 * i + 5))
        .collect();
    let stream = |dict: &str, bytes: &[u8]| {
        let head = format!("<< {dict} /Length {} >>\nstream\n", bytes.len());
        [head.as_bytes(), bytes, b"\nendstream"].concat()
    };
    let height = picture.len() / width;
    let image = format!(
        "/Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /DeviceGray \
         /BitsPerComponent 8"
    );
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>";
    let mut objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        )
        .into(),
        font.into(),
        stream(&image, picture),
    ];
    for (i, content) in pages.iter().enumerate() {
        let page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents {} 0 R /Resources \
             << /Font << /F 3 0 R >> /XObject << /I 4 0 R >> >> >>",
            2 * i + 6
        );
        objects.push(page.into());
        objects.push(stream("", content.as_bytes()));
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (i, o) in objects.iter().enumerate() {
        table.push_str(&format!("{:010} 00000 n \n", out.len()));
        out.extend([format!("{} 0 obj\n", i + 1).as_bytes(), o, b"\nendobj\n"].concat());
    }
    let (size, xref) = (objects.len() + 1, out.len());
    out.extend(table.bytes());
    out.extend(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").bytes(),
    );
    out
}

fn typed(lines: &[&str]) -> String {
    let lines: String = lines.iter().map(|l| format!("({l}) Tj T* ")).collect();
    format!("BT /F 14 Tf 24 TL 72 760 Td {lines} ET")
}

/// A page of these lines as a scanner has it, 200 dots per inch.
fn scan(lines: &[&str]) -> (Vec<u8>, usize) {
    let page = Document::from_bytes(pdf(&[&typed(lines)], &[255], 1)).unwrap();
    let drawn = page.render(0, 1654).unwrap();
    let grey = drawn.rgba.as_chunks::<4>().0.iter().map(|p| p[1]).collect();
    (grey, drawn.width as usize)
}

const WHOLE: &str = "q 595 0 0 842 0 0 cm /I Do Q";

fn config(prefix: Vec<std::ffi::OsString>) -> Config {
    let mut c = Config::new(env!("CARGO_BIN_EXE_dizzy-ocr").into());
    c.prefix = prefix;
    c.helpers = 1;
    c.alone = true;
    c
}

/// An hour old: the index waits for a newer one to settle.
fn write(path: &Path, bytes: &[u8]) -> i64 {
    std::fs::write(path, bytes).unwrap();
    let then = SystemTime::now() - Duration::from_secs(3600);
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(then).unwrap();
    then.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

#[test]
fn a_model_that_is_missing_or_damaged_is_not_opened() {
    let dir = TempDir::new();
    assert!(Tesseract::open(&dir, "eng").is_none());
    std::fs::write(dir.join("eng.traineddata"), [7; 4096]).unwrap();
    assert!(Tesseract::open(&dir, "eng").is_none());
    // Nothing is held against the files that such a helper is asked for: they are fine.
    let path = dir.join("scan.pdf");
    write(&path, &pdf(&[WHOLE], &[255], 1));
    let pool = Pool::new(config(dizzy_ocr::prefix(&dir, "eng")));
    assert!(matches!(
        pool.extract(&path),
        Err(Unread::Crashed(_) | Unread::Unavailable(_))
    ));
}

#[test]
#[ignore = "needs a model: DIZZY_OCR_MODELS"]
fn a_scanned_page_is_read_and_its_words_are_found() {
    let models = PathBuf::from(std::env::var_os("DIZZY_OCR_MODELS").expect("a folder of models"));
    // A folder whose name is not of the system's code page, as a person's may be.
    let dir = TempDir::new();
    let own = dir.join("דגמים é");
    std::fs::create_dir(&own).unwrap();
    std::fs::copy(models.join("eng.traineddata"), own.join("eng.traineddata")).unwrap();

    let (picture, width) = scan(&["The quarterly invoice was paid", "in November 2027."]);
    let text =
        typed(&["This page has its own letters, enough of them that nobody takes it for a"; 3]);
    let path = dir.join("scan.pdf");
    let bytes = pdf(&[WHOLE, &text, WHOLE], &picture, width);
    let modified = write(&path, &bytes);
    let file = Asked {
        path: &path,
        size: bytes.len() as u64,
        modified,
        server: None,
    };

    // By a helper of either kind: only one that reads scanned pages has their text.
    let pool = Pool::new(config(dizzy_ocr::prefix(&own, "eng")));
    let Text { text, scans, .. } = pool.extract(&path).unwrap();
    assert!(
        !scans && text.starts_with("The quarterly invoice was paid"),
        "{text}"
    );
    assert_eq!(
        (
            text.matches("invoice").count(),
            text.matches("own letters").count()
        ),
        (2, 3)
    );

    let index = Index::open(&dir.join("index")).unwrap();
    let session = Session::new(Pool::new(config(Vec::new())), SkipList::in_memory(), None);
    let mut words = Words::default();
    let go_on = || false;
    session.learn(&index, file, &mut words, &go_on).unwrap();
    index.flush().unwrap();
    let id = Id::of(&path, file.size, modified);
    assert!(index.files().scans(id));
    let told = |word: &str| index.find(&[word.into()], 1, &go_on).unwrap().of(id);
    assert_eq!(
        (told("letters"), told("invoice")),
        (Told::Holds, Told::Lacks)
    );

    let scanner = Scanner {
        pool,
        skips: Mutex::new(SkipList::in_memory()),
        by: 9,
    };
    let learned = session.learn_scans(&index, &scanner, file, &mut words, &go_on);
    assert_eq!(learned.unwrap(), Learned::Kept);
    index.flush().unwrap();
    index.scans_by(9);
    assert_eq!(
        (told("letters"), told("invoice")),
        (Told::Holds, Told::Scanned)
    );
    assert_eq!(
        (told("paid in 2027"), told("receipt")),
        (Told::Scanned, Told::Lacks)
    );
}
