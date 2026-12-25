//! Reading a sorted copy in order.

use super::pack::Cols;
use super::{grow, PackSec, Tiny};
use crate::attr::Attr;
use crate::pager::Frame;
use std::sync::Arc;

/// Entries of a sorted copy, read through a few kept pages with a growing read-ahead in the
/// direction the scan moves: one page at a time, the reads of a long scan wait on each other.
pub(super) struct CopyCursor<'a> {
    t: &'a Tiny,
    s: &'a PackSec,
    keys: &'a [u64],
    descending: bool,
    pages: (u64, u64),
    /// The stretch read ahead last and the next stretch's length.
    ahead: (u64, u64, usize),
    slots: Vec<CopySlot>,
    /// Pages taken into the slots.
    pub(super) spent: u64,
}

/// A page of a sorted copy kept by a `CopyCursor`: its entries `first..end`.
struct CopySlot {
    first: u64,
    end: u64,
    cols: Cols,
    bytes: Arc<Frame>,
}

impl<'a> CopyCursor<'a> {
    /// A cursor on the sorted copy of `a`, which the file has.
    pub(super) fn new(t: &'a Tiny, a: Attr, descending: bool) -> CopyCursor<'a> {
        let s = t.copies[a.index()].as_ref().expect("a copy");
        CopyCursor {
            t,
            s,
            keys: &t.copy_keys[a.index()],
            descending,
            pages: (0, s.pages()),
            ahead: (u64::MAX, 0, 1),
            slots: Vec::with_capacity(4),
            spent: 0,
        }
    }

    pub(super) fn bounds(&mut self, from: u64, to: u64) {
        self.pages = if from < to {
            self.s.pages_of(from, to)
        } else {
            (0, 0)
        };
    }

    /// Entry `i`: key, row, name id with the folder bit.
    pub(super) fn get(&mut self, i: u64) -> (u64, u64, u32) {
        let at = match self.slots.iter().position(|x| x.first <= i && i < x.end) {
            Some(k) => k,
            None => {
                let pg = self.s.page_of(i);
                self.read_ahead(pg);
                self.spent += self.s.weight(pg);
                if self.slots.len() == 4 {
                    self.slots.remove(0);
                }
                let bytes = self.t.packed_page(self.s, pg);
                let cols = self.t.cols_of(self.s, pg, &bytes[..]);
                let first = self.s.first(pg);
                self.slots.push(CopySlot {
                    first,
                    // A damaged page holds nothing: its entries read as zeros, one at a time.
                    end: if cols.n == 0 {
                        first
                    } else {
                        self.s.first(pg + 1)
                    },
                    cols,
                    bytes,
                });
                self.slots.len() - 1
            }
        };
        let slot = &self.slots[at];
        let k = (i - slot.first) as usize;
        if k >= slot.cols.n {
            return (0, u64::MAX, 0);
        }
        let b = &slot.bytes[..];
        (
            slot.cols.get(b, k, 0),
            slot.cols.get(b, k, 1),
            slot.cols.get(b, k, 2) as u32,
        )
    }

    fn read_ahead(&mut self, pg: u64) {
        let (lo, hi, k) = self.ahead;
        if lo <= pg && pg < hi {
            return;
        }
        // Stepping back (descending, between runs of equal values) reads the stretch before;
        // stepping on (ascending, and along a run) the stretch after.
        let back = if lo == u64::MAX {
            self.descending
        } else {
            pg < lo
        };
        let (a, b) = if back {
            (pg.saturating_sub(k as u64 - 1).max(self.pages.0), pg + 1)
        } else {
            (pg, (pg + k as u64).min(self.pages.1).max(pg + 1))
        };
        self.ahead = (a, b, grow(k));
        self.t.fetch(self.s.at, &(a..b).collect::<Vec<u64>>());
    }

    /// The first entry whose key is at least `v`: a search of the pages' first keys, then of
    /// one page, which is not read ahead.
    pub(super) fn lower(&mut self, v: u64) -> u64 {
        let p = self.keys.partition_point(|&k| k < v) as u64;
        if p == 0 {
            return 0;
        }
        let pg = p - 1;
        let b = self.t.page(self.s.at, pg);
        let c = self.t.cols_of(self.s, pg, &b[..]);
        let (mut lo, mut hi) = (0usize, c.n);
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            if c.get(&b[..], m, 0) < v {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        if lo < c.n {
            self.s.first(pg) + lo as u64
        } else {
            self.s.first(p)
        }
    }
}
