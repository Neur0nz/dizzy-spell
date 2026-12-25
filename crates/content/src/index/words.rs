//! The words of a text, as the index has them, and what a search looks for among them.
//!
//! A word is a run of letters and digits, folded as a search without accents folds text
//! (`Fold::Bare`). Scripts written without spaces have no such runs worth keeping: a sentence
//! of Chinese would be a word that no other file holds. Their characters end a word as
//! punctuation does, and a file that has any is marked ([`Words::unspaced`]).

use std::sync::LazyLock;

use index_names::fold::{fold_char, Fold};

/// The most characters of a word. A longer run is kept in pieces this long, each beginning
/// `SURE` characters after the last, so that any `SURE` characters of it lie within one.
const LONGEST: usize = 64;
const SURE: usize = LONGEST / 2;
/// A file whose words take more is read at each search: a table of numbers or measurements,
/// whose words would take as much room on disk as its text.
const MOST: usize = 8 << 20;
/// Between two words of a list, and around it: in no word, and lower than any byte of one.
pub(super) const END: u8 = b'\n';

/// What a character is to a word: `BREAK` ends it, `GONE` is as if it were not there, and
/// anything else is the character it folds to.
const BREAK: u16 = 0;
const GONE: u16 = 0xFFFF;

/// `role` of each character that UTF-8 writes in one or two bytes.
static LOW: LazyLock<[u16; 0x800]> = LazyLock::new(|| {
    std::array::from_fn(|c| match char::from_u32(c as u32).map(role) {
        Some(Role::Letter(f)) => u16::try_from(u32::from(f)).expect("folds within the first plane"),
        Some(Role::Gone) => GONE,
        _ => BREAK,
    })
});

enum Role {
    Letter(char),
    /// Folding drops it.
    Gone,
    Break,
    /// Of a script written without spaces.
    Unspaced,
}

fn role(c: char) -> Role {
    match fold_char(c, Fold::Bare) {
        None => Role::Gone,
        Some(f) if !f.is_alphanumeric() => Role::Break,
        Some(f) if unspaced(f) => Role::Unspaced,
        Some(f) => Role::Letter(f),
    }
}

/// Thai, Lao, Burmese, Khmer, and what Chinese and Japanese are written in.
fn unspaced(c: char) -> bool {
    matches!(u32::from(c),
        0x0E00..=0x0EFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x3005..=0x3007 | 0x3040..=0x312F
        | 0x31A0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA9E0..=0xA9FF
        | 0xAA60..=0xAA7F | 0xF900..=0xFAFF | 0xFF66..=0xFF9F | 0x1_AFF0..=0x1_B16F
        | 0x2_0000..=0x3_FFFF)
}

/// Distinct words, numbered in the order they came.
#[derive(Default)]
pub(super) struct Set {
    bytes: Vec<u8>,
    ends: Vec<u32>,
    /// Open addressing: a word's number and one, or 0 for none. A power of two long.
    table: Vec<u32>,
}

impl Set {
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn get(&self, i: usize) -> &[u8] {
        let start = i.checked_sub(1).map_or(0, |i| self.ends[i]);
        &self.bytes[start as usize..self.ends[i] as usize]
    }

    /// The number of `word`, added if it is new.
    pub fn insert(&mut self, word: &[u8]) -> u32 {
        if self.table.len() < 2 * (self.len() + 1) {
            self.grow();
        }
        let mask = self.table.len() - 1;
        let mut at = hash(word) as usize & mask;
        loop {
            match self.table[at] {
                0 => break,
                i if self.get(i as usize - 1) == word => return i - 1,
                _ => at = (at + 1) & mask,
            }
        }
        self.bytes.extend_from_slice(word);
        self.ends.push(self.bytes.len() as u32);
        self.table[at] = self.len() as u32;
        self.len() as u32 - 1
    }

    fn grow(&mut self) {
        let size = (2 * self.table.len()).max(1024);
        self.table.clear();
        self.table.resize(size, 0);
        for i in 0..self.len() {
            let mut at = hash(self.get(i)) as usize & (size - 1);
            while self.table[at] != 0 {
                at = (at + 1) & (size - 1);
            }
            self.table[at] = i as u32 + 1;
        }
    }

    /// Forget the words, and the memory of one text far bigger than most.
    fn clear(&mut self) {
        if self.table.len() > 1 << 16 {
            *self = Set::default();
        }
        self.bytes.clear();
        self.ends.clear();
        self.table.fill(0);
    }

