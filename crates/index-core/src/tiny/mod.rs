//! The tiny profile: an index that lives on disk but for a few hundred kilobytes, after
//! plocate. Every query reads what it needs a 4 KiB page at a time
//! through the pager's cache; nothing grows with the index in memory but the page fences.
//!
//! The file (`Tiny::write`) holds, besides small fences:
//! - the rows in tree order, one fixed-width record each, so that a folder's subtree is one
//!   range of rows and a walk in tree order is a sequential read;
//! - the folders in depth-first order, each with its range and its path, front coded;
//! - the names in dictionary order, whole entries per page, each with its row count, its
//!   folder count and the place of its list of rows;
//! - for every gram of one to four bytes of any name's three folded forms (ASCII, case,
//!   bare), the name pages that hold it and how many rows its names stand for in each form:
//!   the candidates for a query and an upper bound on its count with one directory read;
//! - each sortable attribute's rows sorted by value, with each row's name;
//! - the rows' names again in tree order, front coded in blocks of a page (about 140 to 250
//!   rows each), with the blocks that hold each gram of one to three bytes of any name's
//!   forms: tree order with words is a read of the blocks the rarest grams leave, in order,
//!   after plocate.
//!
//! A query answers exactly as `Snapshot::query` answers for the snapshot the file was written
//! from (the tiny oracle in rows_oracle.rs). The plain path is: find the candidate name pages
//! from the grams, test each name on them, take each matching name's rows from its list, test
//! each row, sort, cut the window. The faster paths stop early in the order asked for: names
//! in dictionary order, the blocks in tree order, rows in tree order, or a sorted copy. An
//! order by label or by flags has none: it goes over every match, by the names beside their
//! lists for a label (it reads only the lists that can still enter the window) and by the
//! records for flags (50 and 100 ms for all of 1M entries, cold). A `QueryWatch` in the query is
//! told how far a long read got, and stops it.
//!
//! A range on a sorted attribute (a size or date filter) bounds a stretch of that attribute's
//! sorted copy that holds every match, and the pages a pass over it reads are known before it
//! starts. A path that stops early stops late when the names and the range rarely meet (a
//! common word and few large files: the walk read every candidate's record), so it runs with
//! that stretch's pages as its budget, and the stretch answers when the budget runs out.
//!
//! Counts of a word of at most four bytes come from the gram directory. Longer words must test
//! every candidate page; `quick_count` gives their upper bound first, for a count shown
//! progressively ("at most N", then the exact number).
//!
//! Not for hard drives: every first screen is a few dependent rounds of random reads (about
//! 200 ms on a 7200 rpm disk). The engine refuses the profile there.

mod build;
mod compare;
mod cursor;
pub(crate) mod format;
mod grams;
mod live;
mod names;
mod pack;
mod query;
mod rewrite;
mod sort;
mod space;
#[cfg(test)]
mod tests;
mod worker;

pub use live::{ChangeLog, Frozen, LiveHits, LiveRow, TinyLive, TinyView};
pub use space::{TinyChild, TinyExtSpace, TinyFolder, TinyMatched, TinySpace, TinySum, TinyTotals};

pub use build::TinyWritten;
pub(crate) use build::{build as build_tiny, Row as TinyRow, Source as TinySource};
pub use compare::TinyComparer;
pub(crate) use sort::{Entry, Sorter, Temp};

use crate::attr::{Attr, AttrSet, Attrs};
use crate::fold::SEP;
use crate::pager::{Frame, PagedFile, Pager, Reading};
use crate::rows::QueryWatch;
use crate::snapshot::Snapshot;
use crate::store::container::{open_source, Kind as FileKind, Reader};
use compare::SharedRuns;
use format::*;
use grams::{GramDir, LIST_BLOCKS};
use pack::Cols;
use std::cell::Cell;
use std::io;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};

thread_local! {
    /// The pages this thread has asked a tiny index for, a page asked for again at once
    /// counted once, and the last page asked for: what a plan has spent, for its budget.
    static READS: Cell<(u64, u64)> = const { Cell::new((0, u64::MAX)) };
}

/// The pages this thread has read so far (`READS`).
fn reads() -> u64 {
    READS.with(|c| c.get().0)
}

/// Count a read of the page at `key` (a file offset), or of `n` pages in one go for `None`.
fn count_read(key: Option<u64>, n: u64) {
    READS.with(|c| {
        let (count, last) = c.get();
        match key {
            Some(k) if k == last => {}
            Some(k) => c.set((count + n, k)),
            None => c.set((count + n, u64::MAX)),
        }
    });
}

