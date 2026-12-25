use crate::fold_table::{BARE, CASE};
use std::cmp::Ordering;

/// Separator between names in the dictionary arena. Neither Windows nor Linux allows it in a name.
pub const SEP: u8 = 0;

/// ASCII-only case fold: `A`-`Z` become `a`-`z`, every other byte is unchanged.
#[inline(always)]
pub fn fold_byte(b: u8) -> u8 {
    if b.is_ascii_uppercase() {
        b | 0x20
    } else {
        b
    }
}

/// How a query is compared with a name. Both ignore case the Unicode way (simple case folding,
/// so `É` matches `é` and `Ω` matches `ω`); `Bare` also ignores accents.
///
/// The dictionary itself is ordered and scanned with ASCII folding only (`fold_byte`). Names
/// whose fold differs from their ASCII fold are kept a second time, folded, in a side
/// dictionary per mode (`side.rs`), so ASCII names and queries keep the byte scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Fold {
    /// Case is ignored, accents count: `école` matches `École` but not `ecole`.
    #[default]
    Case,
    /// Case and accents are ignored: `ecole` matches `École`, and so does `e\u{301}cole`.
    Bare,
}

/// The combining marks `Fold::Bare` drops. Must match `MARKS` in `scripts/gen_fold.py`.
const MARKS: [std::ops::RangeInclusive<u32>; 5] = [
    0x0300..=0x036F,
    0x1AB0..=0x1AFF,
    0x1DC0..=0x1DFF,
    0x20D0..=0x20FF,
    0xFE20..=0xFE2F,
];

#[inline]
fn is_mark(c: u32) -> bool {
    MARKS.iter().any(|m| m.contains(&c))
}

/// Every character that `fold_char` changes or drops under `mode`, in no order: for a caller
/// that folds long texts and wants to know quickly what to leave alone.
pub fn folding(mode: Fold) -> impl Iterator<Item = u32> {
    let bare = mode == Fold::Bare;
    let keys = CASE.iter().chain(BARE.iter().filter(move |_| bare));
    let marks = MARKS.into_iter().filter(move |_| bare).flatten();
    keys.map(|&(c, _)| c).chain(marks)
}

#[inline]
fn lookup(table: &[(u32, u32)], c: u32) -> Option<u32> {
    table
        .binary_search_by_key(&c, |&(k, _)| k)
        .ok()
        .map(|i| table[i].1)
}

/// One character folded: its simple case fold, and under `Bare` the letter under its accents.
/// `None` for a combining mark that `Bare` drops.
pub fn fold_char(c: char, mode: Fold) -> Option<char> {
    let mut x = c as u32;
    if x < 0x80 {
        return Some(fold_byte(x as u8) as char);
    }
    if mode == Fold::Bare && is_mark(x) {
        return None;
    }
    x = lookup(&CASE, x).unwrap_or(x);
    if mode == Fold::Bare {
        x = lookup(&BARE, x).unwrap_or(x);
    }
    Some(char::from_u32(x).expect("the tables hold only scalar values"))
}

/// Append `name` folded to `out`: valid UTF-8 character by character with `fold_char`, bytes
/// that are not valid UTF-8 copied as they are. An ASCII name folds as `fold_byte` folds it.
pub fn fold_into(name: &[u8], mode: Fold, out: &mut Vec<u8>) {
    if name.is_ascii() {
        out.extend(name.iter().map(|&b| fold_byte(b)));
        return;
    }
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            if let Some(f) = fold_char(c, mode) {
                let mut buf = [0u8; 4];
                out.extend_from_slice(f.encode_utf8(&mut buf).as_bytes());
            }
        }
        out.extend_from_slice(chunk.invalid());
    }
}

/// `name` folded, as a new vector.
pub fn fold_name(name: &[u8], mode: Fold) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    fold_into(name, mode, &mut out);
    out
}

/// Whether the name contains the word `w`, which is already folded, ignoring ASCII case only.
#[inline]
pub fn contains_ascii_folded(name: &[u8], w: &[u8]) -> bool {
    let same = |at: &[u8]| (0..w.len()).all(|k| fold_byte(at[k]) == w[k]);
    w.is_empty() || name.windows(w.len()).any(same)
}

