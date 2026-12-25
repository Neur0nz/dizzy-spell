//! Result rows, and the paths they are made of.

use crate::{users, AttrSet, Flags};
use index_core::{Attrs, Hit, Labels, Snapshot};
use std::borrow::Cow;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One result row: everything a client needs to show it. Its identity across re-runs of a
/// query is `path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The name for display; lossy where the bytes are not valid Unicode.
    pub name: String,
    /// The folder the entry is in, for display.
    pub folder: PathBuf,
    /// The exact path. Act on this, never on `name`.
    pub path: PathBuf,
    pub is_dir: bool,
    /// Bytes. For a folder, the total of every file beneath it when `folder_total` says so
    /// (links not followed, a file with several names counted once a name), else zero.
    pub size: u64,
    /// Whether `size` is a folder's total: true for a folder of an index that counts them,
    /// false for a file and for a folder of the tiny profile or of a first walk's stage,
    /// which do not.
    pub folder_total: bool,
    /// Unix seconds.
    pub modified: i64,
    /// The extension, ASCII-lowercased, without the dot, for an icon per type. Empty for none.
    pub ext: String,
    /// Creation time in Unix seconds; `None` when the index does not keep it or the file
    /// system has none for this entry.
    pub created: Option<i64>,
    /// Last access time in Unix seconds, as of the last walk or change: reads are not
    /// followed. `None` when the index does not keep it.
    pub accessed: Option<i64>,
    /// The owner's user name, or the user ID where no name is known. `None` when the index
    /// does not keep it.
    pub owner: Option<String>,
    /// `Flags::HIDDEN`, `READONLY` and `SYSTEM`; `None` when the index does not keep them.
    pub flags: Option<u8>,
}

/// What a row's type is called: shown by `Row::type_label`, sorted by with `SortBy::Type`.
pub(crate) static TYPES: Labels = Labels {
    known: &[
        ("rs", "Rust"),
        ("ts", "TypeScript"),
        ("tsx", "TypeScript"),
        ("js", "JavaScript"),
        ("mjs", "JavaScript"),
        ("cjs", "JavaScript"),
        ("jsx", "JavaScript"),
        ("py", "Python"),
        ("c", "C"),
        ("h", "C"),
        ("cpp", "C++"),
        ("cc", "C++"),
        ("hpp", "C++"),
        ("go", "Go"),
        ("java", "Java"),
        ("md", "Markdown"),
        ("txt", "Text"),
        ("pdf", "PDF"),
        ("docx", "Word"),
        ("doc", "Word"),
        ("xlsx", "Excel"),
        ("xls", "Excel"),
        ("png", "PNG image"),
        ("jpg", "JPEG image"),
        ("jpeg", "JPEG image"),
        ("svg", "SVG image"),
        ("sh", "Shell script"),
    ],
    folder: "Folder",
    none: "File",
};

/// `Row::ext`, as `SortBy::Extension` sorts by it: nothing has a word of its own.
pub(crate) static EXTENSIONS: Labels = Labels {
    known: &[],
    folder: "",
    none: "",
};

/// Why `act` refused.
#[derive(Debug)]
pub enum ActError {
    /// The entry is no longer on disk.
    Gone(PathBuf),
    Io(std::io::Error),
}

impl std::fmt::Display for ActError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActError::Gone(p) => write!(f, "{} no longer exists", p.display()),
            ActError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ActError {}

/// Confirm a row's entry still exists and return the exact path to open or reveal.
pub fn act(row: &Row) -> Result<PathBuf, ActError> {
    match std::fs::symlink_metadata(&row.path) {
        Ok(_) => Ok(row.path.clone()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ActError::Gone(row.path.clone())),
        Err(e) => Err(ActError::Io(e)),
    }
}

/// `s` with its folder totals counted (`Snapshot::count_folder_sizes`): one pass over what
/// stays in RAM, about 10 ms a million entries, before the snapshot is searchable, so that
/// every folder row shows its total from the first query on. A copy shares every part.
pub(crate) fn with_folder_sizes(mut s: Arc<Snapshot>) -> Arc<Snapshot> {
    if !s.has_folder_sizes() {
        Arc::make_mut(&mut s).count_folder_sizes();
    }
    s
}

/// Buffers `row` writes a path into, kept per thread so that a row allocates only what it
/// keeps (its path, folder, name and extension).
#[derive(Default)]
struct RowScratch {
    out: Vec<u8>,
    stack: Vec<u32>,
}

thread_local! {
    static ROW_SCRATCH: std::cell::RefCell<RowScratch> = std::cell::RefCell::default();
}

