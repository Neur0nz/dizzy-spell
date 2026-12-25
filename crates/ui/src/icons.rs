//! Interface glyphs (Material Symbols Rounded, see `assets/symbols/README.md`), the radio
//! and status dots, and placeholder file icons until the system's own have loaded.

use iced::widget::svg;
use iced::Color;

use appcore::menu::Glyph;
use engine::FileType;

fn css(c: Color) -> String {
    let [r, g, b, _] = c.into_rgba8();
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn handle(body: String, vb: u32) -> svg::Handle {
    let s =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {vb} {vb}">{body}</svg>"#);
    svg::Handle::from_memory(s.into_bytes())
}

/// The search glass: the app icon's spiral wand alone, one colour, no tile. Drawn with a
/// colour from the theme (`svg::Style::color`), so one picture serves every colour.
pub fn glass() -> svg::Handle {
    static GLASS: std::sync::OnceLock<svg::Handle> = std::sync::OnceLock::new();
    GLASS
        .get_or_init(|| {
            let full = include_str!("../assets/icon/tray/dizzy-spell-tray-black.svg");
            // The tray drawing fills its square; the glyph's own bounds, stroke included,
            // are about 58..225 on each axis.
            let tight = full.replacen(
                r#"viewBox="0 0 256 256" width="256" height="256""#,
                r#"viewBox="50 46 180 180""#,
                1,
            );
            svg::Handle::from_memory(tight.into_bytes())
        })
        .clone()
}

/// A Material Symbols Rounded icon (weight 400, from `assets/symbols`, Apache-2.0), filled
/// with one colour. Google draws them on `viewBox="0 -960 960 960"`, a 24px grid whose
/// pictures keep about 80 units clear on each side, much as our 16px controls did.
fn symbol(file: &str, fill: Color, view: &str) -> svg::Handle {
    let d = file
        .split_once(" d=\"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map_or("", |(d, _)| d);
    svg::Handle::from_memory(
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}"><path d="{d}" fill="{}"/></svg>"#,
            css(fill)
        )
        .into_bytes(),
    )
}

/// The whole square of a symbol.
const SQUARE: &str = "0 -960 960 960";

macro_rules! sym {
    ($name:literal) => {
        include_str!(concat!("../assets/symbols/", $name, ".svg"))
    };
}

/// A small filled triangle pointing down: a menu that opens, a section that is open.
/// Cropped to the triangle, so it fills its mark as the hand-drawn one did.
pub fn chevron(fill: Color) -> svg::Handle {
    symbol(sym!("arrow_drop_down"), fill, "250 -696 460 460")
}

/// `chevron` turned to point right: a closed section.
pub fn chevron_right(fill: Color) -> svg::Handle {
    symbol(sym!("arrow_right"), fill, "264 -710 460 460")
}

/// An arrow pointing left: back, in a phone's app bar.
pub fn back(fill: Color) -> svg::Handle {
    symbol(sym!("arrow_back"), fill, SQUARE)
}

/// An arrow pointing up: the folder above, or an order from the smallest, the oldest or A.
pub fn up(fill: Color) -> svg::Handle {
    symbol(sym!("arrow_upward"), fill, SQUARE)
}

/// An arrow pointing down: beside the title of the column the results are ordered by, the
/// largest or newest first. `up` is the other way.
pub fn down(fill: Color) -> svg::Handle {
    symbol(sym!("arrow_downward"), fill, SQUARE)
}

pub fn cross(fill: Color) -> svg::Handle {
    symbol(sym!("close"), fill, SQUARE)
}

pub fn check(fill: Color) -> svg::Handle {
    symbol(sym!("check"), fill, SQUARE)
}

/// A page under a glass: look inside files.
pub fn look_inside(fill: Color) -> svg::Handle {
    symbol(sym!("find_in_page"), fill, SQUARE)
}

/// A calculator: the answer to a sum.
pub fn calculator(fill: Color) -> svg::Handle {
    symbol(sym!("calculate"), fill, SQUARE)
}

/// A die: what was rolled.
pub fn die(fill: Color) -> svg::Handle {
    symbol(sym!("casino"), fill, SQUARE)
}

/// A funnel: a saved filter.
pub fn funnel(fill: Color) -> svg::Handle {
    symbol(sym!("filter_alt"), fill, SQUARE)
}

/// A box before a line that is ticked or not, with its tick when it is.
pub fn check_box(on: bool, fill: Color) -> svg::Handle {
    let file = if on {
        sym!("check_box_fill1")
    } else {
        sym!("check_box_outline_blank")
    };
    symbol(file, fill, SQUARE)
}

