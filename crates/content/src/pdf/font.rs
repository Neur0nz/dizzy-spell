//! What a PDF's font says about each character code: how far it moves the pen, and the text it
//! stands for. Nothing here draws a glyph.
//!
//! hayro-font answers both, but only after it has read the font: it inflates, hashes and parses
//! the font program a PDF embeds, and maps all 256 codes to glyphs. That was a third of the
//! time over the pdf.js test files (2026-12-22), for shapes nobody looks at. So the widths, the
//! Unicode map and the encoding are read here from the font's dictionary, each code worked out
//! once, and hayro-font is asked ([`Font::whole`]) only for what the dictionary leaves to the
//! font program: a code with no width, or a name that only the program's own encoding knows.
//! The answers are the same either way (`tests/pdf_text.rs` compares the two).

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use hayro_cmap::{load_embedded, BfString, CMap, CMapName, CidFamily, WritingMode};
use hayro_font::kurbo::Shape;
use hayro_font::{CMapResolverFn, FontCache, FontData, FontGlyph, FontResolverFn, GlyphId};
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::{Array, Dict, FromBytes, Name, ObjRef, Object, Stream};

use super::letters;
use super::stream;

/// The fonts of one document, each read once.
pub(super) struct Fonts<'a> {
    hayro: Hayro<'a>,
    /// By the number of the dictionary's object, which saves reading it on every page.
    numbered: HashMap<ObjRef, Rc<Font<'a>>>,
    /// By the dictionary's bytes: two that read the same are the same font, since what they
    /// refer to is numbered for the whole document.
    seen: HashMap<&'a [u8], Rc<Font<'a>>>,
    missing: OnceCell<Rc<Font<'a>>>,
}

impl<'a> Fonts<'a> {
    pub fn new() -> Self {
        Fonts {
            hayro: Hayro::new(),
            numbered: HashMap::new(),
            seen: HashMap::new(),
            missing: OnceCell::new(),
        }
    }

    /// The font that `fonts`, of a page's resources, has by a name.
    pub fn named(&mut self, name: &Name<'_>, fonts: &Dict<'a>) -> Rc<Font<'a>> {
        let number = fonts.get_ref(name);
        if let Some(f) = number.and_then(|n| self.numbered.get(&n)) {
            return f.clone();
        }
        let f = match fonts.get::<Dict<'_>>(name) {
            Some(dict) => self.get(&dict),
            None => self.missing(),
        };
        if let Some(n) = number {
            self.numbered.insert(n, f.clone());
        }
        f
    }

    pub fn get(&mut self, dict: &Dict<'a>) -> Rc<Font<'a>> {
        if let Some(f) = self.seen.get(dict.data()) {
            return f.clone();
        }
        let f = Font::new(dict, &self.hayro).map_or_else(|| self.missing(), Rc::new);
        self.seen.insert(dict.data(), f.clone());
        f
    }

    /// What stands in for a font that is missing or cannot be read: Helvetica, as other readers
    /// do, for strings of ASCII only.
    pub fn missing(&self) -> Rc<Font<'a>> {
        let font = self.missing.get_or_init(|| {
            let table = standard("Helvetica", Encoding::BuiltIn, false);
            Rc::new(Font {
                ascii_only: true,
                ..Font::from_table(table, Dict::default(), &self.hayro)
            })
        });
        font.clone()
    }
}

/// hayro-font and what it asks for.
#[derive(Clone)]
struct Hayro<'a> {
    cache: FontCache<'a>,
    fonts: FontResolverFn,
    cmaps: CMapResolverFn,
}

impl<'a> Hayro<'a> {
    fn new() -> Self {
        Hayro {
            cache: FontCache::new(),
            fonts: Arc::new(|_| Some((stand_in(), 0))),
            cmaps: Arc::new(load_embedded),
        }
    }

