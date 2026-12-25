//! The scan kernel: find the names that contain a query, one 64-byte block at a time.
//!
//! Per block it computes two 64-bit masks: `m`, where a match starts, and `s`, where a name ends.
//! `((!s) + m) & s` then has a bit on the terminator of every name that contains a match: the
//! addition starts a carry at each match, the carry runs through the rest of the name (ones in
//! `!s`) and stops on the terminator (a zero in `!s`). A carry that leaves the block is passed to
//! the next one. A block with no match start and no pending carry is skipped without computing `s`.

use crate::dict::{Dictionary, BLOCK, PAD};
use crate::fold::SEP;
use crate::needle::Needle;
use crate::vector::{Scalar, Vector};

/// The code a scan runs. One that needs CPU features is only made where the CPU has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kernel(Code);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Code {
    Scalar,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

impl Kernel {
    /// The kernel every CPU runs.
    pub fn scalar() -> Kernel {
        Kernel(Code::Scalar)
    }

    /// The fastest kernel this CPU supports.
    pub fn best() -> Kernel {
        #[cfg(target_arch = "x86_64")]
        {
            // Must name every feature `scan_avx2` enables.
            if std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("popcnt")
                && std::arch::is_x86_feature_detected!("bmi1")
            {
                return Kernel(Code::Avx2);
            }
        }
        Kernel::scalar()
    }
}

/// Scan blocks `b0..b1` of the dictionary and call `f(name_id)` once for every name that
/// contains the query, in dictionary order. `f` returns `false` to stop.
///
/// `carry` is 1 when an earlier block held a match whose name has not ended yet. Pass the same
/// variable to consecutive calls. With `enabled == false` no new matches are looked for and the
/// scan returns as soon as the pending carry has reached its terminator.
///
/// Returns `false` when `f` stopped the scan.
#[allow(clippy::too_many_arguments)]
pub fn scan<F: FnMut(u32) -> bool>(
    dict: &Dictionary,
    b0: usize,
    b1: usize,
    nd: &Needle,
    carry: &mut u64,
    enabled: bool,
    kernel: Kernel,
    f: &mut F,
) -> bool {
    assert!(
        b1 <= dict.blocks(),
        "block range past the end of the dictionary"
    );
    scan_arena(
        dict.arena(),
        dict.rank(),
        b0,
        b1,
        nd,
        carry,
        enabled,
        kernel,
        f,
    )
}

/// As `scan`, over names laid out as a dictionary lays them out: each followed by `SEP`, then
/// `SEP` padding, with `rank[b]` the number of terminators before block `b`. Used for a page
/// of names decoded into a buffer of its own (`compress`). Panics unless `arena` holds `PAD`
/// bytes past block `b1` and `rank` has an element for every block below `b1`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_arena<F: FnMut(u32) -> bool>(
    arena: &[u8],
    rank: &[u32],
    b0: usize,
    b1: usize,
    nd: &Needle,
    carry: &mut u64,
    enabled: bool,
    kernel: Kernel,
    f: &mut F,
) -> bool {
    assert!(
        b0 <= b1 && b1 <= rank.len() && b1 * BLOCK + PAD <= arena.len(),
        "block range past the end of the names"
    );
    match kernel.0 {
        // SAFETY: the assertion above is what `scan_blocks` asks of the arena and the ranks,
        // and the scalar vectors need no CPU feature.
        Code::Scalar => unsafe {
            scan_blocks::<Scalar, F>(arena, rank, b0, b1, nd, carry, enabled, f)
        },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: as above, and only `Kernel::best` makes this kernel, on a CPU that has the
        // features.
        Code::Avx2 => unsafe { scan_avx2(arena, rank, b0, b1, nd, carry, enabled, f) },
    }
}

/// `scan_blocks` with AVX2 vectors.
///
/// # Safety
/// As `scan_blocks`, on a CPU with AVX2, POPCNT and BMI1.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,popcnt,bmi1")]
#[allow(clippy::too_many_arguments)]
unsafe fn scan_avx2<F: FnMut(u32) -> bool>(
    arena: &[u8],
    rank: &[u32],
    b0: usize,
    b1: usize,
    nd: &Needle,
    carry: &mut u64,
    enabled: bool,
    f: &mut F,
) -> bool {
    scan_blocks::<crate::vector::Avx2, F>(arena, rank, b0, b1, nd, carry, enabled, f)
}

