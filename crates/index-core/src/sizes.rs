//! Folder sizes: for every folder, the total size of every file beneath it, kept by folder ID.
//!
//! The index already holds each file's size, so a folder's total needs no walk of the disk: one
//! pass over the living rows adds each file's size to its parent, and one pass over the
//! folders in reverse tree order (every folder after everything beneath it) adds each folder's
//! total to its parent's. That is `count`: on one core, 9 ms at 1M entries, 99 ms at 10M and
//! 263 ms at 20M (142 ms at 10M in the packed profile), measured with `perf sizes` on the
//! `root.src` corpus. It reads only what stays in RAM under every memory profile: the size and
//! flag columns and the folder tables, never the row side a RAM limit moves to disk.
//!
//! When: a snapshot is counted once, when a writer starts from it (`Writer::new`) or when the
//! engine shows one without a writer (a read-only index), before it is searchable, off the
//! interface thread. From there the writer keeps the totals itself, change by change: a file
//! added, removed or resized adds the difference to its parent and every folder above it; a
//! folder removed takes its total from the folders above it; a folder moved takes its total
//! from its old ancestors and gives it to the new ones. That costs a walk up the parents (a
//! dozen folders) a change, so a publish never recounts. Merges and dictionary rewrites keep
//! every folder's ID and every file, so they keep the totals as they are. A snapshot made
//! without a writer (the stages of a first walk, a saved index just read) has none: the stages
//! are a partial walk whose totals would be wrong, and a saved index is counted when its
//! writer starts, which is faster than saving them would make opening.
//!
//! Memory: 4 bytes a folder ID, plus 6 for each folder of 4 GiB or more. Totals are cut into
//! chunks of 1,024 IDs; a chunk keeps the low 32 bits of each total, and a short sorted list of
//! the high 32 bits of the totals that need them (a few folders near the top of a tree). A
//! copy shares every chunk and a change copies the chunks it touches (the IDs on one path up),
//! as the folder directory does; a chunk with nothing but 0 in it takes none. Folders are a
//! tenth to a seventh of the entries, so this is about 0.6 bytes an entry: 5.7 MB at 10M entries (1.4M folders), 1.9% of the index (2.6% in
//! the packed profile), 11.4 MB at 20M. That is kept under every RAM limit. The
//! tiny profile keeps no folder table in RAM and has no writer, so its lists have no folder
//! sizes: folders show none, sort by their own size (0) and are filtered by it. What asks for
//! totals there (the disk space window) has them counted once, in a pass over its file
//! (`Tiny::folder_totals`).
//!
//! Queries: sorted by size, a folder sorts by its total (`query`, through `Snapshot::query`),
//! so the biggest folders come first as the window shows them. Filters do not: `size:` still
//! tests a folder's own row, whose size is 0, so a size range leaves folders out unless it
//! holds 0, as before. Filtering by totals would have to reach every path that counts rows
//! without listing them (block headers, the type-tab totals, `RowTest`), each of which
//! reads only the size column; it is left for later. Counts are never changed by the order,
//! so every count stays exact.
//!
//! What a total counts: the files the index holds beneath the folder, at every depth, each
//! with the size it was listed with. A link (a symbolic link, or a junction on Windows) is
//! never followed, so it counts as the file it is, the length of its target's path, and never
//! as what it points to. A file with several hard links is counted once for every name the
//! index holds, as listing the folders would count it. A folder the walk could not read holds
//! nothing in the index, so it counts as empty and its total is short by what it holds; the
//! index does not know which folders those are. The engine does, and marks the folders above
//! them as holding at least their total (`engine::Space`).

use crate::base::FLAG_DIR;
use crate::error::QueryError;
use crate::rows::{Kind, Order, RowHits, RowOptions, RowQuery, SortKey};
use crate::tree::{FolderId, NONE};
use crate::view::{Hit, RowRef, View};
use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

