//! SPIKE: letters as the app draws them now, as DirectWrite's coverage through the app's own
//! blending, and as Windows paints them all by itself; how far apart, and how long each takes.
//!
//! `native_text <folder for pictures>` prints tab separated lines.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    windows_only::main();
}

#[cfg(windows)]
mod windows_only {
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use iced::advanced::graphics::text::cosmic_text as ct;
    use iced::advanced::graphics::text::glyph::{Placer, Rasterizer, Smoothing, Tone};
    use iced::advanced::graphics::text::native;
    use windows::core::{Interface, HSTRING};
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::Win32::Graphics::Gdi::{GetCurrentObject, GetObjectW, DIBSECTION, OBJ_BITMAP};

    const HERE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fonts/");
    const SYSTEM: &str = r"C:\Windows\Fonts\";
    const LATIN: &str = "Quarterly report 2026 (final) illustrated.xlsx";

    /// Name, file, face, text.
    fn fonts() -> Vec<(&'static str, PathBuf, u32, &'static str)> {
        let own = |f: &str| PathBuf::from(format!("{HERE}{f}"));
        let sys = |f: &str| PathBuf::from(format!("{SYSTEM}{f}"));
        vec![
            ("Plex", own("IBMPlexSans-Regular.ttf"), 0, LATIN),
            ("Plex Text", own("IBMPlexSans-Text.ttf"), 0, LATIN),
            ("Plex SemiBold", own("IBMPlexSans-SemiBold.ttf"), 0, LATIN),
            ("Plex Mono", own("IBMPlexMono-Regular.ttf"), 0, LATIN),
            ("Plex Hebrew", own("IBMPlexSansHebrew-Regular.ttf"), 0, "דוח רבעוני סופי תמונות מהטיול"),
            ("Segoe UI", sys("segoeui.ttf"), 0, LATIN),
            ("Segoe Cyrillic", sys("segoeui.ttf"), 0, "Квартальный отчёт окончательный"),
            ("Segoe Arabic", sys("segoeui.ttf"), 0, "التقرير الفصلي النهائي"),
            ("YaHei", sys("msyh.ttc"), 0, "季度报告最终版本图片旅行"),
            ("Yu Gothic", sys("YuGothR.ttc"), 0, "四半期報告書の最終版と写真"),
            ("Malgun", sys("malgun.ttf"), 0, "분기 보고서 최종본 여행 사진"),
            ("Nirmala", sys("Nirmala.ttc"), 0, "त्रैमासिक रिपोर्ट अंतिम"),
        ]
    }

    struct Line {
        glyphs: Vec<ct::PhysicalGlyph>,
        width: usize,
        height: usize,
    }

    fn lay_out(fonts: &mut ct::FontSystem, text: &str, size: f32, scale: f32, s: Smoothing) -> Line {
        let (family, weight) = {
            let face = fonts.db().faces().next().unwrap();
            (face.families[0].0.clone(), face.weight)
        };
        let mut buffer = ct::Buffer::new(fonts, ct::Metrics::new(size, size * 1.5));
        let attrs = ct::Attrs::new().family(ct::Family::Name(&family)).weight(weight);
        buffer.set_text(fonts, text, &attrs, ct::Shaping::Advanced, Some(ct::Align::Left));
        buffer.shape_until_scroll(fonts, false);
        let run = buffer.layout_runs().next().unwrap();
        let mut placer = Placer::new(&run, (8.0, 4.0), scale, s);
        Line {
            glyphs: run.glyphs.iter().map(|g| placer.place(g)).collect(),
            width: (run.line_w * scale) as usize + 24,
            height: (size * 1.5 * scale) as usize + 12,
        }
    }

    type Picture = Vec<[u8; 3]>;

