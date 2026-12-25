//! The names whose Unicode fold differs from their ASCII fold, folded, in a dictionary of their
//! own: so that the main dictionary keeps its ASCII order and its byte scan, and only the few
//! names in cased or accented scripts are looked at a second time.
//!
//! Why the byte scan plus this side dictionary finds exactly the names whose fold contains the
//! query. Let `F` be the folded query and `fold` the per-character map of a mode, which sends
//! ASCII to `fold_byte` and is idempotent, so `fold(F) = F`.
//! - The scan has no false hits: when the ASCII fold of a name contains `F`, each character of
//!   that occurrence is ASCII (and folds as `fold_byte` does) or is a non-ASCII character of
//!   `F`, which `fold` leaves alone. So the name's fold holds the same characters in a row.
//! - A name the scan misses either folds to its ASCII fold, and then cannot match, or is in the
//!   side dictionary, which is scanned for `F` directly.
//! - For an ASCII `F` only the names that gain ASCII need that (`gains_ascii`): in any other
//!   name each ASCII character of the fold, and so all of an occurrence of `F`, comes from an
//!   ASCII character in the same place. These are held apart, so that a query typed in ASCII
//!   does not read every Cyrillic or Greek name again.
//!
//! None is saved: they are built from the main dictionary on first use.

use crate::dict::Dictionary;
use crate::fold::{fold_byte, fold_char, fold_into, Fold};
use crate::needle::{Needle, Reach};
use crate::scan::{scan, Kernel};
use std::sync::OnceLock;

/// Folded names, in the order of their IDs in the main dictionary.
struct Side {
    /// The folded names, unsorted, for the scan.
    names: Dictionary,
    /// For each folded name, its ID in the main dictionary. Increasing.
    ids: Vec<u32>,
}

impl Side {
    fn new() -> Side {
        Side {
            names: Dictionary::unsorted(),
            ids: Vec::new(),
        }
    }

    fn push(&mut self, id: u32, folded: &[u8]) {
        // A name of combining marks alone folds to nothing under `Bare` and matches no query.
        if !folded.is_empty() {
            self.names.push(folded);
            self.ids.push(id);
        }
    }

    fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        self.names.sections(s);
        s.push("side ids", &self.ids);
    }

    fn bytes(&self) -> usize {
        let (a, b) = self.names.bytes();
        a + b + self.ids.len() * 4
    }

    /// The main-dictionary IDs of the folded names containing the query, in increasing order.
    fn matching(&self, nd: &Needle, kernel: Kernel) -> Vec<u32> {
        let mut out = Vec::new();
        if self.ids.is_empty() {
            return out;
        }
        let nd = nd.for_dictionary(&self.names);
        let mut carry = 0u64;
        scan(
            &self.names,
            0,
            self.names.blocks(),
            &nd,
            &mut carry,
            true,
            kernel,
            &mut |k| {
                out.push(self.ids[k as usize]);
                true
            },
        );
        out
    }
}

/// The names whose fold under one mode differs from their ASCII fold.
struct Sided {
    /// Those that gain ASCII (`gains_ascii`): all that a query of ASCII needs.
    gain: Side,
    rest: Side,
}

impl Sided {
    fn build(dict: &Dictionary, mode: Fold) -> Sided {
        let (mut gain, mut rest) = (Side::new(), Side::new());
        each_changed(dict, mode, |id, name, folded| {
            let side = if gains_ascii(name, mode) {
                &mut gain
            } else {
                &mut rest
            };
            side.push(id, folded);
        });
        Sided { gain, rest }
    }
}

/// The side dictionaries of one main dictionary, each fold's built on first use (or by
/// `warm`): a dictionary whose names are all ASCII never builds more than empty ones.
#[derive(Default)]
pub(crate) struct Sides {
    case: OnceLock<Sided>,
    bare: OnceLock<Sided>,
}

impl Sides {
    fn of(&self, dict: &Dictionary, mode: Fold) -> &Sided {
        let side = match mode {
            Fold::Case => &self.case,
            Fold::Bare => &self.bare,
        };
        side.get_or_init(|| Sided::build(dict, mode))
    }

