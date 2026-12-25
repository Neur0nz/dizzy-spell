//! Extensions: a function of the name, so stored once per distinct name.

use crate::dict::{find_id, Dictionary};
use crate::fold::fold_byte;
use std::collections::HashMap;

/// The extension ID of a name that has no extension.
pub const NO_EXT: u32 = u32::MAX;

/// The extension of a name, in its exact bytes: everything after the last `.`, provided that
/// `.` is not the first byte of the name and at least one byte follows it.
pub fn extension_of(name: &[u8]) -> Option<&[u8]> {
    let dot = name.iter().rposition(|&b| b == b'.')?;
    if dot == 0 || dot + 1 == name.len() {
        return None;
    }
    Some(&name[dot + 1..])
}

/// A folded extension of at most 8 bytes as one word, which is not 0 since an extension is not
/// empty; `None` for a longer one, or one with a zero byte, which would read as a shorter one.
#[inline]
fn short_key(ext: &[u8]) -> Option<u64> {
    if ext.len() > 8 {
        return None;
    }
    let mut k = 0;
    for &b in ext {
        if b == 0 {
            return None;
        }
        k = k << 8 | fold_byte(b) as u64;
    }
    Some(k)
}

/// The numbers of short extensions met lately: the `short_key` and the number, each in the one
/// slot that its key picks. A few extensions make up nearly every name's, and finding one here
/// is one comparison. The next one with the same slot takes it over, so names made to share a
/// slot cost a look in the map each, no more.
struct Recent(Vec<(u64, u32)>);

impl Recent {
    const BITS: u32 = 10;

    #[inline]
    fn slot(key: u64) -> usize {
        (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - Recent::BITS)) as usize
    }
}

impl Default for Recent {
    fn default() -> Recent {
        // No key is 0, so nothing is found in an empty slot.
        Recent(vec![(0, 0); 1 << Recent::BITS])
    }
}

/// The extensions of `Extensions::build`, made from names read in ID order twice (for names
/// held elsewhere, `first::save`): `add` every name, then `finish`, then `of` every name again.
#[derive(Default)]
pub struct ExtCounter {
    /// Each folded extension's number in order of first appearance.
    seen: HashMap<Vec<u8>, u32>,
    recent: Recent,
    counts: Vec<(u32, u64)>,
    folded: Vec<u8>,
}

/// The extensions `ExtCounter` found, in final order.
pub struct ExtTable {
    pub arena: Vec<u8>,
    pub offsets: Vec<u32>,
    pub counts: Vec<(u32, u64)>,
    ids: HashMap<Vec<u8>, u32>,
}

impl ExtCounter {
    /// Count a name carried by `w` entries. Its extension's number in order of first
    /// appearance, `NO_EXT` for none.
    #[inline]
    pub fn add(&mut self, name: &[u8], w: u32) -> u32 {
        let Some(ext) = extension_of(name) else {
            return NO_EXT;
        };
        let k = match short_key(ext) {
            Some(key) => {
                let at = Recent::slot(key);
                if self.recent.0[at].0 != key {
                    self.recent.0[at] = (key, self.number(ext));
                }
                self.recent.0[at].1
            }
            None => self.number(ext),
        };
        let c = &mut self.counts[k as usize];
        c.0 += 1;
        c.1 += w as u64;
        k
    }

    /// An extension's number, a new one if it was not seen before.
    fn number(&mut self, ext: &[u8]) -> u32 {
        self.folded.clear();
        self.folded.extend(ext.iter().map(|&b| fold_byte(b)));
        if let Some(&k) = self.seen.get(self.folded.as_slice()) {
            return k;
        }
        let k = self.seen.len() as u32;
        self.seen.insert(self.folded.clone(), k);
        self.counts.push((0, 0));
        k
    }

    pub fn finish(self) -> ExtTable {
        self.ranked().0
    }

