//! Draw text.
pub mod cache;
pub mod editor;
mod emoji;
mod fitted;
pub mod glyph;
#[cfg(windows)]
mod native;
pub mod paragraph;

pub use cache::Cache;
pub use editor::Editor;
pub use paragraph::Paragraph;

pub use cosmic_text;

use crate::core::alignment;
use crate::core::font::{self, Font};
use crate::core::text::{Alignment, Shaping, Wrapping};
use crate::core::{Color, Pixels, Point, Rectangle, Size, Transformation};

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{self, AtomicU32};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

/// A text primitive.
#[derive(Debug, Clone, PartialEq)]
pub enum Text {
    /// A paragraph.
    #[allow(missing_docs)]
    Paragraph {
        paragraph: paragraph::Weak,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    },
    /// An editor.
    #[allow(missing_docs)]
    Editor {
        editor: editor::Weak,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
        transformation: Transformation,
    },
    /// Some cached text.
    Cached {
        /// The contents of the text.
        content: String,
        /// The bounds of the text.
        bounds: Rectangle,
        /// The color of the text.
        color: Color,
        /// The size of the text in logical pixels.
        size: Pixels,
        /// The line height of the text.
        line_height: Pixels,
        /// The font of the text.
        font: Font,
        /// The horizontal alignment of the text.
        align_x: Alignment,
        /// The vertical alignment of the text.
        align_y: alignment::Vertical,
        /// The shaping strategy of the text.
        shaping: Shaping,
        /// The clip bounds of the text.
        clip_bounds: Rectangle,
    },
    /// Some raw text.
    #[allow(missing_docs)]
    Raw {
        raw: Raw,
        transformation: Transformation,
    },
}

impl Text {
    /// Returns the visible bounds of the [`Text`].
    pub fn visible_bounds(&self) -> Option<Rectangle> {
        match self {
            Text::Paragraph {
                position,
                paragraph,
                clip_bounds,
                transformation,
                ..
            } => Rectangle::new(*position, paragraph.min_bounds)
                .intersection(clip_bounds)
                .map(|bounds| bounds * *transformation),
            Text::Editor {
                editor,
                position,
                clip_bounds,
                transformation,
                ..
            } => Rectangle::new(*position, editor.bounds)
                .intersection(clip_bounds)
                .map(|bounds| bounds * *transformation),
            // Patched for dizzy-spell: where the text is centred or ends at its position,
            // that is not its box's corner, and how wide it is is not known here. Upstream
            // took the box to start there, and the software renderer left old text behind.
            Text::Cached {
                bounds,
                clip_bounds,
                align_x,
                align_y,
                ..
            } => {
                let from_corner = matches!(
                    align_x,
                    Alignment::Default | Alignment::Left | Alignment::Justified
                ) && *align_y == alignment::Vertical::Top;

                if from_corner {
                    bounds.intersection(clip_bounds)
                } else {
                    Some(*clip_bounds)
                }
            }
            Text::Raw { raw, .. } => Some(raw.clip_bounds),
        }
    }
}

/// The regular variant of the [Fira Sans] font.
///
/// It is loaded as part of the default fonts when the `fira-sans`
/// feature is enabled.
///
/// [Fira Sans]: https://mozilla.github.io/Fira/
#[cfg(feature = "fira-sans")]
pub const FIRA_SANS_REGULAR: &[u8] =
    include_bytes!("../fonts/FiraSans-Regular.ttf").as_slice();

/// Returns the global [`FontSystem`].
///
/// It starts with iced's own fonts and none of the system's (dizzy-spell patch): upstream
/// read every font installed (`cosmic_text::FontSystem::new_with_fonts`) before the first
/// frame. The program loads the fonts it brings, and a system font only once some text has a
/// character no loaded font draws ([`take_missing`], [`FontSystem::add_font_file`]).
pub fn font_system() -> &'static RwLock<FontSystem> {
    static FONT_SYSTEM: OnceLock<RwLock<FontSystem>> = OnceLock::new();

    FONT_SYSTEM.get_or_init(|| {
        let mut db = cosmic_text::fontdb::Database::new();
        let _ = db.load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(
            include_bytes!("../fonts/Iced-Icons.ttf").as_slice(),
        )));
        #[cfg(feature = "fira-sans")]
        let _ = db.load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(
            include_bytes!("../fonts/FiraSans-Regular.ttf").as_slice(),
        )));
        let locale =
            sys_locale::get_locale().unwrap_or_else(|| String::from("en-US"));

        RwLock::new(FontSystem {
            raw: cosmic_text::FontSystem::new_with_locale_and_db(locale, db),
            loaded_fonts: HashSet::new(),
            version: Version::default(),
        })
    })
}

