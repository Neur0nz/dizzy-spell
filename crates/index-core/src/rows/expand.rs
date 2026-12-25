//! Looking the rows of a name up in the name-to-entries lists.

use super::exec::{Exec, FolderAt};
use super::query::Kind;
use super::runs::DeltaRow;
use super::sink::{Collect, Packed, Sink};
use crate::base::Span;
use crate::tree::{number_of, pos};
use crate::view::{Hit, RowRef};
use std::borrow::Cow;

/// Up to this many spans, a name's rows are always put in tree order by stepping through the
/// spans: an index whose order map is a few pieces, as after a build, never takes the other path.
/// Set from the moves part of the changes benchmark; it only chooses between two paths that
/// give the same rows.
const STEP_SPANS: usize = 64;

impl<'a> Exec<'a> {
    /// The base rows of name `id` in scope that pass the filter, tagged with their places and
    /// sorted: the alternative to stepping through the spans.
    fn tagged(&self, id: u32) -> Vec<DeltaRow> {
        let order = &self.layout.tree.order;
        let mut out = Vec::new();
        for (s, seg) in self.base.segments.iter().enumerate() {
            for &r in self.lookup(s, id).iter() {
                if self.view.is_dead(s as u32, r) || !self.filter.passes(seg, r as usize) {
                    continue;
                }
                let local = seg.folder_of_row(r);
                let Some(loc) = order.locate(pos(s as u32, local as u32)) else {
                    continue;
                };
                if let Some((a, b)) = self.stretch {
                    if loc.place < a || loc.place >= b {
                        continue;
                    }
                }
                if !self.within_admits(seg.folder_ids.get(local), id) {
                    continue;
                }
                let piece_row = seg.first_row.get(number_of(loc.piece.pos) as usize);
                let g = loc.piece_g + (r - piece_row) as u64;
                out.push(DeltaRow {
                    place: ((g as u128) << 32 | 0xFFFF_FFFF) << 64,
                    hit: Hit::of(RowRef::Base(s as u32, r)).0,
                    value: self.base_value(seg, r, id),
                    name: id,
                });
            }
        }
        out.sort_unstable_by_key(|d| d.place);
        out
    }

    /// Hand the sink every matching row that carries name `id`, in tree order: the base rows
    /// span by span with the run rows merged in by place.
    pub(super) fn expand<I: Packed>(&self, id: u32, sink: &mut Sink<I>) {
        // A folder query skips names no living folder has (the directory counts folders per
        // name), without reading their lists.
        if self.filter.kind == Kind::Folders && self.view.tree.dir.folders_named(id) == 0 {
            return;
        }
        let need_place = !matches!(sink.collect, Collect::Window(_));
        // Stepping searches the name's rows once per span; tagging builds a place per row and
        // sorts. Step when the spans are no more than the rows, as on an index whose order map
        // is a few pieces; tag when moves have cut it into many.
        let steps = self.opt.piece_steps
            && (self.spans.len() <= STEP_SPANS || self.spans.len() as u64 <= self.base_rows_of(id));
        if self.view.runs.is_empty() && steps {
            self.expand_plain(id, need_place, sink);
            return;
        }
        let delta = self.delta_named(id);
        // Tagging and sorting puts the base rows in order whatever the spans; it applies when
        // the scope is ranges or there is none, and the order map is on.
        let tag =
            !steps && self.plain.is_none() && !self.tests_scope() && !self.base.segments.is_empty();
        if tag || !delta.is_empty() {
            let mut rows = if tag {
                self.tagged(id)
            } else {
                self.stepped(id)
            };
            if !delta.is_empty() {
                rows.extend(delta);
                rows.sort_unstable_by_key(|d| d.place);
            }
            for d in rows {
                if sink.wants_rows() {
                    self.offer(sink, d.value, d.place, d.hit);
                } else {
                    sink.count(1);
                }
            }
            return;
        }
        self.expand_plain(id, need_place, sink);
    }