    /// `finish`, and the final ID of each number `add` gave. The final ID is the rank in byte
    /// order, which does not depend on the order the hash map happened to hold them in.
    fn ranked(self) -> (ExtTable, Vec<u32>) {
        let mut sorted: Vec<(Vec<u8>, u32)> = self.seen.into_iter().collect();
        sorted.sort_unstable();
        let mut arena = Vec::new();
        let mut offsets = Vec::with_capacity(sorted.len() + 1);
        let mut counts = Vec::with_capacity(sorted.len());
        let mut ids = HashMap::with_capacity(sorted.len());
        let mut rank = vec![0u32; sorted.len()];
        for (id, (bytes, provisional)) in sorted.into_iter().enumerate() {
            offsets.push(arena.len() as u32);
            arena.extend_from_slice(&bytes);
            counts.push(self.counts[provisional as usize]);
            rank[provisional as usize] = id as u32;
            ids.insert(bytes, id as u32);
        }
        offsets.push(arena.len() as u32);
        let table = ExtTable {
            arena,
            offsets,
            counts,
            ids,
        };
        (table, rank)
    }
}

impl ExtTable {
    /// The extension ID of a name, `NO_EXT` for none; `folded` is scratch.
    #[inline]
    pub fn of(&self, name: &[u8], folded: &mut Vec<u8>) -> u32 {
        let Some(ext) = extension_of(name) else {
            return NO_EXT;
        };
        folded.clear();
        folded.extend(ext.iter().map(|&b| fold_byte(b)));
        self.ids[folded.as_slice()]
    }
}

/// Every distinct extension, ASCII-folded, and each name's extension ID.
///
/// An extension's ID is its rank among the folded extensions in byte order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Extensions {
    /// The folded extensions, concatenated in ID order.
    arena: Vec<u8>,
    /// Start of each extension in `arena`. One extra element equal to its length.
    offsets: Vec<u32>,
    /// For each name ID, its extension ID or `NO_EXT`.
    of_name: OfName,
    /// For each extension: how many names carry it, and how many entries carry those names.
    counts: Vec<(u32, u64)>,
}

impl Extensions {
    pub(crate) fn build(dict: &Dictionary) -> Extensions {
        let mut counter = ExtCounter::default();
        let mut of_name = Vec::with_capacity(dict.names());
        dict.for_names(0, dict.names() as u32, |id: u32, name: &[u8]| {
            of_name.push(counter.add(name, dict.weight(id)));
        });
        let (table, rank) = counter.ranked();
        for e in of_name.iter_mut().filter(|e| **e != NO_EXT) {
            *e = rank[*e as usize];
        }
        Extensions {
            of_name: OfName::new(of_name, table.counts.len()),
            arena: table.arena,
            offsets: table.offsets,
            counts: table.counts,
        }
    }

    /// The extensions of a dictionary of `names` names as saved: the folded extensions, their
    /// starts, each name's extension ID and the counts. Checks only the shape every method
    /// relies on; the audit checks they are the dictionary's.
    pub fn from_saved(
        arena: Vec<u8>,
        offsets: Vec<u32>,
        of_name: Vec<u32>,
        counts: Vec<(u32, u64)>,
        names: usize,
    ) -> Result<Extensions, String> {
        if offsets.len() != counts.len() + 1
            || offsets[0] != 0
            || offsets.windows(2).any(|w| w[0] > w[1])
            || offsets[offsets.len() - 1] as usize != arena.len()
        {
            return Err("the extensions' starts are out of place".into());
        }
        if of_name.len() != names
            || of_name
                .iter()
                .any(|&e| e != NO_EXT && e as usize >= counts.len())
        {
            return Err("a name's extension is not an extension".into());
        }
        Ok(Extensions {
            arena,
            offsets,
            of_name: OfName::new(of_name, counts.len()),
            counts,
        })
    }

    /// The parts `from_saved` takes back: the folded extensions, their starts and the counts.
    pub fn parts(&self) -> (&[u8], &[u32], &[(u32, u64)]) {
        (&self.arena, &self.offsets, &self.counts)
    }

