//! Packed, read-only forms of `u32` arrays, for the packed profile (`BuildOptions::packed`):
//! fixed-width bit packing for any array and Elias-Fano for non-decreasing ones.
//!
//! Each array type here holds either a plain vector or its packed form, so the same
//! segment code serves both profiles. Hot loops branch once on the form and keep a plain-slice
//! path, so the plain profile runs the loop it ran before packing existed.
//!
//! Measured at 20M entries: the folder tables go from 56 to 18 MB and the postings' rows and
//! starts from 106 to 55 MB, with first rows and typing as fast and deep windows and whole-index
//! scans up to 1.5x slower.

/// Bits needed to hold `max`.
#[inline]
pub(crate) fn bits_for(max: u64) -> u8 {
    (64 - max.leading_zeros()) as u8
}

/// Every value in `width` bits, back to back. Random access is one or two word reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fixed {
    /// One spare word at the end, so `get` can always read two words.
    data: Vec<u64>,
    width: u8,
    len: usize,
}

impl Fixed {
    /// `values` in `width` bits each; every value must fit.
    pub(crate) fn with_width(values: impl ExactSizeIterator<Item = u64>, width: u8) -> Fixed {
        assert!(width <= 64);
        let len = values.len();
        let mut data = vec![0u64; (len * width as usize).div_ceil(64) + 1];
        if width > 0 {
            for (i, v) in values.enumerate() {
                assert!(
                    width == 64 || v >> width == 0,
                    "value {v} fits {width} bits"
                );
                let bit = i * width as usize;
                let (w, o) = (bit / 64, bit % 64);
                data[w] |= v << o;
                if o + width as usize > 64 {
                    data[w + 1] |= v >> (64 - o);
                }
            }
        }
        Fixed { data, width, len }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> u64 {
        debug_assert!(i < self.len);
        let width = self.width as usize;
        if width == 0 {
            return 0;
        }
        let bit = i * width;
        let (w, o) = (bit / 64, bit % 64);
        let lo = self.data[w] >> o;
        let v = if o + width > 64 {
            lo | self.data[w + 1] << (64 - o)
        } else {
            lo
        };
        if width == 64 {
            v
        } else {
            v & ((1u64 << width) - 1)
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.data.len() * 8
    }

    fn words(&self) -> &[u64] {
        &self.data
    }

    /// Adds the array to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        s.push(name, &self.data);
    }
}

/// An array of `u32` as `min + step * i + packed[i]` (wrapping), `step` 0 or 1, whichever needs
/// fewer bits: an array of IDs handed out in order (a fresh build's folder IDs) takes no bits
/// at all, and IDs in a narrow range take only the bits of the range.
#[derive(Clone, Debug, Default)]
pub(crate) struct Framed {
    f: Fixed,
    min: u32,
    step: u32,
}

impl Framed {
    pub(crate) fn new(values: &[u32]) -> Framed {
        let frame = |step: u32| {
            let res = || {
                values
                    .iter()
                    .enumerate()
                    .map(move |(i, &v)| v.wrapping_sub(step.wrapping_mul(i as u32)))
            };
            let min = res().min().unwrap_or(0);
            let max = res().max().unwrap_or(0);
            (bits_for((max - min) as u64), min)
        };
        let (flat, flat_min) = frame(0);
        let (rising, rising_min) = frame(1);
        let (width, min, step) = if rising < flat {
            (rising, rising_min, 1u32)
        } else {
            (flat, flat_min, 0)
        };
        let f = Fixed::with_width(
            values.iter().enumerate().map(|(i, &v)| {
                v.wrapping_sub(step.wrapping_mul(i as u32))
                    .wrapping_sub(min) as u64
            }),
            width,
        );
        Framed { f, min, step }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.f.len()
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        assert!(i < self.f.len(), "index {i} past the end {}", self.f.len());
        (self.f.get(i) as u32)
            .wrapping_add(self.min)
            .wrapping_add(self.step.wrapping_mul(i as u32))
    }

