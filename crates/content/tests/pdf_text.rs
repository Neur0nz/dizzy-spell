//! The reader of PDFs (`src/pdf/`) gives the text that hayro-interpret shows.
//!
//! `src/pdf/` walks a page's content itself and reads widths and encodings from the fonts'
//! dictionaries, because hayro-interpret prepares everything a page needs to be drawn. Here
//! hayro-interpret runs made-up documents on a device that only keeps their glyphs, and the two
//! must agree, over every kind of font and instruction that text depends on. Where hayro does
//! not tell a glyph's width (a Type 3 font's, or a height in vertical writing), only the order of
//! the letters is compared.

use std::fmt::Write;
use std::sync::Arc;

use content::{extract_bytes, Kind, Limits};
use hayro_interpret::font::{FontData, Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::kurbo::{Affine, BezPath, Rect, Shape};
use hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image,
    ImageDrawProps, InterpreterCache, InterpreterSettings, SoftMask,
};
use testkit::Rng;

/// The text of `file` by hayro-interpret. It was `content::pdf::text` until 2026-12-22, with a
/// font of the system for those a PDF does not embed.
fn by_hayro(file: Vec<u8>, filled: bool) -> String {
    let pdf = hayro_syntax::Pdf::new(file).unwrap();
    let font: FontData = Arc::new(one_glyph(&[]));
    let settings = InterpreterSettings {
        font_resolver: Arc::new(move |_| Some((font.clone(), 0))),
        ..InterpreterSettings::default()
    };
    let cache = InterpreterCache::new();
    let mut lines = Lines {
        filled,
        ..Lines::default()
    };
    for page in pdf.pages().iter() {
        let mut context = Context::new(
            Affine::IDENTITY,
            Rect::new(0.0, 0.0, 600.0, 800.0),
            &cache,
            page.xref(),
            settings.clone(),
        );
        interpret_page(page, &mut context, &mut lines);
        lines.end_line();
        lines.baseline = None;
    }
    lines.out
}

