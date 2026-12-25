//! A PDF's text: a walk over each page's content ([`walk`]) gathers the glyphs' Unicode values
//! into lines. hayro-syntax reads the file and its content streams, and [`font`] says what the
//! codes in them mean.
//!
//! - **Lines** break between strings, where the baseline moves by more than half the font size,
//!   or turns. Where a glyph is, is told along the direction its text is written in and across
//!   it, so text up the side of a page or in columns reads as other text does.
//! - **Word breaks** come from the gap between where the previous glyph's advance ends (the
//!   PDF's own width tables, as pdftotext uses) and where the next glyph starts. TeX's PDFs
//!   draw no space glyphs, so without this their words run together. On 402 of the pdf.js
//!   test files (2026-12-07) it took recall against pdftotext from 0.77 to 0.96.
//! - **Right-to-left lines** (Hebrew, Arabic) are usually stored in visual order. A line
//!   holding right-to-left letters is reversed, then each left-to-right run in it (digits,
//!   Latin words) is turned back. That read all 20 LibreOffice Hebrew test PDFs in reading
//!   order, as MuPDF, pdfium and pdftotext do.
//! - **Fonts** a PDF does not embed need nothing from the system: only the glyphs' codes and
//!   widths matter here, never their shapes.
//! - **Chinese, Japanese and Korean** fonts often come without a Unicode map. When their glyph
//!   numbers are those of one of Adobe's collections, the collection's map gives the text.
//!
//! - **Scanned pages** are pictures, with little or no text: they are told apart here, and read by
//!   whoever is given to do so (`crates/ocr`).
//!
//! Measured 2026-12-23 with one helper: 0.4 ms a file on 1,500 office PDFs, 0.8 ms on the 881
//! pdf.js test files. Of the words that pdftotext finds, it found all in the office PDFs and
//! 0.959 in the others, leaving out one file of rotated words, which pdftotext cuts up.

pub use hayro_syntax::PdfData;
use hayro_syntax::{LoadPdfError, Pdf};

use crate::{Refusal, Sink};

mod font;
mod images;
mod letters;
mod ops;
mod stream;
mod walk;

use font::{Font, Known, Text};
use walk::Run;

pub use images::read_without as read_without_images;

/// Adds the text of the PDF whose bytes are `file` to `out`. Those of its images are not looked
/// at, and may be missing ([`read_without_images`]). `scan` gives the text of a page that is a
/// picture, by its number, or `None` where it does not read it.
pub fn text(
    file: impl Into<PdfData>,
    scan: &mut dyn FnMut(usize) -> Option<String>,
    out: &mut Sink,
) -> Result<(), Refusal> {
    let pdf = Pdf::new(file).map_err(|e| match e {
        LoadPdfError::Decryption(_) => Refusal::Encrypted,
        LoadPdfError::Invalid => Refusal::Broken("not a PDF, or damaged".into()),
    })?;
    walk::pages(&pdf, scan, &mut Lines::new(out));
    Ok(())
}

/// Glyphs in the order the page draws them, gathered into lines.
struct Lines<'o> {
    out: &'o mut Sink,
    line: Line,
    /// Where the previous glyph's advance ended, along the line. Infinite at the start of one.
    end: f64,
    /// The direction the current line is written in: one unit of it, on the page.
    direction: (f64, f64),
    /// The current line's baseline and font size.
    baseline: Option<(f64, f64)>,
    /// A right-to-left line's characters, while they are put in order.
    turned: Vec<char>,
}

/// The line being gathered.
#[derive(Default)]
struct Line {
    text: String,
    /// Holds right-to-left letters.
    rtl: bool,
}

impl Line {
    #[inline]
    fn push(&mut self, c: char) {
        self.rtl |= rtl(c);
        self.text.push(c);
    }

    fn push_str(&mut self, s: &str) {
        self.rtl |= s.chars().any(rtl);
        self.text.push_str(s);
    }
}

impl<'o> Lines<'o> {
    fn new(out: &'o mut Sink) -> Self {
        Lines {
            out,
            line: Line::default(),
            end: f64::INFINITY,
            direction: (1.0, 0.0),
            baseline: None,
            turned: Vec::new(),
        }
    }

    /// No more text is wanted.
    fn full(&self) -> bool {
        self.out.full() || self.line.text.len() > self.out.room()
    }

