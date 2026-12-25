//! Structures held in reference-counted chunks, so that a copy shares every chunk and a write
//! copies only the chunk it lands in (`Arc::make_mut`).

use std::sync::Arc;

/// A vector cut into chunks of `chunk` elements, every chunk but the last one full.
#[derive(Clone, Debug)]
pub struct Chunked<T> {
    chunks: Vec<Arc<Vec<T>>>,
    chunk: usize,
    len: usize,
}

impl<T: Clone> Chunked<T> {
    pub fn new(chunk: usize) -> Chunked<T> {
        assert!(chunk > 0, "a chunk holds at least one element");
        Chunked {
            chunks: Vec::new(),
            chunk,
            len: 0,
        }
    }

    pub fn from_vec(values: Vec<T>, chunk: usize) -> Chunked<T> {
        let mut c = Chunked::new(chunk);
        c.len = values.len();
        c.chunks = values
            .chunks(chunk)
            .map(|part| Arc::new(part.to_vec()))
            .collect();
        c
    }

    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn get(&self, i: usize) -> Option<&T> {
        if i >= self.len {
            return None;
        }
        Some(&self.chunks[i / self.chunk][i % self.chunk])
    }

    /// The element at `i` for writing. Copies its chunk first if another holder shares it.
    pub fn get_mut(&mut self, i: usize) -> &mut T {
        assert!(i < self.len, "index {i} past the end {}", self.len);
        let c = self.chunk;
        &mut Arc::make_mut(&mut self.chunks[i / c])[i % c]
    }

    pub fn set(&mut self, i: usize, value: T) {
        *self.get_mut(i) = value;
    }

    pub fn push(&mut self, value: T) {
        if self.len.is_multiple_of(self.chunk) {
            let mut v = Vec::with_capacity(self.chunk);
            v.push(value);
            self.chunks.push(Arc::new(v));
        } else {
            let last = self.chunks.last_mut().expect("a chunk with room exists");
            Arc::make_mut(last).push(value);
        }
        self.len += 1;
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> + '_ {
        self.chunks.iter().flat_map(|c| c.iter())
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>)
    where
        T: Copy + Sync,
    {
        for c in &self.chunks {
            s.push(name, c);
        }
    }

    /// Heap bytes held, counting every chunk as if this were its only holder.
    pub fn bytes(&self) -> usize {
        self.chunks.len() * std::mem::size_of::<Arc<Vec<T>>>()
            + self.chunks.len() * self.chunk * std::mem::size_of::<T>()
    }

    /// Heap bytes held that `other` does not hold too: the chunks not shared with the chunk
    /// at the same place in `other`, and the list of chunks. For accounting a copy beside the
    /// value it was copied from.
    pub fn bytes_beyond(&self, other: &Chunked<T>) -> usize {
        let own = self
            .chunks
            .iter()
            .enumerate()
            .filter(|(k, c)| other.chunks.get(*k).is_none_or(|o| !Arc::ptr_eq(c, o)))
            .count();
        self.chunks.len() * std::mem::size_of::<Arc<Vec<T>>>()
            + own * self.chunk * std::mem::size_of::<T>()
    }

    /// How many chunks this shares with `other`, chunk for chunk. For tests and measurement.
    pub fn shared_with(&self, other: &Chunked<T>) -> usize {
        self.chunks
            .iter()
            .zip(&other.chunks)
            .filter(|(a, b)| Arc::ptr_eq(a, b))
            .count()
    }

    #[cfg(test)]
    pub(crate) fn chunks(&self) -> usize {
        self.chunks.len()
    }
}

impl<T: Clone + PartialEq> PartialEq for Chunked<T> {
    fn eq(&self, other: &Chunked<T>) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

/// One chunk of a bitmap, and how many of its bits are set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BitChunk {
    words: Box<[u64]>,
    count: u32,
}