    pub(crate) fn bytes(&self) -> usize {
        self.f.bytes()
    }

    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        self.f.sections(name, s);
    }
}

/// Position of the `k`-th (from 0) set bit of `w`, which has more than `k`: a broadword search
/// for the byte, then a table.
#[inline]
fn select_in_word(w: u64, k: u32) -> u32 {
    const L: u64 = 0x0101_0101_0101_0101;
    const H: u64 = 0x8080_8080_8080_8080;
    let mut s = w - ((w >> 1) & 0x5555_5555_5555_5555);
    s = (s & 0x3333_3333_3333_3333) + ((s >> 2) & 0x3333_3333_3333_3333);
    s = (s + (s >> 4)) & 0x0f0f_0f0f_0f0f_0f0f;
    let sums = s.wrapping_mul(L);
    let kk = k as u64 * L;
    // Bytes whose running count is at most k.
    let b = ((((kk | H) - sums) & H).count_ones()) as u64;
    let before = if b == 0 {
        0
    } else {
        (sums >> (8 * (b - 1))) & 0xff
    };
    let byte = (w >> (8 * b)) & 0xff;
    b as u32 * 8 + SELECT_IN_BYTE[(byte as usize) * 8 + (k as u64 - before) as usize] as u32
}

static SELECT_IN_BYTE: [u8; 2048] = {
    let mut t = [0u8; 2048];
    let mut byte = 0;
    while byte < 256 {
        let mut k = 0;
        let mut bit = 0;
        while bit < 8 {
            if byte >> bit & 1 == 1 {
                t[byte * 8 + k] = bit as u8;
                k += 1;
            }
            bit += 1;
        }
        byte += 1;
    }
    t
};

/// One sample per this many ones and zeros of the high bits.
const SAMPLE: usize = 32;

/// A non-decreasing sequence in Elias-Fano form: the `l` low bits of each value at fixed width,
/// the rest in unary in `high` (value `i`'s one at `(v >> l) + i`). Samples of where every
/// `SAMPLE`-th one and zero sit make `get` and `lower_bound` a sample read and a short scan.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EliasFano {
    low: Fixed,
    high: Vec<u64>,
    l: u8,
    len: usize,
    /// Bit position in `high` of the (k * SAMPLE)-th one.
    ones: Vec<u32>,
    /// Bit position in `high` of the (k * SAMPLE)-th zero.
    zeros: Vec<u32>,
    /// Zeros in `high`.
    zero_count: usize,
}