    fn font(&self, dict: &Dict<'a>) -> Option<hayro_font::Font<'a>> {
        self.cache.font(dict, &self.fonts, &self.cmaps)
    }
}

/// The font program given to hayro-font for every font a PDF names but does not embed. Codes,
/// names and widths come from the PDF and hayro's tables for the 14 standard fonts, so it holds
/// no glyphs: 108 bytes that say so.
///
/// Until 2026-12-22 this was a font of the system, 760 KB of DejaVu Sans here. hayro hashed it
/// whole and sorted its 6,000 glyph names for every document (a third of the time on PDFs that
/// only name Helvetica), squeezed each letter to the standard font's width, which put spaces
/// inside words ("hom em ade" in Courier or Times), and on a system without any of the fonts
/// looked for, the document had no text at all.
fn stand_in() -> FontData {
    static FONT: OnceLock<FontData> = OnceLock::new();
    FONT.get_or_init(|| {
        let mut head = [0u8; 54];
        head[0..4].copy_from_slice(&[0, 1, 0, 0]);
        head[12..16].copy_from_slice(&[0x5F, 0x0F, 0x3C, 0xF5]);
        // 1,000 units to the em.
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        // One glyph, the empty one for "not here".
        let maxp = [0, 0, 0x50, 0, 0, 1];
        let mut font = vec![0, 1, 0, 0, 0, 2, 0, 32, 0, 1, 0, 0];
        let mut at = 12 + 2 * 16;
        for (tag, table) in [(b"head", &head[..]), (b"maxp", &maxp[..])] {
            font.extend(tag);
            font.extend([0; 4]);
            font.extend((at as u32).to_be_bytes());
            font.extend((table.len() as u32).to_be_bytes());
            at += table.len().next_multiple_of(4);
        }
        font.extend(head);
        font.extend([0; 2]);
        font.extend(maxp);
        font.extend([0; 2]);
        Arc::new(font)
    })
    .clone()
}

/// How a font splits a string into codes.
enum Codes {
    /// One byte each.
    One,
    /// Two bytes each, the code being the glyph's number (`Identity-H`), as nearly every
    /// composite font has it.
    Two,
    /// By a map, the font's own or one that every reader has.
    Map(Rc<CMap>),
}

/// Where the text and width of a code come from.
enum Source {
    /// Every code is in the table already.
    Table,
    Simple(Simple),
    Composite(Composite),
}

pub(super) struct Font<'a> {
    dict: Dict<'a>,
    hayro: Hayro<'a>,
    whole: OnceCell<Option<hayro_font::Font<'a>>>,
    codes: Codes,
    source: Source,
    known: RefCell<Known>,
    pub vertical: bool,
    /// A Type 3 font, whose glyphs are drawings.
    pub drawn: bool,
    /// Stands in for a font that is not there: only strings of ASCII are shown.
    pub ascii_only: bool,
    /// The PDF holds the font program.
    embedded: bool,
}

/// One code: how far it moves the pen, in thousandths of the font size, and its text.
#[derive(Clone, Copy)]
pub(super) struct Code {
    pub advance: f32,
    /// A character's value, or one of the marks below.
    text: u32,
}

const NO_TEXT: u32 = u32::MAX;
const UNREAD: u32 = u32::MAX - 1;
/// With an index into [`Known::strings`] in the other bits.
const STRING: u32 = 1 << 31;

/// The text of a code.
pub(super) enum Text<'k> {
    Char(char),
    String(&'k str),
    None,
}

/// The codes worked out so far.
#[derive(Clone, Default)]
pub(super) struct Known {
    /// By the code's high byte, then its low one.
    pages: Vec<Option<Box<[Code; 256]>>>,
    /// Codes of three and four bytes.
    long: HashMap<u32, Code>,
    /// Texts of more than one character.
    strings: Vec<Box<str>>,
}

impl Known {
    fn code(&mut self, advance: f32, text: Option<BfString>) -> Code {
        let mut one = [0; 4];
        let text = match &text {
            None => "",
            Some(BfString::Char(c)) => &*c.encode_utf8(&mut one),
            Some(BfString::String(s)) => s,
        };
        let letters = letters::plain(text);
        let text = letters.as_deref().unwrap_or(text);
        let mut chars = text.chars();
        let text = match (chars.next(), chars.next()) {
            (None, _) => NO_TEXT,
            (Some(c), None) => c as u32,
            _ => {
                self.strings.push(text.into());
                STRING | (self.strings.len() - 1) as u32
            }
        };
        Code { advance, text }
    }

    #[inline]
    fn get(&self, code: u32) -> Option<Code> {
        let c = match self.pages.get((code >> 8) as usize) {
            Some(Some(page)) => page[code as usize & 0xFF],
            _ if code > 0xFFFF => *self.long.get(&code)?,
            _ => return None,
        };
        (c.text != UNREAD).then_some(c)
    }

    /// The advance and character of a code met before that has both, the advance above 0.
    #[inline]
    pub fn plain(&self, code: u32) -> Option<(f32, char)> {
        let c = self.pages.get((code >> 8) as usize)?.as_ref()?[code as usize & 0xFF];
        // The marks are above every character's value.
        let char = char::from_u32(c.text)?;
        (c.advance > 0.0).then_some((c.advance, char))
    }

