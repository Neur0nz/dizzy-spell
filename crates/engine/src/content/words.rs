//! Whether a text holds every word of a `content:` search, and the line that shows it, told
//! from the text's pieces as they are read: nothing is kept of a piece but what a match across
//! its end needs, and reading can stop at the piece that decides it.
//!
//! What a match is: the text and the words are folded as names are (`fold_char`), marks that
//! folding drops are not there, each run of whitespace is one space, and every word is found
//! somewhere in the text. `folded` is that, a character at a time, and what the tests compare
//! with. `Words::fold` gives the same bytes 32 at a time where the text is ASCII (with its
//! whitespace left as it is when no word holds a space), and by table elsewhere, into a window
//! small enough for the processor's cache, where `memchr` looks for the words. On a cloud
//! core (2026-12-23) that is about 6 GB/s for logs, and 3 GB/s when a word holds a space,
//! against 0.3 GB/s for folding the whole text into a string first.

use std::sync::OnceLock;

use index_core::{fold_byte, fold_char, folding, Fold};
use memchr::memmem::Finder;

/// Bytes of text folded and searched at a time.
const WINDOW: usize = 32 << 10;
/// Bytes folded at once where the text is ASCII.
const BLOCK: usize = 32;
/// The most bytes kept on each side of a match for its line.
const CONTEXT: usize = 1 << 10;
/// Characters of a line shown, and of those the most before the match when the line is longer.
const LINE_CHARS: usize = 160;
const LINE_LEAD: usize = 40;

/// The words to find, ready to be looked for.
pub(crate) struct Words {
    terms: Vec<Term>,
    fold: Fold,
    /// Some word holds a space, so each run of whitespace in the text must become one.
    phrases: bool,
    /// The longest word's bytes.
    longest: usize,
    table: &'static Table,
}

struct Term {
    text: String,
    finder: Finder<'static>,
}

impl Words {
    pub(crate) fn new(words: &[String], fold: Fold) -> Words {
        let terms: Vec<Term> = words
            .iter()
            .map(|w| folded(w, fold))
            .filter(|t| !t.is_empty())
            .map(|text| Term {
                finder: Finder::new(text.as_bytes()).into_owned(),
                text,
            })
            .collect();
        Words {
            phrases: terms.iter().any(|t| t.text.contains(' ')),
            longest: terms.iter().map(|t| t.text.len()).max().unwrap_or(0),
            table: Table::of(fold),
            terms,
            fold,
        }
    }

    /// What an index that ignores accents is to look for: a text that holds the words holds
    /// these too. With accents that count, a word's `ι` may be a mark in the text, U+0345, which
    /// is dropped where they are ignored: then it is what is around it. No other letter is one
    /// and a mark to the two foldings (`only_iota_is_a_letter_and_a_mark`).
    pub(crate) fn texts(&self) -> Vec<String> {
        let texts = self.terms.iter().map(|t| t.text.as_str());
        if self.bare() {
            return texts.map(String::from).collect();
        }
        let around = texts.flat_map(|t| t.split('ι')).filter(|t| !t.is_empty());
        around.map(String::from).collect()
    }

    /// Whether they are compared with accents ignored.
    pub(crate) fn bare(&self) -> bool {
        self.fold == Fold::Bare
    }

    /// Whether every text that holds these words holds the `others` too, so that a text known
    /// not to hold the others need not be read for these: each of the others is part of one of
    /// these.
    pub(crate) fn narrow(&self, others: &Words) -> bool {
        let within = |o: &Term| self.terms.iter().any(|t| t.text.contains(&o.text));
        self.fold == others.fold && others.terms.iter().all(within)
    }

    /// `text` folded into `out` from `at` on; where it ends there. `space`: whether what came
    /// before ended in whitespace, and then whether this does. `out` has room for 3 bytes for
    /// each 2 of `text`, the most that folding adds, and for two blocks more.
    fn fold(&self, text: &str, space: &mut bool, out: &mut [u8], at: usize) -> usize {
        if self.phrases {
            self.fold_as::<true>(text, space, out, at)
        } else {
            self.fold_as::<false>(text, space, out, at)
        }
    }

