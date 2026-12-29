//! Text as cells of a terminal: what each character takes, and names that read right to left.
//!
//! Terminals disagree on Hebrew and Arabic. Windows Terminal puts every character where it comes
//! in the text, so a Hebrew name reads backwards; GNOME's reorders each line by itself, which
//! moves a row's columns about ("Documents/דוחות   180 KB" shows the size inside the folder).
//! So names are put in reading order here, and the terminal is told to leave lines as they are
//! (`screen::KEEP_ORDER`).

use appcore::{data, fit};
use std::ops::Range;
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// What a reader takes for one character, where it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glyph {
    pub text: String,
    /// The bytes of the text it stands for.
    pub at: Range<usize>,
    pub rtl: bool,
}

impl Glyph {
    pub fn width(&self) -> usize {
        width(&self.text)
    }
}

/// The cells `s` takes.
pub fn width(s: &str) -> usize {
    s.graphemes(true).map(|g| g.width().min(2)).sum()
}

fn room(s: &str) -> f32 {
    width(s) as f32
}

/// The characters of `s` from left to right as they are read. The line runs in the direction
/// `level` gives, or else in that of its first letter.
pub fn visual(s: &str, level: Option<Level>) -> Vec<Glyph> {
    let glyph = |from: usize, (i, g): (usize, &str), rtl: bool| Glyph {
        text: if rtl { mirrored(g) } else { g.to_string() },
        at: from + i..from + i + g.len(),
        rtl,
    };
    if !data::has_rtl(s) && !level.is_some_and(|l| l.is_rtl()) {
        return s
            .grapheme_indices(true)
            .map(|g| glyph(0, g, false))
            .collect();
    }
    let info = BidiInfo::new(s, level);
    let mut out = Vec::new();
    // Shown text has no line breaks, so this is one paragraph as a rule.
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for run in runs {
            let rtl = levels[run.start].is_rtl();
            let mut glyphs: Vec<Glyph> = s[run.clone()]
                .grapheme_indices(true)
                .map(|g| glyph(run.start, g, rtl))
                .collect();
            if rtl {
                glyphs.reverse();
            }
            out.extend(glyphs);
        }
    }
    out
}

/// The direction a line of text runs in: that of its first letter.
pub fn direction(line: &str) -> Level {
    match line.chars().find(|c| c.is_alphabetic()) {
        Some(c) if data::is_rtl(c) => Level::rtl(),
        _ => Level::ltr(),
    }
}

/// `line` in parts that each fit `cells`, broken after a space where there is one.
pub fn wrapped(line: &str, cells: usize) -> impl Iterator<Item = &str> {
    let mut rest = Some(line);
    std::iter::from_fn(move || {
        let left = rest?;
        let (mut wide, mut space) = (0, None);
        for (i, g) in left.grapheme_indices(true) {
            wide += width(g);
            // A space may stand past the end: nothing of it shows.
            if g == " " {
                space = Some(i + 1);
            } else if wide > cells && i > 0 {
                let (part, after) = left.split_at(space.unwrap_or(i));
                rest = Some(after);
                return Some(part.trim_end());
            }
        }
        rest = None;
        Some(left)
    })
}

/// A bracket as it is drawn inside text that reads right to left.
fn mirrored(g: &str) -> String {
    match g {
        "(" => ")",
        ")" => "(",
        "[" => "]",
        "]" => "[",
        "{" => "}",
        "}" => "{",
        "<" => ">",
        ">" => "<",
        "«" => "»",
        "»" => "«",
        g => g,
    }
    .to_string()
}

/// A name cut to `cells`, in reading order, each character with whether it matched. The stem
/// reads in its own direction and the extension follows at the right end, as in the window
/// (`data::name_shown`).
pub fn name(name: &str, hits: &[(usize, usize)], cells: usize) -> Vec<(Glyph, bool)> {
    let mut cut = String::new();
    let mut marked: Vec<Range<usize>> = Vec::new();
    for p in fit::name_in(name, hits, cells as f32, room) {
        let from = cut.len();
        cut.push_str(&p.text);
        if p.hit {
            marked.push(from..cut.len());
        }
    }
    let stem = match data::has_rtl(&cut) {
        true => data::extension_at(&cut).unwrap_or(cut.len()),
        false => cut.len(),
    };
    let ext = visual(&cut[stem..], None).into_iter().map(|g| Glyph {
        at: g.at.start + stem..g.at.end + stem,
        ..g
    });
    visual(&cut[..stem], None)
        .into_iter()
        .chain(ext)
        .map(|g| {
            let hit = marked.iter().any(|m| m.contains(&g.at.start));
            (g, hit)
        })
        .collect()
}

