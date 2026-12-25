//! Similar names: the words of a query found in a name as a subsequence (their letters in
//! order, gaps allowed) where they are not found as substrings. `rprt` is similar to
//! `report.txt`, `cnfg` to `Config.toml`.
//!
//! This is a second tier below the exact list, never a change to it: a name is similar only
//! when the exact query does not match it (some word is not a substring of the name), so the
//! two never share a name. Words shorter than `MIN_CHARS` characters must still be substrings,
//! since a one- or two-letter subsequence matches nearly everything.
//!
//! Folding is the exact match's: the words and the name are folded with `fold_char` under the
//! query's `Fold`, so case is ignored, and accents too with `Fold::Bare`. Whether a word is a
//! substring is decided by the very test the core's `also` words use (`contains_folded`, or
//! ASCII folding for a word that is not UTF-8).
//!
//! The score is fzf's model, written here from its published description: 16 per matched character; a gap costs 3 to open and 1 per further character;
//! a match at a word start (after a separator, or at the start of the name) earns 8, a camel
//! hump or a letter-to-digit step 7, and a run of consecutive matches keeps the bonus of its
//! first character, at least 4; the first character's bonus counts twice. A match that starts
//! the name earns 8 more, so prefixes come first. Higher is better.
//!
//! Close matches (`Pattern::close`) go one step further: a word that is neither a substring
//! nor a subsequence may still match with typos, a few edits from some part of the name
//! (approximate substring, Sellers' semi-global form). The budget grows with the word:
//! `typo_budget` allows none below `MIN_TYPO_CHARS` characters, 1 up to 8, and 2 from 9.
//! An edit is a character inserted, deleted or replaced, or two neighbours swapped (optimal
//! string alignment), counted on folded characters, so a Hebrew letter or an accented one is
//! one character. The distance is computed bit-parallel, one machine word per word of the
//! query (Myers 1999, with Hyyrö's transposition term, 2003). A typo word scores
//! `MATCH * (chars - 2 * edits)` and the edits are reported, so callers rank typo matches
//! below the others.
//!
//! `Pattern::typo_pieces` gives, for each word with a budget, pieces of which every name
//! within the budget holds at least one: the word cut into `edits + 1` pieces, and for each
//! cut the piece before it with its last character swapped for the next piece's first. An
//! edit inside a piece spoils that piece; a swap across a cut spoils the piece after it, and
//! leaves the swapped form of the piece before it whole unless another edit touches that
//! piece. So `edits` edits spoil at most `edits` pieces in both forms, and one piece is in the
//! name as written or swapped. Callers find the names holding a piece with the index's own
//! scan and test only those (`close`'s `typo_ok`).

use crate::fold::{contains_ascii_folded, contains_folded, fold_byte, fold_char, Fold};

/// The fewest characters a word needs to be matched as a subsequence.
pub const MIN_CHARS: usize = 3;
/// Words longer than this are matched as substrings only: the alignment is quadratic.
pub const MAX_CHARS: usize = 64;
/// The fewest characters a word needs to match with a typo.
pub const MIN_TYPO_CHARS: usize = 5;

/// How many edits a word of `chars` folded characters may be from a name and still match.
pub fn typo_budget(chars: usize) -> u32 {
    match chars {
        0..MIN_TYPO_CHARS => 0,
        MIN_TYPO_CHARS..=8 => 1,
        _ => 2,
    }
}

/// Names longer than this many bytes are not scored (no real file name is).
const MAX_NAME: usize = 4096;

const MATCH: i32 = 16;
const GAP_START: i32 = -3;
const GAP_EXTEND: i32 = -1;
const BOUNDARY: i32 = 8;
const CAMEL: i32 = 7;
const CONSECUTIVE: i32 = 4;
const FIRST_MULT: i32 = 2;
const PREFIX: i32 = 8;
const NONE: i32 = i32::MIN / 4;

/// One folded word of a query.
#[derive(Clone, Debug)]
struct Word {
    /// Folded bytes, as the substring test takes them.
    folded: Vec<u8>,
    /// The folded characters; empty for a word that is not UTF-8.
    chars: Vec<u32>,
    /// Whether the word is not UTF-8: compared with ASCII folding, as the core does.
    plain: bool,
    /// Whether it may match as a subsequence.
    fuzzy: bool,
    /// How many edits it may be from a name (`typo_budget`; 0 for a word that is not fuzzy).
    typos: u32,
    /// Its characters as match masks, for the edit distance; `None` without a budget.
    peq: Option<Box<Peq>>,
}

/// A word's characters as bit masks: bit `i` of a character's mask is set when the word's
/// character `i` is that character. At most 64 characters (`MAX_CHARS`).
#[derive(Clone, Debug)]
struct Peq {
    ascii: [u64; 128],
    other: Vec<(u32, u64)>,
    len: u32,
}

impl Peq {
    fn new(w: &[u32]) -> Peq {
        let mut p = Peq {
            ascii: [0; 128],
            other: Vec::new(),
            len: w.len() as u32,
        };
        for (i, &c) in w.iter().enumerate() {
            let bit = 1u64 << i;
            if c < 128 {
                p.ascii[c as usize] |= bit;
            } else if let Some(e) = p.other.iter_mut().find(|e| e.0 == c) {
                e.1 |= bit;
            } else {
                p.other.push((c, bit));
            }
        }
        p
    }