/// The scan of `scan_arena`.
///
/// # Safety
/// `arena` holds `PAD` bytes past block `b1`, `rank` an element for every block below `b1`, and
/// the CPU has the features `V` uses. A block's reads start less than `MAX_NEEDLE` bytes past
/// its first byte and take a block of bytes, so they stay within the padding.
#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::needless_range_loop)]
unsafe fn scan_blocks<V: Vector, F: FnMut(u32) -> bool>(
    arena: &[u8],
    rank: &[u32],
    b0: usize,
    b1: usize,
    nd: &Needle,
    carry: &mut u64,
    enabled: bool,
    f: &mut F,
) -> bool {
    let p = arena.as_ptr();
    let n = nd.folded.len();
    let (o0, v0) = nd.pat[nd.i0];
    let (o1, v1) = nd.pat[nd.i1];
    for blk in b0..b1 {
        let off = blk * BLOCK;
        let mut m = 0u64;
        if enabled {
            // bit i: a candidate match starting at byte off + i
            m = V::eq_mask(p.add(off + nd.i0), o0, v0);
            if n >= 2 {
                m &= V::eq_mask(p.add(off + nd.i1), o1, v1);
            }
            if n >= 3 && m != 0 {
                let mut t = m;
                while t != 0 {
                    let bit = t.trailing_zeros() as usize;
                    t &= t - 1;
                    let q = p.add(off + bit);
                    for (k, &(or, v)) in nd.pat.iter().enumerate() {
                        if (*q.add(k) | or) != v {
                            m &= !(1u64 << bit);
                            break;
                        }
                    }
                }
            }
        } else if *carry == 0 {
            return true;
        }
        if (m | *carry) == 0 {
            continue;
        }
        let s = V::eq_mask(p.add(off), 0, SEP);
        // The precondition of the carry rule's proof, checked in every debug and test run.
        debug_assert_eq!(m & s, 0, "a match start on a terminator");
        let mut r = carry_step(m, s, carry);
        let base = rank[blk];
        while r != 0 {
            let bit = r.isolate_lowest_one();
            let id = base + (s & (bit - 1)).count_ones();
            if !f(id) {
                return false;
            }
            r ^= bit;
        }
    }
    true
}

/// The carry rule for one block. `m` has a bit where a match starts, `s` where a name ends, and
/// `carry` is 1 when a match started in an earlier block in a name that has not ended. Returns
/// the terminators of the names that contain a match start, and updates `carry` for the next
/// block. Stated as a plain walk over the bits and proved equal to it in `proofs` below.
#[inline(always)]
pub(crate) fn carry_step(m: u64, s: u64, carry: &mut u64) -> u64 {
    let (t1, c1) = (!s).overflowing_add(m);
    let (sum, c2) = t1.overflowing_add(*carry);
    *carry = (c1 | c2) as u64;
    sum & s
}

/// Bounded proofs, run with `cargo kani -p index-names` (the deep tier).
#[cfg(kani)]
mod proofs {
    use super::*;

    /// The definition the carry rule must meet: walk the bits in order; a match start opens the
    /// current name, a terminator reports whether its name was opened and closes it.
    fn carry_walk(m: u64, s: u64, carry: u64) -> (u64, u64) {
        let mut open = carry == 1;
        let mut r = 0u64;
        let mut i = 0;
        while i < 64 {
            if m >> i & 1 == 1 {
                open = true;
            }
            if s >> i & 1 == 1 {
                if open {
                    r |= 1 << i;
                }
                open = false;
            }
            i += 1;
        }
        (r, open as u64)
    }