/// A font of one glyph without a width: `shape` is its outline as a TrueType font holds it.
fn one_glyph(shape: &[u8]) -> Vec<u8> {
    let mut head = vec![0u8; 54];
    head[..4].copy_from_slice(&[0, 1, 0, 0]);
    head[12..16].copy_from_slice(&[0x5F, 0x0F, 0x3C, 0xF5]);
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[..4].copy_from_slice(&[0, 1, 0, 0]);
    hhea[35] = 1;
    // Where the glyph starts and ends, in pairs of bytes.
    let loca = vec![0, 0, 0, shape.len() as u8 / 2];
    let tables = [
        (b"glyf", shape.to_vec()),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", vec![0; 4]),
        (b"loca", loca),
        (b"maxp", vec![0, 0, 0x50, 0, 0, 1]),
    ];
    let mut font = vec![0, 1, 0, 0, 0, 6, 0, 64, 0, 2, 0, 32];
    let mut data = Vec::new();
    for (tag, table) in &tables {
        font.extend(*tag);
        font.extend([0; 4]);
        font.extend((12 + 6 * 16 + data.len() as u32).to_be_bytes());
        font.extend((table.len() as u32).to_be_bytes());
        data.extend(table);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    font.extend(data);
    font
}

/// A square from 100 to 700, of the em's 1,000 units.
fn square() -> Vec<u8> {
    let corners = [100i16, 600, 0, -600, 0, 0, 700, 0];
    let mut glyph: Vec<u8> = [1i16, 100, 0, 700, 700, 3, 0]
        .iter()
        .flat_map(|n| n.to_be_bytes())
        .collect();
    glyph.extend([1; 4]);
    glyph.extend(corners.iter().flat_map(|n| n.to_be_bytes()));
    glyph
}

#[derive(Default)]
struct Lines {
    out: String,
    line: String,
    /// Where the last glyph ended along the line.
    end: Option<f64>,
    baseline: Option<(f64, f64)>,
    direction: (f64, f64),
    /// Outlined text is filled too. hayro shows it twice, once for each.
    filled: bool,
}

impl Lines {
    fn end_line(&mut self) {
        self.end = None;
        self.out += self.line.trim_end();
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.line.clear();
    }
}

impl<'a> Device<'a> for Lines {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        if matches!(mode, DrawMode::Stroke(_)) && self.filled {
            return;
        }
        for (i, g) in run.glyphs().iter().enumerate() {
            let t: Affine = props.transform * g.transform();
            let [a, b, _, _, x, y] = t.as_coeffs();
            let size = (a * a + b * b).sqrt() * 1000.0;
            let own = match size > 0.0 {
                true => (a * 1000.0 / size, b * 1000.0 / size),
                false => (1.0, 0.0),
            };
            let size = if size > 0.0 { size } else { 1.0 };
            let across = |d: (f64, f64)| y * d.0 - x * d.1;
            if i == 0 {
                let d = self.direction;
                let goes_on = self.baseline.is_some_and(|(base, s)| {
                    d.0 * own.0 + d.1 * own.1 > 0.998 && (across(d) - base).abs() <= s * 0.5
                });
                if !goes_on {
                    self.end_line();
                    self.direction = own;
                    self.baseline = Some((across(own), size));
                }
            }
            // Along the line.
            let d = self.direction;
            let x = x * d.0 + y * d.1;
            let along = |edge: f64| x + edge * (a * d.0 + b * d.1);
            let gap = self.end.map_or(0.0, |end| x - end);
            if (gap > size * 0.15 || gap < size * -3.0)
                && !self.line.is_empty()
                && !self.line.ends_with(' ')
            {
                self.line.push(' ');
            }
            let before = self.end.unwrap_or(f64::INFINITY);
            self.end = Some(match &**g {
                Glyph::Outline(o) => match o.advance_width().filter(|w| *w > 0.0) {
                    Some(w) => along(w as f64),
                    None => {
                        let shape = o.outline().bounding_box();
                        let end = if shape.width() > 0.0 {
                            along(shape.x1)
                        } else {
                            x + size * 0.25
                        };
                        if before - x < size * 2.0 {
                            end.max(before)
                        } else {
                            end
                        }
                    }
                },
                _ => x + size * 0.5,
            });
            match g.as_unicode() {
                Some(BfString::Char(c)) => self.line.push(c),
                Some(BfString::String(s)) => self.line += &s,
                None => {}
            }
        }
    }
}

/// The objects of a made-up PDF, the first being number 1.
#[derive(Default)]
struct Objects(Vec<Vec<u8>>);

impl Objects {
    fn add(&mut self, object: impl Into<Vec<u8>>) -> usize {
        self.0.push(object.into());
        self.0.len()
    }

    fn stream(&mut self, dict: &str, data: &[u8], rng: &mut Rng) -> usize {
        use std::io::Write;
        let (filter, data) = if rng.below(2) == 0 {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
            z.write_all(data).unwrap();
            ("/Filter/FlateDecode", z.finish().unwrap())
        } else {
            ("", data.to_vec())
        };
        let mut o = format!("<<{dict}{filter}/Length {}>>\nstream\n", data.len()).into_bytes();
        o.extend(data);
        o.extend(b"\nendstream");
        self.add(o)
    }

    fn file(self, root: usize) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", self.0.len() + 1);
        for (i, o) in self.0.iter().enumerate() {
            writeln!(table, "{:010} 00000 n ", out.len()).unwrap();
            out.extend(format!("{} 0 obj\n", i + 1).bytes());
            out.extend(o);
            out.extend(b"\nendobj\n");
        }
        let start = out.len();
        let size = self.0.len() + 1;
        write!(
            table,
            "trailer\n<</Size {size}/Root {root} 0 R>>\nstartxref\n{start}\n%%EOF\n"
        )
        .unwrap();
        out.extend(table.bytes());
        out
    }
}