    fn put(&mut self, code: u32, c: Code) {
        if code > 0xFFFF {
            self.long.insert(code, c);
            return;
        }
        let page = (code >> 8) as usize;
        if self.pages.len() <= page {
            self.pages.resize(page + 1, None);
        }
        let unread = Code {
            advance: 0.0,
            text: UNREAD,
        };
        self.pages[page].get_or_insert_with(|| Box::new([unread; 256]))[code as usize & 0xFF] = c;
    }

    #[inline]
    pub fn text(&self, c: Code) -> Text<'_> {
        match c.text {
            NO_TEXT => Text::None,
            t if t & STRING != 0 => Text::String(&self.strings[(t & !STRING) as usize]),
            t => char::from_u32(t).map_or(Text::None, Text::Char),
        }
    }
}

impl<'a> Font<'a> {
    /// `None` where hayro has no font either: a kind it does not know, a font without an
    /// encoding it can read, or a range of widths that ends before it starts.
    fn new(dict: &Dict<'a>, hayro: &Hayro<'a>) -> Option<Self> {
        let subtype = dict.get::<Name<'_>>(SUBTYPE)?;
        let kind = match &*subtype {
            TYPE1 | MM_TYPE1 => SimpleKind::Type1,
            TRUE_TYPE | OPEN_TYPE => SimpleKind::TrueType,
            TYPE3 => SimpleKind::Type3,
            TYPE0 => return Self::composite(dict, hayro),
            _ => return None,
        };
        Self::simple(kind, dict, hayro)
    }

    fn with(dict: Dict<'a>, hayro: &Hayro<'a>, codes: Codes, source: Source) -> Self {
        Font {
            dict,
            hayro: hayro.clone(),
            whole: OnceCell::new(),
            codes,
            source,
            known: RefCell::default(),
            vertical: false,
            drawn: false,
            ascii_only: false,
            embedded: false,
        }
    }

    fn from_table(table: Known, dict: Dict<'a>, hayro: &Hayro<'a>) -> Self {
        Font {
            known: RefCell::new(table),
            ..Font::with(dict, hayro, Codes::One, Source::Table)
        }
    }

    fn simple(kind: SimpleKind, dict: &Dict<'a>, hayro: &Hayro<'a>) -> Option<Self> {
        let descriptor = dict.get::<Dict<'_>>(FONT_DESC);
        let widths = {
            // A Type 3 font has no descriptor; hayro looks for its missing width beside it.
            let from = match kind {
                SimpleKind::Type3 => Some(dict),
                _ => descriptor.as_ref(),
            };
            Widths::read(dict, from)?
        };
        let to_unicode = to_unicode(dict);
        let (encoding, names) = encoding(dict);
        let base = dict.get::<Name<'_>>(BASE_FONT);
        let base = base.as_ref().map_or("", |n| n.as_str());
        if kind != SimpleKind::Type3
            && descriptor.is_none()
            && widths.table.is_none()
            && to_unicode.is_none()
            && names.is_empty()
        {
            let table = standard(base, encoding, kind == SimpleKind::TrueType);
            return Some(Self::from_table(table, dict.clone(), hayro));
        }
        let embedded = descriptor.is_some_and(|d| embeds(&d));
        let simple = Simple {
            kind,
            widths,
            to_unicode,
            encoding,
            names,
            // The fonts whose codes and names hayro reads by tables of their own.
            symbols: base.ends_with("Symbol") || base.to_ascii_lowercase().contains("dingbats"),
            embedded,
            unit: (kind == SimpleKind::Type3).then(|| {
                let matrix = dict.get::<[f64; 6]>(FONT_MATRIX);
                matrix.map_or(0.001, |m| m[0]) as f32
            }),
        };
        Some(Font {
            drawn: kind == SimpleKind::Type3,
            embedded,
            ..Font::with(dict.clone(), hayro, Codes::One, Source::Simple(simple))
        })
    }

