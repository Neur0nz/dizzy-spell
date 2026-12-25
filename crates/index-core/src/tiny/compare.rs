//! Comparing the listings of a walk with what a tiny file holds.

use super::format::{u32_at, FOLDERS_PER_PAGE, PAGE};
use super::{count_read, Rec, Tiny};
use crate::attr::AttrSet;
use crate::budget::{Charge, Tag};
use crate::pager::Frame;
use crate::target::ListedChild;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Whether `listing` is what `kids` (a folder's children in the file, `Tiny::children`) holds,
/// as `Writer::sync_children` compares a listing with a folder's children: the same names,
/// and each the same kind, size (files), modified time and kept attribute values. With, for
/// each entry of `listing` that is a folder, the file's folder number of the child folder of
/// that name, whatever its time and attributes and whether or not the rest matches; none at
/// all for a listing that names a child twice.
pub(super) fn compare_kids(
    names: &[&[u8]],
    kids: &[(Rec, Option<u32>)],
    attrs: AttrSet,
    listing: &[ListedChild<'_>],
) -> (bool, Vec<Option<u32>>) {
    let mut out = vec![None; listing.len()];
    let mut order: Vec<usize> = (0..listing.len()).collect();
    order.sort_unstable_by(|&a, &b| listing[a].name.cmp(listing[b].name));
    if order
        .windows(2)
        .any(|w| listing[w[0]].name == listing[w[1]].name)
    {
        return (false, out);
    }
    let mut have: Vec<usize> = (0..kids.len()).collect();
    have.sort_unstable_by(|&a, &b| names[a].cmp(names[b]));
    let mut same = kids.len() == listing.len();
    let (mut i, mut j) = (0, 0);
    while i < order.len() && j < have.len() {
        let k = order[i];
        let ListedChild {
            name,
            is_dir,
            size,
            modified,
            extra,
        } = listing[k];
        let (rec, folder) = &kids[have[j]];
        match name.cmp(names[have[j]]) {
            std::cmp::Ordering::Less => {
                same = false;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                same = false;
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                let extra = extra.kept(attrs);
                let equal = if is_dir {
                    folder.is_some()
                        && rec.modified == modified
                        && rec.size == 0
                        && rec.extra() == extra
                } else {
                    !rec.is_dir
                        && rec.size == size
                        && rec.modified == modified
                        && rec.extra() == extra
                };
                // A folder of the same name is the file's folder, whatever its time says:
                // listing the parent again keeps it (`Writer::put_folder_with` keeps a folder's
                // ID), so its own listing can still be compared.
                if is_dir {
                    out[k] = *folder;
                }
                if !equal {
                    same = false;
                }
                i += 1;
                j += 1;
            }
        }
    }
    (same, out)
}

/// Compares listings of folders with a tiny file, for one thread of a walk
/// (`Tiny::comparer`). It keeps the name pages it decoded, a few at a time, and reuses its
/// buffers: the folders a walk lists one after another share many names, and threads that
/// allocate for every child wait on the allocator's locks.
pub struct TinyComparer<'a> {
    tiny: &'a Tiny,
    /// The pages it read, a run at a time: the last few here, more shared with the other
    /// comparers of the file. Not in the index's cache: what a catch-up compares is not what
    /// searches read, and frames it left in the cache, freed among the watcher's allocations
    /// made at the same time, kept the process's memory high after the catch-up.
    runs: Runs,
    /// The names of rows in tree order (`S_BLOCKS`), a few blocks decoded.
    blocks: Vec<Block>,
    recs: Vec<(Rec, Option<u32>)>,
    /// The names of `recs`, end to end, and where each ends.
    names: Vec<u8>,
    ends: Vec<usize>,
    /// The child folders of the folder compared: name and number.
    dirs: Vec<(u32, u32)>,
}

/// Pages a `TinyComparer` reads at once: a walk lists folders near each other in tree order,
/// and the file keeps rows, their names, folders and listed times in that order, so the
/// pages after the one asked for are the next ones asked for. One read of a run instead of
/// one per page: before, a catch-up of 4.2M entries on Windows read a 318 MiB file 4.3 GB
/// worth, a page at a time straight from the disk, and took 215 s (2026-12-13).
pub(super) const RUN: usize = 16;

/// Runs the comparers of one file share, the least recently used replaced: 8 MiB. A walk's
/// threads take folders from one stack, so they list folders near each other and want the
/// same runs; and each folder wants pages from four sections (folders, rows, names, listed
/// times), each moving on at its own pace. Kept by each comparer instead, 128 runs read a
/// 2M-entry file's 122 MiB 191 MB worth during a restart's walk, 16 read it 761 MB worth,
/// but 128 for each of 8 threads is 64 MiB.
const SHARED_RUNS: usize = 128;

/// Runs a comparer keeps for itself, the most recently used: those it needs without taking
/// the shared lock.
const OWN_RUNS: usize = 8;

/// Blocks of names a `TinyComparer` keeps decoded.
const BLOCKS: usize = 4;

/// Runs by their first byte: (last use, pages).
type RunMap = HashMap<u64, (u64, Arc<[Frame]>)>;

/// The runs of pages the comparers of one file share.
pub(super) struct SharedRuns {
    held: Mutex<HeldRuns>,
}

struct HeldRuns {
    map: RunMap,
    /// The clock of their uses.
    tick: u64,
    /// The runs, under `Scratch`.
    charge: Charge,
}

/// A `TinyComparer`'s runs of pages: its own last few, most recent first, and the shared.
struct Runs {
    own: Vec<(u64, Arc<[Frame]>)>,
    shared: Arc<SharedRuns>,
    raw: Vec<u8>,
    tick: u64,
}

/// One block of `S_BLOCKS` decoded: its number, its first row, its rows' names end to end
/// and where each ends.
struct Block {
    b: u32,
    first: u64,
    names: Vec<u8>,
    ends: Vec<usize>,
    used: u64,
}

impl TinyComparer<'_> {
    /// As `Tiny::folder`, through `run_frame`.
    fn folder(&mut self, f: u32) -> (u64, u64, u32, u32, u32) {
        let t = self.tiny;
        let key = t.folders_at + (f as u64 / FOLDERS_PER_PAGE as u64) * PAGE as u64;
        t.folder_in(run_frame(t, &mut self.runs, key), f)
    }

    /// The block of names holding row `r`, decoded, as its index in `self.blocks`.
    fn block_of(&mut self, r: u64) -> Option<usize> {
        let t = self.tiny;
        self.runs.tick += 1;
        let tick = self.runs.tick;
        if let Some(i) = self
            .blocks
            .iter()
            .position(|k| k.first <= r && r < k.first + k.ends.len() as u64)
        {
            self.blocks[i].used = tick;
            return Some(i);
        }
        let b = t
            .block_fences
            .partition_point(|&f| f as u64 <= r)
            .checked_sub(1)? as u32;
        let key = t.blocks_at + b as u64 * PAGE as u64;
        let page = run_frame(t, &mut self.runs, key);
        let i = if self.blocks.len() < BLOCKS {
            self.blocks.push(Block {
                b,
                first: 0,
                names: Vec::new(),
                ends: Vec::new(),
                used: 0,
            });
            self.blocks.len() - 1
        } else {
            (0..self.blocks.len())
                .min_by_key(|&i| self.blocks[i].used)
                .expect("blocks are held")
        };
        let k = &mut self.blocks[i];
        k.b = b;
        k.first = t.block_fences[b as usize] as u64;
        k.used = tick;
        k.names.clear();
        k.ends.clear();
        let (names, ends) = (&mut k.names, &mut k.ends);
        t.each_in_block(b, page, &mut |_, _, name| {
            names.extend_from_slice(name);
            ends.push(names.len());
        });
        (r < k.first + k.ends.len() as u64).then_some(i)
    }

    /// As `Tiny::compare_listing`.
    pub fn compare(
        &mut self,
        f: u32,
        listing: &[ListedChild<'_>],
        kept: Option<i64>,
    ) -> (bool, Vec<Option<u32>>) {
        let t = self.tiny;
        if f >= t.folders {
            return (false, vec![None; listing.len()]);
        }
        // As `Tiny::group`.
        let (lo, _, _, _, size) = self.folder(f);
        let hi = if f + 1 < t.folders {
            self.folder(f + 1).0
        } else {
            t.rows
        }
        .max(lo);
        // The child folders follow `f`, each after the whole subtree of the one before.
        self.dirs.clear();
        let mut k = f + 1;
        while k < f + size {
            let (_, _, _, name, ksize) = self.folder(k);
            self.dirs.push((name, k));
            k += ksize;
        }
        self.dirs.sort_unstable();
        self.recs.clear();
        self.names.clear();
        self.ends.clear();
        let s = &t.row_sec;
        let mut r = lo;
        while r < hi {
            let p = s.page_of(r);
            let key = s.at + p * PAGE as u64;
            let page = run_frame(t, &mut self.runs, key);
            let c = t.cols_of(s, p, page);
            let base = s.first(p);
            let end = s.first(p + 1).min(hi);
            for k in r..end {
                let rec = t.rec_in(&c, page, (k - base) as usize);
                let folder = if rec.is_dir {
                    self.dirs
                        .binary_search_by_key(&rec.name, |d| d.0)
                        .ok()
                        .map(|i| self.dirs[i].1)
                } else {
                    None
                };
                self.recs.push((rec, folder));
            }
            r = end;
        }
        // The names, from the blocks of names in tree order: the rows' own order, so a
        // folder's names are on one block or a few next to each other. (The name pages, in
        // dictionary order, put each child's name on a page of its own.)
        for r in lo..lo + self.recs.len() as u64 {
            if let Some(i) = self.block_of(r) {
                let k = &self.blocks[i];
                let j = (r - k.first) as usize;
                let from = if j == 0 { 0 } else { k.ends[j - 1] };
                self.names.extend_from_slice(&k.names[from..k.ends[j]]);
            }
            self.ends.push(self.names.len());
        }
        let mut names: Vec<&[u8]> = Vec::with_capacity(self.ends.len());
        let mut from = 0;
        for &e in &self.ends {
            names.push(&self.names[from..e]);
            from = e;
        }
        let (same, folders) = compare_kids(&names, &self.recs, t.attrs, listing);
        if !same {
            return (false, folders);
        }
        // As the live layer keeps a listed time (`TinyLive::set_listed`).
        let kept = match super::build::listed_secs(kept) {
            0 => None,
            t => Some(t as i64),
        };
        let at = f as u64 * 4;
        let key = t.listed_at + (at / PAGE as u64) * PAGE as u64;
        let v = u32_at(
            run_frame(t, &mut self.runs, key),
            (at % PAGE as u64) as usize,
        );
        ((v != 0).then_some(v as i64) == kept, folders)
    }
}

/// The page at byte `key` of `t`'s file, from `runs` (a `TinyComparer`'s) or the runs shared
/// with the file's other comparers, else read with the pages after it in its run of `RUN`
/// pages (fewer at the end of the file).
fn run_frame<'f>(t: &Tiny, runs: &'f mut Runs, key: u64) -> &'f Frame {
    // Runs start every `RUN` pages from the first data page.
    let head = t.file.head();
    let p = (key - head) / PAGE as u64;
    let start = head + (p - p % RUN as u64) * PAGE as u64;
    let at = ((key - start) / PAGE as u64) as usize;
    if let Some(i) = runs.own.iter().position(|h| h.0 == start) {
        if i > 0 {
            let h = runs.own.remove(i);
            runs.own.insert(0, h);
        }
        return &runs.own[0].1[at];
    }
    let found = {
        let mut held = runs.shared.held.lock().unwrap_or_else(|e| e.into_inner());
        held.tick += 1;
        let tick = held.tick;
        held.map.get_mut(&start).map(|h| {
            h.0 = tick;
            h.1.clone()
        })
    };
    let frames = found.unwrap_or_else(|| {
        let n = (RUN as u64).min(t.file.pages_from(start)).max(1);
        count_read(Some(key), 1);
        let mut frames = vec![[0; PAGE]; n as usize];
        t.file.run_into(start, u32::MAX, &mut runs.raw, &mut frames);
        let frames: Arc<[Frame]> = frames.into();
        let mut held = runs.shared.held.lock().unwrap_or_else(|e| e.into_inner());
        held.tick += 1;
        let tick = held.tick;
        if held.map.len() >= SHARED_RUNS && !held.map.contains_key(&start) {
            let old = held.map.iter().min_by_key(|h| (h.1).0).map(|h| *h.0);
            if let Some(old) = old {
                held.map.remove(&old);
            }
        }
        held.map.insert(start, (tick, frames.clone()));
        let bytes = held.map.len() * RUN * PAGE;
        held.charge.set(bytes as u64);
        frames
    });
    runs.own.truncate(OWN_RUNS - 1);
    runs.own.insert(0, (start, frames));
    &runs.own[0].1[at]
}

