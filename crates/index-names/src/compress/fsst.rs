//! The symbol tables of compressed pages (FSST), and the varints beside their codes: training,
//! coding and decoding.

use crate::fold::SEP;
use std::collections::HashMap;

/// The escape code: the next byte is a literal.
pub(super) const ESC: u8 = 255;
/// Symbols per table; the codes below `ESC`.
pub(super) const SYMBOLS: usize = 255;
/// The longest symbol.
pub(super) const SYM_MAX: usize = 8;
/// FSST generations per training.
const GENERATIONS: usize = 5;

#[inline(always)]
fn load8(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("eight bytes"))
}

#[inline(always)]
fn mask(len: usize) -> u64 {
    if len >= 8 {
        u64::MAX
    } else {
        (1u64 << (8 * len)) - 1
    }
}

#[inline(always)]
pub(super) fn put_varint(out: &mut Vec<u8>, mut v: usize) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A varint (`put_varint`) of bytes that may come from a file: `None` past the end of `src`
/// or past 64 bits.
#[inline(always)]
pub(super) fn varint_in(src: &[u8], i: &mut usize) -> Option<usize> {
    let mut v = 0usize;
    let mut shift = 0;
    loop {
        let b = *src.get(*i)?;
        *i += 1;
        if shift >= usize::BITS {
            return None;
        }
        v |= ((b & 0x7f) as usize) << shift;
        if b < 0x80 {
            return Some(v);
        }
        shift += 7;
    }
}

/// One FSST symbol table.
#[derive(Clone)]
pub(super) struct Table {
    /// Each code's symbol, little endian, zero above its length.
    pub(super) sym: Vec<u64>,
    /// Each code's symbol length; 0 for a code with no symbol.
    pub(super) len: Vec<u8>,
    /// 1 when the code's symbol ends with the terminator.
    ends: Vec<u8>,
    /// The codes by first byte, longest symbol first: `order[first[b]..first[b + 1]]`.
    first: Vec<u16>,
    order: Vec<u8>,
}

impl Table {
    pub(super) fn from_symbols(list: &[(u64, u8)]) -> Table {
        assert!(list.len() <= SYMBOLS);
        let mut sym = vec![0u64; 256];
        let mut len = vec![0u8; 256];
        let mut ends = vec![0u8; 256];
        for (c, &(s, l)) in list.iter().enumerate() {
            sym[c] = s;
            len[c] = l;
            ends[c] = ((s >> (8 * (l as u64 - 1))) as u8 == SEP) as u8;
        }
        let mut codes: Vec<u8> = (0..list.len() as u8).collect();
        codes.sort_by_key(|&c| (sym[c as usize] as u8, std::cmp::Reverse(len[c as usize])));
        let mut first = vec![0u16; 257];
        for &c in &codes {
            first[sym[c as usize] as u8 as usize + 1] += 1;
        }
        for b in 0..256 {
            first[b + 1] += first[b];
        }
        Table {
            sym,
            len,
            ends,
            first,
            order: codes,
        }
    }

    /// A table holding only the terminator's symbol: every other byte is escaped.
    pub(super) fn empty() -> Table {
        Table::from_symbols(&[(SEP as u64, 1)])
    }

    #[cfg(test)]
    pub(super) fn symbols(&self) -> usize {
        self.len.iter().filter(|&&l| l > 0).count()
    }

    /// The longest symbol at `s[i..end]`, as `(code, length)`, or `(256 + byte, 1)` when none
    /// covers the byte. `s` must be readable for `SYM_MAX` bytes past `i`.
    #[inline(always)]
    fn longest(&self, s: &[u8], i: usize, end: usize) -> (usize, usize) {
        let b = s[i] as usize;
        let w = load8(s, i);
        let rest = end - i;
        for &c in &self.order[self.first[b] as usize..self.first[b + 1] as usize] {
            let l = self.len[c as usize] as usize;
            if l <= rest && w & mask(l) == self.sym[c as usize] {
                return (c as usize, l);
            }
        }
        (256 + b, 1)
    }

    /// Append the codes of `s[..end]` to `out`. `s` must be readable for `SYM_MAX` bytes past
    /// `end`.
    pub(super) fn encode(&self, s: &[u8], end: usize, out: &mut Vec<u8>) {
        let mut i = 0;
        while i < end {
            let (c, l) = self.longest(s, i, end);
            if c < 256 {
                out.push(c as u8);
            } else {
                out.push(ESC);
                out.push(s[i]);
            }
            i += l;
        }
    }

    /// The number of code bytes `encode` would write for `s[from..end]`.
    pub(super) fn cost(&self, s: &[u8], from: usize, end: usize) -> usize {
        let (mut i, mut n) = (from, 0);
        while i < end {
            let (c, l) = self.longest(s, i, end);
            n += 1 + (c >= 256) as usize;
            i += l;
        }
        n
    }

