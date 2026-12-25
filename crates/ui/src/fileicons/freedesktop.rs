//! File icons on Linux: the type from shared-mime-info's globs, its icon from the desktop's
//! icon theme (freedesktop Icon Theme and Shared MIME-info specifications).
//!
//! The theme is read once per worker: every MIME-type, place and application icon name of the
//! theme, the themes it inherits and hicolor, mapped to its best file. One look in a map per
//! icon after that, no stat per candidate.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use iced::widget::svg;

use super::Native;

/// The size the icons are drawn at, in pixels at a scale of 2: crisp on a high-density
/// screen, and halved cleanly on others.
const WANT: u32 = 32;

pub struct Theme {
    /// Icon name to its file.
    icons: HashMap<String, PathBuf>,
    /// Extension (lowercase) to MIME type, with the glob's weight.
    mime: HashMap<String, (u32, String)>,
    /// MIME type to the icon name the MIME database gives it, if any.
    named: HashMap<String, String>,
    /// MIME type to its generic icon name.
    generic: HashMap<String, String>,
    /// The icons read, by file: many extensions share the theme's icon for any file, and each
    /// handle made is a picture of its own to the renderer.
    read: RefCell<HashMap<PathBuf, Option<Native>>>,
}

impl Theme {
    /// The desktop's theme, or `None` when no theme or no MIME database is installed.
    pub fn current() -> Option<Theme> {
        let data = oskit::dirs::all_data();
        let mut bases: Vec<PathBuf> = Vec::new();
        if let Some(h) = oskit::dirs::home() {
            bases.push(h.join(".icons"));
        }
        bases.extend(data.iter().map(|d| d.join("icons")));
        let t = Theme::load(&theme_name(), &bases, &data);
        (!t.icons.is_empty() && !t.mime.is_empty()).then_some(t)
    }

    /// Theme `name` from icon folders `bases`, and the MIME database under `data` folders.
    pub fn load(name: &str, bases: &[PathBuf], data: &[PathBuf]) -> Theme {
        // The theme, what it inherits (depth first, as the specification says), then hicolor.
        let mut chain: Vec<String> = Vec::new();
        let mut todo = vec![name.to_string()];
        while let Some(n) = todo.pop() {
            if chain.contains(&n) || n.is_empty() || chain.len() > 16 {
                continue;
            }
            let inherits = bases
                .iter()
                .find_map(|b| std::fs::read_to_string(b.join(&n).join("index.theme")).ok())
                .map(|t| parse_index(&t).0)
                .unwrap_or_default();
            chain.push(n);
            todo.extend(inherits.into_iter().rev());
        }
        if !chain.iter().any(|n| n == "hicolor") {
            chain.push("hicolor".into());
        }

        // Each icon name's best file: the first theme in the chain that has it, then the
        // folder that fits `WANT` best.
        let mut icons: HashMap<String, (usize, u32, PathBuf)> = HashMap::new();
        for (rank, theme) in chain.iter().enumerate() {
            for base in bases {
                let root = base.join(theme);
                let Ok(index) = std::fs::read_to_string(root.join("index.theme")) else {
                    continue;
                };
                for dir in parse_index(&index).1 {
                    let Ok(rd) = std::fs::read_dir(root.join(&dir.path)) else {
                        continue;
                    };
                    let fit = dir.misfit();
                    for f in rd.flatten() {
                        let file = f.file_name();
                        let Some(file) = file.to_str() else { continue };
                        let Some((stem, ext)) = file.rsplit_once('.') else {
                            continue;
                        };
                        if !matches!(ext, "svg" | "png") || stem.ends_with("-symbolic") {
                            continue;
                        }
                        let better = icons
                            .get(stem)
                            .is_none_or(|&(r, m, _)| (rank, fit) < (r, m));
                        if better {
                            icons.insert(stem.to_string(), (rank, fit, f.path()));
                        }
                    }
                }
            }
        }

        let mut mime = HashMap::new();
        let mut named = HashMap::new();
        let mut generic = HashMap::new();
        // Earlier data folders win (the user's own first), so read them last.
        for d in data.iter().rev() {
            let m = d.join("mime");
            if let Ok(g) = std::fs::read_to_string(m.join("globs2")) {
                for line in g.lines().filter(|l| !l.starts_with('#')) {
                    let mut p = line.split(':');
                    let (Some(w), Some(ty), Some(glob)) = (p.next(), p.next(), p.next()) else {
                        continue;
                    };
                    let Some(ext) = glob.strip_prefix("*.") else {
                        continue;
                    };
                    if ext.contains(['*', '?', '[', '.']) {
                        continue;
                    }
                    let w: u32 = w.parse().unwrap_or(50);
                    let ext = ext.to_ascii_lowercase();
                    if mime.get(&ext).is_none_or(|&(old, _)| w > old) {
                        mime.insert(ext, (w, ty.to_string()));
                    }
                }
            }
            for (file, map) in [("icons", &mut named), ("generic-icons", &mut generic)] {
                if let Ok(t) = std::fs::read_to_string(m.join(file)) {
                    for (ty, icon) in t.lines().filter_map(|l| l.split_once(':')) {
                        map.insert(ty.to_string(), icon.to_string());
                    }
                }
            }
        }

        Theme {
            icons: icons.into_iter().map(|(k, (_, _, p))| (k, p)).collect(),
            mime,
            named,
            generic,
            read: RefCell::default(),
        }
    }

