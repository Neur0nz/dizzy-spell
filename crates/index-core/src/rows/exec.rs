//! What every step of one query shares: sort keys, places in tree order and scope tests.

use super::filter::Filter;
use super::labels::LabelRanks;
use super::plan::{Rank, Visit};
use super::query::{Order, QueryWatch, RowOptions, SortKey};
use super::runs::DeltaRow;
use super::sink::{Packed, Sink};
use crate::attr::Attrs;
use crate::base::{Base, Layout, Segment, Span, FLAG_DIR};
use crate::tree::{number_of, place_of, FolderId, NONE};
use crate::view::{Hit, RowRef, View};
use crate::within::FolderSet;
use std::cell::{Cell, OnceCell};
use std::collections::HashMap;

/// The numbers `a..b`, ascending or descending.
pub(super) fn span(a: usize, b: usize, backwards: bool) -> impl Iterator<Item = usize> {
    (a..b).map(move |i| if backwards { a + b - 1 - i } else { i })
}

/// Tree order from parents and names alone: the plain layer of the order map. Every living
/// folder is ranked by comparing paths; a row's place is its folder's rank and its name's.
pub(super) struct PlainOrder {
    /// For each folder ID, its rank in tree order.
    pub(super) rank: Vec<u32>,
}

impl PlainOrder {
    pub(super) fn new(view: &View<'_>) -> PlainOrder {
        let layout = view.layout();
        let order = layout.plain_order(&|id| view.name(id));
        let mut rank = vec![NONE; layout.tree.dir.ids() as usize];
        for (i, id) in order.into_iter().enumerate() {
            rank[id as usize] = i as u32;
        }
        PlainOrder { rank }
    }
}

/// The rows of a segment in one folder, `start..end`, and whether they are in scope: what
/// `Exec::in_scope_at` keeps between rows. Empty to begin with.
pub(super) struct FolderAt {
    start: u32,
    end: u32,
    inside: bool,
}

impl FolderAt {
    pub(super) fn new() -> FolderAt {
        FolderAt {
            start: 1,
            end: 0,
            inside: false,
        }
    }
}

/// How a scope is tested row by row, when it is not applied as ranges of rows.
#[derive(Clone, Copy)]
pub(super) enum ScopeTest {
    /// The row's folder is at a place in `s..e`.
    Places(u64, u64),
    /// The row's folder is this folder or lies beneath it, by following parents.
    Plain(FolderId),
}

/// What every step of one query needs.
pub(super) struct Exec<'a> {
    pub(super) base: &'a Base,
    pub(super) view: View<'a>,
    pub(super) layout: Layout<'a>,
    pub(super) filter: Filter,
    pub(super) order: Order,
    pub(super) opt: &'a RowOptions,
    /// The base rows to visit: the scope's ranges in tree order when the scope is applied as
    /// ranges, else every range of the tree; with the order map off, every segment in order.
    pub(super) spans: Vec<Span>,
    /// The scope's ranges of positions, when the scope is applied as ranges: run rows keyed in
    /// them are the run rows in scope.
    pub(super) scope_ranges: Option<Vec<(u64, u64)>>,
    /// The scope as places, when the order map is on.
    pub(super) stretch: Option<(u64, u64)>,
    /// The scope, when each row's folder has to be tested against it.
    pub(super) scope_test: Option<ScopeTest>,
    /// The query's folder set, which each row's folder is tested against.
    pub(super) within: Option<&'a FolderSet>,
    /// With `SortKey::Label`, unless the query only counts: the labels' ranks.
    pub(super) labels: Option<&'a LabelRanks>,
    /// With `run_ranked`: each row's sort key, from its handle, in place of tree order's 0.
    pub(super) rank: Option<&'a Rank<'a>>,
    /// With `run_visit`: called with each matching row, which is then only counted.
    pub(super) visit: Option<&'a Visit<'a>>,
    pub(super) watch: Option<&'a QueryWatch>,
    /// With the order map off, tree order from parents and names.
    pub(super) plain: Option<PlainOrder>,
    /// The matching run rows by name, gathered once when names are looked up without
    /// `run_names`.
    pub(super) by_name: OnceCell<HashMap<u32, Vec<DeltaRow>>>,
    /// What `blocks_left` answers, listed once for the plan and the walk.
    pub(super) left: OnceCell<(Vec<(u32, u32)>, u64)>,
    /// Per segment, where the last postings lookup ended: names are looked up in name order,
    /// so a sparse list is searched from there.
    pub(super) hints: Vec<Cell<u32>>,
}

