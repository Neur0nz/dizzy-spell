//! The freedesktop thumbnail cache (https://specifications.freedesktop.org/thumbnail-spec/):
//! file managers keep a PNG of each photo, video, PDF and document they have shown, under
//! `$XDG_CACHE_HOME/thumbnails/<size>/<md5 of the file URI>.png`. We read it, and when it has
//! none we can ask the desktop's thumbnailer (tumbler, or whatever answers
//! `org.freedesktop.thumbnails.Thumbnailer1` on the session bus) to make one; that is also how
//! a video gets a poster frame without any codec of ours.

use std::fs::File;
use std::io::{BufRead, BufReader, Seek};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, UNIX_EPOCH};

use iced::futures::{FutureExt, StreamExt};
use md5::{Digest, Md5};
use zbus::blocking::MessageIterator;
use zbus::{MatchRule, MessageStream};

use super::Rgba;

/// The cache's sizes, smallest first: (folder, flavor for the thumbnailer, pixels).
const SIZES: [(&str, u32); 4] = [
    ("normal", 128),
    ("large", 256),
    ("x-large", 512),
    ("xx-large", 1024),
];

/// How long [`make`] waits for the thumbnailer before giving up.
const MAKE_WAIT: Duration = Duration::from_secs(4);

fn cache_root() -> Option<PathBuf> {
    Some(oskit::dirs::xdg_cache()?.join("thumbnails"))
}

/// The URI the spec names thumbnails by: `file://` and the path with every byte escaped that
/// GLib's `g_filename_to_uri` escapes, so the name matches what file managers wrote.
pub fn uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        let keep = b.is_ascii_alphanumeric() || b"-._~!$&'()*+,/:=@".contains(&b);
        if keep {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

fn name(uri: &str) -> String {
    let d = Md5::digest(uri.as_bytes());
    let mut s = String::with_capacity(36);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s.push_str(".png");
    s
}

/// Cache folders to look in for `max` pixels: the smallest that is big enough first, then
/// larger ones, then smaller ones (a small picture beats none).
fn order(max: u32) -> Vec<usize> {
    let first = SIZES
        .iter()
        .position(|&(_, s)| s >= max)
        .unwrap_or(SIZES.len() - 1);
    let mut v: Vec<usize> = (first..SIZES.len()).collect();
    v.extend((0..first).rev());
    v
}

fn mtime(path: &Path) -> Option<u64> {
    let m = std::fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    Some(
        m.modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs(),
    )
}

/// The cached thumbnail, if one exists and is not stale.
pub fn cached(path: &Path, max: u32) -> Option<Rgba> {
    cached_in(&cache_root()?, path, max)
}

fn cached_in(root: &Path, path: &Path, max: u32) -> Option<Rgba> {
    let modified = mtime(path)?;
    let uri = uri(path);
    let file = name(&uri);
    let pictures = order(max).into_iter().map(|i| root.join(SIZES[i].0));
    pictures
        .map(|dir| dir.join(&file))
        .find_map(|p| pixels(open(&p, &uri, modified)?))
}

/// Open one thumbnail PNG, checking that it is for this file as it is now (`Thumb::URI` and
/// `Thumb::MTime`, when present, must match).
fn open(p: &Path, uri: &str, modified: u64) -> Option<png::Reader<BufReader<File>>> {
    let f = File::open(p).ok()?;
    if f.metadata().ok()?.len() > 16 << 20 {
        return None;
    }
    let mut dec = png::Decoder::new(BufReader::new(f));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let reader = dec.read_info().ok()?;
    let info = reader.info();
    if info.width > 2048 || info.height > 2048 {
        return None;
    }
    for t in &info.uncompressed_latin1_text {
        match t.keyword.as_str() {
            "Thumb::MTime" => {
                // Some writers store fractional seconds.
                let secs = t.text.split('.').next()?.trim().parse::<u64>().ok()?;
                if secs != modified {
                    return None;
                }
            }
            "Thumb::URI" if t.text != uri => return None,
            _ => {}
        }
    }
    Some(reader)
}

/// The picture of a PNG whose header is read, expanded to 8 bits a channel (`EXPAND` and
/// `STRIP_16`).
pub fn pixels(mut reader: png::Reader<impl BufRead + Seek>) -> Option<Rgba> {
    let mut buf = vec![0; reader.output_buffer_size()];
    let out = reader.next_frame(&mut buf).ok()?;
    buf.truncate(out.buffer_size());
    let n = out.width as usize * out.height as usize;
    let rgba: Vec<u8> = match out.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&l| [l, l, l, 255]).collect(),
        png::ColorType::Indexed => return None, // EXPAND turns these into RGB(A)
    };
    (rgba.len() == n * 4).then_some(Rgba {
        width: out.width,
        height: out.height,
        rgba,
    })
}