    /// Whether a string goes on the current line that is written towards `own` from the place `at`
    /// on the page: its baseline is the line's within half the font size, and the two directions
    /// are nearly one, as those of a scan's words are.
    ///
    /// Asked for each string and not for its glyphs: slightly turned from the line, a long one
    /// would leave it in the middle of a word.
    fn goes_on(&self, own: (f64, f64), at: (f64, f64)) -> bool {
        let d = self.direction;
        self.baseline.is_some_and(|(base, size)| {
            d.0 * own.0 + d.1 * own.1 > 0.998 && (across(d, at) - base).abs() <= size * 0.5
        })
    }

    /// Ends the current line, and starts one with text written towards `own` from the place `at`
    /// on the page, in a font of `size`.
    fn start(&mut self, own: (f64, f64), at: (f64, f64), size: f64) {
        self.flush();
        self.direction = own;
        self.baseline = Some((across(own, at), size));
    }

    /// Whether a word ends before a glyph at `x`: after a gap over 0.15 em from the previous
    /// glyph's advance, or a jump back over more than accents and kerning do, to other text.
    #[inline]
    fn breaks(&self, x: f64, size: f64) -> bool {
        let gap = x - self.end;
        gap > size * 0.15 || gap < size * -3.0
    }

    #[cold]
    fn word_break(&mut self) {
        if !matches!(self.line.text.as_bytes().last(), None | Some(b' ')) {
            self.line.text.push(' ');
        }
    }

    /// A glyph from `x` to `end`, in a font of `size`.
    fn glyph(&mut self, x: f64, size: f64, end: f64, text: Text<'_>) {
        if self.breaks(x, size) {
            self.word_break();
        }
        self.end = end;
        match text {
            Text::Char(c) => self.line.push(c),
            // Nothing is gained past the limit, and a font may give a long text for each byte.
            Text::String(s) if !self.full() => self.line.push_str(s),
            _ => {}
        }
    }

    /// The glyphs of a string that need nothing special, up to the first that does: codes met
    /// before that have a width and stand for one character. `pen` moves on by what they take,
    /// and the number of their bytes is returned.
    ///
    /// The same as [`Lines::glyph`] for each, and nearly all text comes this way.
    fn run(
        &mut self,
        bytes: &[u8],
        font: &Font<'_>,
        known: &Known,
        run: &Run,
        pen: &mut f64,
    ) -> usize {
        let mut at = 0;
        while at < bytes.len() {
            let (code, len) = font.read(bytes, at);
            let Some((advance, c)) = known.plain(code) else {
                break;
            };
            let x = run.at(*pen);
            at += len;
            if self.breaks(x, run.size) {
                self.word_break();
            }
            self.end = x + run.unit * advance as f64;
            self.line.push(c);
            let by = run.step(advance, code == 32 && len == 1);
            *pen += by as f64;
        }
        at
    }

    fn page_end(&mut self) {
        self.flush();
        self.baseline = None;
    }

    /// The text of a page that is a picture, if it was read.
    fn scanned(&mut self, text: Option<String>) {
        match text {
            Some(text) => {
                self.out.push_str(&text);
                self.out.line();
            }
            None => self.out.scans = true,
        }
    }

    /// Ends a line, turning a right-to-left line from visual to reading order.
    fn flush(&mut self) {
        self.end = f64::INFINITY;
        let Line { text, rtl } = &mut self.line;
        if text.is_empty() {
            return;
        }
        if *rtl {
            self.turned.clear();
            self.turned.extend(text.chars());
            reading_order(&mut self.turned);
            text.clear();
            text.extend(&self.turned);
        }
        self.out.push_str(text.trim_end());
        self.out.line();
        text.clear();
        *rtl = false;
    }
}

/// How far the place `at` is from the line through the page's origin in the direction `d`.
fn across(d: (f64, f64), at: (f64, f64)) -> f64 {
    at.1 * d.0 - at.0 * d.1
}

fn rtl(c: char) -> bool {
    matches!(c, '\u{0590}'..='\u{08FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}')
}

