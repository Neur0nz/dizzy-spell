//! Reading ahead the pages a query is about to need, when lists or name IDs are on disk.

use super::exec::{span, Exec};
use super::names::Names;
use super::query::{Kind, SortKey};
use super::sink::{Packed, Sink};
use crate::base::{Base, Segment};
use std::cell::Cell;

/// Queued names (with their weights) and the reads of their pages.
type Batch = (Vec<(u32, u64)>, Option<crate::pager::Reading>);

/// Reads ahead the lists of the names a query is about to expand, when the lists are on disk:
/// names are queued until their lists span `goal` pages, and those pages are read at once
/// (many in flight, `Pager::prefetch_start`) while the next names are queued; a batch is
/// expanded, from the cache, once the batch after it is queued and started (or the names run
/// out), so that reading one batch overlaps expanding the one before. The goal starts small,
/// so that a window filled by the first names reads little more than it needs, and doubles
/// up to `Pager::prefetch_room`, which also caps a batch. Equivalence: the names are expanded
/// in the order they come and the caller stops at the same name; only when pages are read
/// changes.
pub(super) struct Ahead<'e> {
    queued: Vec<(u32, u64)>,
    want: Vec<(&'e crate::pager::OnDisk, usize)>,
    /// The batch being read: its names, and its reads.
    reading: Option<Batch>,
    /// Whether a batch has been handed over: the first is read and handed over at once, so
    /// that a window the first names fill reads no batch beyond.
    pipelined: bool,
    goal: usize,
    room: usize,
    hints: Vec<Cell<u32>>,
}

impl<'e> Ahead<'e> {
    /// `None` when no list is on disk, read-ahead is off, or the query reads only part of a
    /// segment's lists (a scope): there reading whole lists ahead would read more than the
    /// query.
    pub(super) fn new(exec: &'e Exec<'_>) -> Option<Ahead<'e>> {
        let segs = &exec.base.segments;
        let disk = segs.iter().find_map(|g| g.postings.rows.disk())?;
        if !disk.pager().reads_ahead() {
            return None;
        }
        let whole = exec
            .spans
            .iter()
            .map(|sp| (sp.b - sp.a) as u64)
            .sum::<u64>()
            == segs.iter().map(|g| g.rows() as u64).sum::<u64>();
        if !whole {
            return None;
        }
        Some(Ahead {
            queued: Vec::new(),
            want: Vec::new(),
            reading: None,
            pipelined: false,
            goal: 8,
            room: disk.pager().prefetch_room().max(8),
            hints: segs.iter().map(|_| Cell::new(0)).collect(),
        })
    }

    /// Queue name `id` (of weight `w`); true when a batch is due: call `take`.
    pub(super) fn push(&mut self, exec: &'e Exec<'_>, id: u32, w: u64) -> bool {
        self.queued.push((id, w));
        // A name `expand` passes over without reading its lists.
        if exec.filter.kind == Kind::Folders && exec.view.tree.dir.folders_named(id) == 0 {
            return false;
        }
        for (g, hint) in exec.base.segments.iter().zip(&self.hints) {
            g.postings.pages_near(id, hint, &mut self.want);
        }
        self.want.len() >= self.goal
    }

    /// Start reading the queued names' pages, and hand over the batch before them, read. A
    /// batch reads at most `room` pages ahead, the first ones: one long list can span more
    /// pages than the cache holds, and the pages past those are read as the list is.
    pub(super) fn take(&mut self) -> Vec<(u32, u64)> {
        self.want.truncate(self.room);
        let started = match self.want.first() {
            Some(&(d, _)) => d.pager().prefetch_start(&mut self.want),
            None => None,
        };
        self.want.clear();
        self.goal = (self.goal * 2).min(self.room);
        let next = (std::mem::take(&mut self.queued), started);
        if !self.pipelined {
            self.pipelined = true;
            self.reading = Some(next);
            return self.done_reading(None);
        }
        self.done_reading(Some(next))
    }

    /// Every name queued, read: the last batches.
    pub(super) fn rest(&mut self) -> Vec<(u32, u64)> {
        let mut names = self.take();
        names.extend(self.done_reading(None));
        names
    }

    fn done_reading(&mut self, next: Option<Batch>) -> Vec<(u32, u64)> {
        match std::mem::replace(&mut self.reading, next) {
            Some((names, reading)) => {
                if let Some(r) = reading {
                    r.wait();
                }
                names
            }
            None => Vec::new(),
        }
    }
}