impl Tiny {
    /// Compare a fresh listing of folder `f` with what the file holds for it, as the live
    /// layer over this file compares it before any change (`Target::sync_children` with
    /// `listing`, then `Target::set_listed` with `kept`): whether both would change nothing,
    /// and for each entry of `listing` that is a folder the number of the file's folder of the
    /// same name, whatever its time (so that its own listing can be compared in turn). A walk compares as it lists, on its own threads, and leaves out what
    /// did not change (`ingest::Baseline`).
    pub fn compare_listing(
        &self,
        f: u32,
        listing: &[ListedChild<'_>],
        kept: Option<i64>,
    ) -> (bool, Vec<Option<u32>>) {
        self.comparer().compare(f, listing, kept)
    }

    /// A `TinyComparer`, for one thread to compare many listings with (`compare_listing`).
    pub fn comparer(&self) -> TinyComparer<'_> {
        let shared = {
            let mut w = self.shared_runs.lock().unwrap_or_else(|e| e.into_inner());
            w.upgrade().unwrap_or_else(|| {
                let s = Arc::new(SharedRuns {
                    held: Mutex::new(HeldRuns {
                        map: RunMap::default(),
                        tick: 0,
                        charge: self.file.pager().budget().charge(Tag::Scratch, 0),
                    }),
                });
                *w = Arc::downgrade(&s);
                s
            })
        };
        TinyComparer {
            tiny: self,
            runs: Runs {
                own: Vec::with_capacity(OWN_RUNS),
                shared,
                raw: Vec::new(),
                tick: 0,
            },
            blocks: Vec::new(),
            recs: Vec::new(),
            names: Vec::new(),
            ends: Vec::new(),
            dirs: Vec::new(),
        }
    }
}