/// The meaning of a match: `name` folded contains `w`, which is already folded the same way.
pub fn contains_folded(name: &[u8], w: &[u8], mode: Fold) -> bool {
    if name.is_ascii() {
        // An ASCII name folds byte by byte; a word with any other byte cannot be in it.
        return contains_ascii_folded(name, w);
    }
    let f = fold_name(name, mode);
    w.is_empty() || f.windows(w.len()).any(|x| x == w)
}

/// The characters that case folding turns into an ASCII letter, with that letter: a name that
/// holds one can match an ASCII query that its bytes do not contain.
pub(crate) const TO_ASCII: [(char, u8); 2] = [('\u{17F}', b's'), ('\u{212A}', b'k')];

/// Dictionary order: by folded bytes, ties broken by exact bytes.
pub fn cmp_folded(a: &[u8], b: &[u8]) -> Ordering {
    // Eight bytes at a time while both have them: folded and read big-endian, two words
    // order as their bytes do. The rest byte by byte.
    let mut i = 0;
    while i + 8 <= a.len() && i + 8 <= b.len() {
        let x = fold_word(u64::from_be_bytes(a[i..i + 8].try_into().expect("8 bytes")));
        let y = fold_word(u64::from_be_bytes(b[i..i + 8].try_into().expect("8 bytes")));
        if x != y {
            return x.cmp(&y);
        }
        i += 8;
    }
    a[i..]
        .iter()
        .map(|&x| fold_byte(x))
        .cmp(b[i..].iter().map(|&x| fold_byte(x)))
        .then_with(|| a.cmp(b))
}

/// How many leading bytes `a` and `b` share once folded (`fold_byte`).
pub fn folded_lcp(a: &[u8], b: &[u8]) -> usize {
    let mut i = 0;
    while i + 8 <= a.len() && i + 8 <= b.len() {
        let x = fold_word(u64::from_be_bytes(a[i..i + 8].try_into().expect("8 bytes")));
        let y = fold_word(u64::from_be_bytes(b[i..i + 8].try_into().expect("8 bytes")));
        if x != y {
            return i + ((x ^ y).leading_zeros() / 8) as usize;
        }
        i += 8;
    }
    i + a[i..]
        .iter()
        .zip(&b[i..])
        .take_while(|(&x, &y)| fold_byte(x) == fold_byte(y))
        .count()
}

/// `cmp_folded(a, b)` for names known to share their first `h` folded bytes, which it does
/// not read again, and the folded bytes they share (`folded_lcp`). Panics if either name is
/// shorter than `h`.
pub fn cmp_folded_from(a: &[u8], b: &[u8], h: usize) -> (Ordering, usize) {
    let l = h + folded_lcp(&a[h..], &b[h..]);
    let order = match (a.get(l), b.get(l)) {
        (Some(&x), Some(&y)) => fold_byte(x).cmp(&fold_byte(y)),
        // One ended where they still agree: the shorter first, and equal folds by their
        // exact bytes, as `cmp_folded` breaks the tie.
        _ => a.len().cmp(&b.len()).then_with(|| a.cmp(b)),
    };
    (order, l)
}

/// Whether `c` is an explicit direction control: ARABIC LETTER MARK, the left-to-right and
/// right-to-left marks, the embeddings and overrides and the isolates. They draw nothing.
pub fn is_direction_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// `name` without its direction controls. A name copied from a right-to-left chat or page
/// often carries one ("\u{200f}מסמכים"), and the person typing the name cannot see it to type
/// it, so a whole-name match (`in:מסמכים`) looks past them. A word in a name is found with
/// or without them already: it is only in the name.
pub fn without_direction_controls(name: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    match std::str::from_utf8(name) {
        Ok(s) if s.contains(is_direction_control) => {
            std::borrow::Cow::Owned(s.replace(is_direction_control, "").into_bytes())
        }
        _ => std::borrow::Cow::Borrowed(name),
    }
}

