//! Search inside files (docs/design/search-inside-files.md): the text of a file, read where a
//! broken or hostile file cannot hurt the app, and kept on disk only encrypted.
//!
//! - [`extract`] reads one file's text in this process: plain text in any common encoding,
//!   HTML, Word, PowerPoint, Excel and OpenDocument files, and PDFs. Every read is bounded
//!   ([`Limits`]); a panic in a decoder comes back as [`Refusal::Broken`].
//! - [`pool::Pool`] runs [`extract`] in helper processes, so that a file that hangs a decoder,
//!   exhausts memory or crashes it costs one helper, not the app. [`skip::SkipList`] remembers
//!   such files until they change, so one bad file is not retried at every search.
//! - [`store::Store`] keeps extracted text in compressed blocks sealed with AES-256-GCM, under a
//!   key that never leaves memory.
//!
//! - [`session::Session`] puts them together for one run of the app: a `content:` search reads
//!   through it, and a text read once is kept, encrypted, until the app exits.
//!
//! Nothing here knows about the index or the query: the engine's `content:` stage asks a
//! `TextSource` for text, and the window makes one of a [`session::Session`].

use std::collections::HashMap;
use std::fmt;
use std::fs::{File, Metadata};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::LazyLock;

pub use pdf::PdfData;

mod file;
pub mod index;
pub mod office;
pub mod pdf;
pub mod plain;
pub mod pool;
mod seal;
pub mod session;
pub mod skip;
pub mod store;
mod sys;
pub mod worker;

/// How a file's text is read, chosen by its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Plain text in UTF-8, UTF-16 or the system's legacy code page.
    Text,
    /// HTML or XML read as text with the markup left out.
    Markup,
    /// Word (.docx and its template and macro forms).
    Word,
    /// PowerPoint (.pptx and its forms): slides in order, then their notes.
    Slides,
    /// Excel (.xlsx, .xlsm): shared strings and the cells' own values.
    Sheet,
    /// OpenDocument text, presentation or spreadsheet.
    OpenDocument,
    Pdf,
}

impl Kind {
    /// Whether its files are zips of XML.
    fn is_office(self) -> bool {
        use Kind::*;
        matches!(self, Word | Slides | Sheet | OpenDocument)
    }

    /// Counted up when a reader gives other text for the same file than it did, or reads files
    /// it refused: then the index reads those files again.
    pub fn version(self) -> u8 {
        match self {
            Kind::Pdf => 2,
            Kind::Slides | Kind::OpenDocument => 1,
            Kind::Word | Kind::Sheet => 2,
            Kind::Markup => 2,
            Kind::Text => 1,
        }
    }

    /// The reader for a file, by its extension. `None` means the file's text is not read:
    /// pictures, media, programs and archives, and formats not supported yet (.doc, .ppt,
    /// .xls, .rtf, .epub, e-mail).
    pub fn of(path: &Path) -> Option<Kind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Kind::of_ext(&ext)
    }

    /// [`Kind::of`] files with this extension, in lower case.
    pub fn of_ext(ext: &str) -> Option<Kind> {
        static BY_EXT: LazyLock<HashMap<&str, Kind>> = LazyLock::new(|| {
            let each = |&(kind, exts): &(Kind, &'static [&'static str])| {
                exts.iter().map(move |&e| (e, kind))
            };
            READ.iter().flat_map(each).collect()
        });
        BY_EXT.get(ext).copied()
    }
}

/// The extensions each reader takes, in lower case.
const READ: &[(Kind, &[&str])] = &[
    (Kind::Pdf, &["pdf"]),
    (Kind::Word, &["docx", "docm", "dotx", "dotm"]),
    (
        Kind::Slides,
        &["pptx", "pptm", "ppsx", "ppsm", "potx", "potm"],
    ),
    (Kind::Sheet, &["xlsx", "xlsm", "xltx", "xltm"]),
    (
        Kind::OpenDocument,
        &["odt", "ott", "odp", "otp", "ods", "ots"],
    ),
    (Kind::Markup, &["html", "htm", "xhtml", "xml", "svg"]),
    (
        Kind::Text,
        &[
            "txt",
            "text",
            "md",
            "markdown",
            "rst",
            "org",
            "csv",
            "tsv",
            "log",
            "json",
            "jsonl",
            "yaml",
            "yml",
            "toml",
            "ini",
            "cfg",
            "conf",
            "properties",
            "tex",
            "bib",
            "srt",
            "vtt",
            "sql",
            "rs",
            "py",
            "js",
            "mjs",
            "ts",
            "tsx",
            "jsx",
            "c",
            "h",
            "cc",
            "cpp",
            "hpp",
            "cs",
            "java",
            "kt",
            "go",
            "rb",
            "php",
            "swift",
            "lua",
            "pl",
            "r",
            "m",
            "sh",
            "bash",
            "ps1",
            "bat",
            "cmd",
            "css",
            "scss",
            "vue",
            "gradle",
            "cmake",
            "mk",
            "diff",
            "patch",
        ],
    ),
];

