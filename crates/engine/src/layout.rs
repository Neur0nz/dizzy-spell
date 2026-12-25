//! Keyboard layouts, for searching in two at once: a query typed on one layout is also read
//! as if the same keys had been pressed on the other (`invoice` typed while the keyboard was
//! on Hebrew comes out as `ןמהםןבק`, and is read back as `invoice`).
//!
//! A layout is a table from physical key to the characters it types. The window fills it from
//! the system (Windows: the installed layouts; Linux: XKB). Nothing here reads the system, so
//! the command line and the tests can use the same code with any table.
//!
//! Keys are PC scan codes (set 1, as Windows names them); on Linux the evdev code of a key in
//! the main block is the same number.

use std::collections::HashMap;

use crate::query::{Query, FILTER_NAMES};

/// A physical key: its PC scan code (set 1).
pub type KeyId = u16;

/// One keyboard layout: the characters its keys type, without and with Shift.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// What the system calls it ("00000409", "us"), to keep a choice across restarts.
    pub id: String,
    /// The name a person reads ("English (US)").
    pub name: String,
    /// A short tag for the query line ("EN", "HE").
    pub short: String,
    /// Each key with what it types without Shift and with it.
    pub keys: Vec<(KeyId, [Option<char>; 2])>,
}

impl Layout {
    /// Whether the layout types Latin letters on its letter keys, as English, French or
    /// German do. Filter names are typed on one of these.
    pub fn latin(&self) -> bool {
        self.keys
            .iter()
            .filter(|(_, c)| c[0].is_some_and(|c| c.is_ascii_lowercase()))
            .count()
            >= 20
    }

    /// The character `key` types, without Shift (`shift` false) or with it.
    pub fn char_at(&self, key: KeyId, shift: bool) -> Option<char> {
        self.keys
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, c)| c[usize::from(shift)])
    }
}

/// Where a character is typed: which key, and whether with Shift.
type Place = (KeyId, u8);

/// Two layouts and the way from each one's characters to the other's.
#[derive(Clone, Debug)]
pub struct Pair {
    layouts: [Layout; 2],
    /// For each layout, where each character it types is.
    places: [HashMap<char, Place>; 2],
    /// For each layout, what it types at each place.
    chars: [HashMap<Place, char>; 2],
}

/// The query as it reads on the other layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    pub query: Query,
    /// The layout the words were read on: an index into `Pair::layouts`.
    pub layout: usize,
    /// The words as they read there, for the query line and for highlighting.
    pub words: Vec<String>,
}

impl Pair {
    pub fn new(a: Layout, b: Layout) -> Pair {
        let index = |l: &Layout| {
            let mut places = HashMap::new();
            let mut chars = HashMap::new();
            for &(key, cs) in &l.keys {
                for (level, c) in cs.iter().enumerate() {
                    let Some(c) = *c else { continue };
                    let place = (key, level as u8);
                    chars.insert(place, c);
                    // A character on two keys is typed on the first one listed, without Shift
                    // when it can be.
                    places
                        .entry(c)
                        .and_modify(|p: &mut Place| {
                            if place.1 < p.1 {
                                *p = place
                            }
                        })
                        .or_insert(place);
                }
            }
            (places, chars)
        };
        let (pa, ca) = index(&a);
        let (pb, cb) = index(&b);
        Pair {
            layouts: [a, b],
            places: [pa, pb],
            chars: [ca, cb],
        }
    }

    pub fn layouts(&self) -> &[Layout; 2] {
        &self.layouts
    }

    /// Which layout `word` was typed on: the one that types more of its characters that the
    /// other cannot. None when neither does (digits alone) or both do equally.
    pub fn typed_on(&self, word: &str) -> Option<usize> {
        let mut only = [0usize; 2];
        for c in word.chars().flat_map(char::to_lowercase) {
            match (
                self.places[0].contains_key(&c),
                self.places[1].contains_key(&c),
            ) {
                (true, false) => only[0] += 1,
                (false, true) => only[1] += 1,
                _ => {}
            }
        }
        match only[0].cmp(&only[1]) {
            std::cmp::Ordering::Greater => Some(0),
            std::cmp::Ordering::Less => Some(1),
            std::cmp::Ordering::Equal => None,
        }
    }

    /// `word` as the same keys type it on layout `to`, reading each character on the other
    /// layout. A character the other layout cannot type, or `to` has nothing for, stays.
    /// Letters are read in lower case: search ignores case.
    pub fn read_on(&self, word: &str, to: usize) -> String {
        let from = 1 - to;
        word.chars()
            .flat_map(char::to_lowercase)
            .map(|c| {
                self.places[from]
                    .get(&c)
                    .and_then(|p| self.chars[to].get(p))
                    .copied()
                    .unwrap_or(c)
            })
            .collect()
    }

