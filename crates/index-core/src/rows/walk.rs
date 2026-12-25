//! Walking the rows of the spans, block by block.

use super::ahead::WalkAhead;
use super::exec::{span, Exec, FolderAt};
use super::names::Names;
use super::query::{Kind, SortKey};
use super::runs::{before, DeltaRow, Merge, Pending};
use super::sink::{Collect, Packed, Sink};
use crate::attr::Attr;
use crate::base::Span;
use crate::chunks::IdSet;
use crate::column::Column;
use crate::view::{Hit, RowRef};
use std::ops::Range;

/// How many blocks the headers leave are decoded to estimate what part of their rows a range
/// filter keeps.
const ZONE_SAMPLE: usize = 32;

/// Rows in the blocks a walk tests, per lane it is split into (`Exec::walk_lanes`): about a
/// third of a millisecond of filter tests on one core, several times a thread's start.
const WALK_LANE_ROWS: usize = if cfg!(test) { 64 } else { 1 << 18 };

/// What a walk carries from block to block.
struct Walk<'d> {
    backwards: bool,
    /// The run rows not taken yet.
    pending: Pending<'d>,
    /// The run rows that come before the last row of the block being walked.
    early: Vec<DeltaRow>,
    /// The block's rows still passing.
    sel: Vec<u32>,
    /// The block's values of the sort column.
    vals: Vec<u64>,
}

impl<'d> Walk<'d> {
    fn new(block_rows: usize, backwards: bool, pending: Pending<'d>) -> Self {
        Self {
            backwards,
            pending,
            early: Vec::new(),
            sel: Vec::with_capacity(block_rows),
            vals: Vec::with_capacity(block_rows),
        }
    }
}

impl<'a> Exec<'a> {
    /// The blocks that hold rows of a span, in order or in reverse.
    pub(super) fn blocks_of(&self, sp: &Span, backwards: bool) -> impl Iterator<Item = usize> {
        let block_rows = self.base.opt.block_rows;
        let (a, b) = (sp.a as usize, sp.b as usize);
        span(a / block_rows, (b - 1) / block_rows + 1, backwards)
    }

    /// The rows of a span in block `blk`.
    #[inline]
    pub(super) fn rows_in(&self, sp: &Span, blk: usize) -> Range<u32> {
        let block_rows = self.base.opt.block_rows;
        let (a, b) = (sp.a as usize, sp.b as usize);
        a.max(blk * block_rows) as u32..b.min((blk + 1) * block_rows) as u32
    }

    /// The blocks a walk has to test, as (span, block) in tree order, and their rows in the
    /// spans: with `zone_maps`, those whose headers overlap every range of the filter.
    fn blocks_left(&self) -> &(Vec<(u32, u32)>, u64) {
        self.left.get_or_init(|| {
            let (mut left, mut rows) = (Vec::new(), 0u64);
            for (si, sp) in self.spans.iter().enumerate() {
                let seg = &self.base.segments[sp.seg as usize];
                for blk in self.blocks_of(sp, false) {
                    if !self.opt.zone_maps || self.filter.may_hold(seg, blk) {
                        left.push((si as u32, blk as u32));
                        rows += self.rows_in(sp, blk).len() as u64;
                    }
                }
            }
            (left, rows)
        })
    }

    /// For the filter's ranges, from block headers and a sample: how many rows a walk tests
    /// (the base rows of the spans in blocks whose headers overlap every range, and every run
    /// row), and what part of the base rows among them passes, estimated from up to
    /// `ZONE_SAMPLE` of those blocks spread evenly. Dead rows are counted as living.
    pub(super) fn zone_estimate(&self) -> (u64, f64) {
        let block_rows = self.base.opt.block_rows;
        let ranged: Vec<(Attr, u64, u64)> = Attr::ALL
            .into_iter()
            .zip(&self.filter.ranges)
            .filter_map(|(attr, r)| r.map(|(lo, hi)| (attr, lo, hi)))
            .collect();
        let (left, rows) = self.blocks_left();
        let (mut seen, mut passed) = (0u64, 0u64);
        let mut vals: Vec<u64> = Vec::with_capacity(block_rows);
        let mut pass: Vec<bool> = Vec::with_capacity(block_rows);
        for &(si, blk) in left.iter().step_by(left.len().div_ceil(ZONE_SAMPLE).max(1)) {
            let sp = &self.spans[si as usize];
            let seg = &self.base.segments[sp.seg as usize];
            let blk = blk as usize;
            let r = self.rows_in(sp, blk);
            pass.clear();
            pass.resize(r.len(), true);
            for &(attr, lo, hi) in &ranged {
                seg.column(attr).decode_block(blk, &mut vals);
                let from = r.start as usize - blk * block_rows;
                for (p, &v) in pass.iter_mut().zip(&vals[from..]) {
                    *p &= lo <= v && v <= hi;
                }
            }
            seen += r.len() as u64;
            passed += pass.iter().filter(|&&p| p).count() as u64;
        }
        let runs: u64 = self.view.runs.iter().map(|(run, _)| run.len() as u64).sum();
        // A sample with no passing row says the part is below one in what was seen.
        let part = if seen == 0 {
            1.0
        } else {
            (passed as f64).max(0.5) / seen as f64
        };
        (rows + runs, part)
    }