/// Every extension [`Kind::of`] has a reader for, in lower case.
pub fn extensions() -> &'static [&'static [u8]] {
    static ALL: LazyLock<Vec<&[u8]>> = LazyLock::new(|| {
        let exts = READ.iter().flat_map(|(_, exts)| exts.iter());
        exts.map(|e| e.as_bytes()).collect()
    });
    &ALL
}

/// Bounds on one file's read. A file that passes them all still runs under the pool's time
/// and memory limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The biggest file read at all, but for Office files, which are read only in part.
    pub max_file: u64,
    /// The most bytes one part of an Office file may inflate to; a zip bomb stops here.
    pub max_inflate: u64,
    /// The most text kept from one file, in bytes of UTF-8; past it the text is cut short.
    /// Text in another encoding is converted only this far (markup four times as far, for its
    /// tags), so its memory is bounded by this and not by the file's size.
    pub max_text: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // The 256 MiB file cap and 64 MiB inflate cap are the preview pane's. 16 MiB of text is
        // about 3 million words, more than any document a person reads.
        Limits {
            max_file: 256 << 20,
            max_inflate: 64 << 20,
            max_text: 16 << 20,
        }
    }
}

/// A file's text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Text {
    pub text: String,
    /// Stopped at [`Limits::max_text`] or at an Office part's inflate cap.
    pub cut: bool,
    /// It lacks the text of some pages, which are pictures (`pdf`).
    pub scans: bool,
}

/// Why a file gave no text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No reader for its extension.
    Unsupported,
    /// Bigger than [`Limits::max_file`], or an Office file whose text takes reading more than
    /// 1 GiB of it: so many bytes.
    TooBig(u64),
    /// A text file holding binary data.
    Binary,
    /// Needs a password.
    Encrypted,
    /// Not the format its name says, or damaged; the text says what failed.
    Broken(String),
    /// Could not be opened or read.
    Io(String),
    /// Could not be opened, as the server of the share it is on did not answer.
    Away(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Unsupported => f.write_str("no reader for this kind of file"),
            Refusal::TooBig(n) => write!(f, "too big to read ({} MB)", n >> 20),
            Refusal::Binary => f.write_str("not text"),
            Refusal::Encrypted => f.write_str("password protected"),
            Refusal::Broken(why) => write!(f, "can't read this file: {why}"),
            Refusal::Io(why) | Refusal::Away(why) => f.write_str(why),
        }
    }
}

impl Refusal {
    /// Why a file was not opened.
    fn to_open(e: std::io::Error) -> Refusal {
        match ingest::unanswered(&e) {
            true => Refusal::Away(e.to_string()),
            false => e.into(),
        }
    }

    /// It says nothing of the file: asked again, it may be read.
    pub fn may_pass(&self) -> bool {
        matches!(self, Refusal::Io(_) | Refusal::Away(_))
    }
}

impl std::error::Error for Refusal {}

impl From<std::io::Error> for Refusal {
    fn from(e: std::io::Error) -> Self {
        Refusal::Io(e.to_string())
    }
}

/// Reads a file's text in this process. Use [`pool::Pool`] for files the user did not vouch
/// for: a decoder that loops or exhausts memory takes its process with it.
pub fn extract(path: &Path, limits: &Limits) -> Result<Text, Refusal> {
    let kind = Kind::of(path).ok_or(Refusal::Unsupported)?;
    extract_open(kind, open(path)?, limits, &|| (), None)
}

/// What reads the pages of a PDF that are pictures: given the file, it reads one page after another
/// by their numbers. `None` for a page that it does not read.
pub type Scans<'a> = &'a (dyn Fn(PdfData) -> Box<dyn FnMut(usize) -> Option<String>> + Sync);