    fn composite(dict: &Dict<'a>, hayro: &Hayro<'a>) -> Option<Self> {
        let mut vertical = false;
        let codes = match dict.get::<Object<'_>>(ENCODING)? {
            Object::Name(n) => match CMapName::from_bytes(&n) {
                CMapName::IdentityH => Codes::Two,
                CMapName::IdentityV => {
                    vertical = true;
                    Codes::Two
                }
                name => Codes::Map(known_map(name)?),
            },
            Object::Stream(s) => {
                let data = s.decoded_data().ok()?;
                Codes::Map(Rc::new(CMap::parse(&data, load_embedded)?))
            }
            _ => return None,
        };
        let mut collection = CidFamily::AdobeIdentity;
        if let Codes::Map(m) = &codes {
            let about = m.metadata();
            vertical = about.writing_mode == Some(WritingMode::Vertical);
            if let Some(c) = &about.character_collection {
                collection = c.family.clone();
            }
        }
        let descendant = dict
            .get::<Array<'_>>(DESCENDANT_FONTS)?
            .iter::<Dict<'_>>()
            .next()?;
        let descriptor = descendant.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();
        let texts = match to_unicode(dict) {
            Some(m) => Texts::ByCode(m),
            None => {
                if collection == CidFamily::AdobeIdentity {
                    collection = glyph_collection(&descendant).unwrap_or(collection);
                }
                match collection.ucs2_cmap().and_then(known_map) {
                    Some(m) => Texts::ByGlyph(m),
                    None => Texts::None,
                }
            }
        };
        let composite = Composite {
            widths: composite_widths(&descendant),
            width: descendant.get::<f32>(DW).unwrap_or(1000.0),
            texts,
            down: vertical.then(|| Down::read(&descendant)),
        };
        Some(Font {
            vertical,
            embedded: embeds(&descriptor),
            ..Font::with(dict.clone(), hayro, codes, Source::Composite(composite))
        })
    }

    /// hayro's own font, read when first needed.
    fn whole(&self) -> Option<&hayro_font::Font<'a>> {
        self.whole
            .get_or_init(|| self.hayro.font(&self.dict))
            .as_ref()
    }

    /// The code at `at` and its length in bytes.
    #[inline]
    pub fn read(&self, bytes: &[u8], at: usize) -> (u32, usize) {
        match &self.codes {
            Codes::One => (bytes[at] as u32, 1),
            Codes::Two => match bytes.get(at + 1) {
                Some(&low) => ((bytes[at] as u32) << 8 | low as u32, 2),
                None => (0, 1),
            },
            Codes::Map(map) => {
                let mut code = 0;
                for (n, &b) in bytes[at..].iter().take(4).enumerate() {
                    code = code << 8 | b as u32;
                    if map.lookup_cid_code(code, n as u8 + 1).is_some() {
                        return (code, n + 1);
                    }
                }
                (0, 1)
            }
        }
    }

    /// The codes read so far, to look codes up in with [`Font::code`].
    pub fn known(&self) -> std::cell::RefMut<'_, Known> {
        self.known.borrow_mut()
    }

    #[inline]
    pub fn code(&self, code: u32, known: &mut Known) -> Code {
        if let Some(c) = known.get(code) {
            return c;
        }
        let (advance, text) = self.work_out(code);
        let c = known.code(advance, text);
        known.put(code, c);
        c
    }

    fn work_out(&self, code: u32) -> (f32, Option<BfString>) {
        match &self.source {
            Source::Table => (0.0, None),
            Source::Simple(s) => {
                // Every simple font's codes are one byte.
                let code = code as u8;
                let advance = match &s.widths.table {
                    Some(t) => s.advance(t[code as usize]),
                    None if s.kind == SimpleKind::Type3 => s.advance(s.widths.missing),
                    None => self.ask(code as u32).0,
                };
                let text = match s.text(code) {
                    Answer::Text(t) => t,
                    Answer::AskWhole => self.ask(code as u32).1,
                };
                (advance, text)
            }
            Source::Composite(c) => {
                let glyph = self.glyph(code);
                (c.advance(glyph), c.text(code, glyph))
            }
        }
    }

    /// The number of a composite font's glyph (CID).
    fn glyph(&self, code: u32) -> u32 {
        match &self.codes {
            Codes::Map(m) => (1..=4)
                .find_map(|n| m.lookup_cid_code(code, n))
                .unwrap_or(0),
            _ => code,
        }
    }

    /// The advance and text of a code by hayro's font.
    fn ask(&self, code: u32) -> (f32, Option<BfString>) {
        match self.whole().map(|f| f.glyph(GlyphId::NOTDEF, code)) {
            Some(FontGlyph::Outline(g)) => (g.advance_width().unwrap_or(0.0), g.as_unicode()),
            Some(FontGlyph::Type3(g)) => (g.advance_width(), g.as_unicode()),
            None => (0.0, None),
        }
    }

    /// The right edge of a glyph's shape, for a glyph without a width. `None` when it draws
    /// nothing, or the PDF does not hold the font.
    pub fn right_edge(&self, code: u32) -> Option<f64> {
        let font = self.embedded.then(|| self.whole())??;
        let FontGlyph::Outline(glyph) = font.glyph(font.map_code(code), code) else {
            return None;
        };
        let bounds = glyph.outline().bounding_box();
        (bounds.width() > 0.0).then_some(bounds.x1)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SimpleKind {
    Type1,
    TrueType,
    Type3,
}

/// A font of one-byte codes.
struct Simple {
    kind: SimpleKind,
    widths: Widths,
    to_unicode: Option<Rc<CMap>>,
    encoding: Encoding,
    /// Glyph names that the font gives to codes itself.
    names: HashMap<u8, Box<str>>,
    symbols: bool,
    embedded: bool,
    /// The width of a Type 3 font's own unit, as part of the font size.
    unit: Option<f32>,
}

enum Answer {
    Text(Option<BfString>),
    /// The dictionary does not say: hayro's font must be asked.
    AskWhole,
}

impl Simple {
    fn advance(&self, width: f32) -> f32 {
        self.unit.map_or(width, |u| width * u * 1000.0)
    }

    fn text(&self, code: u8) -> Answer {
        if let Some(t) = self
            .to_unicode
            .as_ref()
            .and_then(|m| m.lookup_bf_string(code as u32))
        {
            // Some PDFs map codes to U+0000 by mistake; hayro goes on to the names then,
            // except for TrueType fonts.
            if self.kind == SimpleKind::TrueType || t != BfString::Char('\0') {
                return Answer::Text(Some(t));
            }
        }
        if self.kind != SimpleKind::Type3 && self.symbols {
            return Answer::AskWhole;
        }
        if let Some(name) = self.names.get(&code) {
            return Answer::Text(name_text(name));
        }
        let by = |e: Encoding| e.texts().and_then(|t| t[code as usize].clone());
        let text = by(self.encoding);
        if text.is_some() {
            return Answer::Text(text);
        }
        match (self.kind, self.encoding) {
            (SimpleKind::Type3, _) => Answer::Text(None),
            // The codes of the font program's own encoding.
            (SimpleKind::Type1, Encoding::BuiltIn) if self.embedded => Answer::AskWhole,
            (_, Encoding::BuiltIn) => Answer::Text(by(Encoding::Standard)),
            // A code the encoding does not have: a TrueType font that is embedded falls back
            // to the standard encoding, if its program can be read.
            (SimpleKind::TrueType, _) if self.embedded && by(Encoding::Standard).is_some() => {
                Answer::AskWhole
            }
            _ => Answer::Text(None),
        }
    }
}

/// The widths of a font of one-byte codes.
struct Widths {
    table: Option<Box<[f32; 256]>>,
    /// For codes the table does not have.
    missing: f32,
}

impl Widths {
    /// `None` when the range of codes ends before it starts, which hayro refuses.
    fn read(dict: &Dict<'_>, missing_from: Option<&Dict<'_>>) -> Option<Self> {
        let missing = missing_from
            .and_then(|d| d.get::<f32>(MISSING_WIDTH))
            .unwrap_or(0.0);
        let first = dict.get::<usize>(FIRST_CHAR);
        let last = dict.get::<usize>(LAST_CHAR);
        let table = match (first, last, dict.get::<Array<'_>>(WIDTHS)) {
            (Some(first), Some(last), Some(w)) => {
                let n = last.checked_sub(first)?.checked_add(1)?;
                let mut table = Box::new([missing; 256]);
                if let Some(t) = table.get_mut(first..) {
                    for (t, w) in t.iter_mut().zip(w.iter::<f32>().take(n)) {
                        *t = w;
                    }
                }
                Some(table)
            }
            _ => None,
        };
        Some(Widths { table, missing })
    }
}

/// Whether the PDF holds the font program.
fn embeds(descriptor: &Dict<'_>) -> bool {
    [FONT_FILE, FONT_FILE2, FONT_FILE3]
        .iter()
        .any(|k| descriptor.contains_key(k))
}

/// A font of longer codes, each naming a glyph by its number (CID).
struct Composite {
    /// By the glyph's number; NaN where the font gives none.
    widths: Vec<f32>,
    /// For the glyphs without one.
    width: f32,
    texts: Texts,
    /// For vertical writing.
    down: Option<Down>,
}

enum Texts {
    /// The font's own map, by code.
    ByCode(Rc<CMap>),
    /// The map of one of Adobe's collections for Chinese, Japanese and Korean, by the glyph's
    /// number. A font of a collection needs none of its own.
    ByGlyph(Rc<CMap>),
    None,
}

impl Composite {
    fn width(&self, glyph: u32) -> f32 {
        match self.widths.get(glyph as usize) {
            Some(w) if !w.is_nan() => *w,
            _ => self.width,
        }
    }

    fn advance(&self, glyph: u32) -> f32 {
        match &self.down {
            Some(d) => d.own.get(&glyph).copied().unwrap_or(d.advance),
            None => self.width(glyph),
        }
    }

    fn text(&self, code: u32, glyph: u32) -> Option<BfString> {
        match &self.texts {
            Texts::ByCode(m) => m.lookup_bf_string(code),
            Texts::ByGlyph(m) => m.lookup_bf_string(glyph),
            Texts::None => None,
        }
    }
}

/// The advances of vertical writing.
struct Down {
    advance: f32,
    /// Of the glyphs with their own.
    own: HashMap<u32, f32>,
}

impl Down {
    fn read(descendant: &Dict<'_>) -> Self {
        let [_, advance] = descendant.get(DW2).unwrap_or([880.0, -1000.0]);
        let mut own = HashMap::new();
        let mut set = |glyph: u32, advance: f32| {
            if glyph <= MOST_GLYPHS {
                own.insert(glyph, advance);
            }
        };
        if let Some(w2) = descendant.get::<Array<'_>>(W2) {
            let mut items = w2.flex_iter();
            loop {
                if let Some((first, list)) = items.next::<(u32, Array<'_>)>() {
                    let mut list = list.iter::<f32>();
                    let mut glyph = first;
                    // Each with the place of its origin.
                    while let (Some(w), Some(_), Some(_)) = (list.next(), list.next(), list.next())
                    {
                        set(glyph, w);
                        glyph = glyph.saturating_add(1);
                    }
                } else if let Some((first, last, w, _, _)) =
                    items.next::<(u32, u32, f32, f32, f32)>()
                {
                    for glyph in first..=last.min(MOST_GLYPHS) {
                        set(glyph, w);
                    }
                } else {
                    break;
                }
            }
        }
        Down { advance, own }
    }
}