    /// For every block (all `m`, `s` with no match
    /// start on a terminator, and both carries in): the carry rule marks exactly the names that
    /// contain a match start, and carries out exactly when the last name is open at the end.
    #[kani::proof]
    #[kani::unwind(65)]
    fn carry_rule_marks_exactly_the_names_with_a_match_start() {
        let m: u64 = kani::any();
        let s: u64 = kani::any();
        let c0: u64 = kani::any();
        kani::assume(c0 <= 1);
        // A match starts on a query byte, never on a terminator: the query holds no `SEP`.
        kani::assume(m & s == 0);
        let mut carry = c0;
        let r = carry_step(m, s, &mut carry);
        assert_eq!((r, carry), carry_walk(m, s, c0));
    }

    /// The scalar mask is the plain per-byte comparison, for every block of 64 bytes.
    #[kani::proof]
    #[kani::unwind(65)]
    fn scalar_mask_is_the_per_byte_comparison() {
        let block: [u8; 64] = kani::any();
        let or: u8 = kani::any();
        let val: u8 = kani::any();
        // SAFETY: `block` is 64 readable bytes.
        let m = unsafe { Scalar::eq_mask(block.as_ptr(), or, val) };
        let i: usize = kani::any();
        kani::assume(i < 64);
        assert_eq!(m >> i & 1 == 1, (block[i] | or) == val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernels to test: the scalar one and, where the CPU has it, the fastest. Under Miri
    /// a form built with AVX2 tests only the AVX2 kernel: the scalar form's run already
    /// interprets the same scalar code on the same inputs, and the scalar kernel was over half
    /// of each AVX2-form test's time there (2026-12-06).
    fn kernels() -> Vec<Kernel> {
        let best = Kernel::best();
        if cfg!(miri) && best != Kernel::scalar() {
            return vec![best];
        }
        let mut v = vec![Kernel::scalar()];
        if best != Kernel::scalar() {
            v.push(best);
        }
        v
    }

    fn all_matches(d: &Dictionary, nd: &Needle, kernel: Kernel) -> Vec<u32> {
        let mut out = Vec::new();
        let mut carry = 0u64;
        scan(d, 0, d.blocks(), nd, &mut carry, true, kernel, &mut |id| {
            out.push(id);
            true
        });
        assert_eq!(carry, 0, "every name ends inside the dictionary");
        out
    }

    fn expected(d: &Dictionary, nd: &Needle) -> Vec<u32> {
        (0..d.names() as u32)
            .filter(|&id| nd.matches(&d.name(id)))
            .collect()
    }

    fn check(names: &[Vec<u8>], queries: &[&[u8]]) {
        let d = Dictionary::build(names.iter().map(|n| (n.clone(), 1))).unwrap();
        for q in queries {
            let nd = Needle::new(q, &d).unwrap();
            let want = expected(&d, &nd);
            for k in kernels() {
                assert_eq!(
                    all_matches(&d, &nd, k),
                    want,
                    "query {:?} kernel {:?}",
                    String::from_utf8_lossy(q),
                    k
                );
            }
        }
    }

    #[test]
    fn finds_names_in_one_block() {
        let names: Vec<Vec<u8>> = ["config.json", "README.md", "tsconfig.json", "main.rs"]
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        check(
            &names,
            &[
                b"config", b"CONFIG", b"e", b".", b"rs", b"zz", b"main.rs", b"md",
            ],
        );
    }

    #[test]
    fn a_name_with_many_matches_is_reported_once() {
        let names = vec![b"aaaaaaaaaa".to_vec(), b"banana".to_vec(), b"xyz".to_vec()];
        check(&names, &[b"a", b"aa", b"an", b"ana"]);
    }

    #[test]
    fn names_and_matches_cross_block_boundaries() {
        // names of every length from 1 to 200 put terminators and matches at every block offset
        let names: Vec<Vec<u8>> = (1..=200usize)
            .map(|len| {
                (0..len)
                    .map(|i| {
                        if i % 7 == 3 {
                            b'Q'
                        } else {
                            b'a' + ((i + len) % 5) as u8
                        }
                    })
                    .collect()
            })
            .collect();
        // Under Miri only queries of one, two and five bytes: one per branch of the kernel
        // (one compare, two compares, the byte-by-byte check), with the longest reads past a
        // match start. Natively, all eight.
        let queries: &[&[u8]] = if cfg!(miri) {
            &[b"q", b"qa", b"cdeab"]
        } else {
            &[b"q", b"qa", b"aq", b"abc", b"bcd", b"eab", b"qqq", b"cdeab"]
        };
        check(&names, queries);
    }

    #[test]
    fn a_match_can_start_in_one_block_and_end_in_the_next() {
        // one long name: the query sits across byte 63/64
        let mut name = vec![b'x'; 61];
        name.extend_from_slice(b"needle");
        name.extend_from_slice(&[b'y'; 100]);
        check(
            &[name, b"other".to_vec()],
            &[b"needle", b"eedl", b"xneedley", b"xn", b"ey"],
        );
    }

    #[test]
    fn every_short_name_and_query_at_every_alignment() {
        // All names of one to three bytes over {a, A, b}, shifted to every offset within two
        // blocks by a leading filler name, against all queries of one to three bytes over {a, b}.
        let mut words: Vec<Vec<u8>> = Vec::new();
        for len in 1..=3usize {
            for code in 0..3usize.pow(len as u32) {
                let mut c = code;
                let mut w = Vec::new();
                for _ in 0..len {
                    w.push(b"aAb"[c % 3]);
                    c /= 3;
                }
                words.push(w);
            }
        }
        let queries: Vec<Vec<u8>> = words
            .iter()
            .filter(|w| !w.contains(&b'A'))
            .cloned()
            .collect();
        // Under Miri, which looks for undefined behaviour and runs about a thousand times
        // slower, only the shifts around the start, the first block boundary and the end of the
        // second block: those move the last reads up to the arena's padding. Natively, all.
        let pads: Vec<usize> = if cfg!(miri) {
            (0..4).chain(60..68).chain(124..130).collect()
        } else {
            (0..130).collect()
        };
        for pad in pads {
            let mut names = words.clone();
            if pad > 0 {
                // sorts before every word, so it shifts them all by pad + 1 bytes
                names.push(vec![b'0'; pad]);
            }
            let d = Dictionary::build(names.into_iter().map(|n| (n, 1))).unwrap();
            for q in &queries {
                let nd = Needle::new(q, &d).unwrap();
                let want = expected(&d, &nd);
                for k in kernels() {
                    assert_eq!(
                        all_matches(&d, &nd, k),
                        want,
                        "pad {pad} query {:?} kernel {k:?}",
                        String::from_utf8_lossy(q)
                    );
                }
            }
        }
    }

    #[test]
    fn early_stop_returns_false_and_reports_in_order() {
        let names: Vec<Vec<u8>> = (0..500)
            .map(|i| format!("file{i:04}.txt").into_bytes())
            .collect();
        let d = Dictionary::build(names.iter().map(|n| (n.clone(), 1))).unwrap();
        let nd = Needle::new(b"file", &d).unwrap();
        for k in kernels() {
            let mut out = Vec::new();
            let mut carry = 0u64;
            let finished = scan(&d, 0, d.blocks(), &nd, &mut carry, true, k, &mut |id| {
                out.push(id);
                out.len() < 3
            });
            assert!(!finished);
            assert_eq!(out, vec![0, 1, 2]);
        }
    }

    #[test]
    fn disabled_scan_only_finishes_a_pending_name() {
        // a 150-byte name starting at 0 that matches in block 0; its terminator is in block 2
        let mut long = b"hit".to_vec();
        long.extend_from_slice(&[b'a'; 147]);
        let d = Dictionary::build(vec![(long, 1), (b"zzz-hit".to_vec(), 1)]).unwrap();
        let nd = Needle::new(b"hit", &d).unwrap();
        for k in kernels() {
            let mut out = Vec::new();
            let mut carry = 0u64;
            assert!(scan(&d, 0, 1, &nd, &mut carry, true, k, &mut |id| {
                out.push(id);
                true
            }));
            assert_eq!(carry, 1, "the match is pending");
            assert!(out.is_empty());
            // finish it without matching: the second name must not be reported
            assert!(scan(
                &d,
                1,
                d.blocks(),
                &nd,
                &mut carry,
                false,
                k,
                &mut |id| {
                    out.push(id);
                    true
                }
            ));
            assert_eq!(carry, 0);
            assert_eq!(out, vec![0]);
        }
    }
}