    #[inline]
    fn mask(&self, c: u32) -> u64 {
        if c < 128 {
            self.ascii[c as usize]
        } else {
            self.other.iter().find(|e| e.0 == c).map_or(0, |e| e.1)
        }
    }

    /// The fewest edits between the word and any part of `text`, when at most `k`: optimal
    /// string alignment distance, bit-parallel (Hyyrö 2003, semi-global).
    fn distance(&self, text: impl Iterator<Item = u32>, k: u32) -> Option<u32> {
        let m = self.len;
        let all = if m == 64 { !0u64 } else { (1u64 << m) - 1 };
        let top = 1u64 << (m - 1);
        let (mut vp, mut vn, mut d0, mut pm_prev) = (all, 0u64, 0u64, 0u64);
        let mut score = m;
        let mut best = m;
        for c in text {
            let pm = self.mask(c);
            let tr = ((!d0 & pm) << 1) & pm_prev;
            d0 = ((((pm & vp).wrapping_add(vp)) ^ vp) | pm | vn | tr) & all;
            let hp = vn | !(d0 | vp);
            let hn = d0 & vp;
            if hp & top != 0 {
                score += 1;
            } else if hn & top != 0 {
                score -= 1;
            }
            // Row 0 is all zeros: a match may start anywhere, so no carry in from above.
            let x = (hp << 1) & all;
            vn = x & d0;
            vp = ((hn << 1) | !(x | d0)) & all;
            pm_prev = pm;
            best = best.min(score);
        }
        (best <= k).then_some(best)
    }
}

/// How a name matches a pattern loosely (`Pattern::close`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Close {
    /// How well the words match; higher is better.
    pub score: i32,
    /// Edits spent on words that matched only with typos.
    pub typos: u32,
    /// Whether every word is a substring: the exact query matches the name.
    pub exact: bool,
}

/// The name words of a query, folded, ready to test names for similarity.
#[derive(Clone, Debug)]
pub struct Pattern {
    words: Vec<Word>,
    fold: Fold,
}

/// Buffers reused from name to name.
#[derive(Default)]
pub struct Scratch {
    folded: Vec<u8>,
    hay: Vec<u32>,
    bonus: Vec<i32>,
    from: Vec<(usize, usize)>,
    rows: Vec<Vec<Cell>>,
}

impl Pattern {
    /// The pattern of these words (as typed, not folded), compared as `fold` says. Empty words
    /// are dropped.
    pub fn new(words: &[&[u8]], fold: Fold) -> Pattern {
        let words = words
            .iter()
            .filter_map(|w| {
                let plain = std::str::from_utf8(w).is_err();
                let folded: Vec<u8> = if plain {
                    w.iter().map(|&b| fold_byte(b)).collect()
                } else {
                    crate::fold::fold_name(w, fold)
                };
                if folded.is_empty() {
                    return None;
                }
                let chars: Vec<u32> = if plain {
                    Vec::new()
                } else {
                    std::str::from_utf8(&folded)
                        .expect("a folded word is UTF-8")
                        .chars()
                        .map(|c| c as u32)
                        .collect()
                };
                let fuzzy = !plain && (MIN_CHARS..=MAX_CHARS).contains(&chars.len());
                let typos = if fuzzy { typo_budget(chars.len()) } else { 0 };
                let peq = (typos > 0).then(|| Box::new(Peq::new(&chars)));
                Some(Word {
                    folded,
                    chars,
                    plain,
                    fuzzy,
                    typos,
                    peq,
                })
            })
            .collect();
        Pattern { words, fold }
    }

    /// Whether any name can be similar: some word is long enough to match as a subsequence.
    pub fn any(&self) -> bool {
        self.words.iter().any(|w| w.fuzzy)
    }

    /// Whether `name` is similar: every word is in it as a substring or (for a word of
    /// `MIN_CHARS` or more) as a subsequence, and some word is not a substring. Never for a
    /// name the exact words match.
    pub fn is_similar(&self, name: &[u8], s: &mut Scratch) -> bool {
        self.close(name, s, &|_| false).is_some_and(|c| !c.exact)
    }

    /// How the pattern folds names.
    pub fn fold(&self) -> Fold {
        self.fold
    }

    /// Whether some word may match with typos.
    pub fn typos(&self) -> bool {
        self.words.iter().any(|w| w.typos > 0)
    }

    /// How many words the pattern has (empty words dropped).
    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// For each word that may match with typos, its index and the pieces of which every name
    /// within its budget holds one (see the module), folded.
    pub fn typo_pieces(&self) -> Vec<(usize, Vec<Vec<u8>>)> {
        let text = |cs: &[u32]| -> Vec<u8> {
            cs.iter()
                .map(|&c| char::from_u32(c).expect("a folded word's characters"))
                .collect::<String>()
                .into_bytes()
        };
        let mut out = Vec::new();
        for (i, w) in self.words.iter().enumerate() {
            if w.typos == 0 {
                continue;
            }
            let k = w.typos as usize;
            let n = w.chars.len();
            let cut = |p: usize| p * n / (k + 1);
            let mut pieces = Vec::with_capacity(2 * k + 1);
            for p in 0..=k {
                pieces.push(text(&w.chars[cut(p)..cut(p + 1)]));
                if p < k {
                    // Swapped across the cut: the last character for the next piece's first.
                    let mut swapped = w.chars[cut(p)..cut(p + 1)].to_vec();
                    *swapped.last_mut().expect("a piece is not empty") = w.chars[cut(p + 1)];
                    pieces.push(text(&swapped));
                }
            }
            pieces.sort();
            pieces.dedup();
            out.push((i, pieces));
        }
        out
    }