/// A menu entry's picture (`appcore::menu::Glyph`), in the entry's ink.
pub fn glyph(g: Glyph, fill: Color) -> svg::Handle {
    let file = match g {
        Glyph::Open => sym!("open_in_new"),
        Glyph::Admin => sym!("shield_person"),
        Glyph::Folder => sym!("folder_open"),
        Glyph::Search => sym!("search"),
        Glyph::LookInside => sym!("find_in_page"),
        Glyph::Copy => sym!("content_copy"),
        Glyph::Text => sym!("title"),
        Glyph::Pin => sym!("keep"),
        Glyph::Unpin => sym!("keep_off"),
        Glyph::Home => sym!("home"),
        Glyph::Hide => sym!("visibility_off"),
        Glyph::Show => sym!("visibility"),
        Glyph::Forget => sym!("delete_history"),
        Glyph::Preview => sym!("dock_to_left"),
        Glyph::Dark => sym!("dark_mode"),
        Glyph::Light => sym!("light_mode"),
        Glyph::Filter => sym!("filter_alt"),
        Glyph::Order => sym!("sort"),
        Glyph::Settings => sym!("settings"),
        Glyph::Window => sym!("open_in_full"),
        Glyph::OpenWith => sym!("apps"),
        Glyph::CopyFile => sym!("file_copy"),
        Glyph::Terminal => sym!("terminal"),
        Glyph::Properties => sym!("info"),
        Glyph::More => sym!("more_horiz"),
        Glyph::Share => sym!("share"),
        Glyph::Trash => sym!("delete"),
        Glyph::Cancel => sym!("close"),
        Glyph::Space => sym!("dashboard"),
        Glyph::Columns => sym!("view_column"),
        Glyph::RowHeight => sym!("height"),
        Glyph::Reset => sym!("restart_alt"),
        Glyph::Programs => sym!("memory"),
        Glyph::Close => sym!("cancel_presentation"),
        Glyph::Kill => sym!("dangerous"),
    };
    symbol(file, fill, SQUARE)
}