/// A visual-order line in reading order: reversed, then each left-to-right run (letters and
/// digits with the punctuation inside numbers, dates and paths) turned back.
fn reading_order(line: &mut [char]) {
    line.reverse();
    let mut i = 0;
    while i < line.len() {
        if !rtl(line[i]) && line[i].is_alphanumeric() {
            let mut j = i;
            while j < line.len()
                && !rtl(line[j])
                && (line[j].is_alphanumeric() || ".,:-/".contains(line[j]))
            {
                j += 1;
            }
            // Punctuation after the run belongs to what follows it.
            while j > i + 1 && !line[j - 1].is_alphanumeric() {
                j -= 1;
            }
            line[i..j].reverse();
            i = j;
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{extract_bytes, Kind, Limits};

    /// A one-page PDF: the given content stream, with Helvetica (not embedded) as /F1 and as
    /// /F2 with a Unicode map that sends codes 1 to 4 to the Hebrew letters ם ו ל ש, 5 to 8 to
    /// Arabic as fonts have it (م and س in their shapes, لا as one shape and as its two letters),
    /// and the font of dictionary `f3` as /F3. Its image is /I.
    fn pdf(content: &str, f3: &str) -> Vec<u8> {
        let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
                    /CMapName /Test def /CMapType 2 def\n\
                    1 begincodespacerange <00> <FF> endcodespacerange\n\
                    8 beginbfchar <01> <05DD> <02> <05D5> <03> <05DC> <04> <05E9>\n\
                    <05> <FEE1> <06> <FEB3> <07> <FEFB> <08> <06440627> endbfchar\n\
                    endcmap CMapName currentdict /CMapResource defineresource pop end end";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << \
             /F1 4 0 R /F2 6 0 R /F3 8 0 R >> /XObject << /I 9 0 R >> >> /Contents 5 0 R >>"
                .to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_string(),
            format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len() + 1
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 7 0 R >>".to_string(),
            format!(
                "<< /Length {} >>\nstream\n{cmap}\nendstream",
                cmap.len() + 1
            ),
            format!("<< /Type /Font {f3} >>"),
            "<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray \
             /BitsPerComponent 8 /Length 1 >>\nstream\n0\nendstream"
                .to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .bytes(),
        );
        out
    }

    fn read(content: &str) -> String {
        read_with(content, "")
    }

    fn read_with(content: &str, f3: &str) -> String {
        let mut out = Sink::new(1 << 20);
        text(pdf(content, f3), &mut |_| None, &mut out).unwrap();
        out.finish().text
    }

    #[test]
    fn words_split_by_kerning_gaps_and_lines_by_baselines() {
        let content = "BT /F1 12 Tf 72 700 Td [(Hel)20(lo)-300(world)] TJ ET\n\
                       BT /F1 12 Tf 72 680 Td (second line) Tj ET";
        let t = read(content);
        assert_eq!(t, "Hello world\nsecond line\n");
    }

    #[test]
    fn hebrew_drawn_in_visual_order_reads_in_order() {
        let content = "BT /F2 12 Tf 72 700 Td <01020304> Tj ET";
        let t = read(content);
        assert_eq!(t, "שלום\n");
    }

    /// Until 2026-12-23 the letters stayed the shapes that no one types, and those of one glyph
    /// were turned round: "سالم".
    #[test]
    fn arabic_shapes_read_as_their_letters_in_order() {
        for lam_alef in ["07", "08"] {
            let t = read(&format!("BT /F2 12 Tf 72 700 Td <05{lam_alef}06> Tj ET"));
            assert_eq!(t, "سلام\n", "{lam_alef}");
        }
    }

    /// Every program that draws a page a cell or a line at a time does it with `cm`; the text of
    /// all of them ran together until 2026-12-23.
    #[test]
    fn text_moved_by_the_page_is_read_where_it_shows() {
        let cell = |x: u32, y: u32, text: &str| {
            format!("q 2 0 0 2 {x} {y} cm BT /F1 6 Tf ({text}) Tj ET Q ")
        };
        let content = cell(72, 700, "Keyboard") + &cell(200, 700, "2") + &cell(72, 686, "Mouse");
        // The rest of the content after an inline image is read by hayro.
        for before in ["", "BI /W 1 /H 1 /CS /G /BPC 8 ID x EI "] {
            assert_eq!(
                read(&(before.to_string() + &content)),
                "Keyboard 2\nMouse\n"
            );
        }
    }

    #[test]
    fn text_written_upwards_is_read_in_its_lines() {
        let content = "BT /F1 12 Tf 0 1 -1 0 300 100 Tm (Rotated caption) Tj \
                       0 1 -1 0 314 100 Tm (second) Tj 0 1 -1 0 314 150 Tm (line) Tj ET";
        assert_eq!(read(content), "Rotated caption\nsecond line\n");
    }

    /// The lines of a page that was scanned at a slant, under a header that was not.
    #[test]
    fn slightly_turned_text_keeps_its_words_whole() {
        let words = "The quick brown fox jumps over the lazy dog and runs along the river";
        for degrees in [0.5f64, 1.0, 3.0] {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let line = |y: u32| {
                format!(
                    "{cos:.5} {sin:.5} {:.5} {cos:.5} 72 {y} Tm ({words}) Tj ",
                    -sin
                )
            };
            let content =
                "BT /F1 10 Tf 72 750 Td (Header) Tj ".to_string() + &line(700) + &line(688);
            let t = read(&(content + "ET"));
            assert_eq!(t, format!("Header\n{words}\n{words}\n"), "{degrees}");
        }
    }

    #[test]
    fn text_written_down_the_page_is_read_in_its_columns() {
        let font = "/Subtype /Type0 /BaseFont /Mincho /Encoding /90ms-RKSJ-V /DescendantFonts \
                    [<< /Type /Font /Subtype /CIDFontType0 /BaseFont /Mincho /CIDSystemInfo << \
                    /Registry (Adobe) /Ordering (Japan1) /Supplement 2 >> >>]";
        let content = "BT /F3 12 Tf 1 0 0 1 300 700 Tm <93FA967B8CEA> Tj \
                       1 0 0 1 280 700 Tm <93FA967B> Tj ET";
        assert_eq!(read_with(content, font), "日本語\n日本\n");
    }

    #[test]
    fn an_empty_string_elsewhere_does_not_end_a_line() {
        let content = "BT /F1 12 Tf 72 700 Td (Hel) Tj 0 1 -1 0 9 9 Tm () Tj \
                       1 0 0 1 90 700 Tm (lo) Tj ET";
        assert_eq!(read(content), "Hello\n");
    }

    /// matplotlib's and TeX's fonts. Their glyphs were taken to be all half an em wide until
    /// 2026-12-23: "S ome me mory".
    #[test]
    fn a_drawn_font_has_the_widths_that_the_pdf_gives() {
        let font = "/Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [.001 0 0 .001 0 0] \
                    /CharProcs << >> /Encoding << /Differences [97 /a /b /c] >> \
                    /FirstChar 97 /LastChar 99 /Widths [1000 1000 1000]";
        let content = "BT /F3 10 Tf 72 700 Td (abc) Tj 34 0 Td (a) Tj ET";
        assert_eq!(read_with(content, font), "abc a\n");
    }

    /// The fonts of the system had other widths than the PDF's: "hom em ade".
    #[test]
    fn a_font_that_is_not_embedded_puts_no_spaces_inside_words() {
        for font in ["Courier", "Times-Roman", "Helvetica-Bold", "Unheard-Of"] {
            let t = read_with(
                "BT /F3 12 Tf 72 700 Td (homemade summer, William) Tj ET",
                &format!("/Subtype /Type1 /BaseFont /{font} /Encoding /WinAnsiEncoding"),
            );
            assert_eq!(t, "homemade summer, William\n", "{font}");
        }
    }

    /// Where a word ends comes from the standard fonts' widths: a W of Helvetica is 0.944 em, so
    /// three of 10 points end 28.32 points on, and a gap of over 1.5 is a word break.
    #[test]
    fn word_breaks_use_the_standard_fonts_widths() {
        let at = |x: f32| {
            read(&format!(
                "BT /F1 10 Tf 1 0 0 1 72 700 Tm (WWW) Tj 1 0 0 1 {x} 700 Tm (ii) Tj ET"
            ))
        };
        assert_eq!(at(72.0 + 28.32 + 1.4), "WWWii\n");
        assert_eq!(at(72.0 + 28.32 + 1.6), "WWW ii\n");
    }

    #[test]
    fn the_pdf_s_own_widths_come_first() {
        let font = "/Subtype /TrueType /BaseFont /Some /Encoding /WinAnsiEncoding \
                    /FirstChar 87 /LastChar 87 /Widths [2000]";
        let content = "BT /F3 10 Tf 72 700 Td (W) Tj 20 0 Td (a) Tj 40 0 Td (b) Tj ET";
        assert_eq!(read_with(content, font), "Wa b\n");
        assert_eq!(read(&content.replace("F3", "F1")), "W a b\n");
    }

    /// Filled and outlined text was read twice until 2026-12-22.
    #[test]
    fn outlined_text_is_read_once() {
        for mode in 0..8 {
            let t = read(&format!("BT /F1 12 Tf {mode} Tr 72 700 Td (Bold) Tj ET"));
            assert_eq!(t, "Bold\n", "mode {mode}");
        }
    }

    /// A font whose glyph numbers are of one of Adobe's collections needs no map of its own.
    #[test]
    fn japanese_reads_by_its_collection() {
        let font = |descriptor: &str| {
            format!(
                "/Subtype /Type0 /BaseFont /Mincho /Encoding /90ms-RKSJ-H /DescendantFonts [<< \
                 /Type /Font /Subtype /CIDFontType0 /BaseFont /Mincho /CIDSystemInfo << \
                 /Registry (Adobe) /Ordering (Japan1) /Supplement 2 >> /FontDescriptor << \
                 /Type /FontDescriptor /FontName /Mincho /Flags 4 {descriptor} >> >>]"
            )
        };
        let content = "BT /F3 12 Tf 72 700 Td <93FA967B8CEA> Tj ET";
        assert_eq!(read_with(content, &font("")), "日本語\n");
        // With the font program in the PDF there was no text until 2026-12-22. Which object
        // holds it does not matter: it is not read.
        assert_eq!(read_with(content, &font("/FontFile3 5 0 R")), "日本語\n");
    }

    #[test]
    fn reading_stops_at_the_limit() {
        let mut out = Sink::new(12);
        let content = "BT /F1 12 Tf 14 TL 72 700 Td (first) Tj T* (second) Tj T* (third) Tj ET";
        text(pdf(content, ""), &mut |_| None, &mut out).unwrap();
        let t = out.finish();
        assert_eq!((t.text.as_str(), t.cut), ("first\nsecond", true));
    }

    #[test]
    fn a_page_that_is_a_picture_is_a_scan() {
        let of = |content: &str| {
            let mut out = Sink::new(1 << 20);
            let mut scan = |page: usize| Some(format!("read {page}"));
            text(pdf(content, ""), &mut scan, &mut out).unwrap();
            assert!(!out.scans);
            let unread = extract_bytes(Kind::Pdf, pdf(content, ""), &Limits::default());
            (out.finish().text, unread.unwrap().scans)
        };
        let words = |n: usize| {
            let line = "(Scanned with a phone.) Tj T* ".repeat(n);
            format!("BT /F1 12 Tf 14 TL 72 700 Td {line} ET")
        };
        // Whole, and in two strips lying on their side, with what the scanner put on it.
        let whole = format!("q 612 0 0 792 0 0 cm /I Do Q {}", words(1));
        let strips = "q 0 792 200 0 0 0 cm /I Do 1 0 0 1 0 1 cm /I Do Q";
        assert_eq!(of(&whole), ("Scanned with a phone.\nread 0\n".into(), true));
        assert_eq!(of(strips), ("read 0\n".into(), true));
        // A page of text on a picture, a small picture, and nothing.
        let text = format!("q 612 0 0 792 0 0 cm /I Do Q {}", words(9));
        for other in [&*text, "q 300 0 0 300 0 0 cm /I Do Q", ""] {
            assert!(!of(other).1, "{other}");
        }
    }

    #[test]
    fn not_a_pdf_is_broken() {
        let mut out = Sink::new(100);
        assert!(matches!(
            text(b"%PDF-1.4 nothing here".to_vec(), &mut |_| None, &mut out),
            Err(Refusal::Broken(_))
        ));
    }

    fn order(visual: &str) -> String {
        let mut v: Vec<char> = visual.chars().collect();
        reading_order(&mut v);
        v.into_iter().collect()
    }

    #[test]
    fn a_visual_hebrew_line_reads_in_order_with_its_numbers_and_latin() {
        // "שלום 2024 PDF עולם" drawn left to right on the page.
        assert_eq!(order("םלוע PDF 2024 םולש"), "שלום 2024 PDF עולם");
        // A date keeps its slashes and digits in order.
        assert_eq!(order("12/05/2024 ךיראת"), "תאריך 12/05/2024");
    }

    #[test]
    fn a_left_to_right_run_does_not_take_trailing_punctuation() {
        assert_eq!(order(".abc ןושאר"), "ראשון abc.");
    }
}
