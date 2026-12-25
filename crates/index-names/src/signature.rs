//! Pre-filter: which 4 KiB windows of the dictionary can contain a query.
//!
//! Every three-byte sequence (trigram) is hashed to one of `BUCKETS` buckets, and every
//! four-byte sequence (quadgram) to one of another `BUCKETS`. For each bucket there is one bit
//! per window, set when a gram of that bucket starts in the window. A query can only match in a
//! window whose bit is set for every one of the query's trigrams and quadgrams. The quadgram
//! rows keep a common trigram's bucket-mates from passing a window for a longer query (in
//! separate tables, not one shared table, so that three-byte queries filter as before).

use crate::dict::{ArenaSource, Dictionary, BLOCK};
use crate::fold::{fold_byte, SEP};
use crate::needle::{Needle, MAX_NEEDLE};
use crate::search::split_lanes;
use std::ops::Range;

/// Window size in blocks: 64 blocks of 64 bytes = 4 KiB.
pub(crate) const WINDOW_BLOCKS: usize = 64;
/// Number of hash buckets per gram length. Must be a power of two.
pub(crate) const BUCKETS: usize = 4096;
/// Rows: `BUCKETS` trigram rows, then `BUCKETS` quadgram rows.
pub(crate) const ROWS: usize = 2 * BUCKETS;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Signatures {
    /// 64-bit words per bucket.
    words: usize,
    /// Number of windows.
    windows: usize,
    /// `ROWS` rows of `words` words. Bit `w` of row `b` is set when a trigram (rows below
    /// `BUCKETS`) or quadgram (rows from `BUCKETS`) of bucket `b` starts in window `w`.
    pub slices: Vec<u64>,
}

#[inline]
fn bucket(a: u8, b: u8, c: u8) -> usize {
    let key = ((a as u32) << 16) | ((b as u32) << 8) | c as u32;
    (key.wrapping_mul(0x9E37_79B1) >> (32 - BUCKETS.trailing_zeros())) as usize
}

/// The row of a quadgram: `BUCKETS` plus its bucket, from fmix32 (murmur3's finalizer) so that
/// it shares no structure with the trigram hash.
#[inline]
fn quad_row(a: u8, b: u8, c: u8, d: u8) -> usize {
    let mut h = u32::from_be_bytes([a, b, c, d]);
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    BUCKETS + (h >> (32 - BUCKETS.trailing_zeros())) as usize
}

/// The bytes whose trigrams window `w` records, in a dictionary of `len` bytes: the window itself
/// and `MAX_NEEDLE` bytes past it, so that a match that starts in the window has all its
/// trigrams inside. Proved in `proofs` below.
#[inline]
fn window_bytes(w: usize, len: usize) -> (usize, usize) {
    let wbytes = WINDOW_BLOCKS * BLOCK;
    (w * wbytes, ((w + 1) * wbytes + MAX_NEEDLE).min(len))
}

/// Call `set(row, w)` for every gram that window `w` of `windows` records and whose row is in
/// `rows`. `raw` holds the names' bytes from `x0` on, out of `len`.
#[inline]
fn each_gram(
    raw: &[u8],
    x0: usize,
    len: usize,
    windows: Range<usize>,
    rows: Range<usize>,
    mut set: impl FnMut(usize, usize),
) {
    let mut folded = Vec::with_capacity(WINDOW_BLOCKS * BLOCK + MAX_NEEDLE);
    for w in windows {
        let (a, b) = window_bytes(w, len);
        folded.clear();
        folded.extend(raw[a - x0..b - x0].iter().map(|&c| fold_byte(c)));
        // SEP folds to itself, and no gram that holds it is recorded.
        if rows.start < BUCKETS {
            for t in folded.windows(3) {
                if t[0] == SEP || t[1] == SEP || t[2] == SEP {
                    continue;
                }
                let row = bucket(t[0], t[1], t[2]);
                if rows.contains(&row) {
                    set(row, w);
                }
            }
        }
        if rows.end > BUCKETS {
            for t in folded.windows(4) {
                if t[0] == SEP || t[1] == SEP || t[2] == SEP || t[3] == SEP {
                    continue;
                }
                let row = quad_row(t[0], t[1], t[2], t[3]);
                if rows.contains(&row) {
                    set(row, w);
                }
            }
        }
    }
}