/// The highest glyph number that a PDF may use. Higher ones are left out: a damaged range could
/// otherwise ask for 16 GB.
const MOST_GLYPHS: u32 = 0xFFFF;

/// The widths of a composite font by glyph number.
fn composite_widths(descendant: &Dict<'_>) -> Vec<f32> {
    let mut widths = Vec::new();
    let Some(array) = descendant.get::<Array<'_>>(W) else {
        return widths;
    };
    let mut set = |cid: u32, w: f32| {
        if cid <= MOST_GLYPHS {
            let cid = cid as usize;
            if widths.len() <= cid {
                widths.resize(cid + 1, f32::NAN);
            }
            widths[cid] = w;
        }
    };
    let mut items = array.flex_iter();
    loop {
        if let Some((mut first, list)) = items.next::<(u32, Array<'_>)>() {
            for w in list.iter::<f32>() {
                set(first, w);
                first = first.saturating_add(1);
            }
        } else if let Some((first, last, w)) = items.next::<(u32, u32, f32)>() {
            for cid in first..=last.min(MOST_GLYPHS) {
                set(cid, w);
            }
        } else {
            return widths;
        }
    }
}

/// The collection that a composite font says its glyph numbers are of.
fn glyph_collection(descendant: &Dict<'_>) -> Option<CidFamily> {
    use hayro_syntax::object::String;
    let info = descendant.get::<Dict<'_>>(CIDSYSTEMINFO)?;
    let registry = info.get::<String<'_>>(REGISTRY)?;
    let ordering = info.get::<String<'_>>(ORDERING)?;
    Some(CidFamily::from_registry_ordering(&registry, &ordering))
}