/// Maps some codes of one byte or two: to characters, to a ligature, and in ranges.
fn unicode_map(two_bytes: bool) -> String {
    let c = |code: u32| {
        if two_bytes {
            format!("<{code:04X}>")
        } else {
            format!("<{code:02X}>")
        }
    };
    format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         1 begincodespacerange {} {} endcodespacerange\n\
         4 beginbfchar {} <00660069> {} <0000> {} <0436> {} <D83DDE00> endbfchar\n\
         2 beginbfrange {} {} <0041> {} {} [<0061> <0078> <00630064>] endbfrange\n\
         endcmap end end",
        c(0),
        c(255),
        c(33),
        c(34),
        c(35),
        c(36),
        c(40),
        c(90),
        c(97),
        c(99)
    )
}

/// One font of each kind; their numbers. `every`: also those whose glyphs' widths hayro does
/// not tell.
fn fonts(o: &mut Objects, rng: &mut Rng, every: bool) -> Vec<usize> {
    let widths = |n: usize, rng: &mut Rng| {
        let mut w = String::new();
        for _ in 0..n {
            write!(
                w,
                "{} ",
                rng.pick(&["500", "0", "277.8", "1000", "612", "-50"])
            )
            .unwrap();
        }
        w
    };
    let map1 = o.stream("", unicode_map(false).as_bytes(), rng);
    let map2 = o.stream("", unicode_map(true).as_bytes(), rng);
    let shape = if rng.below(4) == 0 {
        Vec::new()
    } else {
        square()
    };
    let program = o.stream("", &one_glyph(&shape), rng);
    // The two-byte font's codes, all of them that glyph.
    let glyphs = o.stream("", &[0; 512], rng);
    let mut all: Vec<String> = [
        "/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding",
        "/Type1/BaseFont/Courier",
        "/Type1/BaseFont/Times-Roman/Encoding<</Differences[65/alpha/f_i 97/nosuchname/uni0416]>>",
        "/TrueType/BaseFont/Arial,Bold/Encoding/MacRomanEncoding",
        "/Type1/BaseFont/Symbol",
        "/Type1/BaseFont/ZapfDingbats",
        "/Type1/BaseFont/Unheard-Of",
    ]
    .map(|s| format!("<</Type/Font/Subtype{s}>>"))
    .into();
    let w = widths(95, rng);
    all.push(format!(
        "<</Type/Font/Subtype/TrueType/BaseFont/ABCDEF+Some/FirstChar 32/LastChar 126/Widths[{w}]\
         /Encoding/WinAnsiEncoding/FontDescriptor<</Type/FontDescriptor/FontName/Some/Flags 32\
         /MissingWidth 300>>>>"
    ));
    // Of these two hayro knows the codes and names by tables of their own.
    for name in ["ABCDEF+Symbol", "ZapfDingbats"] {
        let w = widths(95, rng);
        all.push(format!(
            "<</Type/Font/Subtype/Type1/BaseFont/{name}/FirstChar 32/LastChar 126/Widths[{w}]\
             /Encoding<</Differences[70/alpha/a7/a71]>>>>"
        ));
    }
    let w = widths(60, rng);
    all.push(format!(
        "<</Type/Font/Subtype/Type1/BaseFont/Some/FirstChar 33/LastChar 92/Widths[{w}]\
         /ToUnicode {map1} 0 R/Encoding<</BaseEncoding/WinAnsiEncoding/Differences[34/eacute]>>>>"
    ));
    let w = widths(95, rng);
    all.push(format!(
        "<</Type/Font/Subtype/TrueType/BaseFont/Held/FirstChar 32/LastChar 126/Widths[{w}]\
         /Encoding/WinAnsiEncoding/FontDescriptor<</Type/FontDescriptor/FontName/Held/Flags 32\
         /FontFile2 {program} 0 R>>>>"
    ));
    let w = widths(95, rng);
    let mut untold = Vec::new();
    untold.push(format!(
        "<</Type/Font/Subtype/Type3/FontBBox[0 0 100 100]/FontMatrix[.01 0 0 .01 0 0]\
         /FirstChar 32/LastChar 126/Widths[{w}]/CharProcs<<>>\
         /Encoding<</Type/Encoding/Differences[40/a/b/f_f_i/space 97/one/two]>>>>"
    ));
    let held = if rng.below(2) == 0 {
        String::new()
    } else {
        format!("/FontFile2 {program} 0 R")
    };
    let info = "/CIDSystemInfo<</Registry(Adobe)/Ordering(Identity)/Supplement 0>>";
    all.push(format!(
        "<</Type/Font/Subtype/Type0/BaseFont/Two/Encoding/Identity-H/ToUnicode {map2} 0 R\
         /DescendantFonts[<</Type/Font/Subtype/CIDFontType2/BaseFont/Two{info}/DW 600\
         /W[33[500 0 250 750]40 60 444 70[333]75 90 0]/CIDToGIDMap {glyphs} 0 R\
         /FontDescriptor<</Type/FontDescriptor/FontName/Two/Flags 4{held}>>>>]>>"
    ));
    untold.push(format!(
        "<</Type/Font/Subtype/Type0/BaseFont/Down/Encoding/Identity-V/ToUnicode {map2} 0 R\
         /DescendantFonts[<</Type/Font/Subtype/CIDFontType2/BaseFont/Down{info}\
         /DW2[800 -900]/W[33[500 400]]/W2[33[-500 250 700 0 -400 700 0 400 700]40 50 -600 300 800]\
         /FontDescriptor<</Type/FontDescriptor/FontName/Down/Flags 4>>>>]>>"
    ));
    for (map, of) in [("90ms-RKSJ-H", &mut all), ("UniJIS-UCS2-V", &mut untold)] {
        of.push(format!(
            "<</Type/Font/Subtype/Type0/BaseFont/Mincho/Encoding/{map}\
             /DescendantFonts[<</Type/Font/Subtype/CIDFontType0/BaseFont/Mincho/W[1[278 299]]\
             /CIDSystemInfo<</Registry(Adobe)/Ordering(Japan1)/Supplement 2>>\
             /FontDescriptor<</Type/FontDescriptor/FontName/Mincho/Flags 4>>>>]>>"
        ));
    }
    if every {
        all.extend(untold);
    }
    all.into_iter().map(|f| o.add(f)).collect()
}

