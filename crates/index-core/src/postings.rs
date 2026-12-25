//! The name-to-entries list of one segment: for each name present, the rows that carry it.
//!
//! Which names are present, and where each one's rows are, is kept in one of two forms, the
//! smaller for the segment:
//!
//! - **Bitmap**: one bit per name ID in the dictionary, and a count of the set bits before
//!   each 64-bit word, so finding a name is one bit test, one popcount and two array reads,
//!   and an absent name costs the bit test alone. It costs 12 bytes per 64 names of the whole
//!   dictionary in every segment, so it grows with the square of the index.
//! - **Sparse**: the sorted IDs of the names present, 4 bytes each, found by a galloping search
//!   from where the last lookup in the segment ended (names are looked up in name order, and
//!   a name's ID is its rank, so successive lookups are a few probes apart). It grows with the
//!   index.
//!
//! The bitmap is kept while it is no larger (names present in at least about 1 in 21 of the
//! dictionary's names); measured on the frozen Linux tree, that is up to about 30M entries
//! (2026-12-05; the galloping form was 6-14% slower on the paths that look names up).

use crate::paged::U32s;
use std::borrow::Cow;
use std::cell::Cell;

/// How a segment finds the position of a name among those present.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Present {
    Bitmap {
        /// One bit per name ID in the dictionary: set when the name occurs in this segment.
        bits: Vec<u64>,
        /// For each word of `bits`, the number of set bits in the words before it.
        rank: Vec<u32>,
    },
    Sparse {
        /// The IDs of the names present, ascending.
        ids: Vec<u32>,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Postings {
    pub(crate) present: Present,
    /// For the i-th name present, where its rows start in `rows`. One extra element for the end.
    /// In RAM, or on disk when the row side is paged.
    pub(crate) starts: U32s,
    /// Row numbers within the segment, grouped by name in name-ID order and ascending within a
    /// name. In RAM, or on disk when the row side is paged.
    pub(crate) rows: U32s,
}

impl Postings {
    /// `name_ids[row]` is the name of each row of the segment. `names` is the number of names
    /// when the segment is written, the dictionary's and the new ones; every ID must be below
    /// it. The form is the smaller one.
    pub(crate) fn build(name_ids: &[u32], names: usize) -> Postings {
        let p = Postings::build_bitmap(name_ids, names);
        let (bits_bytes, sparse_bytes) = match &p.present {
            Present::Bitmap { bits, .. } => (bits.len() * 12, (p.starts.len() - 1) * 4),
            Present::Sparse { .. } => unreachable!("built as a bitmap"),
        };
        // In this crate's unit tests about half the segments take the sparse form whatever its
        // size, so that every test sees both: the small trees there always favour the bitmap.
        let sparse = sparse_bytes < bits_bytes || cfg!(test) && (name_ids.len() + names) % 2 == 1;
        if sparse {
            p.into_sparse()
        } else {
            p
        }
    }

    /// The bitmap form, whatever its size.
    pub(crate) fn build_bitmap(name_ids: &[u32], names: usize) -> Postings {
        assert!(
            name_ids.len() <= u32::MAX as usize,
            "a segment holds fewer than 2^32 rows"
        );
        let words = names.div_ceil(64);
        let mut present = vec![0u64; words];
        for &id in name_ids {
            present[id as usize / 64] |= 1u64 << (id % 64);
        }
        let mut rank = Vec::with_capacity(words);
        let mut before = 0u32;
        for &word in &present {
            rank.push(before);
            before += word.count_ones();
        }
        // One counting pass, then one pass to fill. `starts[i + 1]` first counts the rows of
        // the i-th name present, then a running sum turns the counts into starting positions.
        let mut starts = vec![0u32; before as usize + 1];
        let position = |id: u32| {
            let (word, bit) = (id as usize / 64, id % 64);
            rank[word] + (present[word] & ((1u64 << bit) - 1)).count_ones()
        };
        for &id in name_ids {
            starts[position(id) as usize + 1] += 1;
        }
        for i in 1..starts.len() {
            starts[i] += starts[i - 1];
        }
        let mut next: Vec<u32> = starts[..before as usize].to_vec();
        let mut rows = vec![0u32; name_ids.len()];
        for (row, &id) in name_ids.iter().enumerate() {
            let slot = &mut next[position(id) as usize];
            rows[*slot as usize] = row as u32;
            *slot += 1;
        }
        Postings {
            present: Present::Bitmap {
                bits: present,
                rank,
            },
            starts: starts.into(),
            rows: rows.into(),
        }
    }

    /// The number of names a saved present part lists, if its shape is right for a dictionary
    /// of `names` names: a rank per word that counts the bits before it, IDs below the bound and
    /// ascending.
    fn check_present(present: &Present, names: usize) -> Result<usize, String> {
        let bad = |why: &str| Err(format!("the name-to-entries list {why}"));
        match present {
            Present::Bitmap { bits, rank } => {
                if bits.len() != names.div_ceil(64) || rank.len() != bits.len() {
                    return bad("has a bitmap of the wrong length");
                }
                let mut before = 0u64;
                for (&w, &r) in bits.iter().zip(rank) {
                    if r as u64 != before {
                        return bad("has a wrong rank");
                    }
                    before += w.count_ones() as u64;
                }
                if !names.is_multiple_of(64) && bits.last().is_some_and(|&w| w >> (names % 64) != 0)
                {
                    return bad("has a name past the bound");
                }
                Ok(before as usize)
            }
            Present::Sparse { ids } => {
                if ids.windows(2).any(|w| w[0] >= w[1])
                    || ids.last().is_some_and(|&id| id as usize >= names)
                {
                    return bad("has names out of order or past the bound");
                }
                Ok(ids.len())
            }
        }
    }

    /// The lists of a segment of `rows` rows whose name IDs are below `names`, as saved.
    /// Checks only the shape every lookup relies on (each name's rows inside the row list, and
    /// `check_present`); the audit checks that they are the inverse of the segment's name
    /// column.
    pub(crate) fn from_saved(
        present: Present,
        starts: Vec<u32>,
        rows: Vec<u32>,
        names: usize,
        segment_rows: usize,
    ) -> Result<Postings, String> {
        let count = Postings::check_present(&present, names)?;
        if starts.len() != count + 1
            || starts[0] != 0
            || starts.windows(2).any(|w| w[0] > w[1])
            || starts[count] as usize != rows.len()
            || rows.len() != segment_rows
            || rows.iter().any(|&r| r as usize >= segment_rows)
        {
            return Err("the name-to-entries list has rows out of place".into());
        }
        Ok(Postings {
            present,
            starts: starts.into(),
            rows: rows.into(),
        })
    }

    /// `from_saved` with the starts and rows left on disk. Checks the present part and the
    /// lengths of the parts on disk; their values are bounded as each page is read (`pager`),
    /// and a lookup clamps each name's range to the row list, so damage there gives wrong rows,
    /// never a panic. The audit checks the rest.
    pub(crate) fn from_paged(
        present: Present,
        starts: U32s,
        rows: U32s,
        names: usize,
        segment_rows: usize,
    ) -> Result<Postings, String> {
        let count = Postings::check_present(&present, names)?;
        if starts.len() != count + 1 || rows.len() != segment_rows {
            return Err("the name-to-entries list has parts of the wrong length".into());
        }
        // Starts in RAM are checked whole, as `from_saved` does.
        if let Some(st) = starts.ram() {
            if st[0] != 0
                || st.windows(2).any(|w| w[0] > w[1])
                || st[count] as usize != segment_rows
            {
                return Err("the name-to-entries list has rows out of place".into());
            }
        }
        Ok(Postings {
            present,
            starts,
            rows,
        })
    }

    /// The same lists with the names present as a sorted list of IDs.
    pub(crate) fn into_sparse(self) -> Postings {
        let ids = match self.present {
            Present::Sparse { .. } => return self,
            Present::Bitmap { bits, .. } => {
                let mut ids = Vec::with_capacity(self.starts.len() - 1);
                for (w, &word) in bits.iter().enumerate() {
                    let mut b = word;
                    while b != 0 {
                        ids.push((w * 64) as u32 + b.trailing_zeros());
                        b &= b - 1;
                    }
                }
                ids
            }
        };
        Postings {
            present: Present::Sparse { ids },
            starts: self.starts,
            rows: self.rows,
        }
    }

    /// Whether the names present are a sorted list of IDs.
    #[cfg(test)]
    pub(crate) fn is_sparse(&self) -> bool {
        matches!(self.present, Present::Sparse { .. })
    }

    /// The rows of the `i`-th name present.
    #[inline]
    fn at(&self, i: usize) -> Cow<'_, [u32]> {
        let (a, b) = self.bounds(i);
        self.rows.range(a, b)
    }

    #[inline]
    fn in_bitmap(bits: &[u64], rank: &[u32], name_id: u32) -> Option<usize> {
        let (word, bit) = (name_id as usize / 64, name_id % 64);
        // A name added after this segment was written has no rows here.
        let &w = bits.get(word)?;
        if w & (1u64 << bit) == 0 {
            return None;
        }
        Some((rank[word] + (w & ((1u64 << bit) - 1)).count_ones()) as usize)
    }

    /// Where the `i`-th name present's rows are in `rows`. Clamped to the rows when the
    /// starts are on disk, which were not checked whole.
    #[inline]
    fn bounds(&self, i: usize) -> (usize, usize) {
        if let Some(starts) = self.starts.ram() {
            return (starts[i] as usize, starts[i + 1] as usize);
        }
        let b = (self.starts.get(i + 1) as usize).min(self.rows.len());
        ((self.starts.get(i) as usize).min(b), b)
    }

    /// The rows of this segment that carry `name_id`, ascending. Empty when the name does not
    /// occur here.
    #[cfg(test)]
    pub(crate) fn rows_of(&self, name_id: u32) -> Vec<u32> {
        let rows = match &self.present {
            Present::Bitmap { bits, rank } => Postings::in_bitmap(bits, rank, name_id),
            Present::Sparse { ids } => ids.binary_search(&name_id).ok(),
        };
        let rows = rows.map_or(Cow::Borrowed(&[][..]), |i| self.at(i));
        rows.into_owned()
    }

    /// The rows of this segment that carry `name_id`, ascending, for a caller that looks names
    /// up in ID order or its reverse: the sparse form searches outward from `hint`, where the
    /// last lookup ended, and moves it. Empty when the name does not occur here.
    #[inline]
    pub(crate) fn rows_near(&self, name_id: u32, hint: &Cell<u32>) -> Cow<'_, [u32]> {
        match self.find_near(name_id, hint) {
            Some(i) => self.at(i),
            None => Cow::Borrowed(&[]),
        }
    }

    /// Add the pages of the rows that carry `name_id` to `out`, when the rows are on disk.
    pub(crate) fn pages_near<'a>(
        &'a self,
        name_id: u32,
        hint: &Cell<u32>,
        out: &mut Vec<(&'a crate::pager::OnDisk, usize)>,
    ) {
        let Some(d) = self.rows.disk() else {
            return;
        };
        if let Some(i) = self.find_near(name_id, hint) {
            let (a, b) = self.bounds(i);
            if a < b {
                use crate::pager::PER_PAGE;
                out.extend((a / PER_PAGE..=(b - 1) / PER_PAGE).map(|p| (d, p)));
            }
        }
    }

    /// How many rows carry `name_id`: `rows_near(..).len()` without reading the rows.
    #[inline]
    pub(crate) fn count_near(&self, name_id: u32, hint: &Cell<u32>) -> usize {
        self.find_near(name_id, hint).map_or(0, |i| {
            let (a, b) = self.bounds(i);
            b - a
        })
    }

    /// The rows `rows_near` gives that lie in `lo..hi`. On disk, only the pages of rows in
    /// that range are read, found by binary search.
    #[inline]
    pub(crate) fn rows_within_near(
        &self,
        name_id: u32,
        hint: &Cell<u32>,
        lo: u32,
        hi: u32,
    ) -> Cow<'_, [u32]> {
        let Some(i) = self.find_near(name_id, hint) else {
            return Cow::Borrowed(&[]);
        };
        let (a, b) = self.bounds(i);
        if let Some(rows) = self.rows.ram() {
            let r = &rows[a..b];
            let x = if lo > 0 {
                r.partition_point(|&v| v < lo)
            } else {
                0
            };
            let y = if hi == u32::MAX {
                r.len()
            } else {
                x + r[x..].partition_point(|&v| v < hi)
            };
            return Cow::Borrowed(&r[x..y]);
        }
        let first = |t: u32| {
            let (mut l, mut h) = (a, b);
            while l < h {
                let m = l + (h - l) / 2;
                if self.rows.get(m) < t {
                    l = m + 1;
                } else {
                    h = m;
                }
            }
            l
        };
        let x = if lo > 0 { first(lo) } else { a };
        let y = if hi == u32::MAX { b } else { first(hi).max(x) };
        self.rows.range(x, y)
    }

    /// The position among the names present of `name_id`, searching near `hint` in the sparse
    /// form (see `rows_near`).
    #[inline]
    fn find_near(&self, name_id: u32, hint: &Cell<u32>) -> Option<usize> {
        let ids = match &self.present {
            Present::Bitmap { bits, rank } => return Postings::in_bitmap(bits, rank, name_id),
            Present::Sparse { ids } => ids,
        };
        let n = ids.len();
        let h = (hint.get() as usize).min(n);
        // The first position whose ID is not below `name_id`, galloping from `h`.
        let i = if h < n && ids[h] < name_id {
            let (mut lo, mut step) = (h + 1, 1usize);
            let hi = loop {
                let probe = h + step;
                if probe >= n {
                    break n;
                }
                if ids[probe] >= name_id {
                    break probe;
                }
                lo = probe + 1;
                step *= 2;
            };
            lo + ids[lo..hi].partition_point(|&x| x < name_id)
        } else if h == 0 || ids[h - 1] < name_id {
            h
        } else {
            let (mut hi, mut step) = (h - 1, 2usize);
            let lo = loop {
                if step > h {
                    break 0;
                }
                let probe = h - step;
                if ids[probe] < name_id {
                    break probe + 1;
                }
                hi = probe;
                step *= 2;
            };
            lo + ids[lo..hi].partition_point(|&x| x < name_id)
        };
        hint.set(i as u32);
        (i < n && ids[i] == name_id).then_some(i)
    }

    /// Add each name's number of rows here to `weights[name_id]`, in one pass over the names
    /// present. Every name ID here must index `weights`.
    pub(crate) fn add_counts(&self, weights: &mut [u64]) {
        let starts = self.starts.load();
        let count = |i: usize| starts[i + 1].saturating_sub(starts[i]) as u64;
        match &self.present {
            Present::Bitmap { bits, .. } => {
                let mut at = 0usize;
                for (w, &word) in bits.iter().enumerate() {
                    let mut b = word;
                    while b != 0 {
                        let id = w * 64 + b.trailing_zeros() as usize;
                        weights[id] += count(at);
                        at += 1;
                        b &= b - 1;
                    }
                }
            }
            Present::Sparse { ids } => {
                for (i, &id) in ids.iter().enumerate() {
                    weights[id as usize] += count(i);
                }
            }
        }
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        match &self.present {
            Present::Bitmap { bits, rank } => {
                s.push("postings present", bits);
                s.push("postings present", rank);
            }
            Present::Sparse { ids } => s.push("postings present", ids),
        }
        self.starts.sections("postings starts", s);
        self.rows.sections("postings rows", s);
    }

    /// Packs the row side kept in RAM (starts as Elias-Fano, rows bit-packed); the presence
    /// form stays as it is. A part on disk is left there.
    pub(crate) fn pack(&mut self) {
        self.starts.pack(true);
        self.rows.pack(false);
    }

    /// Whether nothing in RAM is left to pack.
    pub(crate) fn is_packed(&self) -> bool {
        self.starts.is_packed() && self.rows.is_packed()
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        let present = match &self.present {
            Present::Bitmap { bits, rank } => bits.len() * 8 + rank.len() * 4,
            Present::Sparse { ids } => ids.len() * 4,
        };
        present + self.starts.bytes() + self.rows.bytes()
    }

    /// `bytes` with the starts and rows plain and in RAM.
    pub(crate) fn plain_bytes(&self) -> usize {
        let present = match &self.present {
            Present::Bitmap { bits, rank } => bits.len() * 8 + rank.len() * 4,
            Present::Sparse { ids } => ids.len() * 4,
        };
        present + (self.starts.len() + self.rows.len()) * 4
    }

    /// Heap bytes allocated beyond those `bytes` counts.
    pub(crate) fn spare(&self) -> usize {
        use crate::par::spare;
        let present = match &self.present {
            Present::Bitmap { bits, rank } => spare(bits) + spare(rank),
            Present::Sparse { ids } => spare(ids),
        };
        present + self.starts.spare() + self.rows.spare()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::collection::vec;
    use proptest::prelude::*;

    /// The definition: the rows whose name is `id`, in order.
    fn plain(name_ids: &[u32], id: u32) -> Vec<u32> {
        (0..name_ids.len() as u32)
            .filter(|&row| name_ids[row as usize] == id)
            .collect()
    }

    /// Both forms answer as the definition does, looked up at random and near a moving hint;
    /// returns the bitmap form.
    fn check(name_ids: &[u32], names: usize) -> Postings {
        let p = Postings::build_bitmap(name_ids, names);
        let sparse = p.clone().into_sparse();
        assert!(sparse.is_sparse() && !p.is_sparse());
        let hint = Cell::new(0);
        for form in [&p, &sparse] {
            for id in 0..names as u32 + 2 {
                let want = plain(name_ids, id);
                assert_eq!(form.rows_of(id), want, "name {id}");
                assert_eq!(&*form.rows_near(id, &hint), want.as_slice(), "name {id}");
            }
            for id in (0..names as u32 + 2).rev() {
                assert_eq!(&*form.rows_near(id, &hint), plain(name_ids, id).as_slice());
            }
            assert_eq!(form.rows.len(), name_ids.len());
            let mut counts = vec![0u64; names];
            form.add_counts(&mut counts);
            for (id, &n) in counts.iter().enumerate() {
                assert_eq!(
                    n as usize,
                    plain(name_ids, id as u32).len(),
                    "name {id}'s count"
                );
            }
        }
        assert_eq!((&p.starts, &p.rows), (&sparse.starts, &sparse.rows));
        let chosen = Postings::build(name_ids, names);
        assert!(chosen == p || chosen == sparse, "one of the two forms");
        p
    }

    fn bitmap(p: &Postings) -> (&[u64], &[u32]) {
        match &p.present {
            Present::Bitmap { bits, rank } => (bits, rank),
            Present::Sparse { .. } => panic!("a bitmap"),
        }
    }

    #[test]
    fn each_name_lists_its_rows_in_order() {
        let p = check(&[4, 1, 4, 0, 1, 4], 6);
        assert_eq!(p.rows_of(0), [3]);
        assert_eq!(p.rows_of(1), [1, 4]);
        assert_eq!(p.rows_of(2), [] as [u32; 0]);
        assert_eq!(p.rows_of(4), [0, 2, 5]);
        assert_eq!(p.rows_of(5), [] as [u32; 0]);
        assert_eq!(p.starts, vec![0, 1, 3, 6]);
        assert_eq!(p.rows, vec![3, 1, 4, 0, 2, 5]);
    }

    #[test]
    fn names_on_both_sides_of_a_word_edge() {
        // IDs 63 and 64 sit in different words of the bitmap; 127, 128 and 191 likewise.
        let ids = [64u32, 63, 191, 0, 128, 127, 64, 63, 190];
        let p = check(&ids, 192);
        let (bits, rank) = bitmap(&p);
        assert_eq!(bits.len(), 3);
        assert_eq!(rank, [0, 2, 4]);
        assert_eq!(p.rows_of(63), [1, 7]);
        assert_eq!(p.rows_of(64), [0, 6]);
        assert_eq!(p.rows_of(62), [] as [u32; 0]);
        assert_eq!(p.rows_of(65), [] as [u32; 0]);
    }

    #[test]
    fn a_dictionary_that_does_not_fill_its_last_word() {
        let p = check(&[69, 0, 69], 70);
        assert_eq!(bitmap(&p).0.len(), 2);
        assert_eq!(p.rows_of(69), [0, 2]);
    }

    #[test]
    fn an_empty_segment_and_an_empty_dictionary() {
        let p = check(&[], 100);
        assert_eq!(p.starts, vec![0]);
        assert_eq!(p.rows.len(), 0);
        let p = check(&[], 0);
        assert!(bitmap(&p).0.is_empty());
        assert_eq!(p.starts, vec![0]);
    }

    #[test]
    fn the_form_is_the_smaller_one() {
        // Three names of a million: 15,625 words of bitmap against three IDs.
        let sparse = Postings::build(&[5, 999_999, 5, 70_000], 1_000_000);
        assert!(sparse.is_sparse());
        assert_eq!(sparse.rows_of(5), [0, 2]);
        assert_eq!(sparse.rows_of(70_000), [3]);
        // Every name of a hundred present: two words against a hundred IDs.
        let ids: Vec<u32> = (0..100).collect();
        assert!(!Postings::build(&ids, 100).is_sparse());
    }

    proptest! {
        #[test]
        fn the_list_is_the_inverse_of_the_name_column(
            name_ids in vec(0u32..150, 0..300),
            spare in 0usize..70,
        ) {
            check(&name_ids, 150 + spare);
        }

        #[test]
        fn near_lookups_in_any_order_are_plain_ones(
            name_ids in vec(0u32..150, 0..300),
            order in vec(0u32..160, 0..200),
        ) {
            let p = Postings::build_bitmap(&name_ids, 160).into_sparse();
            let hint = Cell::new(0);
            for &id in &order {
                prop_assert_eq!(p.rows_near(id, &hint).into_owned(), p.rows_of(id));
            }
        }
    }
}