/// The characters some text had that no loaded font draws, not yet handed out.
static MISSING: Mutex<Vec<char>> = Mutex::new(Vec::new());

/// Every character ever put in [`MISSING`], so that each is asked for once.
static ASKED: Mutex<Option<HashSet<char>>> = Mutex::new(None);

/// What runs when a character joins [`MISSING`].
static ON_MISSING: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Run `notify` (once set, from any thread that lays out text, with the font system locked)
/// each time some text has characters no loaded font draws; [`take_missing`] hands them out.
/// Only the first call sets it.
pub fn on_missing(notify: impl Fn() + Send + Sync + 'static) {
    let _ = ON_MISSING.set(Box::new(notify));
}

/// The characters laid out since the last call that no loaded font draws. Each comes once.
pub fn take_missing() -> Vec<char> {
    std::mem::take(&mut *MISSING.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Note the characters of `buffer`'s shaped lines that came out as no glyph at all (glyph
/// 0, the font's .notdef): cosmic-text found no loaded font with them.
pub(crate) fn note_missing(buffer: &cosmic_text::Buffer) {
    let mut found = Vec::new();

    for line in &buffer.lines {
        let text = line.text();
        // The bundled fonts draw every ASCII character that shows.
        if text.is_ascii() {
            continue;
        }
        let Some(layout) = line.layout_opt() else {
            continue;
        };
        for glyph in layout.iter().flat_map(|l| &l.glyphs) {
            if glyph.glyph_id != 0 {
                continue;
            }
            let Some(part) = text.get(glyph.start..glyph.end) else {
                continue;
            };
            // A cluster with no glyph holds the marks that go with its character too (an
            // emoji's variation selector, the joiners between emoji); they show nothing.
            found.extend(part.chars().filter(|&c| {
                !c.is_control() && !c.is_whitespace() && !default_ignorable(c)
            }));
        }
    }

    if found.is_empty() {
        return;
    }

    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    let asked = asked.get_or_insert_with(HashSet::new);
    found.retain(|c| asked.insert(*c));
    if found.is_empty() {
        return;
    }
    MISSING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(found);
    if let Some(notify) = ON_MISSING.get() {
        notify();
    }
}

/// Whether `c` is one of Unicode's default-ignorable code points: variation selectors,
/// joiners, direction marks, tags and the like, which show nothing of their own, so no font
/// need be loaded for them.
fn default_ignorable(c: char) -> bool {
    matches!(
        u32::from(c),
        0xAD | 0x34F
            | 0x61C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFF8
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// The font system's version, readable without its lock, for caches of shaped text.
static VERSION: AtomicU32 = AtomicU32::new(0);

/// [`FontSystem::version`], without taking the font system's lock (dizzy-spell patch): for
/// a cache of shaped text outside a [`Paragraph`](paragraph::Paragraph)'s own `compare`, to
/// know when to shape again with a font loaded since.
pub fn current_version() -> Version {
    Version(VERSION.load(atomic::Ordering::Acquire))
}

/// A set of system fonts.
pub struct FontSystem {
    raw: cosmic_text::FontSystem,
    loaded_fonts: HashSet<usize>,
    version: Version,
}

impl FontSystem {
    /// Returns the raw [`cosmic_text::FontSystem`].
    pub fn raw(&mut self) -> &mut cosmic_text::FontSystem {
        &mut self.raw
    }

    /// Loads a font from its bytes.
    pub fn load_font(&mut self, bytes: Cow<'static, [u8]>) {
        if let Cow::Borrowed(bytes) = bytes {
            let address = bytes.as_ptr() as usize;

            if !self.loaded_fonts.insert(address) {
                return;
            }
        }

        // Bytes that live as long as the program are not copied (dizzy-spell patch).
        let source = match bytes {
            Cow::Borrowed(bytes) => {
                cosmic_text::fontdb::Source::Binary(Arc::new(bytes))
            }
            Cow::Owned(bytes) => {
                cosmic_text::fontdb::Source::Binary(Arc::new(bytes))
            }
        };
        let _ = self.raw.db_mut().load_font_source(source);

        self.bump();
    }

    /// Adds every face of a font file read with [`FontFile::read`], unless it was added
    /// already. Returns whether any face is new (dizzy-spell patch).
    pub fn add_font_file(&mut self, file: FontFile) -> bool {
        let known = self.raw.db().faces().any(|face| match &face.source {
            cosmic_text::fontdb::Source::File(p)
            | cosmic_text::fontdb::Source::SharedFile(p, _) => *p == file.path,
            cosmic_text::fontdb::Source::Binary(_) => false,
        });
        if known || file.faces.is_empty() {
            return false;
        }
        for face in file.faces {
            let _ = self.raw.db_mut().push_face_info(face);
        }
        self.bump();
        true
    }

    fn bump(&mut self) {
        self.version = Version(self.version.0 + 1);
        VERSION.store(self.version.0, atomic::Ordering::Release);
    }

    /// Returns the current [`Version`] of the [`FontSystem`].
    ///
    /// Loading a font will increase the version of a [`FontSystem`].
    pub fn version(&self) -> Version {
        self.version
    }
}

/// What the font system keeps of a font file: which faces it has (dizzy-spell patch).
///
/// Read apart from the [`FontSystem`], whose lock laying out text waits for: a file on a hard
/// drive at rest takes a while.
#[derive(Debug)]
pub struct FontFile {
    path: PathBuf,
    faces: Vec<cosmic_text::fontdb::FaceInfo>,
}

impl FontFile {
    /// Reads the font file at `path`, mapped rather than into memory.
    pub fn read(path: PathBuf) -> std::io::Result<Self> {
        let mut db = cosmic_text::fontdb::Database::new();
        db.load_font_file(&path)?;
        let faces = db.faces().cloned().collect();

        Ok(Self { path, faces })
    }
}

/// A version number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Version(u32);

/// A weak reference to a [`cosmic_text::Buffer`] that can be drawn.
#[derive(Debug, Clone)]
pub struct Raw {
    /// A weak reference to a [`cosmic_text::Buffer`].
    pub buffer: Weak<cosmic_text::Buffer>,
    /// The position of the text.
    pub position: Point,
    /// The color of the text.
    pub color: Color,
    /// The clip bounds of the text.
    pub clip_bounds: Rectangle,
}

impl PartialEq for Raw {
    fn eq(&self, _other: &Self) -> bool {
        // TODO: There is no proper way to compare raw buffers
        // For now, no two instances of `Raw` text will be equal.
        // This should be fine, but could trigger unnecessary redraws
        // in the future.
        false
    }
}

/// Measures the dimensions of the given [`cosmic_text::Buffer`].
pub fn measure(buffer: &cosmic_text::Buffer) -> (Size, bool) {
    let (width, height, has_rtl) = buffer.layout_runs().fold(
        (0.0, 0.0, false),
        |(width, height, has_rtl), run| {
            (
                run.line_w.max(width),
                height + run.line_height,
                has_rtl || run.rtl,
            )
        },
    );

    (Size::new(width, height), has_rtl)
}

/// Aligns the given [`cosmic_text::Buffer`] with the given [`Alignment`]
/// and returns its minimum [`Size`].
pub fn align(
    buffer: &mut cosmic_text::Buffer,
    font_system: &mut cosmic_text::FontSystem,
    alignment: Alignment,
) -> Size {
    let (min_bounds, has_rtl) = measure(buffer);
    let mut needs_relayout = has_rtl;

    if let Some(align) = to_align(alignment) {
        let has_multiple_lines = buffer.lines.len() > 1
            || buffer.lines.first().is_some_and(|line| {
                line.layout_opt().is_some_and(|layout| layout.len() > 1)
            });

        if has_multiple_lines {
            for line in &mut buffer.lines {
                let _ = line.set_align(Some(align));
            }

            needs_relayout = true;
        } else if let Some(line) = buffer.lines.first_mut() {
            // `|=` as in iced 0.15 (dizzy-spell patch): with `=`, a line that runs right to left
            // stayed at the far end of its bounds.
            needs_relayout |= line.set_align(None);
        }
    }

    // TODO: Avoid relayout with some changes to `cosmic-text` (?)
    if needs_relayout {
        log::trace!("Relayouting paragraph...");

        buffer.set_size(
            font_system,
            Some(min_bounds.width),
            Some(min_bounds.height),
        );
    }

    min_bounds
}

/// Returns the attributes of the given [`Font`].
pub fn to_attributes(font: Font) -> cosmic_text::Attrs<'static> {
    let attributes = cosmic_text::Attrs::new()
        .family(to_family(font.family))
        .weight(to_weight(font.weight))
        .stretch(to_stretch(font.stretch));

    // Italics are the upright letters, slanted (dizzy-spell patch): the window brings no
    // italic font, and one asked for by its style shuts out every font that has none, so
    // that italic words in Hebrew or Chinese were drawn as boxes, and in Latin upright.
    match font.style {
        font::Style::Normal => attributes,
        font::Style::Italic | font::Style::Oblique => attributes
            .cache_key_flags(cosmic_text::CacheKeyFlags::FAKE_ITALIC),
    }
}

fn to_family(family: font::Family) -> cosmic_text::Family<'static> {
    match family {
        font::Family::Name(name) => cosmic_text::Family::Name(name),
        font::Family::SansSerif => cosmic_text::Family::SansSerif,
        font::Family::Serif => cosmic_text::Family::Serif,
        font::Family::Cursive => cosmic_text::Family::Cursive,
        font::Family::Fantasy => cosmic_text::Family::Fantasy,
        font::Family::Monospace => cosmic_text::Family::Monospace,
    }
}

fn to_weight(weight: font::Weight) -> cosmic_text::Weight {
    match weight {
        font::Weight::Thin => cosmic_text::Weight::THIN,
        font::Weight::ExtraLight => cosmic_text::Weight::EXTRA_LIGHT,
        font::Weight::Light => cosmic_text::Weight::LIGHT,
        font::Weight::Normal => cosmic_text::Weight::NORMAL,
        // Patched (vendor/README.md): Medium is IBM Plex's Text weight, 450, the one weight
        // between regular and semibold that the window bundles (its dark theme's text).
        font::Weight::Medium => cosmic_text::Weight(450),
        font::Weight::Semibold => cosmic_text::Weight::SEMIBOLD,
        font::Weight::Bold => cosmic_text::Weight::BOLD,
        font::Weight::ExtraBold => cosmic_text::Weight::EXTRA_BOLD,
        font::Weight::Black => cosmic_text::Weight::BLACK,
    }
}

fn to_stretch(stretch: font::Stretch) -> cosmic_text::Stretch {
    match stretch {
        font::Stretch::UltraCondensed => cosmic_text::Stretch::UltraCondensed,
        font::Stretch::ExtraCondensed => cosmic_text::Stretch::ExtraCondensed,
        font::Stretch::Condensed => cosmic_text::Stretch::Condensed,
        font::Stretch::SemiCondensed => cosmic_text::Stretch::SemiCondensed,
        font::Stretch::Normal => cosmic_text::Stretch::Normal,
        font::Stretch::SemiExpanded => cosmic_text::Stretch::SemiExpanded,
        font::Stretch::Expanded => cosmic_text::Stretch::Expanded,
        font::Stretch::ExtraExpanded => cosmic_text::Stretch::ExtraExpanded,
        font::Stretch::UltraExpanded => cosmic_text::Stretch::UltraExpanded,
    }
}

fn to_align(alignment: Alignment) -> Option<cosmic_text::Align> {
    match alignment {
        Alignment::Default => None,
        Alignment::Left => Some(cosmic_text::Align::Left),
        Alignment::Center => Some(cosmic_text::Align::Center),
        Alignment::Right => Some(cosmic_text::Align::Right),
        Alignment::Justified => Some(cosmic_text::Align::Justified),
    }
}

/// Converts some [`Shaping`] strategy to a [`cosmic_text::Shaping`] strategy.
pub fn to_shaping(shaping: Shaping, text: &str) -> cosmic_text::Shaping {
    match shaping {
        Shaping::Auto => {
            if text.is_ascii() {
                cosmic_text::Shaping::Basic
            } else {
                cosmic_text::Shaping::Advanced
            }
        }
        Shaping::Basic => cosmic_text::Shaping::Basic,
        Shaping::Advanced => cosmic_text::Shaping::Advanced,
    }
}

/// Converts some [`Wrapping`] strategy to a [`cosmic_text::Wrap`] strategy.
pub fn to_wrap(wrapping: Wrapping) -> cosmic_text::Wrap {
    match wrapping {
        Wrapping::None => cosmic_text::Wrap::None,
        Wrapping::Word => cosmic_text::Wrap::Word,
        Wrapping::Glyph => cosmic_text::Wrap::Glyph,
        Wrapping::WordOrGlyph => cosmic_text::Wrap::WordOrGlyph,
    }
}

/// Converts some [`Color`] to a [`cosmic_text::Color`].
pub fn to_color(color: Color) -> cosmic_text::Color {
    let [r, g, b, a] = color.into_rgba8();

    cosmic_text::Color::rgba(r, g, b, a)
}

/// A text renderer coupled to `iced_graphics`.
pub trait Renderer {
    /// Draws the given [`Raw`] text.
    fn fill_raw(&mut self, raw: Raw);
}
