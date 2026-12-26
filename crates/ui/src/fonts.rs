//! The fonts the window brings with it, and which of them a script falls back to.
//!
//! The window's text is IBM Plex Sans, and the query field's IBM Plex Mono. Neither has
//! Hebrew letters, so a Hebrew name or query took whatever system font cosmic-text found
//! for them: on Linux "Noto Sans Hebrew" if installed, else the first common fallback that
//! has them (Noto Sans, then DejaVu Sans, FreeSans...), on Windows Segoe UI. They look
//! unlike the rest. IBM Plex Sans Hebrew is drawn to match Plex Sans, and is bundled.
//!
//! Loading it is not enough. When the family asked for (Plex Sans, Plex Mono) lacks a
//! character, cosmic-text 0.15 (`FontFallbackIter`) tries, in order: the platform's list for
//! the character's script, the platform's common list, then every other font in the
//! database. A bundled font with its own family name comes up only in that last step, and
//! only if no font named before it has the letters. So the font system is given a fallback
//! list of its own, which puts Plex Sans Hebrew first for Hebrew on every platform and keeps
//! the platform's lists for everything else, but for the emoji font, which goes ahead of the
//! common fonts on every platform (on Windows it does already). A fallback family is taken only at the weight
//! asked for, so semibold Hebrew (a match in a name) comes from Plex Sans Hebrew SemiBold.
//!
//! No system font is read at start (the vendored iced_graphics no longer loads them all).
//! When some text has a character no loaded font draws (a Chinese or Arabic name, an emoji),
//! the text library says which ([`text::on_missing`]); a thread of its own asks the system
//! which font draws it (DirectWrite on Windows, fontconfig on Linux, the font folders on
//! Android), loads only that file (on Windows the bold one of its family too, for matches; and, the first
//! time, the emoji font), and the windows lay their text out again ([`arrivals`]).
//! Each character is asked for once a run. Until its font is in, it shows as a box: one
//! frame, or a few on a slow disk. iced's own text notices the load (the font system's
//! version); a cache of laid-out text of the window's own must check
//! [`text::current_version`] too, as the text-file preview's lines do (`crate::lines`).
//!
//! The thread runs in tests as well, so a system font may join the window's font system at
//! any moment, for a test's own text or another's. A test lays out what it measures in the
//! bundled fonts, or asserts only what holds with and without the system's font for it (an
//! Arabic name's highlight); one that needs every system font builds a font system of its
//! own rather than load them into the window's.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use iced::advanced::graphics::text::{self, cosmic_text as ct, font_system};
use unicode_script::{Script, UnicodeScript};

use crate::signal::Signal;

#[cfg(windows)]
#[path = "fonts_windows.rs"]
mod system;
#[cfg(not(windows))]
#[path = "fonts_scan.rs"]
mod system;

/// The family name of IBM Plex Sans Hebrew, in both bundled weights.
pub const HEBREW: &str = "IBM Plex Sans Hebrew";

/// Every bundled font file. IBM's own files (OFL, see `fonts/LICENSE-OFL.txt`): the family
/// and weight names fontdb matches on (name IDs 1, 2, 16, 17) are only right in those.
pub const FILES: [&[u8]; 8] = [
    include_bytes!("../fonts/IBMPlexSans-Regular.ttf"),
    // Plex Sans Text (450), drawn for small sizes: the dark theme's text (`crate::sans`).
    // From IBM's @ibm/plex-sans 2.0.0 package (woff2, saved as ttf; same 3.006 outlines).
    include_bytes!("../fonts/IBMPlexSans-Text.ttf"),
    include_bytes!("../fonts/IBMPlexSans-SemiBold.ttf"),
    // Strong text in previewed Markdown and sheet headers.
    include_bytes!("../fonts/IBMPlexSans-Bold.ttf"),
    include_bytes!("../fonts/IBMPlexMono-Regular.ttf"),
    // IBM Plex Sans Hebrew 1.1.0, from IBM's release (ttf).
    include_bytes!("../fonts/IBMPlexSansHebrew-Regular.ttf"),
    include_bytes!("../fonts/IBMPlexSansHebrew-SemiBold.ttf"),
    // Its Text weight (450), from IBM's @ibm/plex-sans-hebrew 1.1.0 package (woff2, saved as ttf).
    include_bytes!("../fonts/IBMPlexSansHebrew-Text.ttf"),
];

/// The platform's fallback lists with Plex Sans Hebrew first for Hebrew, and the emoji font
/// first of the common ones.
struct Fallback;