    /// The main-dictionary IDs of the names whose fold contains the query and that the byte
    /// scan may miss, in increasing order, with some that it finds among them.
    pub(crate) fn matching(&self, nd: &Needle, dict: &Dictionary, kernel: Kernel) -> Vec<u32> {
        if nd.reach == Reach::Ascii {
            return Vec::new();
        }
        let side = self.of(dict, nd.mode);
        let gain = side.gain.matching(nd, kernel);
        if nd.reach == Reach::Gain {
            return gain;
        }
        let rest = side.rest.matching(nd, kernel);
        let mut ids = Vec::with_capacity(gain.len() + rest.len());
        merged(
            &gain,
            |g| {
                rest.iter().all(|&id| g(id));
            },
            &mut |id| {
                ids.push(id);
                true
            },
        );
        ids
    }

    /// Build now what the default search (`Fold::Bare`, the app's default) needs, so that no
    /// query waits for it. The `Fold::Case` side is left for a query that asks for it.
    pub(crate) fn warm(&self, dict: &Dictionary) {
        self.of(dict, Fold::Bare);
    }

    /// The side dictionaries built so far.
    fn built(&self) -> impl Iterator<Item = &Side> {
        [&self.case, &self.bare]
            .into_iter()
            .filter_map(OnceLock::get)
            .flat_map(|s| [&s.gain, &s.rest])
    }

    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        self.built().for_each(|side| side.sections(s));
    }

    pub(crate) fn bytes(&self) -> usize {
        self.built().map(Side::bytes).sum()
    }
}

/// Call `f(id, name, folded)` for every name whose fold under `mode` differs from its ASCII
/// fold, in ID order. Only a name with a byte past ASCII can differ, and those are found by
/// scanning the arena (`non_ascii`), not name by name.
fn each_changed(dict: &Dictionary, mode: Fold, mut f: impl FnMut(u32, &[u8], &[u8])) {
    let mut buf = Vec::new();
    if dict.is_compressed() {
        // Compressed names are decoded page by page and tested name by name.
        if dict.hist()[0x80..].iter().all(|&n| n == 0) {
            return;
        }
        dict.for_names(0, dict.names() as u32, |id: u32, name: &[u8]| {
            if !name.is_ascii() {
                buf.clear();
                fold_into(name, mode, &mut buf);
                if !same_as_ascii_fold(name, &buf) {
                    f(id, name, &buf);
                }
            }
        });
        return;
    }
    for id in non_ascii(dict) {
        let name = dict.raw_name(id);
        buf.clear();
        fold_into(name, mode, &mut buf);
        if !same_as_ascii_fold(name, &buf) {
            f(id, name, &buf);
        }
    }
}

/// Arenas shorter than this are scanned for bytes past ASCII on one thread. Small in this
/// crate's tests so that they split; real in index-core's (see `SPLIT_LANE_BLOCKS`).
const NON_ASCII_PIECE: usize = if cfg!(test) { 256 } else { 4 << 20 };