    /// The word as it reads on the layout it was not typed on, with that layout; None when it
    /// reads the same.
    pub fn flip(&self, word: &str) -> Option<(usize, String)> {
        let to = 1 - self.typed_on(word)?;
        let read = self.read_on(word, to);
        (read != word.to_lowercase()).then_some((to, read))
    }

    /// The query as it reads on the other layout: every search word, included or excluded, is
    /// flipped; filters stay as they are. None when no word reads differently. When the words
    /// were typed on different layouts, the reading is named after the layout of the first one
    /// that changed.
    pub fn other_reading(&self, q: &Query) -> Option<Reading> {
        let mut layout = None;
        let mut flip = |w: &[u8]| -> Option<String> {
            let w = std::str::from_utf8(w).ok()?;
            let (to, read) = self.flip(w)?;
            layout.get_or_insert(to);
            Some(read)
        };
        let mut query = q.clone();
        let mut words = Vec::new();
        for t in query.terms.iter_mut() {
            if let Some(read) = flip(t) {
                *t = read.as_bytes().to_ascii_lowercase();
            }
            words.push(String::from_utf8_lossy(t).into_owned());
        }
        for t in query.excluded.iter_mut() {
            if let Some(read) = flip(t) {
                *t = read.as_bytes().to_ascii_lowercase();
            }
        }
        Some(Reading {
            layout: layout?,
            query,
            words,
        })
    }

    /// Whether exactly one of the two layouts is Latin, so that filter words typed on the
    /// other can be read on it.
    pub fn reads_latin(&self) -> bool {
        self.latin().is_some()
    }

    /// The Latin layout of the two and the other, when exactly one is Latin.
    fn latin(&self) -> Option<(usize, usize)> {
        match (self.layouts[0].latin(), self.layouts[1].latin()) {
            (true, false) => Some((0, 1)),
            (false, true) => Some((1, 0)),
            _ => None,
        }
    }

    /// `s` with each character that only the other layout types read on the Latin one. Text
    /// that either layout types (`.`, `>`, digits) stays as it is, and so does all of it
    /// unless exactly one of the two layouts is Latin.
    pub fn to_latin(&self, s: &str) -> String {
        let Some((latin, other)) = self.latin() else {
            return s.to_string();
        };
        s.chars()
            .map(|c| {
                let lower = c.to_lowercase().next().unwrap_or(c);
                if self.places[latin].contains_key(&c) || self.places[latin].contains_key(&lower) {
                    return c;
                }
                self.places[other]
                    .get(&c)
                    .and_then(|p| self.chars[latin].get(p))
                    .copied()
                    .unwrap_or(c)
            })
            .collect()
    }

    /// A filter word typed on the non-Latin layout, rewritten as typed on the Latin one, or
    /// None when `word` is not one or reads the same. The name before the colon must read as
    /// a filter name exactly (`קסא:` is `ext:`), so a colon in the wrong place makes no
    /// filter. The value is read on the Latin layout too, except a folder (`in:`) or a user
    /// (`owner:`), which may be in any language. A word that starts with a colon (`:קסא`) is
    /// being written as a filter: it reads on the Latin layout from its first letter, and
    /// loses that colon once its name is complete (`:ext:pdf` is `ext:pdf`). When the two
    /// layouts are not one Latin and one other, nothing is read, but the leading colon still
    /// completes.
    pub fn filter_word(&self, word: &str) -> Option<String> {
        let fixed = latin_filter_word(word, |s| self.to_latin(s))?;
        (fixed != word).then_some(fixed)
    }
}

/// The filter word `word` reads as once `to_latin` reads its letters on a Latin layout (see
/// `Pair::filter_word`), or None when it is not one. Also used without a second layout, for
/// the leading colon alone.
pub fn latin_filter_word(word: &str, to_latin: impl Fn(&str) -> String) -> Option<String> {
    if let Some(rest) = word.strip_prefix(':') {
        // Still writing the name: all of it reads as Latin.
        let Some((name, value)) = rest.split_once(':') else {
            return Some(format!(":{}", to_latin(rest)));
        };
        let name = to_latin(name).to_ascii_lowercase();
        if !FILTER_NAMES.contains(&name.as_str()) {
            return Some(format!(":{}", to_latin(rest)));
        }
        return Some(filter_value(&name, value, &to_latin));
    }
    let (name, value) = word.split_once(':')?;
    let name = to_latin(name).to_ascii_lowercase();
    FILTER_NAMES
        .contains(&name.as_str())
        .then(|| filter_value(&name, value, &to_latin))
}