    /// The base rows of name `id`, span by span, with no run rows to merge.
    fn expand_plain<I: Packed>(&self, id: u32, need_place: bool, sink: &mut Sink<I>) {
        if !self.filter.any() && !self.tests_scope() && !sink.wants_rows() {
            // Counting only: the dead rows in each slice are tested one by one.
            for sp in &self.spans {
                let rows = self.slice(sp, id);
                let living = match self.view.dead(sp.seg) {
                    None => rows.len(),
                    Some(d) => rows.iter().filter(|&&r| !d.get(r)).count(),
                };
                sink.count(living as u64);
            }
            return;
        }
        // The loop with what is the same for every row decided once: whether any row of the
        // segment is dead, whether the scope is tested row by row, and whether the sink is a
        // window, which needs neither a key nor a place.
        let test_scope = self.tests_scope();
        for sp in &self.spans {
            let rows = self.slice(sp, id);
            if rows.is_empty() {
                continue;
            }
            let seg = &self.base.segments[sp.seg as usize];
            let dead = self.view.dead(sp.seg);
            let mut at = FolderAt::new();
            for &r in rows.iter() {
                if dead.is_some_and(|d| d.get(r))
                    || (test_scope
                        && !(self.in_scope_at(sp, r, &mut at) && self.base_row_admits(seg, r, id)))
                    || !self.filter.passes(seg, r as usize)
                {
                    continue;
                }
                if !sink.wants_rows() {
                    sink.count(1);
                    continue;
                }
                let hit = (sp.seg as u64) << 32 | r as u64;
                if !need_place {
                    sink.offer(0, 0, hit);
                    continue;
                }
                let value = self.base_value(seg, r, id);
                if !self.may_enter(sink, value, hit) {
                    // It cannot enter the window: counted, with no place built.
                    sink.count(1);
                    continue;
                }
                self.offer(sink, value, self.place(sp, r), hit);
            }
        }
    }

    /// The rows of name `id` in segment `s`.
    #[inline]
    fn lookup(&self, s: usize, id: u32) -> Cow<'_, [u32]> {
        self.base.segments[s].postings.rows_near(id, &self.hints[s])
    }

    /// The base rows of name `id`, living or dead, in every segment.
    fn base_rows_of(&self, id: u32) -> u64 {
        (0..self.base.segments.len())
            .map(|s| {
                let p = &self.base.segments[s].postings;
                p.count_near(id, &self.hints[s]) as u64
            })
            .sum()
    }

    /// The rows of name `id` in a span's segment that lie in the span.
    #[inline]
    fn slice(&self, sp: &Span, id: u32) -> Cow<'_, [u32]> {
        let seg = &self.base.segments[sp.seg as usize];
        let hi = if sp.b < seg.rows() { sp.b } else { u32::MAX };
        seg.postings
            .rows_within_near(id, &self.hints[sp.seg as usize], sp.a, hi)
    }

    /// The matching base rows of name `id`, span by span.
    fn stepped(&self, id: u32) -> Vec<DeltaRow> {
        let mut out = Vec::new();
        for sp in &self.spans {
            let rows = self.slice(sp, id);
            if rows.is_empty() {
                continue;
            }
            let seg = &self.base.segments[sp.seg as usize];
            let dead = self.view.dead(sp.seg);
            let mut at = FolderAt::new();
            for &r in rows.iter() {
                if dead.is_some_and(|d| d.get(r))
                    || !self.in_scope_at(sp, r, &mut at)
                    || !self.base_row_admits(seg, r, id)
                    || !self.filter.passes(seg, r as usize)
                {
                    continue;
                }
                out.push(DeltaRow {
                    place: self.place(sp, r),
                    hit: Hit::of(RowRef::Base(sp.seg, r)).0,
                    value: self.base_value(seg, r, id),
                    name: id,
                });
            }
        }
        out
    }
}
