//! Long text files a window of lines at a time, so a 200 MB log previews as fast as a 2 KB
//! note and its scrollbar is right from the first frame.
//!
//! The first look at a file counts its lines once (`Index`), noting where every `STEP`th line
//! starts. A window of lines is then one seek and a short read. Code is coloured by a grammar
//! that has to run from the top of the file, so `Colours` keeps the grammar's state every
//! `STEP` lines: scrolling on only colours the new lines, and going back costs nothing. A jump
//! far past what is coloured shows the window uncoloured at once (`Lines::grey`), then colours
//! up to `CATCH_UP` more lines per read until it gets there.
//!
//! The pane draws only the lines in view (`lines::View`), so how many there are does not
//! matter to it.

use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

use filetext::Encoding;
use syntect::easy::HighlightLines;
use syntect::highlighting::{HighlightState, Theme};
use syntect::parsing::{ParseState, SyntaxSet};

use crate::preview::Run;

/// Lines between two marks of the index and two saved grammar states.
pub const STEP: usize = 256;
/// The most bytes of a file the pane shows: its lines past this are left out, and said to be.
pub const MAX_BYTES: u64 = 256 << 20;
/// The most characters drawn of one line (a minified script is one line of megabytes).
pub const LINE_CHARS: usize = 2_000;
/// The most lines one read colours to catch up with a window far down the file.
pub const CATCH_UP: usize = 8_000;

/// How a file's line ends are written: the bytes of a newline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Units {
    Bytes,
    Utf16Le,
    Utf16Be,
}

impl Units {
    fn of(encoding: &'static Encoding) -> Units {
        match encoding.name() {
            "UTF-16LE" => Units::Utf16Le,
            "UTF-16BE" => Units::Utf16Be,
            _ => Units::Bytes,
        }
    }

    fn size(self) -> usize {
        match self {
            Units::Bytes => 1,
            Units::Utf16Le | Units::Utf16Be => 2,
        }
    }

    /// Where the lines that end in `block` end, their newlines included. A block of UTF-16
    /// starts on a whole unit.
    fn line_ends(self, block: &[u8]) -> impl Iterator<Item = usize> + '_ {
        memchr::memchr_iter(b'\n', block).filter_map(move |i| match self {
            Units::Bytes => Some(i + 1),
            Units::Utf16Le => (i % 2 == 0 && block.get(i + 1) == Some(&0)).then_some(i + 2),
            Units::Utf16Be => (i % 2 == 1 && block[i - 1] == 0).then_some(i + 1),
        })
    }

    /// Read past the next line's end, and put the line's first `keep` bytes in `line`, its
    /// ending included if it is among them.
    fn read_line(
        self,
        r: &mut impl BufRead,
        keep: usize,
        line: &mut Vec<u8>,
    ) -> std::io::Result<()> {
        line.clear();
        if self == Units::Bytes {
            r.take(keep as u64).read_until(b'\n', line)?;
            if line.len() == keep && line.last() != Some(&b'\n') {
                r.skip_until(b'\n')?;
            }
            return Ok(());
        }
        let mut unit = [0; 2];
        loop {
            match r.read_exact(&mut unit) {
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(()),
                other => other?,
            }
            if line.len() < keep {
                line.extend(unit);
            }
            if self.line_ends(&unit).next().is_some() {
                return Ok(());
            }
        }
    }
}

/// Where the lines of a file start.
#[derive(Debug, Clone)]
pub struct Index {
    /// How the file's text is written, as search inside files reads it.
    encoding: &'static Encoding,
    /// Byte offset of line `k * STEP`.
    marks: Vec<u64>,
    /// Lines in the shown part of the file.
    pub lines: usize,
    /// Bytes of the file shown: the whole file, or up to the last line that ends within
    /// `MAX_BYTES`.
    pub end: u64,
    /// The file goes on past `end`.
    pub capped: bool,
    /// Characters in the longest line met so far (the index counts bytes; reads refine it).
    pub widest: usize,
}