/// The rows of a query's window, by their place in tree order, and the count if asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TinyHits {
    pub total: Option<u64>,
    pub rows: Vec<u64>,
}

/// A query's count as far as it is known without testing names one by one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TinyCount {
    Exact(u64),
    /// At most this many: the exact count takes a pass over the candidate names.
    AtMost(u64),
}

/// One entry read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TinyEntry {
    /// The names from the root down, this entry's own name last.
    pub path: Vec<Vec<u8>>,
    /// The folder it is in, by its number in this file.
    pub parent: u32,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    /// The optional attributes the index keeps; the others unknown.
    pub extra: Attrs,
}

impl TinyEntry {
    pub fn name(&self) -> &[u8] {
        self.path.last().map_or(&[], Vec::as_slice)
    }
}

/// Which way a query is answered. Every plan gives the same rows; `Auto` chooses by cost.
/// For tests.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TinyPlan {
    #[default]
    Auto,
    /// Rows from the matching names' lists.
    Lists,
    /// Rows read in order: tree order, or a sorted copy.
    Scan,
    /// Tree order from the blocks of names that hold the words' trigrams, when there are
    /// such words; else as `Auto`.
    Blocks,
    /// Every match from the stretch of a sorted copy that a range bounds, sorted, when the
    /// query has such a range and is not in an attribute's order; else as `Auto`.
    Stretch,
}

/// The tiny index of one snapshot, open for queries.
pub struct Tiny {
    file: Arc<PagedFile>,
    names_at: u64,
    /// Place and length of the lists section.
    lists: (u64, u64),
    /// `S_ROWS`.
    pub(super) row_sec: PackSec,
    folders_at: u64,
    paths_at: u64,
    /// The name pages that hold each gram.
    grams: GramDir,
    /// Where the listed times start (`S_LISTED`).
    listed_at: u64,
    copies: [Option<PackSec>; Attr::COUNT],
    /// The first value of each page of each sorted copy (`S_COPY_KEYS`).
    copy_keys: [Vec<u64>; Attr::COUNT],
    /// `S_BLOCKS`, the first row of each block, and the blocks that hold each gram.
    blocks_at: u64,
    block_fences: Vec<u32>,
    bgrams: GramDir,
    /// `S_NAME_VALS`: each row's size and modified time in the order of the name lists.
    vals: [PackSec; 2],
    name_fences: Vec<u32>,
    path_fences: Vec<u32>,
    rows: u64,
    folders: u32,
    names: u32,
    dirs: u64,
    /// Files in each of `CLASSES`.
    classes: [u64; 3],
    attrs: AttrSet,
    source: u64,
    identity: Vec<u8>,
    mark: Option<Vec<u8>>,
    layout: Layout,
    /// The block gram lists a query reads at most, in blocks (about a byte each): past this the
    /// blocks are read in order instead, and the grams are common enough that matches come
    /// soon. `LIST_BLOCKS`, but for tests, whose files have too few blocks to reach it.
    list_blocks: u64,
    /// The runs of pages the comparers of this file share, while any is alive
    /// (`Tiny::comparer`).
    shared_runs: Mutex<Weak<SharedRuns>>,
}

impl std::fmt::Debug for Tiny {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tiny")
            .field("rows", &self.rows)
            .field("folders", &self.folders)
            .field("names", &self.names)
            .finish()
    }
}

/// A section of packed pages (`pack`): where it starts, its columns and entries, and the
/// first entry of each page.
#[derive(Clone, Debug, Default)]
pub(super) struct PackSec {
    at: u64,
    cols: usize,
    n: u64,
    fences: Vec<u32>,
    /// The entries a page held as fixed-width records (format 5). A packed page holds several
    /// times as many, but each costs about as much to test as before, so the plans count a
    /// packed page as that many pages' worth (`weight`), and choose as they did.
    unit: u64,
}

impl PackSec {
    fn pages(&self) -> u64 {
        self.fences.len() as u64
    }

    /// The page that holds entry `i`.
    #[inline]
    fn page_of(&self, i: u64) -> u64 {
        (self.fences.partition_point(|&f| f as u64 <= i).max(1) - 1) as u64
    }

    /// The first entry of page `p`, or the entries for the page past the last.
    #[inline]
    fn first(&self, p: u64) -> u64 {
        self.fences.get(p as usize).map_or(self.n, |&f| f as u64)
    }

    /// The pages of entries `lo..hi` (not empty).
    fn pages_of(&self, lo: u64, hi: u64) -> (u64, u64) {
        (self.page_of(lo), self.page_of(hi - 1) + 1)
    }

    /// Entries a page counts for in a plan's costs.
    fn per_page(&self) -> u64 {
        self.unit
    }