static PLATFORM: ct::PlatformFallback = ct::PlatformFallback;

impl ct::Fallback for Fallback {
    fn common_fallback(&self) -> &[&'static str] {
        // On Windows the emoji font is among the first; on Linux it is the last, behind
        // symbol fonts that have many an emoji in black and white, and Android has no list.
        #[cfg(windows)]
        return PLATFORM.common_fallback();
        #[cfg(not(windows))]
        {
            static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
            LIST.get_or_init(|| {
                ["Noto Color Emoji"]
                    .into_iter()
                    .chain(PLATFORM.common_fallback().iter().copied())
                    .collect()
            })
        }
    }

    fn forbidden_fallback(&self) -> &[&'static str] {
        PLATFORM.forbidden_fallback()
    }

    fn script_fallback(&self, script: Script, locale: &str) -> &[&'static str] {
        let platform = PLATFORM.script_fallback(script, locale);
        if script != Script::Hebrew {
            return platform;
        }
        // The platform's Hebrew fonts stay behind it, for the few Hebrew characters it lacks
        // (it has the letters, vowel points and most presentation forms, but no cantillation
        // marks and not every punctuation mark). The platforms' Hebrew lists do not depend on
        // the locale.
        static LIST: OnceLock<Vec<&'static str>> = OnceLock::new();
        LIST.get_or_init(|| {
            [HEBREW]
                .into_iter()
                .chain(platform.iter().copied())
                .collect()
        })
    }
}

/// Give the window's font system the fallback lists above and load the bundled fonts. Call
/// before any text is laid out: what was shaped before keeps the fonts it got. Only the first
/// call does anything.
pub fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(install_now);
}

fn install_now() {
    let mut fonts = font_system()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let raw = fonts.raw();
    // A font system over an empty database costs nothing to make; the real one's database
    // (the system's fonts and iced's own) moves over as it is.
    let empty = ct::FontSystem::new_with_locale_and_db(String::new(), Default::default());
    let (locale, db) = std::mem::replace(raw, empty).into_locale_and_db();
    *raw = ct::FontSystem::new_with_locale_and_db_and_fallback(locale.clone(), db, Fallback);
    for file in FILES {
        fonts.load_font(Cow::Borrowed(file));
    }
    let _ = LOCALE.set(locale);
    text::on_missing(|| {
        let (wanted, ring) = &WANTED;
        *wanted.lock().unwrap_or_else(PoisonError::into_inner) = true;
        ring.notify_one();
        static FINDER: std::sync::Once = std::sync::Once::new();
        FINDER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("dizzy-fonts".into())
                .spawn(find_fonts);
        });
    });
}

/// The font system's locale, for which form of a CJK character the system picks.
static LOCALE: OnceLock<String> = OnceLock::new();

/// Set when the text library has characters for [`find_fonts`].
static WANTED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Fonts were loaded.
static LOADED: Signal<()> = Signal::new();