impl Index {
    /// Count the lines of `path`, up to `MAX_BYTES`. `InvalidData`: the file is not text.
    /// `stopped` is asked before each block; once it is true there is no index.
    pub fn build(path: &Path, stopped: impl Fn() -> bool) -> std::io::Result<Option<Index>> {
        Self::build_capped(path, MAX_BYTES, filetext::legacy(), stopped)
    }

    fn build_capped(
        path: &Path,
        cap: u64,
        legacy: &'static Encoding,
        stopped: impl Fn() -> bool,
    ) -> std::io::Result<Option<Index>> {
        let mut f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        let mut shown = (&mut f).take(cap);
        // Whole blocks of an even size: no unit of UTF-16 is split between two.
        let mut block = Vec::with_capacity(1 << 20);
        let mut next = |block: &mut Vec<u8>| {
            block.clear();
            shown.by_ref().take(1 << 20).read_to_end(block)
        };
        next(&mut block)?;
        let known = filetext::known(&block).map_err(|_| ErrorKind::InvalidData)?;
        let units = known.map_or(Units::Bytes, |k| Units::of(k.encoding));
        let mut check = filetext::Utf8Check::default();
        let first = known.map_or(0, |k| k.mark as u64);
        let mut marks = vec![first];
        let mut lines = 0usize;
        let mut at = 0u64;
        // The widest line in bytes, a cheap bound for its characters.
        let mut line_start = first;
        let mut longest = 0u64;
        while !block.is_empty() {
            if stopped() {
                return Ok(None);
            }
            if known.is_none() {
                check.feed(&block);
            }
            for end in units.line_ends(&block) {
                let end = at + end as u64;
                longest = longest.max(end - line_start);
                line_start = end;
                lines += 1;
                if lines.is_multiple_of(STEP) {
                    marks.push(end);
                }
            }
            at += block.len() as u64;
            next(&mut block)?;
        }
        let capped = len > cap;
        let end = if capped {
            // Only whole lines: the cut would split one.
            line_start
        } else {
            // A last line without its newline still counts.
            if at > line_start {
                longest = longest.max(at - line_start);
                lines += 1;
                if lines.is_multiple_of(STEP) {
                    marks.push(at);
                }
            }
            at
        };
        let widest = (longest as usize / units.size()).min(LINE_CHARS);
        Ok(Some(Index {
            encoding: known.map_or_else(|| check.encoding(legacy), |k| k.encoding),
            marks,
            lines,
            end,
            capped,
            widest,
        }))
    }

    /// The first line shown that holds a match. None without one, or once `stopped`. Reads the
    /// file a block of whole lines at a time, so one that goes on over the end of a block is
    /// passed over.
    pub fn first(
        &self,
        path: &Path,
        find: &crate::found::Find,
        stopped: impl Fn() -> bool,
    ) -> std::io::Result<Option<usize>> {
        let mut found = None;
        self.blocks(path, stopped, |line, text| {
            let at = find.first(text);
            let before = |at: usize| memchr::memchr_iter(b'\n', &text.as_bytes()[..at]).count();
            found = at.map(|at| line + before(at));
            found.is_none()
        })?;
        Ok(found)
    }

    /// Give the text to `take` in blocks of whole lines, each with the number of its first,
    /// until that wants no more or it is `stopped`.
    fn blocks(
        &self,
        path: &Path,
        stopped: impl Fn() -> bool,
        mut take: impl FnMut(usize, &str) -> bool,
    ) -> std::io::Result<()> {
        const BLOCK: u64 = 1 << 20;
        let mut f = std::fs::File::open(path)?;
        let mut bytes = Vec::new();
        let mut mark = 0;
        while mark < self.marks.len() && !stopped() {
            let from = self.marks[mark];
            let next = self.marks.partition_point(|&m| m < from + BLOCK);
            let next = next.max(mark + 1);
            let to = self.marks.get(next).copied().unwrap_or(self.end);
            // Of one endless line no more than its start is shown.
            let len = to.saturating_sub(from).min(16 * BLOCK);
            f.seek(SeekFrom::Start(from))?;
            bytes.clear();
            (&mut f).take(len).read_to_end(&mut bytes)?;
            let (text, _) = self.encoding.decode_without_bom_handling(&bytes);
            if !take(mark * STEP, &text) {
                break;
            }
            mark = next;
        }
        Ok(())
    }