/// A folder cut to `cells`: its parts from left to right, each read in its own direction.
pub fn folder(folder: &str, cells: usize) -> String {
    let cut = fit::folder_in(folder, cells as f32, room);
    if !data::has_rtl(&cut) {
        return cut;
    }
    cut.split_inclusive(['/', '\\'])
        .flat_map(|part| {
            let end = part.trim_end_matches(['/', '\\']).len();
            let name = visual(&part[..end], None).into_iter().map(|g| g.text);
            name.chain([part[end..].to_string()])
        })
        .collect()
}

/// The column of the line's left edge that a caret before byte `at` of the text stands at, in
/// `glyphs` as `visual` gave them. It stands where the character before it ends.
pub fn caret(glyphs: &[Glyph], at: usize) -> usize {
    let mut x = 0;
    let mut first = None;
    for g in glyphs {
        let after = x + g.width();
        if g.at.end == at {
            return if g.rtl { x } else { after };
        }
        if g.at.start == 0 {
            first = Some(if g.rtl { after } else { x });
        }
        x = after;
    }
    first.unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(glyphs: impl IntoIterator<Item = Glyph>) -> String {
        glyphs.into_iter().map(|g| g.text).collect()
    }

    fn shown(s: &str, hits: &[(usize, usize)], cells: usize) -> (String, String) {
        let all = name(s, hits, cells);
        let hit = all.iter().filter(|(_, hit)| *hit).map(|(g, _)| g.clone());
        let hit = read(hit);
        (read(all.into_iter().map(|(g, _)| g)), hit)
    }

    #[test]
    fn a_hebrew_name_reads_from_the_right_and_keeps_its_extension_at_the_end() {
        // Written out by character, as an editor would reorder the letters themselves.
        let (shin, lamed, mem) = ('ש', 'ל', 'ם');
        let name: String = [shin, lamed, mem, ' ', '2', '0', '.', 't', 'x', 't']
            .iter()
            .collect();
        let want: String = ['2', '0', ' ', mem, lamed, shin, '.', 't', 'x', 't']
            .iter()
            .collect();
        assert_eq!(shown(&name, &[(0, 4)], 40).0, want);
        // The match is of the first two letters, which show at the right.
        let two: String = [lamed, shin].iter().collect();
        assert_eq!(shown(&name, &[(0, 4)], 40).1, two);
        assert_eq!(
            shown("a (b).txt", &[(3, 4)], 40),
            ("a (b).txt".into(), "b".into())
        );
    }

    #[test]
    fn brackets_turn_round_inside_hebrew() {
        let (a, b) = ('א', 'ב');
        let s: String = [a, ' ', '(', b, ')'].iter().collect();
        let want: String = ['(', b, ')', ' ', a].iter().collect();
        assert_eq!(read(visual(&s, None)), want);
    }

    #[test]
    fn a_folder_keeps_the_order_of_its_parts() {
        let (a, b, c) = ('א', 'ב', 'ג');
        let s: String = [a, b, '/', b, c, '/', 'x'].iter().collect();
        let want: String = [b, a, '/', c, b, '/', 'x'].iter().collect();
        assert_eq!(folder(&s, 40), want);
        assert_eq!(folder("Documents/Reports/2026", 17), "Documents/…/2026");
    }

    #[test]
    fn what_is_cut_fits_its_cells() {
        for s in [
            "日本語の長い名前のファイル.txt",
            "report 2026 final final.docx",
            "a.b",
        ] {
            for cells in 8..40 {
                let w: usize = name(s, &[], cells).iter().map(|(g, _)| g.width()).sum();
                assert!(w <= cells, "{s} in {cells} took {w}");
            }
        }
    }

    #[test]
    fn a_long_line_breaks_at_spaces_and_loses_no_letter() {
        let parts = |s, cells| wrapped(s, cells).collect::<Vec<_>>();
        assert_eq!(parts("", 5), [""]);
        assert_eq!(parts("one two three", 7), ["one two", "three"]);
        assert_eq!(parts("one two three", 5), ["one", "two", "three"]);
        assert_eq!(parts("abcdefgh ij", 3), ["abc", "def", "gh", "ij"]);
        assert_eq!(parts("日本語", 1), ["日", "本", "語"]);
    }

    #[test]
    fn the_caret_follows_what_was_typed() {
        let at = |s: &str, i| caret(&visual(s, Some(Level::ltr())), i);
        assert_eq!((at("", 0), at("abc", 0), at("abc", 3)), (0, 0, 3));
        // Hebrew grows to the left: after each letter the caret is at its left.
        assert_eq!((at("אב", 0), at("אב", 2), at("אב", 4)), (2, 1, 0));
        // After Latin, a Hebrew word starts where the Latin ends.
        assert_eq!((at("a אב", 2), at("a אב", 6)), (2, 2));
    }
}