    /// The memory it holds, about.
    pub fn bytes(&self) -> usize {
        self.bytes.len() + 4 * (self.ends.len() + self.table.len())
    }
}

/// Words come from files, and one made to fill a table's chains costs only the time to index
/// that file: no key.
fn hash(word: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = word.len() as u64;
    let (eights, rest) = word.as_chunks::<8>();
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    for c in eights.iter().chain([&last]) {
        h = (h.rotate_left(23) ^ u64::from_le_bytes(*c)).wrapping_mul(K);
    }
    h ^ (h >> 32)
}

/// The words of one text, taken from its pieces as they are read. Kept from one text to the
/// next, for its memory.
#[derive(Default)]
pub struct Words {
    pub(super) set: Set,
    run: Run,
    /// The text has characters of a script written without spaces.
    pub(super) unspaced: bool,
    /// The file has pages that are pictures, whose text is not in this one.
    pub scans: bool,
}

/// The word being read: what is kept of it so far, and how many characters that is.
#[derive(Default)]
struct Run {
    text: Vec<u8>,
    chars: usize,
}

impl Words {
    /// Forget the last text: another starts.
    pub fn start(&mut self) {
        self.set.clear();
        self.run.text.clear();
        self.run.chars = 0;
        self.unspaced = false;
        self.scans = false;
    }

    /// The text goes on with `piece`; a word may go on from the piece before.
    pub fn piece(&mut self, piece: &str) {
        let low = &*LOW;
        let bytes = piece.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                i += 1;
                match low[usize::from(b)] {
                    BREAK => self.end(),
                    f => self.letter(&[f as u8]),
                }
                continue;
            }
            let c = piece[i..].chars().next().expect("not at the end");
            i += c.len_utf8();
            let role = match low.get(c as usize) {
                Some(&BREAK) => Role::Break,
                Some(&GONE) => Role::Gone,
                Some(&f) => Role::Letter(char::from_u32(f.into()).expect("a character")),
                None => role(c),
            };
            match role {
                Role::Letter(f) => self.letter(f.encode_utf8(&mut [0; 4]).as_bytes()),
                Role::Gone => {}
                Role::Break => self.end(),
                Role::Unspaced => {
                    self.unspaced = true;
                    self.end();
                }
            }
        }
    }

    /// The text goes on with `piece`, however long, until there are too many.
    pub fn whole(&mut self, mut piece: &str) {
        while !piece.is_empty() && !self.too_many() {
            let (some, rest) = piece.split_at(piece.floor_char_boundary(1 << 16));
            self.piece(some);
            piece = rest;
        }
    }

    /// The text has ended.
    pub fn finish(&mut self) {
        self.end();
    }

    /// How many different words there are.
    pub fn len(&self) -> usize {
        self.set.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The memory they take, about.
    pub fn bytes(&self) -> usize {
        self.set.bytes()
    }

    /// Whether they are more than the index keeps of a file, so that the rest is of no use.
    pub fn too_many(&self) -> bool {
        self.bytes() > MOST
    }

    #[inline]
    fn letter(&mut self, c: &[u8]) {
        let run = &mut self.run;
        if run.chars == LONGEST {
            self.set.insert(&run.text);
            // Its second half starts the next piece.
            let starts = |b: &u8| *b & 0xC0 != 0x80;
            let mut starts = (0..).zip(&run.text).filter(|(_, b)| starts(b));
            let half = starts.nth(LONGEST - SURE).map_or(0, |(i, _)| i);
            run.text.drain(..half);
            run.chars = SURE;
        }
        run.text.extend_from_slice(c);
        run.chars += 1;
    }

    #[inline]
    fn end(&mut self) {
        if self.run.chars > 0 {
            self.set.insert(&self.run.text);
            self.run.text.clear();
            self.run.chars = 0;
        }
    }
}

/// What the words of a search look for in a list of words, each between two `END`s.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Wanted {
    /// A text can only match if its list holds all of these.
    pub parts: Vec<Vec<u8>>,
    /// And only if it has characters of a script written without spaces.
    pub unspaced: bool,
    /// Whether a text whose list holds them matches: else it may, and must be read.
    pub exact: bool,
}