/// One of the maps that every PDF reader has, which hayro-cmap holds packed. Unpacking one takes
/// a millisecond, so the last few are kept for the fonts and documents after this one.
fn known_map(name: CMapName<'_>) -> Option<Rc<CMap>> {
    type Maps = Vec<(Box<[u8]>, Rc<CMap>)>;
    thread_local! {
        static MAPS: RefCell<Maps> = const { RefCell::new(Vec::new()) };
    }
    MAPS.with_borrow_mut(|maps| {
        if let Some((_, m)) = maps.iter().find(|(n, _)| **n == *name.to_bytes()) {
            return Some(m.clone());
        }
        let map = Rc::new(CMap::parse(load_embedded(name)?, load_embedded)?);
        if maps.len() >= 4 {
            maps.remove(0);
        }
        maps.push((name.to_bytes().into(), map.clone()));
        Some(map)
    })
}

/// The font's own map from codes to Unicode.
fn to_unicode(dict: &Dict<'_>) -> Option<Rc<CMap>> {
    if let Some(map) = dict.get::<Stream<'_>>(TO_UNICODE) {
        let map = stream::with_buffer(|buffer| {
            stream::data(&map, buffer).map(|data| CMap::parse(&data, load_embedded))
        });
        if let Some(map) = map {
            return map.map(Rc::new);
        }
    }
    let name = dict.get::<Name<'_>>(TO_UNICODE)?;
    known_map(CMapName::from_bytes(&name))
}