    fn fold_as<const PHRASES: bool>(
        &self,
        text: &str,
        space: &mut bool,
        out: &mut [u8],
        mut at: usize,
    ) -> usize {
        let from = text.as_bytes();
        let mut i = 0;
        while i < from.len() {
            if let Some(block) = from[i..].first_chunk::<BLOCK>() {
                let to: &mut [u8; 2 * BLOCK] = out[at..].first_chunk_mut().expect("room");
                let written = if PHRASES {
                    single_spaced(block, space, to)
                } else {
                    let to = to.first_chunk_mut().expect("half of it");
                    lowered(block, to).then_some(BLOCK)
                };
                if let Some(n) = written {
                    i += BLOCK;
                    at += n;
                    continue;
                }
            }
            // About a block, a character at a time.
            let end = (i + BLOCK).min(from.len());
            while i < end {
                let b = from[i];
                if b < 0x80 {
                    i += 1;
                    if PHRASES && is_space(b) {
                        out[at] = b' ';
                        at += usize::from(!*space);
                        *space = true;
                    } else {
                        out[at] = fold_byte(b);
                        at += 1;
                        *space = false;
                    }
                } else if b < 0xE0 {
                    let c = (usize::from(b & 0x1F) << 6) | usize::from(from[i + 1] & 0x3F);
                    i += 2;
                    match self.table.two[c] {
                        GONE => {}
                        SPACE => {
                            out[at] = b' ';
                            at += usize::from(!(PHRASES && *space));
                            *space = true;
                        }
                        f => {
                            at += put(u32::from(f), &mut out[at..]);
                            *space = false;
                        }
                    }
                } else {
                    let c = text[i..].chars().next().expect("not at the end");
                    let n = c.len_utf8();
                    if !self.table.pages[c as usize >> 8] {
                        out[at..at + n].copy_from_slice(&from[i..i + n]);
                        at += n;
                        *space = false;
                    } else if let Some(f) = one(c, self.fold, PHRASES, space) {
                        at += f.encode_utf8(&mut out[at..]).len();
                    }
                    i += n;
                }
            }
        }
        at
    }
}

/// One character as `Words::fold` folds it: `None` when it leaves nothing. Whitespace is a
/// space, and with `phrases` nothing after other whitespace.
fn one(c: char, fold: Fold, phrases: bool, space: &mut bool) -> Option<char> {
    if c.is_whitespace() {
        let again = std::mem::replace(space, true);
        return (!(phrases && again)).then_some(' ');
    }
    let f = fold_char(c, fold)?;
    *space = false;
    Some(f)
}

/// `block` with its capitals made small, unless it is not all ASCII. Written for the compiler
/// to do 16 or 32 bytes at a time.
#[inline(always)]
fn lowered(block: &[u8; BLOCK], out: &mut [u8; BLOCK]) -> bool {
    let mut any = 0;
    for k in 0..BLOCK {
        let b = block[k];
        any |= b;
        out[k] = b | (u8::from(b.wrapping_sub(b'A') < 26) << 5);
    }
    any < 0x80
}

/// `lowered`, with one space for each run of whitespace, and none for a run that goes on from
/// before the block (`space`: whether whitespace came just before). How many bytes that leaves
/// at the start of `out`; those after them mean nothing.
#[inline]
fn single_spaced(
    block: &[u8; BLOCK],
    space: &mut bool,
    out: &mut [u8; 2 * BLOCK],
) -> Option<usize> {
    let mut low = [0; 2 * BLOCK];
    let small: &mut [u8; BLOCK] = low.first_chunk_mut()?;
    if !lowered(block, small) {
        return None;
    }
    let mut spaces = [0u8; BLOCK];
    for k in 0..BLOCK {
        let s = u8::from(is_space(small[k])).wrapping_neg();
        spaces[k] = s;
        small[k] = (small[k] & !s) | (b' ' & s);
    }
    let spaces = bits(&spaces);
    // The whitespace that follows other whitespace.
    let mut again = spaces & (spaces << 1 | u32::from(*space));
    *space = spaces >> (BLOCK - 1) != 0;
    // Copy what is between, a block's worth at a time whatever its length.
    let (mut n, mut k) = (0, 0);
    loop {
        let run = again.trailing_zeros() as usize;
        let from: &[u8; BLOCK] = low[k..].first_chunk()?;
        *out[n..].first_chunk_mut()? = *from;
        if k + run >= BLOCK {
            return Some(n + BLOCK - k);
        }
        n += run;
        again >>= run;
        let gone = again.trailing_ones() as usize;
        k += run + gone;
        if k >= BLOCK {
            return Some(n);
        }
        again >>= gone;
    }
}

/// A bit for each byte that is 0xFF and not 0.
#[inline(always)]
fn bits(bytes: &[u8; BLOCK]) -> u32 {
    let mut all = 0;
    for (k, eight) in bytes.as_chunks::<8>().0.iter().enumerate() {
        let ones = u64::from_le_bytes(*eight) & 0x0101_0101_0101_0101;
        // Bit 8 * i of `ones` ends up in bit 56 + i.
        all |= ((ones.wrapping_mul(0x0102_0408_1020_4080) >> 56) as u32) << (8 * k);
    }
    all
}

