//! Merging: the delta written into the base.
//!
//! Two operations on a published snapshot, each giving the next snapshot with the same entries:
//!
//! - **A segment merge** rewrites every segment that changed (one with a dead row, a living run
//!   row keyed in it, or a piece of tree order that is not the whole segment), together with the
//!   folders created since the last merge, into new segments in tree order. Every other segment
//!   is kept as it is, shared with the old base. Afterwards the delta is empty and the order map
//!   is one piece per segment again. Names keep their IDs: a new name written into a segment
//!   stays a new name.
//!
//!   It is done a few segments at a time (`merge_part`), and each part gives a whole snapshot,
//!   with the rest of the delta still over the segments not reached yet. So a merge holds a few
//!   new segments beside the old ones, not a second base, as long as each part's snapshot
//!   replaces the one before and lets it go.
//! - **A dictionary rewrite** builds the base afresh from the living entries, as a first build
//!   does, so new names join the dictionary and names with no entry leave it. Every name ID
//!   changes, so every segment is rewritten. Folder IDs are kept.
//!
//! Both are deterministic: the same snapshot gives the same result.

use crate::base::{Base, Feed, Finisher, Layout, Segment, SegmentRows, ROOT};
use crate::chunks::{Bits, Chunked};
use crate::delta::{Run, RunRow};
use crate::error::BuildError;
use crate::search::NameIndex;
use crate::sizes::in_tree_order;
use crate::snapshot::Snapshot;
use crate::tree::{
    number_of, place_of, pos, DirEntry, Directory, FolderId, OrderMap, Piece, NEW, NONE,
};
use crate::view::RowRef;
use std::ops::Range;
use std::sync::Arc;

/// Which segments of a snapshot a segment merge rewrites: those with a dead row, a living run row
/// keyed in them, or a piece of tree order that is not the whole segment.
pub(crate) fn changed_segments(s: &Snapshot) -> Vec<bool> {
    let segs = &s.base.segments;
    let mut changed: Vec<bool> = s.dead.iter().map(|d| d.count() > 0).collect();
    for (run, dead) in &s.runs {
        for r in 0..run.len() {
            let place = place_of(run.parent[r as usize]);
            if place != NEW && !dead.get(r) {
                changed[place as usize] = true;
            }
        }
    }
    for p in s.tree.order.iter() {
        let place = place_of(p.pos);
        if place != NEW && (number_of(p.pos) != 0 || p.len != segs[place as usize].folders()) {
            changed[place as usize] = true;
        }
    }
    changed
}

/// One step of tree order in the merged base.
#[derive(Clone, Copy)]
enum Step {
    /// A segment kept whole.
    Keep(usize),
    /// A piece to write into new segments: one of a changed segment, or folders created since
    /// the last merge.
    Write(Piece),
    /// A segment that did not change, whole, written along with a small stretch beside it.
    Join(Piece),
}

impl Step {
    /// The piece this step writes.
    fn written(&self) -> Option<&Piece> {
        match self {
            Step::Keep(_) => None,
            Step::Write(p) | Step::Join(p) => Some(p),
        }
    }

    fn writes(&self) -> bool {
        self.written().is_some()
    }
}

/// What a merge may write: the segments and the new folders that were there when it began. Each
/// part leaves fewer folders in those, and nothing adds to them, so a merge ends however the tree
/// changes between its parts: what changes in a segment it wrote may wait for the next merge.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Began {
    /// The generation of the first segment it writes: later ones are its own.
    generation: u64,
    /// The length of the new-folder table then, or 0 once a part used the table up.
    new_folders: usize,
}

impl Began {
    /// A merge that begins at `s`.
    pub(crate) fn at(s: &Snapshot) -> Began {
        Began {
            generation: s.base.next_generation,
            new_folders: s.tree.new_folders.len(),
        }
    }

    /// Whether the folders of `p` were there, where they are, when the merge began.
    fn holds(&self, s: &Snapshot, p: &Piece) -> bool {
        match place_of(p.pos) {
            NEW => (number_of(p.pos) as usize) < self.new_folders,
            place => s.base.segments[place as usize].generation < self.generation,
        }
    }

    /// Whether `step` is still to be written.
    fn is_left(&self, s: &Snapshot, step: &Step) -> bool {
        matches!(step, Step::Write(p) if self.holds(s, p))
    }
}

/// The rows of a piece of tree order, base (dead ones counted) and run.
fn rows_of(s: &Snapshot, p: &Piece) -> usize {
    let run_rows: usize = s.runs.iter().map(|(run, _)| run_rows(run, p).len()).sum();
    p.rows as usize + run_rows
}

/// The rows of `run` keyed in the folders of `p`.
fn run_rows(run: &Run, p: &Piece) -> Range<u32> {
    run.rows_in(p.pos, p.pos + p.len as u64)
}

/// The base rows of the folders of `p`, as their segment and local rows; `None` for folders in
/// the new-folder table, which have none.
fn base_rows(s: &Snapshot, p: &Piece) -> Option<(usize, Range<u32>)> {
    let place = place_of(p.pos);
    (place != NEW).then(|| {
        let first_row = &s.base.segments[place as usize].first_row;
        let i = number_of(p.pos) as usize;
        let rows = first_row.get(i)..first_row.get(i + p.len as usize);
        (place as usize, rows)
    })
}

/// The living rows of a piece of tree order, base and run.
fn living_of(s: &Snapshot, p: &Piece) -> usize {
    let living =
        |rows: Range<u32>, dead: &Bits| rows.len() - dead.count_in(rows.start, rows.end) as usize;
    let base = base_rows(s, p).map_or(0, |(k, rows)| living(rows, &s.dead[k]));
    let runs = s
        .runs
        .iter()
        .map(|(run, dead)| living(run_rows(run, p), dead));
    base + runs.sum::<usize>()
}

/// The steps of a segment merge of `s`, in tree order: every changed segment and every folder
/// created since the last merge written, the other segments kept.
fn plan_steps(s: &Snapshot) -> Vec<Step> {
    let segs = &s.base.segments;
    let changed = changed_segments(s);
    // A segment that did not change is one whole piece of the order map, so it is met exactly
    // once.
    let mut steps: Vec<Step> = s
        .tree
        .order
        .iter()
        .map(|p| match place_of(p.pos) {
            NEW => Step::Write(p),
            place if !changed[place as usize] => Step::Keep(place as usize),
            _ => Step::Write(p),
        })
        .collect();
    // A stretch to write that is small takes a neighbouring segment with it, so that merges do
    // not leave a trail of small segments behind.
    let mut i = 0;
    while i < steps.len() {
        if matches!(steps[i], Step::Keep(_)) {
            i += 1;
            continue;
        }
        let start = i;
        let mut rows = 0;
        while let Some(p) = steps.get(i).and_then(Step::written) {
            rows += rows_of(s, p);
            i += 1;
        }
        if rows * 2 < s.base.opt.segment_rows {
            if let Some(&Step::Keep(k)) = steps.get(i) {
                steps[i] = Step::Join(segs[k].piece(k));
                // Look at the same stretch again, now longer.
                i = start;
            } else if let Some(&Step::Keep(k)) = start.checked_sub(1).and_then(|j| steps.get(j)) {
                steps[start - 1] = Step::Join(segs[k].piece(k));
                i = start - 1;
            }
        }
    }
    steps
}