/// The font thread: for each character the text library could not draw, the system's font
/// with it, loaded.
fn find_fonts() {
    let locale = LOCALE.get().map_or("en-US", String::as_str);
    let mut finder = system::Finder::new(locale);
    let mut first = true;
    loop {
        {
            let (wanted, ring) = &WANTED;
            let mut wanted = wanted.lock().unwrap_or_else(PoisonError::into_inner);
            while !*wanted {
                wanted = ring.wait(wanted).unwrap_or_else(PoisonError::into_inner);
            }
            *wanted = false;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        let mut missing = text::take_missing();
        if std::mem::take(&mut first) {
            // The emoji font goes in ahead of every other. A symbol font (DejaVu Sans, Segoe UI
            // Symbol) has many emoji in black and white: loaded for a star in some name, it
            // drew them from then on, and as none was missing any more the font with the
            // coloured ones was never asked for. First matters too: where no fallback is named
            // at the weight asked for (semibold), the font system takes them as they were
            // loaded.
            missing.insert(0, '\u{1f600}');
        }
        for c in missing {
            for file in finder.iter_mut().flat_map(|f| f.files_for(c)) {
                if !files.contains(&file) {
                    files.push(file);
                }
            }
        }
        if files.is_empty() {
            continue;
        }
        // Read before the lock is taken: the window's text waits for it.
        let files: Vec<_> = files
            .into_iter()
            .filter_map(|file| text::FontFile::read(file).ok())
            .collect();
        let mut new = false;
        {
            let mut fonts = font_system()
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            for file in files {
                new |= fonts.add_font_file(file);
            }
        }
        if new {
            LOADED.send(());
        }
    }
}

/// A wake each time system fonts were loaded, for the windows to lay their text out again
/// with them.
pub fn arrivals() -> impl iced::futures::Stream<Item = ()> {
    LOADED.newest(Duration::ZERO)
}

/// The families the font system itself tries for `c` before any other, in its order: what
/// to prefer where the system names no font of its own (`fonts_scan.rs`).
#[cfg_attr(windows, allow(dead_code))]
fn preferred(c: char, locale: &str) -> Vec<&'static str> {
    use ct::Fallback as _;
    let mut names = Fallback.script_fallback(c.script(), locale).to_vec();
    names.extend(Fallback.common_fallback());
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The family and weight each bundled Hebrew file gives fontdb: what cosmic-text matches
    /// the fallback name and the weight asked for against.
    #[test]
    fn the_hebrew_files_are_one_family_in_three_weights() {
        let mut db = ct::fontdb::Database::new();
        for file in &FILES[5..] {
            db.load_font_data(file.to_vec());
        }
        let mut faces: Vec<_> = db
            .faces()
            .map(|f| (f.families[0].0.clone(), f.weight.0))
            .collect();
        faces.sort();
        assert_eq!(
            faces,
            [
                (HEBREW.to_string(), 400),
                (HEBREW.to_string(), 450),
                (HEBREW.to_string(), 600)
            ]
        );
    }

    /// The faces `text` is drawn with in `family` at `weight`, each once, in order of use.
    fn faces_used(
        fonts: &mut ct::FontSystem,
        text: &str,
        family: &str,
        weight: ct::Weight,
    ) -> Vec<(String, u16)> {
        let attrs = ct::Attrs::new()
            .family(ct::Family::Name(family))
            .weight(weight);
        let line = ct::ShapeLine::new(
            fonts,
            text,
            &ct::AttrsList::new(&attrs),
            ct::Shaping::Advanced,
            8,
        );
        let mut used = Vec::new();
        for word in line.spans.iter().flat_map(|s| &s.words) {
            for g in &word.glyphs {
                let face = fonts.db().face(g.font_id).unwrap();
                let face = (face.families[0].0.clone(), face.weight.0);
                if !used.contains(&face) {
                    used.push(face);
                }
            }
        }
        used
    }

    /// Hebrew in Plex Sans, regular and semibold, and in Plex Mono is drawn with Plex Sans
    /// Hebrew at the same weight; Latin stays in the family asked for.
    #[test]
    fn hebrew_falls_back_to_plex_sans_hebrew_at_the_weight_asked() {
        let cases = [
            ("IBM Plex Sans", ct::Weight::NORMAL, 400),
            ("IBM Plex Sans", ct::Weight::SEMIBOLD, 600),
            // The dark theme's text (`crate::sans`, iced's Medium, patched to 450): Plex
            // Sans Text for Latin.
            ("IBM Plex Sans", ct::Weight(450), 450),
            ("IBM Plex Mono", ct::Weight::NORMAL, 400),
        ];
        let check = |fonts: &mut ct::FontSystem, whose: &str| {
            for (family, weight, want) in cases {
                let used = faces_used(fonts, "report שלום.pdf", family, weight);
                assert!(
                    used.contains(&(HEBREW.to_string(), want)),
                    "{whose}, {family} {weight:?}: {used:?}"
                );
                assert!(
                    used.iter()
                        .all(|(name, _)| name == family || name == HEBREW),
                    "{whose}, {family} {weight:?}: {used:?}"
                );
            }
        };
        // Set up as `install` sets up the window's, with every system font loaded too: the
        // window loads system fonts one at a time as text needs them (an emoji's, say), and
        // one of them may have Hebrew letters. A system Hebrew font is there to lose to.
        // Its own font system: loading every system font into the window's would change
        // what the other tests in this binary lay out.
        let mut db = ct::fontdb::Database::new();
        for file in FILES {
            db.load_font_source(ct::fontdb::Source::Binary(std::sync::Arc::new(file)));
        }
        db.load_system_fonts();
        let mut all =
            ct::FontSystem::new_with_locale_and_db_and_fallback("en-US".to_string(), db, Fallback);
        check(&mut all, "every system font");
        // And the window's own, as `install` left it (with what system fonts other tests'
        // text has loaded so far).
        install();
        check(font_system().write().unwrap().raw(), "the window's");
    }
}
