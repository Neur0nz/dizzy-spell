//! The name pages, the lists of rows of a name, and the names in tree order.

use super::format::{get_varint, u64_at, BLOCK_HEAD, NAME_HEAD, PAGE};
use super::grams::Cands;
use super::pack::Cols;
use super::query::Prep;
use super::{count_read, grow, PackSec, Rec, Tiny};
use crate::attr::Attrs;
use crate::fold::cmp_folded;
use crate::pager::Frame;
use std::borrow::Cow;
use std::ops::ControlFlow;
use std::sync::Arc;

/// A name on a name page.
#[derive(Clone, Debug)]
pub(super) struct NameRec {
    pub(super) id: u32,
    at: usize,
    len: usize,
    pub(super) weight: u64,
    pub(super) dirs: u64,
    list_off: u64,
    list_len: u64,
    /// The rows of the names before it: where its values are in `S_NAME_VALS`.
    row_off: u64,
}

pub(super) struct NamePage {
    bytes: Arc<Frame>,
    pub(super) names: Vec<NameRec>,
}

impl NamePage {
    pub(super) fn name(&self, n: &NameRec) -> &[u8] {
        &self.bytes[n.at..n.at + n.len]
    }
}

impl Tiny {
    /// Page `p` of the names section, its names decoded.
    pub(super) fn name_page(&self, p: u32) -> NamePage {
        let bytes = self.page(self.names_at, p as u64);
        let mut names = Vec::new();
        let first = self.name_fences.get(p as usize).copied().unwrap_or(0);
        let mut list_off = u64_at(&bytes[..], 0);
        let n = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
        let mut row_off = u64_at(&bytes[..], 10);
        let mut at = NAME_HEAD;
        for i in 0..n {
            let Some(len) = get_varint(&bytes[..], &mut at) else {
                break;
            };
            if len > (PAGE - at) as u64 {
                self.file.mark_damaged();
                break;
            }
            let len = len as usize;
            let name_at = at;
            at += len;
            let (Some(weight), Some(dirs), Some(list_len)) = (
                get_varint(&bytes[..], &mut at),
                get_varint(&bytes[..], &mut at),
                get_varint(&bytes[..], &mut at),
            ) else {
                break;
            };
            let id = first.saturating_add(i as u32);
            if id >= self.names {
                break;
            }
            // A list holds at most `weight` values of at most 5 bytes (deltas below 2^33).
            if weight > self.rows || list_len > weight * 5 {
                self.file.mark_damaged();
                break;
            }
            names.push(NameRec {
                id,
                at: name_at,
                len,
                weight,
                dirs: dirs.min(weight),
                list_off,
                list_len,
                row_off,
            });
            list_off = list_off.saturating_add(list_len);
            row_off = row_off.saturating_add(weight);
        }
        NamePage { bytes, names }
    }

