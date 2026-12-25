//! Decoders for the preview pane: the page of a PDF, a spreadsheet's grid with its cell styles,
//! the text of a document or slide deck, the listing of an archive, and a hex view of anything.
//!
//! Each decoder takes a path, reads only what its first screen needs, and returns plain data that
//! the window draws; nothing here knows about the toolkit. Files past a size cap are refused,
//! listings and grids stop at the count asked for, and reads of an archive or of an Office
//! file's parts stop after [`MAX_INFLATE`] bytes. That does not hold back a PDF or a workbook
//! made to fill memory in the decoder that reads it. The files are whatever the user has on
//! disk, so a decoder that panics on a broken file is caught and reported as [`Error::Broken`]
//! rather than taking the window down.

use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

pub mod archive;
pub mod doc;
pub mod hex;
pub mod pdf;
pub mod sheet;
mod xml;

/// What a decoder makes of a file, chosen by its extension (and for PDFs, its first bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Pdf,
    Sheet,
    Doc(doc::Format),
    Archive(archive::Format),
}

/// The decoder for a file, by its name. `None` leaves it to the text or hex view.
pub fn kind(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if let Some(f) = doc::Format::from_ext(&ext) {
        return Some(Kind::Doc(f));
    }
    if let Some(f) = archive::Format::from_name(path) {
        return Some(Kind::Archive(f));
    }
    match ext.as_str() {
        "pdf" => Some(Kind::Pdf),
        "xlsx" | "xlsm" | "xlam" | "xls" | "xla" | "xlsb" | "ods" => Some(Kind::Sheet),
        _ => None,
    }
}

/// The most of a file read into memory, for formats that need all of it (PDF, the parts of an
/// Office file). A bigger file shows the hex view instead.
pub const MAX_FILE: u64 = 256 << 20;

/// The most bytes an archive or Office part may inflate to while a preview reads it: a zip bomb
/// stops here.
pub const MAX_INFLATE: u64 = 64 << 20;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The file is bigger than [`MAX_FILE`], or a part of it that is needed past
    /// [`MAX_INFLATE`].
    TooBig,
    /// Needs a password.
    Encrypted,
    /// Not the format its name says, or damaged; the text says what failed.
    Broken(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::TooBig => f.write_str("too big to preview"),
            Error::Encrypted => f.write_str("password protected"),
            Error::Broken(why) => write!(f, "can't read this file: {why}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<zip::result::ZipError> for Error {
    fn from(e: zip::result::ZipError) -> Self {
        match e {
            zip::result::ZipError::Io(e) => Error::Io(e),
            zip::result::ZipError::UnsupportedArchive(m) if m.contains("assword") => {
                Error::Encrypted
            }
            e => Error::Broken(e.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Runs a decoder, turning a panic inside a third-party parser into [`Error::Broken`].
pub(crate) fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let why = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "decoder failed".into());
            Err(Error::Broken(why))
        }
    }
}

/// A regular file's length, refusing anything else: a FIFO or device would block the reading
/// thread for good.
pub(crate) fn file_len(path: &Path) -> Result<u64> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(Error::Broken("not a regular file".into()));
    }
    Ok(meta.len())
}

/// The whole file, if it is a regular file no bigger than [`MAX_FILE`].
pub(crate) fn read_capped(path: &Path) -> Result<Vec<u8>> {
    let len = file_len(path)?;
    if len > MAX_FILE {
        return Err(Error::TooBig);
    }
    Ok(std::fs::read(path)?)
}

/// A colour without alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// Straight-alpha RGBA pixels, row after row.
#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Image({}x{})", self.width, self.height)
    }
}

#[cfg(test)]
pub(crate) mod testfiles {
    //! Small files made at test time, so the repository holds no binary fixtures.
    use std::io::Write;
    use std::path::Path;

    /// A zip holding the given (name, contents) parts, deflated.
    pub fn zip(path: &Path, parts: &[(&str, &str)]) {
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in parts {
            if name.ends_with('/') {
                z.add_directory(*name, opts).unwrap();
            } else {
                z.start_file(*name, opts).unwrap();
                z.write_all(body.as_bytes()).unwrap();
            }
        }
        z.finish().unwrap();
    }
}
