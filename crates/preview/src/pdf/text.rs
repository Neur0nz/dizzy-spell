//! Where the text of a page is, to mark words on its picture: the page run through hayro's
//! interpreter as for drawing it, but for a device that only takes down each glyph's character
//! and the box it is in. What is a line, a word's end and the reading order of a right-to-left
//! line is told as search inside files tells it (`content::pdf`), so that what it found is
//! found here.

use std::ops::Range;

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::kurbo::{Affine, BezPath, Point, Rect};
use hayro::hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image,
    ImageDrawProps, InterpreterCache, InterpreterSettings, SoftMask,
};
use hayro::hayro_syntax::page::Page;

use super::{fonts, Document};
use crate::{Error, Result};

/// The glyphs' units in an em.
const EM: f64 = 1000.0;
/// How far a glyph's box reaches over and under its baseline: about as most fonts have it.
const ASCENT: f64 = 0.86;
const DESCENT: f64 = 0.24;
/// The most bytes of text taken down of one page.
const MOST: usize = 1 << 20;

/// A page's text in reading order, a line ended by `\n`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PageText {
    pub text: String,
    /// Where each glyph's text starts in `text`, and its box.
    glyphs: Vec<(usize, Spot)>,
    lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq)]
struct Line {
    /// Where it is in the text, without its `\n`, and which glyphs are its.
    text: Range<usize>,
    glyphs: Range<usize>,
    /// The box around it.
    spot: Spot,
}

/// A box on a page, in parts of the page's width and height: 0 to 1 from the left and the top.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl PageText {
    /// About how many bytes it holds.
    pub fn weight(&self) -> usize {
        self.text.len() + size_of_val(&*self.glyphs) + size_of_val(&*self.lines)
    }

    /// Where the text ends, but for the last line's `\n`.
    pub fn end(&self) -> usize {
        self.text.trim_end_matches('\n').len()
    }

    /// Where in `text` the line is that `at` is in or at an end of, without its `\n`.
    pub fn line(&self, at: usize) -> Range<usize> {
        let i = self.lines.partition_point(|l| l.text.end < at);
        self.lines.get(i).map_or(at..at, |l| l.text.clone())
    }

    /// Whether a place on the page is on a line of text.
    pub fn is_over(&self, x: f32, y: f32) -> bool {
        self.lines.iter().any(|l| l.spot.off(x, y) == (0.0, 0.0))
    }

    /// The place between two letters of `text`, or at a line's end, that is nearest to one on the
    /// page. None on a page without text.
    pub fn nearest(&self, x: f32, y: f32) -> Option<usize> {
        let near = |of: &dyn Fn(&Line) -> f32, lines: &dyn Fn(&&Line) -> bool| {
            let lines = self.lines.iter().filter(lines);
            // Of two that lie over each other the lower one, or the one whose middle is nearer: a
            // watermark's box is most of the page.
            let edge = |l: &Line| (l.spot.y + l.spot.height / 2.0 - y).abs() + l.spot.height / 2.0;
            lines.min_by(|a, b| {
                let by = of(a).total_cmp(&of(b));
                by.then(edge(a).total_cmp(&edge(b)))
            })
        };
        // In parts of the page's width and height, near enough to each other for this.
        let far = |l: &Line| {
            let (dx, dy) = l.spot.off(x, y);
            dx.hypot(dy)
        };
        let nearest = near(&far, &|_| true)?.spot;
        // Beyond the end of a short line that one is meant, though the lines over and under it
        // are nearer. A line in the next column, or up the page's side, is not.
        let beside = |l: &&Line| {
            let (from, to) = (l.spot.x, l.spot.x + l.spot.width);
            let column = from < nearest.x + nearest.width && to > nearest.x;
            column && l.spot.off(x, y).1 == 0.0
        };
        let line = near(&|l| l.spot.off(x, y).0, &beside).or(near(&far, &|_| true))?;
        let off = |i: usize| {
            let (dx, dy) = self.glyphs[i].1.off(x, y);
            dx + dy
        };
        // Some stand for no letter.
        let glyphs = line
            .glyphs
            .clone()
            .filter(|&i| self.ends(i) > self.glyphs[i].0);
        let glyph = glyphs.min_by(|&a, &b| off(a).total_cmp(&off(b)))?;
        let (from, spot) = self.glyphs[glyph];
        let first = self.text[from..].chars().next()?;
        let past = x > spot.x + spot.width / 2.0;
        Some(if past != rtl(first) {
            self.ends(glyph)
        } else {
            from
        })
    }

    /// Where the text of glyph `i` ends. A word's end that no glyph stands for is not its.
    fn ends(&self, i: usize) -> usize {
        let from = self.glyphs[i].0;
        let next = self.glyphs.get(i + 1).map_or(self.text.len(), |g| g.0);
        let own = self.text[from..next].split('\n').next().unwrap_or_default();
        let first = own.chars().next().map_or(0, char::len_utf8);
        from + own.trim_end_matches(' ').len().max(first)
    }

    /// The boxes of `text[from..to]`: one for each line it is in.
    pub fn spots(&self, from: usize, to: usize) -> Vec<Spot> {
        let after = self.glyphs.partition_point(|g| g.0 <= from);
        // The one before that, where it goes on past there.
        let before = after.checked_sub(1).filter(|&i| self.ends(i) > from);
        let first = before.unwrap_or(after);
        let end = self.glyphs.partition_point(|g| g.0 < to);
        let mut spots: Vec<Spot> = Vec::new();
        let mut last = 0;
        for &(at, spot) in &self.glyphs[first.min(end)..end] {
            let same_line = !self.text[last..at.max(last)].contains('\n');
            match spots.last_mut().filter(|_| same_line) {
                Some(whole) => *whole = whole.with(spot),
                None => spots.push(spot),
            }
            last = at;
        }
        spots
    }
}