/// A string: letters mostly, in the two-byte fonts' form half the time.
fn string(rng: &mut Rng) -> String {
    let codes: Vec<u8> = (0..rng.below(9))
        .map(|_| match rng.below(8) {
            0 => b' ',
            1 => rng.next() as u8,
            _ => 33 + rng.below(94) as u8,
        })
        .collect();
    match rng.below(4) {
        0 | 1 => {
            let high = ["", "00"][rng.below(2) as usize];
            let hex: String = codes.iter().map(|b| format!("{high}{b:02x}")).collect();
            format!("<{hex}>")
        }
        2 => {
            let octal: String = codes.iter().map(|b| format!("\\{b:03o}")).collect();
            format!("({octal})")
        }
        _ => {
            let plain = codes
                .iter()
                .filter(|b| b.is_ascii_alphanumeric() || **b == b' ');
            format!("({})", plain.map(|b| *b as char).collect::<String>())
        }
    }
}

/// Moves and scales what is drawn after it.
const MOVED: &str = "2 0 0 2 9 9 cm";
/// After an inline image, hayro reads the rest of the content.
const INLINE: &str = "BI /W 1 /H 1 /CS /G /BPC 8 ID x EI";

/// A page's or form's content. `forms` are the names it may draw: two forms that draw each other
/// twice would take for ever.
fn content(rng: &mut Rng, fonts: usize, modes: &str, forms: &[&str]) -> String {
    let mut c = String::new();
    for _ in 0..rng.below(40) {
        // None makes the gap that ends a word, 0.15 em, or the step that ends a line, half of one,
        // exactly: rounding would decide.
        let small = |rng: &mut Rng| *rng.pick(&["0", "1.4", "-.26", "3.1", "12", "-14.4", "250"]);
        let op = match rng.below(26) {
            0 => "q".into(),
            1 => "Q".into(),
            2 => "BT".into(),
            3 => format!(
                "{} Tm",
                rng.pick(&[
                    "1 0 0 1 72 700",
                    "10 0 0 10 50 500",
                    ".9 .1 -.1 .9 10 10",
                    "0 1 -1 0 9 9"
                ])
            ),
            4..=7 => format!(
                "/F{} {} Tf",
                rng.below(fonts as u64 + 1),
                rng.pick(&["12", "1", "9.96", "-10"])
            ),
            8..=11 => format!("{} Tj", string(rng)),
            12..=14 => format!(
                "[{}{}{} {}{}]TJ",
                string(rng),
                small(rng),
                string(rng),
                rng.pick(&["-149", "-151", "-300", "40"]),
                string(rng)
            ),
            15 => format!("{} '", string(rng)),
            16 => format!("{} {} {} \"", small(rng), small(rng), string(rng)),
            17 => format!("{} {} Td", small(rng), small(rng)),
            18 => format!("{} {} TD", small(rng), small(rng)),
            19 => rng.pick(&["T*", "14 TL", "T* T*"]).to_string(),
            20 => format!("{} {}", small(rng), rng.pick(&["Tc", "Tw", "Ts"])),
            21 => format!("{} Tz", rng.pick(&["100", "80", "150.5"])),
            22 => format!("{} Tr", *rng.pick(modes.as_bytes()) as char),
            23 => format!("/{} Do", rng.pick(forms)),
            24 => rng
                .pick(&[
                    "/OC/On BDC",
                    "/OC/Off BDC",
                    "/OC/Both BDC",
                    "/P<</MCID 1>>BDC",
                    "/A BMC",
                    "EMC",
                ])
                .to_string(),
            _ => rng
                .pick(&["/G0 gs", "1 0 0 rg 0 0 5 5 re f", MOVED, INLINE])
                .to_string(),
        };
        c += &op;
        c.push(*rng.pick(&[' ', '\n']));
    }
    c
}