    pub fn folder(&self) -> Option<Native> {
        self.first(&["folder"])
    }

    /// The icon for files ending in `.ext` (lowercase; empty for none).
    pub fn by_ext(&self, ext: &str) -> Option<Native> {
        let Some((_, ty)) = self.mime.get(ext) else {
            // What a file manager shows for a type it does not know.
            return self.first(&["application-x-generic", "unknown", "text-x-generic"]);
        };
        let own = ty.replace('/', "-");
        let media = ty.split('/').next().unwrap_or("");
        let media_generic = format!("{media}-x-generic");
        let mut names: Vec<&str> = Vec::with_capacity(5);
        if let Some(n) = self.named.get(ty) {
            names.push(n);
        }
        names.push(&own);
        if let Some(g) = self.generic.get(ty) {
            names.push(g);
        }
        names.push(&media_generic);
        names.push("application-x-generic");
        self.first(&names)
    }

    /// A launcher's own icon (its `Icon=` line), else its type's.
    pub fn of_file(&self, path: &Path) -> Option<Native> {
        let text = String::from_utf8(read_under(path, 1 << 20)?).ok()?;
        let icon = text
            .lines()
            .skip_while(|l| l.trim() != "[Desktop Entry]")
            .skip(1)
            .take_while(|l| !l.starts_with('['))
            .find_map(|l| l.strip_prefix("Icon="))?
            .trim();
        if icon.starts_with('/') {
            load(Path::new(icon))
        } else {
            self.first(&[icon])
        }
    }

    fn first(&self, names: &[&str]) -> Option<Native> {
        let path = names.iter().find_map(|n| self.icons.get(*n))?;
        let mut read = self.read.borrow_mut();
        if !read.contains_key(path) {
            read.insert(path.clone(), load(path));
        }
        read[path].clone()
    }
}

/// What a file of fewer than `most` bytes holds. No more than that is read of a larger one:
/// anything can be named `.desktop`, and a launcher can name any file as its icon, a disk
/// image or `/dev/zero` too.
fn read_under(path: &Path, most: u64) -> Option<Vec<u8>> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(most).read_to_end(&mut bytes).ok()?;
    ((bytes.len() as u64) < most).then_some(bytes)
}

fn load(path: &Path) -> Option<Native> {
    let bytes = read_under(path, 4 << 20)?;
    match path.extension()?.to_str()? {
        "svg" => {
            let pale = drawn(&bytes).is_some_and(|px| pale(&px));
            let icon = Native::Vector(svg::Handle::from_memory(bytes));
            Some(if pale {
                Native::Pale(icon.into())
            } else {
                icon
            })
        }
        "png" => super::png(&bytes),
        _ => None,
    }
}

/// An SVG icon's pixels, small: enough to tell how light it is.
fn drawn(svg: &[u8]) -> Option<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    const SIDE: u32 = 16;
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).ok()?;
    let mut px = tiny_skia::Pixmap::new(SIDE, SIDE)?;
    let side = tree.size().width().max(tree.size().height());
    let fit = tiny_skia::Transform::from_scale(SIDE as f32 / side, SIDE as f32 / side);
    resvg::render(&tree, fit, &mut px.as_mut());
    let straight = |p: &tiny_skia::PremultipliedColorU8| {
        let c = p.demultiply();
        [c.red(), c.green(), c.blue(), c.alpha()]
    };
    Some(px.pixels().iter().flat_map(straight).collect())
}

/// Whether what these RGBA pixels draw stands out from white by less than 1.3 to 1 on
/// average (the contrast of WCAG): GNOME's default theme draws files as near-white sheets.
pub fn pale(rgba: &[u8]) -> bool {
    let linear = |c: u8| (f32::from(c) / 255.0).powf(2.2);
    let (mut light, mut drawn) = (0.0, 0.0);
    for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
        let a = f32::from(a) / 255.0;
        light += a * (0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b));
        drawn += a;
    }
    drawn > 0.0 && 1.05 / (light / drawn + 0.05) < 1.3
}