    /// Blended as the app's shader and software renderer do.
    fn ours(fonts: &mut ct::FontSystem, r: &mut Rasterizer, line: &Line, ink: [u8; 3], ground: [u8; 3], tone: &Tone) -> Picture {
        let mut out = vec![ground; line.width * line.height];
        let of = |by| tone.corrected(ink.map(|c| f32::from(c) / 255.0), by);
        let tables = [of(false), of(true)];
        for g in &line.glyphs {
            let Some(i) = r.image(fonts, g.cache_key) else { continue };
            let p = i.placement;
            let stripes = i.content == ct::SwashContent::SubpixelMask;
            for y in 0..p.height as i32 {
                for x in 0..p.width as i32 {
                    let (tx, ty) = (g.x + p.left + x, g.y - p.top + y);
                    if tx < 0 || ty < 0 || tx >= line.width as i32 || ty >= line.height as i32 {
                        continue;
                    }
                    let at = (y * p.width as i32 + x) as usize;
                    let to = &mut out[ty as usize * line.width + tx as usize];
                    for c in 0..3 {
                        let cover = if stripes { i.data[at * 4 + c] } else { i.data[at] };
                        let a = f32::from(tables[usize::from(stripes)][c][usize::from(cover)]) / 255.0;
                        to[c] = (f32::from(to[c]) * (1.0 - a) + f32::from(ink[c]) * a).round() as u8;
                    }
                }
            }
        }
        out
    }

    struct Windows {
        factory: IDWriteFactory3,
        gdi: IDWriteGdiInterop,
        params: IDWriteRenderingParams,
    }

    /// Painted by Windows from the glyphs' places on.
    unsafe fn theirs(w: &Windows, face: &IDWriteFontFace, line: &Line, size: f32, grey: bool, ink: [u8; 3], ground: [u8; 3]) -> Picture {
        unsafe {
            let target = w.gdi.CreateBitmapRenderTarget(None, line.width as u32, line.height as u32).unwrap();
            target.SetPixelsPerDip(1.0).unwrap();
            let one: IDWriteBitmapRenderTarget1 = target.cast().unwrap();
            one.SetTextAntialiasMode(if grey { DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE } else { DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE }).unwrap();
            let bitmap = GetCurrentObject(target.GetMemoryDC(), OBJ_BITMAP);
            let mut dib = DIBSECTION::default();
            GetObjectW(bitmap, size_of::<DIBSECTION>() as i32, Some((&raw mut dib).cast()));
            let stride = dib.dsBm.bmWidthBytes as usize;
            let bits = std::slice::from_raw_parts_mut(dib.dsBm.bmBits.cast::<u8>(), stride * line.height);
            for p in bits.chunks_exact_mut(4) {
                p.copy_from_slice(&[ground[2], ground[1], ground[0], 0]);
            }
            for g in &line.glyphs {
                let (glyph, advance, offset) = (g.cache_key.glyph_id, 0.0f32, DWRITE_GLYPH_OFFSET::default());
                let mut run = DWRITE_GLYPH_RUN {
                    fontFace: std::mem::ManuallyDrop::new(Some(face.clone())),
                    fontEmSize: size,
                    glyphCount: 1,
                    glyphIndices: &raw const glyph,
                    glyphAdvances: &raw const advance,
                    glyphOffsets: &raw const offset,
                    isSideways: false.into(),
                    bidiLevel: 0,
                };
                let colour = COLORREF(u32::from(ink[0]) | u32::from(ink[1]) << 8 | u32::from(ink[2]) << 16);
                target
                    .DrawGlyphRun(g.x as f32 + g.cache_key.x_bin.as_float(), g.y as f32, DWRITE_MEASURING_MODE_NATURAL, &raw const run, &w.params, colour, None)
                    .unwrap();
                std::mem::ManuallyDrop::drop(&mut run.fontFace);
            }
            let _ = windows::Win32::Graphics::Gdi::GdiFlush();
            (0..line.height)
                .flat_map(|y| (0..line.width).map(move |x| y * stride + x * 4))
                .map(|at| [bits[at + 2], bits[at + 1], bits[at]])
                .collect()
        }
    }

    /// Mean over the pixels either has ink on, and the largest, by channel.
    fn apart(a: &Picture, b: &Picture, ground: [u8; 3]) -> (f64, u8) {
        let (mut sum, mut n, mut most) = (0u64, 0u64, 0);
        for (p, q) in a.iter().zip(b) {
            if *p == ground && *q == ground {
                continue;
            }
            for c in 0..3 {
                let d = p[c].abs_diff(q[c]);
                sum += u64::from(d);
                n += 1;
                most = most.max(d);
            }
        }
        (sum as f64 / n.max(1) as f64, most)
    }

