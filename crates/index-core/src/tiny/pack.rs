//! Pages of fixed-width columns, each column bit packed by frame of reference.
//!
//! The tiny file's number sections (the rows, the sorted copies and the names' sizes and times)
//! were fixed-width records: two thirds of the file, mostly zero bits. A packed page holds as
//! many entries as fit, each column as its least value on the page and every entry's distance
//! from it in the fewest bits that hold the page's largest: a page's sizes or times are close
//! together (a folder's files, a stretch of a sorted copy), so most columns take a few bits.
//! Any entry of a page is read alone, in a few shifts, as a fixed-width record was.
//!
//! A page: entries u16, columns u8, then per column its bits u8 and its least value as a
//! varint, then each column's bits in entry order, from the byte after the head, a column
//! starting on a byte. Pages are filled in turn, so a section's entries are in order across its
//! pages, and a section has the first entry of each page beside it as its fences (u32s).

use super::format::{get_varint, put_varint, PAGE};
use crate::packed::bits_for;

/// The most columns a packed page holds.
pub(crate) const MAX_COLS: usize = 8;

/// A packed page's head read back: where each column's bits are.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cols {
    pub(crate) n: usize,
    base: [u64; MAX_COLS],
    bits: [u8; MAX_COLS],
    /// Bit offset of each column's first entry.
    start: [usize; MAX_COLS],
}

impl Cols {
    /// The head of `page`, which should hold `n` entries of `cols` columns; `None` for a page
    /// that does not (a damaged or forged file).
    pub(crate) fn parse(page: &[u8], cols: usize, n: usize) -> Option<Cols> {
        if page.len() < PAGE || cols > MAX_COLS || page[2] as usize != cols {
            return None;
        }
        let count = u16::from_le_bytes([page[0], page[1]]) as usize;
        if count != n {
            return None;
        }
        let mut c = Cols {
            n,
            ..Cols::default()
        };
        let mut at = 3usize;
        for k in 0..cols {
            let bits = *page.get(at)?;
            at += 1;
            if bits > 64 {
                return None;
            }
            c.bits[k] = bits;
            c.base[k] = get_varint(page, &mut at)?;
        }
        let mut bit = at * 8;
        for k in 0..cols {
            c.start[k] = bit;
            bit += (n * c.bits[k] as usize).next_multiple_of(8);
        }
        (bit <= PAGE * 8).then_some(c)
    }

    /// Column `c` of entry `i` (`i < n`, `c` below the page's columns).
    #[inline]
    pub(crate) fn get(&self, page: &[u8], i: usize, c: usize) -> u64 {
        let w = self.bits[c] as usize;
        if w == 0 {
            return self.base[c];
        }
        let pos = self.start[c] + i * w;
        let byte = pos >> 3;
        let sh = pos & 7;
        // Most columns are narrow: one 8-byte load holds the value.
        if w < 64 && w + sh <= 64 {
            if let Some(s) = page.get(byte..byte + 8) {
                let x = u64::from_le_bytes(s.try_into().expect("8 bytes"));
                return self.base[c].wrapping_add((x >> sh) & ((1u64 << w) - 1));
            }
        }
        let x = match page.get(byte..byte + 16) {
            Some(s) => u128::from_le_bytes(s.try_into().expect("16 bytes")),
            None => {
                let mut b = [0u8; 16];
                let s = page.get(byte..).unwrap_or(&[]);
                let k = s.len().min(16);
                b[..k].copy_from_slice(&s[..k]);
                u128::from_le_bytes(b)
            }
        };
        let v = (x >> sh) as u64;
        let v = if w == 64 { v } else { v & ((1u64 << w) - 1) };
        self.base[c].wrapping_add(v)
    }
}

fn varint_len(v: u64) -> usize {
    (bits_for(v).max(1) as usize).div_ceil(7)
}

/// Entries gathered into packed pages: `push` each in order, and `take` a full page's bytes
/// when it says one is ready.
pub(crate) struct Packer {
    cols: usize,
    /// The page being filled, column by column.
    vals: Vec<Vec<u64>>,
    lo: [u64; MAX_COLS],
    hi: [u64; MAX_COLS],
    /// Entries before the page being filled.
    done: u64,
    /// The first entry of each page written.
    pub(crate) fences: Vec<u32>,
    page: Vec<u8>,
}

impl Packer {
    pub(crate) fn new(cols: usize) -> Packer {
        assert!((1..=MAX_COLS).contains(&cols));
        Packer {
            cols,
            vals: vec![Vec::new(); cols],
            lo: [u64::MAX; MAX_COLS],
            hi: [0; MAX_COLS],
            done: 0,
            fences: Vec::new(),
            page: vec![0u8; PAGE + 16],
        }
    }

    fn len(&self) -> usize {
        self.vals[0].len()
    }

    /// The bytes a page of the entries so far and `e` takes.
    fn need(&self, e: &[u64]) -> usize {
        let n = self.len() + 1;
        let mut head = 3;
        let mut body = 0;
        for k in 0..self.cols {
            let lo = self.lo[k].min(e[k]);
            let hi = self.hi[k].max(e[k]);
            head += 1 + varint_len(lo);
            body += (n * bits_for(hi - lo) as usize).div_ceil(8);
        }
        head + body
    }