/// `piece` is told of each piece of the file read but the last, and before each page that `scans`
/// reads.
fn extract_open(
    kind: Kind,
    open: Open,
    limits: &Limits,
    piece: file::Pieces,
    scans: Option<Scans>,
) -> Result<Text, Refusal> {
    let len = open.meta.len();
    if kind.is_office() {
        // Whatever its size: its text is a small part of it, and only that is read.
        let read = |buf: &mut [u8], at| file::read_at(&open.file, buf, at);
        let window = file::Window::new(&read, len, file::STEP, piece);
        return extract_office(kind, window, limits);
    }
    if len > limits.max_file {
        return Err(Refusal::TooBig(len));
    }
    if let Some(scans) = scans.filter(|_| kind == Kind::Pdf) {
        let bytes = PdfData::from(file::read(&open.file, len as usize, piece)?);
        let mut read = scans(bytes.clone());
        let mut out = Sink::new(limits.max_text);
        guarded(|| {
            let mut page = |i: usize| {
                piece();
                read(i)
            };
            pdf::text(bytes, &mut page, &mut out)
        })?;
        return Ok(out.finish());
    }
    let bytes = if kind == Kind::Pdf {
        pdf::read_without_images(&open.file, len as usize, file::STEP, piece)?
    } else {
        file::read(&open.file, len as usize, piece)?
    };
    extract_bytes(kind, bytes, limits)
}

/// [`extract_open`] for an Office file.
fn extract_office(kind: Kind, mut file: file::Window, limits: &Limits) -> Result<Text, Refusal> {
    let mut out = Sink::new(limits.max_text);
    let read = guarded(|| office::text(kind, &mut file, limits, &mut out));
    // Whatever that made of it: with a part of the file missing, it saw an end or damage.
    if let Some(why) = file.refused {
        return Err(why);
    }
    read.map(|()| out.finish())
}

/// A file to read from its start.
struct Open {
    file: File,
    meta: Metadata,
    /// Its path is a link, whose own size and time say nothing of the file's.
    link: bool,
}

/// Opens a file to read, following a link. That may wait for good, for a share that is gone.
fn open(path: &Path) -> Result<Open, Refusal> {
    let (file, link) = open_any(path).map_err(Refusal::to_open)?;
    regular(file, link)
}

/// Opens what is at `path`, and says whether that is a link.
fn open_any(path: &Path) -> std::io::Result<(File, bool)> {
    #[cfg(unix)]
    return match open_with(path, libc::O_NOFOLLOW) {
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok((open_with(path, 0)?, true)),
        file => Ok((file?, false)),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        // Opened once if it is a file like most: on a share, each time costs round trips.
        let own = File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = own.metadata()?;
        match meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT {
            0 => Ok((own, false)),
            _ => Ok((File::open(path)?, meta.is_symlink())),
        }
    }
}

/// [`open`] for a file whose bytes are where its path says; `None` for one that leads
/// elsewhere, where opening it may wait: a link, and on Windows a file whose bytes are fetched
/// first.
fn open_local(path: &Path) -> Option<Result<Open, Refusal>> {
    #[cfg(unix)]
    let file = match open_with(path, libc::O_NOFOLLOW) {
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return None,
        file => file,
    };
    #[cfg(windows)]
    let file = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_symlink() || sys::is_elsewhere(&m) => return None,
        _ => File::open(path),
    };
    let file = file.map_err(Refusal::from);
    Some(file.and_then(|f| regular(f, false)))
}

#[cfg(unix)]
fn open_with(path: &Path, flags: i32) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // Opening a pipe waits for its writer otherwise, for good if none comes.
    let flags = flags | libc::O_NONBLOCK;
    File::options().read(true).custom_flags(flags).open(path)
}

fn regular(file: File, link: bool) -> Result<Open, Refusal> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Refusal::Broken("not a regular file".into()));
    }
    Ok(Open { file, meta, link })
}