/// Folder IDs per chunk.
const CHUNK: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chunk {
    /// The low 32 bits of each total.
    low: [u32; CHUNK],
    /// The high 32 bits of the totals of 4 GiB or more, by place in the chunk, ascending.
    high: Vec<(u16, u32)>,
}

impl Chunk {
    fn empty() -> Chunk {
        Chunk {
            low: [0; CHUNK],
            high: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.high.is_empty() && self.low.iter().all(|&v| v == 0)
    }

    #[inline]
    fn get(&self, k: usize) -> u64 {
        let low = self.low[k] as u64;
        if self.high.is_empty() {
            return low;
        }
        match self.high.binary_search_by_key(&(k as u16), |h| h.0) {
            Ok(i) => (self.high[i].1 as u64) << 32 | low,
            Err(_) => low,
        }
    }

    fn set(&mut self, k: usize, v: u64) {
        self.low[k] = v as u32;
        let hi = (v >> 32) as u32;
        match self.high.binary_search_by_key(&(k as u16), |h| h.0) {
            Ok(i) if hi == 0 => {
                self.high.remove(i);
            }
            Ok(i) => self.high[i].1 = hi,
            Err(i) if hi != 0 => self.high.insert(i, (k as u16, hi)),
            Err(_) => {}
        }
    }
}

/// Folder ID -> the total size of the files beneath the folder; 0 for an ID with no folder.
#[derive(Clone, Debug, Default)]
pub(crate) struct FolderSizes {
    /// `None` for a chunk whose totals are all 0.
    chunks: Vec<Option<Arc<Chunk>>>,
}

/// Two are equal when every total is.
impl PartialEq for FolderSizes {
    fn eq(&self, other: &FolderSizes) -> bool {
        let n = self.chunks.len().max(other.chunks.len());
        let ids = 0..(n * CHUNK) as FolderId;
        ids.into_iter().all(|f| self.get(f) == other.get(f))
    }
}

impl Eq for FolderSizes {}

impl FolderSizes {
    /// From totals by folder ID. The chunks whose totals are all 0 take no memory: most of
    /// them, for the totals of what a search matched (`space::matched`).
    pub(crate) fn from_totals(totals: &[u64]) -> FolderSizes {
        let chunks = totals
            .chunks(CHUNK)
            .map(|part| {
                if part.iter().all(|&v| v == 0) {
                    return None;
                }
                let mut c = Chunk::empty();
                for (k, &v) in part.iter().enumerate() {
                    c.low[k] = v as u32;
                    if v >> 32 != 0 {
                        c.high.push((k as u16, (v >> 32) as u32));
                    }
                }
                Some(Arc::new(c))
            })
            .collect();
        FolderSizes { chunks }
    }

    /// The total of `folder`; 0 for an ID past the ones counted.
    #[inline]
    pub(crate) fn get(&self, folder: FolderId) -> u64 {
        let i = folder as usize;
        let c = self.chunks.get(i / CHUNK).and_then(Option::as_ref);
        c.map_or(0, |c| c.get(i % CHUNK))
    }

    /// Let go of the chunks whose totals are all 0 by now: those of folders that went, whose IDs
    /// are never given again.
    pub(crate) fn drop_empty(&mut self) {
        for at in &mut self.chunks {
            if at.as_ref().is_some_and(|c| c.is_empty()) {
                *at = None;
            }
        }
    }

    pub(crate) fn set(&mut self, folder: FolderId, v: u64) {
        let i = folder as usize;
        if v == 0 && self.get(folder) == 0 {
            return;
        }
        if self.chunks.len() <= i / CHUNK {
            self.chunks.resize(i / CHUNK + 1, None);
        }
        let c = self.chunks[i / CHUNK].get_or_insert_with(|| Arc::new(Chunk::empty()));
        Arc::make_mut(c).set(i % CHUNK, v);
    }

