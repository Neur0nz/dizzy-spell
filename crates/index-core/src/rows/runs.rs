//! The rows of runs, the changes since the base was built: tested, placed and merged.

use super::exec::{Exec, ScopeTest};
use super::filter::narrow;
use super::names::Names;
use super::query::SortKey;
use super::sink::{Packed, Sink};
use crate::attr::Ranges;
use crate::delta::Run;
use crate::tree::{number_of, Piece, PosRange};
use crate::view::{Hit, RowRef};
use std::collections::HashMap;
use std::ops::Range;

/// Rows of one block of a run, in scope, with the range tests its header leaves and the best
/// key any of them can have.
struct RunPart {
    best: u64,
    k: usize,
    rows: Range<u32>,
    ranges: Ranges,
}

/// A matching row of a run, ready to offer: its place, its handle, and the value its sort key
/// is made from.
#[derive(Clone, Copy, Debug)]
pub(super) struct DeltaRow {
    pub(super) place: u128,
    pub(super) hit: u64,
    pub(super) value: u64,
    pub(super) name: u32,
}

/// The run rows a walk in tree order merges in, in the walk's direction.
pub(super) enum Pending<'d> {
    /// Every matching run row in scope with its place built, sorted in the walk's direction,
    /// and whether the walk goes backwards. The plain path.
    Sorted(&'d [DeltaRow], bool),
    /// Merged piece by piece as the walk reaches each piece.
    Merged(Box<Merge<'d>>),
}

/// Whether place `a` comes before place `b` in a walk in this direction. Two places are never
/// equal: a run row's and a base row's differ in their folder part.
#[inline]
pub(super) fn before(a: u128, b: u128, backwards: bool) -> bool {
    if backwards {
        a > b
    } else {
        a < b
    }
}

impl Pending<'_> {
    /// The next run row, when it comes before `limit` in the walk's direction; with no limit,
    /// the next run row.
    pub(super) fn take_before(
        &mut self,
        exec: &Exec<'_>,
        names: &Names<'_>,
        limit: Option<u128>,
    ) -> Option<DeltaRow> {
        match self {
            Pending::Sorted(rows, backwards) => {
                let d = *rows.first()?;
                if limit.is_some_and(|x| !before(d.place, x, *backwards)) {
                    return None;
                }
                *rows = &rows[1..];
                Some(d)
            }
            Pending::Merged(m) => m.take_before(exec, names, limit),
        }
    }

    /// How many run rows are left.
    pub(super) fn count_rest(&mut self, exec: &Exec<'_>, names: &Names<'_>) -> u64 {
        match self {
            Pending::Sorted(rows, _) => rows.len() as u64,
            Pending::Merged(m) => m.count_rest(exec, names),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How many pieces merges have opened on this thread, for tests of how lazy they are.
    pub(super) static OPENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many run rows have been tested one by one while kept by key on this thread, for
    /// tests of the blocks passed over.
    pub(super) static TESTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The matching run rows of a walk in tree order, merged lazily. A piece's run rows are read
/// only when the walk reaches the piece; within it, each run's rows are already in place order
/// (by folder position, which within a piece is tree order, then by name), so the runs are
/// merged by comparing positions and name ranks, and a row's place is built from the piece
/// only when the row is taken. No order-map lookup and no sort.
pub(super) struct Merge<'d> {
    /// The scope's pieces still to open, in the walk's direction.
    pieces: std::iter::Peekable<Box<dyn Iterator<Item = PosRange> + 'd>>,
    backwards: bool,
    /// The piece open now, and for each run its rows in that piece not yet looked at.
    open: Option<PosRange>,
    rows: Vec<Range<u32>>,
    /// The next matching row, found and not yet taken.
    next: Option<DeltaRow>,
    /// How many rows have been taken.
    taken: u64,
}

impl<'d> Merge<'d> {
    pub(super) fn new(exec: &Exec<'d>, backwards: bool) -> Merge<'d> {
        let order = &exec.layout.tree.order;
        let (a, b) = exec.stretch.unwrap_or((0, order.folders()));
        let pieces: Box<dyn Iterator<Item = PosRange> + 'd> = if exec.view.runs.is_empty() {
            Box::new(std::iter::empty())
        } else if backwards {
            Box::new(order.ranges_rev(a, b))
        } else {
            Box::new(order.ranges(a, b))
        };
        Merge {
            pieces: pieces.peekable(),
            backwards,
            open: None,
            rows: Vec::new(),
            next: None,
            taken: 0,
        }
    }

    /// Whether a piece may hold a row before `limit` in the walk's direction. A run row's
    /// place starts with the tree index of the base row it precedes, which within a piece lies
    /// from the piece's first base row to just after its last.
    fn reached(p: &PosRange, limit: Option<u128>, backwards: bool) -> bool {
        let Some(x) = limit else {
            return true;
        };
        if backwards {
            let g = p.piece_g + p.piece.rows as u64;
            let last = p.place + p.len as u64 - 1;
            (((g as u128) << 32 | last as u128) << 64 | u64::MAX as u128) > x
        } else {
            (((p.piece_g as u128) << 32 | p.place as u128) << 64) < x
        }
    }

    /// Find the next matching row unless one is held, opening pieces only while they may hold
    /// a row before `limit`.
    fn fill(&mut self, exec: &Exec<'_>, names: &Names<'_>, limit: Option<u128>) {
        while self.next.is_none() {
            if let Some(p) = self.open {
                if let Some(d) = self.take_from(exec, names, &p) {
                    self.next = Some(d);
                    return;
                }
                self.open = None;
            }
            match self.pieces.peek() {
                Some(p) if Merge::reached(p, limit, self.backwards) => {}
                _ => return,
            }
            let p = self.pieces.next().expect("a piece was peeked");
            #[cfg(test)]
            OPENED.with(|n| n.set(n.get() + 1));
            self.rows.clear();
            let end = p.pos + p.len as u64;
            self.rows.extend(
                exec.view
                    .runs
                    .iter()
                    .map(|(run, _)| run.rows_in(p.pos, end)),
            );
            self.open = Some(p);
        }
    }

    /// The next matching row of the open piece `p`, in the walk's direction.
    fn take_from(&mut self, exec: &Exec<'_>, names: &Names<'_>, p: &PosRange) -> Option<DeltaRow> {
        let runs = exec.view.runs;
        loop {
            // The run whose next row comes first: by position, then by name rank.
            let mut best: Option<(usize, u64, u64)> = None;
            for (k, r) in self.rows.iter().enumerate() {
                if r.is_empty() {
                    continue;
                }
                let run = &runs[k].0;
                let i = if self.backwards { r.end - 1 } else { r.start } as usize;
                let key = (run.parent[i], exec.view.rank(run.name[i]));
                let first = best.is_none_or(|(_, parent, rank)| {
                    if self.backwards {
                        key > (parent, rank)
                    } else {
                        key < (parent, rank)
                    }
                });
                if first {
                    best = Some((k, key.0, key.1));
                }
            }
            let (k, parent, rank) = best?;
            let r = &mut self.rows[k];
            let i = if self.backwards {
                r.end -= 1;
                r.end
            } else {
                r.start += 1;
                r.start - 1
            };
            // The stretch's pieces are in the scope; the folder set is tested here.
            let outside =
                !exec.within_admits(exec.layout.id_at(parent), runs[k].0.name[i as usize]);
            if outside || !exec.run_row_passes(k, i, names) {
                continue;
            }
            let run = &runs[k].0;
            let place = p.place + (parent - p.pos);
            return Some(DeltaRow {
                place: exec.place_in(parent, rank, place, p.piece, p.piece_g),
                hit: Hit::of(RowRef::Run(k as u32, i)).0,
                value: exec.delta_value(run, i, run.name[i as usize]),
                name: run.name[i as usize],
            });
        }
    }

    fn take_before(
        &mut self,
        exec: &Exec<'_>,
        names: &Names<'_>,
        limit: Option<u128>,
    ) -> Option<DeltaRow> {
        self.fill(exec, names, limit);
        let d = self.next?;
        if limit.is_some_and(|x| !before(d.place, x, self.backwards)) {
            return None;
        }
        self.next = None;
        self.taken += 1;
        Some(d)
    }

    /// How many matching rows are left, without building their places. With no scope that is
    /// every matching run row less those taken, counted in one pass over each run; under a
    /// scope, the rows of the pieces not yet opened are counted piece by piece.
    fn count_rest(&mut self, exec: &Exec<'_>, names: &Names<'_>) -> u64 {
        // A row passes when it matches and lies in the folder set; the stretch's pieces are
        // in the scope.
        let passes = |k: usize, i: u32| {
            exec.run_row_passes(k, i, names) && {
                let run = &exec.view.runs[k].0;
                exec.within_admits(
                    exec.layout.id_at(run.parent[i as usize]),
                    run.name[i as usize],
                )
            }
        };
        if exec.stretch.is_none() {
            let all: u64 = (0..exec.view.runs.len())
                .map(|k| {
                    let rows = 0..exec.view.runs[k].0.len();
                    rows.filter(|&i| passes(k, i)).count() as u64
                })
                .sum();
            return all - self.taken;
        }
        let mut n = self.next.take().is_some() as u64;
        let mut count = |k: usize, rows: Range<u32>| {
            n += rows.filter(|&i| passes(k, i)).count() as u64;
        };
        if self.open.take().is_some() {
            for (k, r) in self.rows.drain(..).enumerate() {
                count(k, r);
            }
        }
        for p in self.pieces.by_ref() {
            let end = p.pos + p.len as u64;
            for (k, (run, _)) in exec.view.runs.iter().enumerate() {
                count(k, run.rows_in(p.pos, end));
            }
        }
        n
    }
}

impl<'a> Exec<'a> {
    /// The place of a run row under the folder at `parent` with name `name`: just before the
    /// base row it would precede, then by folder and name.
    fn delta_place(&self, parent: u64, name: u32) -> u128 {
        let rank = self.view.rank(name);
        if let Some(plain) = &self.plain {
            let folder = self.layout.id_at(parent);
            return (plain.rank[folder as usize] as u128) << 64 | rank as u128;
        }
        let loc = self
            .layout
            .tree
            .order
            .locate(parent)
            .expect("a run row's folder is in the order map");
        self.place_in(parent, rank, loc.place, loc.piece, loc.piece_g)
    }

    /// The place of a run row with name rank `rank` under the folder at position `parent`,
    /// which lies at place `place` in `piece`, whose first base row has tree index `piece_g`.
    #[inline]
    fn place_in(&self, parent: u64, rank: u64, place: u64, piece: Piece, piece_g: u64) -> u128 {
        let next = match self.layout.run(parent) {
            None => piece_g,
            Some((s, a, b)) => {
                let seg = &self.base.segments[s];
                let slot =
                    seg.name_ids
                        .range(a as usize, b as usize)
                        .partition_point(|&d| self.view.rank(d) < rank) as u32;
                let piece_row = seg.first_row.get(number_of(piece.pos) as usize);
                piece_g + (a + slot - piece_row) as u64
            }
        };
        ((next as u128) << 32 | place as u128) << 64 | rank as u128
    }

    /// The value the sort key of row `i` of a run is made from.
    fn delta_value(&self, run: &Run, i: u32, name: u32) -> u64 {
        match self.order.key {
            SortKey::Tree => 0,
            SortKey::Name => self.view.rank(name),
            SortKey::Attr(attr) => run.values(attr)[i as usize],
            SortKey::Label(_) | SortKey::Flags => self.flags_value(run.flags[i as usize], || name),
        }
    }

    /// Whether a run row keyed by `parent` and named `name` lies in the scope and in the
    /// folder set.
    fn delta_in_scope(&self, parent: u64, name: u32) -> bool {
        if !self.within_admits(self.layout.id_at(parent), name) {
            return false;
        }
        match self.scope_test {
            None => true,
            Some(ScopeTest::Places(a, b)) => {
                let place = self
                    .layout
                    .tree
                    .order
                    .locate(parent)
                    .expect("a run row's folder is in the order map")
                    .place;
                a <= place && place < b
            }
            Some(ScopeTest::Plain(f)) => self.layout.beneath_plain(self.layout.id_at(parent), f),
        }
    }

    /// The living rows of run `k` keyed in the scope, as ranges of rows.
    fn run_rows_in_scope(&self, k: usize) -> Vec<Range<u32>> {
        let run = &self.view.runs[k].0;
        match &self.scope_ranges {
            None => std::iter::once(0..run.len()).collect(),
            Some(ranges) => ranges
                .iter()
                .map(|&(a, b)| run.rows_in(a, b))
                .filter(|r| !r.is_empty())
                .collect(),
        }
    }

    /// A run row that passes the filter, the scope and the name test, ready to offer.
    fn delta_row(&self, k: usize, i: u32, names: &Names<'_>) -> Option<DeltaRow> {
        let run = &self.view.runs[k].0;
        let name = run.name[i as usize];
        let parent = run.parent[i as usize];
        if !self.run_row_passes(k, i, names) || !self.delta_in_scope(parent, name) {
            return None;
        }
        Some(DeltaRow {
            place: self.delta_place(parent, name),
            hit: Hit::of(RowRef::Run(k as u32, i)).0,
            value: self.delta_value(run, i, name),
            name,
        })
    }

    /// Whether row `i` of run `k` is living and passes the filter and the name test. The scope
    /// is not tested.
    #[inline]
    fn run_row_passes(&self, k: usize, i: u32, names: &Names<'_>) -> bool {
        let (run, dead) = &self.view.runs[k];
        !dead.get(i) && self.filter.passes_run(run, i) && names.test(run.name[i as usize])
    }

    /// Every matching run row in scope, sorted by place.
    pub(super) fn delta_rows(&self, names: &Names<'_>) -> Vec<DeltaRow> {
        let mut out = Vec::new();
        for k in 0..self.view.runs.len() {
            for rows in self.run_rows_in_scope(k) {
                out.extend(rows.filter_map(|i| self.delta_row(k, i, names)));
            }
        }
        out.sort_unstable_by_key(|d| d.place);
        out
    }

    /// The matching run rows in scope that carry name `id`, sorted by place. With `run_names`
    /// each run's name ordering is searched; without, every run row in scope is filtered once
    /// and grouped by name.
    pub(super) fn delta_named(&self, id: u32) -> Vec<DeltaRow> {
        if self.view.runs.is_empty() {
            return Vec::new();
        }
        let all = Names::All;
        if self.opt.run_names {
            let mut out = Vec::new();
            for k in 0..self.view.runs.len() {
                let run = &self.view.runs[k].0;
                for &i in run.rows_named(id) {
                    let parent = run.parent[i as usize];
                    let keyed_in_scope = self
                        .scope_ranges
                        .as_ref()
                        .is_none_or(|r| r.iter().any(|&(a, b)| a <= parent && parent < b));
                    if keyed_in_scope {
                        out.extend(self.delta_row(k, i, &all));
                    }
                }
            }
            out.sort_unstable_by_key(|d| d.place);
            return out;
        }
        let grouped = self.by_name.get_or_init(|| {
            let mut map: HashMap<u32, Vec<DeltaRow>> = HashMap::new();
            for d in self.delta_rows(&all) {
                map.entry(d.name).or_default().push(d);
            }
            map
        });
        grouped.get(&id).cloned().unwrap_or_default()
    }

    /// Offer every matching run row in scope, building a row's place only when the sink could
    /// take it. With `run_headers` each block of a run is first judged by its header.
    pub(super) fn offer_runs<I: Packed>(&self, names: &mut Names<'_>, sink: &mut Sink<I>) {
        let ranges = self.filter.ranges;
        names.refill();
        if !self.opt.run_headers {
            for k in 0..self.view.runs.len() {
                for rows in self.run_rows_in_scope(k) {
                    self.offer_run_rows(k, rows, &ranges, names, sink);
                }
            }
            return;
        }
        // The blocks of the run rows in scope that the range filters leave, each with the best
        // key any of its rows can have, and the range tests its header leaves to the rows.
        // Equivalence: a block passed over holds no row that passes the range filters, and a
        // range test dropped is one that every row of the block passes.
        let by_key = matches!(self.order.key, SortKey::Attr(_));
        let mut parts: Vec<RunPart> = Vec::new();
        for k in 0..self.view.runs.len() {
            let run = &self.view.runs[k].0;
            for rows in self.run_rows_in_scope(k) {
                let mut i = rows.start;
                while i < rows.end {
                    let b = run.block_of(i);
                    let end = run.block_rows_of(b).end.min(rows.end);
                    let mut part = RunPart {
                        best: 0,
                        k,
                        rows: i..end,
                        ranges,
                    };
                    i = end;
                    if !narrow(&mut part.ranges, |attr| run.block_range(b, attr)) {
                        continue;
                    }
                    let (min, max) = match self.order.key {
                        SortKey::Attr(attr) => run.block_range(b, attr),
                        // Only an attribute has headers.
                        _ => (0, 0),
                    };
                    part.best = self.key(if self.order.descending { max } else { min });
                    parts.push(part);
                }
            }
        }
        // Sorted by size or time, the blocks go best first, so that the worst key the window
        // keeps falls early. A block whose best key is worse than that can put no row in the
        // window: its rows are counted without being offered, or, when the total is not
        // counted, it and every block after it are passed over. Equivalence: the rows kept by
        // key and the total do not depend on the order in which rows are offered, and a row
        // whose key is worse than the worst kept cannot enter.
        if by_key {
            parts.sort_by_key(|p| p.best);
        }
        for p in parts {
            if self.done(sink) {
                break;
            }
            let out_of_reach = by_key && sink.bound().is_some_and(|bound| p.best > bound);
            if out_of_reach && sink.can_stop {
                break;
            }
            if out_of_reach {
                let n = self.count_run_rows(p.k, p.rows, &p.ranges, names);
                sink.count(n);
            } else {
                self.offer_run_rows(p.k, p.rows, &p.ranges, names, sink);
            }
        }
    }

    /// Whether row `i` of run `k` is living, of the kind asked for, inside these ranges, of a
    /// matching name and in the scope.
    #[inline]
    fn run_row_matches(&self, k: usize, i: u32, ranges: &Ranges, names: &Names<'_>) -> bool {
        #[cfg(test)]
        TESTED.with(|n| n.set(n.get() + 1));
        let (run, dead) = &self.view.runs[k];
        !dead.get(i)
            && self.filter.passes_run_in(run, i, ranges)
            && names.test(run.name[i as usize])
            && self.delta_in_scope(run.parent[i as usize], run.name[i as usize])
    }

    /// How many rows of run `k` in `rows` match, with these range tests.
    fn count_run_rows(
        &self,
        k: usize,
        rows: Range<u32>,
        ranges: &Ranges,
        names: &Names<'_>,
    ) -> u64 {
        rows.filter(|&i| self.run_row_matches(k, i, ranges, names))
            .count() as u64
    }

    /// Offer the matching rows of run `k` in `rows`, with these range tests, in run order.
    fn offer_run_rows<I: Packed>(
        &self,
        k: usize,
        rows: Range<u32>,
        ranges: &Ranges,
        names: &Names<'_>,
        sink: &mut Sink<I>,
    ) {
        let run = &self.view.runs[k].0;
        for i in rows {
            if !self.run_row_matches(k, i, ranges, names) {
                continue;
            }
            if !sink.wants_rows() {
                sink.count(1);
                continue;
            }
            let name = run.name[i as usize];
            let value = self.delta_value(run, i, name);
            let hit = Hit::of(RowRef::Run(k as u32, i)).0;
            if !self.may_enter(sink, value, hit) {
                sink.count(1);
                continue;
            }
            let place = self.delta_place(run.parent[i as usize], name);
            self.offer(sink, value, place, hit);
        }
    }
}
