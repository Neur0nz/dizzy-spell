use crate::dict::Dictionary;
use crate::error::QueryError;
use crate::fold::{
    contains_ascii_folded, contains_folded, fold_byte, fold_char, fold_name, Fold, SEP, TO_ASCII,
};

/// Longest query the scan supports, in bytes.
pub const MAX_NEEDLE: usize = 64;

/// The longest start of a word that the scan accepts: one whose fold, as `Needle::with_fold`
/// folds it, is at most `MAX_NEEDLE` bytes. Any start will do for a scan whose matches are then
/// tested for the whole word.
pub fn needle_part(word: &[u8], fold: Fold) -> &[u8] {
    let text = match std::str::from_utf8(word) {
        Ok(text) => text,
        // A word that is not UTF-8 is compared with ASCII folding, which keeps its length. When
        // its first fault lies in the first `MAX_NEEDLE` bytes, those bytes are not UTF-8
        // either and are compared the same way; otherwise cut the UTF-8 text before the fault.
        Err(e) if e.valid_up_to() < MAX_NEEDLE => return &word[..word.len().min(MAX_NEEDLE)],
        Err(e) => std::str::from_utf8(&word[..e.valid_up_to()]).expect("valid up to here"),
    };
    // Each character folds on its own, so the fold of a start is the start of the fold.
    let mut folded = 0;
    for (i, c) in text.char_indices() {
        folded += fold_char(c, fold).map_or(0, char::len_utf8);
        if folded > MAX_NEEDLE {
            return &word[..i];
        }
    }
    &word[..text.len()]
}

/// The test for one folded query byte `b`: a name byte `x` matches when `(x | or) == val`.
/// Proved in `proofs` below to mean `fold_byte(x) == b`.
#[inline]
pub(crate) fn pattern(b: u8) -> (u8, u8) {
    if b.is_ascii_lowercase() {
        (0x20, b)
    } else {
        (0, b)
    }
}

/// Which names the byte scan of the dictionary can miss for a query: the names it must also look
/// for in the side dictionary of folded names (`side.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// None: the query is ASCII without a letter that a non-ASCII character folds to, or it is
    /// not valid UTF-8 and so is matched with ASCII folding only.
    Ascii,
    /// The names whose fold gains ASCII, as the query is ASCII.
    Gain,
    /// Every name whose fold differs from its ASCII fold.
    All,
}

/// A query string prepared for scanning one dictionary.
#[derive(Clone)]
pub struct Needle {
    /// The query folded with `mode` (or with ASCII folding only, when it is not valid UTF-8).
    pub(crate) folded: Vec<u8>,
    /// For each query byte, `(or, val)` such that a name byte `x` matches when `(x | or) == val`.
    pub(crate) pat: Vec<(u8, u8)>,
    /// Position of the query byte that is rarest in the dictionary.
    pub(crate) i0: usize,
    /// Position of the second-rarest query byte. Equals `i0` for a one-byte query.
    pub(crate) i1: usize,
    pub(crate) mode: Fold,
    #[doc(hidden)] // public for index-core's delta, which tests it
    pub reach: Reach,
    /// The query is not valid UTF-8: it is compared with ASCII folding only.
    plain: bool,
}

impl Needle {
    /// As `with_fold`, ignoring case but not accents.
    pub fn new(text: &[u8], dict: &Dictionary) -> Result<Needle, QueryError> {
        Needle::with_fold(text, dict, Fold::Case)
    }

    /// Fails when the query is empty, longer than `MAX_NEEDLE`, or contains the separator. A
    /// query with more than one fault reports the first of these. Emptiness and length are
    /// those of the folded query, which is what the scan compares: folding can change the
    /// length either way, and `Fold::Bare` drops marks. A query that is not UTF-8 folds to the
    /// same length.
    pub fn with_fold(text: &[u8], dict: &Dictionary, mode: Fold) -> Result<Needle, QueryError> {
        let plain = std::str::from_utf8(text).is_err();
        let folded: Vec<u8> = if plain {
            text.iter().map(|&b| fold_byte(b)).collect()
        } else {
            fold_name(text, mode)
        };
        if folded.is_empty() {
            return Err(QueryError::EmptyText);
        }
        if folded.len() > MAX_NEEDLE {
            return Err(QueryError::TextTooLong);
        }
        if text.contains(&SEP) {
            return Err(QueryError::SeparatorInText);
        }
        let reach = if plain {
            Reach::Ascii
        } else if !folded.is_ascii() {
            Reach::All
        } else if mode == Fold::Bare || TO_ASCII.iter().any(|&(_, a)| folded.contains(&a)) {
            Reach::Gain
        } else {
            Reach::Ascii
        };
        Ok(Needle::prepared(folded, dict, mode, reach, plain))
    }

    /// The same query, prepared for scanning another dictionary (the rarest bytes differ).
    pub(crate) fn for_dictionary(&self, dict: &Dictionary) -> Needle {
        Needle::prepared(self.folded.clone(), dict, self.mode, self.reach, self.plain)
    }

    fn prepared(
        folded: Vec<u8>,
        dict: &Dictionary,
        mode: Fold,
        reach: Reach,
        plain: bool,
    ) -> Needle {
        let pat: Vec<(u8, u8)> = folded.iter().map(|&b| pattern(b)).collect();
        let hist = dict.hist();
        let mut idx: Vec<usize> = (0..folded.len()).collect();
        idx.sort_by_key(|&i| (hist[folded[i] as usize], i));
        let i0 = idx[0];
        let i1 = if idx.len() > 1 { idx[1] } else { idx[0] };
        Needle {
            folded,
            pat,
            i0,
            i1,
            mode,
            reach,
            plain,
        }
    }