    /// How `name` matches when every word is in it as a substring, as a subsequence (a word
    /// of `MIN_CHARS` or more), or within its typo budget (`typo_budget`). `None` when some
    /// word is in it none of these ways. `typo_ok(i)` says whether word `i` may be tested for
    /// typos: a cheap filter that must hold for every name within the budget
    /// (`typo_pieces`); `|_| true` tests them all.
    pub fn close(
        &self,
        name: &[u8],
        s: &mut Scratch,
        typo_ok: &dyn Fn(usize) -> bool,
    ) -> Option<Close> {
        if self.words.len() > 16 || name.len() > MAX_NAME {
            return None;
        }
        let ascii = name.is_ascii();
        if !ascii {
            s.folded.clear();
            crate::fold::fold_into(name, self.fold, &mut s.folded);
        }
        // Cheap rejects first, as most names fail: a word that is not a subsequence must be
        // a typo candidate, and an ASCII name must lack no more of its letters than its budget
        // (each edit supplies at most one missing letter).
        let mut seq = [false; 16];
        let mut present: Option<[u64; 2]> = None;
        for (i, w) in self.words.iter().enumerate() {
            if w.plain {
                continue;
            }
            seq[i] = if ascii {
                subsequence_ascii(name, &w.chars)
            } else {
                subsequence_utf8(&s.folded, &w.chars)
            };
            if seq[i] {
                continue;
            }
            if w.typos == 0 || !typo_ok(i) {
                return None;
            }
            if ascii {
                let p = present.get_or_insert_with(|| {
                    let mut m = [0u64; 2];
                    for &b in name {
                        let f = fold_byte(b);
                        m[f as usize / 64] |= 1 << (f % 64);
                    }
                    m
                });
                let missing = w
                    .chars
                    .iter()
                    .filter(|&&c| c >= 128 || p[c as usize / 64] >> (c % 64) & 1 == 0)
                    .count();
                if missing as u32 > w.typos {
                    return None;
                }
            }
        }
        let mut hay = false;
        let mut c = Close {
            score: 0,
            typos: 0,
            exact: true,
        };
        for (i, w) in self.words.iter().enumerate() {
            let sub = if w.plain {
                contains_ascii_folded(name, &w.folded)
            } else if ascii {
                contains_folded(name, &w.folded, self.fold)
            } else {
                s.folded
                    .windows(w.folded.len())
                    .any(|x| x == w.folded.as_slice())
            };
            if w.plain {
                if !sub {
                    return None;
                }
                continue;
            }
            if !sub {
                c.exact = false;
                if !w.fuzzy {
                    return None;
                }
            }
            if sub || seq[i] {
                if w.chars.len() > MAX_CHARS {
                    // Too long to align: a substring, unscored.
                    continue;
                }
                c.score += if ascii {
                    align_ascii(&w.chars, name, s)?
                } else {
                    if !hay {
                        hay_of(name, self.fold, s, false);
                        hay = true;
                    }
                    align(&w.chars, s, false)?.0
                };
                continue;
            }
            let peq = w.peq.as_ref().filter(|_| typo_ok(i))?;
            let d = if ascii {
                peq.distance(name.iter().map(|&b| fold_byte(b) as u32), w.typos)
            } else {
                if !hay {
                    hay_of(name, self.fold, s, false);
                    hay = true;
                }
                peq.distance(s.hay.iter().copied(), w.typos)
            }?;
            c.typos += d;
            c.score += MATCH * (w.chars.len() as i32 - 2 * d as i32);
        }
        Some(c)
    }

    /// Where the words match in `name`, for showing: byte ranges of `name`, sorted and merged.
    /// Each word is placed at its best alignment; words not found are left out.
    pub fn positions(&self, name: &[u8]) -> Vec<(usize, usize)> {
        let mut s = Scratch::default();
        if name.len() > MAX_NAME {
            return Vec::new();
        }
        hay_of(name, self.fold, &mut s, true);
        let mut out: Vec<(usize, usize)> = Vec::new();
        for w in &self.words {
            if w.plain || w.chars.len() > MAX_CHARS {
                continue;
            }
            if let Some((_, at)) = align(&w.chars, &mut s, true) {
                out.extend(at.into_iter().map(|j| s.from[j]));
            }
        }
        out.sort();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (a, b) in out {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        merged
    }
}

/// Whether `w` is a subsequence of the ASCII name `name`, folded byte by byte.
#[inline]
fn subsequence_ascii(name: &[u8], w: &[u32]) -> bool {
    let mut it = name.iter();
    w.iter()
        .all(|&c| c < 0x80 && it.any(|&b| fold_byte(b) as u32 == c))
}

/// Whether `w` is a subsequence of the characters of `folded` (a folded name; bytes that are
/// not UTF-8 match nothing).
fn subsequence_utf8(folded: &[u8], w: &[u32]) -> bool {
    let mut k = 0;
    for chunk in folded.utf8_chunks() {
        for c in chunk.valid().chars() {
            if k < w.len() && c as u32 == w[k] {
                k += 1;
            }
        }
    }
    k == w.len()
}

/// What a character is, for word-start bonuses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Lower,
    Upper,
    Digit,
    /// A letter without case, or any other word character.
    Letter,
    /// A separator: space, punctuation, a byte that is not UTF-8.
    Delim,
}