    /// What reading page `p` counts as in a plan's costs and budgets: a page per `unit`
    /// entries it holds.
    fn weight(&self, p: u64) -> u64 {
        (self.first(p + 1) - self.first(p))
            .div_ceil(self.unit)
            .max(1)
    }

    /// Whether the fences fit `n` entries in a section of `len` bytes.
    fn sound(&self, len: u64) -> bool {
        fences_fit(&self.fences, self.n) && len >= self.pages().saturating_sub(1) * PAGE as u64
    }
}

/// Whether `fences`, the first of the entries on each page, fit `n` entries: rising from 0, all
/// below `n`, and none without entries.
fn fences_fit(fences: &[u32], n: u64) -> bool {
    fences.first().is_none_or(|&f| f == 0)
        && fences.windows(2).all(|w| w[0] < w[1])
        && fences.last().is_none_or(|&f| (f as u64) < n)
        && (n == 0) == fences.is_empty()
}

/// A row record read back.
#[derive(Clone, Copy, Debug)]
struct Rec {
    name: u32,
    parent: u32,
    size: u64,
    modified: i64,
    is_dir: bool,
    flags: u8,
    created: i64,
    accessed: i64,
    owner: u32,
}

impl Rec {
    fn stored(&self, attr: Attr) -> u64 {
        match attr {
            Attr::Size => self.size,
            Attr::Modified => crate::attr::bias(self.modified),
            Attr::Created => crate::attr::bias(self.created),
            Attr::Accessed => crate::attr::bias(self.accessed),
            Attr::Owner => self.owner as u64,
        }
    }

    fn extra(&self) -> Attrs {
        Attrs {
            created: self.created,
            accessed: self.accessed,
            owner: self.owner,
            flags: self.flags,
        }
    }
}

/// What writing a tiny file holds besides its source when no grant is given: the least build
/// grant (`Budget::build_grant`).
pub const WRITE_GRANT: usize = 64 << 20;

/// How many pages a growing read takes next: 4, 8, 16, ... up to 64.
fn grow(n: usize) -> usize {
    (n * 2).clamp(4, 64)
}

impl Tiny {
    /// Write the tiny file of `snap` as `dir/name`, replacing any file there. `source` is kept
    /// in the file (`Tiny::source`) to tell which state it was written from.
    pub fn write(snap: &Snapshot, source: u64, dir: &Path, name: &str) -> io::Result<TinyWritten> {
        Tiny::write_within(snap, source, &[], dir, name, WRITE_GRANT)
    }

    /// As `write`, holding about `grant` bytes besides the snapshot: the sorts and the gram
    /// table write runs into `dir` when they would hold more.
    /// `identity` is kept for `Tiny::identity`.
    pub fn write_within(
        snap: &Snapshot,
        source: u64,
        identity: &[u8],
        dir: &Path,
        name: &str,
        grant: usize,
    ) -> io::Result<TinyWritten> {
        build::write(snap, source, identity, Some((dir, name)), grant).map(|(w, _)| w)
    }

    /// The tiny file of `snap`, in memory: for tests and benchmarks.
    pub fn write_to_vec(snap: &Snapshot, source: u64) -> io::Result<Vec<u8>> {
        build::write(snap, source, &[], None, usize::MAX).map(|(_, v)| v.expect("in memory"))
    }

    /// Open a tiny file, reading its pages through `pager`.
    pub fn open(path: &Path, pager: &Pager) -> Result<Tiny, String> {
        let src = open_source(path.to_path_buf()).map_err(|e| e.to_string())?;
        Tiny::from_reader(Reader::open(src, FileKind::Tiny)?, pager)
    }

    /// Open a tiny file held in memory.
    pub fn from_bytes(bytes: Vec<u8>, pager: &Pager) -> Result<Tiny, String> {
        Tiny::from_reader(Reader::open(Box::new(bytes), FileKind::Tiny)?, pager)
    }