/// A radio button: a ring, with a dot inside when it is the one picked.
pub fn radio(on: bool, c: Color) -> svg::Handle {
    let c = css(c);
    let dot = if on {
        format!(r#"<circle cx="10" cy="10" r="5" fill="{c}"/>"#)
    } else {
        String::new()
    };
    handle(
        format!(
            r#"<circle cx="10" cy="10" r="8.25" fill="none" stroke="{c}" stroke-width="1.5"/>{dot}"#
        ),
        20,
    )
}

#[derive(Clone, Copy)]
pub enum Dot {
    Live,
    Busy,
    Offline,
}

pub fn dot(kind: Dot, c: Color) -> svg::Handle {
    let c = css(c);
    let body = match kind {
        Dot::Live => format!(r#"<circle cx="5" cy="5" r="4" fill="{c}"/>"#),
        Dot::Busy => format!(
            r#"<circle cx="5" cy="5" r="4" fill="none" stroke="{c}" stroke-width="1.5"/><path d="M5 1a4 4 0 0 1 0 8z" fill="{c}"/>"#
        ),
        Dot::Offline => {
            format!(r#"<circle cx="5" cy="5" r="4" fill="none" stroke="{c}" stroke-width="1.5"/>"#)
        }
    };
    handle(body, 10)
}

/// What our own file icon shows: a folder, or a file of one kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Folder,
    Pdf,
    Document,
    Sheet,
    Slides,
    Text,
    Archive,
    Audio,
    Video,
    Image,
    Code,
    App,
    Other,
}

impl Kind {
    const ALL: [Kind; 13] = [
        Kind::Folder,
        Kind::Pdf,
        Kind::Document,
        Kind::Sheet,
        Kind::Slides,
        Kind::Text,
        Kind::Archive,
        Kind::Audio,
        Kind::Video,
        Kind::Image,
        Kind::Code,
        Kind::App,
        Kind::Other,
    ];

    fn of(is_dir: bool, ext: &str) -> Kind {
        if is_dir {
            return Kind::Folder;
        }
        let mut low = [0u8; 8];
        let Some(low) = low.get_mut(..ext.len()) else {
            return Kind::of_type(ext);
        };
        low.copy_from_slice(ext.as_bytes());
        low.make_ascii_lowercase();
        match &*low {
            b"pdf" => Kind::Pdf,
            b"doc" | b"docx" | b"odt" | b"rtf" | b"pages" | b"epub" => Kind::Document,
            b"xls" | b"xlsx" | b"xlsm" | b"ods" | b"csv" | b"tsv" | b"numbers" => Kind::Sheet,
            b"ppt" | b"pptx" | b"odp" | b"key" => Kind::Slides,
            b"txt" | b"md" | b"log" | b"rst" => Kind::Text,
            b"zip" | b"7z" | b"rar" | b"tar" | b"gz" | b"tgz" | b"bz2" | b"xz" | b"zst"
            | b"iso" | b"cab" => Kind::Archive,
            b"mp3" | b"wav" | b"flac" | b"ogg" | b"oga" | b"opus" | b"m4a" | b"aac" | b"wma"
            | b"mid" | b"midi" => Kind::Audio,
            b"mp4" | b"mkv" | b"avi" | b"mov" | b"webm" | b"wmv" | b"m4v" | b"mpg" | b"mpeg"
            | b"3gp" => Kind::Video,
            b"apk" | b"aab" | b"xapk" => Kind::App,
            _ => Kind::of_type(ext),
        }
    }

    /// The engine's coarser types, for what the list above leaves out.
    fn of_type(ext: &str) -> Kind {
        match FileType::of(false, ext.as_bytes()) {
            FileType::Images => Kind::Image,
            FileType::Code => Kind::Code,
            FileType::Documents => Kind::Document,
            _ => Kind::Other,
        }
    }

    /// Its Material Symbol (filled) and colour, a little lighter on the dark theme where the
    /// colour is a dark one.
    fn picture(self, dark: bool) -> (&'static str, Color) {
        let (file, light, on_dark) = match self {
            Kind::Folder => (sym!("folder_fill1"), 0xe3a41f, 0xe3a41f),
            Kind::Pdf => (sym!("picture_as_pdf_fill1"), 0xd93025, 0xee675c),
            Kind::Document => (sym!("description_fill1"), 0x1a73e8, 0x4c8df6),
            Kind::Sheet => (sym!("table_fill1"), 0x188038, 0x34a853),
            Kind::Slides => (sym!("slideshow_fill1"), 0xe37400, 0xf29900),
            Kind::Text => (sym!("article_fill1"), 0x6b7686, 0x9aa0a6),
            Kind::Archive => (sym!("folder_zip_fill1"), 0x8d6e63, 0xa1887f),
            Kind::Audio => (sym!("audio_file_fill1"), 0xd01884, 0xe8509c),
            Kind::Video => (sym!("video_file_fill1"), 0x9334e6, 0xaf5cf7),
            Kind::Image => (sym!("image_fill1"), 0x0b8f8a, 0x14b0a9),
            Kind::Code => (sym!("code_blocks_fill1"), 0x455a64, 0x90a4ae),
            Kind::App => (sym!("android_fill1"), 0x2bb673, 0x3ddc84),
            Kind::Other => (sym!("draft_fill1"), 0x6b7686, 0x9aa0a6),
        };
        let rgb = if dark { on_dark } else { light };
        (
            file,
            Color::from_rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8),
        )
    }
}

/// Our own file icon for an entry: shown until the system's has loaded, where the system has
/// none, and large in the preview. Material Symbols, filled, one colour per kind. Made once
/// each: every row shows one on every frame, and a handle made from bytes hashes them each
/// time.
pub fn file(is_dir: bool, ext: &str, dark: bool) -> svg::Handle {
    static MADE: std::sync::OnceLock<Vec<svg::Handle>> = std::sync::OnceLock::new();
    let made = MADE.get_or_init(|| {
        [false, true]
            .into_iter()
            .flat_map(|dark| {
                Kind::ALL.map(|k| {
                    let (file, c) = k.picture(dark);
                    symbol(file, c, SQUARE)
                })
            })
            .collect()
    });
    let kind = Kind::of(is_dir, ext);
    let at = Kind::ALL
        .iter()
        .position(|&k| k == kind)
        .unwrap_or(Kind::ALL.len() - 1);
    made[usize::from(dark) * Kind::ALL.len() + at].clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_the_extension_in_any_case() {
        assert_eq!(Kind::of(true, "pdf"), Kind::Folder);
        assert_eq!(Kind::of(false, "PDF"), Kind::Pdf);
        assert_eq!(Kind::of(false, "xlsx"), Kind::Sheet);
        assert_eq!(Kind::of(false, "Mp3"), Kind::Audio);
        assert_eq!(Kind::of(false, "apk"), Kind::App);
        assert_eq!(Kind::of(false, ""), Kind::Other);
        assert_eq!(Kind::of(false, "averyverylongextension"), Kind::Other);
    }

    #[test]
    fn every_kind_has_a_picture() {
        for k in Kind::ALL {
            for dark in [false, true] {
                let (file, _) = k.picture(dark);
                assert!(file.contains(" d=\""), "{k:?}");
            }
        }
    }
}