fn class(c: char) -> Class {
    if c.is_lowercase() {
        Class::Lower
    } else if c.is_uppercase() {
        Class::Upper
    } else if c.is_numeric() {
        Class::Digit
    } else if c.is_alphabetic() {
        Class::Letter
    } else {
        Class::Delim
    }
}

/// `class` of an ASCII byte, without the Unicode tables.
#[inline]
fn ascii_class(b: u8) -> Class {
    match b {
        b'a'..=b'z' => Class::Lower,
        b'A'..=b'Z' => Class::Upper,
        b'0'..=b'9' => Class::Digit,
        _ => Class::Delim,
    }
}

/// The bonus for matching a character of class `cur` after one of class `prev`.
fn bonus(prev: Class, cur: Class) -> i32 {
    match (prev, cur) {
        (_, Class::Delim) => BOUNDARY,
        (Class::Delim, _) => BOUNDARY,
        (Class::Lower, Class::Upper) => CAMEL,
        (Class::Lower | Class::Upper | Class::Letter, Class::Digit) => CAMEL,
        _ => 0,
    }
}

/// Fill `s.hay` with the folded characters of `name` and `s.bonus` with each one's bonus;
/// with `from`, also `s.from` with the byte range of `name` each came from. A byte that is not
/// UTF-8 becomes a value no character has.
fn hay_of(name: &[u8], fold: Fold, s: &mut Scratch, from: bool) {
    s.hay.clear();
    s.bonus.clear();
    s.from.clear();
    let mut prev = Class::Delim;
    if name.is_ascii() {
        // Byte by byte, without the Unicode tables: the same classes and folds.
        for (at, &b) in name.iter().enumerate() {
            let cur = ascii_class(b);
            s.hay.push(fold_byte(b) as u32);
            s.bonus.push(bonus(prev, cur));
            if from {
                s.from.push((at, at + 1));
            }
            prev = cur;
        }
        return;
    }
    let mut at = 0;
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            let cur = class(c);
            let n = c.len_utf8();
            if let Some(f) = fold_char(c, fold) {
                s.hay.push(f as u32);
                s.bonus.push(bonus(prev, cur));
                if from {
                    s.from.push((at, at + n));
                }
                prev = cur;
            }
            at += n;
        }
        for &b in chunk.invalid() {
            s.hay.push(0x11_0000 + b as u32);
            s.bonus.push(BOUNDARY);
            if from {
                s.from.push((at, at + 1));
            }
            prev = Class::Delim;
            at += 1;
        }
    }
}

/// One matched character of a partial alignment: where it is, the best score of the word's
/// characters up to it with it matched there, the bonus its run of consecutive matches
/// carries, and whether that best came from the character just before (no gap).
#[derive(Clone, Copy, Debug)]
struct Cell {
    j: u32,
    /// The bonus of matching there.
    b: i32,
    h: i32,
    run: i32,
    diag: bool,
}

/// The best alignment of `w` in `s.hay`: its score, and with `positions` the index of the
/// character each of `w`'s matched (else empty). `None` when `w` is not a subsequence.
///
/// A Smith-Waterman pass with affine gaps, kept sparse: only the places where the word's
/// character occurs are cells, so a long name with few of the word's letters costs little.
/// With a gap of `L >= 1` characters before `j`, coming from `k = j - L - 1`, the penalty is
/// `GAP_START + (L - 1) * GAP_EXTEND`, so the best gapped source of `j` is the greatest
/// `h[k] - GAP_EXTEND * k` over `k <= j - 2`: a running maximum along the previous row.
fn align(w: &[u32], s: &mut Scratch, positions: bool) -> Option<(i32, Vec<usize>)> {
    let (n, m) = (w.len(), s.hay.len());
    if n == 0 || n > m {
        return None;
    }
    let rows = rows_for(&mut s.rows, n);
    // The places of each character of the word, as cells still to score; a character can
    // only sit where there is room for those before and after it.
    for (j, &c) in s.hay.iter().enumerate() {
        for (i, &x) in w.iter().enumerate() {
            if x == c && j >= i && m - j >= n - i {
                rows[i].push(cell(j, s.bonus[j]));
            }
        }
    }
    score(rows, positions)
}