    /// How many of the file's names sort before `name` (`cmp_folded`), and whether the file
    /// has it (then the count is its ID).
    pub(super) fn locate_name(&self, name: &[u8]) -> (u32, bool) {
        // The last page whose first name is not after `name`.
        let (mut lo, mut hi) = (0usize, self.name_fences.len());
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            let page = self.name_page(m as u32);
            let first_after = page
                .names
                .first()
                .is_some_and(|n| cmp_folded(page.name(n), name).is_gt());
            if first_after {
                hi = m;
            } else {
                lo = m + 1;
            }
        }
        let Some(p) = lo.checked_sub(1) else {
            return (0, false);
        };
        let page = self.name_page(p as u32);
        let first = self.name_fences[p];
        let i = page
            .names
            .partition_point(|n| cmp_folded(page.name(n), name).is_lt());
        let found = page.names.get(i).is_some_and(|n| page.name(n) == name);
        (first + i as u32, found)
    }

    /// How many entries name `id` has.
    pub(super) fn name_weight(&self, id: u32) -> u64 {
        let page = self.name_page(self.page_of_name(id));
        page.names
            .iter()
            .find(|n| n.id == id)
            .map_or(0, |n| n.weight)
    }

    pub(super) fn page_of_name(&self, id: u32) -> u32 {
        (self.name_fences.partition_point(|&f| f <= id).max(1) - 1) as u32
    }

    /// Each row's size and stored modified time for a name, in the order of its list; of the
    /// columns not `needed`, zeros, unread.
    fn name_values(&self, n: &NameRec, needed: [bool; 2]) -> Vec<(u64, u64)> {
        let lo = n.row_off.min(self.rows);
        let hi = n.row_off.saturating_add(n.weight).min(self.rows);
        if hi - lo < n.weight {
            self.file.mark_damaged();
        }
        let len = (hi - lo) as usize;
        let col = |k: usize| -> Vec<u64> {
            if !needed[k] || len == 0 {
                return vec![0; len];
            }
            let mut out = Vec::with_capacity(len);
            self.packed_range(&self.vals[k], lo, hi, |c, b, i| out.push(c.get(b, i, 0)));
            out.resize(len, 0);
            out
        };
        let (a, b) = (col(0), col(1));
        a.into_iter().zip(b).collect()
    }

    /// `f` with each entry of `lo..hi` (not empty, within the section) of packed section `s`, in
    /// order: its page's head and bytes, and its place on the page.
    fn packed_range(&self, s: &PackSec, lo: u64, hi: u64, mut f: impl FnMut(&Cols, &[u8], usize)) {
        let (first, end) = s.pages_of(lo, hi);
        let pages: Vec<u64> = (first..end).collect();
        // Counted as the fixed-width pages the stretch took before it was packed.
        count_read(None, (hi - 1) / s.unit - lo / s.unit + 1);
        let mut visit = |p: u64, b: &[u8]| {
            let c = self.cols_of(s, p, b);
            let base = s.first(p);
            let a = (lo.max(base) - base) as usize;
            let z = (hi.min(s.first(p + 1)) - base) as usize;
            for i in a..z.min(c.n) {
                f(&c, b, i);
            }
        };
        if pages.len() > 64 {
            let bytes = self
                .file
                .read_bytes(s.at + first * PAGE as u64, pages.len());
            for (&p, b) in pages.iter().zip(bytes.as_chunks::<PAGE>().0) {
                visit(p, b);
            }
        } else {
            self.fetch(s.at, &pages);
            for &p in &pages {
                visit(p, &self.file.page(s.at + p * PAGE as u64, u32::MAX)[..]);
            }
        }
    }

    /// The rows of a name in scope and of the kind asked for, in tree order, each with a
    /// record made from the name's values (`S_NAME_VALS`) instead of read: it holds what
    /// `Prep::values_do` queries test and sort by, and nothing else.
    pub(super) fn value_rows(&self, p: &Prep, nr: &NameRec) -> Vec<(u64, Rec)> {
        let vals = self.name_values(nr, p.vals_needed());
        self.list(nr)
            .into_iter()
            .enumerate()
            .filter(|&(_, (r, d))| p.in_scope(r) && p.kind_ok(d))
            .map(|(i, (r, d))| {
                let (size, modified) = vals.get(i).copied().unwrap_or_default();
                let rec = Rec {
                    name: nr.id,
                    parent: 0,
                    size,
                    modified: crate::attr::unbias(modified),
                    is_dir: d,
                    flags: 0,
                    created: Attrs::UNKNOWN_TIME,
                    accessed: Attrs::UNKNOWN_TIME,
                    owner: Attrs::UNKNOWN_OWNER,
                };
                (r, rec)
            })
            .collect()
    }

    /// The rows of a name, in tree order, each with whether it is a folder.
    pub(super) fn list(&self, n: &NameRec) -> Vec<(u64, bool)> {
        let bytes = self.stream(self.lists, n.list_off, n.list_len);
        let mut out = Vec::with_capacity(n.weight.min(1 << 20) as usize);
        let mut at = 0;
        let mut row = 0u64;
        while let Some(v) = get_varint(&bytes, &mut at) {
            row = row.saturating_add(v >> 1);
            if row >= self.rows {
                break;
            }
            out.push((row, v & 1 != 0));
        }
        out
    }

    /// `f` with the rows of a name in tree order until it breaks, reading the list a growing
    /// stretch at a time: a long list read whole for the first rows of a window was most of
    /// the first screen of a common word in name order.
    pub(super) fn list_each(
        &self,
        n: &NameRec,
        mut f: impl FnMut(u64, bool) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        if n.list_len <= PAGE as u64 {
            for (r, d) in self.list(n) {
                f(r, d)?;
            }
            return ControlFlow::Continue(());
        }
        let mut done = 0u64;
        let mut chunk = PAGE as u64;
        let mut carry: Vec<u8> = Vec::new();
        let mut row = 0u64;
        while done < n.list_len {
            let len = chunk.min(n.list_len - done);
            let mut bytes = std::mem::take(&mut carry);
            bytes.extend_from_slice(&self.stream(self.lists, n.list_off.saturating_add(done), len));
            done += len;
            let last = done >= n.list_len;
            let mut at = 0;
            loop {
                let start = at;
                // A value cut at the stretch's end is read again with the next stretch.
                let Some(v) = get_varint(&bytes, &mut at) else {
                    if !last {
                        carry = bytes[start..].to_vec();
                    }
                    break;
                };
                row = row.saturating_add(v >> 1);
                if row >= self.rows {
                    return ControlFlow::Continue(());
                }
                f(row, v & 1 != 0)?;
            }
            chunk = chunk.saturating_mul(4).min(256 * PAGE as u64);
        }
        ControlFlow::Continue(())
    }

    /// Call `f` with each name that passes the name conditions, in dictionary order or
    /// backwards, until it breaks.
    pub(super) fn each_name(
        &self,
        p: &Prep,
        c: &Cands,
        backwards: bool,
        mut f: impl FnMut(&NamePage, &NameRec) -> ControlFlow<()>,
    ) {
        self.each_page(p, self.names_at, &self.cand_pages(c), backwards, |pg| {
            let np = self.name_page(pg);
            let test = |nr| match p.name_ok(np.name(nr)) {
                true => f(&np, nr),
                false => ControlFlow::Continue(()),
            };
            if backwards {
                np.names.iter().rev().try_for_each(test)
            } else {
                np.names.iter().try_for_each(test)
            }
        });
    }

    /// The candidate name pages, all of them when `c` names none.
    pub(super) fn cand_pages<'c>(&self, c: &'c Cands) -> Cow<'c, [u32]> {
        match &c.pages {
            Some(v) => Cow::Borrowed(v),
            None => Cow::Owned((0..self.name_fences.len() as u32).collect()),
        }
    }

    /// Call `f` with each of `pages` of the section at `at`, in order or backwards, until it
    /// breaks or the query is stopped. They are fetched a growing number at a time.
    pub(super) fn each_page(
        &self,
        p: &Prep,
        at: u64,
        pages: &[u32],
        backwards: bool,
        mut f: impl FnMut(u32) -> ControlFlow<()>,
    ) {
        let mut n = 1usize;
        let mut done = 0usize;
        while done < pages.len() {
            if p.stopped() {
                return;
            }
            if done > 0 {
                p.tell(done as u64, pages.len() as u64);
            }
            let end = pages.len().min(done + n);
            let batch: Vec<u64> = (done..end)
                .map(|i| if backwards { pages.len() - 1 - i } else { i })
                .map(|i| pages[i] as u64)
                .collect();
            self.fetch(at, &batch);
            for pg in batch {
                if f(pg as u32).is_break() {
                    return;
                }
            }
            done = end;
            n = grow(n);
        }
    }

    /// The rows of block `b` (first row, count) and the names and kinds of its rows, each to
    /// `f` in order. A damaged block ends early.
    pub(super) fn each_in_block(&self, b: u32, page: &[u8], f: &mut impl FnMut(u64, bool, &[u8])) {
        let first = self.block_fences[b as usize] as u64;
        let end = self
            .block_fences
            .get(b as usize + 1)
            .map_or(self.rows, |&x| x as u64);
        let n = (u16::from_le_bytes([page[0], page[1]]) as u64).min(end - first);
        let mut at = BLOCK_HEAD;
        let mut name: Vec<u8> = Vec::with_capacity(64);
        for i in 0..n {
            let (Some(shared), Some(ld)) = (get_varint(page, &mut at), get_varint(page, &mut at))
            else {
                self.file.mark_damaged();
                return;
            };
            let len = (ld >> 1) as usize;
            if shared as usize > name.len() || at + len > page.len() {
                self.file.mark_damaged();
                return;
            }
            name.truncate(shared as usize);
            name.extend_from_slice(&page[at..at + len]);
            at += len;
            f(first + i, ld & 1 != 0, &name);
        }
    }
}