/// Finds each folder's stretch of tree order, itself included, from the folders in tree order:
/// what a build records as its hint.
struct Stretches<'a> {
    dir: &'a Directory,
    /// The folders whose stretch has not ended, outermost first, and where each is.
    open: Vec<(FolderId, usize)>,
    len: Vec<u32>,
}

impl Stretches<'_> {
    fn new(dir: &Directory, folders: usize) -> Stretches<'_> {
        Stretches {
            dir,
            open: Vec::new(),
            len: Vec::with_capacity(folders),
        }
    }

    /// The next folder.
    fn push(&mut self, id: FolderId) {
        let i = self.len.len();
        let parent = self.dir.get(id).expect("a living folder").parent;
        while let Some(&(top, j)) = self.open.last() {
            if top == parent {
                break;
            }
            self.len[j] = (i - j) as u32;
            self.open.pop();
        }
        self.open.push((id, i));
        self.len.push(0);
    }

    /// The length of each folder's stretch, in the order they were given, where `layout` holds
    /// the same tree order and what comes after the folders given: a stretch still open goes on
    /// there.
    fn finish_within(mut self, layout: Layout<'_>) -> Vec<u32> {
        for (id, j) in self.open {
            let (start, end) = layout.stretch(id, true).expect("a folder in tree order");
            self.len[j] = (end - start) as u32;
        }
        self.len
    }

    /// The length of each folder's stretch, in the order they were given, when they are all
    /// there are.
    fn finish(mut self) -> Vec<u32> {
        let total = self.len.len();
        for (_, j) in self.open {
            self.len[j] = (total - j) as u32;
        }
        self.len
    }
}

/// Where a living row of the snapshot is.
#[derive(Clone, Copy)]
enum Src {
    Base(usize, u32),
    Run(usize, u32),
}

/// One part of a segment merge.
pub(crate) struct Part {
    /// The next snapshot, one version later, with the same entries, folder IDs and names.
    pub(crate) snapshot: Snapshot,
    /// What the parts to come go by; `None` after the last one.
    pub(crate) next: Option<Began>,
}

/// The next part of the segment merge that `began`: the first of `s` left to write in tree order
/// and what follows on it, about `rows` rows (more when a whole segment ends past that), written
/// into new segments, which take the place of the ones they were in. `None` when nothing is left.
///
/// The part written has no delta afterwards. The rest of the tree keeps its own, and the rows a
/// part wrote are dead in a segment that is not used up yet (some of its folders were moved
/// elsewhere in the tree). Once no part is left the delta is empty and the order map is one
/// piece per segment, unless `s` changed between the parts.
pub(crate) fn merge_part(
    s: &Snapshot,
    began: Began,
    rows: usize,
) -> Result<Option<Part>, BuildError> {
    let _whole = crate::phases::phase("merge");
    let p = crate::phases::phase("merge.plan_and_hints");
    let steps = plan_steps(s);
    let part = next_part(s, &steps, began, rows);
    // New folders that are all gone again leave only their table to clear.
    if part.is_empty() && began.new_folders == 0 {
        return Ok(None);
    }
    let pieces: Vec<Piece> = s.tree.order.iter().collect();
    debug_assert_eq!(pieces.len(), steps.len(), "a step for each piece");
    let layout = s.view().layout();
    let mut stretches: Vec<Stretch<'_>> = Vec::new();
    let mut at = part.start;
    for steps in steps[part.clone()].chunk_by(|a, b| a.writes() == b.writes()) {
        let range = at..at + steps.len();
        at = range.end;
        if steps[0].writes() {
            let pieces = &pieces[range.clone()];
            stretches.push(Stretch {
                hints: hints_of(&s.tree.dir, layout, pieces),
                pieces,
                range,
            });
        }
    }
    drop(p);
    let p = crate::phases::phase("merge.fill");
    let fresh = fill(s, &stretches)?;
    drop(p);
    let _p = crate::phases::phase("merge.directory_and_delta");
    let snapshot = put_in_place(s, &pieces, &stretches, fresh);
    let mut left = steps[part.end..].iter();
    let next = left.any(|step| began.is_left(s, step)).then(|| Began {
        new_folders: began.new_folders.min(snapshot.tree.new_folders.len()),
        ..began
    });
    Ok(Some(Part { snapshot, next }))
}

/// A stretch of tree order that a part of a merge writes, between segments it keeps.
struct Stretch<'a> {
    /// Its pieces, and where they are among all of them.
    pieces: &'a [Piece],
    range: Range<usize>,
    /// Each folder's stretch of tree order.
    hints: Vec<u32>,
}

/// The hint of each folder of `pieces`, which follow on in the tree order of `layout`.
fn hints_of(dir: &Directory, layout: Layout<'_>, pieces: &[Piece]) -> Vec<u32> {
    let folders = pieces.iter().map(|p| p.len as usize).sum();
    let mut stretches = Stretches::new(dir, folders);
    for p in pieces {
        for k in 0..p.len as u64 {
            stretches.push(layout.id_at(p.pos + k));
        }
    }
    stretches.finish_within(layout)
}

/// The steps the next part of a merge that `began` takes: from the first one left to write to a
/// last one, until those to write hold about `rows` rows. It stops where a stretch to write
/// ends, or inside one before a piece that starts a segment, so that it uses up the segments it
/// writes, unless that would double it; and it leaves no rest of a stretch smaller than half a
/// segment for the next part.
fn next_part(s: &Snapshot, steps: &[Step], began: Began, rows: usize) -> Range<usize> {
    let half = s.base.opt.segment_rows / 2;
    let first = steps.iter().position(|step| began.is_left(s, step));
    let Some(mut first) = first else {
        return steps.len()..steps.len();
    };
    // With the segment before it that joins it.
    while first > 0 && matches!(&steps[first - 1], Step::Join(p) if began.holds(s, p)) {
        first -= 1;
    }
    // The rows taken, and those of the stretch after them.
    let (mut taken, mut left) = (0usize, 0usize);
    let mut end = first;
    for i in first..steps.len() {
        let enough = taken + half >= rows;
        let Some(p) = steps[i].written() else {
            if enough {
                break;
            }
            continue;
        };
        if i == first || !steps[i - 1].writes() {
            let stretch = steps[i..].iter().map_while(Step::written);
            left = stretch.map(|p| rows_of(s, p)).sum();
        } else {
            let starts_one = place_of(p.pos) != NEW && number_of(p.pos) == 0;
            let far_over = taken >= rows.saturating_mul(2);
            if left > half && (enough && starts_one || far_over) {
                break;
            }
        }
        let n = rows_of(s, p);
        (taken, left, end) = (taken + n, left - n, i + 1);
    }
    first..end
}