impl Signatures {
    pub fn build(dict: &Dictionary) -> Signatures {
        // A run of 16 words covers 4 MiB of names; less is not worth a thread.
        let words = dict.blocks().div_ceil(WINDOW_BLOCKS).div_ceil(64);
        Signatures::build_in(dict, split_lanes().min(words / 16))
    }

    /// `build` with the windows cut into up to `lanes` runs of whole words, each run's bits
    /// set on a thread of its own and then copied into place.
    fn build_in(dict: &Dictionary, lanes: usize) -> Signatures {
        let len = dict.len_bytes();
        let windows = dict.blocks().div_ceil(WINDOW_BLOCKS);
        let words = windows.div_ceil(64);
        let arena = dict.arena();
        // A run of words `a..b`: its rows, `ROWS` of `b - a` words each.
        let run = |a: usize, b: usize| {
            let width = b - a;
            let mut slices = vec![0u64; ROWS * width];
            let windows = a * 64..(b * 64).min(windows);
            each_gram(arena, 0, len, windows, 0..ROWS, |row, w| {
                slices[row * width + w / 64 - a] |= 1u64 << (w % 64)
            });
            slices
        };
        let lanes = lanes.min(words).max(1);
        let cuts: Vec<usize> = (0..=lanes).map(|k| words * k / lanes).collect();
        let slices = if lanes == 1 {
            run(0, words)
        } else {
            let parts = crate::par::run_all(cuts.windows(2).map(|c| {
                let (a, b) = (c[0], c[1]);
                move || run(a, b)
            }));
            let mut slices = vec![0u64; ROWS * words];
            for (c, part) in cuts.windows(2).zip(&parts) {
                let (a, width) = (c[0], c[1] - c[0]);
                for h in 0..ROWS {
                    slices[h * words + a..h * words + a + width]
                        .copy_from_slice(&part[h * width..(h + 1) * width]);
                }
            }
            slices
        };
        Signatures {
            words,
            windows,
            slices,
        }
    }

    /// Bytes of the signatures of names of `len` raw bytes.
    pub fn streamed_bytes(len: usize) -> u64 {
        (ROWS * len.div_ceil(BLOCK).div_ceil(WINDOW_BLOCKS).div_ceil(64) * 8) as u64
    }

    /// The rows `build` makes of the names that `src` holds, made a band of rows at a time so
    /// that about `band_bytes` of them are in memory at once (one pass over the names per
    /// band), on up to `lanes` threads: each row's words go to `out`, row after row.
    pub fn write_streamed(
        src: &dyn ArenaSource,
        lanes: usize,
        band_bytes: usize,
        out: &mut dyn FnMut(&[u64]) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let len = src.len();
        let windows = len.div_ceil(BLOCK).div_ceil(WINDOW_BLOCKS);
        let words = windows.div_ceil(64);
        if words == 0 {
            return Ok(());
        }
        let per_band = (band_bytes / (words * 8)).clamp(1, ROWS);
        let lanes = lanes.min(words).max(1);
        let cuts: Vec<usize> = (0..=lanes).map(|k| words * k / lanes).collect();
        for r0 in (0..ROWS).step_by(per_band) {
            let r1 = (r0 + per_band).min(ROWS);
            // Words `a..b` of rows `r0..r1`, `r1 - r0` rows of `b - a` words.
            let run = |a: usize, b: usize| -> std::io::Result<Vec<u64>> {
                let width = b - a;
                let mut slices = vec![0u64; (r1 - r0) * width];
                let mut buf = Vec::new();
                for word in a..b {
                    let ws = word * 64..((word + 1) * 64).min(windows);
                    let x0 = window_bytes(ws.start, len).0;
                    let raw = src.read(x0, window_bytes(ws.end - 1, len).1, &mut buf)?;
                    each_gram(raw, x0, len, ws, r0..r1, |row, w| {
                        slices[(row - r0) * width + word - a] |= 1u64 << (w % 64)
                    });
                }
                Ok(slices)
            };
            let run = &run;
            let parts = crate::par::run_all(cuts.windows(2).map(|c| {
                let (a, b) = (c[0], c[1]);
                move || run(a, b)
            }));
            let parts = parts.into_iter().collect::<std::io::Result<Vec<_>>>()?;
            for row in 0..r1 - r0 {
                for (c, part) in cuts.windows(2).zip(&parts) {
                    let width = c[1] - c[0];
                    out(&part[row * width..(row + 1) * width])?;
                }
            }
        }
        Ok(())
    }

