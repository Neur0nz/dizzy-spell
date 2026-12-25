//! Exact counts for queries of one, two or three bytes, so they never need a scan.
//!
//! For every byte sequence of those lengths: how many distinct names contain it, and how many
//! entries those names stand for.
//!
//! The one- and two-byte tables are built with the index. The three-byte table is a hash map
//! and costs most of the build, so opening a saved index leaves it to `NameIndex::warm`, which
//! the engine runs on a thread of its own. Until it is built, three-byte counts are not
//! answered from the table and queries count by scanning instead: a query never waits for it.

use crate::dict::Dictionary;
use crate::fold::fold_byte;
use crate::search::split_lanes;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::OnceLock;

/// A hasher for the three-byte table's keys, which are at most 24 bits and need no defence
/// against chosen collisions: one multiply, against SipHash's dozens of operations. Building
/// the table at start-up spent most of its time hashing.
#[derive(Default, Clone, Copy)]
pub struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x51_7C_C1_B7_27_22_0A_95);
        }
    }
    #[inline]
    fn write_u32(&mut self, k: u32) {
        self.0 = (k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    #[inline]
    fn finish(&self) -> u64 {
        // The high bits carry the mix; hashbrown takes its control bits from the top.
        self.0 ^ self.0 >> 29
    }
}

/// A map keyed by a three-byte sequence.
pub type G3Map<V> = HashMap<u32, V, BuildHasherDefault<KeyHasher>>;

/// The count tables of one dictionary. Every method that takes a dictionary must be given the
/// one the tables were built from.
#[derive(Clone, Debug)]
pub struct CountTables {
    /// Indexed by folded byte: `(names, entries)`.
    pub g1: Vec<(u32, u64)>,
    /// Indexed by `a << 8 | b`.
    pub g2: Vec<(u32, u64)>,
    /// Keyed by `a << 16 | b << 8 | c`. Built on first use.
    g3: OnceLock<G3Map<(u32, u64)>>,
}

/// Run `part` over names `0..n` in ranges on several threads and add the parts up with `add`.
pub fn on_threads<T: Send>(
    n: u32,
    part: impl Fn(u32, u32) -> T + Sync,
    mut add: impl FnMut(&mut T, T),
) -> T {
    let threads = split_lanes().min(n.div_ceil(65_536).max(1) as usize) as u32;
    if threads <= 1 {
        return part(0, n);
    }
    let step = n.div_ceil(threads);
    let part = &part;
    let parts = crate::par::run_all((0..threads).map(|t| {
        let (a, b) = (t * step, ((t + 1) * step).min(n));
        move || part(a, b)
    }));
    let joined = parts.into_iter().reduce(|mut all, p| {
        add(&mut all, p);
        all
    });
    joined.expect("at least one part")
}

/// The one- and two-byte tables of `CountTables::build`, counted name by name in ID order
/// (for names held elsewhere, `first::save`).
pub struct ShortCounts {
    g1: Vec<(u32, u64)>,
    g2: Vec<(u32, u64)>,
    seen1: Vec<u32>,
    seen2: Vec<u32>,
}

impl ShortCounts {
    pub fn new() -> ShortCounts {
        ShortCounts {
            g1: vec![(0, 0); 256],
            g2: vec![(0, 0); 65536],
            seen1: vec![0; 256],
            seen2: vec![0; 65536],
        }
    }

    /// Name `id`, carried by `w` entries. A name with none (a saved file can hold one) is not
    /// counted, as `Counts::recount` does and as `Counts::apply` assumes when a count goes
    /// from zero to one.
    #[inline]
    pub fn add(&mut self, id: u32, name: &[u8], w: u32) {
        if w == 0 {
            return;
        }
        // Each byte and pair remembers the last name that counted it, so that it counts once a
        // name without sorting. Stamps are `id + 1`, so the initial zero matches no name.
        let (stamp, w) = (id + 1, w as u64);
        let mut prev: Option<usize> = None;
        for &byte in name {
            let x = fold_byte(byte) as usize;
            if self.seen1[x] != stamp {
                self.seen1[x] = stamp;
                self.g1[x].0 += 1;
                self.g1[x].1 += w;
            }
            if let Some(p) = prev {
                let k = (p << 8) | x;
                if self.seen2[k] != stamp {
                    self.seen2[k] = stamp;
                    self.g2[k].0 += 1;
                    self.g2[k].1 += w;
                }
            }
            prev = Some(x);
        }
    }

    /// The tables, one- then two-byte.
    #[allow(clippy::type_complexity)]
    pub fn finish(self) -> (Vec<(u32, u64)>, Vec<(u32, u64)>) {
        (self.g1, self.g2)
    }
}

impl CountTables {
    /// The one- and two-byte tables now; the three-byte table on first use.
    pub fn build(dict: &Dictionary) -> CountTables {
        let (g1, g2) = on_threads(
            dict.names() as u32,
            |a, b| CountTables::build_short(dict, a, b).finish(),
            |all, p| {
                for (x, y) in all.0.iter_mut().zip(&p.0) {
                    *x = (x.0 + y.0, x.1 + y.1);
                }
                for (x, y) in all.1.iter_mut().zip(&p.1) {
                    *x = (x.0 + y.0, x.1 + y.1);
                }
            },
        );
        CountTables {
            g1,
            g2,
            g3: OnceLock::new(),
        }
    }

    /// The one- and two-byte tables as saved, with the three-byte table left for first use.
    /// Checks only their lengths; the audit checks their counts.
    #[allow(clippy::type_complexity)]
    pub fn from_saved(g1: Vec<(u32, u64)>, g2: Vec<(u32, u64)>) -> Result<CountTables, String> {
        if g1.len() != 256 || g2.len() != 65536 {
            return Err("a count table has the wrong length".into());
        }
        Ok(CountTables {
            g1,
            g2,
            g3: OnceLock::new(),
        })
    }

    /// The one- and two-byte tables over names `a..b` alone.
    fn build_short(dict: &Dictionary, a: u32, b: u32) -> ShortCounts {
        let mut counts = ShortCounts::new();
        // The raw arena is walked here rather than through `for_names`, whose call per name
        // the compiler keeps out of line (+75% instructions in this pass, bench gate).
        if dict.is_compressed() {
            dict.for_names(a, b, |id: u32, name: &[u8]| {
                counts.add(id, name, dict.weight(id));
            });
        } else {
            for id in a..b {
                counts.add(id, dict.raw_name(id), dict.weight(id));
            }
        }
        counts
    }

    /// The three-byte table over names `a..b` alone.
    fn build_g3(dict: &Dictionary, a: u32, b: u32) -> G3Map<(u32, u64)> {
        let mut g3: G3Map<(u32, u64)> = G3Map::default();
        let mut k3: Vec<u32> = Vec::new();
        dict.for_names(a, b, |id: u32, name: &[u8]| {
            let w = dict.weight(id) as u64;
            if w == 0 {
                return; // As in `ShortCounts::add`.
            }
            k3.clear();
            for t in name.windows(3) {
                k3.push(
                    ((fold_byte(t[0]) as u32) << 16)
                        | ((fold_byte(t[1]) as u32) << 8)
                        | fold_byte(t[2]) as u32,
                );
            }
            k3.sort_unstable();
            k3.dedup();
            for &k in &k3 {
                let e = g3.entry(k).or_insert((0, 0));
                e.0 += 1;
                e.1 += w;
            }
        });
        g3
    }

    /// The three-byte table, built now if this is its first use. A caller that arrives while
    /// another thread builds it waits for that build rather than starting its own.
    pub fn g3(&self, dict: &Dictionary) -> &G3Map<(u32, u64)> {
        self.g3.get_or_init(|| {
            on_threads(
                dict.names() as u32,
                |a, b| CountTables::build_g3(dict, a, b),
                |all, p| {
                    for (k, (a, b)) in p {
                        let e = all.entry(k).or_insert((0, 0));
                        *e = (e.0 + a, e.1 + b);
                    }
                },
            )
        })
    }

    /// Whether the three-byte table has been built.
    #[cfg(any(test, feature = "test-support"))]
    pub fn g3_built(&self) -> bool {
        self.g3.get().is_some()
    }

    /// Whether `self` holds the counts of `fresh`, which was just built from `dict`. A
    /// three-byte table not built yet is not built for this: whenever it is, it is built from
    /// the dictionary by the same code, never read from a file.
    pub(crate) fn same(&self, fresh: &CountTables, dict: &Dictionary) -> bool {
        self.g1 == fresh.g1
            && self.g2 == fresh.g2
            && self.g3.get().is_none_or(|g3| g3 == fresh.g3(dict))
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    /// The one- and two-byte tables. The three-byte table is a hash map, left out: a query
    /// that needs it faults in only the buckets it reads.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        s.push("counts g1", &self.g1);
        s.push("counts g2", &self.g2);
    }

    /// Heap bytes held. The hash table's share is an estimate from its capacity, and is zero
    /// until the table is built.
    pub fn bytes(&self) -> usize {
        (self.g1.len() + self.g2.len()) * 16 + self.g3.get().map_or(0, |m| m.capacity() * 21)
    }

    /// The three-byte table if it has been built, never waiting for it.
    pub fn g3_if_built(&self) -> Option<&G3Map<(u32, u64)>> {
        self.g3.get()
    }

    /// `(names, entries)` for a folded query of one to three bytes; `None` for other lengths,
    /// and for three bytes while the three-byte table is not built: the caller then counts by
    /// scanning, which is faster than waiting for the whole table to be built.
    pub fn lookup(&self, folded: &[u8]) -> Option<(u64, u64)> {
        let (names, entries) = match *folded {
            [a] => self.g1[a as usize],
            [a, b] => self.g2[((a as usize) << 8) | b as usize],
            [a, b, c] => self
                .g3
                .get()?
                .get(&(((a as u32) << 16) | ((b as u32) << 8) | c as u32))
                .copied()
                .unwrap_or((0, 0)),
            _ => return None,
        };
        Some((names as u64, entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::needle::Needle;

    #[test]
    fn counting_on_threads_equals_counting_in_one_pass() {
        // Enough names for several threads.
        let names: Vec<(Vec<u8>, u32)> = (0..200_000u32)
            .map(|i| {
                (
                    format!("n{}x{}.Ab", i * 7919 % 100_003, i).into_bytes(),
                    i % 5 + 1,
                )
            })
            .collect();
        let d = Dictionary::build(names).unwrap();
        let n = d.names() as u32;
        let t = CountTables::build(&d);
        let (g1, g2) = CountTables::build_short(&d, 0, n).finish();
        assert!(t.g1 == g1 && t.g2 == g2);
        assert_eq!(t.g3(&d), &CountTables::build_g3(&d, 0, n));
    }

    fn dict() -> Dictionary {
        Dictionary::build(vec![
            (b"Banana".to_vec(), 3),
            (b"bandana".to_vec(), 2),
            (b"cab".to_vec(), 1),
            (b"x".to_vec(), 10),
        ])
        .unwrap()
    }

    #[test]
    fn three_byte_counts_wait_for_the_table_and_never_build_it() {
        let d = dict();
        let t = CountTables::build(&d);
        assert!(!t.g3_built());
        assert_eq!(t.lookup(b"an"), Some((2, 5)));
        assert_eq!(
            t.lookup(b"ana"),
            None,
            "not answered before the table is built"
        );
        assert!(!t.g3_built(), "a lookup does not build it");
        t.g3(&d);
        assert_eq!(t.lookup(b"ana"), Some((2, 5)));
    }

    #[test]
    fn a_name_counts_once_however_often_it_contains_the_sequence() {
        let d = dict();
        let t = CountTables::build(&d);
        t.g3(&d);
        // "an" occurs twice in Banana and twice in bandana: two names, 3 + 2 entries
        assert_eq!(t.lookup(b"an"), Some((2, 5)));
        assert_eq!(t.lookup(b"a"), Some((3, 6)));
        assert_eq!(t.lookup(b"ana"), Some((2, 5)));
    }

    #[test]
    fn lookup_is_on_folded_bytes() {
        let d = dict();
        let t = CountTables::build(&d);
        assert_eq!(t.lookup(b"b"), Some((3, 6)), "Banana, bandana, cab");
        assert_eq!(t.lookup(b"ba"), Some((2, 5)));
    }

    #[test]
    fn absent_sequences_are_zero_and_other_lengths_are_none() {
        let d = dict();
        let t = CountTables::build(&d);
        t.g3(&d);
        assert_eq!(t.lookup(b"q"), Some((0, 0)));
        assert_eq!(t.lookup(b"qq"), Some((0, 0)));
        assert_eq!(t.lookup(b"qqq"), Some((0, 0)));
        assert_eq!(t.lookup(b""), None);
        assert_eq!(t.lookup(b"bana"), None);
    }

    #[test]
    fn every_entry_equals_a_recount() {
        let d = dict();
        let t = CountTables::build(&d);
        t.g3(&d);
        let recount = |q: &[u8]| {
            let nd = Needle::new(q, &d).unwrap();
            let ids: Vec<u32> = (0..d.names() as u32)
                .filter(|&id| nd.matches(&d.name(id)))
                .collect();
            (
                ids.len() as u64,
                ids.iter().map(|&id| d.weight(id) as u64).sum::<u64>(),
            )
        };
        for q in [
            &b"a"[..],
            b"b",
            b"n",
            b"x",
            b"an",
            b"na",
            b"nd",
            b"ab",
            b"ban",
            b"and",
            b"dan",
            b"cab",
        ] {
            assert_eq!(
                t.lookup(q),
                Some(recount(q)),
                "query {:?}",
                String::from_utf8_lossy(q)
            );
        }
    }
}