impl EliasFano {
    pub(crate) fn new(values: &[u32]) -> EliasFano {
        let n = values.len();
        let universe = values.last().map_or(0, |&v| v as u64 + 1);
        let l = if n == 0 || universe <= n as u64 {
            0
        } else {
            bits_for(universe / n as u64).saturating_sub(1)
        };
        let mask = (1u64 << l) - 1;
        let low = Fixed::with_width(values.iter().map(|&v| v as u64 & mask), l);
        // Room for every one, every bucket's closing zero, and a spare word to read past.
        let high_bits = n + (universe >> l) as usize + 2;
        let mut high = vec![0u64; high_bits.div_ceil(64) + 1];
        let mut ones = Vec::with_capacity(n.div_ceil(SAMPLE));
        let mut prev = 0u32;
        for (i, &v) in values.iter().enumerate() {
            assert!(v >= prev, "an Elias-Fano sequence does not decrease");
            prev = v;
            let p = (v as u64 >> l) as usize + i;
            high[p / 64] |= 1 << (p % 64);
            if i % SAMPLE == 0 {
                ones.push(p as u32);
            }
        }
        let mut zeros = Vec::new();
        let mut z = 0usize;
        for (wi, &w) in high.iter().enumerate() {
            let mut inv = !w;
            while inv != 0 {
                if z.is_multiple_of(SAMPLE) {
                    zeros.push((wi * 64) as u32 + inv.trailing_zeros());
                }
                z += 1;
                inv &= inv - 1;
            }
        }
        EliasFano {
            low,
            high,
            l,
            len: n,
            ones,
            zeros,
            zero_count: z,
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn bytes(&self) -> usize {
        self.low.bytes() + self.high.len() * 8 + (self.ones.len() + self.zeros.len()) * 4
    }

    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        s.push(name, self.low.words());
        s.push(name, &self.high);
        s.push(name, &self.ones);
        s.push(name, &self.zeros);
    }

    /// Position in `high` of the i-th one.
    #[inline]
    fn select1(&self, i: usize) -> usize {
        let p = self.ones[i / SAMPLE] as usize;
        let mut k = (i % SAMPLE) as u32;
        let mut w = p / 64;
        let mut word = self.high[w] & (!0u64 << (p % 64));
        loop {
            let c = word.count_ones();
            if k < c {
                return w * 64 + select_in_word(word, k) as usize;
            }
            k -= c;
            w += 1;
            word = self.high[w];
        }
    }

    /// Position in `high` just after the b-th zero (b from 1), 0 for b = 0: where the ones of
    /// bucket `b` start. `b` is at most the number of zeros.
    #[inline]
    fn bucket_start(&self, b: usize) -> usize {
        if b == 0 {
            return 0;
        }
        let z = b - 1;
        let mut k = (z % SAMPLE) as u32;
        let p = self.zeros[z / SAMPLE] as usize;
        let mut w = p / 64;
        let mut word = !self.high[w] & (!0u64 << (p % 64));
        loop {
            let c = word.count_ones();
            if k < c {
                return w * 64 + select_in_word(word, k) as usize + 1;
            }
            k -= c;
            w += 1;
            word = !self.high[w];
        }
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        assert!(i < self.len, "index {i} past the end {}", self.len);
        let p = self.select1(i);
        ((((p - i) as u64) << self.l) | self.low.get(i)) as u32
    }

    /// Elements `i` and `i + 1`.
    #[cfg(test)]
    pub(crate) fn pair(&self, i: usize) -> (u32, u32) {
        assert!(i + 1 < self.len, "pair {i} past the end {}", self.len);
        let p = self.select1(i);
        let a = ((((p - i) as u64) << self.l) | self.low.get(i)) as u32;
        // The next one after p.
        let mut q = p + 1;
        let mut w = self.high[q / 64] >> (q % 64);
        while w == 0 {
            q = (q / 64 + 1) * 64;
            w = self.high[q / 64];
        }
        q += w.trailing_zeros() as usize;
        let b = ((((q - i - 1) as u64) << self.l) | self.low.get(i + 1)) as u32;
        (a, b)
    }

    /// The number of elements below `x`: the index of the first one at least `x`.
    #[inline]
    pub(crate) fn lower_bound(&self, x: u32) -> usize {
        let b = (x as u64 >> self.l) as usize;
        if b >= self.zero_count {
            return self.len;
        }
        let start = self.bucket_start(b);
        // Ones before `start` are the elements of the buckets below b.
        let mut i = start - b;
        let mut p = start;
        let low_x = x as u64 & ((1u64 << self.l) - 1);
        while i < self.len && self.high[p / 64] >> (p % 64) & 1 == 1 {
            if self.low.get(i) >= low_x {
                return i;
            }
            i += 1;
            p += 1;
        }
        i
    }

    /// Calls `f` with the elements from index `a` to `b`, in order.
    pub(crate) fn for_range(&self, a: usize, b: usize, mut f: impl FnMut(u32)) {
        if a >= b {
            return;
        }
        assert!(b <= self.len);
        let mut p = self.select1(a);
        for i in a..b {
            while self.high[p / 64] >> (p % 64) & 1 == 0 {
                p += 1;
            }
            f(((((p - i) as u64) << self.l) | self.low.get(i)) as u32);
            p += 1;
        }
    }
}

/// An array of `u32`: a plain vector, or every value in the bits the largest needs. Two are
/// equal when their values are, whatever their forms.
#[derive(Clone, Debug)]
pub(crate) enum Ints {
    Plain(Vec<u32>),
    Packed(Framed),
}

impl PartialEq for Ints {
    fn eq(&self, other: &Ints) -> bool {
        match (self, other) {
            (Ints::Plain(a), Ints::Plain(b)) => a == b,
            _ => self.len() == other.len() && self.iter().eq(other.iter()),
        }
    }
}

impl Eq for Ints {}

impl PartialEq<Vec<u32>> for Ints {
    fn eq(&self, other: &Vec<u32>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter().copied())
    }
}