    /// The signatures of `dict` as saved: one row of words per bucket. Checks only that there
    /// are as many words as `dict` has windows; the audit checks they are `dict`'s.
    pub fn from_saved(dict: &Dictionary, slices: Vec<u64>) -> Result<Signatures, String> {
        let windows = dict.blocks().div_ceil(WINDOW_BLOCKS);
        let words = windows.div_ceil(64);
        if slices.len() != ROWS * words {
            return Err("the signatures do not have one row per bucket for the names".into());
        }
        Ok(Signatures {
            words,
            windows,
            slices,
        })
    }

    pub(crate) fn windows(&self) -> usize {
        self.windows
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        s.push("signatures", &self.slices);
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        self.slices.len() * 8
    }

    /// One bit per window: set when the window may contain a match start. `None` when the query
    /// is shorter than three bytes and so cannot be filtered.
    pub(crate) fn candidates(&self, nd: &Needle) -> Option<Vec<u64>> {
        let q = nd.folded();
        if q.len() < 3 {
            return None;
        }
        let tri = q.windows(3).map(|t| bucket(t[0], t[1], t[2]));
        let quad = q.windows(4).map(|t| quad_row(t[0], t[1], t[2], t[3]));
        let mut acc = vec![!0u64; self.words];
        for h in tri.chain(quad) {
            let row = &self.slices[h * self.words..(h + 1) * self.words];
            for (x, y) in acc.iter_mut().zip(row) {
                *x &= *y;
            }
        }
        Some(acc)
    }

    /// True when every bit set in `other` is also set in `self`.
    pub(crate) fn covers(&self, other: &Signatures) -> bool {
        self.words == other.words
            && self.windows == other.windows
            && self
                .slices
                .iter()
                .zip(&other.slices)
                .all(|(mine, theirs)| theirs & !mine == 0)
    }
}