    /// Replace the contents of `vals` with the values of block `blk` of `column`, in row order:
    /// by one block decode, or with `block_decode` off by reading each value on its own.
    fn block_values(&self, column: &Column, blk: usize, vals: &mut Vec<u64>) {
        if self.opt.block_decode {
            column.decode_block(blk, vals);
            return;
        }
        let block_rows = column.block_rows();
        let rows = blk * block_rows..column.len().min((blk + 1) * block_rows);
        vals.clear();
        vals.extend(rows.map(|i| column.get(i)));
    }

    /// Walk the spans in order, or in reverse, and hand the matching rows to the sink. The
    /// matching run rows are merged in by place when the sink takes rows in order, and offered
    /// after the walk otherwise.
    pub(super) fn walk<I: Packed>(
        &self,
        names: &mut Names<'_>,
        backwards: bool,
        sink: &mut Sink<I>,
    ) {
        let in_order = matches!(sink.collect, Collect::Window(_));
        // Rows kept by key need no order: with `key_bounds` they are offered after the walk as
        // they come, and only a row that could enter the window has its place built.
        // Equivalence: the rows kept by key and the total do not depend on the order in which
        // rows are offered.
        let bounded = !in_order && self.opt.key_bounds;
        // Rows taken in order need the run rows in place order. With `delta_merge` they are
        // merged in piece by piece as the walk reaches each piece. Equivalence: the merge gives
        // the matching run rows in scope in the order of their places, as sorting them does.
        let lazy = in_order && self.opt.delta_merge;
        let mut delta = if bounded || lazy {
            Vec::new()
        } else {
            let delta = self.delta_rows(names);
            names.refill();
            delta
        };
        if backwards {
            delta.reverse();
        }
        let pending = if lazy {
            Pending::Merged(Box::new(Merge::new(self, backwards)))
        } else {
            Pending::Sorted(&delta, backwards)
        };
        let mut walk = Walk::new(self.base.opt.block_rows, backwards, pending);
        let mut ahead = WalkAhead::new(self, names, backwards);
        let split = ahead.is_none() && (bounded || !sink.wants_rows()) && !self.done(sink);
        if !(split && self.walk_lanes(names, sink)) {
            'spans: for si in span(0, self.spans.len(), backwards) {
                let sp = &self.spans[si];
                for blk in self.blocks_of(sp, backwards) {
                    if self.done(sink) {
                        break 'spans;
                    }
                    if ahead.as_mut().is_some_and(|w| !w.reach(self, sink)) {
                        // Pages still being read land in the cache; nothing waits for them.
                        ahead = None;
                    }
                    self.walk_block(sp, blk, names, &mut walk, sink);
                }
            }
        }
        if bounded {
            self.offer_runs(names, sink);
            return;
        }
        // The run rows after the last base row; once the sink takes no more, only their count.
        while !self.done(sink) && sink.wants_rows() {
            match walk.pending.take_before(self, names, None) {
                Some(d) => self.offer(sink, d.value, d.place, d.hit),
                None => break,
            }
        }
        if !self.done(sink) {
            if lazy {
                names.refill();
            }
            sink.count(walk.pending.count_rest(self, names));
        }
    }

    /// Walk the base blocks of the spans on threads of their own, when the blocks whose
    /// headers overlap the filter's ranges hold enough rows to pay for the threads: each lane
    /// takes an equal share of those blocks, in tree order, into a sink of its own, which the
    /// caller's sink then takes in (`Sink::absorb`). Only for a sink whose rows do not have to
    /// arrive in order (kept by key, or only counted), with names that every lane can test on
    /// its own. False, with nothing done, when the walk is better left on this thread.
    /// Equivalence: every block is walked once, by `walk_block`, with the same tests; the
    /// rows kept by key and the count do not depend on the order rows are offered in. A lane
    /// passes over blocks its own bound rules out (`key_bounds`): those rows cannot be among
    /// the best of all lanes either.
    fn walk_lanes<I: Packed>(&self, names: &mut Names<'_>, sink: &mut Sink<I>) -> bool {
        if !self.opt.walk_lanes || self.plain.is_some() || self.spans.is_empty() {
            return false;
        }
        let block_rows = self.base.opt.block_rows;
        let (blocks, rows) = self.blocks_left();
        let rows = *rows as usize;
        let lanes = (rows / WALK_LANE_ROWS).min(crate::search::split_lanes());
        if lanes < 2 {
            return false;
        }
        // Names every lane can test: a set. Direct tests have a budget shared by the
        // walk; one that the rows here would run out of is spent on a scan now instead.
        if let Names::Direct { left, found, .. } = names {
            if found.get().is_none() && rows <= left.get() {
                return false;
            }
            names.settle();
        }
        let shared: Option<&IdSet> = match names {
            Names::All => None,
            Names::Set(set) => Some(set),
            Names::Shared(set) => Some(set),
            Names::Direct { .. } => unreachable!("settled above"),
        };
        let spans = &self.spans[..];
        let per_lane = blocks.len().div_ceil(lanes);
        let jobs = blocks.chunks(per_lane).map(|part| {
            let exec = self.lane();
            let mut lane_sink = sink.lane();
            move || {
                let mut names = match shared {
                    None => Names::All,
                    Some(set) => Names::Shared(set),
                };
                let mut walk = Walk::new(block_rows, false, Pending::Sorted(&[], false));
                for &(si, blk) in part {
                    if exec.done(&lane_sink) {
                        break;
                    }
                    let sp = &spans[si as usize];
                    exec.walk_block(sp, blk as usize, &mut names, &mut walk, &mut lane_sink);
                }
                lane_sink
            }
        });
        for lane in crate::par::run_all(jobs.collect::<Vec<_>>()) {
            sink.absorb(lane);
        }
        true
    }

    /// How many lanes `walk_lanes` would split a walk of `rows` rows into, for the planner:
    /// one when the walk is not split (switch off, tree order from parents and names, or the
    /// row side on disk, where the walk reads ahead on one thread instead).
    pub(super) fn walk_lanes_for(&self, rows: u64) -> usize {
        if self.opt.walk_lanes
            && self.plain.is_none()
            && self
                .base
                .segments
                .iter()
                .all(|g| g.name_ids.disk().is_none())
        {
            return (rows as usize / WALK_LANE_ROWS).clamp(1, crate::search::split_lanes());
        }
        let _ = rows;
        1
    }

    /// The rows of a span in block `blk`.
    fn walk_block<I: Packed>(
        &self,
        sp: &Span,
        blk: usize,
        names: &mut Names<'_>,
        walk: &mut Walk<'_>,
        sink: &mut Sink<I>,
    ) {
        let backwards = walk.backwards;
        let Walk {
            pending,
            early,
            sel,
            vals,
            ..
        } = walk;
        let seg = &self.base.segments[sp.seg as usize];
        let first = blk * self.base.opt.block_rows;
        let key_column = match self.order.key {
            SortKey::Attr(attr) => Some(seg.column(attr)),
            // Only an attribute has a column with headers.
            _ => None,
        };
        // Whether the block's header shows that none of its rows can enter the window. A walk
        // that collects by key goes forwards in tree order and offers run rows after it, so
        // every row kept so far comes before these, and a row here that only ties the worst
        // key kept stays out too. With the order map off the walk is not in tree order and
        // the bound is not used.
        let mut out_of_reach = false;
        if let (Some(column), true, None) = (key_column, self.opt.key_bounds, &self.plain) {
            if let Some(bound) = sink.bound() {
                let (min, max) = column.block_range(blk);
                let best = self.key(if self.order.descending { max } else { min });
                out_of_reach = best >= bound;
            }
        }
        if out_of_reach && sink.can_stop {
            // The rows need not even be counted.
            return;
        }
        let rows = self.rows_in(sp, blk);
        let dead = self.view.dead(sp.seg);
        self.filter.select(seg, dead, blk, rows, self.opt, sel);
        if sel.is_empty() {
            return;
        }
        if self.tests_scope() {
            let mut at = FolderAt::new();
            sel.retain(|&r| self.in_scope_at(sp, r, &mut at));
        }
        // Names last: with `Names::Direct` they are the dearest test, so run it on the fewest
        // rows.
        if !sel.is_empty() {
            let folders = (self.opt.folder_rows && self.filter.kind == Kind::Folders)
                .then_some(&self.base.tree.dir);
            names.retain(seg, sel, folders);
        }
        // A folder set's row test needs each row's name: after the name test, on the fewest.
        if let Some(set) = self.within.filter(|s| s.tests_rows()) {
            let mut c = seg.name_ids.cursor();
            sel.retain(|&r| {
                let id = c.get(r as usize);
                set.admits(
                    seg.folder_ids.get(seg.folder_of_row(r)),
                    &self.view.name(id),
                )
            });
        }
        if sel.is_empty() {
            return;
        }
        // A sink that takes no more rows only counts them, and run rows are counted after the
        // walk whatever their places.
        if out_of_reach || !sink.wants_rows() {
            sink.count(sel.len() as u64);
            return;
        }
        let hit = |r: u32| Hit::of(RowRef::Base(sp.seg, r)).0;
        match self.order.key {
            SortKey::Tree => {
                // In a window, the run rows that come before the block's last row are taken
                // once, and merged in below by comparing places. With none, no place is needed.
                early.clear();
                if matches!(sink.collect, Collect::Window(_)) {
                    let last = sel[if backwards { 0 } else { sel.len() - 1 }];
                    let end = self.place(sp, last);
                    while let Some(d) = pending.take_before(self, names, Some(end)) {
                        early.push(d);
                    }
                    if early.is_empty() {
                        for i in span(0, sel.len(), backwards) {
                            sink.offer(0, 0, hit(sel[i]));
                        }
                        return;
                    }
                }
                let mut early: &[DeltaRow] = early;
                for i in span(0, sel.len(), backwards) {
                    // Ranked by `run_ranked`, a row that cannot enter the window is counted
                    // with no place built. Run rows are merged in only into a window, which
                    // takes every row, so none waits here to come before it.
                    if early.is_empty() && !self.may_enter(sink, 0, hit(sel[i])) {
                        sink.count(1);
                        continue;
                    }
                    let place = self.place(sp, sel[i]);
                    while let Some(d) = early.first().filter(|d| before(d.place, place, backwards))
                    {
                        if sink.wants_rows() {
                            self.offer(sink, d.value, d.place, d.hit);
                        } else {
                            sink.count(1);
                        }
                        early = &early[1..];
                    }
                    if sink.wants_rows() {
                        self.offer(sink, 0, place, hit(sel[i]));
                    } else {
                        sink.count(1);
                    }
                }
            }
            SortKey::Name => {
                let mut c = seg.name_ids.cursor();
                for &r in sel.iter() {
                    let value = self.view.rank(c.get(r as usize));
                    if sink.would_take(self.key(value)) {
                        self.offer(sink, value, self.place(sp, r), hit(r));
                    } else {
                        sink.count(1);
                    }
                }
            }
            SortKey::Label(_) | SortKey::Flags => {
                let mut c = seg.name_ids.cursor();
                for &r in sel.iter() {
                    let flags = seg.flags.get(r as usize);
                    let value = self.flags_value(flags, || c.get(r as usize));
                    if sink.would_take(self.key(value)) {
                        self.offer(sink, value, self.place(sp, r), hit(r));
                    } else {
                        sink.count(1);
                    }
                }
            }
            SortKey::Attr(_) => {
                let column = key_column.expect("an attribute has a column");
                self.block_values(column, blk, vals);
                for &r in sel.iter() {
                    let value = vals[r as usize - first];
                    if sink.would_take(self.key(value)) {
                        self.offer(sink, value, self.place(sp, r), hit(r));
                    } else {
                        sink.count(1);
                    }
                }
            }
        }
    }
}