    /// Length of the query in bytes. A `Needle` is never empty.
    pub fn len(&self) -> usize {
        self.folded.len()
    }

    /// The query folded.
    pub fn folded(&self) -> &[u8] {
        &self.folded
    }

    /// How the query is compared with names.
    pub fn fold(&self) -> Fold {
        self.mode
    }

    /// Whether the query is not UTF-8, and so compared with ASCII folding only.
    pub fn plain(&self) -> bool {
        self.plain
    }

    /// The plain definition of a match: `name` folded contains the query folded (with ASCII
    /// folding alone when the query is not valid UTF-8).
    pub fn matches(&self, name: &[u8]) -> bool {
        if self.plain {
            contains_ascii_folded(name, &self.folded)
        } else {
            contains_folded(name, &self.folded, self.mode)
        }
    }

    /// Whether the byte scan finds `name`: its bytes contain the query, ignoring ASCII case.
    /// Implies `matches` (see `side.rs`).
    pub fn matches_bytes(&self, name: &[u8]) -> bool {
        contains_ascii_folded(name, &self.folded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict() -> Dictionary {
        // 'e' is common, 'z' appears once, 'q' never
        Dictionary::build(vec![
            (b"eeee".to_vec(), 1),
            (b"ezra".to_vec(), 1),
            (b"tree".to_vec(), 1),
        ])
        .unwrap()
    }

    #[test]
    fn each_invalid_query_returns_its_own_error() {
        let d = dict();
        assert_eq!(Needle::new(b"", &d).err(), Some(QueryError::EmptyText));
        assert_eq!(
            Needle::new(&[b'a', SEP], &d).err(),
            Some(QueryError::SeparatorInText)
        );
        assert_eq!(
            Needle::new(&[b'a'; MAX_NEEDLE + 1], &d).err(),
            Some(QueryError::TextTooLong)
        );
        assert!(Needle::new(&[b'a'; MAX_NEEDLE], &d).is_ok());
    }

    #[test]
    fn the_length_limit_is_on_the_folded_query() {
        let d = dict();
        // Bare drops the marks: 75 bytes fold to 25.
        let bare = "e\u{301}".repeat(25);
        assert!(bare.len() > MAX_NEEDLE);
        assert!(fold_name(bare.as_bytes(), Fold::Bare).len() <= MAX_NEEDLE);
        let n = Needle::with_fold(bare.as_bytes(), &d, Fold::Bare).unwrap();
        assert_eq!(n.folded(), "e".repeat(25).as_bytes());
        // Case folds three-byte letters to fewer bytes: ẞ to ß, the Kelvin sign to "k".
        for (c, to) in [("\u{1E9E}", "\u{DF}"), ("\u{212A}", "k")] {
            let q = c.repeat(22);
            assert!(q.len() > MAX_NEEDLE);
            assert!(fold_name(q.as_bytes(), Fold::Case).len() <= MAX_NEEDLE);
            let n = Needle::with_fold(q.as_bytes(), &d, Fold::Case).unwrap();
            assert_eq!(n.folded(), to.repeat(22).as_bytes());
        }
        // And a query that fits but whose fold grows past the limit is refused: Ⱥ (2 bytes)
        // folds to ⱥ (3 bytes).
        let grows = "\u{23A}".repeat(MAX_NEEDLE / 2);
        assert!(grows.len() <= MAX_NEEDLE);
        assert!(fold_name(grows.as_bytes(), Fold::Case).len() > MAX_NEEDLE);
        assert_eq!(
            Needle::with_fold(grows.as_bytes(), &d, Fold::Case).err(),
            Some(QueryError::TextTooLong)
        );
    }

    #[test]
    fn folds_the_query() {
        let n = Needle::new(b"ReAd.Me", &dict()).unwrap();
        assert_eq!(n.folded(), b"read.me");
        assert_eq!(n.len(), 7);
    }

    #[test]
    fn letters_match_both_cases_and_other_bytes_exactly() {
        let n = Needle::new(b"a.", &dict()).unwrap();
        assert_eq!(n.pat, vec![(0x20, b'a'), (0, b'.')]);
        for x in 0..=255u8 {
            assert_eq!((x | 0x20) == b'a', x == b'a' || x == b'A', "byte {x}");
        }
    }

    #[test]
    fn picks_the_rarest_bytes_as_candidates() {
        let n = Needle::new(b"eze", &dict()).unwrap();
        assert_eq!(n.i0, 1, "z is rarest");
        assert_eq!(n.i1, 0, "then the first e");
        let one = Needle::new(b"e", &dict()).unwrap();
        assert_eq!((one.i0, one.i1), (0, 0));
        let unseen = Needle::new(b"eq", &dict()).unwrap();
        assert_eq!(unseen.i0, 1, "a byte that never occurs is rarest of all");
    }

    #[test]
    fn matches_is_case_insensitive_substring() {
        let n = Needle::new(b"Fig", &dict()).unwrap();
        assert!(n.matches(b"tsconfig.json"));
        assert!(n.matches(b"CONFIG"));
        assert!(n.matches(b"fig"));
        assert!(!n.matches(b"fi"));
        assert!(!n.matches(b"f-i-g"));
    }
}

/// Bounded proofs, run with `cargo kani -p index-names` (the deep tier).
#[cfg(kani)]
mod proofs {
    use super::*;

    /// For every name byte and every query byte: the scan's byte test is the case-insensitive
    /// comparison the definition of a match uses.
    #[kani::proof]
    fn the_byte_test_is_folded_equality() {
        let x: u8 = kani::any();
        let q: u8 = kani::any();
        let (or, val) = pattern(fold_byte(q));
        assert_eq!((x | or) == val, fold_byte(x) == fold_byte(q));
    }
}