    /// Add `delta` to `folder` and to every folder above it, following `parent_of` up to the
    /// root. Totals are kept modulo 2^64, so a removal is the addition of the size's
    /// `wrapping_neg` and every order of changes gives what a recount gives. (A real file
    /// system holds far less than 2^64 bytes; only tests reach past it.)
    pub(crate) fn add_up(
        &mut self,
        mut folder: FolderId,
        delta: u64,
        parent_of: impl Fn(FolderId) -> Option<FolderId>,
    ) {
        if delta == 0 {
            return;
        }
        loop {
            self.set(folder, self.get(folder).wrapping_add(delta));
            match parent_of(folder) {
                Some(p) if p != NONE => folder = p,
                _ => return,
            }
        }
    }

    /// Heap bytes, counting shared chunks in full.
    pub(crate) fn bytes(&self) -> usize {
        self.chunks.capacity() * std::mem::size_of::<Option<Arc<Chunk>>>()
            + self
                .chunks
                .iter()
                .flatten()
                .map(|c| {
                    std::mem::size_of::<Chunk>()
                        + 2 * std::mem::size_of::<usize>()
                        + c.high.capacity() * std::mem::size_of::<(u16, u32)>()
                })
                .sum::<usize>()
    }
}

/// Count every folder's total from the living rows of `view`: each file's size added to its
/// parent, then each folder's total to its parent's, deepest first (reverse tree order).
pub(crate) fn count(view: &View<'_>) -> FolderSizes {
    let dir = &view.tree.dir;
    let mut totals = vec![0u64; dir.ids() as usize];
    let mut add = |folder: FolderId, size: u64| {
        if let Some(t) = totals.get_mut(folder as usize) {
            *t = t.wrapping_add(size);
        }
    };
    // 1. Each living file's size to its parent: the base rows block by block, a block whose
    // sizes are all 0 (folders, empty files) passed over by its header.
    let mut vals: Vec<u64> = Vec::new();
    for (s, seg) in view.base.segments.iter().enumerate() {
        let dead = view.dead(s as u32);
        let rows = seg.rows() as usize;
        let br = seg.size.block_rows();
        // The local folder of the row last read, and where its rows end.
        let mut k = 0usize;
        let mut end = 0usize;
        for b in 0..rows.div_ceil(br) {
            if seg.size.block_range(b).1 == 0 {
                continue;
            }
            seg.size.decode_block(b, &mut vals);
            let first = b * br;
            for (j, &v) in vals.iter().enumerate() {
                let r = first + j;
                if v == 0
                    || seg.flags.get(r) & FLAG_DIR != 0
                    || dead.is_some_and(|d| d.get(r as u32))
                {
                    continue;
                }
                if r >= end {
                    k = seg.folder_of_row(r as u32);
                    end = seg.first_row.get(k + 1) as usize;
                }
                add(seg.folder_ids.get(k), v);
            }
        }
    }
    let layout = view.layout();
    for (run, dead) in view.runs {
        for i in 0..run.len() {
            let size = run.size[i as usize];
            if size == 0 || run.is_dir(i) || dead.get(i) {
                continue;
            }
            add(layout.id_at(run.parent[i as usize]), size);
        }
    }
    // 2. Each folder's total to its parent's, every folder after all of those beneath it.
    for &f in in_tree_order(view).iter().rev() {
        let parent = dir.get(f).map_or(NONE, |e| e.parent);
        if parent != NONE {
            let t = totals[f as usize];
            totals[parent as usize] = totals[parent as usize].wrapping_add(t);
        }
    }
    FolderSizes::from_totals(&totals)
}

/// Every living folder in tree order: each before everything beneath it.
pub(crate) fn in_tree_order(view: &View<'_>) -> Vec<FolderId> {
    let layout = view.layout();
    let mut order: Vec<FolderId> = Vec::with_capacity(view.tree.order.folders() as usize);
    for piece in view.tree.order.iter() {
        for k in 0..piece.len as u64 {
            order.push(layout.id_at(piece.pos + k));
        }
    }
    order
}

/// The totals another way, for validation: each living folder's files read through its
/// living rows, and each folder's sum added to it and to every folder above it by following
/// parents. `(folder, total)` for every living folder.
pub(crate) fn recount(view: &View<'_>) -> Vec<(FolderId, u64)> {
    let dir = &view.tree.dir;
    let mut totals = vec![0u64; dir.ids() as usize];
    let mut rows = Vec::new();
    for id in 0..dir.ids() {
        if dir.get(id).is_none() {
            continue;
        }
        view.living_rows_into(id, &mut rows);
        let own: u64 = rows
            .iter()
            .map(|&(_, r)| view.row(r).1)
            .filter(|f| !f.is_dir)
            .fold(0u64, |a, f| a.wrapping_add(f.size));
        let mut f = id;
        loop {
            totals[f as usize] = totals[f as usize].wrapping_add(own);
            match dir.get(f) {
                Some(e) if e.parent != NONE => f = e.parent,
                _ => break,
            }
        }
    }
    (0..dir.ids())
        .filter(|&id| dir.get(id).is_some())
        .map(|id| (id, totals[id as usize]))
        .collect()
}

/// A query sorted by size, with every folder sorted by its total instead of its own row's
/// size: `Snapshot::query` with folder totals counted. Filters, counts and every other order
/// are the plain query's; only where folders fall in a size order changes.
///
/// Totals change with every file beneath a folder, so they are not in the segments' size
/// columns, whose block headers let a size sort pass over most of the index. Instead the query
/// runs twice: once for its files, sorted by size and cut to the window's end as before, and
/// once for its folders, all of them, each keyed by its total read by ID as the walk (or the
/// lists) finds it (`rows::run_ranked`), the best window's worth kept in a heap; then the two
/// lists are merged, ties in tree order as always. No list of every matching folder is kept:
/// sorting 20M entries by size matches 6.7M folders, and that list peaked at 68 MB (before
/// it, a list of their totals, 107 MB more) for a window of 30; now the query's peak is about
/// 1 MB. The folders need no order as they arrive, so their walk may be split across threads:
/// the first screen of the empty query sorted by size at 20M took 106 ms against 328 ms with
/// the list (`paged_bench`, 4 cores). A folder whose total cannot enter the heap is counted
/// before its place is built (`Exec::may_enter`), so on one core the two cost the same.
pub(crate) fn query(
    view: &View<'_>,
    sizes: &FolderSizes,
    q: &RowQuery<'_>,
    opt: &RowOptions,
) -> Result<RowHits, QueryError> {
    debug_assert!(matches!(
        q.order.key,
        SortKey::Attr(crate::attr::Attr::Size)
    ));
    let want = q.offset.saturating_add(q.limit);
    let descending = q.order.descending;
    // The size order, ties left to tree order.
    let by_size = |a: u64, b: u64| if descending { b.cmp(&a) } else { a.cmp(&b) };
    let total_of = |h: Hit| sizes.get(folder_of(view, h));

    // The best `want` folders by total, in order, ties in tree order.
    let mut fq = *q;
    fq.kind = Kind::Folders;
    fq.order = Order {
        key: SortKey::Tree,
        descending: false,
    };
    fq.offset = 0;
    fq.limit = want;
    let rank = |h: Hit| {
        let t = total_of(h);
        if descending {
            u64::MAX - t
        } else {
            t
        }
    };
    let folders = crate::rows::run_ranked(view, &fq, opt, &rank)?;
    let (files, file_total) = if q.kind == Kind::Any {
        let mut f = *q;
        f.kind = Kind::Files;
        f.offset = 0;
        f.limit = want;
        let h = crate::rows::run(view, &f, opt)?;
        (h.rows, h.total)
    } else {
        (Vec::new(), Some(0))
    };
    let total = match (folders.total, file_total) {
        (Some(a), Some(b)) => Some(a + b),
        _ => None,
    };
    Ok(RowHits {
        total: if q.want_total { total } else { None },
        rows: merge(
            view,
            &files,
            &folders.rows,
            total_of,
            by_size,
            q.offset..want,
        ),
    })
}

/// The rows `window` of `files` and `folders` merged, each already in size order: a file and a
/// folder of the same size in tree order. Where the merge stands at the window's start is found
/// by bisection, so that a window deep in the list reads a few dozen rows before its own.
fn merge(
    view: &View<'_>,
    files: &[Hit],
    folders: &[Hit],
    total_of: impl Fn(Hit) -> u64,
    by_size: impl Fn(u64, u64) -> Ordering,
    window: Range<usize>,
) -> Vec<Hit> {
    let tree_key = |h: Hit| {
        let r = h.row();
        let parent = view.parent_of_row(r);
        let place = view.layout().place(parent).unwrap_or(u64::MAX);
        (place, view.rank(view.row(r).0))
    };
    let file = |&f: &Hit| (view.size_of(f.row()), f);
    let folder = |&d: &Hit| (total_of(d), d);
    let file_first = |(size, f): (u64, Hit), (total, d): (u64, Hit)| {
        by_size(size, total)
            .then_with(|| tree_key(f).cmp(&tree_key(d)))
            .is_lt()
    };
    let end = window.end.min(files.len() + folders.len());
    let start = window.start.min(end);
    // The rows before the window are `i` files and `start - i` folders, for the least `i` whose
    // file comes after the last of those folders.
    let (mut i, mut hi) = (start.saturating_sub(folders.len()), start.min(files.len()));
    while i < hi {
        let mid = i + (hi - i) / 2;
        if file_first(file(&files[mid]), folder(&folders[start - mid - 1])) {
            i = mid + 1;
        } else {
            hi = mid;
        }
    }
    let mut files = files[i..].iter().map(file).peekable();
    let mut folders = folders[start - i..].iter().map(folder).peekable();
    (start..end)
        .filter_map(|_| match (files.peek(), folders.peek()) {
            (Some(&f), Some(&d)) if !file_first(f, d) => folders.next(),
            (Some(_), _) => files.next(),
            _ => folders.next(),
        })
        .map(|(_, h)| h)
        .collect()
}

/// The folder a folder row stands for.
fn folder_of(view: &View<'_>, h: Hit) -> FolderId {
    match h.row() {
        RowRef::Base(s, i) => view.base.segments[s as usize]
            .dir_id_at(i)
            .expect("a folder row"),
        RowRef::Run(k, i) => view.runs[k as usize].0.folder[i as usize],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_past_4_gib_keep_their_high_bits() {
        let mut s = FolderSizes::default();
        assert_eq!(s.get(5000), 0);
        s.set(5000, 7 << 32 | 9);
        s.set(5001, 3);
        s.set(5002, u64::MAX);
        assert_eq!(s.get(5000), 7 << 32 | 9);
        assert_eq!(s.get(5001), 3);
        assert_eq!(s.get(5002), u64::MAX);
        s.set(5000, 12);
        assert_eq!(s.get(5000), 12);
        assert_eq!(s.chunks[5000 / CHUNK].as_ref().unwrap().high.len(), 1);
        let copy = s.clone();
        s.set(1, 1);
        assert_eq!(copy.get(1), 0);
        assert!(Arc::ptr_eq(
            copy.chunks[4].as_ref().unwrap(),
            s.chunks[4].as_ref().unwrap()
        ));
        assert_eq!(FolderSizes::from_totals(&[0, 1 << 40, 2]).get(1), 1 << 40);
    }

    #[test]
    fn adding_up_reaches_every_folder_above() {
        // 0 <- 1 <- 2, and 3 beside 2.
        let parents = [NONE, 0, 1, 1];
        let up = |f: FolderId| Some(parents[f as usize]);
        let mut s = FolderSizes::default();
        s.add_up(2, 10, up);
        s.add_up(3, 5, up);
        assert_eq!([s.get(0), s.get(1), s.get(2), s.get(3)], [15, 15, 10, 5]);
        s.add_up(2, 10u64.wrapping_neg(), up);
        assert_eq!([s.get(0), s.get(1), s.get(2), s.get(3)], [5, 5, 0, 5]);
    }

    use crate::attr::Attr;
    use crate::base::{Base, BuildOptions, EntryInput, NO_PARENT, ROOT};
    use crate::fold::Fold;
    use crate::snapshot::Snapshot;
    use crate::within::Chain;
    use crate::writer::{Writer, WriterOptions};
    use proptest::prelude::*;

    /// Every living folder, the root first.
    fn living(s: &Snapshot) -> Vec<FolderId> {
        let mut out = vec![ROOT];
        let mut i = 0;
        while i < out.len() {
            for hit in s.children(out[i]).unwrap() {
                out.extend(s.entry(hit).unwrap().folder);
            }
            i += 1;
        }
        out
    }

    /// A tree from `shape` (parent index among earlier folders, is a folder, size), cut small
    /// so that queries cross segment, block and lane edges; then `changes` through a writer
    /// (put a file of a size, remove a child), so the view also has runs and dead rows.
    fn snapshot(shape: &[(usize, bool, u64)], changes: &[(usize, u8, u64, bool)]) -> Snapshot {
        let mut names: Vec<Vec<u8>> = Vec::new();
        let mut parents: Vec<u32> = Vec::new();
        let mut dirs: Vec<u32> = Vec::new();
        for (i, &(p, is_dir, _)) in shape.iter().enumerate() {
            let parent = match p % (dirs.len() + 1) {
                0 => NO_PARENT,
                k => dirs[k - 1],
            };
            names.push(if is_dir {
                format!("d{}_{i}", i % 7).into_bytes()
            } else {
                format!("f{}_{i}.{}", i % 5, ["txt", "rs"][i % 2]).into_bytes()
            });
            parents.push(parent);
            if is_dir {
                dirs.push(i as u32);
            }
        }
        let inputs: Vec<EntryInput<'_>> = shape
            .iter()
            .enumerate()
            .map(|(i, &(_, is_dir, size))| EntryInput {
                parent: parents[i],
                name: &names[i],
                is_dir,
                size,
                modified: 0,
            })
            .collect();
        let opt = BuildOptions {
            segment_rows: 16,
            block_rows: 4,
            dir_chunk: 4,
            leaf_pieces: 2,
            bitmap_rows: 16,
            ..BuildOptions::default()
        };
        let mut first = Snapshot::new(Arc::new(Base::build(&inputs, &opt).unwrap()));
        if changes.is_empty() {
            first.count_folder_sizes();
            return first;
        }
        let mut w = Writer::new(&first, WriterOptions::default());
        for &(at, n, size, remove) in changes {
            let dirs = {
                let mut out = vec![ROOT];
                let mut i = 0;
                while i < out.len() {
                    for (_, found) in w.children(out[i]).unwrap() {
                        out.extend(found.folder);
                    }
                    i += 1;
                }
                out
            };
            let f = dirs[at % dirs.len()];
            if remove {
                let kids = w.children(f).unwrap();
                if !kids.is_empty() {
                    let name = kids[n as usize % kids.len()].0.clone();
                    w.remove(f, &name);
                }
            } else if n % 4 == 0 {
                let _ = w.put_folder(f, format!("d{n}_new").as_bytes(), 0);
            } else {
                let _ = w.put_file(f, format!("f{n}_new.txt").as_bytes(), size, 0);
            }
        }
        match w.publish() {
            Some(s) => {
                assert!(s.has_folder_sizes());
                (*s).clone()
            }
            // Every change was refused.
            None => {
                first.count_folder_sizes();
                first
            }
        }
    }

    /// `query` by its definition: every match in tree order, then sorted by its size, a
    /// folder's its total, which leaves ties in tree order.
    fn query_sorted(
        view: &View<'_>,
        sizes: &FolderSizes,
        q: &RowQuery<'_>,
        opt: &RowOptions,
    ) -> Result<RowHits, QueryError> {
        let mut all = *q;
        all.order = Order {
            key: SortKey::Tree,
            descending: false,
        };
        all.offset = 0;
        all.limit = usize::MAX;
        let mut hits = crate::rows::run(view, &all, opt)?;
        let size = |h: &Hit| match view.row(h.row()).1 {
            found if found.is_dir => sizes.get(folder_of(view, *h)),
            found => found.size,
        };
        if q.order.descending {
            hits.rows.sort_by_key(|h| std::cmp::Reverse(size(h)));
        } else {
            hits.rows.sort_by_key(size);
        }
        hits.rows = hits.rows.into_iter().skip(q.offset).take(q.limit).collect();
        Ok(hits)
    }

    /// The two-pass query gives what sorting every match gives, row for row and total for
    /// total: every switch combination, both directions, scopes, folder
    /// sets, name and extension tests, size ranges, windows, with and without the total.
    fn same_as_sorted(
        s: &Snapshot,
        pick: &[(u8, usize, u8, u8, u8, u8)],
    ) -> Result<(), TestCaseError> {
        let view = s.view();
        let sizes = s.sizes.as_ref().expect("counted");
        let folders = living(s);
        let d1 = Chain {
            words: &[b"d1"],
            whole: false,
            also: &[],
        };
        let set = s
            .folder_set_of(&[d1], Fold::default(), &RowOptions::default())
            .unwrap();
        let windows = [
            (0, 1),
            (0, 3),
            (2, 4),
            (0, 30),
            (7, usize::MAX),
            (0, usize::MAX),
        ];
        for &(text, scope, within, size, kind, window) in pick {
            let (offset, limit) = windows[window as usize % windows.len()];
            let mut q = RowQuery {
                text: [None, Some(&b"d"[..]), Some(&b"1"[..]), Some(&b"f"[..])][text as usize % 4],
                ext: (text % 3 == 1).then_some(&b"txt"[..]),
                scope: (scope % 3 != 0).then(|| folders[scope % folders.len()]),
                within: (within % 4 == 1).then_some(&set),
                size: [None, Some((0, 0)), Some((1, 3)), Some((2, u64::MAX))][size as usize % 4],
                kind: [Kind::Any, Kind::Folders][kind as usize % 2],
                offset,
                limit,
                ..RowQuery::default()
            };
            for descending in [false, true] {
                q.order = Order {
                    key: SortKey::Attr(Attr::Size),
                    descending,
                };
                for opt in crate::rows::tests::configs() {
                    for want_total in [true, false] {
                        q.want_total = want_total;
                        let want = query_sorted(&view, sizes, &q, &opt);
                        let got = query(&view, sizes, &q, &opt);
                        prop_assert_eq!(&got, &want, "{:?} {:?}", q, opt);
                    }
                }
            }
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(testkit::config(64))]

        #[test]
        fn streamed_folders_rank_as_the_collected_list(
            // Sizes from a few values, so that many totals tie.
            shape in prop::collection::vec(
                (0usize..12, prop::bool::weighted(0.35), prop::sample::select(vec![0u64, 0, 1, 2, 3, 5])),
                0..300,
            ),
            changes in prop::collection::vec((any::<usize>(), any::<u8>(), 0u64..4, any::<bool>()), 0..12),
            pick in prop::collection::vec((any::<u8>(), any::<usize>(), any::<u8>(), any::<u8>(), any::<u8>(), any::<u8>()), 1..5),
        ) {
            let s = snapshot(&shape, &changes);
            same_as_sorted(&s, &pick)?;
        }
    }
}