pub(crate) fn row(snap: &Snapshot, hit: Hit) -> Option<Row> {
    let (e, path) = ROW_SCRATCH.with(|s| {
        // A re-entrant call (none today) would find the buffers taken: it uses its own.
        let mut taken = s.try_borrow_mut().ok();
        let mut own = RowScratch::default();
        let s = taken.as_deref_mut().unwrap_or(&mut own);
        let e = snap.write_path(hit, &mut s.out, &mut s.stack)?;
        Some((e, path_from_bytes(&s.out)))
    })?;
    let mut row = Row::new(
        path,
        &e.name,
        e.is_dir,
        e.size,
        e.modified,
        snap.attrs(),
        &e.extra,
    );
    if let Some(total) = e.folder.and_then(|f| snap.folder_size(f)) {
        row.size = total;
        row.folder_total = true;
    }
    Some(row)
}

/// Give `f` a hit's path, size and modified time, for one who goes through very many files:
/// nothing is allocated for them, where a row takes five allocations.
pub(crate) fn file<T>(
    snap: &Snapshot,
    hit: Hit,
    f: impl FnOnce(&Path, u64, i64) -> T,
) -> Option<T> {
    ROW_SCRATCH.with(|s| {
        // Taken while `f` runs: one that makes a row then uses its own.
        let mut taken = s.try_borrow_mut().ok();
        let mut own = RowScratch::default();
        let s = taken.as_deref_mut().unwrap_or(&mut own);
        let e = snap.write_path(hit, &mut s.out, &mut s.stack)?;
        #[cfg(unix)]
        let path = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&s.out);
        // As `path_from_bytes` has it.
        #[cfg(not(unix))]
        let path = &*String::from_utf8_lossy(&s.out);
        Some(f(Path::new(path), e.size, e.modified))
    })
}

impl Row {
    /// What the row's type is called: "Folder", "Rust" for `.rs`, "ZIP" for an extension with
    /// no name of its own. Rows sorted by `SortBy::Type` are in the order of these, ASCII case
    /// apart, by the extension's own bytes where it is not UTF-8.
    pub fn type_label(&self) -> Cow<'static, str> {
        match TYPES.word(self.is_dir, self.ext.as_bytes()) {
            Some(word) => word.into(),
            None => self.ext.to_ascii_uppercase().into(),
        }
    }

    /// The row of an entry named `name` at `path`; `extra` holds its optional attributes, of
    /// which the index keeps `kept`.
    pub(crate) fn new(
        path: PathBuf,
        name: &[u8],
        is_dir: bool,
        size: u64,
        modified: i64,
        kept: AttrSet,
        extra: &Attrs,
    ) -> Row {
        let ext = if is_dir {
            String::new()
        } else {
            index_core::extension_of(name)
                .map(|x| String::from_utf8_lossy(x).to_ascii_lowercase())
                .unwrap_or_default()
        };
        let time = |attr, t| (kept.contains(attr) && t != Attrs::UNKNOWN_TIME).then_some(t);
        Row {
            name: String::from_utf8_lossy(name).into_owned(),
            folder: path.parent().map(Path::to_path_buf).unwrap_or_default(),
            path,
            is_dir,
            size,
            folder_total: false,
            modified,
            ext,
            created: time(AttrSet::CREATED, extra.created),
            accessed: time(AttrSet::ACCESSED, extra.accessed),
            owner: (kept.contains(AttrSet::OWNER) && extra.owner != Attrs::UNKNOWN_OWNER)
                .then(|| users::name_of(extra.owner)),
            flags: kept
                .contains(AttrSet::FLAGS)
                .then_some(extra.flags & (Flags::HIDDEN | Flags::READONLY | Flags::SYSTEM)),
        }
    }
}

pub(crate) fn os(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes).to_os_string()
    }
    #[cfg(not(unix))]
    {
        // Names are WTF-8 on Windows; all but unpaired surrogates are UTF-8.
        OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// A path from what `Snapshot::write_path` wrote or from its `as_encoded_bytes`, in one
/// allocation: its bytes on Unix, and on Windows the same lossy UTF-8 as `os` gives each name
/// (names are WTF-8 there).
pub fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Stored components to a path: `["home", "u"]` is `/home/u`, `["C:", "Users"]` is
/// `C:\Users`.
pub fn path_of(comps: &[&[u8]]) -> PathBuf {
    let mut p = PathBuf::new();
    for (i, c) in comps.iter().enumerate() {
        if i == 0 {
            if cfg!(windows) {
                let mut first = os(c);
                first.push("\\");
                p.push(first);
            } else {
                p.push("/");
                p.push(os(c));
            }
        } else {
            p.push(os(c));
        }
    }
    p
}

/// A path to stored components, the inverse of `path_of`. A relative path is taken from the
/// current folder.
pub fn components(path: &Path) -> Vec<Vec<u8>> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    // As ingest stores roots: links resolved, Windows drive letters upper-case and the case
    // the file system keeps, no `\\?\` form. Otherwise `in:c:\users` would find nothing.
    ingest::index_components(&abs)
}