/// The encodings that name the glyph of each code.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Encoding {
    /// The font's own, or none given.
    BuiltIn,
    Standard,
    MacRoman,
    MacExpert,
    WinAnsi,
}

impl Encoding {
    fn of(name: Option<Name<'_>>) -> Self {
        match name.as_deref() {
            Some(WIN_ANSI_ENCODING) => Encoding::WinAnsi,
            Some(MAC_ROMAN_ENCODING) => Encoding::MacRoman,
            Some(MAC_EXPERT_ENCODING) => Encoding::MacExpert,
            Some(STANDARD_ENCODING) => Encoding::Standard,
            _ => Encoding::BuiltIn,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Encoding::BuiltIn => "",
            Encoding::Standard => "/Encoding/StandardEncoding",
            Encoding::MacRoman => "/Encoding/MacRomanEncoding",
            Encoding::MacExpert => "/Encoding/MacExpertEncoding",
            Encoding::WinAnsi => "/Encoding/WinAnsiEncoding",
        }
    }

    /// The text of each of the encoding's codes, by hayro's tables, read once for the process.
    fn texts(self) -> Option<&'static [Option<BfString>]> {
        static TABLES: [OnceLock<Vec<Option<BfString>>>; 5] = [const { OnceLock::new() }; 5];
        if self == Encoding::BuiltIn {
            return None;
        }
        Some(TABLES[self as usize].get_or_init(|| {
            let dict = format!("<</Subtype/Type3{}>>", self.name());
            made(dict.as_bytes(), |font| {
                (0..256).map(|c| glyph_text(font, c)).collect()
            })
            .unwrap_or_else(|| vec![None; 256])
        }))
    }
}