/// [`extract`] for bytes already read, as the fuzz target calls it.
pub fn extract_bytes(kind: Kind, bytes: Vec<u8>, limits: &Limits) -> Result<Text, Refusal> {
    let mut out = Sink::new(limits.max_text);
    guarded(|| match kind {
        Kind::Text => plain::text(&bytes, &mut out),
        Kind::Markup => plain::markup(&bytes, &mut out),
        Kind::Word | Kind::Slides | Kind::Sheet | Kind::OpenDocument => {
            office::text(kind, std::io::Cursor::new(&bytes), limits, &mut out)
        }
        Kind::Pdf => pdf::text(bytes, &mut |_| None, &mut out),
    })?;
    Ok(out.finish())
}

/// Runs a decoder, turning a panic inside a third-party parser into [`Refusal::Broken`].
fn guarded(f: impl FnOnce() -> Result<(), Refusal>) -> Result<(), Refusal> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let why = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "decoder failed".into());
            Err(Refusal::Broken(why))
        }
    }
}

/// The text being built, cut at a byte budget on a character boundary.
pub struct Sink {
    text: String,
    max: usize,
    cut: bool,
    scans: bool,
}

impl Sink {
    fn new(max: usize) -> Self {
        Sink {
            text: String::new(),
            max,
            cut: false,
            scans: false,
        }
    }

    /// The bytes of text that still fit.
    pub fn room(&self) -> usize {
        if self.cut {
            0
        } else {
            self.max - self.text.len()
        }
    }

    /// Nothing more fits; decoders stop early when they see it.
    pub fn full(&self) -> bool {
        self.cut
    }

    pub fn push_str(&mut self, s: &str) {
        if self.cut {
            return;
        }
        let room = self.max - self.text.len();
        if s.len() <= room {
            self.text.push_str(s);
        } else {
            let mut end = room;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            self.text.push_str(&s[..end]);
            self.cut = true;
        }
    }

    pub fn push(&mut self, c: char) {
        let mut b = [0; 4];
        self.push_str(c.encode_utf8(&mut b));
    }

    /// Ends a paragraph or line: one `\n`, never two in a row, none at the start, and no
    /// spaces before it.
    pub fn line(&mut self) {
        if !self.cut {
            let kept = self.text.trim_end_matches([' ', '\t']).len();
            self.text.truncate(kept);
        }
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.push('\n');
        }
    }

    /// Separates two runs of text (cells, text nodes) that the format does not separate
    /// itself: one space unless one is there already.
    pub fn gap(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with([' ', '\n', '\t']) {
            self.push(' ');
        }
    }

    /// Marks the text cut short by a decoder's own cap.
    pub fn mark_cut(&mut self) {
        self.cut = true;
    }

    fn finish(self) -> Text {
        Text {
            text: self.text,
            cut: self.cut,
            scans: self.scans,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(Kind::of(Path::new("a/Report.DOCX")), Some(Kind::Word));
        assert_eq!(Kind::of(Path::new("deck.pptx")), Some(Kind::Slides));
        assert_eq!(Kind::of(Path::new("notes.md")), Some(Kind::Text));
        assert_eq!(Kind::of(Path::new("photo.jpg")), None);
        assert_eq!(Kind::of(Path::new("README")), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_server_that_is_gone_is_told_from_a_file_that_is() {
        let of = |code| Refusal::to_open(std::io::Error::from_raw_os_error(code));
        for gone in [
            libc::EHOSTDOWN,
            libc::EHOSTUNREACH,
            libc::EIO,
            libc::ETIMEDOUT,
        ] {
            assert!(matches!(of(gone), Refusal::Away(_)), "{gone}");
        }
        for answer in [libc::ENOENT, libc::EACCES] {
            assert!(matches!(of(answer), Refusal::Io(_)), "{answer}");
        }
    }

    #[test]
    fn sink_cuts_on_a_char_boundary() {
        let mut s = Sink::new(5);
        s.push_str("ab");
        s.push_str("שלום");
        assert!(s.full());
        let t = s.finish();
        assert_eq!(t.text, "abש");
        assert!(t.cut);
    }

    #[test]
    fn sink_lines_and_gaps_do_not_double() {
        let mut s = Sink::new(100);
        s.line();
        s.gap();
        s.push_str("a");
        s.gap();
        s.gap();
        s.push_str("b");
        s.line();
        s.line();
        s.push_str("c");
        assert_eq!(s.finish().text, "a b\nc");
    }

    #[test]
    fn a_panicking_decoder_is_broken() {
        let r = guarded(|| panic!("bad table"));
        assert_eq!(r, Err(Refusal::Broken("bad table".into())));
    }
}
