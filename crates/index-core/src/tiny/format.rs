//! The tiny file's sections and record layouts, shared by the writer and the reader.
//!
//! Every section starts on a 4 KiB page of the file (the container of `store::file`, kind
//! `Tiny`). The large sections are read through the pager a page at a time; only the head and
//! the fences are read whole at opening.

use crate::attr::{Attr, AttrSet};

pub(crate) const PAGE: usize = 4096;

/// Small values: counts, the attributes kept, the row width (u64s, see `Head`).
pub(crate) const S_HEAD: u32 = 1;
/// The first name ID of each name page (u32s).
pub(crate) const S_NAME_FENCES: u32 = 2;
/// Names in dictionary order, whole entries per page (see `NamePage`).
pub(crate) const S_NAMES: u32 = 3;
/// Each name's rows, in tree order: varints of `(row - previous) << 1 | is_dir`.
pub(crate) const S_LISTS: u32 = 4;
/// One entry per row, in tree order, packed pages (`pack`) of the columns of `Layout`.
pub(crate) const S_ROWS: u32 = 5;
/// One record per folder, in depth-first order (see `FOLDER`).
pub(crate) const S_FOLDERS: u32 = 6;
/// Each folder's path, front coded within a page: varint shared bytes, varint suffix length,
/// the suffix. A path too long for a page has `LONG_PATH` for its length and no bytes: it is
/// its parent's path and its own name, and the path after it shares nothing with it.
pub(crate) const S_PATHS: u32 = 7;
/// No suffix is this long: a page holds its count of paths too.
pub(crate) const LONG_PATH: u64 = PAGE as u64;
/// The longest path written out: a page less its count, and the entry's two lengths.
pub(crate) const PATH_MAX: usize = PAGE - 5;
/// The first folder number of each path page (u32s).
pub(crate) const S_PATH_FENCES: u32 = 8;
/// The gram directory: fixed entries sorted by key (see `GRAM`).
pub(crate) const S_GRAM_DIR: u32 = 9;
/// The first key of each gram directory page (u64s).
pub(crate) const S_GRAM_FENCES: u32 = 10;
/// Each gram's name pages: varints of page-number deltas.
pub(crate) const S_GRAM_LISTS: u32 = 11;
/// Rows sorted by an attribute: `S_COPY + attr.index()`, packed pages (`pack`) of three
/// columns: the stored value, the row, the name with `COPY_DIR` set for a folder.
pub(crate) const S_COPY: u32 = 20;
/// The size, then the modified time, of every row in the order of the name lists (names in
/// order, each name's rows in tree order), as stored (`build::stored`), u64 each: a name's
/// values without a record page per row. `S_NAME_VALS + k` for `NAME_VALS[k]`, packed pages
/// (`pack`) of one column.
pub(crate) const S_NAME_VALS: u32 = 30;
pub(crate) const NAME_VALS: [Attr; 2] = [Attr::Size, Attr::Modified];
/// When each folder was last listed by the client itself (`Snapshot::listed`), in
/// depth-first order, u32 seconds each, 0 for none (as `Snapshot` keeps them).
pub(crate) const S_LISTED: u32 = 32;
/// The identity of the index the file was written for (the client's own bytes, as a store's
/// identity), so that a start can tell whether the file is its own.
pub(crate) const S_IDENTITY: u32 = 33;
/// Where the client's change journal stood when the state the file holds was reached
/// (`Snapshot::mark`); empty for none.
pub(crate) const S_MARK: u32 = 34;
/// The names of the rows in tree order, a block per page: a count u16, then each row's entry,
/// front coded against the row before it in the block: varint shared bytes, varint
/// `suffix length << 1 | is_dir`, the suffix. A block's rows follow on from the one before's.
pub(crate) const S_BLOCKS: u32 = 35;
/// The first row of each block (u32s).
pub(crate) const S_BLOCK_FENCES: u32 = 36;
/// The block gram directory: fixed entries sorted by key (see `BGRAM`). A block holds a gram
/// of one to three bytes when a name on it does in any of its three forms.
pub(crate) const S_BGRAM_DIR: u32 = 37;
/// The first key of each block gram directory page (u64s).
pub(crate) const S_BGRAM_FENCES: u32 = 38;
/// Each block gram's blocks: varints of block-number deltas.
pub(crate) const S_BGRAM_LISTS: u32 = 39;
/// The first entry of each page of the packed sections (u32s): `S_ROWS`, then the two
/// `S_NAME_VALS`, then each `S_COPY` by `attr.index()`.
pub(crate) const S_ROW_FENCES: u32 = 40;
pub(crate) const S_VAL_FENCES: u32 = 41;
pub(crate) const S_COPY_FENCES: u32 = 43;
/// The first value of each page of a sorted copy (u64s), `S_COPY_KEYS + attr.index()`: a
/// range's place in the copy is a search of these and one page.
pub(crate) const S_COPY_KEYS: u32 = 48;
/// A block's head: its row count u16.
pub(crate) const BLOCK_HEAD: usize = 2;
/// A block gram directory entry: key u64, list offset u64, list bytes u32, blocks u32.
pub(crate) const BGRAM: usize = 24;
/// A name page's head: list offset u64, names u16, rows before the page's first name u64.
pub(crate) const NAME_HEAD: usize = 18;