impl Spot {
    /// How far a place is from it, across and down.
    fn off(self, x: f32, y: f32) -> (f32, f32) {
        let off = |at: f32, from: f32, len: f32| (from - at).max(at - from - len).max(0.0);
        (off(x, self.x, self.width), off(y, self.y, self.height))
    }

    /// The box around both.
    fn with(self, o: Spot) -> Spot {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Spot {
            x,
            y,
            width: (self.x + self.width).max(o.x + o.width) - x,
            height: (self.y + self.height).max(o.y + o.height) - y,
        }
    }
}

impl Document {
    /// The text of a page, and where on it each part is.
    pub fn text(&self, page: usize) -> Result<PageText> {
        crate::guarded(|| {
            let pages = self.pdf.pages();
            let p: &Page<'_> = pages
                .get(page)
                .ok_or_else(|| Error::Broken(format!("no page {}", page + 1)))?;
            let (width, height) = p.render_dimensions();
            let shown = Rect::new(0.0, 0.0, width.into(), height.into());
            let settings = InterpreterSettings {
                font_resolver: fonts::resolver(),
                ..InterpreterSettings::default()
            };
            let to_page = Affine::new(p.initial_transform(true).as_coeffs());
            let cache = InterpreterCache::new();
            let mut context = Context::new(to_page, shown, &cache, p.xref(), settings);
            let mut lines = Lines::new(shown);
            interpret_page(p, &mut context, &mut lines);
            lines.end_line();
            Ok(lines.out)
        })
    }
}

/// Glyphs in the order the page draws them, gathered into lines.
struct Lines {
    page: Rect,
    out: PageText,
    line: Vec<Letter>,
    /// The direction the line is written in, its baseline and its font size.
    of: Option<((f64, f64), f64, f64)>,
    /// Where the last glyph's advance ended, along the line.
    end: f64,
    /// Whether the last string of more than one glyph was (`stretched`).
    stretched: bool,
}

/// A glyph on the page.
struct Placed {
    /// From its units to the page's.
    at: Affine,
    /// The direction it is written in.
    own: (f64, f64),
    /// An em along that direction, and across it: the font size.
    em: f64,
    size: f64,
    /// In its units.
    advance: f64,
    text: Option<BfString>,
}

impl Placed {
    fn of(at: Affine, glyph: &Glyph<'_>) -> Option<Placed> {
        let origin = at * Point::ZERO;
        let ahead = at * Point::new(EM, 0.0) - origin;
        let up = at * Point::new(0.0, EM) - origin;
        let (em, size) = (ahead.hypot(), up.hypot());
        let drawn = em > 0.0 && size > 0.0 && em.is_finite() && size.is_finite();
        let advance = match glyph {
            Glyph::Outline(g) => g.advance_width(),
            Glyph::Type3(g) => g.advance_width(),
        };
        drawn.then(|| Placed {
            at,
            own: (ahead.x / em, ahead.y / em),
            em,
            size,
            advance: advance.unwrap_or(0.0).into(),
            text: glyph.as_unicode(),
        })
    }

