//! What takes up the disk space beneath a folder, for the disk space window: a folder's
//! children with their sizes, how many files lie beneath each, the sizes by extension over a
//! subtree, and how much of every folder a search matched.
//!
//! Everything here is read from what the index already keeps: the folder totals (`sizes`), the
//! order map, in which a subtree is one stretch of places, and the size and name columns. None
//! of it is kept up to date or held between calls, so an index whose window is closed pays
//! nothing for it. The counts a stretch gives (`files_beneath`) come from the places and the
//! dead-row counts alone, so no file count per folder is kept: a table of a folder's children
//! asks for one count each.
//!
//! As with the folder totals, only files count: a folder's own row adds nothing, whatever size
//! it was listed with, and sums are modulo 2^64.
//!
//! A file that is online only (`AttrSet::ONLINE`) takes up no space: it is counted as a file,
//! with no bytes. The folder totals the index keeps go by the length of every file, so what is
//! online beneath each folder (`OnlineSpace`) is counted when asked for, and taken off them.

use crate::attr::Attrs;
use crate::base::{Span, FLAG_DIR};
use crate::chunks::IdSet;
use crate::error::QueryError;
use crate::ext::NO_EXT;
use crate::rows::{QueryWatch, RowOptions, RowQuery};
use crate::sizes::{in_tree_order, FolderSizes};
use crate::tree::{FolderId, NONE, UNPLACED};
use crate::view::{Hit, RowRef, View};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// A child of a folder and what it takes up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizedChild {
    pub hit: Hit,
    /// A file's size, or the total of the files beneath a folder, without what is online only.
    pub size: u64,
    /// The size of it that is online only.
    pub online: u64,
    /// The folder's ID, for a folder.
    pub folder: Option<FolderId>,
    /// A file's extension (`Snapshot::extension`); `NO_EXT` for a name without one, and for a
    /// folder.
    pub ext: u32,
}

/// The files of one extension beneath a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtSpace {
    /// `Snapshot::extension` gives its bytes; `NO_EXT` for the names without one.
    pub ext: u32,
    pub files: u64,
    pub bytes: u64,
}

/// How much of each folder a search matched (`Snapshot::matched_space`).
///
/// A file that matched counts with its size, and a folder that matched counts with everything
/// beneath it, each file once: hits beneath a matched folder add nothing more.
#[derive(Clone, Debug)]
pub struct MatchedSpace {
    totals: FolderSizes,
    /// The folders that matched, and those beneath them.
    whole: IdSet,
    entries: u64,
}

impl MatchedSpace {
    /// The bytes beneath `folder` that matched, the whole total of a folder that is `whole`.
    pub fn size(&self, folder: FolderId) -> u64 {
        self.totals.get(folder)
    }

    /// Whether `folder` matched or lies beneath a folder that did, so that everything in it
    /// counts as matched.
    pub fn whole(&self, folder: FolderId) -> bool {
        self.whole.contains(folder)
    }

    /// How many entries the search matched: files and folders, each hit counted.
    pub fn entries(&self) -> u64 {
        self.entries
    }
}

/// How much of what lies beneath each folder is online only (`Snapshot::online_space`).
#[derive(Clone, Debug)]
pub struct OnlineSpace(FolderSizes);

impl OnlineSpace {
    /// The bytes beneath `folder` that are online only.
    pub fn size(&self, folder: FolderId) -> u64 {
        self.0.get(folder)
    }
}

/// The bytes a file of `size` takes up, and those of it that are online only, by its flags.
#[inline]
pub(crate) fn parted(flags: u8, size: u64) -> (u64, u64) {
    match flags & Attrs::ONLINE {
        0 => (size, 0),
        _ => (0, size),
    }
}

