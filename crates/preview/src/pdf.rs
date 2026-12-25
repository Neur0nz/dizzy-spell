//! PDF pages, drawn by hayro (pure Rust). The document is opened once and kept, so scrolling to
//! a later page renders only that page.
//!
//! Measured 2026-12-05 (4 cloud cores, 840 px wide): a text page 2.6 to 4.7 ms, a full-page
//! photo 97 ms. A render cannot be stopped part way, so the window asks for one page at a time
//! and drops answers it no longer needs.

use std::path::Path;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf, PdfData};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{render, PixmapSettings, RenderCache, RenderSettings};

use crate::{Error, Image, Result};

mod text;

pub use text::{PageText, Spot};

/// The tallest page image made, in pixels: a long receipt or a poster at pane width stops here.
pub const MAX_HEIGHT: u32 = 8192;

pub struct Document {
    pdf: Pdf,
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "pdf::Document({} pages)", self.pages())
    }
}

impl Document {
    /// Reads the file (at most [`crate::MAX_FILE`]) and its page tree. Opening reads the cross
    /// reference table but no page contents.
    pub fn open(path: &Path) -> Result<Self> {
        let bytes = crate::read_capped(path)?;
        Self::from_bytes(bytes)
    }

    pub fn from_bytes(bytes: impl Into<PdfData>) -> Result<Self> {
        crate::guarded(|| {
            let pdf = Pdf::new(bytes).map_err(|e| match e {
                LoadPdfError::Decryption(_) => Error::Encrypted,
                LoadPdfError::Invalid => Error::Broken("not a PDF the reader understands".into()),
            })?;
            if pdf.pages().is_empty() {
                return Err(Error::Broken("no pages".into()));
            }
            Ok(Document { pdf })
        })
    }

    pub fn pages(&self) -> usize {
        self.pdf.pages().len()
    }

    /// A page's size in points (1/72 inch) as shown, after its rotation.
    pub fn page_size(&self, page: usize) -> Option<(f32, f32)> {
        self.pdf.pages().get(page).map(|p| p.render_dimensions())
    }

    /// Draws one page `width` pixels wide on white, keeping its shape; a page that would come
    /// out taller than [`MAX_HEIGHT`] is drawn smaller.
    pub fn render(&self, page: usize, width: u32) -> Result<Image> {
        crate::guarded(|| {
            let pages = self.pdf.pages();
            let p = pages
                .get(page)
                .ok_or_else(|| Error::Broken(format!("no page {}", page + 1)))?;
            let (pw, ph) = p.render_dimensions();
            if !(pw > 0.0 && ph > 0.0) {
                return Err(Error::Broken("page has no size".into()));
            }
            let width = width.clamp(16, 4096) as f32;
            let scale = (width / pw).min(MAX_HEIGHT as f32 / ph);
            let cache = RenderCache::new();
            let settings = InterpreterSettings {
                font_resolver: fonts::resolver(),
                ..InterpreterSettings::default()
            };
            let px = render(
                p,
                &cache,
                &settings,
                &RenderSettings::default(),
                &PixmapSettings {
                    x_scale: scale,
                    y_scale: scale,
                    bg_color: WHITE,
                },
            );
            let (w, h) = (px.width() as u32, px.height() as u32);
            // On an opaque background every pixel is opaque, so premultiplied and straight
            // alpha are the same bytes; ask for straight anyway in case a page paints holes.
            let rgba = px.take_rgba8(ImageAlphaType::Alpha);
            Ok(Image {
                width: w,
                height: h,
                rgba,
            })
        })
    }
}