fn filter_value(name: &str, value: &str, to_latin: impl Fn(&str) -> String) -> String {
    // Names, folders, patterns and words of the text may be in any language; every other
    // value is written in Latin.
    if matches!(name, "in" | "owner" | "content") || crate::query::PATTERN_NAMES.contains(&name) {
        format!("{name}:{value}")
    } else {
        format!("{name}:{}", to_latin(value))
    }
}

/// The filter names a leading-colon word being written (`:e`) may become, in the order the
/// query line suggests them.
pub fn filter_suggestions(start: &str) -> Vec<&'static str> {
    let start = start.to_ascii_lowercase();
    SUGGESTED
        .iter()
        .copied()
        .filter(|n| n.starts_with(start.as_str()))
        .collect()
}

/// The filter names worth suggesting, commonest first: no plural or second spelling.
const SUGGESTED: [&str; 13] = [
    "ext", "type", "size", "dm", "in", "file", "folder", "dc", "da", "owner", "attrib", "accents",
    "content",
];

/// Tables for tests: US English and the standard Hebrew layout, letters and the punctuation
/// Hebrew moves. The window reads real ones from the system.
#[doc(hidden)]
pub mod tables {
    use super::{KeyId, Layout};

    const LETTER_KEYS: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,./";
    const LETTER_SCANS: [KeyId; 33] = [
        0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1e, 0x1f, 0x20,
        0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2c, 0x2d, 0x2e, 0x2f, 0x30, 0x31, 0x32,
        0x33, 0x34, 0x35,
    ];
    const US_SHIFTED: &str = "QWERTYUIOP{}ASDFGHJKL:\"ZXCVBNM<>?";
    const HEBREW: &str = "/'קראטוןםפ][שדגכעיחלךף,זסבהנמצתץ.";

    fn digits() -> Vec<(KeyId, [Option<char>; 2])> {
        "1234567890"
            .chars()
            .zip("!@#$%^&*()".chars())
            .enumerate()
            .map(|(i, (d, s))| (0x02 + i as KeyId, [Some(d), Some(s)]))
            .collect()
    }

    pub fn us() -> Layout {
        let mut keys = digits();
        keys.extend(
            LETTER_SCANS
                .iter()
                .zip(LETTER_KEYS.chars().zip(US_SHIFTED.chars()))
                .map(|(&k, (c, s))| (k, [Some(c), Some(s)])),
        );
        Layout {
            id: "us".into(),
            name: "English (US)".into(),
            short: "EN".into(),
            keys,
        }
    }