/// Raised whenever the meaning of a byte of the tiny file changes. A file of another version
/// is written again from the index.
pub(crate) const VERSION: u64 = 7;

/// The head's values, in order.
pub(crate) const HEAD_LEN: usize = 13;
pub(crate) const H_VERSION: usize = 0;
pub(crate) const H_ROWS: usize = 1;
pub(crate) const H_FOLDERS: usize = 2;
pub(crate) const H_NAMES: usize = 3;
pub(crate) const H_DIRS: usize = 4;
pub(crate) const H_ATTRS: usize = 5;
pub(crate) const H_GRAMS: usize = 6;
/// A hash of what the file was written from (the store's identity and version), so that a
/// stale file is told from a fresh one without reading it.
pub(crate) const H_SOURCE: usize = 7;
/// Sorted copies present: one bit per `Attr::index()`.
pub(crate) const H_COPIES: usize = 8;
/// Files in each of `CLASSES`, over the whole index (three values).
pub(crate) const H_CLASSES: usize = 9;
/// Entries of the block gram directory.
pub(crate) const H_BGRAMS: usize = 12;

/// A folder record: group start u64, subtree end u64, parent u32, name u32, folders in its
/// subtree (itself included) u32, zero u32.
pub(crate) const FOLDER: usize = 32;
pub(crate) const FOLDERS_PER_PAGE: usize = PAGE / FOLDER;
/// A gram directory entry: key u64, list offset u64, list bytes u32, pages u32, then the rows
/// whose names hold the gram in each of the three forms (ASCII, case, bare), u64 each, then
/// for the bare form (the default fold) the type tabs: folders, and files in each of
/// `CLASSES`, u64 each.
pub(crate) const GRAM: usize = 80;
/// A sorted copy's columns.
pub(crate) const COPY_COLS: usize = 3;
pub(crate) const COPY_DIR: u32 = 1 << 31;

/// The columns of a row in `S_ROWS`: name, parent, size, modified (stored, `attr::bias`),
/// is_dir in the low bit with the flags above it, then the optional attributes the index
/// keeps: created and accessed (stored), owner.
pub(crate) const C_NAME: usize = 0;
pub(crate) const C_PARENT: usize = 1;
pub(crate) const C_SIZE: usize = 2;
pub(crate) const C_MODIFIED: usize = 3;
pub(crate) const C_KIND: usize = 4;

/// Which columns a row has.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    pub(crate) cols: usize,
    /// The bytes a row took as a fixed-width record (format 5): what a plan's costs count a
    /// row as (`PackSec::unit`).
    pub(crate) raw_width: usize,
    pub(crate) created: Option<usize>,
    pub(crate) accessed: Option<usize>,
    pub(crate) owner: Option<usize>,
}

impl Layout {
    pub(crate) fn of(attrs: AttrSet) -> Layout {
        let mut w = C_KIND + 1;
        let mut take = |on: bool| {
            on.then(|| {
                w += 1;
                w - 1
            })
        };
        let created = take(attrs.contains(AttrSet::CREATED));
        let accessed = take(attrs.contains(AttrSet::ACCESSED));
        let owner = take(attrs.contains(AttrSet::OWNER));
        Layout {
            cols: w,
            raw_width: 26
                + 8 * created.is_some() as usize
                + 8 * accessed.is_some() as usize
                + 4 * owner.is_some() as usize,
            created,
            accessed,
            owner,
        }
    }
}

/// The attributes that get a sorted copy: size and modified always, the optional ones kept.
pub(crate) fn copied(attrs: AttrSet) -> impl Iterator<Item = Attr> {
    Attr::ALL
        .into_iter()
        .filter(move |a| attrs.contains(a.needs()))
}

/// A gram of one to four bytes as a key: its length above its bytes, big-endian.
#[inline]
pub(crate) fn gram_key(g: &[u8]) -> u64 {
    debug_assert!((1..=4).contains(&g.len()));
    let mut v = 0u64;
    for &b in g {
        v = v << 8 | b as u64;
    }
    (g.len() as u64) << 32 | v
}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A varint at `*at` of `b`, or `None` past the end or for one longer than ten bytes (a
/// damaged page).
#[inline]
pub(crate) fn get_varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let x = *b.get(*at)?;
        *at += 1;
        if shift >= 64 {
            return None;
        }
        v |= ((x & 0x7f) as u64) << shift;
        if x < 0x80 {
            return Some(v);
        }
        shift += 7;
    }
}

#[inline]
pub(crate) fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

#[inline]
pub(crate) fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}