    /// Number of distinct extensions.
    pub fn len(&self) -> usize {
        self.counts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    /// The folded bytes of extension `id`.
    pub fn get(&self, id: u32) -> &[u8] {
        let a = self.offsets[id as usize] as usize;
        let b = self.offsets[id as usize + 1] as usize;
        &self.arena[a..b]
    }

    /// The ID of an extension given in any case, without the dot.
    pub fn find(&self, ext: &[u8]) -> Option<u32> {
        find_id(self.len() as u32, |id| {
            self.get(id)
                .iter()
                .copied()
                .cmp(ext.iter().map(|&b| fold_byte(b)))
        })
    }

    /// How many names have an entry in `of_name`.
    pub fn names(&self) -> usize {
        match &self.of_name {
            OfName::Narrow(v) => v.len(),
            OfName::Wide(v) => v.len(),
        }
    }

    /// The extension ID of name `name_id`, or `NO_EXT`.
    #[inline]
    pub fn of_name(&self, name_id: u32) -> u32 {
        match &self.of_name {
            // Stored one up, so `NO_EXT` (0) comes back with one subtraction.
            OfName::Narrow(v) => (v[name_id as usize] as u32).wrapping_sub(1),
            OfName::Wide(v) => v[name_id as usize],
        }
    }

    /// Calls `each` with every name ID whose extension is `ext` (with `None`, every name ID),
    /// in order, until it returns false.
    pub fn each_name_with(&self, ext: Option<u32>, mut each: impl FnMut(u32) -> bool) {
        fn go<T: Copy + PartialEq>(v: &[T], ext: Option<T>, each: &mut impl FnMut(u32) -> bool) {
            match ext {
                Some(e) => {
                    for (id, _) in v.iter().enumerate().filter(|(_, &x)| x == e) {
                        if !each(id as u32) {
                            return;
                        }
                    }
                }
                None => {
                    for id in 0..v.len() as u32 {
                        if !each(id) {
                            return;
                        }
                    }
                }
            }
        }
        match &self.of_name {
            // An ID past the narrow form's range is no extension's, so no name has it.
            OfName::Narrow(v) => match ext.map(|e| u16::try_from(e.wrapping_add(1))) {
                Some(Ok(e)) if e != 0 => go(v, Some(e), &mut each),
                Some(_) => {}
                None => go(v, None, &mut each),
            },
            OfName::Wide(v) => go(v, ext, &mut each),
        }
    }

    /// Sets a name's extension ID, for tests that damage an index.
    #[cfg(test)]
    pub(crate) fn set_of_name(&mut self, name_id: u32, e: u32) {
        match &mut self.of_name {
            OfName::Narrow(v) => v[name_id as usize] = e.wrapping_add(1) as u16,
            OfName::Wide(v) => v[name_id as usize] = e,
        }
    }

    /// Each name's extension ID or `NO_EXT`, as saved.
    #[cfg(any(test, feature = "test-support"))]
    pub fn of_names(&self) -> std::borrow::Cow<'_, [u32]> {
        match &self.of_name {
            OfName::Narrow(v) => {
                std::borrow::Cow::Owned((0..v.len() as u32).map(|id| self.of_name(id)).collect())
            }
            OfName::Wide(v) => std::borrow::Cow::Borrowed(v),
        }
    }

    /// For extension `id`: how many distinct names carry it, and how many entries carry those
    /// names.
    pub fn count(&self, id: u32) -> (u64, u64) {
        let (names, entries) = self.counts[id as usize];
        (names as u64, entries)
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        s.push("extensions", &self.arena);
        s.push("extension starts", &self.offsets);
        match &self.of_name {
            OfName::Narrow(v) => s.push("extension of name", v),
            OfName::Wide(v) => s.push("extension of name", v),
        }
        s.push("extension counts", &self.counts);
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        let of_name = match &self.of_name {
            OfName::Narrow(v) => v.len() * 2,
            OfName::Wide(v) => v.len() * 4,
        };
        self.arena.len() + self.offsets.len() * 4 + of_name + self.counts.len() * 16
    }
}