    /// With Shift, Hebrew types the Latin capitals (and the US punctuation) on each key.
    pub fn hebrew() -> Layout {
        let mut keys = digits();
        keys.extend(
            LETTER_SCANS
                .iter()
                .zip(HEBREW.chars().zip(US_SHIFTED.chars()))
                .map(|(&k, (c, s))| (k, [Some(c), Some(s)])),
        );
        Layout {
            id: "il".into(),
            name: "Hebrew".into(),
            short: "HE".into(),
            keys,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tables::{hebrew, us};
    use super::*;
    use crate::parse;

    fn pair() -> Pair {
        Pair::new(us(), hebrew())
    }

    #[test]
    fn a_word_typed_on_the_wrong_layout_reads_back() {
        let p = pair();
        assert_eq!(p.flip("ןמהםןבק"), Some((0, "invoice".to_string())));
        assert_eq!(p.flip("invoice"), Some((1, "ןמהםןבק".to_string())));
        assert_eq!(p.flip("INVOICE"), Some((1, "ןמהםןבק".to_string())));
        // חשבונית typed on English.
        assert_eq!(p.flip("jacubh,"), Some((1, "חשבונית".to_string())));
        assert_eq!(p.flip("חשבונית"), Some((0, "jacubh,".to_string())));
    }

    #[test]
    fn text_both_layouts_type_reads_the_same() {
        let p = pair();
        assert_eq!(p.flip("2024"), None);
        assert_eq!(p.flip(""), None);
        // Mostly Latin: read as typed on English, the dot is the Hebrew `ץ` key.
        assert_eq!(p.flip("a.b"), Some((1, "שץנ".to_string())));
    }

    #[test]
    fn the_other_reading_flips_words_and_keeps_filters() {
        let p = pair();
        let q = parse("ןמהםןבק !םךג ext:pdf size:>1mb", 0).unwrap();
        let r = p.other_reading(&q).unwrap();
        assert_eq!(r.layout, 0);
        assert_eq!(r.words, ["invoice"]);
        assert_eq!(r.query.terms, [b"invoice".to_vec()]);
        assert_eq!(r.query.excluded, [b"old".to_vec()]);
        assert_eq!(r.query.ext, q.ext);
        assert_eq!(r.query.size, q.size);
        assert!(p
            .other_reading(&parse("2024 ext:pdf", 0).unwrap())
            .is_none());
        assert!(p.other_reading(&parse("", 0).unwrap()).is_none());
    }

    #[test]
    fn a_filter_typed_on_hebrew_becomes_english_at_its_colon() {
        let p = pair();
        assert_eq!(p.filter_word("קסא:"), Some("ext:".into()));
        assert_eq!(p.filter_word("קסא:פגכ"), Some("ext:pdf".into()));
        assert_eq!(p.filter_word("ext:פגכ"), Some("ext:pdf".into()));
        // The value keeps what English types too: the dot stays a dot.
        assert_eq!(p.filter_word("ext:tar.gz"), None);
        assert_eq!(p.filter_word("דןזק:>10צנ"), Some("size:>10mb".into()));
        // A folder or a user stays as typed.
        assert_eq!(p.filter_word("ןמ:מסמכים"), Some("in:מסמכים".into()));
        // Not a filter name: nothing changes.
        assert_eq!(p.filter_word("קס:פגכ"), None);
        assert_eq!(p.filter_word("קסאפג:"), None);
        assert_eq!(p.filter_word("שלום"), None);
        assert_eq!(p.filter_word("ext:pdf"), None);
    }

    #[test]
    fn a_leading_colon_writes_the_filter_in_latin_from_the_start() {
        let p = pair();
        assert_eq!(p.filter_word(":ק"), Some(":e".into()));
        assert_eq!(p.filter_word(":קסא"), Some(":ext".into()));
        assert_eq!(p.filter_word(":קסא:"), Some("ext:".into()));
        assert_eq!(p.filter_word(":ext:פגכ"), Some("ext:pdf".into()));
        assert_eq!(p.filter_word(":ext:pdf"), Some("ext:pdf".into()));
        // Not a name yet, or never: it stays a word being written.
        assert_eq!(p.filter_word(":extpdf"), None);
        assert_eq!(p.filter_word(":קסאפגכ"), Some(":extpdf".into()));
        // Without a second layout, the leading colon still completes.
        assert_eq!(
            latin_filter_word(":dm:7d", str::to_string),
            Some("dm:7d".into())
        );
    }

    #[test]
    fn a_leading_colon_completes_on_any_two_layouts() {
        // Two Latin layouts, or two others: nothing reads in Latin, but the colon goes.
        for p in [Pair::new(us(), us()), Pair::new(hebrew(), hebrew())] {
            assert!(!p.reads_latin());
            assert_eq!(p.filter_word(":ext:pdf"), Some("ext:pdf".into()));
            assert_eq!(p.filter_word(":ext"), None);
            assert_eq!(p.filter_word("קסא:פגכ"), None);
            assert_eq!(p.filter_word("ext:pdf"), None);
        }
        assert!(pair().reads_latin());
    }

    #[test]
    fn suggestions_follow_the_start_of_the_name() {
        assert_eq!(filter_suggestions("e"), ["ext"]);
        assert_eq!(filter_suggestions("d"), ["dm", "dc", "da"]);
        assert_eq!(filter_suggestions("f"), ["file", "folder"]);
        assert_eq!(filter_suggestions("").len(), SUGGESTED.len());
        assert!(filter_suggestions("x").is_empty());
    }

    #[test]
    fn layouts_know_whether_they_type_latin() {
        assert!(us().latin());
        assert!(!hebrew().latin());
        assert_eq!(us().char_at(0x25, false), Some('k'));
        assert_eq!(hebrew().char_at(0x25, false), Some('ל'));
    }

    #[test]
    fn every_filter_name_parses() {
        for n in SUGGESTED {
            assert!(FILTER_NAMES.contains(&n), "{n}");
        }
        // Each name is one the parser takes as a filter, never as a search word.
        for n in FILTER_NAMES {
            let filter = |w: String| parse(&w, 0).map_or(true, |q| q.terms.is_empty());
            assert!(filter(format!("{n}:")) || filter(format!("{n}:x")), "{n}");
        }
    }
}