    /// Every match in the lines as they are shown, in order: its line, and how many others start
    /// before it there.
    /// No more than `most` and a few; what there is so far once it is `stopped`.
    pub fn all(
        &self,
        path: &Path,
        find: &crate::found::Find,
        most: usize,
        stopped: impl Fn() -> bool,
    ) -> std::io::Result<Vec<(usize, usize)>> {
        let mut found: Vec<(usize, usize)> = Vec::new();
        self.blocks(path, stopped, |line, text| {
            // Most blocks of a long file have none, which is told much the faster.
            if find.first(text).is_none() {
                return found.len() < most;
            }
            let text = &*as_shown(text);
            let (mut row, mut from) = (line, 0);
            for (at, _) in find.all(text) {
                row += memchr::memchr_iter(b'\n', &text.as_bytes()[from..at]).count();
                from = at;
                let nth = match found.last() {
                    Some(&(last, nth)) if last == row => nth + 1,
                    _ => 0,
                };
                found.push((row, nth));
            }
            found.len() < most
        })?;
        Ok(found)
    }

    /// Lines `from..from + n` (fewer at the end), without their line ends; what the encoding
    /// does not know is replaced.
    pub fn read(&self, path: &Path, from: usize, n: usize) -> std::io::Result<Vec<String>> {
        let from = from.min(self.lines);
        let n = n.min(self.lines - from);
        let mut out = Vec::with_capacity(n);
        if n == 0 {
            return Ok(out);
        }
        let mark = from / STEP;
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(self.marks[mark]))?;
        let mut r = BufReader::with_capacity(64 << 10, f.take(self.end - self.marks[mark]));
        let units = Units::of(self.encoding);
        let mut line = Vec::new();
        for _ in mark * STEP..from {
            units.read_line(&mut r, 0, &mut line)?;
        }
        for _ in 0..n {
            // A line longer than drawn is kept only as far as drawn (a 5 MB minified line
            // would else be copied whole).
            units.read_line(&mut r, LINE_CHARS * 4 + 2, &mut line)?;
            let (text, _) = self.encoding.decode_without_bom_handling(&line);
            let text = text.strip_suffix('\n').unwrap_or(&text);
            out.push(text.strip_suffix('\r').unwrap_or(text).to_string());
        }
        Ok(out)
    }

    /// The text from one place, a line and the byte of it as it is shown, to another, as the file
    /// has it: with its tabs, its line ends and all of a long line. None if it is over `most` bytes.
    pub fn between(
        &self,
        path: &Path,
        (first, from): (usize, usize),
        (last, to): (usize, usize),
        most: usize,
    ) -> std::io::Result<Option<String>> {
        let last = last.min(self.lines.saturating_sub(1));
        let mark = self.marks[(first / STEP).min(self.marks.len() - 1)];
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(mark))?;
        let mut r = BufReader::with_capacity(64 << 10, f.take(self.end - mark));
        let units = Units::of(self.encoding);
        let mut line = Vec::new();
        for _ in first / STEP * STEP..first {
            units.read_line(&mut r, 0, &mut line)?;
        }
        let mut all = String::new();
        for row in first..=last {
            units.read_line(&mut r, most + 4, &mut line)?;
            let (text, _) = self.encoding.decode_without_bom_handling(&line);
            let body = text.strip_suffix('\n').unwrap_or(&text);
            let body = body.strip_suffix('\r').unwrap_or(body);
            let from = if row == first { unshown(body, from) } else { 0 };
            let to = if row == last {
                unshown(body, to)
            } else {
                text.len()
            };
            all.push_str(text.get(from..to).unwrap_or_default());
            if line.len() > most || all.len() > most {
                return Ok(None);
            }
        }
        Ok(Some(all))
    }
}