/// The living rows of each of `stretches` in new segments of about `segment_rows` rows each: as
/// many as come nearest to that, all about as large, so that a merge neither leaves a few rows
/// over in a segment of their own nor splits a segment at the first row it gains.
fn fill(s: &Snapshot, stretches: &[Stretch<'_>]) -> Result<Vec<Vec<Arc<Segment>>>, BuildError> {
    let base = &s.base;
    let opt = base.opt;
    let view = s.view();
    let layout = view.layout();
    // Fresh segments take generations in order. The room for their rows is not the finisher's to
    // guess: each stretch says how much it needs (`room`).
    let mut done = Finisher::new(
        view.name_count() as usize,
        &opt,
        base.next_generation,
        usize::MAX,
        usize::MAX,
    );
    let mut counts: Vec<usize> = Vec::with_capacity(stretches.len());
    // Whether any optional column is kept: copying none costs nothing per row.
    let columns = opt.attrs.has_columns();
    let mut rows: Vec<(u64, Src)> = Vec::new();
    // Name IDs read in row order per segment: a cursor each keeps the page it is on.
    let mut names: Vec<_> = base.segments.iter().map(|g| g.name_ids.cursor()).collect();
    // The name IDs held in RAM as plain vectors, looked up once rather than per row.
    let plain: Vec<Option<&[u32]>> = base.segments.iter().map(|g| g.name_ids.ram()).collect();
    // Whether every segment's flags are a byte a row (the plain profile): then a row's flags
    // are one indexed load, as before flags could be packed.
    let flag_bytes = base.segments.iter().all(|g| g.flags.plain().is_some());
    for Stretch { pieces, hints, .. } in stretches {
        let before = done.len();
        let mut left: usize = pieces.iter().map(|p| living_of(s, p)).sum();
        let count = ((left + opt.segment_rows / 2) / opt.segment_rows).max(1);
        let each = left.div_ceil(count);
        // Room for a segment cut at the first folder boundary past `each`, unless one large
        // folder grows it: an eighth more, or all there is when that is less.
        let room = |left: usize, folders: usize| {
            let rows = (each + each / 8).min(left);
            let share = (folders as u128 * rows as u128 / left.max(1) as u128) as usize;
            let folders = if rows < left {
                share + share / 8
            } else {
                folders
            };
            SegmentRows::with_room(opt.attrs, rows, folders, None)
        };
        let mut fresh = room(left, hints.len());
        let folders = pieces.iter().flat_map(|p| p.pos..p.pos + p.len as u64);
        for (i, (p, &hint)) in folders.zip(hints).enumerate() {
            if fresh.name_ids.len() >= each && done.len() - before + 1 < count {
                left -= fresh.name_ids.len();
                done.push(fresh)?;
                fresh = room(left, hints.len() - i);
            }
            // The folder's living rows, base and run, in name order.
            rows.clear();
            if let Some((sg, a, b)) = layout.run(p) {
                let (names, dead) = (&mut names[sg], &s.dead[sg]);
                if let Some(ids) = names.ram() {
                    for r in a..b {
                        if !dead.get(r) {
                            rows.push((view.rank(ids[r as usize]), Src::Base(sg, r)));
                        }
                    }
                } else {
                    for r in a..b {
                        if !dead.get(r) {
                            rows.push((view.rank(names.get(r as usize)), Src::Base(sg, r)));
                        }
                    }
                }
            }
            let from_base = rows.len();
            for (k, (run, dead)) in s.runs.iter().enumerate() {
                for r in run.rows_of(p) {
                    if !dead.get(r) {
                        rows.push((view.rank(run.name[r as usize]), Src::Run(k, r)));
                    }
                }
            }
            if rows.len() > from_base {
                rows.sort_unstable_by_key(|&(rank, _)| rank);
            }
            fresh.first_row.push(fresh.name_ids.len() as u32);
            fresh.folder_ids.push(layout.id_at(p));
            fresh.hint.push(hint);
            for &(_, src) in &rows {
                match src {
                    Src::Base(sg, r) => {
                        let seg = &base.segments[sg];
                        let i = r as usize;
                        let name = match plain[sg] {
                            Some(ids) => ids[i],
                            None => names[sg].get(i),
                        };
                        let flags = if flag_bytes {
                            seg.flags.byte(i)
                        } else {
                            seg.flags.get(i)
                        };
                        fresh.copy_base(seg, r, name, flags, columns);
                    }
                    Src::Run(k, r) => {
                        let run = &s.runs[k].0;
                        fresh.copy_run(run, r, run.name[r as usize], columns);
                    }
                }
            }
        }
        done.push(fresh)?;
        counts.push(done.len() - before);
    }
    let mut segments = done.segments()?.into_iter();
    let each = counts.into_iter();
    Ok(each.map(|n| segments.by_ref().take(n).collect()).collect())
}

/// `s` with the segments `fresh`, some for each of `stretches`, in place of what those are of
/// `pieces`, its tree order. The base's segments are put in the order tree order first comes to
/// them, and those it no longer comes to are let go; what the delta holds of the stretches
/// written goes with them.
fn put_in_place(
    s: &Snapshot,
    pieces: &[Piece],
    stretches: &[Stretch<'_>],
    fresh: Vec<Vec<Arc<Segment>>>,
) -> Snapshot {
    let base = &s.base;
    let opt = base.opt;
    let written = || stretches.iter().flat_map(|w| w.pieces);
    let next_generation = base.next_generation + fresh.iter().map(|f| f.len() as u64).sum::<u64>();

    // The segments, each old one's new place, and tree order over them.
    let mut segments: Vec<Arc<Segment>> = Vec::new();
    let mut dead: Vec<Bits> = Vec::new();
    let mut places = vec![NONE; base.segments.len()];
    let mut order: Vec<Piece> = Vec::with_capacity(pieces.len());
    let mut dir = s.tree.dir.clone();
    let mut put = |id: FolderId, pos: u64| {
        let e = dir.get(id).expect("a living folder");
        // Left alone where it did not move: writing copies its chunk.
        if e.pos != pos {
            dir.set(id, DirEntry { pos, ..e });
        }
    };
    let mut keep = |p: &Piece, segments: &mut Vec<Arc<Segment>>, dead: &mut Vec<Bits>| {
        let (old, number) = (place_of(p.pos), number_of(p.pos));
        if old == NEW {
            return *p;
        }
        let seg = &base.segments[old as usize];
        let place = &mut places[old as usize];
        if *place == NONE {
            *place = segments.len() as u32;
            segments.push(seg.clone());
            dead.push(s.dead[old as usize].clone());
        }
        let place = *place;
        if place != old {
            for i in number..number + p.len {
                put(seg.folder_ids.get(i as usize), pos(place, i));
            }
        }
        Piece {
            pos: pos(place, number),
            ..*p
        }
    };
    let mut new_places: Vec<usize> = Vec::new();
    let mut at = 0;
    for (stretch, fresh) in stretches.iter().zip(fresh) {
        for p in &pieces[at..stretch.range.start] {
            order.push(keep(p, &mut segments, &mut dead));
        }
        at = stretch.range.end;
        for seg in fresh {
            new_places.push(segments.len());
            order.push(seg.piece(segments.len()));
            dead.push(Bits::new(seg.rows(), opt.bitmap_rows));
            segments.push(seg);
        }
    }
    for p in &pieces[at..] {
        order.push(keep(p, &mut segments, &mut dead));
    }
    for place in new_places {
        for (i, id) in segments[place].folder_ids.iter().enumerate() {
            put(id, pos(place as u32, i as u32));
        }
    }
    // The rows just written are living in the new segments alone.
    for p in written() {
        if let Some((old, rows)) = base_rows(s, p).filter(|(old, _)| places[*old] != NONE) {
            let dead = &mut dead[places[old] as usize];
            rows.for_each(|r| {
                dead.set(r);
            });
        }
    }
    let runs = runs_without(s, written, |old| places[old as usize]);

    // The base holds the folders that are in its segments; a folder still in the new-folder
    // table is in the tree over it alone.
    let waiting: Vec<(FolderId, DirEntry)> = order
        .iter()
        .filter(|p| place_of(p.pos) == NEW)
        .flat_map(|p| p.pos..p.pos + p.len as u64)
        .map(|at| {
            let id = s.tree.new_folders.get(number_of(at) as usize);
            let id = *id.expect("a position in the new-folder table");
            (id, dir.get(id).expect("a living folder"))
        })
        .collect();
    for &(id, _) in &waiting {
        dir.set(id, DirEntry::FREE);
    }
    dir.drop_free();
    // A copy carries no changes of its own to report.
    let _ = dir.take_journal();
    let merged = Base::from_parts(base.names.clone(), dir, segments, next_generation, opt);
    let mut tree = merged.tree.clone();
    if !tree.order.iter().eq(order.iter().copied()) {
        tree.order = OrderMap::new(order, opt.leaf_pieces);
    }
    tree.new_folders = if waiting.is_empty() {
        Chunked::new(opt.dir_chunk)
    } else {
        s.tree.new_folders.clone()
    };
    for (id, e) in waiting {
        tree.dir.set(id, e);
    }
    let _ = tree.dir.take_journal();
    Snapshot {
        dead,
        tree,
        base: Arc::new(merged),
        runs,
        names: s.names.clone(),
        counts: s.counts.clone(),
        version: s.version + 1,
        mark: s.mark.clone(),
        listed: s.listed.clone(),
        // Every folder keeps its ID and every file its size.
        sizes: s.sizes.clone(),
    }
}

/// The living rows of the runs of `s` but those of the folders `written`, as one run or none,
/// with each segment at the place `to` gives.
fn runs_without<'a, W: Iterator<Item = &'a Piece>>(
    s: &Snapshot,
    written: impl Fn() -> W,
    to: impl Fn(u32) -> u32,
) -> Vec<(Arc<Run>, Bits)> {
    let opt = &s.base.opt;
    let mut rows: Vec<RunRow> = Vec::new();
    for (run, dead) in &s.runs {
        let mut gone = dead.clone();
        for p in written() {
            run_rows(run, p).for_each(|r| {
                gone.set(r);
            });
        }
        if gone.count() == run.len() {
            continue;
        }
        rows.extend((0..run.len()).filter(|&r| !gone.get(r)).map(|r| {
            let mut row = run.row(r);
            let place = place_of(row.parent);
            if place != NEW {
                row.parent = pos(to(place), number_of(row.parent));
            }
            row
        }));
    }
    if rows.is_empty() {
        return Vec::new();
    }
    let run = Run::build(rows, &|n| s.names.rank(n), opt.block_rows, opt.attrs);
    let dead = Bits::new(run.len(), opt.bitmap_rows);
    vec![(Arc::new(run), dead)]
}

/// The next snapshot after a dictionary rewrite of `s`: the base a build of its living entries
/// gives, with every folder keeping its ID. New names join the dictionary and names with no
/// living entry leave it. The version is one more than `s`'s.
///
/// Nothing is sorted and no entry is copied out: the living names are already in dictionary
/// order by rank, so the new dictionary is the names with a living entry in rank order and
/// each old name ID maps to its place there. That map is monotone, so rows inside a folder
/// and folders inside their parent keep their order, and tree order is already the order a
/// build numbers folders in. So the segments are filled straight from the snapshot in tree
/// order, as a build fills them, with each name ID mapped. Besides the old snapshot and the
/// new base it holds 8 B per name and 8 B per folder (a build held about 120 B per entry).
pub(crate) fn rewrite_names(s: &Snapshot) -> Result<Snapshot, BuildError> {
    if s.rows() >= u32::MAX as u64 {
        return Err(BuildError::TooLarge);
    }
    let _whole = crate::phases::phase("rewrite");
    let p = crate::phases::phase("rewrite.weights_and_remap");
    let view = s.view();
    let dir = &s.tree.dir;
    let opt = s.base.opt;
    let count = view.name_count() as usize;

    // How many living entries carry each name.
    let order = in_tree_order(&view);
    let mut weight = vec![0u32; count];
    let mut rows: Vec<(u32, RowRef)> = Vec::new();
    for &folder in &order {
        view.living_rows_into(folder, &mut rows);
        for &(name, _) in &rows {
            weight[name as usize] += 1;
        }
    }

    // The new dictionary: the names with a living entry, in rank order. The dictionary's names
    // are in rank order by ID; the new names are put in it by rank and merged in. `remap` is
    // each old ID's new ID, or `NONE` for a name with no living entry.
    let dict_names = s.base.names.dictionary().names();
    let mut fresh: Vec<u32> = (dict_names as u32..count as u32)
        .filter(|&id| weight[id as usize] > 0)
        .collect();
    fresh.sort_unstable_by_key(|&id| view.rank(id));
    // The new dictionary's names and bytes are at most the old one's and the new names': the
    // names that leave it are counted too, and the arena is trimmed at the end.
    let bytes_bound = s.base.names.dictionary().len_bytes()
        + fresh
            .iter()
            .map(|&id| view.name(id).len() + 1)
            .sum::<usize>();
    let mut kept: Vec<u32> = Vec::new();
    {
        let mut next = fresh.iter().copied().peekable();
        for id in 0..dict_names as u32 {
            while let Some(f) = next.next_if(|&f| view.rank(f) < view.rank(id)) {
                kept.push(f);
            }
            if weight[id as usize] > 0 {
                kept.push(id);
            }
        }
        kept.extend(next);
    }
    drop(fresh);
    let name_count = kept.len();
    // The weights are done with once the new dictionary's are taken; the same allocation
    // becomes the map.
    let kept_weight: Vec<u32> = kept.iter().map(|&id| weight[id as usize]).collect();
    let mut remap = weight;
    remap.fill(NONE);
    for (new, &old) in kept.iter().enumerate() {
        remap[old as usize] = new as u32;
    }

    let mut stretches = Stretches::new(dir, order.len());
    for &id in &order {
        stretches.push(id);
    }
    let hints = stretches.finish();

    // The name index is built on a thread of its own while the rows are filled: they need only
    // the map. Rows go folder by folder in tree order, cut into segments as a build cuts them,
    // and each full segment is finished on another thread while the next one fills.
    // Names held compressed stay compressed (the RAM limit chose that when the index opened).
    drop(p);
    let p = crate::phases::phase("rewrite.names_and_fill");
    let compressed = view.base.names.dictionary().is_compressed();
    let bound = crate::dict::NameTotals {
        names: name_count,
        bytes: bytes_bound,
    };
    let build_names = || {
        let _p = crate::phases::phase("rewrite.name_index_thread");
        let mut ix = NameIndex::build_ordered(crate::dict::Bounded(
            crate::dict::Named(
                kept.iter()
                    .zip(&kept_weight)
                    .map(|(&id, &w)| (view.name(id), w)),
            ),
            bound,
        ))?;
        if compressed {
            ix.compress_names(true);
        }
        Ok(ix)
    };
    // Whether any optional column is kept: copying none costs nothing per row.
    let columns = opt.attrs.has_columns();
    let generation = s.base.next_generation;
    let fill = || {
        let _p = crate::phases::phase("rewrite.fill_thread");
        let done = Finisher::new(name_count, &opt, generation, s.rows() as usize, order.len());
        let mut feed = Feed::new(dir.ids() as usize, &opt, done);
        let mut rows: Vec<(u32, RowRef)> = Vec::new();
        for (&folder, &hint) in order.iter().zip(&hints) {
            let e = dir.get(folder).expect("a living folder");
            let name = if folder == ROOT {
                NONE
            } else {
                remap[e.name as usize]
            };
            feed.folder(folder, e.parent, name, hint)?;
            view.living_rows_into(folder, &mut rows);
            let seg = feed.rows();
            for &(name, at) in &rows {
                let name = remap[name as usize];
                match at {
                    RowRef::Base(sg, r) => {
                        let old = &s.base.segments[sg as usize];
                        seg.copy_base(old, r, name, old.flags.get(r as usize), columns);
                    }
                    RowRef::Run(k, r) => seg.copy_run(&s.runs[k as usize].0, r, name, columns),
                }
            }
        }
        let (dir, done) = feed.finish()?;
        Ok::<_, BuildError>((dir, done.segments()?))
    };
    let (names, filled) =
        std::thread::scope(
            |sc| match std::thread::Builder::new().spawn_scoped(sc, build_names) {
                Ok(t) => {
                    let filled = fill();
                    (
                        t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
                        filled,
                    )
                }
                Err(_) => (build_names(), fill()),
            },
        );
    drop(p);
    let names = names?;
    let (dir, segments) = filled?;
    debug_assert_eq!(
        names.dictionary().names(),
        name_count,
        "living names are distinct"
    );
    drop((order, hints, remap, kept, kept_weight));
    let next_generation = generation + segments.len() as u64;
    let base = Base::from_parts(Arc::new(names), dir, segments, next_generation, opt);
    let mut next = Snapshot::new(Arc::new(base));
    next.version = s.version + 1;
    next.listed = s.listed.clone();
    next.sizes = s.sizes.clone();
    next.mark = s.mark.clone();
    Ok(next)
}

/// Rows of a snapshot that a merge would consume: living run rows and dead base rows.
pub(crate) fn delta_rows(s: &Snapshot) -> u64 {
    let runs: u64 = s
        .runs
        .iter()
        .map(|(r, d)| (r.len() - d.count()) as u64)
        .sum();
    let dead: u64 = s.dead.iter().map(|d| d.count() as u64).sum();
    runs + dead
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::attr::Attrs;
    use crate::base::tests::{cut, sample};
    use crate::base::{BuildOptions, EntryInput, GivenIds, OfEntry, NO_PARENT};
    use crate::rows::{Order, RowOptions, RowQuery, SortKey};
    use crate::view::Found;
    use crate::writer::tests::dump;
    use crate::writer::{Writer, WriterOptions};
    use proptest::prelude::{prop_assert, prop_assert_eq, TestCaseError};

    fn writer(segment_rows: usize) -> Writer {
        let base = Base::build(&sample(), &cut(segment_rows, 2)).unwrap();
        Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default())
    }

    /// Every entry's path in tree order, through a query: what a merge must not change.
    fn tree_order(s: &Snapshot) -> Vec<String> {
        let q = RowQuery {
            order: Order {
                key: SortKey::Tree,
                descending: false,
            },
            limit: usize::MAX,
            ..RowQuery::default()
        };
        let hits = s.query(&q, &RowOptions::default()).unwrap();
        hits.rows
            .iter()
            .map(|&h| {
                s.path(h)
                    .unwrap()
                    .iter()
                    .map(|c| String::from_utf8_lossy(c).into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .collect()
    }

    #[test]
    fn a_merge_keeps_the_segments_nothing_touched_and_rewrites_the_rest() {
        let mut w = writer(2);
        let before = w.publish();
        assert!(before.is_none());
        let s0 = w.merge();
        assert!(s0.is_none(), "nothing to merge in a fresh base");
        let docs = w.resolve(&[b"docs"]).unwrap();
        w.put_file(docs, b"zz-new-name", 3, 3).unwrap();
        let s1 = w.publish().unwrap();
        let old: Vec<_> = s1.base.segments.clone();
        let merged = w.merge().unwrap();
        crate::validate::validate_snapshot(&merged).unwrap();
        assert_eq!(merged.version(), s1.version() + 1);
        assert_eq!(tree_order(&merged), tree_order(&s1));
        assert!(merged.runs.is_empty());
        // Only the segment holding `docs` changed; every other one is the same allocation.
        let kept = merged
            .base
            .segments
            .iter()
            .filter(|n| old.iter().any(|o| Arc::ptr_eq(o, n)))
            .count();
        assert!(kept > 0 && kept < merged.base.segments.len(), "kept {kept}");
        let fresh: Vec<_> = merged
            .base
            .segments
            .iter()
            .filter(|n| !old.iter().any(|o| Arc::ptr_eq(o, n)))
            .collect();
        assert!(fresh
            .iter()
            .all(|f| f.generation >= s1.base.next_generation));
        // The new name is now a base row, and still a new name.
        let id = merged.names.find(b"zz-new-name").unwrap();
        assert!(merged.names.is_new(id));
        assert!(fresh.iter().any(|f| f.name_ids.load().contains(&id)));
        let hit = merged.lookup(docs, b"zz-new-name").unwrap();
        assert!(matches!(hit.row(), crate::view::RowRef::Base(..)));
    }

    /// Fewer rows to write than half a segment take a neighbouring segment with them: the next
    /// one, or the one before when they are at the end of the tree.
    #[test]
    fn a_small_stretch_takes_a_neighbour_with_it() {
        let mut names = vec![];
        for d in 0..6 {
            names.push((NO_PARENT, format!("d{d}")));
        }
        for d in 0..6u32 {
            // The last folder holds one file, the others fill a segment each.
            for f in 0..if d == 5 { 1 } else { 4 } {
                names.push((d, format!("f{f}")));
            }
        }
        let entries: Vec<EntryInput<'_>> = names
            .iter()
            .map(|(parent, name)| EntryInput {
                parent: *parent,
                name: name.as_bytes(),
                is_dir: *parent == NO_PARENT,
                size: 0,
                modified: 0,
            })
            .collect();
        let base = Arc::new(Base::build(&entries, &cut(4, 2)).unwrap());
        // The root's rows, then one segment for each folder.
        assert_eq!(base.segments.len(), 7);
        let mut last = base.clone();
        let mut w = Writer::new(&Snapshot::new(base), WriterOptions::default());
        // The segments a merge writes when `files` of folder `d` are removed or put.
        let mut rewritten = |d: &str, files: &[&str], put: bool| -> Vec<usize> {
            let f = w.resolve(&[d.as_bytes()]).unwrap();
            for name in files {
                if put {
                    w.put_file(f, name.as_bytes(), 1, 1).unwrap();
                } else {
                    w.remove(f, name.as_bytes());
                }
            }
            let next = w.merge().unwrap().base.clone();
            let is_new = |x: &Arc<Segment>| !next.segments.iter().any(|y| Arc::ptr_eq(x, y));
            let old = std::mem::replace(&mut last, next.clone());
            (0..old.segments.len())
                .filter(|&i| is_new(&old.segments[i]))
                .collect()
        };
        // Rows the base holds count, dead or not: four are enough.
        assert_eq!(rewritten("d2", &["f0", "f1", "f2"], false), [3]);
        assert_eq!(rewritten("d3", &["f0", "f1", "f2"], false), [4]);
        // One row and the next segment's one are enough: the segment after is kept.
        assert_eq!(rewritten("d2", &["f3"], false), [3, 4]);
        // Two rows are half a segment, one is less.
        assert_eq!(rewritten("d5", &["f1"], true), [5]);
        assert_eq!(rewritten("d5", &["f1"], false), [5]);
        assert_eq!(rewritten("d5", &["f0"], false), [4, 5]);
    }

    #[test]
    fn changes_after_a_merge_reach_rows_the_merge_wrote() {
        let mut w = writer(3);
        let docs = w.resolve(&[b"docs"]).unwrap();
        let src = w.resolve(&[b"src"]).unwrap();
        w.put_file(docs, b"q-new", 1, 1).unwrap();
        let made = w.put_folder(src, b"made", 5).unwrap();
        w.put_file(made, b"inside", 2, 2).unwrap();
        w.rename(ROOT, b"docs", src, b"docs-moved").unwrap();
        w.merge().unwrap();
        let after_merge = dump(&w);
        // Every entry is still found by the writer, and changes to merged rows apply.
        w.put_file(docs, b"q-new", 9, 9).unwrap();
        w.remove(made, b"inside");
        w.put_file(made, b"inside-2", 1, 1).unwrap();
        let s = w.publish().unwrap();
        crate::validate::validate_snapshot(&s).unwrap();
        let now = dump(&w);
        assert_ne!(now, after_merge);
        assert!(now
            .iter()
            .any(|e| e.0 == "src/docs-moved/q-new" && e.2 == 9));
        assert!(!now.iter().any(|e| e.0 == "src/made/inside"));
        // A second merge and a dictionary rewrite give the same entries.
        w.merge().unwrap();
        assert_eq!(dump(&w), now);
        let r = w.rewrite_dictionary().unwrap();
        assert_eq!(dump(&w), now);
        assert_eq!(r.names.len(), 0);
        assert!(r.base.names.dictionary().find(b"q-new").is_some());
        assert_eq!(w.resolve(&[b"src", b"made"]), Some(made));
    }

    /// Everything a base holds that its files or queries can tell apart, as bytes.
    pub(crate) fn same_base(a: &Base, b: &Base) -> Result<(), String> {
        use crate::store::parts::{write_names, write_segment};
        if write_names(&a.names) != write_names(&b.names) {
            return Err("the dictionaries differ".into());
        }
        if a.segments.len() != b.segments.len() {
            return Err(format!(
                "{} segments against {}",
                a.segments.len(),
                b.segments.len()
            ));
        }
        for (i, (x, y)) in a.segments.iter().zip(&b.segments).enumerate() {
            if write_segment(x) != write_segment(y) || x.postings != y.postings {
                return Err(format!("segment {i} differs"));
            }
        }
        if a.tree.dir != b.tree.dir {
            return Err("the directories differ".into());
        }
        let pieces = |t: &crate::base::Tree| t.order.iter().collect::<Vec<_>>();
        if pieces(&a.tree) != pieces(&b.tree) {
            return Err("the order maps differ".into());
        }
        if (a.rows, a.next_generation, a.opt) != (b.rows, b.next_generation, b.opt) {
            return Err("the counts or options differ".into());
        }
        Ok(())
    }

    const NAMES: [&str; 12] = [
        "a", "A", "b", "B.txt", "b.txt", "main.rs", "docs", "Docs", "x", "\u{e7}a", "zz", "Zz",
    ];

    /// A writer over the sample, with `ops` applied to it: puts, removes and renames, with
    /// merges, parts of merges and publishes among them, ending published.
    fn changed_writer(
        attrs: u8,
        segment_rows: usize,
        ops: &[(u8, u8, u8, u8)],
    ) -> Result<Writer, TestCaseError> {
        let opt = BuildOptions {
            attrs: crate::attr::AttrSet::from_bits(attrs & 31).unwrap(),
            ..cut(segment_rows, 2)
        };
        let base = Base::build(&sample(), &opt).unwrap();
        let parts = WriterOptions {
            merge_segments: 1,
            ..WriterOptions::default()
        };
        let mut w = Writer::new(&Snapshot::new(Arc::new(base)), parts);
        let mut folders = vec![ROOT];
        for (i, &(op, p, n, aux)) in ops.iter().enumerate() {
            let parent = folders[p as usize % folders.len()];
            // Some names are new to the dictionary, some are the sample's own.
            let name = if aux % 3 == 0 {
                format!("n{}-{}", n % 7, NAMES[n as usize % NAMES.len()])
            } else {
                NAMES[n as usize % NAMES.len()].to_string()
            };
            let extra = Attrs {
                created: aux as i64 - 100,
                accessed: if aux % 2 == 0 {
                    Attrs::UNKNOWN_TIME
                } else {
                    aux as i64
                },
                owner: aux as u32 % 3,
                flags: (aux >> 4) & 0b1_1110,
            };
            match op % 6 {
                0 => {
                    if let Ok(f) = w.put_folder_with(parent, name.as_bytes(), i as i64, &extra) {
                        folders.push(f);
                    }
                }
                1 | 2 => {
                    let _ = w.put_file_with(parent, name.as_bytes(), aux as u64, i as i64, &extra);
                }
                3 => {
                    w.remove(parent, name.as_bytes());
                }
                4 => {
                    let to = folders[aux as usize % folders.len()];
                    let other = NAMES[aux as usize % NAMES.len()];
                    let _ = w.rename(parent, name.as_bytes(), to, other.as_bytes());
                }
                _ => match aux % 4 {
                    0 => drop(w.merge()),
                    1 => drop(w.publish()),
                    _ => drop(w.merge_part()),
                },
            }
        }
        w.publish();
        Ok(w)
    }

    /// The dictionary rewrite by its definition, a whole build from the living entries: what
    /// `rewrite_names` must agree with byte for byte.
    fn rewrite_names_by_build(s: &Snapshot) -> Result<Snapshot, BuildError> {
        let view = s.view();
        let layout = view.layout();
        let dir = &s.tree.dir;
        let mut entries: Vec<EntryInput<'_>> = Vec::with_capacity(view.living() as usize);
        let mut extra: Vec<Attrs> = Vec::new();
        let keeps = !s.base.opt.attrs.is_empty();
        let mut of_entry: Vec<FolderId> = Vec::with_capacity(entries.capacity());
        // The entry that stands for each folder, by ID; the root has none.
        let mut entry_of = vec![NONE; dir.ids() as usize];
        for piece in s.tree.order.iter() {
            for k in 0..piece.len as u64 {
                let folder = layout.id_at(piece.pos + k);
                let parent = if folder == ROOT {
                    NO_PARENT
                } else {
                    entry_of[folder as usize]
                };
                debug_assert!(
                    folder == ROOT || parent != NONE,
                    "a folder comes after its parent in tree order"
                );
                for (name, at) in view.living_rows(folder) {
                    let (_, found) = view.row(at);
                    if let Some(f) = found.folder {
                        entry_of[f as usize] = entries.len() as u32;
                    }
                    of_entry.push(found.folder.unwrap_or(NONE));
                    entries.push(EntryInput {
                        parent,
                        name: view.name(name).borrowed().expect("raw names"),
                        is_dir: found.is_dir,
                        size: found.size,
                        modified: found.modified,
                    });
                    if keeps {
                        extra.push(found.extra);
                    }
                }
            }
        }
        let ids = GivenIds {
            of_entry: OfEntry::Each(&of_entry),
            bound: dir.ids(),
        };
        let extra = keeps.then_some(extra.as_slice());
        let base = Base::build_with(
            &entries,
            extra,
            Some(ids),
            s.base.next_generation,
            &s.base.opt,
        )?;
        let mut next = Snapshot::new(Arc::new(base));
        next.version = s.version + 1;
        next.mark = s.mark.clone();
        next.listed = s.listed.clone();
        next.sizes = s.sizes.clone();
        Ok(next)
    }

    fn rewrite_case(
        attrs: u8,
        segment_rows: usize,
        ops: &[(u8, u8, u8, u8)],
    ) -> Result<(), TestCaseError> {
        let w = changed_writer(attrs, segment_rows, ops)?;
        let s = w.work.clone();
        let want = rewrite_names_by_build(&s).unwrap();
        let got = rewrite_names(&s).unwrap();
        prop_assert_eq!(same_base(&got.base, &want.base), Ok(()));
        prop_assert_eq!(got.version, want.version);
        crate::validate::validate_snapshot(&got).map_err(TestCaseError::fail)?;
        Ok(())
    }

    /// The children of every folder by ID, in name order, with all that is kept of each.
    #[allow(clippy::type_complexity)]
    fn children(s: &Snapshot) -> Vec<(FolderId, Vec<(u32, Found)>)> {
        (0..s.tree.dir.ids())
            .filter(|&id| s.tree.dir.get(id).is_some())
            .map(|id| {
                let rows = s.living_rows(id).into_iter();
                (id, rows.map(|(name, at)| (name, s.row(at).1)).collect())
            })
            .collect()
    }

    /// The plan goes through the tree in order, keeps only segments nothing changed, and
    /// leaves no small stretch beside a segment it keeps.
    fn check_plan(s: &Snapshot, steps: &[Step]) -> Result<(), TestCaseError> {
        let changed = changed_segments(s);
        let pieces: Vec<Piece> = steps
            .iter()
            .map(|step| match *step {
                Step::Keep(k) => s.base.segments[k].piece(k),
                Step::Write(p) | Step::Join(p) => p,
            })
            .collect();
        prop_assert_eq!(pieces, s.tree.order.iter().collect::<Vec<_>>());
        for stretch in steps.split(|step| match *step {
            Step::Keep(k) => {
                assert!(!changed[k], "segment {k} changed");
                true
            }
            Step::Join(p) => {
                assert!(!changed[place_of(p.pos) as usize], "it joins unchanged");
                false
            }
            Step::Write(_) => false,
        }) {
            let written = stretch.iter().filter_map(Step::written);
            let rows: usize = written.map(|p| rows_of(s, p)).sum();
            let alone = stretch.is_empty() || stretch.len() == steps.len();
            prop_assert!(alone || rows * 2 >= s.base.opt.segment_rows);
        }
        Ok(())
    }

    /// The folders a merge that `began` has left to write, or to join.
    fn left_of(s: &Snapshot, began: Began) -> usize {
        let pieces = s.tree.order.iter().filter(|p| began.holds(s, p));
        pieces.map(|p| p.len as usize).sum()
    }

    /// The next part of a merge of `s` that `began`, checked against what it was made from.
    fn checked_part(
        s: &Snapshot,
        began: Began,
        rows: usize,
    ) -> Result<Option<Part>, TestCaseError> {
        let steps = plan_steps(s);
        check_plan(s, &steps)?;
        let range = next_part(s, &steps, began, rows);
        let Some(part) = merge_part(s, began, rows).unwrap() else {
            prop_assert!(range.is_empty());
            return Ok(None);
        };
        let got = &part.snapshot;
        crate::validate::validate_snapshot(got).map_err(TestCaseError::fail)?;
        prop_assert_eq!(got.version, s.version + 1);
        prop_assert_eq!(children(got), children(s));
        let order = in_tree_order(&got.view());
        prop_assert_eq!(&order, &in_tree_order(&s.view()));

        // Every segment the part did not write is there as it was, unless nothing of it is left.
        let fresh = |seg: &Segment| seg.generation >= s.base.next_generation;
        for old in s.base.segments.iter().zip(0u32..) {
            let rest = steps.iter().enumerate().any(|(i, step)| match step {
                Step::Keep(k) => *k == old.1 as usize,
                Step::Write(p) | Step::Join(p) => !range.contains(&i) && place_of(p.pos) == old.1,
            });
            let there = got.base.segments.iter().any(|g| Arc::ptr_eq(g, old.0));
            prop_assert_eq!(there, rest, "segment {}", old.1);
        }

        // The new ones are numbered in order and hinted as a build does.
        let mut subtree = vec![0u32; got.tree.dir.ids() as usize];
        for &id in order.iter().rev() {
            subtree[id as usize] += 1;
            let parent = got.tree.dir.get(id).expect("a living folder").parent;
            if parent != NONE {
                subtree[parent as usize] += subtree[id as usize];
            }
        }
        let written: Vec<&Arc<Segment>> = got.base.segments.iter().filter(|g| fresh(g)).collect();
        prop_assert_eq!(written.is_empty(), range.is_empty());
        for (i, seg) in written.iter().enumerate() {
            prop_assert_eq!(seg.generation, s.base.next_generation + i as u64);
            prop_assert_eq!(seg.name_bound, s.view().name_count());
            let hints = seg.folder_ids.iter().map(|id| subtree[id as usize]);
            prop_assert!(seg.hint.iter().eq(hints));
        }
        // Those between two segments kept are all about as large as each other and as
        // `segment_rows`.
        let segment_rows = s.base.opt.segment_rows;
        let pieces: Vec<Option<&Arc<Segment>>> = got
            .tree
            .order
            .iter()
            .map(|p| {
                got.base
                    .segments
                    .get(place_of(p.pos) as usize)
                    .filter(|g| fresh(g))
            })
            .collect();
        let stretches = || pieces.split(|g| g.is_none()).filter(|g| !g.is_empty());
        for written in stretches() {
            let written: Vec<&Arc<Segment>> = written.iter().flatten().copied().collect();
            let living: usize = written.iter().map(|g| g.rows() as usize).sum();
            let count = ((living + segment_rows / 2) / segment_rows).max(1);
            let each = living.div_ceil(count);
            prop_assert!(written.len() <= count);
            for seg in &written[..written.len() - 1] {
                let before_last = seg.first_row.get(seg.folders() as usize - 1) as usize;
                prop_assert!(before_last < each && seg.rows() as usize >= each);
            }
        }
        prop_assert_eq!(stretches().flatten().count(), written.len());
        prop_assert_eq!(
            got.base.next_generation,
            s.base.next_generation + written.len() as u64
        );

        // A part ends near `rows`: past it by less than as much again and one piece, or by a
        // rest of the stretch too small for a part of its own.
        let pieces = || steps[range.clone()].iter();
        let taken = |step: &Step| step.written().map_or(0, |p| rows_of(s, p));
        let last = pieces().map(taken).max().unwrap_or(0);
        prop_assert!(pieces().map(taken).sum::<usize>() <= 2 * rows + last + segment_rows / 2);
        // It leaves less to write than there was, and the next one finds that.
        if let Some(next) = part.next {
            prop_assert!(left_of(got, next) < left_of(s, began));
            let steps = plan_steps(got);
            prop_assert!(!next_part(got, &steps, next, rows).is_empty());
        }
        Ok(Some(part))
    }

    fn merge_case(
        attrs: u8,
        segment_rows: usize,
        part_rows: usize,
        ops: &[(u8, u8, u8, u8)],
    ) -> Result<(), TestCaseError> {
        let w = changed_writer(attrs, segment_rows, ops)?;
        let s = w.work.clone();
        let Some(mut part) = checked_part(&s, Began::at(&s), part_rows)? else {
            prop_assert!(!changed_segments(&s).contains(&true));
            return Ok(());
        };
        while let Some(began) = part.next {
            part = checked_part(&part.snapshot, began, part_rows)?.expect("there is more");
        }
        // The delta is empty, and the base says all there is.
        let got = &part.snapshot;
        prop_assert!(got.runs.is_empty());
        prop_assert!(got.dead.iter().all(|d| d.count() == 0));
        prop_assert_eq!(got.tree.new_folders.len(), 0);
        prop_assert!(got.tree.dir == got.base.tree.dir);
        prop_assert!(got.tree.order.iter().eq(got.base.tree.order.iter()));
        prop_assert_eq!(got.tree.order.pieces(), got.base.segments.len());
        prop_assert!(checked_part(got, Began::at(got), part_rows)?.is_none());
        Ok(())
    }

    proptest::proptest! {
        #![proptest_config(testkit::config(256))]
        /// A merge changes where entries are, not what they are, after every part of it; it
        /// keeps the segments its plan keeps, and what it leaves at the end is a base alone.
        #[test]
        fn a_merge_keeps_every_entry_whatever_its_parts(
            attrs in 0u8..32,
            segment_rows in 1usize..8,
            part_rows in 1usize..40,
            ops in proptest::collection::vec(
                (0u8..6, proptest::num::u8::ANY, proptest::num::u8::ANY, proptest::num::u8::ANY),
                0..60,
            ),
        ) {
            merge_case(attrs, segment_rows, part_rows, &ops)?;
        }

        /// The streaming rewrite gives the base a whole build of the living entries gives, byte
        /// for byte: the same dictionary, segments, hints, directory and order map.
        #[test]
        fn a_rewrite_is_the_build_of_the_living_entries(
            attrs in 0u8..32,
            segment_rows in 1usize..8,
            ops in proptest::collection::vec(
                (0u8..6, proptest::num::u8::ANY, proptest::num::u8::ANY, proptest::num::u8::ANY),
                0..60,
            ),
        ) {
            rewrite_case(attrs, segment_rows, &ops)?;
        }
    }

    /// Changes between the parts of a merge, to a segment it wrote and in folders made before
    /// it, do not send it back: here to a folder of more files than a part writes.
    #[test]
    fn a_merge_ends_though_folders_are_made_behind_it() {
        let names: Vec<String> = (0..400).map(|i| format!("n{i:03}")).collect();
        let entry = |parent: usize, name: usize, is_dir| EntryInput {
            parent: parent as u32,
            name: names[name].as_bytes(),
            is_dir,
            size: 0,
            modified: 0,
        };
        // Ten folders of 20 folders of 5 files; one also has 300 files of its own.
        let mut all: Vec<_> = (0..10).map(|i| entry(NONE as usize, i, true)).collect();
        all.extend((0..200).map(|i| entry(i / 20, i % 20, true)));
        all.extend((0..1000).map(|i| entry(10 + i / 5, i % 5, false)));
        all.extend((0..300).map(|i| entry(3, 100 + i, false)));
        let cut = BuildOptions {
            segment_rows: 100,
            ..BuildOptions::default()
        };
        let base = Base::build(&all, &cut).unwrap();
        let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
        let tops: Vec<_> = (0..10)
            .map(|i| w.resolve(&[names[i].as_bytes()]).unwrap())
            .collect();
        for &f in &tops {
            w.put_file(f, b"new", 1, 1).unwrap();
        }
        w.merge_part().unwrap();
        let mut parts = 1;
        while w.merging() {
            w.put_folder(ROOT, format!("a{parts}").as_bytes(), 0)
                .unwrap();
            w.put_file(tops[3], format!("x{parts}").as_bytes(), 1, 1)
                .unwrap();
            w.merge_part();
            parts += 1;
        }
        assert!(parts > 3 && parts <= 13, "{parts} parts of 13 segments");
        // And the next merge takes what came meanwhile.
        let merged = w.merge().unwrap();
        assert_eq!(merged.stats().run_rows, 0);
        assert_eq!(merged.rows(), 1510 + 10 + 2 * (parts - 1));
    }

    /// New folders made after a part used the new-folder table up take numbers that were taken
    /// when the merge began; they do not send it back all the same.
    #[test]
    fn a_merge_ends_though_the_new_folder_table_fills_again() {
        let base = Base::build(&sample(), &cut(20, 2)).unwrap();
        let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
        let tops = ["b", "c", "d", "e"].map(|n| w.put_folder(ROOT, n.as_bytes(), 0).unwrap());
        for (f, files) in tops.into_iter().zip([300, 60, 60, 60]) {
            for i in 0..files {
                w.put_file(f, format!("f{i}").as_bytes(), 1, 1).unwrap();
            }
        }
        w.merge().unwrap();
        for i in 0..8 {
            w.put_folder(ROOT, format!("a{i}").as_bytes(), 0).unwrap();
        }
        for f in tops {
            w.put_file(f, b"new", 1, 1).unwrap();
        }
        w.merge_part().unwrap();
        assert_eq!(
            w.work.tree.new_folders.len(),
            0,
            "used up by the first part"
        );
        let mut parts = 1;
        while w.merging() {
            w.put_folder(ROOT, format!("a-{parts}").as_bytes(), 0)
                .unwrap();
            w.put_file(tops[0], format!("x{parts}").as_bytes(), 1, 1)
                .unwrap();
            w.merge_part();
            parts += 1;
            assert!(parts < 100, "it does not end");
        }
    }

    #[test]
    fn a_folder_removed_whole_leaves_no_segment_behind() {
        let mut w = writer(1);
        let segments = w.publish().map_or(0, |s| s.base.segments.len());
        assert_eq!(segments, 0);
        w.remove(ROOT, b"docs");
        w.remove(ROOT, b"src");
        w.remove(ROOT, b"empty");
        let merged = w.merge().unwrap();
        crate::validate::validate_snapshot(&merged).unwrap();
        assert_eq!(merged.folders(), 1);
        assert_eq!(merged.rows(), 3);
        assert_eq!(merged.base.segments.len(), 1);
    }
}
