//! The segments and the order map read together: which rows and folders lie where in the tree.

use super::{Segment, Tree};
use crate::fold::cmp_folded;
use crate::tree::{number_of, place_of, FolderId, PosRange, NEW, NONE};
use std::sync::Arc;

/// The segments and a tree together: what answers questions about folders.
#[derive(Clone, Copy)]
pub(crate) struct Layout<'a> {
    pub(crate) segs: &'a [Arc<Segment>],
    pub(crate) tree: &'a Tree,
}

impl<'a> Layout<'a> {
    /// The ID of the folder at a position.
    #[inline]
    pub(crate) fn id_at(&self, p: u64) -> FolderId {
        match place_of(p) {
            NEW => *self
                .tree
                .new_folders
                .get(number_of(p) as usize)
                .expect("a position in the new-folder table"),
            s => self.segs[s as usize].folder_ids.get(number_of(p) as usize),
        }
    }

    /// A folder's base rows, as its segment and local rows. `None` for a folder in the
    /// new-folder table, which has none.
    #[inline]
    pub(crate) fn run(&self, p: u64) -> Option<(usize, u32, u32)> {
        match place_of(p) {
            NEW => None,
            s => {
                let seg = &self.segs[s as usize];
                let i = number_of(p) as usize;
                Some((s as usize, seg.first_row.get(i), seg.first_row.get(i + 1)))
            }
        }
    }

    /// The base rows of a range of positions, as its segment, local rows, and the tree index of
    /// its first row. `None` for a range with no base rows.
    #[inline]
    pub(crate) fn span(&self, r: &PosRange) -> Option<Span> {
        let s = place_of(r.pos);
        if s == NEW {
            return None;
        }
        let seg = &self.segs[s as usize];
        let i = number_of(r.pos) as usize;
        let (a, b) = (seg.first_row.get(i), seg.first_row.get(i + r.len as usize));
        let piece_row = seg.first_row.get(number_of(r.piece.pos) as usize);
        (a < b).then(|| Span {
            seg: s,
            a,
            b,
            g: (r.piece_g + (a - piece_row) as u64) as u32,
            place: r.place,
            folder: i as u32,
        })
    }

    /// The stretch length a build recorded for the folder at `p`.
    pub(crate) fn hint(&self, p: u64) -> Option<u32> {
        match place_of(p) {
            NEW => None,
            s => Some(self.segs[s as usize].hint.get(number_of(p) as usize)),
        }
    }

    /// The place of a living, placed folder.
    #[inline]
    pub(crate) fn place(&self, id: FolderId) -> Option<u64> {
        let e = self.tree.dir.get(id)?;
        Some(self.tree.order.locate(e.pos)?.place)
    }

    /// Whether the folder at place `x` is the folder `f` at place `s` or lies beneath it,
    /// answered by following parents and stopping at `f` or at a place before `s`.
    fn inside(&self, x: u64, s: u64, f: FolderId) -> bool {
        if x == s {
            return true;
        }
        let mut id = self.id_at(self.tree.order.at(x));
        loop {
            let e = self
                .tree
                .dir
                .get(id)
                .expect("a folder in the order map exists");
            if e.parent == f {
                return true;
            }
            if e.parent == NONE {
                return false;
            }
            match self.place(e.parent) {
                Some(p) if p > s => id = e.parent,
                _ => return false,
            }
        }
    }

    /// The places `s..e` of folder `f` and everything beneath it: its stretch of tree order.
    /// With `use_hint` the search starts from the stretch length the build recorded and checks
    /// it with two probes; the hint is never trusted.
    pub(crate) fn stretch(&self, f: FolderId, use_hint: bool) -> Option<(u64, u64)> {
        let e = self.tree.dir.get(f)?;
        let s = self.tree.order.locate(e.pos)?.place;
        let n = self.tree.order.folders();
        let inside = |x: u64| x < n && self.inside(x, s, f);
        let hint = self
            .hint(e.pos)
            .filter(|_| use_hint)
            .map(|h| h.max(1) as u64);
        let (mut lo, mut hi);
        match hint {
            Some(h) if inside(s + h - 1) => {
                if !inside(s + h) {
                    return Some((s, s + h));
                }
                lo = s + h;
                hi = gallop(lo, n, &inside);
            }
            Some(h) => {
                lo = s;
                hi = s + h - 1;
            }
            None => {
                lo = s;
                hi = gallop(s, n, &inside);
            }
        }
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if inside(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Some((s, hi))
    }

    /// The plain layer: whether folder `g` is `f` or lies beneath it, by following parents.
    pub(crate) fn beneath_plain(&self, mut g: FolderId, f: FolderId) -> bool {
        loop {
            if g == f {
                return true;
            }
            match self.tree.dir.get(g) {
                Some(e) if e.parent != NONE => g = e.parent,
                _ => return false,
            }
        }
    }

    /// The plain layer: every living folder in tree order, from parents and names alone. Two
    /// folders compare by the names of their ancestors where the paths down to them part; a
    /// folder comes before everything beneath it. Each path is walked up once, not at every
    /// comparison: this is the reference most tests of the row queries ask for again and again.
    pub(crate) fn plain_order(
        &self,
        name: &impl Fn(u32) -> crate::dict::Name<'a>,
    ) -> Vec<FolderId> {
        // A folder's path down from the root, as (ID, name ID).
        let path = |mut f: FolderId| {
            let mut v = Vec::new();
            while let Some(e) = self.tree.dir.get(f) {
                v.push((f, e.name));
                if e.parent == NONE {
                    break;
                }
                f = e.parent;
            }
            v.reverse();
            v
        };
        let mut all: Vec<Vec<(FolderId, u32)>> = (0..self.tree.dir.ids())
            .filter(|&id| self.tree.dir.get(id).is_some())
            .map(path)
            .collect();
        all.sort_by(|a, b| {
            let parted = a.iter().zip(b).find(|(x, y)| x.0 != y.0);
            parted.map_or(a.len().cmp(&b.len()), |(x, y)| {
                cmp_folded(&name(x.1), &name(y.1))
            })
        });
        all.iter().map(|path| path[path.len() - 1].0).collect()
    }
}

/// The base rows of a range of positions in one segment: local rows `a..b`, the first of which
/// has tree index `g`, belonging to the local folders from `folder` on, the first of which is at
/// place `place`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) seg: u32,
    pub(crate) a: u32,
    pub(crate) b: u32,
    pub(crate) g: u32,
    pub(crate) place: u64,
    pub(crate) folder: u32,
}

/// From a place known to be inside, double the step until a place is outside or past the end.
/// Returns that place, or `n`.
fn gallop(mut lo: u64, n: u64, inside: &impl Fn(u64) -> bool) -> u64 {
    let mut step = 1;
    loop {
        let x = lo + step;
        if x >= n {
            return n;
        }
        if !inside(x) {
            return x;
        }
        lo = x;
        step *= 2;
    }
}