/// The encoding a font of one-byte codes starts from, and the codes it names itself.
fn encoding(dict: &Dict<'_>) -> (Encoding, HashMap<u8, Box<str>>) {
    let mut names = HashMap::new();
    let Some(encoding) = dict.get::<Dict<'_>>(ENCODING) else {
        return (Encoding::of(dict.get::<Name<'_>>(ENCODING)), names);
    };
    if let Some(differences) = encoding.get::<Array<'_>>(DIFFERENCES) {
        let mut code = 0i64;
        for item in differences.iter::<Object<'_>>() {
            match item {
                Object::Number(n) => code = n.as_i64(),
                Object::Name(n) => {
                    if let Ok(code) = u8::try_from(code) {
                        names.insert(code, n.as_str().into());
                    }
                    code = code.saturating_add(1);
                }
                _ => {}
            }
        }
    }
    (Encoding::of(encoding.get::<Name<'_>>(BASE_ENCODING)), names)
}

/// The text of a glyph by its name ("eacute", "f_i", "uni05D0"), by hayro's tables. They are
/// asked through a font made for it: a Type 3 font that gives the name to one code costs the
/// parse of its dictionary and nothing else. Names are kept for the documents after this one.
fn name_text(name: &str) -> Option<BfString> {
    thread_local! {
        static NAMES: RefCell<HashMap<Box<str>, Option<BfString>>> = RefCell::default();
    }
    NAMES.with_borrow_mut(|names| {
        if let Some(t) = names.get(name) {
            return t.clone();
        }
        let mut dict = b"<</Subtype/Type3/Encoding<</Differences[1/".to_vec();
        for b in name.bytes() {
            if b.is_ascii_alphanumeric() {
                dict.push(b);
            } else {
                dict.extend(format!("#{b:02X}").bytes());
            }
        }
        dict.extend(b"]>>>>");
        let text = made(&dict, |font| glyph_text(font, 1)).flatten();
        // A document can make up names; those of real fonts are a few thousand, and short.
        if names.len() >= 10_000 {
            names.clear();
        }
        if name.len() <= 40 {
            names.insert(name.into(), text.clone());
        }
        text
    })
}

/// Every code of a font that only says which standard font it is and in which encoding:
/// "Helvetica", "WinAnsiEncoding". Kept for the documents after this one, which name the same
/// few.
fn standard(base: &str, encoding: Encoding, true_type: bool) -> Known {
    type Key = (Box<str>, Encoding, bool);
    thread_local! {
        static FONTS: RefCell<HashMap<Key, Known>> = RefCell::default();
    }
    FONTS.with_borrow_mut(|fonts| {
        let key = (base.into(), encoding, true_type);
        if let Some(k) = fonts.get(&key) {
            return k.clone();
        }
        let mut dict = b"<</Subtype/".to_vec();
        dict.extend(if true_type { TRUE_TYPE } else { TYPE1 });
        dict.extend(b"/BaseFont/");
        for b in base.bytes() {
            dict.extend(format!("#{b:02X}").bytes());
        }
        dict.extend(encoding.name().bytes());
        dict.extend(b">>");
        let mut known = Known::default();
        made(&dict, |font| {
            for code in 0..256 {
                let c = match font.glyph(GlyphId::NOTDEF, code) {
                    FontGlyph::Outline(g) => {
                        known.code(g.advance_width().unwrap_or(0.0), g.as_unicode())
                    }
                    FontGlyph::Type3(_) => known.code(0.0, None),
                };
                known.put(code, c);
            }
        });
        if fonts.len() >= 100 {
            fonts.clear();
        }
        fonts.insert(key, known.clone());
        known
    })
}

/// hayro's font for a dictionary made here.
fn made<R>(dict: &[u8], f: impl FnOnce(&hayro_font::Font<'_>) -> R) -> Option<R> {
    let dict = Dict::from_bytes(dict)?;
    Hayro::new().font(&dict).map(|font| f(&font))
}

fn glyph_text(font: &hayro_font::Font<'_>, code: u32) -> Option<BfString> {
    match font.glyph(GlyphId::NOTDEF, code) {
        FontGlyph::Outline(g) => g.as_unicode(),
        FontGlyph::Type3(g) => g.as_unicode(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every reader of a font that is not embedded depends on it.
    #[test]
    fn hayro_takes_the_stand_in_font() {
        let dict = b"<</Subtype/TrueType/BaseFont/Unheard-Of/FirstChar 65/LastChar 65\
                     /Widths[700]/FontDescriptor<</FontName/Unheard-Of/Flags 32>>>>";
        let found = made(dict, |font| match font.glyph(GlyphId::NOTDEF, 65) {
            FontGlyph::Outline(g) => (g.advance_width(), g.as_unicode()),
            FontGlyph::Type3(_) => panic!("not a Type 3 font"),
        });
        assert_eq!(found, Some((Some(700.0), Some(BfString::Char('A')))));
    }

    #[test]
    fn names_and_encodings_read_by_hayro_s_tables() {
        assert_eq!(name_text("eacute"), Some(BfString::Char('é')));
        assert_eq!(name_text("uni05D0"), Some(BfString::Char('א')));
        assert_eq!(name_text("no such / name #"), None);
        let at = |e: Encoding, code: usize| e.texts().unwrap()[code].clone();
        assert_eq!(at(Encoding::WinAnsi, 0x80), Some(BfString::Char('€')));
        assert_eq!(at(Encoding::MacRoman, 0x8A), Some(BfString::Char('ä')));
        assert_eq!(at(Encoding::Standard, 0xA1), Some(BfString::Char('¡')));
    }

    /// A range of a hostile file cannot ask for 16 GB.
    #[test]
    fn widths_past_the_last_glyph_number_are_left_out() {
        let dict = b"<</W[1[250 500]65530 4294967295 700 4294967295[1 2 3]]>>";
        let widths = composite_widths(&Dict::from_bytes(dict).unwrap());
        assert_eq!(widths.len(), 65_536);
        assert_eq!((widths[2], widths[65_535]), (500.0, 700.0));
        assert!(widths[0].is_nan());
    }
}