/// Reads ahead the name-ID pages a walk is about to test, when they are on disk: the blocks
/// still to come are listed in walk order, and the pages of the next blocks the walk will read
/// (those the range filters' headers and the sort key's bound so far leave) are read in
/// batches of `goal` pages, doubling up to `Pager::prefetch_room`; while the walk goes through
/// one batch, the next is being read. Equivalence: only when pages are read changes; the walk
/// tests the same rows.
pub(super) struct WalkAhead<'e> {
    /// (span, block) in walk order.
    order: Vec<(u32, u32)>,
    /// The next block the walk will reach; the first not read yet; the first not planned.
    at: usize,
    ready: usize,
    planned: usize,
    reading: Option<crate::pager::Reading>,
    /// Whether a batch was read before: the first is read alone, so that a walk the first
    /// blocks end reads no batch beyond.
    pipelined: bool,
    goal: usize,
    room: usize,
    want: Vec<(&'e crate::pager::OnDisk, usize)>,
    last: Option<(&'e crate::pager::OnDisk, usize)>,
    /// Whether the walk reads name IDs only for the rows it offers (no name test, name or
    /// label order): once the sink only counts, it reads none.
    offered_only: bool,
}

impl<'e> WalkAhead<'e> {
    /// `None` unless some block's name IDs are on disk, read-ahead is on, and the walk reads
    /// them: a name test, or an order made from names, and not names of folder rows taken from
    /// the directory (nor their labels, which take no name).
    pub(super) fn new(
        exec: &'e Exec<'_>,
        names: &Names<'_>,
        backwards: bool,
    ) -> Option<WalkAhead<'e>> {
        let segs = &exec.base.segments;
        let disk = segs.iter().find_map(|g| g.name_ids.disk())?;
        if !disk.pager().reads_ahead() {
            return None;
        }
        let reads = !matches!(names, Names::All)
            || matches!(exec.order.key, SortKey::Name | SortKey::Label(_));
        let from_dir = exec.opt.folder_rows && exec.filter.kind == Kind::Folders;
        if !reads || from_dir {
            return None;
        }
        let mut order = Vec::new();
        for si in span(0, exec.spans.len(), backwards) {
            let blocks = exec.blocks_of(&exec.spans[si], backwards);
            order.extend(blocks.map(|blk| (si as u32, blk as u32)));
        }
        Some(WalkAhead {
            order,
            at: 0,
            ready: 0,
            planned: 0,
            reading: None,
            pipelined: false,
            goal: 8,
            room: disk.pager().prefetch_room().max(8),
            want: Vec::new(),
            last: None,
            offered_only: matches!(names, Names::All),
        })
    }

    /// The walk reaches its next block: make sure its pages are read, and the next batch's
    /// are being read. False when the walk will read no more name IDs (a sink that only
    /// counts, and no name test): then read nothing ahead from here on.
    pub(super) fn reach<I: Packed>(&mut self, exec: &'e Exec<'_>, sink: &Sink<I>) -> bool {
        if self.offered_only && !sink.wants_rows() {
            return false;
        }
        let at = self.at;
        self.at += 1;
        if at < self.ready {
            return true;
        }
        if let Some(r) = self.reading.take() {
            r.wait();
            self.ready = self.planned;
        }
        if at >= self.ready {
            // Nothing read covers it (the first block, or the walk outran the plan).
            if let Some(r) = self.start(at, exec, sink) {
                r.wait();
            }
            self.ready = self.planned;
        }
        if std::mem::replace(&mut self.pipelined, true) {
            self.reading = self.start(self.planned, exec, sink);
        }
        true
    }

    /// Plan the blocks from `from` until `goal` pages, and start reading them.
    fn start<I: Packed>(
        &mut self,
        from: usize,
        exec: &'e Exec<'_>,
        sink: &Sink<I>,
    ) -> Option<crate::pager::Reading> {
        // The sort key's bound so far, as `walk_block` uses it.
        let bound = match exec.order.key {
            SortKey::Attr(_) if exec.opt.key_bounds && exec.plain.is_none() && sink.can_stop => {
                sink.bound()
            }
            _ => None,
        };
        let mut i = from;
        while i < self.order.len() && self.want.len() < self.goal {
            let (si, blk) = self.order[i];
            i += 1;
            let sp = &exec.spans[si as usize];
            let seg = &exec.base.segments[sp.seg as usize];
            let Some(d) = seg.name_ids.disk() else {
                continue;
            };
            let blk = blk as usize;
            if let (Some(bound), SortKey::Attr(attr)) = (bound, exec.order.key) {
                let (min, max) = seg.column(attr).block_range(blk);
                if exec.key(if exec.order.descending { max } else { min }) >= bound {
                    continue;
                }
            }
            if exec.opt.zone_maps && !exec.filter.may_hold(seg, blk) {
                continue;
            }
            let rows = exec.rows_in(sp, blk);
            use crate::pager::PER_PAGE;
            for p in rows.start as usize / PER_PAGE..=(rows.end as usize - 1) / PER_PAGE {
                want_page(&mut self.want, &mut self.last, d, p);
            }
        }
        self.planned = i;
        let r = match self.want.first() {
            Some(&(d, _)) => d.pager().prefetch_start(&mut self.want),
            None => None,
        };
        self.want.clear();
        self.goal = (self.goal * 2).min(self.room);
        r
    }
}