impl Default for Ints {
    fn default() -> Ints {
        Ints::Plain(Vec::new())
    }
}

impl From<Vec<u32>> for Ints {
    fn from(v: Vec<u32>) -> Ints {
        Ints::Plain(v)
    }
}

impl Ints {
    #[cfg(test)]
    /// `v`, packed when `packed`.
    pub(crate) fn new(v: Vec<u32>, packed: bool) -> Ints {
        let mut i = Ints::Plain(v);
        if packed {
            i.pack();
        }
        i
    }

    /// Turns a plain array packed.
    pub(crate) fn pack(&mut self) {
        if let Ints::Plain(v) = self {
            *self = Ints::Packed(Framed::new(v));
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Ints::Plain(v) => v.len(),
            Ints::Packed(f) => f.len(),
        }
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        match self {
            Ints::Plain(v) => v[i],
            Ints::Packed(f) => f.get(i),
        }
    }

    /// The values in order. A plain vector is walked as a slice: `for` loops and `for_each`
    /// branch on the form once, not per value.
    #[inline]
    pub(crate) fn iter(&self) -> IntsIter<'_> {
        match self {
            Ints::Plain(v) => IntsIter::Plain(v.iter()),
            Ints::Packed(f) => IntsIter::Packed(f, 0..f.len()),
        }
    }

    /// The values as a plain vector: borrowed when plain, decoded when packed.
    #[cfg(test)]
    pub(crate) fn to_plain(&self) -> std::borrow::Cow<'_, [u32]> {
        match self {
            Ints::Plain(v) => std::borrow::Cow::Borrowed(v),
            Ints::Packed(_) => std::borrow::Cow::Owned(self.iter().collect()),
        }
    }

    /// The plain vector to change: decodes a packed one first.
    #[cfg(test)]
    pub(crate) fn plain_mut(&mut self) -> &mut Vec<u32> {
        if let Ints::Packed(_) = self {
            *self = Ints::Plain(self.iter().collect());
        }
        match self {
            Ints::Plain(v) => v,
            Ints::Packed(_) => unreachable!("decoded above"),
        }
    }

    pub(crate) fn is_packed(&self) -> bool {
        matches!(self, Ints::Packed(_))
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        match self {
            Ints::Plain(v) => v.len() * 4,
            Ints::Packed(f) => f.bytes(),
        }
    }

    /// Heap bytes allocated beyond `bytes`.
    pub(crate) fn spare(&self) -> usize {
        match self {
            Ints::Plain(v) => crate::par::spare(v),
            Ints::Packed(f) => crate::par::spare(&f.f.data),
        }
    }

    /// Adds the array to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        match self {
            Ints::Plain(v) => s.push(name, v),
            Ints::Packed(f) => s.push(name, f.f.words()),
        }
    }
}

/// A non-decreasing array of `u32`: a plain vector, or in Elias-Fano form. Two are equal when
/// their values are, whatever their forms.
#[derive(Clone, Debug)]
pub(crate) enum Mono {
    Plain(Vec<u32>),
    Packed(EliasFano),
}

impl PartialEq for Mono {
    fn eq(&self, other: &Mono) -> bool {
        match (self, other) {
            (Mono::Plain(a), Mono::Plain(b)) => a == b,
            _ => self.len() == other.len() && self.iter().eq(other.iter()),
        }
    }
}

impl Eq for Mono {}

impl PartialEq<Vec<u32>> for Mono {
    fn eq(&self, other: &Vec<u32>) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter().copied())
    }
}

impl Default for Mono {
    fn default() -> Mono {
        Mono::Plain(Vec::new())
    }
}

impl From<Vec<u32>> for Mono {
    fn from(v: Vec<u32>) -> Mono {
        Mono::Plain(v)
    }
}