    fn from_reader(mut r: Reader, pager: &Pager) -> Result<Tiny, String> {
        let head = r.u64s(S_HEAD)?;
        if head.len() < HEAD_LEN || head[H_VERSION] != VERSION {
            return Err("a tiny file of another version".into());
        }
        let attrs = u8::try_from(head[H_ATTRS])
            .ok()
            .and_then(AttrSet::from_bits)
            .ok_or("the tiny file keeps unknown attributes")?;
        let name_fences = r.u32s(S_NAME_FENCES)?;
        let path_fences = r.u32s(S_PATH_FENCES)?;
        let block_fences = r.u32s(S_BLOCK_FENCES)?;
        let grams = GramDir::open(
            &mut r,
            [S_GRAM_DIR, S_GRAM_FENCES, S_GRAM_LISTS],
            GRAM,
            head[H_GRAMS],
            name_fences.len(),
        )?;
        let bgrams = GramDir::open(
            &mut r,
            [S_BGRAM_DIR, S_BGRAM_FENCES, S_BGRAM_LISTS],
            BGRAM,
            head[H_BGRAMS],
            block_fences.len(),
        )?;
        let identity = r.bytes(S_IDENTITY)?;
        let mark = r.bytes(S_MARK)?;
        let mut place = |id: u32, need: u64| -> Result<(u64, u64), String> {
            let (at, len) = r.place(id)?;
            if len < need {
                return Err(format!("tiny section {id} is too short"));
            }
            Ok((at, len))
        };
        let rows = head[H_ROWS];
        let folders = head[H_FOLDERS];
        let names = head[H_NAMES];
        let layout = Layout::of(attrs);
        // Every row has a name, and the folders are rows (the root aside).
        if rows > u32::MAX as u64
            || folders == 0
            || folders > rows + 1
            || names > rows
            || (rows > 0) != (names > 0)
            || head[H_DIRS] > rows
        {
            return Err("the tiny file's counts do not fit together".into());
        }
        let names_at = place(S_NAMES, name_fences.len() as u64 * PAGE as u64)?.0;
        let lists = place(S_LISTS, 0)?;
        let folder_pages = folders.div_ceil(FOLDERS_PER_PAGE as u64);
        let folders_at = place(S_FOLDERS, (folder_pages - 1) * PAGE as u64)?.0;
        let paths_at = place(S_PATHS, path_fences.len() as u64 * PAGE as u64)?.0;
        let listed_at = place(S_LISTED, folders * 4)?.0;
        let blocks_at = place(S_BLOCKS, block_fences.len() as u64 * PAGE as u64)?.0;
        let packed = |r: &mut Reader,
                      id: u32,
                      fid: u32,
                      cols: usize,
                      raw: usize|
         -> Result<PackSec, String> {
            let (at, len) = r.place(id)?;
            let s = PackSec {
                at,
                cols,
                n: rows,
                fences: r.u32s(fid)?,
                unit: (PAGE / raw) as u64,
            };
            if !s.sound(len) {
                return Err(format!("tiny section {id} does not fit its fences"));
            }
            Ok(s)
        };
        let row_sec = packed(&mut r, S_ROWS, S_ROW_FENCES, layout.cols, layout.raw_width)?;
        let vals = [
            packed(&mut r, S_NAME_VALS, S_VAL_FENCES, 1, 8)?,
            packed(&mut r, S_NAME_VALS + 1, S_VAL_FENCES + 1, 1, 8)?,
        ];
        let mut copies: [Option<PackSec>; Attr::COUNT] = Default::default();
        let mut copy_keys: [Vec<u64>; Attr::COUNT] = Default::default();
        for a in copied(attrs) {
            if head[H_COPIES] >> a.index() & 1 != 0 {
                let id = a.index() as u32;
                let s = packed(&mut r, S_COPY + id, S_COPY_FENCES + id, COPY_COLS, 16)?;
                let keys = r.u64s(S_COPY_KEYS + id)?;
                if keys.len() != s.fences.len() || !keys.is_sorted() {
                    return Err("the tiny file's copy fences do not fit together".into());
                }
                copies[a.index()] = Some(s);
                copy_keys[a.index()] = keys;
            }
        }
        if !fences_fit(&name_fences, names)
            || !fences_fit(&path_fences, folders)
            || !fences_fit(&block_fences, rows)
        {
            return Err("the tiny file's fences do not fit together".into());
        }
        let file = r.finish_paged(pager)?;
        Ok(Tiny {
            file,
            names_at,
            lists,
            row_sec,
            folders_at,
            paths_at,
            grams,
            listed_at,
            copies,
            copy_keys,
            blocks_at,
            block_fences,
            bgrams,
            vals,
            name_fences,
            path_fences,
            rows,
            folders: folders as u32,
            names: names as u32,
            dirs: head[H_DIRS],
            classes: [head[H_CLASSES], head[H_CLASSES + 1], head[H_CLASSES + 2]],
            attrs,
            source: head[H_SOURCE],
            identity,
            mark: (!mark.is_empty()).then_some(mark),
            layout,
            list_blocks: LIST_BLOCKS,
            shared_runs: Mutex::new(Weak::new()),
        })
    }

    /// The identity the file was written with (`write_within`).
    pub fn identity(&self) -> &[u8] {
        &self.identity
    }

