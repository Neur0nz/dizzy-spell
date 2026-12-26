//! Which installed font has a character, on Linux and Android. Linux asks fontconfig
//! (`fc-match`), whose index of the fonts is kept on disk, so nothing here reads the fonts.
//! Where it cannot answer, the installed fonts are listed once, on the first character the
//! loaded fonts lack, and each font's character map is read only while looking for one.
//! Android has no fontconfig, and fontdb lists no system fonts there, so its font folders
//! ([`ANDROID_FONTS`]) are listed; a Linux system without `fc-match` lists what fontdb finds.

use std::path::PathBuf;

use iced::advanced::graphics::text::cosmic_text::fontdb;
use iced::advanced::graphics::text::cosmic_text::skrifa::{FontRef, MetadataProvider};

pub struct Finder {
    locale: String,
    /// The fonts fontconfig named so far, with their character sets: a Chinese name's other
    /// characters are in the font found for its first, so fontconfig is asked once a font
    /// rather than once a character.
    #[cfg(not(target_os = "android"))]
    named: Vec<(PathBuf, String)>,
    /// The font with colour emoji, and its character set.
    #[cfg(not(target_os = "android"))]
    emoji: Option<(PathBuf, String)>,
    /// Every installed font, listed on the first character fontconfig did not answer for.
    listed: Option<fontdb::Database>,
    /// The listed fonts picked so far, tried first: reading a font's character map maps its
    /// file, and the next character of a name is most likely in the font of the last.
    picked: Vec<fontdb::ID>,
}

impl Finder {
    pub fn new(locale: &str) -> Option<Finder> {
        Some(Finder {
            locale: locale.to_string(),
            #[cfg(not(target_os = "android"))]
            named: Vec::new(),
            #[cfg(not(target_os = "android"))]
            emoji: None,
            listed: None,
            picked: Vec::new(),
        })
    }

    /// The file of a font that draws `c`, if any installed font has it.
    pub fn files_for(&mut self, c: char) -> Option<PathBuf> {
        #[cfg(not(target_os = "android"))]
        {
            let point = u32::from(c);
            if emoji(c) {
                // Of the fonts with an emoji fontconfig may well name one that has it in
                // black and white, unless it is asked for the emoji font.
                self.emoji = self.emoji.take().or_else(|| fc_match("emoji", c));
                if let Some((file, set)) = &self.emoji {
                    if in_charset(set, point) {
                        return Some(file.clone());
                    }
                }
            }
            if let Some((file, _)) = self.named.iter().find(|(_, set)| in_charset(set, point)) {
                return Some(file.clone());
            }
            if let Some((file, charset)) = fc_match("", c) {
                self.named.push((file.clone(), charset));
                return Some(file);
            }
        }
        self.listed_file_for(c)
    }

    fn listed_file_for(&mut self, c: char) -> Option<PathBuf> {
        let db = self.listed.get_or_insert_with(installed);
        let has = |face: &fontdb::FaceInfo| {
            db.with_face_data(face.id, |data, index| {
                FontRef::from_index(data, index).is_ok_and(|f| draws(&f, c))
            })
            .unwrap_or(false)
        };
        // A font picked before; the families the font system would try first, in its order;
        // then any font with it.
        let again = self
            .picked
            .iter()
            .filter_map(|&id| db.face(id))
            .find(|f| has(f));
        let face = again.or_else(|| {
            let preferred = super::preferred(c, &self.locale);
            let named = preferred.iter().find_map(|name| {
                db.faces()
                    .find(|f| f.families.iter().any(|(n, _)| n == name) && has(f))
            });
            named.or_else(|| db.faces().find(|f| has(f)))
        })?;
        if !self.picked.contains(&face.id) {
            self.picked.push(face.id);
        }
        match &face.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => Some(path.clone()),
            fontdb::Source::Binary(_) => None,
        }
    }
}

/// Where Android keeps its fonts: the system's, and those a phone's maker adds (newer
/// Androids). A folder that is not there lists nothing.
const ANDROID_FONTS: [&str; 2] = ["/system/fonts", "/product/fonts"];

/// Every installed font, listed. fontdb's `load_system_fonts` lists nothing on Android, so
/// there the font folders are listed instead.
fn installed() -> fontdb::Database {
    if cfg!(target_os = "android") {
        return listed(&ANDROID_FONTS);
    }
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    db
}

/// The fonts in `dirs` and the folders in them.
fn listed(dirs: &[&str]) -> fontdb::Database {
    let mut db = fontdb::Database::new();
    for dir in dirs {
        db.load_fonts_dir(dir);
    }
    db
}

/// Whether the font has a character of its own for `c`: glyph 0 stands for one it lacks.
fn draws(font: &FontRef, c: char) -> bool {
    font.charmap().map(c).is_some_and(|g| g.to_u32() != 0)
}