/// ASCII's whitespace, as `char::is_whitespace` has it.
#[inline(always)]
fn is_space(b: u8) -> bool {
    b == b' ' || b.wrapping_sub(b'\t') < 5
}

/// Writes `c`, which is over 0x7F or an ASCII letter some other character folds to.
#[inline(always)]
fn put(c: u32, out: &mut [u8]) -> usize {
    if (0x80..0x800).contains(&c) {
        out[0] = 0xC0 | (c >> 6) as u8;
        out[1] = 0x80 | (c & 0x3F) as u8;
        return 2;
    }
    let c = char::from_u32(c).expect("folds to a character");
    c.encode_utf8(out).len()
}

/// `Table::two` for a character that folding drops, and for whitespace.
const GONE: u16 = 0xFFFF;
const SPACE: u16 = b' ' as u16;

/// What folding does to characters beyond ASCII, to be looked up rather than searched for.
struct Table {
    /// What each character under U+0800 becomes: every one that UTF-8 writes in two bytes,
    /// which is all of Latin, Greek, Cyrillic, Hebrew and Arabic.
    two: [u16; 0x800],
    /// For each 256 characters of Unicode, whether any of them is folded, dropped or
    /// whitespace.
    pages: [bool; 0x1100],
}

impl Table {
    fn of(fold: Fold) -> &'static Table {
        static TABLES: [OnceLock<Box<Table>>; 2] = [OnceLock::new(), OnceLock::new()];
        TABLES[usize::from(fold == Fold::Bare)].get_or_init(|| Box::new(Table::new(fold)))
    }

    fn new(fold: Fold) -> Table {
        let mut two = [0; 0x800];
        for (c, to) in (0u32..).zip(&mut two) {
            let c = char::from_u32(c).expect("no surrogates here");
            *to = match one(c, fold, false, &mut false) {
                None => GONE,
                Some(f) => u16::try_from(u32::from(f)).expect("folds within the first plane"),
            };
        }
        let mut pages = [false; 0x1100];
        let spaces =
            (0x80..0x3001).filter(|&c| char::from_u32(c).is_some_and(|c| c.is_whitespace()));
        for c in folding(fold).chain(spaces) {
            pages[c as usize >> 8] = true;
        }
        Table { two, pages }
    }
}

/// One reader's search for the words, in one text after another.
pub(crate) struct Search<'w> {
    words: &'w Words,
    /// Which words are found, and how many are not.
    found: Vec<bool>,
    missing: usize,
    /// The end of the text searched so far, folded, short of the longest word; then the window
    /// being searched.
    window: Box<[u8]>,
    tail: usize,
    /// Whether the text so far ended in whitespace.
    space: bool,
    /// The last `CONTEXT` bytes of the text before the piece being searched, and whether there
    /// is text before those.
    before: String,
    more_before: bool,
    line: Line,
}

/// The line of the first match.
#[derive(Default)]
enum Line {
    #[default]
    None,
    /// Its text goes on in the next piece.
    Open(Shown),
    Whole(Shown),
}

/// The stretch of a text around its first match, within one line.
struct Shown {
    text: String,
    /// Where the match starts in `text`.
    at: usize,
    /// Whether the line has more before `text`, and after it.
    more_before: bool,
    more_after: bool,
}

