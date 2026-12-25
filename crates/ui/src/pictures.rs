//! Pictures for the preview pane and the rows: images we decode ourselves, and the pictures the
//! system has already made of a file (Explorer's thumbnail cache on Windows, the freedesktop
//! thumbnail cache on Linux), which is also where a video's poster frame comes from.
//!
//! Everything here blocks and may read the disk, so it runs on a worker, never on the UI
//! thread. [`picture_unless`] takes the first of these there is:
//!
//! - the picture in the system's cache, where it is as good as ours for whom it is ([`For`]) and
//!   sooner had: a lookup and one small PNG or bitmap;
//! - for a row, the small picture a camera wrote into its photo;
//! - our own decode, for the image formats we read;
//! - the system's thumbnail, made now (Windows extracts it in its own surrogate process; on
//!   Linux the desktop's thumbnailer is asked over D-Bus).
//!
//! Decoding is safe Rust with limits on file size, dimensions and memory, and the result is
//! always scaled down to the size asked for, never kept at the file's size.

use std::path::Path;

pub(crate) mod decode;
#[cfg(target_os = "linux")]
pub(crate) mod freedesktop;
#[cfg(windows)]
use crate::winshell;

/// A decoded picture, ready for `iced::widget::image::Handle::from_rgba`.
#[derive(Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Straight (not premultiplied) RGBA, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
    /// The file's own size in pixels, when we know it (our own decodes); a system thumbnail
    /// does not say.
    pub full: Option<(u32, u32)>,
    pub source: Source,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("full", &self.full)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Where a picture came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// We decoded the file.
    Decoded,
    /// The system's thumbnail of the file (a photo, a video's poster frame, a document page).
    System,
}

/// What kind of file this is, for the pane: by its extension, never by reading it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// We can decode it ourselves.
    Image,
    /// A picture only the system can make: photos in formats we do not read (HEIC, AVIF,
    /// RAW, PSD).
    SystemImage,
    Video,
    /// Anything else, SVG among it: its text shows, because a small one can be made to take any
    /// memory to draw, or to overflow the stack, and nothing here could stop it. The system may still have a picture of it (a PDF page, an Office
    /// document), so [`cached`] is worth asking on Windows.
    Other,
}

pub fn kind(path: &Path) -> Kind {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Kind::Other;
    };
    let ext = ext.to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "gif" | "webp" | "bmp" | "dib"
        | "ico" | "cur" | "tif" | "tiff" => Kind::Image,
        "heic" | "heif" | "avif" | "jxl" | "psd" | "cr2" | "cr3" | "nef" | "arw" | "dng"
        | "orf" | "rw2" | "raf" | "srw" | "pef" | "tga" | "exr" | "hdr" | "dds" | "jp2" => {
            Kind::SystemImage
        }
        // Not .ts or .mts: far more often TypeScript than MPEG transport streams.
        "mp4" | "m4v" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "mpg" | "mpeg" | "m2ts"
        | "flv" | "3gp" | "ogv" | "asf" | "vob" => Kind::Video,
        _ => Kind::Other,
    }
}

/// Who a picture is for, which says how large it is made and how much making it may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum For {
    /// The preview, which shows it within a square this many pixels wide.
    Preview(u32),
    /// A row, which shows the middle of it: a square this many pixels wide.
    Row(u32),
}

impl For {
    /// Pixels wanted on the long side of a picture of this size: for a row, as many as leave its
    /// short one as long as the square. Of a panorama no more than four times as many are read,
    /// and its picture is less sharp.
    fn long(self, (w, h): (u32, u32)) -> u32 {
        let long = match self {
            For::Preview(side) => side,
            For::Row(side) => {
                let (long, short) = (f64::from(w.max(h)), f64::from(w.min(h).max(1)));
                (f64::from(side) * (long / short).min(4.0)).round() as u32
            }
        };
        long.clamp(16, 2048)
    }

    /// The same of a picture whose size is not known, which has the shape of most photos.
    fn long_of_any(self) -> u32 {
        self.long((4, 3))
    }
}