    fn origin(&self) -> Point {
        self.at * Point::ZERO
    }
}

/// Whether the glyphs of a string are stretched to their advances, as hayro does with those of a
/// font that stands in for one the file does not embed. Their advances are not, so an em is then
/// as wide as high. Told by which of the two brings the string's last glyph to where it is.
fn stretched(string: &[Placed]) -> bool {
    let [first, .., last] = string else {
        return false;
    };
    let came = (last.origin() - first.origin()).hypot();
    let off = |em: fn(&Placed) -> f64| {
        let before = &string[..string.len() - 1];
        let sum: f64 = before.iter().map(|g| g.advance / EM * em(g)).sum();
        (came - sum).abs()
    };
    off(|g| g.size) < off(|g| g.em)
}

struct Letter {
    text: BfString,
    /// None for a word's end that no glyph stands for.
    spot: Option<Spot>,
}

impl Letter {
    fn first(&self) -> char {
        match &self.text {
            BfString::Char(c) => *c,
            BfString::String(s) => s.chars().next().unwrap_or(' '),
        }
    }
}

impl Lines {
    fn new(page: Rect) -> Lines {
        Lines {
            page,
            out: PageText::default(),
            line: Vec::new(),
            of: None,
            end: 0.0,
            stretched: false,
        }
    }

    /// A string's glyphs. A line goes on in the next string that starts on its baseline, within
    /// half the font size, and is written in its direction.
    fn string(&mut self, glyphs: &GlyphRun<'_, '_>, to_page: Affine) {
        let glyphs = glyphs.glyphs().iter();
        let placed = glyphs.filter_map(|g| Placed::of(to_page * g.transform(), g));
        let placed: Vec<Placed> = placed.collect();
        if placed.len() > 1 {
            self.stretched = stretched(&placed);
        }
        for (i, glyph) in placed.into_iter().enumerate() {
            if self.out.text.len() + self.line.len() > MOST {
                return;
            }
            let (own, size, origin) = (glyph.own, glyph.size, glyph.origin());
            let goes_on = self.of.is_some_and(|(d, base, size)| {
                d.0 * own.0 + d.1 * own.1 > 0.998 && (across(d, origin) - base).abs() <= size * 0.5
            });
            if i == 0 && !goes_on {
                self.end_line();
                self.of = Some((own, across(own, origin), size));
            }
            let Some((d, ..)) = self.of else { continue };
            let from = origin.x * d.0 + origin.y * d.1;
            let gap = from - self.end;
            if !self.line.is_empty() && (gap > size * 0.15 || gap < size * -3.0) {
                self.line.push(Letter {
                    text: BfString::Char(' '),
                    spot: None,
                });
            }
            let wide = if self.stretched { size / glyph.em } else { 1.0 };
            let advance = glyph.advance * wide;
            self.end = from + advance / EM * glyph.em;
            let place = Rect::new(0.0, -DESCENT * EM, advance, ASCENT * EM);
            let spot = self.spot(glyph.at.transform_rect_bbox(place));
            if let Some(text) = glyph.text {
                self.line.push(Letter {
                    text,
                    spot: Some(spot),
                });
            }
        }
    }

    fn spot(&self, r: Rect) -> Spot {
        let (w, h) = (self.page.width(), self.page.height());
        Spot {
            x: (r.x0 / w) as f32,
            y: (r.y0 / h) as f32,
            width: (r.width() / w) as f32,
            height: (r.height() / h) as f32,
        }
    }

    fn end_line(&mut self) {
        if self.line.iter().any(|l| rtl(l.first())) {
            reading_order(&mut self.line);
        }
        let out = &mut self.out;
        let any = !self.line.is_empty();
        let (from, first) = (out.text.len(), out.glyphs.len());
        for letter in self.line.drain(..) {
            if let Some(spot) = letter.spot {
                out.glyphs.push((out.text.len(), spot));
            }
            match letter.text {
                BfString::Char(c) => out.text.push(c),
                BfString::String(s) => out.text.push_str(&s),
            }
        }
        let spots = out.glyphs[first..].iter().map(|g| g.1);
        if let Some(spot) = spots.reduce(Spot::with) {
            out.lines.push(Line {
                text: from..out.text.len(),
                glyphs: first..out.glyphs.len(),
                spot,
            });
        }
        if any {
            out.text.push('\n');
        }
        self.of = None;
    }
}