/// A document of one or two pages, with forms inside forms, annotations, and layers of which
/// one is hidden.
///
/// `modes` are the ways to draw text (`Tr`) that it uses.
fn document(rng: &mut Rng, modes: &str, every: bool) -> Vec<u8> {
    let mut o = Objects::default();
    let fonts = fonts(&mut o, rng, every);
    let on = o.add("<</Type/OCG/Name(On)>>");
    let off = o.add("<</Type/OCG/Name(Off)>>");
    let both = o.add(format!("<</Type/OCMD/OCGs[{on} 0 R {off} 0 R]/P/AllOn>>"));
    let mut names = String::new();
    for (i, f) in fonts.iter().enumerate() {
        write!(names, "/F{i} {f} 0 R").unwrap();
    }
    let shared = format!(
        "/Font<<{names}>>/ExtGState<</G0<</Font[{} 0 R 11]>>>>\
         /Properties<</On {on} 0 R/Off {off} 0 R/Both {both} 0 R>>",
        fonts[0]
    );
    let form = "/Type/XObject/Subtype/Form/BBox[0 0 600 800]";
    let image = "/Type/XObject/Subtype/Image/Width 1/Height 1/ColorSpace/DeviceGray\
                 /BitsPerComponent 8";
    // hayro places an annotation after what the page's content left set, not on the page itself,
    // so a document has either annotations or `cm`.
    let annotated = rng.below(2) == 0;
    let content = |rng: &mut Rng, forms: &[&str]| {
        let c = content(rng, fonts.len(), modes, forms);
        match annotated {
            true => c.replace(MOVED, ""),
            false => c,
        }
    };
    let c = content(rng, &["None"]);
    let x0 = o.stream(&format!("{form}/Resources<<{shared}>>"), c.as_bytes(), rng);
    let mut c = content(rng, &["X0", "X3"]);
    if rng.below(8) == 0 {
        c += "/X1 Do";
    }
    let x1 = o.stream(&format!("{form}/Matrix[2 0 0 2 5 5]"), c.as_bytes(), rng);
    let c = content(rng, &["None"]);
    let x2 = o.stream(
        &format!("{form}/OC {off} 0 R/Resources<<{shared}>>"),
        c.as_bytes(),
        rng,
    );
    let x3 = o.stream(image, b"\0", rng);
    let resources = format!(
        "/Resources<<{shared}/XObject<</X0 {x0} 0 R/X1 {x1} 0 R/X2 {x2} 0 R/X3 {x3} 0 R>>>>"
    );
    let pages = o.0.len() + 1;
    o.add("");
    let mut kids = String::new();
    for _ in 0..1 + rng.below(2) {
        let mut parts = String::new();
        for _ in 0..1 + rng.below(2) {
            let c = content(rng, &["X0", "X1", "X2", "X3", "None"]);
            write!(parts, "{} 0 R ", o.stream("", c.as_bytes(), rng)).unwrap();
        }
        let annotations = match annotated {
            true => format!(
                "/Annots[<</Subtype/Widget/Rect[0 0 9 9]/F {}/AP<</N {x0} 0 R>>>>\
                 <</Subtype/Widget/Rect[9 9 609 809]/AS/Yes\
                 /AP<</N<</Yes {x1} 0 R/Off {x0} 0 R>>>>>>]",
                rng.pick(&["0", "2", "4"])
            ),
            false => String::new(),
        };
        let page = o.add(format!(
            "<</Type/Page/Parent {pages} 0 R/MediaBox[0 0 600 800]/Contents[{parts}]{resources}\
             {annotations}>>"
        ));
        write!(kids, "{page} 0 R ").unwrap();
    }
    let count = kids.matches('R').count();
    o.0[pages - 1] = format!("<</Type/Pages/Count {count}/Kids[{kids}]>>").into_bytes();
    let root = o.add(format!(
        "<</Type/Catalog/Pages {pages} 0 R/OCProperties<</OCGs[{on} 0 R {off} 0 R]\
         /D<</OFF[{off} 0 R]>>>>>>"
    ));
    o.file(root)
}