/// One icon folder of a theme, from its `index.theme`.
#[derive(Debug, PartialEq)]
struct Dir {
    path: String,
    size: u32,
    scale: u32,
    scalable: bool,
}

impl Dir {
    /// How far the folder's icons are from `WANT`; smaller is better, scalable best.
    fn misfit(&self) -> u32 {
        if self.scalable {
            0
        } else {
            (self.size * self.scale.max(1)).abs_diff(WANT) + 1
        }
    }
}

/// `Inherits=` and the MIME-type, place and application folders of an `index.theme`.
fn parse_index(text: &str) -> (Vec<String>, Vec<Dir>) {
    let mut inherits = Vec::new();
    let mut sections: Vec<(String, HashMap<&str, &str>)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name.to_string(), HashMap::new()));
        } else if let (Some((k, v)), Some((_, s))) = (line.split_once('='), sections.last_mut()) {
            s.insert(k.trim(), v.trim());
        }
    }
    let mut dirs = Vec::new();
    for (name, keys) in &sections {
        if name == "Icon Theme" {
            if let Some(i) = keys.get("Inherits") {
                inherits = i.split(',').map(|s| s.trim().to_string()).collect();
            }
            continue;
        }
        let context = keys.get("Context").copied().unwrap_or("");
        if !matches!(
            context,
            "MimeTypes" | "Places" | "Applications" | "Apps" | "FileSystems" | ""
        ) || name.contains("symbolic")
        {
            continue;
        }
        let Some(size) = keys.get("Size").and_then(|s| s.parse().ok()) else {
            continue;
        };
        dirs.push(Dir {
            path: name.clone(),
            size,
            scale: keys.get("Scale").and_then(|s| s.parse().ok()).unwrap_or(1),
            scalable: keys.get("Type") == Some(&"Scalable") || name.starts_with("scalable"),
        });
    }
    (inherits, dirs)
}