impl Mono {
    #[cfg(test)]
    /// `v`, which must not decrease, packed when `packed`.
    pub(crate) fn new(v: Vec<u32>, packed: bool) -> Mono {
        let mut m = Mono::Plain(v);
        if packed {
            m.pack();
        }
        m
    }

    /// Turns a plain array packed. One that decreases somewhere (only a damaged file read
    /// back holds one, which the audit reports) stays plain.
    pub(crate) fn pack(&mut self) {
        if let Mono::Plain(v) = self {
            if v.windows(2).all(|w| w[0] <= w[1]) {
                *self = Mono::Packed(EliasFano::new(v));
            }
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Mono::Plain(v) => v.len(),
            Mono::Packed(e) => e.len(),
        }
    }

    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        match self {
            Mono::Plain(v) => v[i],
            Mono::Packed(e) => e.get(i),
        }
    }

    /// Elements `i` and `i + 1`.
    #[cfg(test)]
    pub(crate) fn pair(&self, i: usize) -> (u32, u32) {
        match self {
            Mono::Plain(v) => (v[i], v[i + 1]),
            Mono::Packed(e) => e.pair(i),
        }
    }

    /// The number of elements below `x`.
    #[inline]
    pub(crate) fn below(&self, x: u32) -> usize {
        match self {
            Mono::Plain(v) => v.partition_point(|&r| r < x),
            Mono::Packed(e) => e.lower_bound(x),
        }
    }

    /// The number of elements at most `x`.
    #[inline]
    pub(crate) fn at_most(&self, x: u32) -> usize {
        match self {
            Mono::Plain(v) => v.partition_point(|&r| r <= x),
            Mono::Packed(e) => match x.checked_add(1) {
                Some(y) => e.lower_bound(y),
                None => e.len(),
            },
        }
    }

    /// The index of `x`, if it is an element (any one of equal elements).
    #[inline]
    pub(crate) fn find(&self, x: u32) -> Option<usize> {
        match self {
            Mono::Plain(v) => v.binary_search(&x).ok(),
            Mono::Packed(e) => {
                let i = e.lower_bound(x);
                (i < e.len() && e.get(i) == x).then_some(i)
            }
        }
    }

    pub(crate) fn iter(&self) -> MonoIter<'_> {
        MonoIter {
            m: self,
            at: 0,
            end: self.len(),
            bit: 0,
        }
    }

    /// Calls `f` with the elements from index `a` to `b`, in order, decoding in place.
    #[inline]
    pub(crate) fn for_range(&self, a: usize, b: usize, mut f: impl FnMut(u32)) {
        match self {
            Mono::Plain(v) => v[a..b].iter().for_each(|&x| f(x)),
            Mono::Packed(e) => e.for_range(a, b, f),
        }
    }

    /// The elements from index `a` to `b`: borrowed when plain, decoded when packed.
    #[inline]
    pub(crate) fn range(&self, a: usize, b: usize) -> std::borrow::Cow<'_, [u32]> {
        match self {
            Mono::Plain(v) => std::borrow::Cow::Borrowed(&v[a..b]),
            Mono::Packed(e) => {
                let mut v = Vec::with_capacity(b.saturating_sub(a));
                e.for_range(a, b, |x| v.push(x));
                std::borrow::Cow::Owned(v)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn plain_mut(&mut self) -> &mut Vec<u32> {
        if let Mono::Packed(_) = self {
            *self = Mono::Plain(self.iter().collect());
        }
        match self {
            Mono::Plain(v) => v,
            Mono::Packed(_) => unreachable!("decoded above"),
        }
    }

    pub(crate) fn is_packed(&self) -> bool {
        matches!(self, Mono::Packed(_))
    }

    pub(crate) fn bytes(&self) -> usize {
        match self {
            Mono::Plain(v) => v.len() * 4,
            Mono::Packed(e) => e.bytes(),
        }
    }

    pub(crate) fn spare(&self) -> usize {
        match self {
            Mono::Plain(v) => crate::par::spare(v),
            Mono::Packed(_) => 0,
        }
    }

    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        match self {
            Mono::Plain(v) => s.push(name, v),
            Mono::Packed(e) => {
                s.push(name, e.low.words());
                s.push(name, &e.high);
                s.push(name, &e.ones);
                s.push(name, &e.zeros);
            }
        }
    }
}