/// Where in `line`, without its line end, the character is that is shown at byte `at` of it, as
/// `tidy` and then `data::shown` have it. Past where a long line is cut that is its end.
fn unshown(line: &str, at: usize) -> usize {
    let mut shown = 0;
    for (i, (from, c)) in line.char_indices().enumerate() {
        let wide = match c {
            '\t' => 4,
            c => crate::data::shown(c.encode_utf8(&mut [0; 4])).len(),
        };
        // Of a tab, the nearer end.
        if at <= shown + if c == '\t' { 1 } else { 0 } {
            return from;
        }
        if i >= LINE_CHARS {
            break;
        }
        shown += wide;
    }
    line.len()
}

/// `text` with its lines cut as `tidy` does.
fn as_shown(text: &str) -> std::borrow::Cow<'_, str> {
    let cut = |line: &str| line.char_indices().nth(LINE_CHARS).map(|(at, _)| at);
    if text.lines().all(|line| line.len() <= LINE_CHARS) {
        return text.into();
    }
    let mut shown = String::new();
    for line in text.split_inclusive('\n') {
        match cut(line.trim_end_matches(['\r', '\n'])) {
            Some(at) => {
                shown.push_str(&line[..at]);
                shown.push_str("\u{2026}\n");
            }
            None => shown.push_str(line),
        }
    }
    shown.into()
}

/// A line made ready to draw: tabs as four spaces, cut at `LINE_CHARS`.
pub fn tidy(line: &str) -> String {
    let mut s = String::with_capacity(line.len().min(LINE_CHARS * 4));
    for (chars, c) in line.chars().enumerate() {
        if chars >= LINE_CHARS {
            s.push('…');
            break;
        }
        if c == '\t' {
            s.push_str("    ");
        } else {
            s.push(c);
        }
    }
    s
}

/// The grammar's state every `STEP` lines of a file, in one theme.
pub struct Colours {
    syntax: String,
    theme: &'static Theme,
    /// The state at the start of line `k * STEP`; none before the first lines are coloured.
    marks: Vec<(HighlightState, ParseState)>,
    /// A window told it would come grey: it is shown uncoloured at once, and catching up
    /// starts when it is asked for again.
    promised: Option<usize>,
}

impl Colours {
    /// None known yet of a file in the grammar named `syntax`.
    pub fn new(syntax: String, theme: &'static Theme) -> Self {
        Colours {
            syntax,
            theme,
            marks: Vec::new(),
            promised: None,
        }
    }

    /// The lines before line `from` that `colour` needs to give it the lines from there on: from
    /// the nearest state known, and at the most `CATCH_UP` of them. Nothing the first time that
    /// is far: the lines show uncoloured first, and come in colour as they are asked for again.
    pub fn lead(&mut self, from: usize) -> Option<Range<usize>> {
        let goal = from / STEP;
        let known = goal.min(self.marks.len().saturating_sub(1));
        if (goal - known) * STEP > CATCH_UP / 4 && self.promised != Some(from) {
            self.promised = Some(from);
            return None;
        }
        let near = known + CATCH_UP / STEP;
        Some(known * STEP..if goal > near { near * STEP } else { from })
    }

    /// `lines`, which start at line `from`, in colour, given the `lead` before them; or `None`
    /// when that does not reach them, and the states are then as much nearer. `set` is the one
    /// the states were made with, or one read again from the same grammars.
    ///
    /// It reads no file: one thread colours for all previews, and a share that went away would
    /// hold it.
    pub fn colour(
        &mut self,
        set: &SyntaxSet,
        lead: (usize, &[String]),
        lines: &[String],
        from: usize,
    ) -> Option<Vec<Vec<Run>>> {
        if self.marks.is_empty() {
            let syntax = set
                .find_syntax_by_name(&self.syntax)
                .unwrap_or_else(|| set.find_syntax_plain_text());
            let top = HighlightLines::new(syntax, self.theme).state();
            self.marks.push(top);
        }
        let (start, lead) = lead;
        let (h, p) = self.marks.get(start / STEP)?.clone();
        let mut hl = HighlightLines::from_state(self.theme, h, p);
        for (i, line) in lead.iter().enumerate() {
            let _ = hl.highlight_line(&format!("{}\n", tidy(line)), set);
            hl = self.mark(hl, start + i + 1);
        }
        if start + lead.len() < from {
            return None;
        }
        let mut out = Vec::with_capacity(lines.len());
        for (i, line) in lines.iter().enumerate() {
            let line = tidy(line);
            let runs = match hl.highlight_line(&format!("{line}\n"), set) {
                Ok(ranges) => ranges
                    .into_iter()
                    .filter_map(|(style, s)| {
                        let s = s.trim_end_matches('\n');
                        (!s.is_empty()).then(|| Run {
                            text: crate::data::shown(s).into_owned(),
                            color: Some(iced::Color::from_rgba8(
                                style.foreground.r,
                                style.foreground.g,
                                style.foreground.b,
                                style.foreground.a as f32 / 255.0,
                            )),
                        })
                    })
                    .collect(),
                Err(_) => plain_line(&line),
            };
            out.push(runs);
            hl = self.mark(hl, from + i + 1);
        }
        Some(out)
    }