/// A bitmap of a fixed length in chunks of `chunk_bits` bits, each with the number of its bits
/// that are set. A chunk with no bit set is absent, so a bitmap with few bits set costs little
/// and a test of a whole chunk is one look at a pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bits {
    chunks: Vec<Option<Arc<BitChunk>>>,
    chunk_bits: u32,
    len: u32,
    count: u32,
}

impl Bits {
    pub fn new(len: u32, chunk_bits: usize) -> Bits {
        assert!(chunk_bits > 0, "a chunk holds at least one bit");
        let chunk_bits = chunk_bits.min(u32::MAX as usize) as u32;
        Bits {
            chunks: vec![None; len.div_ceil(chunk_bits) as usize],
            chunk_bits,
            len,
            count: 0,
        }
    }

    pub fn len(&self) -> u32 {
        self.len
    }

    /// Bits set in all.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Every set bit, ascending.
    pub fn ones(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.count as usize);
        for (k, c) in self.chunks.iter().enumerate() {
            let Some(c) = c else { continue };
            for (w, &word) in c.words.iter().enumerate() {
                let mut word = word;
                while word != 0 {
                    let b = word.trailing_zeros();
                    word &= word - 1;
                    out.push(k as u32 * self.chunk_bits + w as u32 * 64 + b);
                }
            }
        }
        out
    }

    #[inline]
    pub fn get(&self, i: u32) -> bool {
        debug_assert!(i < self.len);
        match &self.chunks[(i / self.chunk_bits) as usize] {
            None => false,
            Some(c) => {
                let j = i % self.chunk_bits;
                c.words[(j / 64) as usize] >> (j % 64) & 1 != 0
            }
        }
    }

    /// Set bit `i`. Returns whether it was clear.
    pub fn set(&mut self, i: u32) -> bool {
        assert!(i < self.len, "bit {i} past the end {}", self.len);
        let words = self.chunk_bits.div_ceil(64) as usize;
        let c = self.chunks[(i / self.chunk_bits) as usize].get_or_insert_with(|| {
            Arc::new(BitChunk {
                words: vec![0; words].into_boxed_slice(),
                count: 0,
            })
        });
        let j = i % self.chunk_bits;
        let (w, b) = ((j / 64) as usize, j % 64);
        if c.words[w] >> b & 1 != 0 {
            return false;
        }
        let c = Arc::make_mut(c);
        c.words[w] |= 1 << b;
        c.count += 1;
        self.count += 1;
        true
    }

    /// Clear bit `i`. Returns whether it was set. A chunk left with no bit set is dropped.
    pub fn clear(&mut self, i: u32) -> bool {
        assert!(i < self.len, "bit {i} past the end {}", self.len);
        let k = (i / self.chunk_bits) as usize;
        let Some(c) = &mut self.chunks[k] else {
            return false;
        };
        let j = i % self.chunk_bits;
        let (w, b) = ((j / 64) as usize, j % 64);
        if c.words[w] >> b & 1 == 0 {
            return false;
        }
        if c.count == 1 {
            self.chunks[k] = None;
        } else {
            let c = Arc::make_mut(c);
            c.words[w] &= !(1 << b);
            c.count -= 1;
        }
        self.count -= 1;
        true
    }

    /// Whether any bit in `a..b` may be set: false when every chunk the range touches is absent.
    #[inline]
    pub fn any_chunk_in(&self, a: u32, b: u32) -> bool {
        if a >= b || self.count == 0 {
            return false;
        }
        let (ca, cb) = (a / self.chunk_bits, (b - 1) / self.chunk_bits);
        (ca..=cb).any(|c| self.chunks[c as usize].is_some())
    }

    /// Bits set in `a..b`, from the per-chunk counts and the two chunks at the ends.
    pub fn count_in(&self, a: u32, b: u32) -> u32 {
        if a >= b || self.count == 0 {
            return 0;
        }
        let cb = self.chunk_bits;
        let (ca, cz) = (a / cb, (b - 1) / cb);
        if ca == cz {
            return self.count_within(ca, a % cb, (b - 1) % cb + 1);
        }
        let mut n = self.count_within(ca, a % cb, cb) + self.count_within(cz, 0, (b - 1) % cb + 1);
        for c in ca + 1..cz {
            n += self.chunks[c as usize].as_ref().map_or(0, |c| c.count);
        }
        n
    }

    /// Bits set in `a..b` of chunk `c`, both within the chunk.
    fn count_within(&self, c: u32, a: u32, b: u32) -> u32 {
        let Some(chunk) = &self.chunks[c as usize] else {
            return 0;
        };
        if a == 0 && b == self.chunk_bits {
            return chunk.count;
        }
        let mut n = 0;
        let mut i = a;
        while i < b {
            let (w, bit) = ((i / 64) as usize, i % 64);
            let take = (64 - bit).min(b - i);
            let mask = if take == 64 {
                !0
            } else {
                ((1u64 << take) - 1) << bit
            };
            n += (chunk.words[w] & mask).count_ones();
            i += take;
        }
        n
    }

    /// Bits set in `a..b`, counted one bit at a time: the plain layer of `count_in`.
    pub fn count_in_plain(&self, a: u32, b: u32) -> u32 {
        (a..b).filter(|&i| self.get(i)).count() as u32
    }

    /// Heap bytes held, counting every chunk as if this were its only holder.
    pub fn bytes(&self) -> usize {
        self.chunks.len() * 8
            + self
                .chunks
                .iter()
                .flatten()
                .map(|c| c.words.len() * 8 + 8)
                .sum::<usize>()
    }

    /// Check the counts against the bits: each chunk's and the whole, and that no present chunk
    /// is empty and no bit past the end is set.
    pub fn check(&self) -> Result<(), String> {
        let mut total = 0;
        for (k, c) in self.chunks.iter().enumerate() {
            let Some(c) = c else { continue };
            let n: u32 = c.words.iter().map(|w| w.count_ones()).sum();
            if n != c.count || n == 0 {
                return Err(format!("bitmap chunk {k} has the wrong count"));
            }
            total += n;
        }
        if total != self.count {
            return Err("a bitmap's total count is wrong".to_string());
        }
        if self.count_in_plain(0, self.len) != self.count {
            return Err("a bitmap has a bit set past its end".to_string());
        }
        Ok(())
    }
}