/// The elements of a `Mono` in order: a packed one is decoded as it is walked, one step along
/// the high bits per element.
/// `Ints::iter`.
pub(crate) enum IntsIter<'a> {
    Plain(std::slice::Iter<'a, u32>),
    Packed(&'a Framed, std::ops::Range<usize>),
}

impl Iterator for IntsIter<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        match self {
            IntsIter::Plain(it) => it.next().copied(),
            IntsIter::Packed(f, r) => r.next().map(|i| f.get(i)),
        }
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            IntsIter::Plain(it) => it.size_hint(),
            IntsIter::Packed(_, r) => r.size_hint(),
        }
    }
    #[inline]
    fn fold<B, F: FnMut(B, u32) -> B>(self, init: B, mut f: F) -> B {
        match self {
            IntsIter::Plain(it) => it.fold(init, |b, &x| f(b, x)),
            IntsIter::Packed(p, r) => r.fold(init, |b, i| f(b, p.get(i))),
        }
    }
}

impl ExactSizeIterator for IntsIter<'_> {}

pub(crate) struct MonoIter<'a> {
    m: &'a Mono,
    at: usize,
    end: usize,
    /// In a packed sequence, the position in the high bits to look for the next one from.
    bit: usize,
}

impl Iterator for MonoIter<'_> {
    type Item = u32;
    #[inline]
    fn next(&mut self) -> Option<u32> {
        if self.at == self.end {
            return None;
        }
        let i = self.at;
        self.at += 1;
        match self.m {
            Mono::Plain(v) => Some(v[i]),
            Mono::Packed(e) => {
                while e.high[self.bit / 64] >> (self.bit % 64) & 1 == 0 {
                    self.bit += 1;
                }
                let v = ((((self.bit - i) as u64) << e.l) | e.low.get(i)) as u32;
                self.bit += 1;
                Some(v)
            }
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.end - self.at, Some(self.end - self.at))
    }
}

impl ExactSizeIterator for MonoIter<'_> {}

/// The flags byte of each row of a segment: one byte each, or in the packed profile
/// (`pack`) the fewest of 1, 2 or 4 bits that number the different ones there are. On a tree
/// with no attributes set those are two, folder or not: one bit a row, an eighth of the bytes.
#[derive(Clone, Debug, Default)]
pub(crate) struct RowFlags {
    /// The values, `8 >> shift` bits each, the first in the low bits of the first byte.
    data: Vec<u8>,
    len: usize,
    /// log2 of values per byte: 0 (a byte each), 1, 2 or 3.
    shift: u8,
    /// What each number stands for, when packed.
    of: [u8; 16],
    /// Packed, or as small as `pack` can make them.
    packed: bool,
}

impl PartialEq for RowFlags {
    fn eq(&self, other: &RowFlags) -> bool {
        self.load() == other.load()
    }
}

impl Eq for RowFlags {}

impl From<Vec<u8>> for RowFlags {
    fn from(data: Vec<u8>) -> RowFlags {
        RowFlags {
            len: data.len(),
            data,
            ..RowFlags::default()
        }
    }
}