impl Wanted {
    /// A word of a search is found anywhere in a text, so its letters before the first
    /// punctuation end a word there, those after the last begin one, and those between two are
    /// a whole one.
    pub fn of(words: &[String]) -> Wanted {
        let mut w = Wanted {
            exact: true,
            ..Wanted::default()
        };
        for word in words {
            let mut part = Vec::new();
            let mut chars = 0;
            for c in word.chars() {
                match role(c) {
                    Role::Gone => {}
                    Role::Letter(f) => {
                        chars += 1;
                        // More than that of a word may lie across two pieces.
                        if chars <= SURE {
                            part.extend_from_slice(f.encode_utf8(&mut [0; 4]).as_bytes());
                        }
                        w.exact &= chars <= SURE;
                    }
                    other => {
                        w.exact = false;
                        w.unspaced |= matches!(other, Role::Unspaced);
                        if (1..=SURE).contains(&chars) {
                            part.push(END);
                        }
                        w.add(std::mem::replace(&mut part, vec![END]));
                        chars = 0;
                    }
                }
            }
            w.add(part);
        }
        w
    }

    fn add(&mut self, part: Vec<u8>) {
        if part.iter().any(|&b| b != END) && !self.parts.contains(&part) {
            self.parts.push(part);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(pieces: &[&str]) -> (Vec<String>, bool) {
        let mut w = Words::default();
        w.piece("left over");
        w.start();
        pieces.iter().for_each(|p| w.piece(p));
        w.finish();
        let text = |i| String::from_utf8(w.set.get(i).to_vec()).unwrap();
        ((0..w.len()).map(text).collect(), w.unspaced)
    }

    #[test]
    fn a_set_has_each_word_once() {
        let mut set = Set::default();
        for round in 0..2 {
            for i in 0..5000 {
                assert_eq!(set.insert(format!("w{i}").as_bytes()), i, "round {round}");
            }
        }
        assert_eq!(set.len(), 5000);
    }

    #[test]
    fn a_text_is_its_distinct_words_folded() {
        let (w, unspaced) = words(&["Café, CAFE\u{301} an", "d x_1: שלום\u{5B8} 1.5 and\n"]);
        assert_eq!(w, ["cafe", "and", "x", "1", "שלום\u{5B8}", "5"]);
        assert!(!unspaced);
        let (w, unspaced) = words(&["日本語v2の"]);
        assert_eq!((w, unspaced), (vec!["v2".to_string()], true));
    }

    #[test]
    fn a_long_run_is_kept_in_pieces_that_overlap() {
        for c in ["a", "é", "ж", "𝒳"] {
            let run: String = (0..150)
                .map(|i| {
                    if i % 7 == 0 {
                        c.into()
                    } else {
                        (i % 10).to_string()
                    }
                })
                .collect();
            let folded: Vec<char> = run
                .chars()
                .filter_map(|c| fold_char(c, Fold::Bare))
                .collect();
            let (w, _) = words(&[&run]);
            for start in 0..=folded.len() - SURE {
                let part: String = folded[start..start + SURE].iter().collect();
                assert!(w.iter().any(|w| w.contains(&part)), "{c} {start}");
            }
            let last: String = folded[folded.len() - SURE..].iter().collect();
            assert!(w.iter().any(|w| w.ends_with(&last)));
            assert!(w.iter().all(|w| w.chars().count() <= LONGEST));
        }
    }

    #[test]
    fn a_search_looks_for_parts_of_words() {
        let of = |words: &[&str]| {
            let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
            let w = Wanted::of(&words);
            let text = |p: Vec<u8>| String::from_utf8(p).unwrap().replace('\n', "|");
            let parts: Vec<String> = w.parts.into_iter().map(text).collect();
            (parts.join(" "), w.exact, w.unspaced)
        };
        assert_eq!(of(&["Budg\u{301}"]), ("budg".into(), true, false));
        assert_eq!(of(&["a", "b", "a"]), ("a b".into(), true, false));
        assert_eq!(
            of(&["the annual rep"]),
            ("the| |annual| |rep".into(), false, false)
        );
        assert_eq!(of(&["_x_"]), ("|x|".into(), false, false));
        assert_eq!(of(&["->"]), (String::new(), false, false));
        assert_eq!(of(&["日本v2"]), ("|v2".into(), false, true));
        let long = "x".repeat(SURE);
        assert_eq!(of(&[&long]), (long.clone(), true, false));
        assert_eq!(
            of(&[&format!("{long}y z")]),
            (format!("{long} |z"), false, false)
        );
    }
}