impl<'a> Exec<'a> {
    /// The sort key of a row from its value in the key column.
    #[inline]
    pub(super) fn key(&self, value: u64) -> u64 {
        if self.order.descending {
            !value
        } else {
            value
        }
    }

    /// Whether a row could enter the sink, judged by its key alone, so that a row that cannot
    /// costs no place: false only when enough rows with better keys are kept. In tree
    /// order every key is 0, unless `run_ranked` keys the rows (`rank`). Equivalence: as
    /// `Sink::would_take`, a row whose key is worse than the worst kept cannot enter, whatever
    /// its place.
    #[inline]
    pub(super) fn may_enter<I: Packed>(&self, sink: &Sink<I>, value: u64, hit: u64) -> bool {
        match (self.order.key, self.rank) {
            (SortKey::Tree, None) => true,
            (SortKey::Tree, Some(rank)) => sink.would_take(rank(Hit(hit))),
            _ => sink.would_take(self.key(value)),
        }
    }

    /// Whether no further row can change the answer, or it is no longer wanted.
    #[inline]
    pub(super) fn done<I: Packed>(&self, sink: &Sink<I>) -> bool {
        sink.done() || self.watch.is_some_and(QueryWatch::stopped)
    }

    /// Offer a row: its key from `value`, or for tree order from its place.
    #[inline]
    pub(super) fn offer<I: Packed>(&self, sink: &mut Sink<I>, value: u64, place: u128, hit: u64) {
        if let Some(visit) = self.visit {
            visit(Hit(hit));
            sink.count(1);
            return;
        }
        if self.order.key == SortKey::Tree {
            let place = if self.order.descending { !place } else { place };
            let key = match self.rank {
                Some(rank) => rank(Hit(hit)),
                None => 0,
            };
            sink.offer(key, place, hit);
        } else {
            sink.offer(self.key(value), place, hit);
        }
    }

    /// The place of local row `r` of the span's segment.
    #[inline]
    pub(super) fn place(&self, sp: &Span, r: u32) -> u128 {
        match &self.plain {
            None => (((sp.g + (r - sp.a)) as u128) << 32 | 0xFFFF_FFFF) << 64,
            Some(plain) => {
                let seg = &self.base.segments[sp.seg as usize];
                let folder = seg.folder_ids.get(seg.folder_of_row(r));
                (plain.rank[folder as usize] as u128) << 64
                    | self.view.rank(seg.name_ids.get(r as usize)) as u128
            }
        }
    }

    /// Whether rows are tested one by one against the scope or the folder set: whether the
    /// spans and the scope's ranges may hold rows outside them.
    #[inline]
    pub(super) fn tests_scope(&self) -> bool {
        self.scope_test.is_some() || self.within.is_some()
    }

    /// Whether a row in `folder` named by ID `name` passes the folder set, if any
    /// (`FolderSet::admits`). The name is read only for a set that tests rows.
    #[inline]
    pub(super) fn within_admits(&self, folder: FolderId, name: u32) -> bool {
        match self.within {
            None => true,
            Some(set) if set.tests_rows() => set.admits(folder, &self.view.name(name)),
            Some(set) => set.contains(folder),
        }
    }

    /// Whether base row `r` of `seg`, named by ID `name`, passes the folder set's row test
    /// (`FolderSet::tests_rows`). Its folder is tested by `in_scope`, once per folder.
    #[inline]
    pub(super) fn base_row_admits(&self, seg: &Segment, r: u32, name: u32) -> bool {
        match self.within {
            Some(set) if set.tests_rows() => set.admits(
                seg.folder_ids.get(seg.folder_of_row(r)),
                &self.view.name(name),
            ),
            _ => true,
        }
    }