    /// Where the client's change journal stood for the state the file holds.
    pub fn mark(&self) -> Option<&[u8]> {
        self.mark.as_deref()
    }

    /// A hash of what the file holds: tells this file from another written under the same name,
    /// unless that one holds the same.
    pub fn nonce(&self) -> u64 {
        self.file.nonce()
    }

    /// What the file was written from, as `write` was told.
    pub fn source(&self) -> u64 {
        self.source
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// Folders, the root included.
    pub fn folders(&self) -> u64 {
        self.folders as u64
    }

    pub fn attrs(&self) -> AttrSet {
        self.attrs
    }

    /// Heap bytes held besides the page cache and the comparers' runs, which charge the budget
    /// themselves: the fences, and the checksums of the file's pages.
    pub fn resident_bytes(&self) -> usize {
        let packed = std::iter::once(&self.row_sec)
            .chain(&self.vals)
            .chain(self.copies.iter().flatten());
        let fences = self.name_fences.capacity()
            + self.path_fences.capacity()
            + self.block_fences.capacity()
            + packed.map(|s| s.fences.capacity()).sum::<usize>();
        let keys = self.grams.fences.capacity()
            + self.bgrams.fences.capacity()
            + self.copy_keys.iter().map(Vec::capacity).sum::<usize>();
        fences * 4
            + keys * 8
            + self.file.resident_bytes()
            + self.identity.capacity()
            + self.mark.as_ref().map_or(0, Vec::capacity)
            + std::mem::size_of::<Tiny>()
    }

    /// Whether a page read failed its check.
    pub fn damaged(&self) -> bool {
        self.file.damaged()
    }

    // -----------------------------------------------------------------------------------------
    // Pages
    // -----------------------------------------------------------------------------------------

    fn page(&self, at: u64, p: u64) -> Arc<Frame> {
        self.page_counted(at, p, 1)
    }

    /// Page `p` of a section, counted as `n` pages read (`PackSec::weight`).
    fn page_counted(&self, at: u64, p: u64, n: u64) -> Arc<Frame> {
        let key = at + p * PAGE as u64;
        count_read(Some(key), n);
        self.file.page(key, u32::MAX)
    }

    /// Page `p` of packed section `s`, counted by its weight.
    fn packed_page(&self, s: &PackSec, p: u64) -> Arc<Frame> {
        self.page_counted(s.at, p, s.weight(p))
    }

    /// `n` pages from page `p` of packed section `s`, as `sweep`, counted by their weight.
    fn packed_sweep(&self, s: &PackSec, p: u64, n: usize) -> Vec<u8> {
        let w: u64 = (p..p + n as u64).map(|q| s.weight(q)).sum();
        count_read(None, w.saturating_sub(n as u64));
        self.sweep(s.at, p, n)
    }

    /// Read the pages `pages` of the section at `at` into the cache, those that are missing at
    /// once.
    fn fetch(&self, at: u64, pages: &[u64]) {
        if let Some(r) = self.file.prefetch_start(at, pages) {
            r.wait();
        }
    }

    /// `n` pages from page `p` of a section, read in one go and not cached: for sweeps.
    fn sweep(&self, at: u64, p: u64, n: usize) -> Vec<u8> {
        count_read(None, n as u64);
        self.file.read_bytes(at + p * PAGE as u64, n)
    }

    /// Bytes `off..off + len` of a section (place, length) that is read as a stream (lists).
    /// A stretch outside the section (a forged or broken file) reads as nothing and marks
    /// the file damaged.
    fn stream(&self, (at, sec): (u64, u64), off: u64, len: u64) -> Vec<u8> {
        if len == 0 {
            return Vec::new();
        }
        if off > sec || len > sec - off {
            self.file.mark_damaged();
            return Vec::new();
        }
        let first = off / PAGE as u64;
        let last = (off + len - 1) / PAGE as u64;
        let pages: Vec<u64> = (first..=last).collect();
        let bytes = if pages.len() > 64 {
            self.sweep(at, first, pages.len())
        } else {
            self.fetch(at, &pages);
            let mut b = Vec::with_capacity(pages.len() * PAGE);
            for &p in &pages {
                b.extend_from_slice(&self.page(at, p)[..]);
            }
            b
        };
        let s = (off - first * PAGE as u64) as usize;
        bytes[s..s + len as usize].to_vec()
    }

    // -----------------------------------------------------------------------------------------
    // Records
    // -----------------------------------------------------------------------------------------

    /// The head of page `p` of packed section `s`, whose bytes are `b`; for a page that does
    /// not hold what the fences say (a damaged file), no entries, and the file marked damaged.
    fn cols_of(&self, s: &PackSec, p: u64, b: &[u8]) -> Cols {
        let n = (s.first(p + 1) - s.first(p)) as usize;
        Cols::parse(b, s.cols, n).unwrap_or_else(|| {
            self.file.mark_damaged();
            Cols::default()
        })
    }

    /// Row `i` of a rows page `b` whose head is `c`.
    #[inline]
    fn rec_in(&self, c: &Cols, b: &[u8], i: usize) -> Rec {
        let l = &self.layout;
        let get = |k: usize| c.get(b, i, k);
        let kind = get(C_KIND);
        Rec {
            name: get(C_NAME).min(self.names.saturating_sub(1) as u64) as u32,
            parent: get(C_PARENT).min(self.folders as u64 - 1) as u32,
            size: get(C_SIZE),
            modified: crate::attr::unbias(get(C_MODIFIED)),
            is_dir: kind & 1 != 0,
            flags: (kind >> 1) as u8,
            created: l
                .created
                .map_or(Attrs::UNKNOWN_TIME, |k| crate::attr::unbias(get(k))),
            accessed: l
                .accessed
                .map_or(Attrs::UNKNOWN_TIME, |k| crate::attr::unbias(get(k))),
            owner: l.owner.map_or(Attrs::UNKNOWN_OWNER, |k| get(k) as u32),
        }
    }

    fn record(&self, r: u64) -> Rec {
        let s = &self.row_sec;
        let p = s.page_of(r);
        // A record cost a page read before the rows were packed, and costs one now.
        let page = self.page(s.at, p);
        let c = self.cols_of(s, p, &page[..]);
        self.rec_in(&c, &page[..], (r - s.first(p)) as usize)
    }

    fn rec_pages(&self, rows: &[u64]) {
        let mut pages: Vec<u64> = rows.iter().map(|&r| self.row_sec.page_of(r)).collect();
        pages.sort_unstable();
        pages.dedup();
        self.fetch(self.row_sec.at, &pages);
    }

    /// Call `f` with each row of `lo..hi` and its record, in order or backwards, until it
    /// breaks. Reads in growing runs.
    fn each_row(
        &self,
        lo: u64,
        hi: u64,
        backwards: bool,
        watch: Option<&QueryWatch>,
        mut f: impl FnMut(u64, &Rec) -> ControlFlow<()>,
    ) {
        if lo >= hi || hi > self.rows {
            return;
        }
        let s = &self.row_sec;
        let (first, end) = s.pages_of(lo, hi);
        let mut n = 1usize;
        let mut done = 0u64;
        let total = end - first;
        while done < total {
            if let Some(w) = watch {
                if w.stopped() {
                    return;
                }
                if done > 0 {
                    w.tell(done, total);
                }
            }
            let take = (n as u64).min(total - done);
            let start = if backwards {
                end - done - take
            } else {
                first + done
            };
            let bytes: Vec<u8> = if take <= 2 {
                let mut b = Vec::with_capacity(take as usize * PAGE);
                for p in start..start + take {
                    b.extend_from_slice(&self.packed_page(s, p)[..]);
                }
                b
            } else {
                self.packed_sweep(s, start, take as usize)
            };
            let mut visit_page = |k: u64| -> ControlFlow<()> {
                let p = start + k;
                let Some(b) = bytes.get(k as usize * PAGE..(k as usize + 1) * PAGE) else {
                    self.file.mark_damaged();
                    return ControlFlow::Break(());
                };
                let c = self.cols_of(s, p, b);
                let base = s.first(p);
                let (a, z) = (lo.max(base) - base, hi.min(s.first(p + 1)) - base);
                let (a, z) = (a as usize, z.max(a) as usize);
                let (a, z) = (a.min(c.n), z.min(c.n));
                if backwards {
                    for i in (a..z).rev() {
                        f(base + i as u64, &self.rec_in(&c, b, i))?;
                    }
                } else {
                    for i in a..z {
                        f(base + i as u64, &self.rec_in(&c, b, i))?;
                    }
                }
                ControlFlow::Continue(())
            };
            if backwards {
                for k in (0..take).rev() {
                    if visit_page(k).is_break() {
                        return;
                    }
                }
            } else {
                for k in 0..take {
                    if visit_page(k).is_break() {
                        return;
                    }
                }
            }
            done += take;
            n = grow(n);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Folders and paths
    // -----------------------------------------------------------------------------------------

    /// A folder's group start, subtree end, parent, name and folders in its subtree.
    fn folder(&self, f: u32) -> (u64, u64, u32, u32, u32) {
        let p = f as u64 / FOLDERS_PER_PAGE as u64;
        let key = self.folders_at + p * PAGE as u64;
        count_read(Some(key), 1);
        self.folder_in(&self.file.page(key, u32::MAX), f)
    }

    /// Folder `f`'s record, as `folder`, from `frame`, its page of the folders section.
    fn folder_in(&self, frame: &Frame, f: u32) -> (u64, u64, u32, u32, u32) {
        let o = (f as usize % FOLDERS_PER_PAGE) * FOLDER;
        let start = u64_at(frame, o).min(self.rows);
        let end = u64_at(frame, o + 8).clamp(start, self.rows);
        let size = u32_at(frame, o + 24).clamp(1, self.folders - f);
        (
            start,
            end,
            u32_at(frame, o + 16),
            u32_at(frame, o + 20),
            size,
        )
    }

    /// Whether `is` holds for folder `f` or one above it.
    fn climb_finds(&self, mut f: u32, is: impl Fn(u32) -> bool) -> bool {
        loop {
            if is(f) {
                return true;
            }
            if f == 0 {
                return false;
            }
            f = self.folder(f).2;
        }
    }

    /// The rows of folder `f`'s own children: its group, up to the next folder's.
    fn group(&self, f: u32) -> (u64, u64) {
        let start = self.folder(f).0;
        let end = if f + 1 < self.folders {
            self.folder(f + 1).0
        } else {
            self.rows
        };
        (start, end.max(start))
    }

    /// The bytes of name `id`.
    fn name_bytes(&self, id: u32) -> Vec<u8> {
        let page = self.name_page(self.page_of_name(id));
        page.names
            .iter()
            .find(|n| n.id == id)
            .map(|n| page.name(n).to_vec())
            .unwrap_or_default()
    }

    /// Folder `f`'s children, in name order: name, record, and the folder number of each
    /// child that is a folder.
    fn children(&self, f: u32) -> Vec<(Vec<u8>, Rec, Option<u32>)> {
        let (lo, hi) = self.group(f);
        let rows: Vec<u64> = (lo..hi).collect();
        self.rec_pages(&rows);
        let mut recs: Vec<Rec> = Vec::with_capacity((hi - lo) as usize);
        let s = &self.row_sec;
        let mut r = lo;
        while r < hi {
            let p = s.page_of(r);
            let page = self.page(s.at, p);
            let c = self.cols_of(s, p, &page[..]);
            let base = s.first(p);
            let end = s.first(p + 1).min(hi);
            for k in r..end {
                recs.push(self.rec_in(&c, &page[..], (k - base) as usize));
            }
            r = end;
        }
        // The names from the blocks of names in tree order, where a folder's lie side by side:
        // most folders' on one page. By name ID they lie anywhere in the dictionary.
        let mut names: Vec<Vec<u8>> = vec![Vec::new(); recs.len()];
        self.each_name_in(lo, hi, |r, name| names[(r - lo) as usize] = name.to_vec());
        // Child folders are numbered in name order, as the rows are.
        let mut folders = self.child_folders(f).peekable();
        recs.into_iter()
            .zip(names)
            .map(|(rec, name)| {
                let same = |&(_, id): &(u32, u32)| rec.is_dir && id == rec.name;
                let folder = folders.next_if(same).map(|(k, _)| k);
                (name, rec, folder)
            })
            .collect()
    }

    /// The child folders of folder `f` in name order: number and name ID.
    fn child_folders(&self, f: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        let end = f + self.folder(f).4;
        let mut k = f + 1;
        std::iter::from_fn(move || {
            let at = (k < end).then_some(k)?;
            let (_, _, _, name, size) = self.folder(at);
            k += size;
            Some((at, name))
        })
    }

    /// `f` with each row of `lo..hi` and its name, in order.
    fn each_name_in(&self, lo: u64, hi: u64, mut f: impl FnMut(u64, &[u8])) {
        if lo >= hi {
            return;
        }
        /// Pages read ahead together: far fewer than the smallest cache holds.
        const AHEAD: usize = 64;
        let fences = &self.block_fences;
        let first = fences.partition_point(|&x| x as u64 <= lo).max(1) - 1;
        let end = fences.partition_point(|&x| (x as u64) < hi);
        let pages: Vec<u64> = (first as u64..end as u64).collect();
        for pages in pages.chunks(AHEAD) {
            self.fetch(self.blocks_at, pages);
            for &b in pages {
                let page = self.page(self.blocks_at, b);
                self.each_in_block(b as u32, &page[..], &mut |r, _, name| {
                    if (lo..hi).contains(&r) {
                        f(r, name);
                    }
                });
            }
        }
    }

    /// When folder `f` was last listed by the client itself, as the file was written.
    pub(crate) fn listed(&self, f: u32) -> Option<i64> {
        let at = f as u64 * 4;
        let b = self.page(self.listed_at, at / PAGE as u64);
        let v = u32_at(&b[..], (at % PAGE as u64) as usize);
        (v != 0).then_some(v as i64)
    }

    /// The path of folder `f`, its names joined by `SEP`.
    fn folder_path(&self, mut f: u32) -> Vec<u8> {
        let mut names = Vec::new();
        let mut path = loop {
            if let Some(path) = self.saved_path(f) {
                break path;
            }
            let (_, _, parent, name, _) = self.folder(f);
            if parent >= f {
                self.file.mark_damaged();
                return Vec::new();
            }
            names.push(self.name_bytes(name));
            f = parent;
        };
        for name in names.iter().rev() {
            path.push(SEP);
            path.extend_from_slice(name);
        }
        path
    }

    /// The path of folder `f` as the file holds it; `None` for one it leaves out for its
    /// length (`LONG_PATH`).
    fn saved_path(&self, f: u32) -> Option<Vec<u8>> {
        let mut path: Vec<u8> = Vec::new();
        let Some(p) = self.path_fences.partition_point(|&x| x <= f).checked_sub(1) else {
            return Some(path);
        };
        let b = self.page(self.paths_at, p as u64);
        let n = u16::from_le_bytes([b[0], b[1]]) as u32;
        let want = f - self.path_fences[p];
        if want >= n {
            self.file.mark_damaged();
            return Some(path);
        }
        let mut at = 2;
        let mut long = false;
        for _ in 0..=want {
            let (Some(shared), Some(len)) =
                (get_varint(&b[..], &mut at), get_varint(&b[..], &mut at))
            else {
                self.file.mark_damaged();
                return Some(Vec::new());
            };
            long = len == LONG_PATH;
            let len = if long { 0 } else { len };
            if shared > path.len() as u64 || len > (PAGE - at) as u64 {
                self.file.mark_damaged();
                return Some(Vec::new());
            }
            let (shared, len) = (shared as usize, len as usize);
            path.truncate(shared);
            path.extend_from_slice(&b[at..at + len]);
            at += len;
        }
        (!long).then_some(path)
    }

    /// The folder at `components` below the root, by its number here; the root for none.
    /// Names compare exactly, as `Snapshot::folder_by_path` compares them.
    pub fn folder_by_path(&self, components: &[&[u8]]) -> Option<u32> {
        let mut f = 0u32;
        for c in components {
            let (id, found) = self.locate_name(c);
            if !found {
                return None;
            }
            let mut kids = self.child_folders(f).take_while(|k| k.1 <= id);
            f = kids.find(|k| k.1 == id)?.0;
        }
        Some(f)
    }

    // -----------------------------------------------------------------------------------------
    // Reading entries back
    // -----------------------------------------------------------------------------------------

    /// The entries at these rows, in the same order. Reads in rounds: the records, then the
    /// names and folder paths together.
    pub fn entries(&self, rows: &[u64]) -> Vec<TinyEntry> {
        let rows: Vec<u64> = rows.iter().copied().filter(|&r| r < self.rows).collect();
        self.rec_pages(&rows);
        let recs: Vec<Rec> = rows.iter().map(|&r| self.record(r)).collect();
        let mut np: Vec<u64> = recs
            .iter()
            .map(|r| self.page_of_name(r.name) as u64)
            .collect();
        np.sort_unstable();
        np.dedup();
        let mut pp: Vec<u64> = recs
            .iter()
            .filter_map(|r| {
                self.path_fences
                    .partition_point(|&x| x <= r.parent)
                    .checked_sub(1)
                    .map(|p| p as u64)
            })
            .collect();
        pp.sort_unstable();
        pp.dedup();
        let names = self.file.prefetch_start(self.names_at, &np);
        let paths = self.file.prefetch_start(self.paths_at, &pp);
        names.into_iter().chain(paths).for_each(Reading::wait);
        recs.iter()
            .map(|rec| {
                let fp = self.folder_path(rec.parent);
                let mut path: Vec<Vec<u8>> = if fp.is_empty() {
                    Vec::new()
                } else {
                    fp.split(|&b| b == SEP).map(<[u8]>::to_vec).collect()
                };
                path.push(self.name_bytes(rec.name));
                TinyEntry {
                    path,
                    parent: rec.parent,
                    is_dir: rec.is_dir,
                    size: rec.size,
                    modified: rec.modified,
                    extra: rec.extra().kept(self.attrs),
                }
            })
            .collect()
    }
}