/// Bounded proofs, run with `cargo kani -p index-names` (the deep tier).
///
/// That a window's signature never excludes a window where a match starts rests on three facts. A match's bytes are not `SEP` and fold to the query's bytes (the byte
/// test proof in `needle`), so each of its trigrams and quadgrams lands in the row the query's
/// gram does: `build` and `candidates` call the same `bucket` and `quad_row` on folded bytes.
/// And every gram of a match that starts in window `w` lies inside the bytes the window
/// records, proved here.
#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof]
    fn every_gram_of_a_match_starting_in_a_window_is_recorded_by_it() {
        let len: usize = kani::any();
        let w: usize = kani::any();
        let start: usize = kani::any();
        let n: usize = kani::any();
        // The gram length: trigrams and quadgrams.
        let g: usize = kani::any();
        kani::assume(g == 3 || g == 4);
        // A dictionary under 2^40 bytes, which keeps the arithmetic free of overflow, as the
        // build's own allocation does.
        kani::assume(len < 1 << 40);
        kani::assume(n >= g && n <= MAX_NEEDLE);
        // The match lies inside the dictionary and starts in window `w`.
        kani::assume(start < len && n <= len - start);
        let wbytes = WINDOW_BLOCKS * BLOCK;
        kani::assume(start / wbytes == w);
        let (a, b) = window_bytes(w, len);
        let t: usize = kani::any();
        kani::assume(t >= start && t - start <= n - g);
        assert!(a <= t && t + g <= b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(n: usize) -> Dictionary {
        // names of about 12 bytes: n = 2000 gives about 26 KiB, 7 windows
        Dictionary::build(
            (0..n).map(|i| (format!("item{:05}.dat", i * 7919 % 100_000).into_bytes(), 1)),
        )
        .unwrap()
    }

    #[test]
    fn built_in_runs_equals_built_whole() {
        let d = Dictionary::build(
            (0..120_000u32).map(|i| (format!("n{:07}x.d", i * 7919 % 1_000_000).into_bytes(), 1)),
        )
        .unwrap();
        let one = Signatures::build_in(&d, 1);
        assert!(one.words >= 5, "{} words", one.words);
        for lanes in 2..=7 {
            assert_eq!(Signatures::build_in(&d, lanes), one, "{lanes} lanes");
        }
    }

    fn window_bit(words: &[u64], w: usize) -> bool {
        words[w / 64] & (1u64 << (w % 64)) != 0
    }

    #[test]
    fn window_count_covers_the_dictionary() {
        let d = dict(2000);
        let s = Signatures::build(&d);
        assert_eq!(s.windows(), d.blocks().div_ceil(WINDOW_BLOCKS));
        assert!(s.windows() >= 6);
    }

    #[test]
    fn short_queries_are_not_filtered() {
        let d = dict(100);
        let s = Signatures::build(&d);
        assert!(s.candidates(&Needle::new(b"it", &d).unwrap()).is_none());
        assert!(s.candidates(&Needle::new(b"ite", &d).unwrap()).is_some());
    }

    #[test]
    fn every_window_with_a_match_start_is_a_candidate() {
        let d = dict(2000);
        let s = Signatures::build(&d);
        let wbytes = WINDOW_BLOCKS * BLOCK;
        for q in [&b"item0"[..], b"7.dat", b"TEM", b"123", b"0001", b".da"] {
            let nd = Needle::new(q, &d).unwrap();
            let cand = s.candidates(&nd).unwrap();
            let arena = &d.arena()[..d.len_bytes()];
            for start in 0..arena.len().saturating_sub(nd.len() - 1) {
                let here = &arena[start..start + nd.len()];
                if here
                    .iter()
                    .zip(nd.folded())
                    .all(|(&a, &b)| fold_byte(a) == b)
                {
                    assert!(
                        window_bit(&cand, start / wbytes),
                        "query {:?} match at {start} filtered out",
                        String::from_utf8_lossy(q)
                    );
                }
            }
        }
    }

    #[test]
    fn a_match_that_straddles_a_window_edge_keeps_its_window() {
        // 409 names of 9 bytes + terminator fill bytes 0..4090. The next name starts at 4090, so
        // "needle" starts at byte 4093 in window 0 and ends at byte 4098 in window 1. None of its
        // trigrams occurs anywhere else.
        let mut names: Vec<(Vec<u8>, u32)> = (0..409)
            .map(|i| (format!("aa{i:07}").into_bytes(), 1))
            .collect();
        names.push((b"ab-needle-tail".to_vec(), 1));
        names.extend((0..500).map(|i| (format!("zz{i:07}").into_bytes(), 1)));
        let d = Dictionary::build(names).unwrap();
        let start = d.arena().windows(6).position(|w| w == b"needle").unwrap();
        assert_eq!(start, 4093);
        let s = Signatures::build(&d);
        let cand = s.candidates(&Needle::new(b"needle", &d).unwrap()).unwrap();
        assert!(
            window_bit(&cand, 0),
            "the window where the match starts must stay a candidate"
        );
    }

    #[test]
    fn the_longest_query_straddling_a_window_edge_keeps_its_window() {
        // A 64-byte query starting on the last byte of window 0 (byte 4095). Its last trigram
        // starts at byte 4156, which only the full MAX_NEEDLE overhang covers.
        let query: Vec<u8> = (0..64usize)
            .map(|i| b'c' + ((i * 5 + i / 7) % 20) as u8)
            .collect();
        let mut names: Vec<(Vec<u8>, u32)> = (0..409)
            .map(|i| (format!("aa{i:07}").into_bytes(), 1))
            .collect();
        let mut name = b"abcde".to_vec();
        name.extend_from_slice(&query);
        names.push((name, 1));
        names.extend((0..500).map(|i| (format!("zz{i:07}").into_bytes(), 1)));
        let d = Dictionary::build(names).unwrap();
        let start = d
            .arena()
            .windows(64)
            .position(|w| w == query.as_slice())
            .unwrap();
        assert_eq!(start, 4095);
        let s = Signatures::build(&d);
        let cand = s.candidates(&Needle::new(&query, &d).unwrap()).unwrap();
        assert!(window_bit(&cand, 0));
    }

    #[test]
    fn a_query_that_cannot_occur_selects_no_window() {
        let d = dict(2000);
        let s = Signatures::build(&d);
        let cand = s.candidates(&Needle::new(b"QQQQQQ", &d).unwrap()).unwrap();
        assert!(cand.iter().all(|&w| w == 0));
    }

    #[test]
    fn covers_detects_a_missing_bit() {
        let d = dict(500);
        let full = Signatures::build(&d);
        assert!(full.covers(&full));
        let mut damaged = full.clone();
        let i = damaged.slices.iter().position(|&w| w != 0).unwrap();
        damaged.slices[i] &= damaged.slices[i] - 1; // clear the lowest set bit
        assert!(full.covers(&damaged));
        assert!(!damaged.covers(&full));
    }
}