/// Ask the desktop's thumbnailer to make the thumbnail now, wait for it (up to a few
/// seconds, until it says it is done, or until `stopped`), and read it. `None` when no
/// thumbnailer runs or it cannot read the file.
pub fn make(path: &Path, max: u32, stopped: &dyn Fn() -> bool) -> Option<Rgba> {
    if let Some(px) = cached(path, max) {
        return Some(px);
    }
    let mime = mime(path)?;
    let i = order(max)[0];
    let (flavor, _) = SIZES[i];
    let modified = mtime(path)?;
    let uri = uri(path);
    let root = cache_root()?;
    if failed(&root, &uri, modified) {
        return None;
    }
    let file = root.join(flavor).join(name(&uri));
    let mut done = Done::listen()?;
    let job = queue(&uri, mime, flavor)?;
    // The thumbnailer writes the file atomically (to a temporary name, then renamed), so
    // looking for it is as good as waiting to hear of it. Of one that it cannot make there is
    // nothing to see: tumbler leaves no mark, and only says that it is done.
    let start = Instant::now();
    let mut nap = Duration::from_millis(15);
    while start.elapsed() < MAKE_WAIT && !stopped() {
        std::thread::sleep(nap);
        nap = (nap * 3 / 2).min(Duration::from_millis(200));
        let done = done.with(job);
        if let Some(px) = open(&file, &uri, modified).and_then(pixels) {
            return Some(px);
        }
        if done {
            return None;
        }
    }
    None
}

/// Whether some program could not read the file as it is now: it leaves a mark under
/// fail/<program>/.
fn failed(root: &Path, uri: &str, modified: u64) -> bool {
    let programs = std::fs::read_dir(root.join("fail"));
    let mut programs = programs.into_iter().flatten().flatten();
    programs.any(|dir| open(&dir.path().join(name(uri)), uri, modified).is_some())
}

/// What the thumbnailer says of the jobs it is done with, whatever came of them.
struct Done(MessageStream);

impl Done {
    /// Before a job is queued, as it may be done before its number is known.
    fn listen() -> Option<Done> {
        let rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(THUMBNAILER)
            .ok()?
            .member("Finished")
            .ok()?
            .build();
        let said = MessageIterator::for_match_rule(rule, bus()?, None).ok()?;
        Some(Done(said.into_inner()))
    }

    /// Whether it is done with `job`, by what it said up to now.
    fn with(&mut self, job: u32) -> bool {
        let mut said = std::iter::from_fn(|| self.0.next().now_or_never().flatten());
        said.any(|m| m.is_ok_and(|m| m.body().deserialize::<u32>().is_ok_and(|j| j == job)))
    }
}

/// The session bus, on one connection for the whole run.
pub fn bus() -> Option<&'static zbus::blocking::Connection> {
    static BUS: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();
    BUS.get_or_init(|| zbus::blocking::Connection::session().ok())
        .as_ref()
}

const THUMBNAILER: &str = "org.freedesktop.thumbnails.Thumbnailer1";

/// `Thumbnailer1.Queue(uris, mime_types, flavor, scheduler, handle_to_unqueue) -> handle`.
fn queue(uri: &str, mime: &str, flavor: &str) -> Option<u32> {
    let reply = bus()?
        .call_method(
            Some(THUMBNAILER),
            "/org/freedesktop/thumbnails/Thumbnailer1",
            Some(THUMBNAILER),
            "Queue",
            &(vec![uri], vec![mime], flavor, "foreground", 0u32),
        )
        .ok()?;
    reply.body().deserialize::<u32>().ok()
}