/// Ask for page `p` of `d` unless it is the page asked for last, in this batch or the one
/// before: a page that two blocks share is read ahead once (batches are waited for in order,
/// so it is cached when the later block is reached, unless evicted in between).
fn want_page<'e>(
    want: &mut Vec<(&'e crate::pager::OnDisk, usize)>,
    last: &mut Option<(&'e crate::pager::OnDisk, usize)>,
    d: &'e crate::pager::OnDisk,
    p: usize,
) {
    if last.is_none_or(|(l, q)| !std::ptr::eq(l, d) || q != p) {
        want.push((d, p));
        *last = Some((d, p));
    }
}

/// The rows of a `RowsAhead` batch, flat; each block's segment and end in them; their reads.
type RowsBatch = (Vec<u32>, Vec<(u32, usize)>, Option<crate::pager::Reading>);

/// Reads ahead the name-ID pages of rows a walk has already chosen, when they are on disk: a
/// walk that tests and counts every row a filter keeps (`filtered_tab_totals`) knows each
/// block's rows before it reads their names, so the pages of the next blocks' rows are read
/// at once, in batches of `goal` pages doubling up to a share of `Pager::prefetch_room` per
/// lane, while the rows of the batch before are counted. Only pages those rows are on are
/// read. Equivalence: the same rows are tested in the same order; only when pages are read
/// changes.
pub(super) struct RowsAhead<'e> {
    /// The queued rows, flat, and each block's segment and end in them.
    rows: Vec<u32>,
    blocks: Vec<(u32, usize)>,
    want: Vec<(&'e crate::pager::OnDisk, usize)>,
    last: Option<(&'e crate::pager::OnDisk, usize)>,
    /// The batch being read.
    reading: Option<RowsBatch>,
    goal: usize,
    room: usize,
}

impl<'e> RowsAhead<'e> {
    /// `None` unless some segment's name IDs are on disk and read-ahead is on. `lanes` walks
    /// share the room.
    pub(super) fn new(base: &'e Base, lanes: usize) -> Option<RowsAhead<'e>> {
        let disk = base.segments.iter().find_map(|g| g.name_ids.disk())?;
        let pager = disk.pager();
        if !pager.reads_ahead() {
            return None;
        }
        let room = (pager.prefetch_room() / lanes.max(1)).max(8);
        Some(RowsAhead {
            rows: Vec::new(),
            blocks: Vec::new(),
            want: Vec::new(),
            last: None,
            reading: None,
            goal: 8.min(room),
            room,
        })
    }

    /// Queue the rows `sel` of segment `s`, whose name IDs are on disk; true when a batch is
    /// due: call `take`.
    pub(super) fn push(&mut self, s: u32, seg: &'e Segment, sel: &[u32]) -> bool {
        self.rows.extend_from_slice(sel);
        self.blocks.push((s, self.rows.len()));
        let d = seg.name_ids.disk().expect("name IDs on disk");
        use crate::pager::PER_PAGE;
        for &r in sel {
            want_page(&mut self.want, &mut self.last, d, r as usize / PER_PAGE);
        }
        self.want.len() >= self.goal
    }

    /// Start reading the queued rows' pages, and hand the batch before them, read, to `f`
    /// block by block.
    pub(super) fn take(&mut self, f: &mut dyn FnMut(u32, &[u32])) {
        let started = match self.want.first() {
            Some(&(d, _)) => d.pager().prefetch_start(&mut self.want),
            None => None,
        };
        self.want.clear();
        self.goal = (self.goal * 2).min(self.room);
        let next = (
            std::mem::take(&mut self.rows),
            std::mem::take(&mut self.blocks),
            started,
        );
        if let Some((rows, blocks, reading)) = self.reading.replace(next) {
            if let Some(r) = reading {
                r.wait();
            }
            let mut from = 0;
            for (s, end) in blocks {
                f(s, &rows[from..end]);
                from = end;
            }
        }
    }

    /// Every block queued, read: the last batches.
    pub(super) fn rest(&mut self, f: &mut dyn FnMut(u32, &[u32])) {
        self.take(f);
        self.take(f);
    }
}