/// Each name's extension ID: two bytes each while there are fewer than 65,535 extensions
/// (always, on the trees measured: 20M entries have a few thousand), four bytes beyond.
/// The narrow form holds each ID one up, `NO_EXT` as 0. Reading either is a load and at most a
/// subtraction, so every profile takes the narrow form.
#[derive(Clone, PartialEq, Eq, Debug)]
enum OfName {
    Narrow(Vec<u16>),
    Wide(Vec<u32>),
}

impl OfName {
    /// The form for `v`, whose IDs are below `extensions` or `NO_EXT`.
    fn new(v: Vec<u32>, extensions: usize) -> OfName {
        if extensions < u16::MAX as usize {
            OfName::Narrow(v.iter().map(|&e| e.wrapping_add(1) as u16).collect())
        } else {
            OfName::Wide(v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Extensions around the length and bytes that `short_key` takes, and more of them than
    /// `Recent` has slots, met in turns: each gets the ID, the counts and the text that a plain
    /// count gives it.
    #[test]
    fn short_and_long_extensions_are_counted_alike() {
        let mut exts: Vec<Vec<u8>> = [
            "rs",
            "RS",
            "12345678",
            "123456789",
            "ABCDEFGH",
            "abcdefgh",
            "a",
            "a\u{1}",
            "\u{e9}",
        ]
        .map(|e| e.as_bytes().to_vec())
        .to_vec();
        exts.extend((0..3 << Recent::BITS).map(|i| format!("e{i}").into_bytes()));
        let mut counter = ExtCounter::default();
        let mut plain: std::collections::BTreeMap<Vec<u8>, (u32, u64)> = Default::default();
        for i in 0..3 * exts.len() {
            let ext = &exts[i % exts.len()];
            counter.add(&[b"n.", ext.as_slice()].concat(), i as u32);
            let c = plain.entry(ext.to_ascii_lowercase()).or_default();
            *c = (c.0 + 1, c.1 + i as u64);
        }
        let table = counter.finish();
        assert!(table.counts.iter().eq(plain.values()));
        let order: Vec<&Vec<u8>> = plain.keys().collect();
        for ext in &exts {
            let id = table.of(&[b"n.", ext.as_slice()].concat(), &mut Vec::new()) as usize;
            assert_eq!(*order[id], ext.to_ascii_lowercase());
        }
        assert_eq!(short_key(b"a\0"), None);
    }

    #[test]
    fn the_extension_is_what_follows_the_last_dot() {
        assert_eq!(extension_of(b"a.txt"), Some(&b"txt"[..]));
        assert_eq!(extension_of(b"a.tar.gz"), Some(&b"gz"[..]));
        assert_eq!(extension_of(b"A.TXT"), Some(&b"TXT"[..]), "exact bytes");
        assert_eq!(extension_of(b"a..b"), Some(&b"b"[..]));
        assert_eq!(extension_of(b".a.b"), Some(&b"b"[..]));
        assert_eq!(extension_of(b"a.b c"), Some(&b"b c"[..]));
    }

    #[test]
    fn a_leading_dot_or_a_trailing_dot_gives_no_extension() {
        assert_eq!(extension_of(b".gitignore"), None);
        assert_eq!(extension_of(b"notes."), None);
        assert_eq!(extension_of(b"."), None);
        assert_eq!(extension_of(b".."), None);
        assert_eq!(extension_of(b"a.."), None);
        assert_eq!(extension_of(b"Makefile"), None);
        assert_eq!(extension_of(b""), None);
    }

    #[test]
    fn both_forms_of_the_extension_ids_answer_alike() {
        let ids = vec![3, NO_EXT, 0, 3, 65_534, NO_EXT];
        let narrow = OfName::new(ids.clone(), 65_535 - 1);
        assert!(matches!(narrow, OfName::Narrow(_)));
        let wide = OfName::new(ids.clone(), 65_535);
        assert!(matches!(wide, OfName::Wide(_)));
        for of_name in [narrow, wide] {
            let e = Extensions {
                arena: Vec::new(),
                offsets: vec![0],
                of_name,
                counts: Vec::new(),
            };
            assert_eq!(&*e.of_names(), ids.as_slice());
            for (id, &x) in ids.iter().enumerate() {
                assert_eq!(e.of_name(id as u32), x);
            }
            for ext in [None, Some(3), Some(0), Some(65_534), Some(7), Some(70_000)] {
                let mut got = Vec::new();
                e.each_name_with(ext, |id| {
                    got.push(id);
                    true
                });
                let want: Vec<u32> = (0..ids.len() as u32)
                    .filter(|&id| ext.is_none_or(|x| ids[id as usize] == x))
                    .collect();
                assert_eq!(got, want, "extension {ext:?}");
            }
            let mut first = Vec::new();
            e.each_name_with(Some(3), |id| {
                first.push(id);
                false
            });
            assert_eq!(first, [0], "stops when asked");
        }
    }

    fn dict() -> Dictionary {
        // dictionary order: .profile, a.RS, b.rs, c.Tar.GZ, d.gz, Makefile, z.a
        Dictionary::build(vec![
            (b"b.rs".to_vec(), 2),
            (b"a.RS".to_vec(), 5),
            (b"Makefile".to_vec(), 1),
            (b"c.Tar.GZ".to_vec(), 1),
            (b"d.gz".to_vec(), 7),
            (b".profile".to_vec(), 1),
            (b"z.a".to_vec(), 3),
        ])
        .unwrap()
    }

    #[test]
    fn extensions_are_folded_distinct_and_in_byte_order() {
        let d = dict();
        let e = Extensions::build(&d);
        assert_eq!(e.len(), 3);
        assert!(!e.is_empty());
        assert_eq!(e.get(0), b"a");
        assert_eq!(e.get(1), b"gz");
        assert_eq!(e.get(2), b"rs");
    }

    #[test]
    fn names_that_share_an_extension_share_an_id() {
        let d = dict();
        let e = Extensions::build(&d);
        let of = |name: &[u8]| e.of_name(d.find(name).unwrap());
        assert_eq!(of(b".profile"), NO_EXT);
        assert_eq!(of(b"Makefile"), NO_EXT);
        assert_eq!(of(b"a.RS"), 2);
        assert_eq!(of(b"b.rs"), 2);
        assert_eq!(of(b"c.Tar.GZ"), 1);
        assert_eq!(of(b"d.gz"), 1);
        assert_eq!(of(b"z.a"), 0);
    }

    #[test]
    fn find_ignores_ascii_case_and_misses_what_is_absent() {
        let e = Extensions::build(&dict());
        assert_eq!(e.find(b"rs"), Some(2));
        assert_eq!(e.find(b"RS"), Some(2));
        assert_eq!(e.find(b"Gz"), Some(1));
        assert_eq!(e.find(b"a"), Some(0));
        assert_eq!(e.find(b"r"), None);
        assert_eq!(e.find(b"rss"), None);
        assert_eq!(e.find(b"tar"), None);
        assert_eq!(e.find(b"profile"), None);
        assert_eq!(e.find(b""), None);
    }

    #[test]
    fn counts_are_names_and_entries_per_extension() {
        let e = Extensions::build(&dict());
        assert_eq!(e.count(0), (1, 3));
        assert_eq!(e.count(1), (2, 8));
        assert_eq!(e.count(2), (2, 7));
    }

    #[test]
    fn an_empty_dictionary_has_no_extensions() {
        let e = Extensions::build(&Dictionary::build(Vec::new()).unwrap());
        assert_eq!(e.len(), 0);
        assert!(e.is_empty());
        assert_eq!(e.find(b"rs"), None);
    }
}