/// The MIME type the thumbnailer wants, from the extension, for the kinds worth asking about.
fn mime(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "heic" | "heif" => "image/heif",
        "avif" => "image/avif",
        "jxl" => "image/jxl",
        "psd" => "image/vnd.adobe.photoshop",
        "svg" => "image/svg+xml",
        "cr2" => "image/x-canon-cr2",
        "cr3" => "image/x-canon-cr3",
        "nef" => "image/x-nikon-nef",
        "arw" => "image/x-sony-arw",
        "dng" => "image/x-adobe-dng",
        "orf" => "image/x-olympus-orf",
        "rw2" => "image/x-panasonic-rw2",
        "raf" => "image/x-fuji-raf",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "wmv" => "video/x-ms-wmv",
        "mpg" | "mpeg" => "video/mpeg",
        "m2ts" => "video/mp2t",
        "flv" => "video/x-flv",
        "3gp" => "video/3gpp",
        "ogv" => "video/ogg",
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_escapes_like_glib() {
        assert_eq!(
            uri(Path::new("/home/a b/x.png")),
            "file:///home/a%20b/x.png"
        );
        assert_eq!(
            uri(Path::new("/t/100%;#?[].jpg")),
            "file:///t/100%25%3B%23%3F%5B%5D.jpg"
        );
        assert_eq!(
            uri(Path::new("/t/it's(1)+=@,$&!~*.png")),
            "file:///t/it's(1)+=@,$&!~*.png"
        );
        assert_eq!(uri(Path::new("/t/\u{e9}.png")), "file:///t/%C3%A9.png");
    }

    #[test]
    fn name_is_md5_of_uri() {
        // From the spec's example.
        assert_eq!(
            name("file:///home/jens/photos/me.png"),
            "c6ee772d9e49320e97ec29a7eb5b1697.png"
        );
    }

    #[test]
    fn size_order() {
        assert_eq!(order(100), vec![0, 1, 2, 3]);
        assert_eq!(order(400), vec![2, 3, 1, 0]);
        assert_eq!(order(2000), vec![3, 2, 1, 0]);
    }

    /// A thumbnail in a cache of the test's own is read back; one of the file as it was before
    /// is not, and neither is another program's mark that it could not read the file then.
    #[test]
    fn reads_fresh_and_skips_stale() {
        let dir = testkit::TempDir::new();
        let cache = dir.join("thumbnails");
        let photo = dir.join("photo one.jpg");
        std::fs::write(&photo, b"not really a jpeg").unwrap();
        let uri = uri(&photo);
        let write = |into: &str, mtime: u64| {
            std::fs::create_dir_all(cache.join(into)).unwrap();
            let f = File::create(cache.join(into).join(name(&uri))).unwrap();
            let mut e = png::Encoder::new(std::io::BufWriter::new(f), 4, 2);
            e.set_color(png::ColorType::Rgb);
            e.add_text_chunk("Thumb::URI".into(), uri.clone()).unwrap();
            e.add_text_chunk("Thumb::MTime".into(), mtime.to_string())
                .unwrap();
            let mut w = e.write_header().unwrap();
            w.write_image_data(&[200u8; 4 * 2 * 3]).unwrap();
        };
        let m = mtime(&photo).unwrap();
        assert!(cached_in(&cache, &photo, 200).is_none());
        write("large", m);
        let got = cached_in(&cache, &photo, 200).expect("fresh thumbnail");
        assert_eq!((got.width, got.height), (4, 2));
        assert_eq!(&got.rgba[..4], &[200, 200, 200, 255]);
        write("large", m + 1);
        assert!(cached_in(&cache, &photo, 200).is_none());

        assert!(!failed(&cache, &uri, m));
        write("fail/some-files-app-1.0", m + 1);
        assert!(!failed(&cache, &uri, m));
        write("fail/some-files-app-1.0", m);
        assert!(failed(&cache, &uri, m));
    }

    /// With a thumbnailer on the session bus (tumbler), a cache of its own and a photo that it can
    /// read: `XDG_CACHE_HOME=$(mktemp -d) PHOTO=a.jpg cargo test -p dizzy-ui --lib
    /// thumbnailer_answers -- --ignored`.
    #[test]
    #[ignore]
    fn a_thumbnailer_answers_for_good_files_and_bad_ones() {
        let photo = PathBuf::from(std::env::var_os("PHOTO").unwrap());
        let made = make(&photo, 160, &|| false).expect("a picture of a good photo");
        assert_eq!(made.width.max(made.height), 256);
        let dir = testkit::TempDir::new();
        let bad = dir.join("bad.jpg");
        std::fs::write(&bad, b"\xff\xd8\xff\xe0 no photo at all").unwrap();
        let start = Instant::now();
        assert!(make(&bad, 160, &|| false).is_none());
        assert!(start.elapsed() < MAKE_WAIT / 2, "{:?}", start.elapsed());
    }
}