    /// Add entry `e` (`cols` values). Returns the bytes of the page it closed, when it did not
    /// fit on the page being filled (then it starts the next).
    pub(crate) fn push(&mut self, e: &[u64]) -> Option<&[u8]> {
        debug_assert_eq!(e.len(), self.cols);
        let n = self.len();
        let full = n > 0 && (n == u16::MAX as usize || self.need(e) > PAGE);
        let closed = full.then(|| self.close());
        if closed.is_some() || n == 0 {
            self.fences.push(self.done as u32);
        }
        for k in 0..self.cols {
            self.vals[k].push(e[k]);
            self.lo[k] = self.lo[k].min(e[k]);
            self.hi[k] = self.hi[k].max(e[k]);
        }
        closed.map(|len| &self.page[..len])
    }

    /// The last page's bytes, if any entries wait.
    pub(crate) fn finish(&mut self) -> Option<&[u8]> {
        (self.len() > 0)
            .then(|| self.close())
            .map(|len| &self.page[..len])
    }

    /// Pack the waiting entries into `page`, returning its length, and start a new page.
    fn close(&mut self) -> usize {
        let n = self.len();
        self.page.fill(0);
        self.page[0..2].copy_from_slice(&(n as u16).to_le_bytes());
        self.page[2] = self.cols as u8;
        let mut head = Vec::with_capacity(3 + self.cols * 11);
        head.extend_from_slice(&self.page[0..3]);
        let mut widths = [0u8; MAX_COLS];
        for k in 0..self.cols {
            widths[k] = bits_for(self.hi[k] - self.lo[k]);
            head.push(widths[k]);
            put_varint(&mut head, self.lo[k]);
        }
        self.page[..head.len()].copy_from_slice(&head);
        let mut bit = head.len() * 8;
        for k in 0..self.cols {
            let w = widths[k] as usize;
            if w > 0 {
                let lo = self.lo[k];
                for (i, &v) in self.vals[k].iter().enumerate() {
                    let pos = bit + i * w;
                    let byte = pos >> 3;
                    let x = ((v - lo) as u128) << (pos & 7);
                    let span = (w + (pos & 7)).div_ceil(8);
                    for (j, b) in x.to_le_bytes()[..span].iter().enumerate() {
                        self.page[byte + j] |= b;
                    }
                }
            }
            bit += (n * w).next_multiple_of(8);
            self.vals[k].clear();
            self.lo[k] = u64::MAX;
            self.hi[k] = 0;
        }
        debug_assert!(bit <= PAGE * 8);
        self.done += n as u64;
        bit / 8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(cols: usize, entries: &[Vec<u64>]) -> (Vec<Vec<u8>>, Vec<u32>) {
        let mut p = Packer::new(cols);
        let mut out = Vec::new();
        for e in entries {
            if let Some(b) = p.push(e) {
                out.push(b.to_vec());
            }
        }
        if let Some(b) = p.finish() {
            out.push(b.to_vec());
        }
        let fences = std::mem::take(&mut p.fences);
        (out, fences)
    }

    fn round_trip(cols: usize, entries: Vec<Vec<u64>>) {
        let (out, fences) = pages(cols, &entries);
        assert_eq!(out.len(), fences.len());
        let mut got = Vec::new();
        for (k, b) in out.iter().enumerate() {
            assert!(b.len() <= PAGE);
            let mut page = b.clone();
            page.resize(PAGE, 0);
            let end = fences.get(k + 1).map_or(entries.len(), |&f| f as usize);
            let n = end - fences[k] as usize;
            let c = Cols::parse(&page, cols, n).expect("a page");
            for i in 0..n {
                got.push((0..cols).map(|j| c.get(&page, i, j)).collect::<Vec<u64>>());
            }
        }
        assert_eq!(got, entries);
    }

    #[test]
    fn entries_come_back_as_given() {
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for cols in [1, 3, 8] {
            for spread in [0u32, 1, 7, 20, 33, 63, 64] {
                let entries: Vec<Vec<u64>> = (0..5000)
                    .map(|_| {
                        (0..cols)
                            .map(|_| {
                                let v = next();
                                if spread == 64 {
                                    v
                                } else {
                                    (1 << 40) + (v & ((1u64 << spread) - 1))
                                }
                            })
                            .collect()
                    })
                    .collect();
                round_trip(cols, entries);
            }
        }
        // Extremes, and a page of one value only.
        round_trip(2, vec![vec![0, u64::MAX], vec![u64::MAX, 0], vec![5, 5]]);
        round_trip(1, vec![vec![7]; 70_000]);
        round_trip(1, vec![]);
    }

    #[test]
    fn a_page_that_does_not_fit_is_refused() {
        let (out, _) = pages(2, &[vec![1, 2], vec![3, 4]]);
        let mut page = out[0].clone();
        page.resize(PAGE, 0);
        assert!(Cols::parse(&page, 2, 3).is_none());
        assert!(Cols::parse(&page, 3, 2).is_none());
        page[3] = 65;
        assert!(Cols::parse(&page, 2, 2).is_none());
        // A column's bits past the page.
        let mut big = vec![0u8; PAGE];
        big[0..2].copy_from_slice(&u16::MAX.to_le_bytes());
        big[2] = 1;
        big[3] = 64;
        assert!(Cols::parse(&big, 1, u16::MAX as usize).is_none());
    }
}