impl<'w> Search<'w> {
    pub(crate) fn new(words: &'w Words) -> Search<'w> {
        let mut s = Search {
            found: Vec::new(),
            missing: 0,
            window: vec![0; words.longest + WINDOW / 2 * 3 + 2 * BLOCK].into(),
            tail: 0,
            space: false,
            before: String::new(),
            more_before: false,
            line: Line::None,
            words,
        };
        s.start();
        s
    }

    /// Begin a text.
    pub(crate) fn start(&mut self) {
        self.missing = self.words.terms.len();
        self.found.clear();
        self.found.resize(self.missing, false);
        self.tail = 0;
        self.space = false;
        self.before.clear();
        self.more_before = false;
        self.line = Line::None;
    }

    /// Search the text's next piece. False once the text's end can change nothing.
    pub(crate) fn piece(&mut self, piece: &str) -> bool {
        self.line = match std::mem::take(&mut self.line) {
            Line::Open(mut line) => match line.go_on(piece) {
                true => Line::Open(line),
                false => Line::Whole(line),
            },
            // Only marks that folding drops were asked for: any text holds them.
            Line::None if self.words.terms.is_empty() => piece
                .find(|c: char| !c.is_whitespace())
                .map_or(Line::None, |at| self.shown(piece, at, "")),
            line => line,
        };
        let mut at = 0;
        while self.missing > 0 && at < piece.len() {
            let end = piece.floor_char_boundary(at + WINDOW);
            self.search(piece, at, end);
            at = end;
        }
        let decided = self.missing == 0 && matches!(self.line, Line::Whole(_));
        if !decided {
            self.keep_before(piece);
        }
        !decided
    }

    /// Search `piece[at..end]`, a window of it.
    fn search(&mut self, piece: &str, at: usize, end: usize) {
        if let Some((ends, term)) = self.look(piece, at, end) {
            if matches!(self.line, Line::None) {
                self.line = self.shown(piece, ends, &term.text);
            }
        }
    }

    /// Look for the words not found yet in `piece[at..end]`, a window of it. Of those found, the
    /// one that ends first, and of those that end together the longest, whatever the pieces; and
    /// where in `piece` it ends.
    fn look(&mut self, piece: &str, at: usize, end: usize) -> Option<(usize, &'w Term)> {
        let words = self.words;
        let began = (self.tail, self.space);
        let text = &piece[at..end];
        let len = words.fold(text, &mut self.space, &mut self.window, self.tail);
        let mut first: Option<(usize, usize, &Term)> = None;
        for (term, found) in words.terms.iter().zip(&mut self.found) {
            if *found {
                continue;
            }
            if let Some(start) = term.finder.find(&self.window[..len]) {
                *found = true;
                self.missing -= 1;
                let end = start + term.text.len();
                if first.is_none_or(|f| (end, start) < (f.0, f.1)) {
                    first = Some((end, start, term));
                }
            }
        }
        // Not found before, so it ends in this window.
        let first = first.map(|(ends, _, term)| {
            let ends = self.raw(text, began.1, ends - began.0, len - began.0);
            (at + ends, term)
        });
        let keep = len.min(words.longest.saturating_sub(1));
        self.window.copy_within(len - keep..len, 0);
        self.tail = keep;
        first
    }

    /// Where in `text`, folded to `len` bytes after `space`, the first `folded` of them end.
    fn raw(&self, text: &str, mut space: bool, folded: usize, len: usize) -> usize {
        if len == text.len() && text.is_ascii() {
            return folded;
        }
        let mut n = 0;
        for (i, c) in text.char_indices() {
            n += one(c, self.words.fold, self.words.phrases, &mut space).map_or(0, char::len_utf8);
            if n >= folded {
                return i + c.len_utf8();
            }
        }
        text.len()
    }

    /// The line of a match of `term` that ends at `end` in `piece`.
    fn shown(&self, piece: &str, end: usize, term: &str) -> Line {
        let from = piece.ceil_char_boundary(end.saturating_sub(CONTEXT));
        let kept = self.before.len().min(CONTEXT.saturating_sub(end));
        let kept = self.before.ceil_char_boundary(self.before.len() - kept);
        let mut text = String::with_capacity(2 * CONTEXT);
        text.push_str(&self.before[kept..]);
        text.push_str(&piece[from..end]);
        let more_before = from > 0 || kept > 0 || self.more_before;
        let mut at = begins(&text, term, self.words.fold);
        // The line the match starts in, which a phrase may leave again.
        let line = text[..at].rfind('\n').map(|n| n + 1);
        text.drain(..line.unwrap_or(0));
        at -= line.unwrap_or(0);
        let mut shown = Shown {
            text,
            at,
            more_before: line.is_none() && more_before,
            more_after: false,
        };
        if let Some(n) = shown.text[at..].find('\n') {
            shown.text.truncate(at + n);
            return Line::Whole(shown);
        }
        if shown.go_on(&piece[end..]) {
            Line::Open(shown)
        } else {
            Line::Whole(shown)
        }
    }

    fn keep_before(&mut self, piece: &str) {
        let more = if piece.len() >= CONTEXT {
            let cut = piece.ceil_char_boundary(piece.len() - CONTEXT);
            let more = cut > 0 || !self.before.is_empty();
            self.before.clear();
            self.before.push_str(&piece[cut..]);
            more
        } else {
            self.before.push_str(piece);
            let cut = self.before.len().saturating_sub(CONTEXT);
            let cut = self.before.ceil_char_boundary(cut);
            self.before.drain(..cut);
            cut > 0
        };
        self.more_before |= more;
    }

    /// The text has ended, or enough of it was read: the line to show for it when it holds
    /// every word, else `None`.
    pub(crate) fn finish(&mut self) -> Option<Box<str>> {
        if self.missing > 0 {
            return None;
        }
        Some(match std::mem::take(&mut self.line) {
            Line::None => Box::default(),
            Line::Open(l) | Line::Whole(l) => l.show(),
        })
    }
}

/// Where in `text` the match of `term` that `text` ends with begins.
fn begins(text: &str, term: &str, fold: Fold) -> usize {
    let mut term = term.chars().rev().peekable();
    let mut at = text.len();
    let mut spaces = false;
    for (i, c) in text.char_indices().rev() {
        if c.is_whitespace() {
            // A run of them is the word's one space, unless the word has ended.
            if !spaces && term.next().is_none() {
                break;
            }
            spaces = true;
        } else if term.peek().is_none() {
            break;
        } else if fold_char(c, fold).is_some() {
            term.next();
            spaces = false;
        }
        at = i;
    }
    at
}

impl Shown {
    /// Take up the rest of the line from `piece`, the text after `text`. Whether it may go on
    /// in the piece after that.
    fn go_on(&mut self, piece: &str) -> bool {
        let line = memchr::memchr(b'\n', piece.as_bytes()).map(|n| &piece[..n]);
        let rest = line.unwrap_or(piece);
        let room = CONTEXT.saturating_sub(self.text.len() - self.at);
        let fits = rest.floor_char_boundary(room);
        self.text.push_str(&rest[..fits]);
        self.more_after = fits < rest.len();
        line.is_none() && !self.more_after
    }