/// The desktop's icon theme: `DIZZY_ICON_THEME`, then KDE's and GTK's settings, then GNOME's
/// (asked of `gsettings`), then Adwaita, which most desktops have.
fn theme_name() -> String {
    if let Some(t) = std::env::var("DIZZY_ICON_THEME")
        .ok()
        .filter(|t| !t.is_empty())
    {
        return t;
    }
    let config = oskit::dirs::config();
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if let Some(c) = &config {
        let kde = desktop.contains("KDE");
        let files: [(&str, &str); 2] = if kde {
            [
                ("kdeglobals", "Theme="),
                ("gtk-3.0/settings.ini", "gtk-icon-theme-name="),
            ]
        } else {
            [
                ("gtk-3.0/settings.ini", "gtk-icon-theme-name="),
                ("kdeglobals", "Theme="),
            ]
        };
        for (file, key) in files {
            if file == "kdeglobals" && !kde {
                continue;
            }
            if let Ok(t) = std::fs::read_to_string(c.join(file)) {
                if let Some(v) = t.lines().find_map(|l| l.trim().strip_prefix(key)) {
                    return v.trim().trim_matches('"').to_string();
                }
            }
        }
    }
    if !desktop.is_empty() {
        if let Ok(out) = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "icon-theme"])
            .output()
        {
            let v = String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_matches('\'')
                .to_string();
            if out.status.success() && !v.is_empty() {
                return v;
            }
        }
    }
    if desktop.contains("KDE") {
        "breeze".into()
    } else {
        "Adwaita".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"/>"#;

    /// A theme that inherits another: names come from the first theme that has them, the
    /// best-sized folder wins, symbolic icons and action icons are left out.
    #[test]
    fn reads_a_theme_chain_and_the_mime_database() {
        let root = testkit::TempDir::new();
        let icons = root.join("icons");
        write(
            &icons.join("Mine/index.theme"),
            "[Icon Theme]\nName=Mine\nInherits=Base\nDirectories=16x16/mimetypes,scalable/places,16x16/actions\n\
             [16x16/mimetypes]\nContext=MimeTypes\nSize=16\nType=Fixed\n\
             [scalable/places]\nContext=Places\nSize=64\nType=Scalable\n\
             [16x16/actions]\nContext=Actions\nSize=16\n",
        );
        write(&icons.join("Mine/16x16/mimetypes/text-x-generic.svg"), SVG);
        write(
            &icons.join("Mine/16x16/mimetypes/text-rust-symbolic.svg"),
            SVG,
        );
        write(&icons.join("Mine/scalable/places/folder.svg"), SVG);
        write(&icons.join("Mine/16x16/actions/application-pdf.svg"), SVG);
        write(
            &icons.join("Base/index.theme"),
            "[Icon Theme]\nName=Base\n[16x16/mimetypes]\nContext=MimeTypes\nSize=16\n\
             [32x32/mimetypes]\nContext=MimeTypes\nSize=32\n",
        );
        write(&icons.join("Base/16x16/mimetypes/application-pdf.svg"), SVG);
        write(&icons.join("Base/32x32/mimetypes/application-pdf.svg"), SVG);
        write(&icons.join("Base/32x32/mimetypes/text-x-generic.svg"), SVG);
        std::fs::write(
            icons.join("Base/32x32/mimetypes/application-x-generic.png"),
            include_bytes!("../../assets/icon/png/dizzy-spell-32.png"),
        )
        .unwrap();
        let data = root.join("share");
        write(
            &data.join("mime/globs2"),
            "# comment\n50:application/pdf:*.pdf\n50:text/rust:*.rs\n40:image/apng:*.png\n\
             50:image/png:*.png\n50:application/x-tar:*.tar.gz\n",
        );
        write(
            &data.join("mime/generic-icons"),
            "text/rust:text-x-generic\n",
        );

        let t = Theme::load("Mine", std::slice::from_ref(&icons), &[data]);
        assert_eq!(
            t.icons["folder"],
            icons.join("Mine/scalable/places/folder.svg")
        );
        // Mine wins over Base even with a worse size.
        assert_eq!(
            t.icons["text-x-generic"],
            icons.join("Mine/16x16/mimetypes/text-x-generic.svg")
        );
        // Only Base has it (Mine's is an action): Base's 32 px fits best.
        assert_eq!(
            t.icons["application-pdf"],
            icons.join("Base/32x32/mimetypes/application-pdf.svg")
        );
        assert!(!t.icons.contains_key("text-rust-symbolic"));
        assert_eq!(t.mime["png"].1, "image/png");
        assert!(!t.mime.contains_key("gz"));
        assert!(!t.mime.contains_key("tar.gz"));
        // .rs has no text-rust icon: its generic one.
        assert!(t.by_ext("rs").is_some());
        assert!(t.by_ext("pdf").is_some());
        assert!(t.folder().is_some());
        // Unknown types fall to the generic icon, one picture for all.
        let picture = |ext| match t.by_ext(ext) {
            Some(Native::Raster(h)) => h.id(),
            got => panic!("{ext}: {got:?}"),
        };
        assert_eq!(picture("zzz"), picture("qqq"));
    }

    #[test]
    fn a_file_too_large_for_an_icon_is_not_read_through() {
        let dir = testkit::TempDir::new();
        let file = dir.join("a.svg");
        for (len, read) in [(0, true), (99, true), (100, false), (5_000, false)] {
            std::fs::write(&file, vec![b'x'; len]).unwrap();
            assert_eq!(read_under(&file, 100).map(|b| b.len()), read.then_some(len));
        }
        // Without an end, and nothing to read.
        assert_eq!(read_under(Path::new("/dev/zero"), 100), None);
        assert_eq!(read_under(&dir, 100), None);
    }

    #[test]
    fn a_near_white_icon_is_not_drawn_in_a_light_window() {
        let square = |fill: &str| {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="128"
                 height="128"><path d="M20 8h88v112H20z" fill="{fill}"/></svg>"#
            );
            pale(&drawn(svg.as_bytes()).unwrap())
        };
        assert!(square("#f6f5f4"));
        for clear in ["#3584e4", "#f5c211", "#9a9996", "#1e1e1e"] {
            assert!(!square(clear), "{clear}");
        }
        assert!(!pale(&[255, 255, 255, 0]), "nothing drawn");
        let h = svg::Handle::from_memory(Vec::new());
        let icon = Native::Pale(Native::Vector(h).into());
        assert!(icon.clone().on(false).is_none());
        assert!(matches!(icon.on(true), Some(Native::Vector(_))));
    }

    #[test]
    fn a_launcher_shows_its_programs_icon() {
        let root = testkit::TempDir::new();
        write(&root.join("pic.svg"), SVG);
        let launcher = root.join("app.desktop");
        write(
            &launcher,
            &format!(
                "[Desktop Entry]\nName=App\nIcon={}\n",
                root.join("pic.svg").display()
            ),
        );
        let t = Theme {
            icons: HashMap::new(),
            mime: HashMap::new(),
            named: HashMap::new(),
            generic: HashMap::new(),
            read: RefCell::default(),
        };
        assert!(matches!(t.of_file(&launcher), Some(Native::Vector(_))));
        write(&launcher, "[Other]\nIcon=/nope\n");
        assert!(t.of_file(&launcher).is_none());
    }
}