/// How far `at` is from the line through the page's corner in the direction `d`.
fn across(d: (f64, f64), at: Point) -> f64 {
    at.y * d.0 - at.x * d.1
}

fn rtl(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}')
}

/// A line as it stands on the page in reading order: turned round, then each left-to-right run
/// in it (letters and digits with the punctuation inside numbers, dates and paths) turned back.
fn reading_order(line: &mut [Letter]) {
    line.reverse();
    let word = |l: &Letter| !rtl(l.first()) && l.first().is_alphanumeric();
    let inner = |l: &Letter| word(l) || ".,:-/".contains(l.first());
    let mut i = 0;
    while i < line.len() {
        if !word(&line[i]) {
            i += 1;
            continue;
        }
        let mut j = i + line[i..].iter().take_while(|l| inner(l)).count();
        // Punctuation after the run belongs to what follows it.
        while !word(&line[j - 1]) {
            j -= 1;
        }
        line[i..j].reverse();
        i = j;
    }
}

impl<'a> Device<'a> for Lines {
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        // Text drawn invisibly too: over a scan it is what was recognized.
        self.string(run, props.transform);
    }

    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::tests::sample;

    /// The text of a letter page that draws `content` in Helvetica as /F1, and as /F2 with codes
    /// 1 to 4 for ם ו ל ש.
    fn read(content: &str) -> PageText {
        let cmap = "begincmap 1 begincodespacerange <00> <FF> endcodespacerange \
                    4 beginbfchar <01> <05DD> <02> <05D5> <03> <05DC> <04> <05E9> endbfchar endcmap";
        let fonts = "/MediaBox [0 0 612 792] /Resources << /Font << \
             /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> \
             /F2 << /Type /Font /Subtype /Type1 /BaseFont /Shalom /ToUnicode 9 0 R \
             /FirstChar 1 /LastChar 4 /Widths [500 500 500 500] >> >> >>";
        let file = String::from_utf8(sample(1)).unwrap();
        let file = file.replace("/MediaBox [0 0 612 792]", fonts);
        let file = file.replace("0 0 0 rg 100 100 200 50 re f", content);
        let map = format!(
            "9 0 obj\n<< /Length {} >>\nstream\n{cmap}\nendstream\nendobj\nxref",
            cmap.len()
        );
        // hayro mends the offsets and lengths, as those of damaged files.
        let file = file.replacen("xref", &map, 1);
        let doc = Document::from_bytes(file.into_bytes()).unwrap();
        doc.text(0).unwrap()
    }

    #[test]
    fn words_are_where_they_are_drawn() {
        let page = read(
            "BT /F1 12 Tf 72 700 Td [(Hel)20(lo)-300(world)] TJ ET \
             BT /F1 12 Tf 72 680 Td (second line) Tj ET",
        );
        assert_eq!(page.text, "Hello world\nsecond line\n");
        let of = |word: &str| {
            let at = page.text.find(word).unwrap();
            page.spots(at, at + word.len())
        };
        let (hello, world) = (of("Hello"), of("world"));
        assert_eq!((hello.len(), world.len()), (1, 1));
        let near = |a: f32, b: f32| (a - b).abs() < 0.002;
        assert!(near(hello[0].x, 72.0 / 612.0), "{hello:?}");
        assert!(world[0].x > hello[0].x + hello[0].width, "{world:?}");
        // The baseline, 92 points from the top, is in it, and the box is about a line high.
        let (top, bottom) = (hello[0].y, hello[0].y + hello[0].height);
        assert!(top < 88.0 / 792.0 && bottom > 92.0 / 792.0, "{hello:?}");
        assert!(near(hello[0].height, 1.1 * 12.0 / 792.0), "{hello:?}");
        // Over two lines, a box in each.
        let both = of("world\nsecond");
        assert_eq!(both.len(), 2);
        assert_eq!(both[0], world[0]);
        assert!(both[1].y > both[0].y);
        assert_eq!(page.spots(0, 0), []);
        // From a line's end, or a word's, on: nothing of the letter before it.
        assert_eq!(page.spots(11, 18), of("second"));
        assert_eq!(page.spots(5, 11), of("world"));
        assert_eq!(page.spots(11, 12), []);
    }

    #[test]
    fn hebrew_drawn_as_it_stands_reads_in_order() {
        let page = read("BT /F2 12 Tf 72 700 Td <01020304> Tj ET");
        assert_eq!(page.text, "שלום\n");
        // Its first letter is the rightmost.
        let (shin, lamed) = (page.spots(0, 2)[0], page.spots(2, 4)[0]);
        assert!(shin.x > lamed.x, "{shin:?} {lamed:?}");
    }

    /// Either half of a letter's box is the place before it or after it in reading order.
    #[test]
    fn a_place_on_the_page_is_one_in_the_text() {
        let page = read(
            "BT /F1 12 Tf 72 700 Td [(Hel)20(lo)-300(world)] TJ ET \
             BT /F1 12 Tf 72 686 Td (end) Tj ET \
             BT /F2 12 Tf 72 640 Td <01020304> Tj ET \
             BT /F1 12 Tf 330 693 Td (beside) Tj ET \
             BT /F1 12 Tf 0 1 -1 0 40 500 Tm (upwards and on along the side) Tj ET",
        );
        assert_eq!(
            page.text,
            "Hello world\nend\nשלום\nbeside\nupwards and on along the side\n"
        );
        assert_eq!(page.end(), page.text.len() - 1);
        let level = page.text.find("upwards").unwrap();
        let letters = page.text[..level].char_indices();
        for (at, c) in letters.filter(|(_, c)| c.is_alphabetic()) {
            let spot = page.spots(at, at + c.len_utf8())[0];
            let half = |part: f32| {
                let y = spot.y + spot.height / 2.0;
                page.nearest(spot.x + spot.width * part, y).unwrap()
            };
            let ends = (at, at + c.len_utf8());
            let ends = if rtl(c) { (ends.1, ends.0) } else { ends };
            assert_eq!((half(0.2), half(0.8)), ends, "{c} at {at}");
        }
        let at = |x: f32, y: f32| page.nearest(x / 612.0, y / 792.0).unwrap();
        // Beside a line it is that line's end, in the gap to the next still one of the two, and
        // between two lines not one in the next column.
        assert_eq!((at(200.0, 104.0), at(60.0, 104.0)), (15, 12));
        assert!(at(74.0, 97.0) <= 13, "{}", at(74.0, 97.0));
        assert_eq!(at(600.0, 99.0), level - 1);
        // Nor, in a wider gap, the text up the side.
        assert_eq!((at(72.0, 125.0), at(72.0, 140.0)), (12, 22 + 2));
        assert_eq!((at(0.0, 0.0), at(80.0, 170.0)), (0, 22));
        assert_eq!(
            (page.line(0), page.line(11), page.line(12)),
            (0..11, 0..11, 12..15)
        );
        assert!(page.is_over(80.0 / 612.0, 90.0 / 792.0));
        assert!(!page.is_over(80.0 / 612.0, 300.0 / 792.0));
        assert_eq!(read("").nearest(0.5, 0.5), None);
        // Over a watermark, drawn first and across the page, the line itself.
        let page = read(
            "BT /F1 90 Tf 0.7 0.7 -0.7 0.7 60 550 Tm (DRAFT) Tj ET \
             BT /F1 12 Tf 72 686 Td (body) Tj ET",
        );
        assert_eq!(page.text, "DRAFT\nbody\n");
        assert_eq!(page.nearest(73.0 / 612.0, 102.0 / 792.0), Some(6));
    }

    /// On a page turned on its side, the boxes are where the words show.
    #[test]
    fn text_up_the_side_of_a_page_is_one_line() {
        let page = read("BT /F1 12 Tf 0 1 -1 0 100 200 Tm (upwards) Tj ET");
        assert_eq!(page.text, "upwards\n");
        let spot = page.spots(0, 7)[0];
        assert!(spot.height * 792.0 > spot.width * 612.0 * 2.0, "{spot:?}");
    }
}