/// The living files that are online only, added up beneath every folder: one pass over the
/// flags, which skips the segments that have none, and the sizes of those found. `None` when
/// there are none, and once `watch` is stopped.
pub(crate) fn online(view: &View<'_>, watch: &QueryWatch) -> Option<OnlineSpace> {
    let dir = &view.tree.dir;
    let layout = view.layout();
    let is_online = |f: u8| f & (FLAG_DIR | Attrs::ONLINE) == Attrs::ONLINE;
    // By parent first: the files of one folder lie together.
    let mut own: Vec<(FolderId, u64)> = Vec::new();
    let mut add = |folder: FolderId, size: u64| match own.last_mut() {
        Some(last) if last.0 == folder => last.1 = last.1.wrapping_add(size),
        _ => own.push((folder, size)),
    };
    let mut vals: Vec<u64> = Vec::new();
    for (s, seg) in view.base.segments.iter().enumerate() {
        if watch.stopped() {
            return None;
        }
        if !seg.flags.may_have(Attrs::ONLINE) {
            continue;
        }
        let dead = view.dead(s as u32);
        let br = seg.size.block_rows();
        // The local folder of the row last met, and where its rows end.
        let (mut k, mut end) = (0usize, 0usize);
        let rows = seg.rows() as usize;
        for first in (0..rows).step_by(br) {
            let block = first..(first + br).min(rows);
            let any = match seg.flags.plain() {
                Some(f) => f[block.clone()].iter().fold(0, |a, f| a | f) & Attrs::ONLINE != 0,
                None => true,
            };
            if !any || seg.size.block_range(first / br).1 == 0 {
                continue;
            }
            let mut read = false;
            for r in block.filter(|&r| is_online(seg.flags.get(r))) {
                if dead.is_some_and(|d| d.get(r as u32)) {
                    continue;
                }
                if !read {
                    seg.size.decode_block(first / br, &mut vals);
                    read = true;
                }
                if r >= end {
                    k = seg.folder_of_row(r as u32);
                    end = seg.first_row.get(k + 1) as usize;
                }
                add(seg.folder_ids.get(k), vals[r - first]);
            }
        }
    }
    for (run, dead) in view.runs {
        for i in 0..run.len() {
            let k = i as usize;
            if is_online(run.flags[k]) && !dead.get(i) {
                add(layout.id_at(run.parent[k]), run.size[k]);
            }
        }
    }
    own.retain(|&(_, size)| size > 0);
    if own.is_empty() {
        return None;
    }
    let mut totals = vec![0u64; dir.ids() as usize];
    for (folder, size) in own {
        let mut f = folder;
        while let Some(t) = totals.get_mut(f as usize) {
            *t = t.wrapping_add(size);
            f = dir.get(f).map_or(NONE, |e| e.parent);
        }
    }
    Some(OnlineSpace(FolderSizes::from_totals(&totals)))
}

/// The living children of `folder`, the largest first, into `out`, which is cleared first.
/// Children of one size come in the order of their hits, so that a snapshot always gives the
/// same list. False for a folder that is not there.
pub(crate) fn children(
    view: &View<'_>,
    sizes: &FolderSizes,
    online: Option<&OnlineSpace>,
    folder: FolderId,
    out: &mut Vec<SizedChild>,
) -> bool {
    out.clear();
    let Some(e) = view.tree.dir.get(folder) else {
        return false;
    };
    if e.pos == UNPLACED {
        return true;
    }
    let file = |hit, flags, size, name| {
        let (size, online) = parted(flags, size);
        SizedChild {
            hit,
            size,
            online,
            folder: None,
            ext: view.ext_of(name),
        }
    };
    let dir = |hit, id| {
        let online = online.map_or(0, |o| o.size(id));
        SizedChild {
            hit,
            size: sizes.get(id).wrapping_sub(online),
            online,
            folder: Some(id),
            ext: NO_EXT,
        }
    };
    if let Some((s, a, b)) = view.layout().run(e.pos) {
        let seg = &view.base.segments[s];
        let dead = view.dead(s as u32);
        let mut names = seg.name_ids.cursor();
        // The folder rows of the run, met one after the other as the rows go by.
        let (mut k, dirs) = (seg.dir_rows.below(a), seg.dir_rows.below(b));
        for r in a..b {
            let id = (k < dirs && seg.dir_rows.get(k) == r).then(|| {
                k += 1;
                seg.dir_ids.get(k - 1)
            });
            if dead.is_some_and(|d| d.get(r)) {
                continue;
            }
            let hit = Hit::of(RowRef::Base(s as u32, r));
            out.push(match id {
                Some(id) => dir(hit, id),
                None => {
                    let r = r as usize;
                    file(hit, seg.flags.get(r), seg.size.get(r), names.get(r))
                }
            });
        }
    }
    for (i, (run, dead)) in view.runs.iter().enumerate() {
        for r in run.rows_of(e.pos) {
            if dead.get(r) {
                continue;
            }
            let hit = Hit::of(RowRef::Run(i as u32, r));
            let k = r as usize;
            out.push(if run.is_dir(r) {
                dir(hit, run.folder[k])
            } else {
                file(hit, run.flags[k], run.size[k], run.name[k])
            });
        }
    }
    out.sort_unstable_by(|x, y| y.size.cmp(&x.size).then(x.hit.cmp(&y.hit)));
    true
}