/// A set of IDs, one bit each: bit `id % 64` of word `id / 64`. It grows to hold what is
/// inserted, and an ID past its end is not in it.
#[derive(Clone, Debug, Default)]
pub struct IdSet(pub Vec<u64>);

impl IdSet {
    /// An empty set with room for the IDs below `n`.
    pub fn with_ids(n: usize) -> IdSet {
        IdSet(vec![0; n.div_ceil(64)])
    }

    #[inline]
    pub fn contains(&self, id: u32) -> bool {
        has_id(&self.0, id)
    }

    /// Put `id` in the set. Returns whether it was not in it.
    #[inline]
    pub fn insert(&mut self, id: u32) -> bool {
        let (w, bit) = (id as usize / 64, 1 << (id % 64));
        if w >= self.0.len() {
            self.0.resize(w + 1, 0);
        }
        let word = &mut self.0[w];
        let new = *word & bit == 0;
        *word |= bit;
        new
    }

    /// Take `id` out of the set.
    pub fn remove(&mut self, id: u32) {
        if let Some(w) = self.0.get_mut(id as usize / 64) {
            *w &= !(1 << (id % 64));
        }
    }

    /// Take in every ID of `other`.
    pub fn union(&mut self, other: &IdSet) {
        if self.0.len() < other.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        for (w, o) in self.0.iter_mut().zip(&other.0) {
            *w |= o;
        }
    }