/// The system's cached picture of `path`, where that is as good as our own and sooner had. It
/// neither decodes the file nor starts a thumbnailer.
fn ready(path: &Path, who: For) -> Option<Picture> {
    // For the preview, only of a large PNG, WebP or TIFF, which costs 200 to 500 ms to decode
    // (12 MP; a JPEG decoded at a fraction of its size, 55 to 75 ms).
    if matches!(who, For::Preview(_)) && !big(path) {
        return None;
    }
    let raw = cached(path, who.long_of_any())?;
    let wanted = who.long((raw.width, raw.height));
    let enough = match who {
        For::Preview(_) => wanted.min(BIG_ENOUGH),
        For::Row(_) => wanted,
    };
    (raw.width.max(raw.height) >= enough).then(|| system(raw, who))
}

fn cached(path: &Path, max: u32) -> Option<Rgba> {
    #[cfg(windows)]
    {
        winshell::thumbnail(path, max, winshell::Mode::CacheOnly)
    }
    #[cfg(target_os = "linux")]
    {
        freedesktop::cached(path, max)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (path, max);
        None
    }
}

/// The best picture of `path` for `who`. This can take 50 to 200 ms for a large photo and longer
/// for a video the system has not seen, so there is none once `stopped` says that nobody wants
/// it any more: asked as a decode starts, and while waiting for the desktop's thumbnailer.
pub fn picture_unless(path: &Path, who: For, stopped: &dyn Fn() -> bool) -> Option<Picture> {
    let ours = || match decode::decode(path, who, stopped) {
        Ok(p) => Some(p),
        Err(decode::Why::Stopped) => None,
        // A file we could not read ourselves (a TIFF compression we lack, a truncated file,
        // one too large) may still have a system picture.
        Err(_) => made_by_system(path, who, stopped),
    };
    match kind(path) {
        Kind::Image => ready(path, who).or_else(ours),
        Kind::SystemImage | Kind::Video | Kind::Other => made_by_system(path, who, stopped),
    }
}

/// Images other than JPEG at least this large try the system's picture before decoding.
const BIG_FILE: u64 = 2 << 20;
/// A system picture this many pixels on its long side is good enough for a big file.
const BIG_ENOUGH: u32 = 512;

fn big(path: &Path) -> bool {
    let jpeg = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "jpe" | "jfif"
        )
    });
    !jpeg && std::fs::metadata(path).is_ok_and(|m| m.len() >= BIG_FILE)
}

fn made_by_system(path: &Path, who: For, stopped: &dyn Fn() -> bool) -> Option<Picture> {
    let max = who.long_of_any();
    #[cfg(windows)]
    {
        // The shell makes it in one call.
        let _ = stopped;
        winshell::thumbnail(path, max, winshell::Mode::Thumbnail).map(|p| system(p, who))
    }
    #[cfg(target_os = "linux")]
    {
        freedesktop::make(path, max, stopped).map(|p| system(p, who))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (path, max, stopped);
        None
    }
}

/// Raw RGBA from a system cache, as a `Picture` no larger than `who` wants.
fn system(raw: Rgba, who: For) -> Picture {
    let max = who.long((raw.width, raw.height));
    let (width, height, rgba) = decode::fit_rgba(raw.width, raw.height, raw.rgba, max);
    Picture {
        width,
        height,
        rgba,
        full: None,
        source: Source::System,
    }
}

/// Plain pixels handed between the platform modules and here.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_by_extension() {
        assert_eq!(kind(Path::new("a/B.JPG")), Kind::Image);
        assert_eq!(kind(Path::new("x.webp")), Kind::Image);
        assert_eq!(kind(Path::new("x.heic")), Kind::SystemImage);
        assert_eq!(kind(Path::new("logo.svg")), Kind::Other);
        assert_eq!(kind(Path::new("clip.MKV")), Kind::Video);
        assert_eq!(kind(Path::new("notes.txt")), Kind::Other);
        assert_eq!(kind(Path::new("app.ts")), Kind::Other);
        assert_eq!(kind(Path::new("mod.mts")), Kind::Other);
        assert_eq!(kind(Path::new("noext")), Kind::Other);
    }
}