/// The living files of the folders at places `s..e`: their living rows, less those that are
/// folders. Every folder of the stretch but its first has its row in the stretch, for a
/// stretch that is a whole subtree.
fn files_at(view: &View<'_>, s: u64, e: u64) -> u64 {
    let layout = view.layout();
    let mut rows = 0u64;
    for r in view.tree.order.ranges(s, e) {
        if let Some(sp) = layout.span(&r) {
            let dead = view.dead(sp.seg).map_or(0, |d| d.count_in(sp.a, sp.b));
            rows += (sp.b - sp.a - dead) as u64;
        }
        for (run, dead) in view.runs {
            let x = run.rows_in(r.pos, r.pos + r.len as u64);
            rows += (x.end - x.start - dead.count_in(x.start, x.end)) as u64;
        }
    }
    rows - (e - s - 1)
}

/// How many living files lie beneath `folder`, at every depth. `None` for a folder that is not
/// there.
pub(crate) fn files_beneath(view: &View<'_>, folder: FolderId) -> Option<u64> {
    let (s, e) = view.layout().stretch(folder, true)?;
    Some(files_at(view, s, e))
}

/// `files_beneath` for every child folder of `folder`, in no order: the subtrees of siblings
/// follow one another in tree order, so each ends where the next begins, and only the last
/// has its end searched for.
pub(crate) fn files_beneath_children(
    view: &View<'_>,
    folder: FolderId,
) -> Option<Vec<(FolderId, u64)>> {
    let layout = view.layout();
    let (_, end) = layout.stretch(folder, true)?;
    let mut kids: Vec<(u64, FolderId)> = view
        .living_child_folders(folder)
        .into_iter()
        .filter_map(|(f, _)| Some((layout.place(f)?, f)))
        .collect();
    kids.sort_unstable();
    Some(
        (0..kids.len())
            .map(|i| {
                let (s, f) = kids[i];
                let e = kids.get(i + 1).map_or(end, |k| k.0);
                (f, files_at(view, s, e))
            })
            .collect(),
    )
}

/// Rows a lane of `by_extension` takes at a time.
const PART_ROWS: u32 = if cfg!(test) { 64 } else { 1 << 16 };

/// Files and bytes by extension ID, the names without one last.
struct Tally(Vec<(u64, u64)>);

impl Tally {
    fn new(exts: usize) -> Tally {
        Tally(vec![(0, 0); exts + 1])
    }

    #[inline]
    fn add(&mut self, ext: u32, size: u64) {
        let last = self.0.len() - 1;
        let t = &mut self.0[(ext as usize).min(last)];
        t.0 += 1;
        t.1 = t.1.wrapping_add(size);
    }

    /// The extensions there are files of, the largest total first.
    fn by_size(self) -> Vec<ExtSpace> {
        let exts = self.0.len() - 1;
        let mut out: Vec<ExtSpace> = self
            .0
            .into_iter()
            .enumerate()
            .filter(|(_, (files, _))| *files > 0)
            .map(|(i, (files, bytes))| ExtSpace {
                ext: if i == exts { NO_EXT } else { i as u32 },
                files,
                bytes,
            })
            .collect();
        out.sort_unstable_by(|x, y| y.bytes.cmp(&x.bytes).then(x.ext.cmp(&y.ext)));
        out
    }
}