/// `every`: with every kind of font, and only the letters compared.
fn compare(seed: u64, every: bool) {
    let mut rng = Rng(0x9E37_79B9 + seed);
    let mut letters = 0;
    let cases = testkit::scaled(100);
    for case in 0..cases {
        // Text that is outlined is either all filled too, or none of it is.
        let filled = case % 2 == 0;
        let modes = if filled { "023467" } else { "013457" };
        let file = document(&mut rng, modes, every);
        // The made-up fonts have these two ligatures, which are read as their letters.
        let mut want = by_hayro(file.clone(), filled)
            .replace('\u{FB01}', "fi")
            .replace('\u{FB02}', "fl");
        let mut got = extract_bytes(Kind::Pdf, file.clone(), &Limits::default())
            .unwrap()
            .text;
        if every {
            want.retain(|c| !c.is_whitespace());
            got.retain(|c| !c.is_whitespace());
        }
        if got != want {
            let path = std::env::temp_dir().join(format!("pdf_text-{seed}-{case}.pdf"));
            std::fs::write(&path, file).unwrap();
            let mut lines = got.lines().zip(want.lines());
            let first = lines.find(|(g, w)| g != w);
            panic!(
                "the first odd line: {first:?}; written to {}",
                path.display()
            );
        }
        letters += want.chars().filter(|c| c.is_alphanumeric()).count();
    }
    assert!(
        letters > cases * 20,
        "too little text to tell: {letters} letters"
    );
}

#[test]
fn shows_what_hayro_shows_1() {
    compare(1, false);
}

#[test]
fn shows_what_hayro_shows_2() {
    compare(2, false);
}

#[test]
fn shows_the_letters_of_every_font_in_hayros_order() {
    compare(3, true);
}