    /// The IDs, ascending.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        ids_in(&self.0)
    }

    /// How many IDs it holds.
    pub fn count(&self) -> u64 {
        self.0.iter().map(|w| w.count_ones() as u64).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&w| w == 0)
    }
}

impl Extend<u32> for IdSet {
    fn extend<T: IntoIterator<Item = u32>>(&mut self, ids: T) {
        ids.into_iter().for_each(|id| {
            self.insert(id);
        });
    }
}

impl FromIterator<u32> for IdSet {
    fn from_iter<T: IntoIterator<Item = u32>>(ids: T) -> IdSet {
        let mut set = IdSet::default();
        set.extend(ids);
        set
    }
}

/// Two sets are equal when they hold the same IDs, whatever room they have.
impl PartialEq for IdSet {
    fn eq(&self, other: &IdSet) -> bool {
        let n = self.0.len().min(other.0.len());
        self.0[..n] == other.0[..n] && self.0[n..].iter().chain(&other.0[n..]).all(|&w| w == 0)
    }
}

impl Eq for IdSet {}

/// Whether `id` is in the set of these words: `IdSet::contains` for borrowed words.
#[inline]
pub fn has_id(words: &[u64], id: u32) -> bool {
    words
        .get(id as usize / 64)
        .is_some_and(|w| w >> (id % 64) & 1 != 0)
}