/// The files beneath `folder` by extension, the largest total first. `None` for a folder that
/// is not there, and once `watch` is stopped, which is also told how far the pass has got.
pub(crate) fn by_extension(
    view: &View<'_>,
    folder: FolderId,
    watch: &QueryWatch,
) -> Option<Vec<ExtSpace>> {
    let stretch = view.layout().stretch(folder, true)?;
    Some(tally_stretches(view, &[stretch], watch)?.by_size())
}

/// `by_extension` of what the search `q` matched, `m` being its `matched`: the files that match,
/// and all those beneath a folder that does, each once. `None` also once `q.watch` is stopped.
pub(crate) fn matched_by_extension(
    view: &View<'_>,
    q: &RowQuery<'_>,
    opt: &RowOptions,
    m: &MatchedSpace,
    folder: FolderId,
    watch: &QueryWatch,
) -> Result<Option<Vec<ExtSpace>>, QueryError> {
    if m.whole(folder) {
        return Ok(by_extension(view, folder, watch));
    }
    let layout = view.layout();
    let Some((s, e)) = layout.stretch(folder, true) else {
        return Ok(None);
    };
    let beneath = |f: FolderId| layout.place(f).is_some_and(|x| (s..e).contains(&x));
    // The files outside of matched folders, as the search meets them.
    let exts = view.ext_count() as usize;
    let loose: Vec<(AtomicU64, AtomicU64)> = (0..exts + 1)
        .map(|_| (AtomicU64::new(0), AtomicU64::new(0)))
        .collect();
    crate::rows::run_visit(view, q, opt, &|hit| {
        let r = hit.row();
        let (name, size) = match r {
            RowRef::Base(s, i) => {
                let (seg, i) = (&view.base.segments[s as usize], i as usize);
                let flags = seg.flags.get(i);
                if flags & FLAG_DIR != 0 {
                    return;
                }
                (seg.name_ids.get(i), parted(flags, seg.size.get(i)).0)
            }
            RowRef::Run(k, i) => {
                let run = &view.runs[k as usize].0;
                if run.is_dir(i) {
                    return;
                }
                let i = i as usize;
                (run.name[i], parted(run.flags[i], run.size[i]).0)
            }
        };
        let parent = view.parent_of_row(r);
        if !m.whole(parent) && beneath(parent) {
            let t = &loose[(view.ext_of(name) as usize).min(exts)];
            t.0.fetch_add(1, Relaxed);
            t.1.fetch_add(size, Relaxed);
        }
    })?;
    // The matched folders with none matched above them: all that lies beneath each.
    let dir = &view.tree.dir;
    let mut whole: Vec<(u64, u64)> = Vec::new();
    for f in m.whole.iter() {
        let top = dir
            .get(f)
            .is_some_and(|e| e.parent == NONE || !m.whole(e.parent));
        if top && beneath(f) {
            whole.extend(layout.stretch(f, true));
        }
    }
    if watch.stopped() || q.watch.is_some_and(QueryWatch::stopped) {
        return Ok(None);
    }
    whole.sort_unstable();
    let Some(mut tally) = tally_stretches(view, &whole, watch) else {
        return Ok(None);
    };
    for (sum, t) in tally.0.iter_mut().zip(loose) {
        sum.0 += t.0.into_inner();
        sum.1 = sum.1.wrapping_add(t.1.into_inner());
    }
    Ok(Some(tally.by_size()))
}