    /// Keep the state where line `at` starts, if that is the next mark, so that the lines after
    /// it start there.
    fn mark(&mut self, hl: HighlightLines<'static>, at: usize) -> HighlightLines<'static> {
        if !at.is_multiple_of(STEP) || at / STEP != self.marks.len() {
            return hl;
        }
        let (h, p) = hl.state();
        self.marks.push((h.clone(), p.clone()));
        HighlightLines::from_state(self.theme, h, p)
    }
}

/// A line in the pane's ink.
pub fn plain_line(line: &str) -> Vec<Run> {
    if line.is_empty() {
        return Vec::new();
    }
    vec![Run {
        text: crate::data::shown(line).into_owned(),
        color: None,
    }]
}

/// What is known of one file: its index, and its colours in either theme.
pub struct TextFile {
    pub index: Index,
    /// Light, dark.
    pub colours: [Option<Colours>; 2],
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn index(path: &Path, cap: u64) -> Index {
        Index::build_capped(path, cap, filetext::legacy(), || false)
            .unwrap()
            .unwrap()
    }

    fn file(dir: &Path, name: &str, body: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn the_index_counts_lines_and_reads_any_window() {
        let dir = testkit::TempDir::new();
        let s: String = (0..1000).map(|i| format!("line {i}\r\n")).collect();
        let p = file(&dir, "idx", s.as_bytes());
        let ix = index(&p, MAX_BYTES);
        assert_eq!((ix.lines, ix.capped), (1000, false));
        assert_eq!(ix.read(&p, 0, 2).unwrap(), ["line 0", "line 1"]);
        assert_eq!(
            ix.read(&p, 255, 3).unwrap(),
            ["line 255", "line 256", "line 257"]
        );
        assert_eq!(ix.read(&p, 998, 10).unwrap(), ["line 998", "line 999"]);
        assert!(ix.read(&p, 5000, 10).unwrap().is_empty());
        // A last line without a newline, and a file of exactly STEP lines.
        let q = file(&dir, "tail", b"a\nb");
        let ix = index(&q, MAX_BYTES);
        assert_eq!(ix.lines, 2);
        assert_eq!(ix.read(&q, 1, 5).unwrap(), ["b"]);
        let s: String = (0..STEP).map(|i| format!("{i}\n")).collect();
        let r = file(&dir, "step", s.as_bytes());
        let ix = index(&r, MAX_BYTES);
        assert_eq!(ix.lines, STEP);
        assert_eq!(ix.read(&r, STEP - 1, 5).unwrap(), [format!("{}", STEP - 1)]);
    }

    #[test]
    fn a_cap_keeps_whole_lines_and_says_so() {
        let dir = testkit::TempDir::new();
        let s: String = (0..100).map(|i| format!("{i:04}\n")).collect(); // 5 bytes a line
        let p = file(&dir, "cap", s.as_bytes());
        let ix = index(&p, 52);
        assert_eq!((ix.lines, ix.end, ix.capped), (10, 50, true));
        assert_eq!(ix.read(&p, 9, 5).unwrap(), ["0009"]);
    }

    /// Matches past what is shown of a line are none to go to.
    #[test]
    fn every_match_that_shows_is_found() {
        let dir = testkit::TempDir::new();
        let f = dir.join("a.txt");
        let long = "é".repeat(LINE_CHARS - 8);
        std::fs::write(&f, format!("a b a\n{long}a a a a a a a\r\n\nb a")).unwrap();
        let ix = Index::build(&f, || false).unwrap().unwrap();
        let find = crate::found::Find::new(&["a".into()]);
        let all = ix.all(&f, &find, 100, || false).unwrap();
        let shown = [(0, 0), (0, 1), (1, 0), (1, 1), (1, 2), (1, 3), (3, 0)];
        assert_eq!(all, shown);
        assert!(ix.all(&f, &find, 100, || true).unwrap().is_empty());
    }

    #[test]
    fn utf16_lines_end_only_at_whole_newlines() {
        let dir = testkit::TempDir::new();
        // U+0A41 and U+410A hold the newline's byte, on either side.
        let one = "\u{a41}\u{410a}\u{a0a} x";
        let text: String = (0..STEP + 3).map(|i| format!("{one}{i}\r\n")).collect();
        let big = "\u{410a}".repeat(700_000) + "\nend";
        for bytes in [u16::to_le_bytes, u16::to_be_bytes] {
            let file = |name, s: &str| {
                let s = format!("\u{feff}{s}");
                file(
                    &dir,
                    name,
                    &s.encode_utf16().flat_map(bytes).collect::<Vec<u8>>(),
                )
            };
            let p = file("utf16", &text);
            let ix = index(&p, MAX_BYTES);
            assert_eq!(ix.lines, STEP + 3);
            assert_eq!(
                ix.read(&p, STEP + 1, 9).unwrap(),
                [format!("{one}{}", STEP + 1), format!("{one}{}", STEP + 2)]
            );
            // A line over more than one block, cut as drawn, and the one after it.
            let q = file("utf16-long", &big);
            let ix = index(&q, MAX_BYTES);
            assert_eq!((ix.lines, ix.widest), (2, LINE_CHARS));
            let got = ix.read(&q, 0, 2).unwrap();
            assert!(got[0].chars().count() > LINE_CHARS && got[0].len() < 20_000);
            assert_eq!(got[1], "end");
        }
    }

    #[test]
    fn a_legacy_file_reads_in_its_code_page_and_a_binary_one_not_at_all() {
        let dir = testkit::TempDir::new();
        let hebrew = Encoding::for_label(b"windows-1255").unwrap();
        let p = file(&dir, "1255", b"one\n\xF9\xEC\xE5\xED\n");
        let ix = Index::build_capped(&p, MAX_BYTES, hebrew, || false)
            .unwrap()
            .unwrap();
        assert_eq!(ix.read(&p, 0, 9).unwrap(), ["one", "שלום"]);
        let q = file(&dir, "binary", b"ab\0cd");
        let e = Index::build(&q, || false).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn long_lines_are_cut_and_the_next_line_still_reads() {
        let dir = testkit::TempDir::new();
        let long = "x".repeat(LINE_CHARS * 10);
        let p = file(&dir, "long", format!("{long}\nnext\n").as_bytes());
        let ix = index(&p, MAX_BYTES);
        let got = ix.read(&p, 0, 2).unwrap();
        assert_eq!(got[1], "next");
        let shown = tidy(&got[0]);
        assert_eq!(shown.chars().count(), LINE_CHARS + 1);
        assert!(shown.ends_with('…'));
        assert_eq!(ix.widest, LINE_CHARS);
    }

    /// What is copied is what the file has, wherever a selection of the lines as they are shown
    /// starts and ends.
    #[test]
    fn text_is_copied_as_the_file_has_it() {
        let dir = testkit::TempDir::new();
        let long = "x".repeat(LINE_CHARS * 10);
        let own = format!("a\tb\r\n\n\u{5e9}\u{1}c\r\n{long}END\nlast");
        let p = file(&dir, "own", own.as_bytes());
        let ix = index(&p, MAX_BYTES);
        let copy = |from, to| ix.between(&p, from, to, 1 << 20).unwrap().unwrap();
        let shown: Vec<usize> = ix
            .read(&p, 0, 9)
            .unwrap()
            .iter()
            .map(|l| crate::data::shown(&tidy(l)).len())
            .collect();
        assert_eq!(shown[..3], [6, 0, 6]);
        assert_eq!(copy((0, 0), (4, 4)), own);
        assert_eq!(copy((0, 5), (2, 2)), "b\r\n\n\u{5e9}");
        assert_eq!(copy((2, 2), (2, 5)), "\u{1}");
        // A tab is four spaces: it is in from its middle on.
        assert_eq!(
            (copy((0, 0), (0, 2)), copy((0, 0), (0, 3))),
            ("a".into(), "a\t".into())
        );
        // The end of a line cut short is that of the whole line.
        assert_eq!(
            copy((3, LINE_CHARS - 1), (3, shown[3])).len(),
            long.len() + 4 - LINE_CHARS
        );
        assert_eq!(copy((3, 0), (3, LINE_CHARS)), long[..LINE_CHARS]);
        assert_eq!(ix.between(&p, (0, 0), (4, 4), 1_000).unwrap(), None);
        assert_eq!(
            ix.between(&p, (0, 0), (2, 6), 1_000)
                .unwrap()
                .map(|s| s.len()),
            Some(10)
        );

        // Far down, in another encoding.
        let wide: String = (0..STEP + 9).map(|i| format!("\u{5d0}{i}\n")).collect();
        let bytes: Vec<u8> = format!("\u{feff}{wide}")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let p = file(&dir, "wide", &bytes);
        let far = index(&p, MAX_BYTES).between(&p, (STEP + 1, 2), (STEP + 2, 3), 100);
        assert_eq!(far.unwrap().unwrap(), "257\n\u{5d0}2");
    }

    /// Colours of a window far down the file match colouring the file from the top, whether
    /// the states were made on the way or caught up in steps.
    #[test]
    fn colours_match_from_the_top() {
        let dir = testkit::TempDir::new();
        // A block comment opened before a mark and closed after it carries state across.
        let mut s = String::new();
        for i in 0..3000 {
            if i % 300 == 250 {
                s.push_str("/* open\n");
            } else if i % 300 == 270 {
                s.push_str("close */\n");
            } else {
                s.push_str(&format!("let x{i} = \"s\"; // c\n"));
            }
        }
        let p = file(&dir, "colour.rs", s.as_bytes());
        let syntax = crate::preview::syntax_for(&p).unwrap();
        let set = two_face::syntax::extra_newlines();
        let theme = crate::preview::theme(false);
        let ix = index(&p, MAX_BYTES);
        let all: Vec<String> = ix.read(&p, 0, ix.lines).unwrap();
        // As a preview does: it reads the lines `lead` asks for, and hands over their text.
        let colour = |c: &mut Colours, set: &SyntaxSet, from: usize, lines: &[String]| {
            let lead = c.lead(from)?;
            c.colour(set, (lead.start, &all[lead]), lines, from)
        };
        let new = || Colours::new(syntax.clone(), theme);
        let mut top = new();
        let whole = colour(&mut top, &set, 0, &all).unwrap();
        for from in [0usize, 255, 256, 260, 1700, 2990] {
            let window = ix.read(&p, from, 40).unwrap();
            let mut c = new();
            let got = loop {
                if let Some(got) = colour(&mut c, &set, from, &window) {
                    break got;
                }
            };
            assert_eq!(got, whole[from..from + window.len()], "from {from}");
            // Reusing states made by the whole pass gives the same, also with the grammars read
            // again (the colouring thread drops them when idle and the saved states stay).
            let again = colour(&mut top, &set, from, &window).unwrap();
            assert_eq!(again, got);
            let reread = two_face::syntax::extra_newlines();
            let again = colour(&mut top, &reread, from, &window).unwrap();
            assert_eq!(again, got, "from {from}, grammars read again");
        }
    }
}