/// The plain statement of `cmp_folded`, one byte at a time.
#[cfg(test)]
fn cmp_folded_plain(a: &[u8], b: &[u8]) -> Ordering {
    a.iter()
        .map(|&x| fold_byte(x))
        .cmp(b.iter().map(|&x| fold_byte(x)))
        .then_with(|| a.cmp(b))
}

/// `fold_byte` on each of the eight bytes of `w`. For a byte below 0x80 the low seven bits
/// plus 0x3F reach 0x80 exactly when the byte is at least `A`, and plus 0x25 exactly when it
/// is past `Z`; neither sum carries into the next byte. An uppercase byte gets 0x20 added,
/// which is the top bit of its flag moved down two places.
#[inline]
fn fold_word(w: u64) -> u64 {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let low = w & !HIGH;
    let from_a = (low + 0x3F * ONES) & HIGH;
    let past_z = (low + 0x25 * ONES) & HIGH;
    let upper = from_a & !past_z & !w;
    w | upper >> 2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cmp_folded_from` orders as `cmp_folded` from any shared prefix, and both helpers give
    /// the plain folded common prefix.
    #[test]
    fn compare_from_a_shared_prefix_is_cmp_folded() {
        let names: Vec<&[u8]> = vec![
            b"",
            b"a",
            b"A",
            b"ab",
            b"aB",
            b"abcdefgh",
            b"ABCDEFGH",
            b"abcdefghi",
            b"abcdefgH1",
            b"abcdefghijklmnopq",
            b"ABCDEFGHIJKLMNOPq",
            b"ABCDEFGHIJKLMNOP",
            b"[",
            b"_",
            b"@",
            b"\xC3\xA9",
            b"\xC3\x89",
            b"\xFF",
            b"IMG_20240101_0001.JPG",
            b"img_20240101_0001.jpg",
        ];
        for a in &names {
            for b in &names {
                let plain = a
                    .iter()
                    .zip(b.iter())
                    .take_while(|(x, y)| fold_byte(**x) == fold_byte(**y))
                    .count();
                assert_eq!(folded_lcp(a, b), plain, "{a:?} {b:?}");
                for h in 0..=plain {
                    assert_eq!(
                        cmp_folded_from(a, b, h),
                        (cmp_folded(a, b), plain),
                        "{a:?} {b:?} {h}"
                    );
                }
            }
        }
    }

    #[test]
    fn to_ascii_lists_every_character_that_folds_into_ascii() {
        let from_table: Vec<(char, u8)> = CASE
            .iter()
            .filter(|&&(k, v)| k >= 0x80 && v < 0x80)
            .map(|&(k, v)| (char::from_u32(k).unwrap(), v as u8))
            .collect();
        assert_eq!(from_table, TO_ASCII.to_vec());
        assert!(CASE.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(BARE.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn folds_the_unicode_way() {
        let f = |s: &str, m| String::from_utf8(fold_name(s.as_bytes(), m)).unwrap();
        assert_eq!(f("École", Fold::Case), "école");
        assert_eq!(f("ÉCOLE", Fold::Bare), "ecole");
        assert_eq!(f("e\u{301}cole", Fold::Bare), "ecole");
        assert_eq!(f("e\u{301}cole", Fold::Case), "e\u{301}cole");
        assert_eq!(f("ΣΊΣΥΦΟΣ", Fold::Case), "σίσυφοσ");
        assert_eq!(f("Привет", Fold::Case), "привет");
        assert_eq!(f("\u{212A}elvin", Fold::Case), "kelvin");
        assert_eq!(f("Łódź", Fold::Bare), "lodz");
        assert_eq!(f("Straße", Fold::Bare), "straße");
        assert_eq!(f("日本語", Fold::Bare), "日本語");
        assert_eq!(fold_name(b"a\xFFB\xC3", Fold::Case), b"a\xFFb\xC3");
    }

    #[test]
    fn every_character_folds_to_a_fixed_point() {
        for c in (0..=0x10FFFFu32).filter_map(char::from_u32) {
            for m in [Fold::Case, Fold::Bare] {
                if let Some(f) = fold_char(c, m) {
                    assert_eq!(fold_char(f, m), Some(f), "{c:?} {m:?}");
                    if c.is_ascii() {
                        assert_eq!(f as u32, fold_byte(c as u8) as u32);
                    } else if m == Fold::Case && f.is_ascii() {
                        assert!(TO_ASCII.iter().any(|t| t.0 == c), "{c:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn fold_byte_folds_only_ascii_uppercase() {
        assert_eq!(fold_byte(b'A'), b'a');
        assert_eq!(fold_byte(b'Z'), b'z');
        assert_eq!(fold_byte(b'a'), b'a');
        assert_eq!(fold_byte(b'@'), b'@');
        assert_eq!(fold_byte(b'['), b'[');
        assert_eq!(fold_byte(b'5'), b'5');
        assert_eq!(fold_byte(0xC3), 0xC3);
        assert_eq!(fold_byte(0), 0);
    }

    #[test]
    fn cmp_folded_ignores_case_first() {
        // exact bytes would put 'B' (0x42) before 'a' (0x61); folded order does not
        assert_eq!(cmp_folded(b"a", b"B"), Ordering::Less);
        assert_eq!(cmp_folded(b"apple", b"Banana"), Ordering::Less);
    }

    #[test]
    fn cmp_folded_breaks_ties_by_exact_bytes() {
        assert_eq!(cmp_folded(b"README", b"readme"), Ordering::Less);
        assert_eq!(cmp_folded(b"readme", b"README"), Ordering::Greater);
        assert_eq!(cmp_folded(b"readme", b"readme"), Ordering::Equal);
    }

    #[test]
    fn fold_word_folds_each_byte() {
        for b in 0..=255u8 {
            for at in 0..8 {
                let w =
                    u64::from_be_bytes([b'Q'; 8]) & !(0xFF << (8 * at)) | (b as u64) << (8 * at);
                let want = u64::from_be_bytes(w.to_be_bytes().map(fold_byte));
                assert_eq!(fold_word(w), want, "byte {b:#x} at {at}");
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(testkit::config(2048))]
        #[test]
        fn cmp_folded_agrees_with_the_plain_order(
            a in proptest::collection::vec(proptest::sample::select(&b"aAzZ@[`{0\xC3\xFF"[..]), 0..20),
            b in proptest::collection::vec(proptest::sample::select(&b"aAzZ@[`{0\xC3\xFF"[..]), 0..20),
        ) {
            proptest::prop_assert_eq!(cmp_folded(&a, &b), cmp_folded_plain(&a, &b));
            let shared: Vec<u8> = a.iter().chain(&b).copied().collect();
            let other: Vec<u8> = a.iter().chain(&a).copied().collect();
            proptest::prop_assert_eq!(
                cmp_folded(&shared, &other),
                cmp_folded_plain(&shared, &other)
            );
        }
    }

    #[test]
    fn cmp_folded_orders_prefix_first() {
        assert_eq!(cmp_folded(b"ab", b"abc"), Ordering::Less);
    }
}

/// Bounded proofs, run with `cargo kani -p index-names` (the deep tier).
#[cfg(kani)]
mod proofs {
    use super::*;

    /// The word fold folds every byte of every word, whatever its neighbours.
    #[kani::proof]
    fn fold_word_is_fold_byte_on_each_byte() {
        let w: u64 = kani::any();
        assert_eq!(
            fold_word(w),
            u64::from_be_bytes(w.to_be_bytes().map(fold_byte))
        );
    }

    /// Unicode folding keeps the ASCII fast path's meaning: an ASCII character folds exactly as
    /// `fold_byte` folds its byte, in both modes. So an ASCII name's fold is its ASCII fold, and
    /// such a name never needs the side dictionary.
    #[kani::proof]
    fn ascii_characters_fold_as_fold_byte() {
        let b: u8 = kani::any();
        kani::assume(b < 0x80);
        assert_eq!(fold_char(b as char, Fold::Case), Some(fold_byte(b) as char));
        assert_eq!(fold_char(b as char, Fold::Bare), Some(fold_byte(b) as char));
    }
}