impl RowFlags {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        if self.shift == 0 {
            self.data.len()
        } else {
            self.len
        }
    }

    /// The flags of row `i`. Panics past the end, as a slice does.
    #[inline]
    pub(crate) fn get(&self, i: usize) -> u8 {
        if self.shift == 0 {
            return self.data[i];
        }
        assert!(i < self.len, "row {i} past the end {}", self.len);
        let s = self.shift as usize;
        let width = 8 >> s;
        let at = (i & ((1 << s) - 1)) * width;
        self.of[((self.data[i >> s] >> at) & ((1u16 << width) - 1) as u8) as usize]
    }

    /// The flags of row `i` when they are a byte a row (`plain`): one indexed load. Wrong
    /// for packed flags; the caller checks `plain` once for many rows.
    #[inline(always)]
    pub(crate) fn byte(&self, i: usize) -> u8 {
        debug_assert!(self.shift == 0, "flags packed");
        self.data[i]
    }

    /// One byte a row, when not packed: a loop over many rows indexes it directly.
    #[inline]
    pub(crate) fn plain(&self) -> Option<&[u8]> {
        (self.shift == 0).then_some(&self.data[..])
    }

    /// Every row's flags, a byte each.
    pub(crate) fn load(&self) -> std::borrow::Cow<'_, [u8]> {
        match self.plain() {
            Some(v) => std::borrow::Cow::Borrowed(v),
            None => std::borrow::Cow::Owned((0..self.len()).map(|i| self.get(i)).collect()),
        }
    }

    /// Whether any row may have one of `bits` set, from what is kept beside the rows: false
    /// says that none does.
    pub(crate) fn may_have(&self, bits: u8) -> bool {
        self.shift == 0 || self.of.iter().any(|f| f & bits != 0)
    }

    /// Hold the flags in the fewest bits that tell every row's apart. More than 16 different
    /// ones, which takes nearly every mix of attributes there is, keep the byte form.
    pub(crate) fn pack(&mut self) {
        if self.packed {
            return;
        }
        self.packed = true;
        let mut met = [false; 256];
        self.data.iter().for_each(|&f| met[f as usize] = true);
        let (mut of, mut number, mut n) = ([0u8; 16], [0u8; 256], 0usize);
        for f in (0..256).filter(|&f| met[f]) {
            if n == of.len() {
                return;
            }
            of[n] = f as u8;
            number[f] = n as u8;
            n += 1;
        }
        let shift = match n {
            0..=2 => 3,
            3 | 4 => 2,
            _ => 1,
        };
        let width = 8 >> shift;
        let len = self.data.len();
        let mut data = vec![0u8; len.div_ceil(1 << shift)];
        for (i, &f) in self.data.iter().enumerate() {
            data[i >> shift] |= number[f as usize] << ((i & ((1 << shift) - 1)) * width);
        }
        *self = RowFlags {
            data,
            len,
            shift: shift as u8,
            of,
            packed: true,
        };
    }

    pub(crate) fn is_packed(&self) -> bool {
        self.packed
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        self.data.len()
    }

    /// Heap bytes allocated beyond `bytes`.
    pub(crate) fn spare(&self) -> usize {
        crate::par::spare(&self.data)
    }

    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        s.push(name, &self.data);
    }

    /// The bytes, for code that edits a segment's rows in place (tests). Packed flags are
    /// put back in the byte form first.
    #[cfg(test)]
    pub(crate) fn vec_mut(&mut self) -> &mut Vec<u8> {
        if self.packed {
            *self = RowFlags::from(self.load().into_owned());
        }
        &mut self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_flags_take_the_fewest_bits_and_read_back() {
        for (top, bytes_for_100) in [
            (0u8, 13),
            (1, 13),
            (3, 25),
            (2, 13),
            (15, 50),
            (17, 25),
            (16, 13),
            (31, 100),
        ] {
            let v: Vec<u8> = (0..100u32).map(|i| (i * 7 % 32) as u8 & top).collect();
            let mut f = RowFlags::from(v.clone());
            assert!(!f.is_packed());
            f.pack();
            assert!(f.is_packed());
            assert_eq!(f.bytes(), bytes_for_100, "flags up to {top}");
            assert_eq!(f.len(), 100);
            assert_eq!(*f.load(), *v);
            assert!((0..100).all(|i| f.get(i) == v[i]));
            assert!((0..8).all(|b| f.may_have(1 << b) == (top >> b & 1 != 0) || top == 31));
            assert_eq!(f, RowFlags::from(v));
        }
        let mut f = RowFlags::default();
        f.pack();
        assert_eq!((f.len(), f.bytes()), (0, 0));
    }
    use proptest::collection::vec;
    use proptest::prelude::*;

    fn check_mono(v: &[u32]) {
        let m = Mono::new(v.to_vec(), true);
        let plain = Mono::new(v.to_vec(), false);
        assert_eq!(m.len(), v.len());
        assert_eq!(m.iter().collect::<Vec<_>>(), v);
        let mut walked = Vec::new();
        m.for_range(0, v.len(), |x| walked.push(x));
        assert_eq!(walked, v);
        for i in 0..v.len() {
            assert_eq!(m.get(i), v[i]);
            if i + 1 < v.len() {
                assert_eq!(m.pair(i), (v[i], v[i + 1]));
            }
        }
        let max = v.last().copied().unwrap_or(0);
        let probes = (0..=max.saturating_add(3).min(2000)).chain([
            max,
            max.saturating_add(1),
            u32::MAX - 1,
            u32::MAX,
        ]);
        for x in probes {
            assert_eq!(m.below(x), plain.below(x), "below {x}");
            assert_eq!(m.at_most(x), plain.at_most(x), "at most {x}");
            let found = m.find(x);
            assert_eq!(found.is_some(), v.contains(&x), "find {x}");
            if let Some(i) = found {
                assert_eq!(v[i], x);
            }
        }
    }

    #[test]
    fn select_in_word_finds_every_bit() {
        for w in [
            1u64,
            0x8000_0000_0000_0000,
            !0,
            0xF0F0_0000_0101_8001,
            0x5555,
        ] {
            let mut k = 0;
            for bit in 0..64 {
                if w >> bit & 1 == 1 {
                    assert_eq!(select_in_word(w, k), bit, "word {w:x}, one {k}");
                    k += 1;
                }
            }
        }
    }

    #[test]
    fn elias_fano_edges() {
        check_mono(&[]);
        check_mono(&[0]);
        check_mono(&[0, 0, 0]);
        check_mono(&[5]);
        check_mono(&[u32::MAX - 1]);
        check_mono(&[0, u32::MAX - 1]);
        check_mono(&(0..1000).collect::<Vec<_>>());
        check_mono(&(0..1000).map(|i| i * 1000).collect::<Vec<_>>());
        check_mono(&(0..300).map(|i| i / 7).collect::<Vec<_>>());
    }

    #[test]
    fn fixed_width_edges() {
        let rising: Vec<u32> = (0..500).map(|i| u32::MAX - 600 + i).collect();
        for v in [
            vec![],
            vec![0, 0],
            vec![u32::MAX, 0, 7],
            (0..500).collect(),
            rising,
        ] {
            let i = Ints::new(v.clone(), true);
            assert!(i.is_packed());
            assert_eq!(i.iter().collect::<Vec<_>>(), v);
            assert_eq!(&*i.to_plain(), v.as_slice());
        }
        // IDs handed out in order take no bits, and a narrow range only its own.
        let ids = Framed::new(&(1000..5000).collect::<Vec<u32>>());
        assert_eq!((ids.f.width, ids.step), (0, 1));
        let near = Framed::new(&[70_000, 70_003, 70_001, 70_002]);
        assert_eq!((near.f.width, near.step, near.min), (2, 0, 70_000));
    }

    proptest! {
        #![proptest_config(testkit::config(256))]

        #[test]
        fn elias_fano_reads_back_what_it_was_given(
            mut v in vec(0u32..5000, 0..400),
            scale in 1u32..100_000,
        ) {
            for x in &mut v {
                *x = x.saturating_mul(scale);
            }
            v.sort_unstable();
            check_mono(&v);
        }

        #[test]
        fn packed_ints_read_as_the_plain_ones(
            v in vec(any::<u32>().prop_map(|x| x >> (x % 32)), 0..300),
        ) {
            let packed = Ints::new(v.clone(), true);
            prop_assert_eq!(packed.len(), v.len());
            prop_assert_eq!(packed.iter().collect::<Vec<_>>(), v.clone());
            prop_assert_eq!(&*packed.to_plain(), v.as_slice());
        }
    }
}