/// As `align`, for an ASCII name read straight from its bytes (no `hay_of`): what a name scan
/// takes for most names, skipping every byte that is none of the word's.
fn align_ascii(w: &[u32], name: &[u8], s: &mut Scratch) -> Option<i32> {
    let (n, m) = (w.len(), name.len());
    if n == 0 || n > m {
        return None;
    }
    let mut mask = [0u64; 2];
    for &c in w {
        if c >= 0x80 {
            return None;
        }
        mask[c as usize / 64] |= 1 << (c % 64);
    }
    let rows = rows_for(&mut s.rows, n);
    let mut prev = Class::Delim;
    for (j, &b) in name.iter().enumerate() {
        let cur = ascii_class(b);
        let f = fold_byte(b);
        if mask[f as usize / 64] >> (f % 64) & 1 != 0 {
            let bonus = bonus(prev, cur);
            for (i, &x) in w.iter().enumerate() {
                if x == f as u32 && j >= i && m - j >= n - i {
                    rows[i].push(cell(j, bonus));
                }
            }
        }
        prev = cur;
    }
    score(rows, false).map(|r| r.0)
}

/// The first `n` of `rows`, emptied.
fn rows_for(rows: &mut Vec<Vec<Cell>>, n: usize) -> &mut [Vec<Cell>] {
    if rows.len() < n {
        rows.resize_with(n, Vec::new);
    }
    let rows = &mut rows[..n];
    for r in rows.iter_mut() {
        r.clear();
    }
    rows
}

fn cell(j: usize, b: i32) -> Cell {
    Cell {
        j: j as u32,
        b,
        h: NONE,
        run: 0,
        diag: false,
    }
}