/// The living files of the folders at each of `stretches` of places, by extension.
///
/// One pass over their rows, split across threads when they are many and the names are in
/// RAM; names on disk are read in runs, past the cache, on this thread.
fn tally_stretches(view: &View<'_>, stretches: &[(u64, u64)], watch: &QueryWatch) -> Option<Tally> {
    let layout = view.layout();
    let exts = view.ext_count() as usize;
    // The base rows, cut into parts that start at a multiple of `PART_ROWS`.
    let mut parts: Vec<(u32, u32, u32)> = Vec::new();
    let mut rows = 0u64;
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let runs = stretches
        .iter()
        .flat_map(|&(s, e)| view.tree.order.ranges(s, e));
    for r in runs {
        ranges.push((r.pos, r.pos + r.len as u64));
        let Some(Span { seg, a, b, .. }) = layout.span(&r) else {
            continue;
        };
        rows += (b - a) as u64;
        let mut x = a;
        while x < b {
            let y = ((x / PART_ROWS + 1) * PART_ROWS).min(b);
            parts.push((seg, x, y));
            x = y;
        }
    }
    let next = AtomicUsize::new(0);
    let done = AtomicU64::new(0);
    // Each lane takes the next part until none is left.
    let lane = || {
        let mut tally = Tally::new(exts);
        let mut vals: Vec<u64> = Vec::new();
        while let Some(&(seg, a, b)) = parts.get(next.fetch_add(1, Relaxed)) {
            if watch.stopped() {
                break;
            }
            part_by_extension(view, seg, a, b, &mut vals, &mut tally);
            let n = (b - a) as u64;
            watch.tell(done.fetch_add(n, Relaxed) + n, rows);
        }
        tally
    };
    let mut tally = {
        let on_disk = view
            .base
            .segments
            .iter()
            .any(|g| g.name_ids.disk().is_some());
        let lanes = match on_disk {
            true => 1,
            false => parts.len().clamp(1, crate::search::split_lanes()),
        };
        let mut all = crate::par::run_all((0..lanes).map(|_| &lane)).into_iter();
        let mut sum = all.next().expect("at least one lane");
        for t in all {
            for (a, b) in sum.0.iter_mut().zip(t.0) {
                a.0 += b.0;
                a.1 = a.1.wrapping_add(b.1);
            }
        }
        sum
    };
    if watch.stopped() {
        return None;
    }
    for (run, dead) in view.runs {
        for &(a, b) in &ranges {
            for i in run.rows_in(a, b) {
                if !dead.get(i) && !run.is_dir(i) {
                    let k = i as usize;
                    let size = parted(run.flags[k], run.size[k]).0;
                    tally.add(view.ext_of(run.name[k]), size);
                }
            }
        }
    }
    Some(tally)
}

/// The living files among rows `a..b` of segment `s` into `tally`; `vals` is scratch.
fn part_by_extension(
    view: &View<'_>,
    s: u32,
    a: u32,
    b: u32,
    vals: &mut Vec<u64>,
    tally: &mut Tally,
) {
    let seg = &view.base.segments[s as usize];
    let dead = view.dead(s);
    let br = seg.size.block_rows();
    let (a, b) = (a as usize, b as usize);
    let names = seg.name_ids.sweep(a, b);
    let mut r = a;
    while r < b {
        let blk = r / br;
        let end = ((blk + 1) * br).min(b);
        // A block of folders and empty files has no sizes to read.
        let empty = seg.size.block_range(blk).1 == 0;
        if !empty {
            seg.size.decode_block(blk, vals);
        }
        for i in r..end {
            let flags = seg.flags.get(i);
            if flags & FLAG_DIR != 0 || dead.is_some_and(|d| d.get(i as u32)) {
                continue;
            }
            let size = if empty { 0 } else { vals[i - blk * br] };
            tally.add(view.ext_of(names[i - a]), parted(flags, size).0);
        }
        r = end;
    }
}

