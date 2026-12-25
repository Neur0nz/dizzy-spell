//! `--icon-probe`: times the system's icons, for a developer.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::time::Instant;

use iced::widget::image;

#[cfg(windows)]
use super::windows;
use super::{cache, get, own_icon, size, Key, Native, Reader, Slot};

/// `dizzy-spell --icon-probe <folder>`: how long the system takes to give icons and what size
/// they come at, with no window. Writes `report.tsv`, `summary.txt` and each icon as a PNG
/// into the folder, and prints the summary. `px` asks for them at that size, as a window on a
/// display of another scale does; `None` is the system's own.
pub fn probe(out: &Path, px: Option<u32>) -> std::io::Result<()> {
    std::fs::create_dir_all(out.join("icons"))?;
    let mut summary = String::new();
    #[cfg(windows)]
    {
        let (dpi, small) = windows::dpi_aware();
        let _ = writeln!(
            summary,
            "system dpi {dpi} (scale {:.0}%), small icon {small} px",
            dpi as f32 / 96.0 * 100.0
        );
    }
    let px = px.unwrap_or_else(size);
    let t = Instant::now();
    let mut reader = Reader::new();
    let _ = writeln!(summary, "reader start {:.2} ms", ms(t));

    const EXTS: [&str; 48] = [
        "", "txt", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "jpg", "jpeg", "png", "gif",
        "bmp", "svg", "webp", "mp3", "wav", "flac", "mp4", "mkv", "avi", "zip", "7z", "rar", "tar",
        "gz", "html", "css", "js", "ts", "json", "xml", "md", "rs", "py", "c", "cpp", "h", "cs",
        "java", "go", "sh", "ps1", "bat", "dll", "msi", "iso",
    ];
    let mut keys: Vec<Key> = vec![Key::Folder];
    keys.extend(EXTS.iter().map(|e| Key::Ext(e.to_string())));
    keys.extend(probe_files().into_iter().map(Key::File));

    let mut tsv = String::from("pass\tkind\tkey\tms\twidth\theight\tfile\n");
    let mut per_kind: HashMap<(&str, u8), Vec<f64>> = HashMap::new();
    for pass in 1..=2u8 {
        for (i, key) in keys.iter().enumerate() {
            let t = Instant::now();
            let got = reader.read(key, px).and_then(|i| i.on(true));
            let took = ms(t);
            let (kind, name) = match key {
                Key::Folder => ("type", "folder".to_string()),
                Key::Ext(e) => ("type", format!(".{e}")),
                Key::File(p) => ("file", p.display().to_string()),
            };
            per_kind.entry((kind, pass)).or_default().push(took);
            let (w, h, file) = match &got {
                Some(Native::Raster(image::Handle::Rgba {
                    width,
                    height,
                    pixels,
                    ..
                })) => {
                    let file = format!("{i:03}.png");
                    if pass == 1 {
                        write_png(&out.join("icons").join(&file), *width, *height, pixels)?;
                    }
                    (width.to_string(), height.to_string(), file)
                }
                Some(Native::Raster(_)) => ("?".into(), "?".into(), String::new()),
                Some(Native::Vector(_) | Native::Pale(_)) => {
                    ("svg".into(), "svg".into(), String::new())
                }
                None => ("-".into(), "-".into(), String::new()),
            };
            let _ = writeln!(tsv, "{pass}\t{kind}\t{name}\t{took:.3}\t{w}\t{h}\t{file}");
        }
    }
    let mut kinds: Vec<_> = per_kind.into_iter().collect();
    kinds.sort_by(|a, b| a.0.cmp(&b.0));
    for ((kind, pass), mut v) in kinds {
        v.sort_by(f64::total_cmp);
        let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        let _ = writeln!(
            summary,
            "pass {pass} by {kind}: {} icons, median {:.3} ms, p90 {:.3} ms, max {:.3} ms, total {:.1} ms",
            v.len(),
            at(0.5),
            at(0.9),
            at(1.0),
            v.iter().sum::<f64>()
        );
    }

    // What a frame pays: one `get` per visible row, all cached.
    {
        let c = cache();
        let mut s = c.state.lock().unwrap_or_else(PoisonError::into_inner);
        let icons = s.sizes.entry(size()).or_default();
        icons.folder = Some(Slot::Missing);
        for e in EXTS {
            icons.exts.insert(e.to_string(), Slot::Missing);
        }
    }
    let rows: Vec<(PathBuf, bool, &str)> = (0..30)
        .map(|i| {
            let e = EXTS[i % EXTS.len()];
            (PathBuf::from(format!("C:/x/file{i}.{e}")), i % 7 == 0, e)
        })
        .collect();
    let frames = 20_000;
    let t = Instant::now();
    for _ in 0..frames {
        for (p, d, e) in &rows {
            std::hint::black_box(get(p, *d, e));
        }
    }
    let _ = writeln!(
        summary,
        "per frame (30 visible rows, cached): {:.2} us",
        ms(t) * 1000.0 / frames as f64
    );

    std::fs::write(out.join("report.tsv"), tsv)?;
    std::fs::write(out.join("summary.txt"), &summary)?;
    print!("{summary}");
    Ok(())
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Files with their own icons to time: programs and shortcuts every Windows has.
fn probe_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(windows) {
        let win = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        out.push(win.join("explorer.exe"));
        out.push(win.join("System32").join("notepad.exe"));
        let mut dirs = vec![win.join("System32")];
        if let Some(pd) = std::env::var_os("ProgramData") {
            dirs.push(PathBuf::from(pd).join("Microsoft\\Windows\\Start Menu\\Programs"));
        }
        if let Some(home) = oskit::dirs::home() {
            dirs.push(home.join("Desktop"));
        }
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut n = 0;
            for e in rd.flatten() {
                let p = e.path();
                let ext = p
                    .extension()
                    .map(|e| e.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                if own_icon(&ext) && n < 20 {
                    out.push(p);
                    n += 1;
                }
            }
        }
    } else {
        if let Ok(rd) = std::fs::read_dir("/usr/share/applications") {
            out.extend(rd.flatten().map(|e| e.path()).take(20));
        }
    }
    out
}

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
    let f = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut e = ::png::Encoder::new(f, w, h);
    e.set_color(::png::ColorType::Rgba);
    e.set_depth(::png::BitDepth::Eight);
    e.write_header()
        .and_then(|mut wr| wr.write_image_data(rgba))
        .map_err(std::io::Error::other)
}