/// The IDs of the names holding a byte past ASCII, in increasing order. The byte histogram
/// answers a dictionary with none; otherwise the arena is read 8 bytes at a time, split
/// across cores when large, and a word with a high bit is traced to its name by its start.
/// Equivalence: the same IDs as testing `name(id).is_ascii()` for every ID. At 20M entries
/// (4.8M names) walking the names one by one took 35 ms, on the first query's thread; the
/// scan takes about 3.5 ms.
fn non_ascii(dict: &Dictionary) -> Vec<u32> {
    if dict.hist()[0x80..].iter().all(|&n| n == 0) {
        return Vec::new();
    }
    let arena = &dict.arena()[..dict.len_bytes()];
    let names = dict.names() as u32;
    // The name holding byte `p`: the last whose start is at or before it.
    let name_at = |p: usize| -> u32 {
        let (mut lo, mut hi) = (0u32, names);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if dict.start(mid) <= p {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };
    // 64 bytes at a time, their words or-ed together, so that the loop is mostly loads; a
    // block with a high bit is read again byte by byte from where the scan stands.
    let piece = |a: usize, b: usize| -> Vec<u32> {
        const HIGH: u64 = 0x8080_8080_8080_8080;
        let mut out = Vec::new();
        let mut p = a;
        while p < b {
            if p + 64 <= b {
                let (words, _) = arena[p..p + 64].as_chunks::<8>();
                let any = words
                    .iter()
                    .fold(0u64, |acc, w| acc | u64::from_le_bytes(*w));
                if any & HIGH == 0 {
                    p += 64;
                    continue;
                }
            }
            let end = (p + 64).min(b);
            match arena[p..end].iter().position(|&c| c >= 0x80) {
                None => p = end,
                Some(k) => {
                    let id = name_at(p + k);
                    out.push(id);
                    p = dict.start(id + 1);
                }
            }
        }
        out
    };
    let lanes = (arena.len() / NON_ASCII_PIECE).clamp(1, crate::search::split_lanes());
    let step = arena.len().div_ceil(lanes);
    let parts = crate::par::run_all(
        (0..lanes).map(|k| move || piece(k * step, ((k + 1) * step).min(arena.len()))),
    );
    // A name across a boundary between pieces is found by both.
    let mut ids: Vec<u32> = parts.into_iter().flatten().collect();
    ids.dedup();
    ids
}

fn same_as_ascii_fold(name: &[u8], folded: &[u8]) -> bool {
    name.len() == folded.len() && name.iter().zip(folded).all(|(&a, &b)| fold_byte(a) == b)
}

/// Whether the fold of the name holds ASCII that its bytes do not: a character past ASCII folds
/// to an ASCII letter, or is dropped and its neighbours come together.
fn gains_ascii(name: &[u8], mode: Fold) -> bool {
    name.utf8_chunks()
        .flat_map(|chunk| chunk.valid().chars())
        .any(|c| !c.is_ascii() && fold_char(c, mode).is_none_or(|f| f.is_ascii()))
}

/// Call `f` with the IDs of `extra` and the IDs `main` passes, merged in increasing order, each
/// once, until `f` returns `false`. `main(g)` calls `g` with increasing IDs until it returns
/// `false`. Returns `false` when `f` stopped.
pub(crate) fn merged<F: FnMut(u32) -> bool>(
    extra: &[u32],
    main: impl FnOnce(&mut dyn FnMut(u32) -> bool),
    f: &mut F,
) -> bool {
    let mut j = 0;
    let mut stopped = false;
    main(&mut |id| {
        while j < extra.len() && extra[j] < id {
            if !f(extra[j]) {
                stopped = true;
                return false;
            }
            j += 1;
        }
        if j < extra.len() && extra[j] == id {
            j += 1;
        }
        if !f(id) {
            stopped = true;
            return false;
        }
        true
    });
    if stopped {
        return false;
    }
    for &id in &extra[j..] {
        if !f(id) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{NameIndex, Options};

    proptest::proptest! {
        #![proptest_config(testkit::config(200))]

        /// The arena scan finds exactly the names with a byte past ASCII, in ID order, whether
        /// one lane or several read it and wherever the lanes split the names.
        #[test]
        fn non_ascii_names_are_those_not_ascii(
            names in proptest::collection::btree_set("[a-c\u{e9}\u{3b1}\u{4e2d}.]{1,40}", 1..200),
        ) {
            let dict = Dictionary::build(names.into_iter().map(|n| (n.into_bytes(), 1))).unwrap();
            let want: Vec<u32> = (0..dict.names() as u32)
                .filter(|&id| !dict.name(id).is_ascii())
                .collect();
            proptest::prop_assert_eq!(non_ascii(&dict), want);
        }

        /// The scan with the side dictionaries finds the names whose fold holds the query, under
        /// both folds: names that gain ASCII (a Kelvin sign, an accented letter, a mark between
        /// two letters), names whose fold changes and gains none, and the rest.
        #[test]
        fn a_search_finds_the_names_whose_fold_holds_the_query(
            names in proptest::collection::btree_set("[kKs\u{212A}\u{17F}\u{e9}\u{301}\u{416}\u{439}.]{1,6}", 1..60),
            query in "[kKse\u{212A}\u{17F}\u{e9}\u{416}\u{438}\u{439}]{1,3}",
            bare: bool,
        ) {
            let fold = if bare { Fold::Bare } else { Fold::Case };
            let ix = NameIndex::build(names.into_iter().map(|n| (n.into_bytes(), 1))).unwrap();
            let nd = Needle::with_fold(query.as_bytes(), ix.dictionary(), fold).unwrap();
            let want: Vec<u32> = (0..ix.dictionary().names() as u32)
                .filter(|&id| nd.matches(&ix.dictionary().name(id)))
                .collect();
            let hits = ix.search_with(query.as_bytes(), fold, 1000, &Options::default()).unwrap();
            proptest::prop_assert_eq!(hits.names, want.len() as u64);
            proptest::prop_assert_eq!(hits.first, want);
        }
    }
}