/// The 14 standard PDF fonts (Helvetica, Times, Courier, Symbol, Zapf Dingbats) that PDFs may
/// use without embedding them, taken from the system's own fonts: Arial, Times New Roman and
/// Courier New on Windows and macOS, the metric-compatible Liberation fonts (or DejaVu) on Linux,
/// Roboto, Noto Serif and Droid Sans Mono on Android.
/// A PDF that names another font it does not embed gets the closest of these.
pub mod fonts {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock};

    use hayro::hayro_interpret::font::{FontData, FontQuery, StandardFont};
    use hayro::hayro_interpret::FontResolverFn;

    pub fn resolver() -> FontResolverFn {
        Arc::new(|q: &FontQuery| {
            let font = match q {
                FontQuery::Standard(s) => *s,
                FontQuery::Fallback(f) => f.pick_standard_font(),
            };
            load(font).map(|d| (d, 0))
        })
    }

    /// File names to try, best first, by family and style (regular, bold, italic, bold italic).
    fn candidates(font: StandardFont) -> &'static [&'static str] {
        use StandardFont as S;
        match font {
            S::Helvetica => &[
                "arial.ttf",
                "Arial.ttf",
                "LiberationSans-Regular.ttf",
                "DejaVuSans.ttf",
                "FreeSans.ttf",
                // Android's own (/system/fonts).
                "Roboto-Regular.ttf",
                "RobotoStatic-Regular.ttf",
            ],
            S::HelveticaBold => &[
                "arialbd.ttf",
                "Arial Bold.ttf",
                "LiberationSans-Bold.ttf",
                "DejaVuSans-Bold.ttf",
                "FreeSansBold.ttf",
                // Android's own (/system/fonts).
                "Roboto-Bold.ttf",
                "RobotoStatic-Bold.ttf",
                "Roboto-Regular.ttf",
            ],
            S::HelveticaOblique => &[
                "ariali.ttf",
                "Arial Italic.ttf",
                "LiberationSans-Italic.ttf",
                "DejaVuSans-Oblique.ttf",
                "FreeSansOblique.ttf",
                // Android's own (/system/fonts).
                "Roboto-Italic.ttf",
                "RobotoStatic-Italic.ttf",
                "Roboto-Regular.ttf",
            ],
            S::HelveticaBoldOblique => &[
                "arialbi.ttf",
                "Arial Bold Italic.ttf",
                "LiberationSans-BoldItalic.ttf",
                "DejaVuSans-BoldOblique.ttf",
                "FreeSansBoldOblique.ttf",
                // Android's own (/system/fonts).
                "Roboto-BoldItalic.ttf",
                "RobotoStatic-BoldItalic.ttf",
                "Roboto-Regular.ttf",
            ],
            S::TimesRoman => &[
                "times.ttf",
                "Times New Roman.ttf",
                "LiberationSerif-Regular.ttf",
                "DejaVuSerif.ttf",
                "FreeSerif.ttf",
                // Android's own (/system/fonts).
                "NotoSerif-Regular.ttf",
            ],
            S::TimesBold => &[
                "timesbd.ttf",
                "Times New Roman Bold.ttf",
                "LiberationSerif-Bold.ttf",
                "DejaVuSerif-Bold.ttf",
                "FreeSerifBold.ttf",
                // Android's own (/system/fonts).
                "NotoSerif-Bold.ttf",
                "NotoSerif-Regular.ttf",
            ],
            S::TimesItalic => &[
                "timesi.ttf",
                "Times New Roman Italic.ttf",
                "LiberationSerif-Italic.ttf",
                "DejaVuSerif-Italic.ttf",
                "FreeSerifItalic.ttf",
                // Android's own (/system/fonts).
                "NotoSerif-Italic.ttf",
                "NotoSerif-Regular.ttf",
            ],
            S::TimesBoldItalic => &[
                "timesbi.ttf",
                "Times New Roman Bold Italic.ttf",
                "LiberationSerif-BoldItalic.ttf",
                "DejaVuSerif-BoldItalic.ttf",
                "FreeSerifBoldItalic.ttf",
                // Android's own (/system/fonts).
                "NotoSerif-BoldItalic.ttf",
                "NotoSerif-Regular.ttf",
            ],
            S::Courier => &[
                "cour.ttf",
                "Courier New.ttf",
                "LiberationMono-Regular.ttf",
                "DejaVuSansMono.ttf",
                "FreeMono.ttf",
                // Android's own (/system/fonts).
                "DroidSansMono.ttf",
                "CutiveMono.ttf",
            ],
            S::CourierBold => &[
                "courbd.ttf",
                "Courier New Bold.ttf",
                "LiberationMono-Bold.ttf",
                "DejaVuSansMono-Bold.ttf",
                "FreeMonoBold.ttf",
                // Android's own (/system/fonts).
                "DroidSansMono.ttf",
            ],
            S::CourierOblique => &[
                "couri.ttf",
                "Courier New Italic.ttf",
                "LiberationMono-Italic.ttf",
                "DejaVuSansMono-Oblique.ttf",
                "FreeMonoOblique.ttf",
                // Android's own (/system/fonts).
                "DroidSansMono.ttf",
            ],
            S::CourierBoldOblique => &[
                "courbi.ttf",
                "Courier New Bold Italic.ttf",
                "LiberationMono-BoldItalic.ttf",
                "DejaVuSansMono-BoldOblique.ttf",
                "FreeMonoBoldOblique.ttf",
                // Android's own (/system/fonts).
                "DroidSansMono.ttf",
            ],
            S::Symbol => &[
                "symbol.ttf",
                "Symbol.ttf",
                "seguisym.ttf",
                "DejaVuSans.ttf",
                "FreeSerif.ttf",
                // Android's own (/system/fonts).
                "NotoSansSymbols-Regular-Subsetted.ttf",
                "Roboto-Regular.ttf",
            ],
            S::ZapfDingBats => &[
                "seguisym.ttf",
                "ZapfDingbats.ttf",
                "DejaVuSans.ttf",
                "FreeSerif.ttf",
                // Android's own (/system/fonts).
                "NotoSansSymbols-Regular-Subsetted2.ttf",
                "Roboto-Regular.ttf",
            ],
            #[allow(unreachable_patterns)]
            _ => &[
                "arial.ttf",
                "LiberationSans-Regular.ttf",
                "DejaVuSans.ttf",
                "Roboto-Regular.ttf",
            ],
        }
    }

    /// The system's font folders.
    fn folders() -> Vec<PathBuf> {
        let mut v = Vec::new();
        if cfg!(windows) {
            let win = std::env::var_os("WINDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| "C:\\Windows".into());
            v.push(win.join("Fonts"));
            if let Some(d) = oskit::dirs::data() {
                v.push(d.join("Microsoft").join("Windows").join("Fonts"));
            }
        } else if cfg!(target_os = "macos") {
            v.extend(
                [
                    "/System/Library/Fonts/Supplemental",
                    "/System/Library/Fonts",
                    "/Library/Fonts",
                ]
                .map(PathBuf::from),
            );
            if let Some(h) = oskit::dirs::home() {
                v.push(h.join("Library/Fonts"));
            }
        } else if cfg!(target_os = "android") {
            // Roboto, Noto Serif and Droid Sans Mono. Without them every page of a PDF that
            // leaves its standard fonts out (most made by office suites) came out blank.
            v.push(PathBuf::from("/system/fonts"));
        } else {
            v.extend(oskit::dirs::data().map(|d| d.join("fonts")));
            v.extend(oskit::dirs::home().map(|h| h.join(".fonts")));
            v.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        }
        v
    }

    /// Every font file under the folders by lower-cased file name, built once (a few ms).
    fn index() -> &'static HashMap<String, PathBuf> {
        static INDEX: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
        INDEX.get_or_init(|| {
            let mut out = HashMap::new();
            for f in folders() {
                walk(&f, 0, &mut out);
            }
            out
        })
    }

    fn walk(dir: &Path, depth: u32, out: &mut HashMap<String, PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if t.is_dir() && depth < 4 {
                walk(&e.path(), depth + 1, out);
            } else if name.ends_with(".ttf") || name.ends_with(".otf") {
                out.entry(name).or_insert_with(|| e.path());
            }
        }
    }

    /// The font's bytes, read once and kept: a page asks for the same few fonts over and over.
    fn load(font: StandardFont) -> Option<FontData> {
        static LOADED: OnceLock<Mutex<HashMap<&'static str, Option<FontData>>>> = OnceLock::new();
        let key = font.postscript_name();
        let mut map = LOADED.get_or_init(Default::default).lock().ok()?;
        if let Some(d) = map.get(key) {
            return d.clone();
        }
        let idx = index();
        let data = candidates(font).iter().find_map(|n| {
            let path = idx.get(&n.to_ascii_lowercase())?;
            let bytes = std::fs::read(path).ok()?;
            Some(Arc::new(bytes) as FontData)
        });
        map.insert(key, data.clone());
        data
    }

    #[cfg(test)]
    pub(crate) fn found(font: StandardFont) -> bool {
        load(font).is_some()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A PDF with `n` letter-size pages, each a black box whose height grows with the page, so a
    /// test can tell the pages apart. The offsets in the xref table are worked out, not guessed.
    pub fn sample(n: usize) -> Vec<u8> {
        let mut objs: Vec<String> = Vec::new();
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        objs.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {n} >>",
            kids.join(" ")
        ));
        for i in 0..n {
            objs.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R >>",
                4 + 2 * i
            ));
            let body = format!("0 0 0 rg 100 100 200 {} re f", 50 * (i + 1));
            objs.push(format!(
                "<< /Length {} >>\nstream\n{body}\nendstream",
                body.len()
            ));
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .bytes(),
        );
        out
    }

    fn dark_rows(img: &Image) -> usize {
        (0..img.height as usize)
            .filter(|y| {
                let row = &img.rgba[y * img.width as usize * 4..][..img.width as usize * 4];
                row.chunks(4).any(|p| p[0] < 64)
            })
            .count()
    }

    #[test]
    fn renders_each_page_on_white() {
        let doc = Document::from_bytes(sample(3)).unwrap();
        assert_eq!(doc.pages(), 3);
        assert_eq!(doc.page_size(0), Some((612.0, 792.0)));
        let p1 = doc.render(0, 306).unwrap();
        assert_eq!((p1.width, p1.height), (306, 396));
        assert_eq!(p1.rgba.len(), 306 * 396 * 4);
        assert_eq!(&p1.rgba[..4], &[255, 255, 255, 255]);
        let p3 = doc.render(2, 306).unwrap();
        // The box is 50 pt tall on page 1 and 150 pt on page 3: at half scale 25 and 75 rows.
        assert!(
            (dark_rows(&p1) as i32 - 25).abs() <= 1,
            "{}",
            dark_rows(&p1)
        );
        assert!(
            (dark_rows(&p3) as i32 - 75).abs() <= 1,
            "{}",
            dark_rows(&p3)
        );
        assert!(doc.render(3, 306).is_err());
    }

    #[test]
    fn standard_fonts_come_from_the_system() {
        use hayro::hayro_interpret::font::StandardFont;
        if !fonts::found(StandardFont::Helvetica) {
            eprintln!("no Arial, Liberation or DejaVu fonts here: skipped");
            return;
        }
        let text = String::from_utf8(sample(1))
            .unwrap()
            .replace(
                "/MediaBox [0 0 612 792]",
                "/MediaBox [0 0 612 792] /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >>",
            )
            .replace("0 0 0 rg 100 100 200 50 re f", "BT /F1 48 Tf 100 600 Td (Hello) Tj ET");
        // The content length changed: hayro repairs the xref and /Length, as for damaged files.
        let doc = Document::from_bytes(text.into_bytes()).unwrap();
        let img = doc.render(0, 612).unwrap();
        assert!(
            dark_rows(&img) > 20,
            "text drawn: {} dark rows",
            dark_rows(&img)
        );
    }

    #[test]
    fn tall_pages_are_drawn_smaller() {
        let tall = String::from_utf8(sample(1))
            .unwrap()
            .replace("612 792", "100 20000");
        let doc = Document::from_bytes(tall.into_bytes()).unwrap();
        let img = doc.render(0, 800).unwrap();
        assert_eq!(img.height, MAX_HEIGHT);
        assert!(img.width < 800);
    }

    #[test]
    fn junk_is_an_error_not_a_panic() {
        assert!(Document::from_bytes(b"%PDF-1.7\nnothing here".to_vec()).is_err());
        assert!(Document::from_bytes(Vec::new()).is_err());
        let mut cut = sample(2);
        cut.truncate(cut.len() / 2);
        // Damaged files may open (hayro repairs what it can) but must never panic.
        if let Ok(d) = Document::from_bytes(cut) {
            let _ = d.render(0, 200);
        }
    }
}