/// Which names pass a query's name conditions, decided a name page at a time and kept as two
/// bits a name (about 1.2 MB of scratch for 4.7M names), so a scan tests a name in two loads.
pub(super) struct NameCache {
    /// One bit per name page that can hold a match; `None`: every page.
    cand: Option<Vec<u64>>,
    /// The names whose page has been decided.
    known: Vec<u64>,
    /// The names that pass.
    ok: Vec<u64>,
    /// Name pages read so far.
    pub(super) decoded: u64,
}

impl NameCache {
    pub(super) fn new(t: &Tiny, c: &Cands) -> NameCache {
        let cand = c.pages.as_ref().map(|ps| {
            let mut bits = vec![0u64; t.name_fences.len().div_ceil(64)];
            for &p in ps {
                bits[p as usize / 64] |= 1 << (p % 64);
            }
            bits
        });
        let words = (t.names as usize).div_ceil(64).max(1);
        NameCache {
            cand,
            known: vec![0; words],
            ok: vec![0; words],
            decoded: 0,
        }
    }

    pub(super) fn ok(&mut self, t: &Tiny, p: &Prep, id: u32) -> bool {
        let (w, b) = (id as usize / 64, id % 64);
        let Some(&k) = self.known.get(w) else {
            return false;
        };
        if k >> b & 1 != 0 {
            return self.ok[w] >> b & 1 != 0;
        }
        let pg = t.page_of_name(id);
        let first = t.name_fences[pg as usize];
        let end = t
            .name_fences
            .get(pg as usize + 1)
            .copied()
            .unwrap_or(t.names)
            .clamp(first, t.names);
        let cand = self
            .cand
            .as_ref()
            .is_none_or(|c| c[pg as usize / 64] >> (pg % 64) & 1 != 0);
        if cand {
            self.decoded += 1;
            let np = t.name_page(pg);
            for n in &np.names {
                if n.id >= first && n.id < end && p.name_ok(np.name(n)) {
                    self.ok[n.id as usize / 64] |= 1 << (n.id % 64);
                }
            }
        }
        set_bits(&mut self.known, first as usize, end as usize);
        // A damaged page whose fences do not cover `id`: decided as no match.
        if id < first || id >= end {
            return false;
        }
        self.ok[w] >> b & 1 != 0
    }
}

/// Set bits `lo..hi`.
fn set_bits(v: &mut [u64], lo: usize, hi: usize) {
    let mut i = lo;
    while i < hi {
        if i.is_multiple_of(64) && hi - i >= 64 {
            v[i / 64] = u64::MAX;
            i += 64;
        } else {
            v[i / 64] |= 1 << (i % 64);
            i += 1;
        }
    }
}