/// Score the cells `rows` holds, one row per character of the word; see `align`.
fn score(rows: &mut [Vec<Cell>], positions: bool) -> Option<(i32, Vec<usize>)> {
    let n = rows.len();
    for cell in rows[0].iter_mut() {
        let j = cell.j as usize;
        cell.h = MATCH + cell.b * FIRST_MULT + if j == 0 { PREFIX } else { 0 };
        cell.run = cell.b;
    }
    for i in 1..n {
        let (before, after) = rows.split_at_mut(i);
        let prev = &before[i - 1];
        let mut k = 0;
        let mut best_src = NONE;
        for cell in after[0].iter_mut() {
            let j = cell.j as usize;
            // Take in every source at least two places back.
            while k < prev.len() && (prev[k].j as usize) + 2 <= j {
                if prev[k].h > NONE / 2 {
                    best_src = best_src.max(prev[k].h - GAP_EXTEND * prev[k].j as i32);
                }
                k += 1;
            }
            let b = cell.b;
            let mut best = NONE;
            let mut run = b;
            let mut diag = false;
            if best_src > NONE / 2 {
                best = best_src + GAP_START + GAP_EXTEND * (j as i32 - 2) + MATCH + b;
            }
            if let Some(p) = prev
                .get(k)
                .filter(|p| p.j as usize + 1 == j && p.h > NONE / 2)
            {
                let r = if b >= BOUNDARY { b.max(p.run) } else { p.run };
                let d = p.h + MATCH + r.max(CONSECUTIVE).max(b);
                if d >= best {
                    best = d;
                    run = r;
                    diag = true;
                }
            }
            cell.h = best;
            cell.run = run;
            cell.diag = diag;
        }
    }
    // The best end, the first of equals.
    let last = &rows[n - 1];
    let (mut at_cell, best) =
        last.iter().enumerate().fold(
            (0, NONE),
            |acc, (x, c)| if c.h > acc.1 { (x, c.h) } else { acc },
        );
    if best <= NONE / 2 {
        return None;
    }
    if !positions {
        return Some((best, Vec::new()));
    }
    let mut at = vec![0; n];
    for i in (0..n).rev() {
        let cell = rows[i][at_cell];
        let j = cell.j as usize;
        at[i] = j;
        if i == 0 {
            break;
        }
        let prev = &rows[i - 1];
        at_cell = if cell.diag {
            prev.iter()
                .position(|p| p.j as usize + 1 == j)
                .expect("a diagonal source")
        } else {
            let want = cell.h - MATCH - cell.b;
            prev.iter()
                .rposition(|p| {
                    p.j as usize + 2 <= j
                        && p.h > NONE / 2
                        && p.h + GAP_START + (j - 2 - p.j as usize) as i32 * GAP_EXTEND == want
                })
                .expect("a gapped match has a source")
        };
    }
    Some((best, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(words: &[&str], name: &str) -> Option<i32> {
        let w: Vec<&[u8]> = words.iter().map(|w| w.as_bytes()).collect();
        Pattern::new(&w, Fold::Bare)
            .close(name.as_bytes(), &mut Scratch::default(), &|_| false)
            .filter(|c| !c.exact)
            .map(|c| c.score)
    }

    fn at(word: &str, name: &str) -> Vec<(usize, usize)> {
        Pattern::new(&[word.as_bytes()], Fold::Bare).positions(name.as_bytes())
    }

    #[test]
    fn subsequences_are_similar_and_substrings_are_not() {
        assert!(score(&["rprt"], "report.txt").is_some());
        assert!(score(&["cnfg"], "Config.toml").is_some());
        assert_eq!(score(&["port"], "report.txt"), None, "a substring is exact");
        assert_eq!(score(&["rpz"], "report.txt"), None, "not there");
        assert_eq!(score(&["tpr"], "report.txt"), None, "order counts");
    }

    #[test]
    fn short_words_skip_the_tier() {
        assert_eq!(score(&["rp"], "report.txt"), None);
        assert!(!Pattern::new(&[b"rp", b"tx"], Fold::Bare).any());
        // A short word must still be a substring beside a long similar one.
        assert!(score(&["re", "rprt"], "report.txt").is_some());
        assert_eq!(score(&["rx", "rprt"], "report.txt"), None);
    }

    #[test]
    fn every_word_must_match_and_one_must_be_fuzzy() {
        assert!(score(&["report", "txt"], "report.txt").is_none());
        assert!(score(&["rprt", "txt"], "report.txt").is_some());
        assert!(score(&["rprt", "zzz"], "report.txt").is_none());
    }

    #[test]
    fn folding_ignores_case_and_accents() {
        assert!(score(&["RSM"], "résumé.pdf").is_some());
        let w: [&[u8]; 1] = [b"rsm"];
        let case = Pattern::new(&w, Fold::Case);
        assert!(case.is_similar("résumé".as_bytes(), &mut Scratch::default()));
        let w: [&[u8]; 1] = ["rés".as_bytes()];
        // Accents count with `Fold::Case`: "rés" is not in "resume".
        let case = Pattern::new(&w, Fold::Case);
        assert!(!case.is_similar(b"resume", &mut Scratch::default()));
        assert!(Pattern::new(&w, Fold::Bare).is_similar(b"r_esume", &mut Scratch::default()));
    }

    #[test]
    fn word_starts_and_runs_score_higher() {
        // The same letters at word starts beat them in the middle of words.
        let starts = score(&["fbb"], "foo_bar_baz").unwrap();
        let middle = score(&["fbb"], "xfxxbxxbxx").unwrap();
        assert!(starts > middle, "{starts} {middle}");
        // A prefix beats the same letters later on.
        let front = score(&["cnfg"], "cnfXg").unwrap();
        let back = score(&["cnfg"], "xxcnfXg").unwrap();
        assert!(front > back, "{front} {back}");
        // A longer run of consecutive letters beats scattered ones.
        let run = score(&["abcx"], "abc_x").unwrap();
        let scattered = score(&["abcx"], "a_b_c_x").unwrap();
        assert!(run > scattered, "{run} {scattered}");
        // Camel humps count as word starts.
        let camel = score(&["mvc"], "MyViewController").unwrap();
        let flat = score(&["mvc"], "myviewcontroller").unwrap();
        assert!(camel > flat, "{camel} {flat}");
    }

    /// The score ranks close matches, so what each word adds must reach it, on the path for
    /// names that are all ASCII and on the one for the rest.
    #[test]
    fn a_score_is_the_sum_of_its_words() {
        for name in ["report_summary.txt", "répört_sümmäry.txt"] {
            let one = |w| score(&[w], name).unwrap();
            assert!(one("rprt") > 0 && one("smry") > 0);
            assert_eq!(
                score(&["rprt", "smry"], name),
                Some(one("rprt") + one("smry")),
                "{name}"
            );
        }
    }

    #[test]
    fn a_typo_costs_the_score_of_two_characters() {
        for (word, name, typos) in [
            ("reprot", "report.txt", 1),
            ("reprot", "répört.txt", 1),
            ("dictoinray", "dictionary.md", 2),
        ] {
            let c = close(&[word], name).unwrap();
            assert_eq!(c.typos, typos, "{word} {name}");
            let kept = word.len() as i32 - 2 * typos as i32;
            assert_eq!(c.score, MATCH * kept, "{word} {name}");
        }
    }

    #[test]
    fn positions_show_the_best_alignment() {
        assert_eq!(at("rprt", "report"), vec![(0, 1), (2, 3), (4, 6)]);
        // The word-start alignment wins over the first greedy one.
        assert_eq!(at("fb", "foo_fbar"), vec![(4, 6)]);
        // Byte ranges of the name, not of its fold.
        assert_eq!(at("rsm", "résumé"), vec![(0, 1), (3, 4), (5, 6)]);
        assert_eq!(at("zzz", "report"), vec![]);
    }

    #[test]
    fn alignment_agrees_with_a_brute_force_score() {
        // Every placement of the word's characters, scored the same way, has the DP's best.
        fn brute(w: &[u32], s: &Scratch) -> Option<i32> {
            fn go(
                w: &[u32],
                s: &Scratch,
                i: usize,
                from: usize,
                prev: Option<(usize, i32)>,
                acc: i32,
            ) -> Option<i32> {
                if i == w.len() {
                    return Some(acc);
                }
                let mut best: Option<i32> = None;
                for j in from..s.hay.len() {
                    if s.hay[j] != w[i] {
                        continue;
                    }
                    let b = s.bonus[j];
                    let (gain, run) = match prev {
                        None => (MATCH + b * FIRST_MULT + if j == 0 { PREFIX } else { 0 }, b),
                        Some((pj, r)) if pj + 1 == j => {
                            let r = if b >= BOUNDARY { b.max(r) } else { r };
                            (MATCH + r.max(CONSECUTIVE).max(b), r)
                        }
                        Some((pj, _)) => {
                            (MATCH + b + GAP_START + (j - pj - 2) as i32 * GAP_EXTEND, b)
                        }
                    };
                    if let Some(v) = go(w, s, i + 1, j + 1, Some((j, run)), acc + gain) {
                        best = Some(best.map_or(v, |x: i32| x.max(v)));
                    }
                }
                best
            }
            go(w, s, 0, 0, None, 0)
        }
        let mut names: Vec<String> = [
            "report_final.txt",
            "a_b_c_abc",
            "MyFileName2",
            "aaaa_aa",
            "xAxBxCabc",
        ]
        .map(String::from)
        .to_vec();
        let mut words: Vec<String> = ["abc", "aaa", "mfn2", "rpt", "fnl", "aa_a"]
            .map(String::from)
            .to_vec();
        // And random ones over a small alphabet, so letters repeat.
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n) as usize
        };
        for _ in 0..testkit::scaled(60) {
            let len = 1 + next(14);
            names.push((0..len).map(|_| b"abAB_c1."[next(8)] as char).collect());
            let len = 1 + next(4);
            words.push((0..len).map(|_| b"abc_1"[next(5)] as char).collect());
        }
        for name in &names {
            for word in &words {
                let w: Vec<u32> = word.chars().map(|c| c as u32).collect();
                let mut s = Scratch::default();
                hay_of(name.as_bytes(), Fold::Bare, &mut s, true);
                let dp = align(&w, &mut s, false).map(|r| r.0);
                let mut t = Scratch::default();
                assert_eq!(
                    align_ascii(&w, name.as_bytes(), &mut t),
                    dp,
                    "{word} in {name}"
                );
                assert_eq!(dp, brute(&w, &s), "{word} in {name}");
                let with = align(&w, &mut s, true);
                assert_eq!(with.as_ref().map(|r| r.0), dp);
                if let Some((_, at)) = with {
                    assert!(at.windows(2).all(|p| p[0] < p[1]));
                    assert!(at.iter().zip(&w).all(|(&j, &c)| s.hay[j] == c));
                }
            }
        }
    }

    #[test]
    fn ascii_names_get_the_classes_the_unicode_path_gives() {
        for b in 0..0x80u8 {
            let c = b as char;
            assert!(class(c) == ascii_class(b), "{b}");
        }
    }

    #[test]
    fn bytes_that_are_not_utf8_match_nothing_fuzzy() {
        let w: [&[u8]; 1] = [b"abc"];
        let p = Pattern::new(&w, Fold::Bare);
        assert!(p.is_similar(b"a\xffb\xfec", &mut Scratch::default()));
        let w: [&[u8]; 1] = [b"a\xffc"];
        let p = Pattern::new(&w, Fold::Bare);
        assert!(!p.any());
        assert!(!p.is_similar(b"a\xffxc", &mut Scratch::default()));
    }

    /// The fewest optimal-string-alignment edits between `w` and any substring of `t`: the
    /// plain dynamic program, row 0 all zeros.
    fn osa_substring(w: &[u32], t: &[u32]) -> u32 {
        let (n, m) = (w.len(), t.len());
        let mut d = vec![vec![0u32; m + 1]; n + 1];
        for (i, row) in d.iter_mut().enumerate() {
            row[0] = i as u32;
        }
        for i in 1..=n {
            for j in 1..=m {
                let cost = (w[i - 1] != t[j - 1]) as u32;
                let mut v = (d[i - 1][j] + 1)
                    .min(d[i][j - 1] + 1)
                    .min(d[i - 1][j - 1] + cost);
                if i > 1 && j > 1 && w[i - 1] == t[j - 2] && w[i - 2] == t[j - 1] {
                    v = v.min(d[i - 2][j - 2] + 1);
                }
                d[i][j] = v;
            }
        }
        (0..=m).map(|j| d[n][j]).min().unwrap()
    }

    #[test]
    fn typo_distance_agrees_with_the_plain_dynamic_program() {
        use proptest::prelude::*;
        let alpha = prop::sample::select(vec!['a', 'b', 'c', 'd', 'ש', 'ל']);
        proptest!(testkit::config(2000), |(
            w in prop::collection::vec(alpha.clone(), 1..12),
            t in prop::collection::vec(alpha, 0..24),
        )| {
            let w: Vec<u32> = w.into_iter().map(|c| c as u32).collect();
            let t: Vec<u32> = t.into_iter().map(|c| c as u32).collect();
            let want = osa_substring(&w, &t);
            let peq = Peq::new(&w);
            for k in 0..4 {
                let got = peq.distance(t.iter().copied(), k);
                prop_assert_eq!(got, (want <= k).then_some(want), "k {}", k);
            }
        });
    }

    fn close(words: &[&str], name: &str) -> Option<Close> {
        let w: Vec<&[u8]> = words.iter().map(|w| w.as_bytes()).collect();
        Pattern::new(&w, Fold::Bare).close(name.as_bytes(), &mut Scratch::default(), &|_| true)
    }

    #[test]
    fn typos_match_within_the_budget() {
        assert_eq!(typo_budget(4), 0);
        assert_eq!(typo_budget(5), 1);
        assert_eq!(typo_budget(8), 1);
        assert_eq!(typo_budget(9), 2);
        // One swap, one replaced letter, one missing, one extra.
        for name in [
            "config.toml",
            "Report 2024.pdf",
            "Foldername1",
            "SETTINGS.ini",
        ] {
            assert!(close(&["confgi"], name).is_none() || name.starts_with("config"));
        }
        assert_eq!(close(&["confgi"], "config.toml").map(|c| c.typos), Some(1));
        assert_eq!(
            close(&["fodlername1"], "FolderName1").map(|c| c.typos),
            Some(1)
        );
        assert_eq!(
            close(&["fooldername1"], "FolderName1").map(|c| c.typos),
            Some(1)
        );
        // A subsequence is no typo.
        assert_eq!(
            close(&["foldrname1"], "FolderName1").map(|c| c.typos),
            Some(0)
        );
        assert_eq!(
            close(&["foldxrname1"], "FolderName1").map(|c| c.typos),
            Some(1)
        );
        // Two edits need nine letters.
        assert!(close(&["foldxrnam"], "FolderName1").is_some());
        assert!(close(&["fldxr"], "folder").is_none());
        // Short words get no typos.
        assert!(close(&["rpto"], "report").is_none());
        // A substring or a subsequence is no typo.
        let c = close(&["report"], "report.txt").unwrap();
        assert!(c.exact && c.typos == 0);
        let c = close(&["rprt"], "report.txt").unwrap();
        assert!(!c.exact && c.typos == 0);
        // Typo matches score below clean ones of the same word.
        let clean = close(&["settings"], "settings.ini").unwrap().score;
        let typo = close(&["settigns"], "settings.ini").unwrap().score;
        assert!(typo < clean);
    }

    #[test]
    fn typos_count_folded_characters() {
        // A Hebrew letter is one character, and accents are folded before counting.
        assert_eq!(close(&["שולום"], "שלום עולם").map(|c| c.typos), Some(1));
        assert_eq!(close(&["ecolle"], "École.txt").map(|c| c.typos), Some(1));
        assert_eq!(close(&["דוחותק"], "דוחות 2024").map(|c| c.typos), Some(1));
    }

    #[test]
    fn a_word_with_its_budget_of_edits_is_found_and_some_piece_survives() {
        use proptest::prelude::*;
        let alpha = prop::sample::select(vec!['a', 'b', 'c', 'd', 'e', 'ש']);
        proptest!(testkit::config(2000), |(
            w in prop::collection::vec(alpha.clone(), 5..14),
            edits in prop::collection::vec((0u8..4, any::<prop::sample::Index>(), alpha.clone()), 0..3),
            before in prop::collection::vec(alpha.clone(), 0..4),
            after in prop::collection::vec(alpha, 0..4),
        )| {
            // The word with up to its budget of edits: replace, insert, delete, swap.
            let budget = typo_budget(w.len()) as usize;
            let mut t = w.clone();
            for (kind, at, c) in edits.iter().take(budget) {
                let i = at.index(t.len().max(1));
                match kind {
                    0 if !t.is_empty() => t[i] = *c,
                    1 => t.insert(i.min(t.len()), *c),
                    2 if !t.is_empty() => { t.remove(i); }
                    _ if i + 1 < t.len() => t.swap(i, i + 1),
                    _ => {}
                }
            }
            let word: String = w.iter().collect();
            let name: String = before.iter().chain(&t).chain(&after).collect();
            let pat = Pattern::new(&[word.as_bytes()], Fold::Bare);
            let c = pat.close(name.as_bytes(), &mut Scratch::default(), &|_| true);
            // Edits that overlap (an insertion between a swapped pair) can cost more than
            // one each in optimal string alignment: the reference decides.
            let wc: Vec<u32> = w.iter().map(|&c| c as u32).collect();
            let nc: Vec<u32> = name.chars().map(|c| c as u32).collect();
            let within = osa_substring(&wc, &nc) <= budget as u32;
            prop_assert_eq!(c.is_some(), within, "{} in {}", word, name);
            prop_assume!(within);
            let pieces = pat.typo_pieces();
            for (_, ps) in &pieces {
                prop_assert!(
                    ps.iter().any(|p| name.as_bytes().windows(p.len()).any(|x| x == p)),
                    "{} in {} by {:?}", word, name, ps
                );
            }
        });
    }

    #[test]
    fn some_typo_piece_is_in_every_name_within_the_budget() {
        use proptest::prelude::*;
        let alpha = prop::sample::select(vec!['a', 'b', 'c', 'd', 'e', 'ש']);
        proptest!(testkit::config(2000), |(
            w in prop::collection::vec(alpha.clone(), 5..14),
            t in prop::collection::vec(alpha, 0..24),
        )| {
            let word: String = w.iter().collect();
            let name: String = t.iter().collect();
            let pat = Pattern::new(&[word.as_bytes()], Fold::Bare);
            let pieces = pat.typo_pieces();
            let c = pat.close(name.as_bytes(), &mut Scratch::default(), &|_| true);
            if let Some(c) = c.filter(|c| c.typos > 0) {
                prop_assert!(c.typos <= typo_budget(w.len()));
                for (_, ps) in &pieces {
                    prop_assert!(
                        ps.iter().any(|p| name.as_bytes().windows(p.len()).any(|x| x == p)),
                        "{} in {} by {:?}", word, name, ps
                    );
                }
            }
        });
    }
}