    /// Train a table on a code stream: suffixes, each ending in the terminator, one after
    /// another, readable for `SYM_MAX` bytes past `end`. The FSST paper's bottom-up procedure:
    /// each generation codes the sample with the table so far and keeps the 255 symbols, and
    /// pairs of adjacent symbols, that save the most bytes. A terminator may only end a symbol,
    /// and the terminator's own symbol is always kept.
    pub(super) fn train(s: &[u8], end: usize) -> Table {
        const N: usize = 512;
        let mut t = Table::empty();
        let mut c1 = vec![0u64; N];
        let mut c2 = vec![0u32; N * N];
        for gen in 0..GENERATIONS {
            c1.fill(0);
            c2.fill(0);
            let (mut i, mut prev) = (0usize, usize::MAX);
            while i < end {
                let (c, l) = t.longest(s, i, end);
                c1[c] += 1;
                if l > 1 {
                    c1[256 + s[i] as usize] += 1;
                }
                if prev != usize::MAX {
                    c2[prev * N + c] = c2[prev * N + c].saturating_add(1);
                }
                prev = c;
                i += l;
            }
            let bytes_of = |c: usize| -> (u64, usize) {
                if c >= 256 {
                    ((c - 256) as u64, 1)
                } else {
                    (t.sym[c], t.len[c] as usize)
                }
            };
            let mut gains: HashMap<(u64, u8), u64> = HashMap::new();
            for (c, &n) in c1.iter().enumerate() {
                if n > 0 {
                    let (b, l) = bytes_of(c);
                    *gains.entry((b, l as u8)).or_default() += n * l as u64;
                }
            }
            if gen + 1 < GENERATIONS {
                for a in (0..N).filter(|&a| c1[a] > 0) {
                    let (ba, la) = bytes_of(a);
                    // A symbol that ends in the terminator cannot be extended.
                    if la >= SYM_MAX || (ba >> (8 * (la - 1))) as u8 == SEP {
                        continue;
                    }
                    for b in (0..N).filter(|&b| c2[a * N + b] > 0) {
                        let (bb, lb) = bytes_of(b);
                        let l = (la + lb).min(SYM_MAX);
                        let joined = (ba | bb << (8 * la)) & mask(l);
                        // The terminator only as the last byte.
                        let inner = joined & mask(l - 1);
                        if (0..l - 1).any(|k| (inner >> (8 * k)) as u8 == SEP) {
                            continue;
                        }
                        *gains.entry((joined, l as u8)).or_default() +=
                            c2[a * N + b] as u64 * l as u64;
                    }
                }
            }
            let mut v: Vec<((u64, u8), u64)> = gains
                .into_iter()
                .filter(|&((b, l), _)| (0..l as usize - 1).all(|k| (b >> (8 * k)) as u8 != SEP))
                .collect();
            v.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            v.truncate(SYMBOLS);
            if !v.iter().any(|&(k, _)| k == (SEP as u64, 1)) {
                v.truncate(SYMBOLS - 1);
                v.push(((SEP as u64, 1), 0));
            }
            let list: Vec<(u64, u8)> = v.into_iter().map(|x| x.0).collect();
            t = Table::from_symbols(&list);
        }
        t
    }

    /// Decode the codes `src[i..end]` into `out` from 0, and record in `ends` where each
    /// terminator lands. Returns the number of terminators; `None` when the decoded bytes
    /// plus `SYM_MAX` would not fit in `out`, or the terminators in `ends` with one element to
    /// spare, or a terminator is escaped, which would not be counted (codes from a damaged
    /// file: the coder has a symbol for it). `src` must be readable one byte past `end`.
    #[inline(always)]
    pub(super) fn decode_ends(
        &self,
        src: &[u8],
        mut i: usize,
        end: usize,
        out: &mut [u8],
        ends: &mut [u32],
    ) -> Option<usize> {
        let sym: &[u64; 256] = self.sym.as_slice().try_into().expect("256 codes");
        let len: &[u8; 256] = self.len.as_slice().try_into().expect("256 codes");
        let ze: &[u8; 256] = self.ends.as_slice().try_into().expect("256 codes");
        let (mut o, mut ne) = (0usize, 0usize);
        macro_rules! one {
            ($c:expr) => {{
                let c = $c as usize;
                out[o..o + 8].copy_from_slice(&sym[c].to_le_bytes());
                o += len[c] as usize;
                // A code with no symbol (only in a damaged file) adds nothing and ends nothing.
                ends[ne] = o.wrapping_sub(1) as u32;
                ne += ze[c] as usize;
            }};
        }
        // Four codes write at most `4 * SYM_MAX` bytes and four terminators.
        let (out_max, ends_max) = (out.len(), ends.len());
        while i + 4 <= end {
            if o + 4 * SYM_MAX > out_max || ne + 4 >= ends_max {
                return None;
            }
            let v = u32::from_le_bytes(src[i..i + 4].try_into().expect("four bytes"));
            // A byte of 255 (the escape) among the four?
            let esc = (!v).wrapping_sub(0x0101_0101) & v & 0x8080_8080;
            if esc == 0 {
                let b = v.to_le_bytes();
                one!(b[0]);
                one!(b[1]);
                one!(b[2]);
                one!(b[3]);
                i += 4;
            } else {
                let c = src[i];
                if c != ESC {
                    one!(c);
                    i += 1;
                } else {
                    if src[i + 1] == SEP {
                        return None;
                    }
                    out[o] = src[i + 1];
                    o += 1;
                    i += 2;
                }
            }
        }
        while i < end {
            if o + SYM_MAX > out_max || ne + 1 >= ends_max {
                return None;
            }
            let c = src[i];
            if c != ESC {
                one!(c);
                i += 1;
            } else {
                if src[i + 1] == SEP {
                    return None;
                }
                out[o] = src[i + 1];
                o += 1;
                i += 2;
            }
        }
        Some(ne)
    }
}

/// Whether a 32-bit word holds a byte of 255. Used to test the decoder's fast check.
#[cfg(test)]
pub(super) fn has_esc(v: u32) -> bool {
    v.to_le_bytes().contains(&ESC)
}