/// How much of every folder the rows matching `q` take up. The order and the window of `q` are
/// ignored.
///
/// Three passes: over the matching rows, adding each file's size to its folder and marking
/// each folder; down the tree, spreading the marks to everything beneath a marked folder; and
/// up it, adding each folder's sum to its parent's, a marked folder's being its whole total.
/// 8 bytes a folder ID while it runs, about half of what is kept at most.
pub(crate) fn matched(
    view: &View<'_>,
    sizes: &FolderSizes,
    online: Option<&OnlineSpace>,
    q: &RowQuery<'_>,
    opt: &RowOptions,
) -> Result<Option<MatchedSpace>, QueryError> {
    let stopped = || q.watch.is_some_and(QueryWatch::stopped);
    let dir = &view.tree.dir;
    let ids = dir.ids() as usize;
    let own: Vec<AtomicU64> = (0..ids).map(|_| AtomicU64::new(0)).collect();
    let marks: Vec<AtomicU64> = (0..ids.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
    let entries = crate::rows::run_visit(view, q, opt, &|hit| {
        let r = hit.row();
        let (folder, size) = match r {
            RowRef::Base(s, i) => {
                let seg = &view.base.segments[s as usize];
                let flags = seg.flags.get(i as usize);
                if flags & FLAG_DIR != 0 {
                    (seg.dir_id_at(i), 0)
                } else if flags & Attrs::ONLINE != 0 {
                    (None, 0)
                } else {
                    (None, seg.size.get(i as usize))
                }
            }
            RowRef::Run(k, i) => {
                let run = &view.runs[k as usize].0;
                if run.is_dir(i) {
                    (Some(run.folder[i as usize]), 0)
                } else {
                    let i = i as usize;
                    (None, parted(run.flags[i], run.size[i]).0)
                }
            }
        };
        if let Some(f) = folder {
            marks[f as usize / 64].fetch_or(1 << (f % 64), Relaxed);
        } else if size > 0 {
            own[view.parent_of_row(r) as usize].fetch_add(size, Relaxed);
        }
    })?;
    if stopped() {
        return Ok(None);
    }
    let mut totals: Vec<u64> = own.into_iter().map(AtomicU64::into_inner).collect();
    let mut whole = IdSet(marks.into_iter().map(AtomicU64::into_inner).collect());
    if entries > 0 {
        let order = in_tree_order(view);
        let parent = |f: FolderId| dir.get(f).map(|e| e.parent).filter(|&p| p != NONE);
        for &f in &order {
            if parent(f).is_some_and(|p| whole.contains(p)) {
                whole.insert(f);
            }
        }
        if stopped() {
            return Ok(None);
        }
        for &f in order.iter().rev() {
            if whole.contains(f) {
                let online = online.map_or(0, |o| o.size(f));
                totals[f as usize] = sizes.get(f).wrapping_sub(online);
            }
            if let Some(p) = parent(f) {
                totals[p as usize] = totals[p as usize].wrapping_add(totals[f as usize]);
            }
        }
    }
    Ok((!stopped()).then(|| MatchedSpace {
        totals: FolderSizes::from_totals(&totals),
        whole,
        entries,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::base::{Base, BuildOptions, EntryInput, NO_PARENT, ROOT};
    use crate::rows::Kind;
    use crate::snapshot::Snapshot;
    use crate::writer::{Writer, WriterOptions};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    /// A tree of a few thousand entries in small segments: large enough that the passes run on
    /// several threads (`PART_ROWS` and the walk's lanes are cut small in tests).
    pub(crate) fn unchanged() -> Snapshot {
        let mut names = Vec::new();
        let mut inputs: Vec<(u32, bool, u64)> = Vec::new();
        for i in 0..3000u32 {
            let is_dir = i % 7 == 0;
            // Folders are the multiples of 7: a parent is one of those before.
            let parent = match i / 7 {
                0 => NO_PARENT,
                n => i * 31 % n * 7,
            };
            names.push(match is_dir {
                true => format!("d{i}"),
                false => format!("f{i}.{}", ["rs", "TXT", "mkv", "x"][i as usize % 4]),
            });
            inputs.push((parent, is_dir, (i as u64 * 7919) % 5000));
        }
        let entries: Vec<EntryInput<'_>> = inputs
            .iter()
            .zip(&names)
            .map(|(&(parent, is_dir, size), name)| EntryInput {
                parent,
                name: name.as_bytes(),
                is_dir,
                size,
                modified: 0,
            })
            .collect();
        let opt = BuildOptions {
            segment_rows: 700,
            block_rows: 16,
            ..BuildOptions::default()
        };
        Snapshot::new(Arc::new(Base::build(&entries, &opt).unwrap()))
    }

    /// `unchanged` with changes over it.
    fn snapshot() -> Snapshot {
        let first = unchanged();
        let mut w = Writer::new(&first, WriterOptions::default());
        for i in 0..200u32 {
            let kids = w.children(ROOT).unwrap();
            let (name, found) = &kids[i as usize * 13 % kids.len()];
            match found.folder {
                Some(f) if i % 3 == 0 => {
                    w.put_file(f, format!("n{i}.new").as_bytes(), i as u64, 0)
                        .unwrap();
                }
                _ if i % 5 == 0 => {
                    w.remove(ROOT, &name.clone());
                }
                _ => {
                    w.put_file(ROOT, format!("r{i}").as_bytes(), 9, 0).unwrap();
                }
            }
        }
        (*w.publish().unwrap()).clone()
    }

    #[test]
    fn passes_split_across_threads_count_every_file_once() {
        let s = snapshot();
        let mut files: BTreeMap<Vec<u8>, (u64, u64)> = BTreeMap::new();
        let mut matched = 0;
        let mut folders = vec![ROOT];
        while let Some(f) = folders.pop() {
            for h in s.children(f).unwrap() {
                let e = s.entry(h).unwrap();
                let Some(f) = e.folder else {
                    let ext = crate::extension_of(&e.name).unwrap_or_default();
                    let t = files.entry(ext.to_ascii_lowercase()).or_default();
                    t.0 += 1;
                    t.1 += e.size;
                    matched += if e.name.contains(&b'1') { e.size } else { 0 };
                    continue;
                };
                folders.push(f);
            }
        }
        let watch = QueryWatch::default();
        let got: BTreeMap<Vec<u8>, (u64, u64)> = s
            .space_by_extension(ROOT, &watch)
            .unwrap()
            .into_iter()
            .map(|x| (s.extension(x.ext).to_vec(), (x.files, x.bytes)))
            .collect();
        assert_eq!(got, files);
        assert_eq!(watch.progress(), Some(1000));
        let q = RowQuery {
            text: Some(b"1"),
            kind: Kind::Files,
            ..RowQuery::default()
        };
        for opt in [RowOptions::default(), RowOptions::all_off()] {
            let m = s.matched_space(&q, &opt, None).unwrap().unwrap();
            assert_eq!(m.size(ROOT), matched);
        }
    }

    #[test]
    fn a_stopped_watch_ends_the_walk() {
        let mut s = unchanged();
        s.count_folder_sizes();
        for opt in [RowOptions::default(), RowOptions::all_off()] {
            for kind in [Kind::Any, Kind::Files, Kind::Folders] {
                let watch = QueryWatch::default();
                let q = RowQuery {
                    kind,
                    watch: Some(&watch),
                    ..RowQuery::default()
                };
                let view = s.view();
                let all = crate::rows::run_visit(&view, &q, &opt, &|_| ()).unwrap();
                // Stopped at the first row: at most a block a thread, or the runs, come after.
                let some = AtomicU64::new(0);
                let visit = |_| {
                    some.fetch_add(1, Relaxed);
                    watch.stop();
                };
                crate::rows::run_visit(&view, &q, &opt, &visit).unwrap();
                let some = some.into_inner();
                assert!(0 < some && some < all / 2, "{some} of {all} {kind:?}");
                assert!(s.matched_space(&q, &opt, None).unwrap().is_none());
            }
        }
    }

    #[test]
    fn a_state_with_no_totals_has_no_sizes_to_give() {
        let mut s = snapshot();
        s.forget_folder_sizes();
        let mut out = vec![];
        assert!(!s.sized_children(ROOT, None, &mut out));
        assert!(s
            .matched_space(&RowQuery::default(), &RowOptions::default(), None)
            .unwrap()
            .is_none());
        s.count_folder_sizes();
        assert!(s.sized_children(ROOT, None, &mut out) && !out.is_empty());
        assert!(!s.sized_children(u32::MAX - 1, None, &mut out) && out.is_empty());
        assert_eq!(s.files_beneath(u32::MAX - 1), None);
    }
}