/// Whether `c` is shown as an emoji, in colour, where nothing asks for either: Unicode's
/// `Emoji_Presentation`, and the blocks that hold little else.
#[cfg(not(target_os = "android"))]
fn emoji(c: char) -> bool {
    matches!(
        u32::from(c),
        0x231A..=0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD..=0x25FE
            | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1
            | 0x26AA..=0x26AB | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26CE | 0x26D4
            | 0x26EA | 0x26F2..=0x26F3 | 0x26F5 | 0x26FA | 0x26FD | 0x2705
            | 0x270A..=0x270B | 0x2728 | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757
            | 0x2795..=0x2797 | 0x27B0 | 0x27BF | 0x2B1B..=0x2B1C | 0x2B50 | 0x2B55
            | 0x1F004 | 0x1F0CF | 0x1F18E | 0x1F191..=0x1F19A | 0x1F1E6..=0x1F1FF
            | 0x1F201..=0x1F265 | 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF
            | 0x1F7E0..=0x1F7F0 | 0x1F900..=0x1F9FF | 0x1FA70..=0x1FAFF
    )
}

/// fontconfig's best font of `family` (any, when empty) for `c` and that font's character set,
/// if the font has it:
/// fc-match answers with its nearest font even when none has the character.
#[cfg(not(target_os = "android"))]
fn fc_match(family: &str, c: char) -> Option<(PathBuf, String)> {
    let out = std::process::Command::new("fc-match")
        .arg("--format=%{file}\n%{charset}")
        .arg(format!("{family}:charset={:x}", u32::from(c)))
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let out = String::from_utf8(out.stdout).ok()?;
    let (file, charset) = out.split_once('\n')?;
    (!file.is_empty() && in_charset(charset, u32::from(c)) && std::path::Path::new(file).is_file())
        .then(|| (PathBuf::from(file), charset.to_string()))
}

/// Whether `c` is in a fontconfig charset as `fc-match` prints it: hexadecimal code points
/// and ranges ("20-7e a0-17f 2010").
#[cfg_attr(target_os = "android", allow(dead_code))]
fn in_charset(charset: &str, c: u32) -> bool {
    charset.split_whitespace().any(|part| {
        let (lo, hi) = part.split_once('-').unwrap_or((part, part));
        match (u32::from_str_radix(lo, 16), u32::from_str_radix(hi, 16)) {
            (Ok(lo), Ok(hi)) => (lo..=hi).contains(&c),
            _ => false,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_charset_holds_its_points_and_ranges() {
        let set = "20-7e a0-17f 2010 4e00-9fff";
        assert!(in_charset(set, 0x41));
        assert!(in_charset(set, 0x2010));
        assert!(in_charset(set, 0x4e2d));
        assert!(!in_charset(set, 0x2011));
        assert!(!in_charset(set, 0x1f600));
        assert!(!in_charset("", 0x41));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn emoji_are_told_from_other_symbols() {
        for c in [
            '\u{1f389}',
            '\u{1f468}',
            '\u{2728}',
            '\u{1f1ee}',
            '\u{1fae0}',
        ] {
            assert!(emoji(c), "{c:?}");
        }
        for c in ['\u{2600}', '\u{2713}', '\u{4e2d}', '\u{5d0}'] {
            assert!(!emoji(c), "{c:?}");
        }
    }

    /// The Android way: font folders listed, and a font in them with the character picked
    /// (here the bundled fonts' folder, where only Plex Sans Hebrew has Hebrew letters).
    #[test]
    fn a_font_in_a_listed_folder_draws_the_character() {
        let mut finder = Finder::new("en-US").unwrap();
        finder.listed = Some(listed(&[concat!(env!("CARGO_MANIFEST_DIR"), "/fonts")]));
        let file = finder.listed_file_for('\u{5e9}').expect("a Hebrew font");
        let name = file.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("IBMPlexSansHebrew-"), "{file:?}");
        assert_eq!(finder.listed_file_for('\u{4e2d}'), None);
    }

    /// Where fontconfig cannot answer: a font with the character, read from its own map, and
    /// the font picked for one letter is the one for the next.
    #[test]
    fn a_listed_font_has_the_character_asked_for() {
        let mut finder = Finder::new("en-US").unwrap();
        let Some(file) = finder.listed_file_for('A') else {
            // No fonts installed here.
            return;
        };
        let data = std::fs::read(&file).unwrap();
        assert!(
            FontRef::fonts(&data).flatten().any(|f| draws(&f, 'A')),
            "{file:?}"
        );
        assert_eq!(finder.picked.len(), 1);
        assert_eq!(finder.listed_file_for('B'), Some(file));
        assert_eq!(finder.picked.len(), 1);
        assert_eq!(finder.listed_file_for('\u{10ffff}'), None);
    }
}