    fn save(path: &Path, rows: &[(usize, usize, Picture)], ground: [u8; 3]) {
        let width = rows.iter().map(|r| r.0).max().unwrap();
        let mut data = Vec::new();
        for (w, _, picture) in rows {
            for row in picture.chunks_exact(*w) {
                data.extend(row.iter().flatten());
                data.extend(std::iter::repeat_n(ground, width - w).flatten());
            }
        }
        let height = data.len() / 3 / width;
        image::RgbImage::from_raw(width as u32, height as u32, data).unwrap().save(path).unwrap();
    }

    fn private_mib() -> f64 {
        oskit_private() as f64 / 1048576.0
    }

    fn oskit_private() -> usize {
        #[repr(C)]
        #[derive(Default)]
        struct Counters([usize; 10]);
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn K32GetProcessMemoryInfo(p: isize, c: *mut Counters, size: u32) -> i32;
        }
        let mut c = Counters::default();
        // SAFETY: PROCESS_MEMORY_COUNTERS_EX: two u32 and nine sizes, ten words in all.
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, size_of::<Counters>() as u32) };
        c.0[9]
    }

    pub fn main() {
        let folder = PathBuf::from(std::env::args().nth(1).expect("a folder for pictures"));
        std::fs::create_dir_all(&folder).unwrap();

        // Before anything else touches DirectWrite: what starting it costs.
        let before = private_mib();
        let start = Instant::now();
        let mut db = ct::fontdb::Database::new();
        db.load_font_source(ct::fontdb::Source::Binary(std::sync::Arc::new(include_bytes!("../fonts/IBMPlexSans-Text.ttf"))));
        let mut fonts = ct::FontSystem::new_with_locale_and_db("en-US".into(), db);
        let line = lay_out(&mut fonts, LATIN, 16.0, 1.0, Smoothing::Rgb);
        println!("start\tlayout_ms\t{:.2}", start.elapsed().as_secs_f64() * 1e3);
        for on in [false, true] {
            native::set(on);
            let (start, held) = (Instant::now(), private_mib());
            let mut r = Rasterizer::new();
            r.image(&mut fonts, line.glyphs[0].cache_key);
            let first = start.elapsed().as_secs_f64() * 1e3;
            for g in &line.glyphs {
                r.image(&mut fonts, g.cache_key);
            }
            println!("start\tnative={on}\tfirst_letter_ms\t{first:.2}\tline_ms\t{:.2}\tprivate_mib\t{:.2}", start.elapsed().as_secs_f64() * 1e3, private_mib() - held);
        }
        println!("start\tprivate_mib_in_all\t{:.2}", private_mib() - before);

        // SAFETY: plain DirectWrite calls.
        let windows = unsafe {
            let factory: IDWriteFactory3 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let old: IDWriteFactory = factory.cast().unwrap();
            Windows { gdi: old.GetGdiInterop().unwrap(), params: old.CreateRenderingParams().unwrap(), factory }
        };
        let tone = unsafe {
            let p: IDWriteRenderingParams1 = windows.params.cast().unwrap();
            println!("params\tgamma\t{}\tcontrast\t{}\tgrey_contrast\t{}\tcleartype_level\t{}", p.GetGamma(), p.GetEnhancedContrast(), p.GetGrayscaleEnhancedContrast(), p.GetClearTypeLevel());
            Tone { gamma: p.GetGamma(), contrast: p.GetEnhancedContrast(), grey_contrast: p.GetGrayscaleEnhancedContrast() }
        };

        println!("letters\tfont\tsize\tscale\tsmoothing\ttheme\tnow_mean\tnow_max\tnative_mean\tnative_max");
        for (name, file, index, text) in fonts_there() {
            let mut fonts = system(&file, index);
            // SAFETY: as above.
            let face: IDWriteFontFace = unsafe {
                windows.factory.CreateFontFaceReference2(&HSTRING::from(file.as_path()), None, index, DWRITE_FONT_SIMULATIONS_NONE).unwrap().CreateFontFace().unwrap().cast().unwrap()
            };
            let mut r = Rasterizer::new();
            for (theme, ink, ground) in [("light", [28u8; 3], [255u8; 3]), ("dark", [230; 3], [30; 3])] {
                let mut sheet = Vec::new();
                for (size, scale, s) in [
                    (14.0, 1.0, Smoothing::Rgb),
                    (16.0, 1.0, Smoothing::Rgb),
                    (20.0, 1.0, Smoothing::Rgb),
                    (16.0, 1.25, Smoothing::Rgb),
                    (16.0, 1.5, Smoothing::Rgb),
                    (16.0, 2.0, Smoothing::Rgb),
                    (14.0, 1.0, Smoothing::Grey),
                    (16.0, 1.0, Smoothing::Grey),
                ] {
                    let line = lay_out(&mut fonts, text, size, scale, s);
                    let grey = s == Smoothing::Grey || scale >= 2.0;
                    native::set(false);
                    let now = ours(&mut fonts, &mut r, &line, ink, ground, &tone);
                    native::set(true);
                    let new = ours(&mut fonts, &mut r, &line, ink, ground, &tone);
                    // SAFETY: `face` is the font `line` was laid out in.
                    let real = unsafe { theirs(&windows, &face, &line, size * scale, grey, ink, ground) };
                    let (a, b) = (apart(&now, &real, ground), apart(&new, &real, ground));
                    println!("letters\t{name}\t{size}\t{scale}\t{}\t{theme}\t{:.2}\t{}\t{:.2}\t{}", if grey { "grey" } else { "stripes" }, a.0, a.1, b.0, b.1);
                    for picture in [now, new, real] {
                        sheet.push((line.width, line.height, picture));
                    }
                }
                save(&folder.join(format!("{}-{theme}.png", name.replace(' ', "-"))), &sheet, ground);
            }
        }

        println!("speed\tfont\tglyphs\tnow_us\tnative_us");
        for (name, file, index, _) in fonts_there() {
            let mut fonts = system(&file, index);
            let id = fonts.db().faces().next().unwrap().id;
            let weight = fonts.db().faces().next().unwrap().weight;
            let keys: Vec<_> = (0..600u16)
                .map(|n| {
                    ct::CacheKey::new(id, 20 + n % 200, 16.0, (f32::from(n % 4) / 4.0, 0.0), weight, ct::CacheKeyFlags::from_bits_retain(1 << 16)).0
                })
                .collect();
            let mut took = [f64::MAX; 2];
            for _ in 0..5 {
                for on in [false, true] {
                    native::set(on);
                    let mut r = Rasterizer::new();
                    // Opening the font is counted above, not here.
                    r.image(&mut fonts, keys[0]);
                    let start = Instant::now();
                    for key in &keys {
                        std::hint::black_box(r.image(&mut fonts, *key));
                    }
                    took[usize::from(on)] = took[usize::from(on)].min(start.elapsed().as_secs_f64() * 1e6 / keys.len() as f64);
                }
            }
            println!("speed\t{name}\t{}\t{:.1}\t{:.1}", keys.len(), took[0], took[1]);
        }

        println!("open\tfont\tnow_ms\tnative_ms\tnow_mib\tnative_mib");
        for (name, file, index, text) in fonts_there() {
            let mut fonts = system(&file, index);
            let line = lay_out(&mut fonts, text, 16.0, 1.0, Smoothing::Rgb);
            let mut out = Vec::new();
            for on in [false, true] {
                native::set(on);
                let (start, held) = (Instant::now(), private_mib());
                let mut r = Rasterizer::new();
                for g in &line.glyphs {
                    std::hint::black_box(r.image(&mut fonts, g.cache_key));
                }
                out.push((start.elapsed().as_secs_f64() * 1e3, private_mib() - held));
            }
            println!("open\t{name}\t{:.2}\t{:.2}\t{:.2}\t{:.2}", out[0].0, out[1].0, out[0].1, out[1].1);
        }
    }

    fn fonts_there() -> impl Iterator<Item = (&'static str, PathBuf, u32, &'static str)> {
        fonts().into_iter().filter(|f| f.1.exists())
    }

    /// Only face `index` of `file`.
    fn system(file: &Path, index: u32) -> ct::FontSystem {
        let mut db = ct::fontdb::Database::new();
        db.load_font_source(ct::fontdb::Source::File(file.into()));
        let others: Vec<_> = db.faces().filter(|f| f.index != index).map(|f| f.id).collect();
        for id in others {
            db.remove_face(id);
        }
        ct::FontSystem::new_with_locale_and_db("en-US".into(), db)
    }
}