    /// The line, each run of whitespace one space: whole, or about `LINE_CHARS` characters of
    /// it around the match, with `…` where it was cut.
    fn show(&self) -> Box<str> {
        let (before, after) = self.text.split_at(self.at);
        let mut line = String::with_capacity(self.text.len());
        let mut add = |s: &str| {
            for word in s.split_whitespace() {
                line.push_str(word);
                line.push(' ');
            }
            if !s.ends_with(char::is_whitespace) {
                line.pop();
            }
            line.chars().count()
        };
        let lead = add(before);
        let chars = add(after);
        let line = line.trim_end();
        let from = lead
            .saturating_sub(LINE_LEAD)
            .min(chars.saturating_sub(LINE_CHARS));
        let at = |n: usize| line.char_indices().nth(n).map_or(line.len(), |(i, _)| i);
        let (start, end) = (at(from), at(from + LINE_CHARS));
        let mut out = String::with_capacity(end - start + 6);
        if start > 0 || self.more_before {
            out.push('…');
        }
        out.push_str(&line[start..end]);
        if end < line.len() || self.more_after {
            out.push('…');
        }
        out.into()
    }
}

/// `text` folded under `fold`, each run of whitespace one space, without spaces at the ends:
/// what words and texts are compared as, so that a phrase matches across line breaks.
pub(crate) fn folded(text: &str, fold: Fold) -> String {
    let mut space = true;
    let mut out: String = text
        .chars()
        .filter_map(|c| one(c, fold, true, &mut space))
        .collect();
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// The words of a search, to find where they are in a text that a person is shown. A match is
/// what it is to the search, with accents ignored, as a row's highlight has it.
pub struct TextWords(Words);

impl TextWords {
    pub fn new(words: &[String]) -> TextWords {
        TextWords(Words::new(words, Fold::Bare))
    }

    /// Whether there is nothing to look for.
    pub fn is_empty(&self) -> bool {
        self.0.terms.is_empty()
    }

    /// The most spaces in one of them: how many times a match may go on in the next line, but
    /// for blank ones.
    pub fn spaces(&self) -> usize {
        let spaces = |t: &Term| memchr::memchr_iter(b' ', t.text.as_bytes()).count();
        self.0.terms.iter().map(spaces).max().unwrap_or(0)
    }

    /// Where the first match in `text` starts: of those that end first, the longest. As fast as
    /// the search, for texts of any size.
    pub fn first(&self, text: &str) -> Option<usize> {
        if self.is_empty() {
            return None;
        }
        let mut search = Search::new(&self.0);
        let mut at = 0;
        while at < text.len() {
            let end = text.floor_char_boundary(at + WINDOW);
            if let Some((ends, term)) = search.look(text, at, end) {
                return Some(begins(&text[..ends], &term.text, self.0.fold));
            }
            at = end;
        }
        None
    }

    /// Where in `text`, a line or a paragraph, each of them is, every time: the ranges of its
    /// bytes, in order, those that meet as one.
    pub fn all(&self, text: &str) -> Vec<(usize, usize)> {
        // The text folded, and for each byte of it where the character it came from is.
        let mut folded = String::with_capacity(text.len());
        let mut from: Vec<(usize, usize)> = Vec::with_capacity(text.len());
        let mut space = false;
        for (i, c) in text.char_indices() {
            if let Some(f) = one(c, self.0.fold, true, &mut space) {
                folded.push(f);
                from.resize(folded.len(), (i, i + c.len_utf8()));
            }
        }
        let mut found: Vec<(usize, usize)> = Vec::new();
        for term in &self.0.terms {
            let each = term.finder.find_iter(folded.as_bytes());
            found.extend(each.map(|at| (from[at].0, from[at + term.text.len() - 1].1)));
        }
        found.sort_unstable();
        found.dedup_by(|next, last| {
            let meet = next.0 <= last.1;
            if meet {
                last.1 = last.1.max(next.1);
            }
            meet
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn words(words: &[&str], fold: Fold) -> Words {
        let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        Words::new(&words, fold)
    }

    /// The line shown for `text` read in `pieces`, if it holds the words.
    fn read<'a>(w: &Words, pieces: impl IntoIterator<Item = &'a str>) -> Option<String> {
        let mut s = Search::new(w);
        let _ = pieces.into_iter().all(|p| s.piece(p));
        s.finish().map(String::from)
    }

    fn line(text: &str, of: &[&str]) -> Option<String> {
        read(&words(of, Fold::Bare), [text])
    }

    #[test]
    fn only_iota_is_a_letter_and_a_mark() {
        let differ = ('\0'..=char::MAX).filter(|&c| {
            let marks_kept = fold_char(c, Fold::Case).and_then(|c| fold_char(c, Fold::Bare));
            marks_kept != fold_char(c, Fold::Bare)
        });
        assert_eq!(differ.collect::<Vec<_>>(), ['\u{345}']);
        assert_eq!(fold_char('\u{345}', Fold::Case), Some('ι'));
        let texts = |fold| Words::new(&["τω\u{342}\u{345} ιδ".into()], fold).texts();
        assert_eq!(texts(Fold::Case), ["τω\u{342}", " ", "δ"]);
        assert_eq!(texts(Fold::Bare), ["τω ιδ"]);
    }

    #[test]
    fn folding_ignores_case_and_collapses_spaces() {
        assert_eq!(folded("  Annual\n\t REPORT  ", Fold::Case), "annual report");
        assert_eq!(folded("Résumé", Fold::Bare), "resume");
        assert_eq!(folded("Résumé", Fold::Case), "résumé");
        assert_eq!(folded("שלום עולם", Fold::Case), "שלום עולם");
        assert_eq!(folded("a \u{301} b", Fold::Bare), "a b");
    }

    #[test]
    fn every_word_must_be_in_the_text() {
        assert!(line("Invoice for\nMARCH 2026", &["invoice", "march"]).is_some());
        assert!(line("Invoice for April", &["invoice", "march"]).is_none());
    }

    #[test]
    fn a_phrase_matches_across_lines() {
        assert!(line("the annual\n   report of 2026", &["annual report"]).is_some());
        assert!(line("the annual review report", &["annual report"]).is_none());
    }

    #[test]
    fn the_hit_line_is_the_first_line_holding_a_word() {
        let text = "Title\n\nThe   Budget for 2026\r\nbudget again";
        assert_eq!(line(text, &["budget"]).unwrap(), "The Budget for 2026");
        assert_eq!(
            line(text, &["again", "2026"]).unwrap(),
            "The Budget for 2026"
        );
    }

    #[test]
    fn a_phrase_across_lines_shows_the_line_it_starts_in() {
        let text = "Cover of an annual\nplan\nOur annual\nreport";
        assert_eq!(line(text, &["annual report"]).unwrap(), "Our annual");
        let text = "Our Annua\u{301}l\u{a0}\n \t\n REPO\u{301}RT";
        assert_eq!(line(text, &["annual report"]).unwrap(), "Our Annua\u{301}l");
    }

    #[test]
    fn a_long_line_is_cut_around_the_match() {
        let text = format!("{} needle {}", "a ".repeat(2000), "b ".repeat(2000));
        for text in [&text[3000..5000], &text] {
            let line = line(text, &["needle"]).unwrap();
            assert!(line.contains("a needle b"), "{line}");
            assert!(line.starts_with('…') && line.ends_with('…'), "{line}");
            assert_eq!(line.chars().count(), LINE_CHARS + 2, "{line}");
        }
        // Near an end of the line, as much of it as fits is shown.
        let l = line(&text[3900..4007], &["needle"]).unwrap();
        assert!(!l.contains('…'), "{l}");
        let l = line(&text[..4007], &["needle"]).unwrap();
        assert!(
            l.ends_with("a needle") && l.chars().count() == LINE_CHARS + 1,
            "{l}"
        );
        let l = line(&text[3990..], &["needle"]).unwrap();
        assert!(l.starts_with("a a a a a needle b"), "{l}");
        assert!(
            l.ends_with('…') && l.chars().count() == LINE_CHARS + 1,
            "{l}"
        );
    }

    /// Every match, in the text as it is: across lines, with accents, and two that meet as one.
    #[test]
    fn all_matches_are_found_where_they_are() {
        let all = |of: &[&str], text: &str| -> Vec<String> {
            let of: Vec<String> = of.iter().map(|w| w.to_string()).collect();
            let found = TextWords::new(&of).all(text);
            found.iter().map(|&(a, b)| text[a..b].into()).collect()
        };
        assert_eq!(
            all(&["budget"], "Budget, BUDGETS, bud"),
            ["Budget", "BUDGET"]
        );
        assert_eq!(all(&["resume"], "a Résumé"), ["Résumé"]);
        let text = "the annual \n\t review";
        assert_eq!(all(&["annual review"], text), ["annual \n\t review"]);
        assert_eq!(all(&["ann", "nual"], text), ["annual"]);
        assert_eq!(all(&["שלום"], "אמר שלום!"), ["שלום"]);
        assert!(all(&["x"], "").is_empty() && all(&[], "x").is_empty());
    }

    #[test]
    fn hebrew_words_match() {
        let text = "כותרת\nהתקציב לשנת 2026\nסוף";
        assert_eq!(line(text, &["תקציב"]).unwrap(), "התקציב לשנת 2026");
        assert_eq!(line(text, &["2026 סוף"]).unwrap(), "התקציב לשנת 2026");
        assert!(line(text, &["תקציב סוף"]).is_none());
    }

    #[test]
    fn words_that_folding_drops_are_in_every_text() {
        assert_eq!(line(" \n first\nsecond", &["\u{301}"]).unwrap(), "first");
        assert_eq!(line(" \n ", &["\u{301}"]).unwrap(), "");
    }

    #[test]
    fn a_search_reads_no_further_than_the_piece_that_decides_it() {
        let w = words(&["one", "two"], Fold::Bare);
        let mut s = Search::new(&w);
        assert!(s.piece("nothing yet\n"));
        assert!(s.piece("one, but the line goes on"));
        assert!(s.piece(" and ends\n"));
        assert!(!s.piece("two"), "found, and its line is whole");
        assert_eq!(
            s.finish().as_deref(),
            Some("one, but the line goes on and ends")
        );
        // The next text starts afresh.
        s.start();
        assert!(s.piece("two\n"));
        assert_eq!(s.finish(), None);
    }

    #[test]
    fn narrower_words_hold_the_others() {
        let w = |of: &[&str]| words(of, Fold::Bare);
        assert!(w(&["budget"]).narrow(&w(&["Budg"])));
        assert!(w(&["the budget", "2026"]).narrow(&w(&["bud", "26"])));
        assert!(w(&["budget"]).narrow(&w(&["budget"])));
        assert!(w(&["budget"]).narrow(&w(&[])));
        assert!(!w(&["budg"]).narrow(&w(&["budget"])));
        assert!(!w(&["budget"]).narrow(&w(&["budget", "2026"])));
        assert!(!words(&["budget"], Fold::Case).narrow(&w(&["budget"])));
    }

    /// Every character, alone and between others, folds as `one` folds it, into room for 3
    /// bytes for each 2.
    #[test]
    fn every_character_folds_as_fold_char_does() {
        for fold in [Fold::Case, Fold::Bare] {
            for term in ["x", "x y"] {
                let w = words(&[term], fold);
                let mut out = [0; 256];
                for c in '\0'..=char::MAX {
                    let text = format!(" {c}{c} Z{c}");
                    let mut space = false;
                    let want: String = text
                        .chars()
                        .filter_map(|c| one(c, fold, w.phrases, &mut space))
                        // Whitespace is not looked for unless a word holds a space.
                        .map(|f| if f.is_whitespace() { ' ' } else { f })
                        .collect();
                    let mut ends = false;
                    let n = w.fold(&text, &mut ends, &mut out, 0);
                    let got = std::str::from_utf8(&out[..n]).unwrap();
                    let got: String = got
                        .chars()
                        .map(|f| if f.is_whitespace() { ' ' } else { f })
                        .collect();
                    assert_eq!(got, want, "{c:?} {fold:?} {term:?}");
                    assert!(n * 2 <= text.len() * 3, "{c:?} grows");
                    if w.phrases {
                        assert_eq!(ends, space, "{c:?}");
                    }
                }
            }
        }
    }

    /// Texts of a few letters, so that words are often found: capitals, accents, marks, Hebrew,
    /// characters that fold to ASCII or to more bytes, and whitespace of every kind and length.
    fn text() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            8 => "[abAB]{1,3}",
            4 => "[ \n\t\r]{1,3}",
            2 => "[áÁ\u{301}של\u{17F}\u{212A}Ⱥ字\u{a0}\u{2003}\u{3000}😀]",
            1 => "[ab ]{30,70}",
            1 => "[ab]{30,40}",
            1 => " {30,40}",
        ];
        proptest::collection::vec(piece, 0..40).prop_map(|p| p.concat())
    }

    fn some_words() -> impl Strategy<Value = Vec<String>> {
        let word = prop_oneof![
            "[abAB]{1,4}",
            "[abáשלsk]{1,2}",
            "[ab]{1,2}[ \n]{1,2}[ab]{1,2}",
            "[abש] [ab] [ab]",
        ];
        proptest::collection::vec(word, 1..4)
    }

    proptest! {
        #![proptest_config(testkit::config(4000))]

        /// What is highlighted is what the search finds: a word that the text holds, whole, and
        /// from the same place on.
        #[test]
        fn what_is_highlighted_is_what_is_found(
            text in text(),
            words in some_words(),
            pad in 0usize..3,
        ) {
            let text = "- .\n".repeat(pad * (WINDOW / 4 - 20)) + &text;
            let all = folded(&text, Fold::Bare);
            let words: Vec<String> = words.iter().map(|w| folded(w, Fold::Bare)).collect();
            let held = |w: &&String| !w.is_empty() && all.contains(w.as_str());
            let w = TextWords::new(&words);
            let found = w.all(&text);
            for word in words.iter().filter(held) {
                let holds = |&(a, b): &(usize, usize)| {
                    folded(&text[a..b], Fold::Bare).contains(word.as_str())
                };
                prop_assert!(found.iter().any(holds), "{:?} in {:?}", word, found);
            }
            let first = w.first(&text);
            prop_assert_eq!(first.is_some(), words.iter().any(|w| held(&w)));
            prop_assert_eq!(found.is_empty(), first.is_none());
            if let Some(at) = first {
                // Of matches that overlap, the first to end may start after another.
                let (a, b) = found[0];
                prop_assert!((a..b).contains(&at), "{} in {:?}", at, found);
            }
        }

        /// In any pieces, a text matches when all of it folded holds every word, and shows the
        /// same line, which holds the start of a word.
        #[test]
        fn pieces_match_as_the_whole_text_does(
            text in text(),
            words in some_words(),
            bare in any::<bool>(),
            pad in 0usize..3,
            cuts in proptest::collection::vec(0usize..200, 0..12),
        ) {
            let fold = if bare { Fold::Bare } else { Fold::Case };
            // Some texts reach over a window's end, with nothing to find before it.
            let text = "- .\n".repeat(pad * (WINDOW / 4 - 20)) + &text;
            let w = Words::new(&words, fold);
            let all = folded(&text, fold);
            let want = words.iter().all(|t| all.contains(&folded(t, fold)));
            let whole = read(&w, [text.as_str()]);
            prop_assert_eq!(whole.is_some(), want);
            // Cut anywhere, more often near the end.
            let mut cuts: Vec<usize> = cuts
                .iter()
                .map(|c| text.floor_char_boundary(text.len().saturating_sub(*c)))
                .chain([0, text.len()])
                .collect();
            cuts.sort_unstable();
            let pieces: Vec<&str> = cuts.windows(2).map(|c| &text[c[0]..c[1]]).collect();
            prop_assert_eq!(read(&w, pieces), whole.clone());
            if let Some(line) = whole {
                let line = folded(&line, fold);
                let shown = words.iter().any(|t| {
                    let t = folded(t, fold);
                    line.contains(t.split(' ').next().unwrap())
                });
                prop_assert!(shown, "{:?} shows none of {:?}", line, words);
            }
        }
    }
}