    /// `in_scope` for rows taken in ascending order within one span: the answer is kept for
    /// the folder the last row lay in, so the folder is looked up and tested once per folder
    /// rather than once per row. Equivalence: rows `start..end` of a segment lie in one folder.
    #[inline]
    pub(super) fn in_scope_at(&self, sp: &Span, r: u32, at: &mut FolderAt) -> bool {
        if r < at.start || r >= at.end {
            let seg = &self.base.segments[sp.seg as usize];
            let local = seg.folder_of_row(r);
            at.start = seg.first_row.get(local);
            at.end = if local + 1 < seg.first_row.len() {
                seg.first_row.get(local + 1)
            } else {
                u32::MAX
            };
            at.inside = self.in_scope(sp, r);
        }
        at.inside
    }

    /// Whether local row `r` of the span's segment lies in the scope and in the folder set.
    fn in_scope(&self, sp: &Span, r: u32) -> bool {
        if !self.tests_scope() {
            return true;
        }
        let seg = &self.base.segments[sp.seg as usize];
        let local = seg.folder_of_row(r);
        if let Some(set) = self.within {
            if !set.contains(seg.folder_ids.get(local)) {
                return false;
            }
        }
        let Some(test) = self.scope_test else {
            return true;
        };
        match test {
            // The span's folders are consecutive places from its first.
            ScopeTest::Places(a, b) => {
                let place = sp.place + (local as u32 - sp.folder) as u64;
                a <= place && place < b
            }
            ScopeTest::Plain(f) => self.layout.beneath_plain(seg.folder_ids.get(local), f),
        }
    }

    /// A copy of this plan for one lane of a walk (`walk_lanes`): the same filter, order and
    /// layout, with caches of its own, and no spans (the lane is handed its blocks).
    pub(super) fn lane(&self) -> Exec<'a> {
        Exec {
            base: self.base,
            view: self.view,
            layout: self.layout,
            filter: self.filter,
            order: self.order,
            opt: self.opt,
            spans: Vec::new(),
            scope_ranges: None,
            stretch: self.stretch,
            scope_test: self.scope_test,
            within: self.within,
            labels: self.labels,
            rank: self.rank,
            visit: self.visit,
            watch: self.watch,
            plain: None,
            by_name: OnceCell::new(),
            left: OnceCell::new(),
            hints: (0..self.base.segments.len())
                .map(|_| Cell::new(0))
                .collect(),
        }
    }

    /// The handle of the base row whose place has high half `hi`, as `Compact` keeps it.
    pub(super) fn compact_hit(&self, hi: u64) -> u64 {
        let hi = if self.order.key == SortKey::Tree && self.order.descending {
            !hi
        } else {
            hi
        };
        let g = hi >> 32;
        let (piece, g0) = self.layout.tree.order.locate_row(g);
        let s = place_of(piece.pos);
        let seg = &self.base.segments[s as usize];
        let row = seg.first_row.get(number_of(piece.pos) as usize) + (g - g0) as u32;
        Hit::of(RowRef::Base(s, row)).0
    }

    /// The value the sort key of base row `r` of `seg` is made from.
    #[inline]
    pub(super) fn base_value(&self, seg: &Segment, r: u32, id: u32) -> u64 {
        match self.order.key {
            SortKey::Tree => 0,
            SortKey::Name => self.view.rank(id),
            SortKey::Attr(attr) => seg.column(attr).get(r as usize),
            SortKey::Label(_) | SortKey::Flags => {
                self.flags_value(seg.flags.get(r as usize), || id)
            }
        }
    }

    /// The value the sort key of a row with these flags is made from, in an order by label or
    /// by flags. `name` gives the row's name ID; it is called only for a file's label, so that
    /// no name is read from disk for the others.
    #[inline]
    pub(super) fn flags_value(&self, flags: u8, name: impl FnOnce() -> u32) -> u64 {
        match self.labels {
            Some(labels) => labels.of(&self.view, flags & FLAG_DIR != 0, name),
            // By flags, or by label where only a count is asked and no value matters.
            None => (flags & Attrs::FLAG_BITS) as u64,
        }
    }
}