/// The IDs in the set of these words, ascending: `IdSet::iter` for borrowed words.
pub fn ids_in(words: &[u64]) -> impl Iterator<Item = u32> + '_ {
    words.iter().enumerate().flat_map(|(k, &word)| {
        let mut left = word;
        std::iter::from_fn(move || {
            if left == 0 {
                return None;
            }
            let bit = left.trailing_zeros();
            left &= left - 1;
            Some(k as u32 * 64 + bit)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_and_set_across_chunk_edges() {
        for chunk in [1, 2, 3] {
            let mut c = Chunked::from_vec((0..10u32).collect(), chunk);
            assert_eq!(c.len(), 10);
            assert_eq!(c.chunks(), 10usize.div_ceil(chunk));
            for i in 0..10 {
                assert_eq!(c.get(i), Some(&(i as u32)));
            }
            assert_eq!(c.get(10), None);
            for i in 0..10 {
                c.set(i, 100 + i as u32);
            }
            let all: Vec<u32> = c.iter().copied().collect();
            assert_eq!(all, (100..110).collect::<Vec<u32>>());
        }
    }

    #[test]
    fn push_fills_the_last_chunk_then_starts_another() {
        let mut c: Chunked<u8> = Chunked::new(3);
        for i in 0..7 {
            c.push(i);
            assert_eq!(c.len(), i as usize + 1);
            assert_eq!(c.chunks(), (i as usize + 1).div_ceil(3));
        }
        assert_eq!(
            c.iter().copied().collect::<Vec<u8>>(),
            (0..7).collect::<Vec<u8>>()
        );
    }

    #[test]
    fn a_copy_shares_every_chunk_and_a_write_copies_one() {
        let a = Chunked::from_vec((0..12u64).collect(), 4);
        let mut b = a.clone();
        assert_eq!(b.shared_with(&a), 3);
        b.set(5, 99);
        assert_eq!(b.shared_with(&a), 2);
        assert_eq!(a.get(5), Some(&5));
        assert_eq!(b.get(5), Some(&99));
        // A second write to the same chunk copies nothing more.
        b.set(6, 98);
        assert_eq!(b.shared_with(&a), 2);
        // A push into a shared last chunk copies it.
        let mut c = Chunked::from_vec((0..10u64).collect(), 4);
        let d = c.clone();
        c.push(10);
        assert_eq!(c.shared_with(&d), 2);
        assert_eq!(d.len(), 10);
    }

    #[test]
    fn bits_are_set_and_cleared_across_word_and_chunk_edges() {
        for chunk_bits in [1, 63, 64, 65, 128] {
            let mut b = Bits::new(300, chunk_bits);
            let mut plain = [false; 300];
            let mut s = 0x9E37_79B9_7F4A_7C15u64;
            for step in 0..2000 {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let i = (s % 300) as u32;
                if step % 3 == 2 {
                    assert_eq!(b.clear(i), plain[i as usize]);
                    plain[i as usize] = false;
                } else {
                    assert_eq!(b.set(i), !plain[i as usize]);
                    plain[i as usize] = true;
                }
                assert_eq!(b.get(i), plain[i as usize]);
            }
            assert_eq!(b.check(), Ok(()));
            let total = plain.iter().filter(|&&x| x).count() as u32;
            assert_eq!(b.count(), total);
            for a in 0..300u32 {
                for e in [a, a + 1, a + 63, a + 64, a + 65, 300] {
                    let e = e.min(300);
                    let want = plain[a as usize..e as usize].iter().filter(|&&x| x).count();
                    assert_eq!(b.count_in(a, e), want as u32, "{chunk_bits}: {a}..{e}");
                    assert_eq!(b.count_in_plain(a, e), want as u32);
                    if want > 0 {
                        assert!(b.any_chunk_in(a, e));
                    }
                }
            }
        }
    }

    #[test]
    fn an_empty_chunk_is_dropped_and_a_copy_shares_chunks() {
        let mut b = Bits::new(1000, 100);
        assert!(!b.any_chunk_in(0, 1000));
        b.set(150);
        b.set(950);
        assert!(b.any_chunk_in(100, 200) && !b.any_chunk_in(0, 100));
        assert!(!b.any_chunk_in(200, 900));
        b.clear(150);
        assert!(!b.any_chunk_in(100, 200), "the chunk is dropped once empty");
        let mut c = b.clone();
        c.set(951);
        assert!(!b.get(951) && c.get(951) && c.get(950));
        assert_eq!((b.count(), c.count()), (1, 2));
        assert_eq!(b.check(), Ok(()));
        assert_eq!(c.check(), Ok(()));
        assert!(c.bytes() > b.bytes() - 1);
    }

    #[test]
    fn an_id_set_holds_what_was_put_in_it() {
        let ids = [0, 63, 64, 65, 200];
        let mut a = IdSet::with_ids(65);
        for id in ids {
            assert!(!a.contains(id), "an ID past the end is not in the set");
            assert!(a.insert(id));
            assert!(!a.insert(id) && a.contains(id));
        }
        assert_eq!(a.iter().collect::<Vec<_>>(), ids);
        assert_eq!((a.count(), a.is_empty()), (5, false));
        assert!(!a.contains(201) && !a.contains(u32::MAX));
        let b: IdSet = [1, 64].into_iter().collect();
        let mut both = b.clone();
        both.union(&a);
        assert_eq!(both.iter().collect::<Vec<_>>(), [0, 1, 63, 64, 65, 200]);
        a.union(&b);
        assert_eq!(a, both);
        a.remove(64);
        a.remove(1000);
        assert_eq!(a.iter().collect::<Vec<_>>(), [0, 1, 63, 65, 200]);
    }

    #[test]
    fn id_sets_are_equal_whatever_their_room() {
        let mut a = IdSet::with_ids(1000);
        assert_eq!(a, IdSet::default());
        assert!(a.is_empty());
        a.insert(3);
        assert_eq!(IdSet::from_iter([3]), a);
        a.insert(900);
        assert_ne!(IdSet::from_iter([3]), a);
    }

    #[test]
    fn equality_is_by_value() {
        let a = Chunked::from_vec(vec![1, 2, 3], 2);
        let b = Chunked::from_vec(vec![1, 2, 3], 2);
        assert_eq!(a, b);
        let mut c = b.clone();
        c.set(2, 4);
        assert_ne!(a, c);
        assert!(a.bytes() >= 4 * 4);
    }
}
