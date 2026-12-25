//! Our own image decoding, in safe Rust, to a picture no larger than the pane needs.
//!
//! JPEG goes through jpeg-decoder, which decodes straight to 1/2, 1/4 or 1/8 of the size when
//! that is still at least the size asked for, so a 12 MP photo never exists at full size in
//! memory. A row gets the small picture the camera wrote into the photo, where it will do
//! ([`embedded`]). Every other format goes through the image crate under [`limits`], then is
//! scaled down. EXIF orientation is applied, so portrait phone photos stand up.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use jpeg_decoder::Decoder;

use super::{For, Picture, Source};

/// Files larger than this are not decoded by us (the system's thumbnail may still show).
pub const MAX_FILE: u64 = 512 << 20;
/// Largest width or height we decode.
pub const MAX_SIDE: u32 = 32_768;
/// Most memory the decodes under way may take, together (`Room`). A 64 MP RGBA image is
/// 256 MiB; a JPEG decoded at a fraction of its size needs a fraction of that, unless it is
/// progressive (`kept`).
pub const MAX_ALLOC: u64 = 320 << 20;
/// Most memory one decode may take: past `MAX_ALLOC` it runs with no other beside it. This is
/// a 268 MP RGBA image. A file whose header asks for more is not decoded by us: one of a few
/// hundred bytes can ask for 4 GB.
pub const MAX_ONE: u64 = 1 << 30;
/// The same for a row's small picture, and for all of them under way together: nobody asked to
/// see those files, so half of `MAX_ALLOC` stays for the preview somebody did ask for. A
/// progressive JPEG of 50 MP, as a phone's largest are, needs 150 MiB, and a PNG of 40 to 55 MP
/// that much.
pub const MAX_ROW: u64 = MAX_ALLOC / 2;
/// How long a decode waits for others to be done with that memory before it starts anyway. One
/// of them may never be: its file is on a share that went away.
const ROOM_WAIT: Duration = Duration::from_secs(5);

/// Why a decode failed; the details are for `Debug` (tests, logs).
#[derive(Debug)]
#[allow(dead_code)]
pub enum Why {
    Io(std::io::Error),
    TooLarge,
    /// Nobody wants the picture any more.
    Stopped,
    Format(String),
    Unknown,
}

impl From<std::io::Error> for Why {
    fn from(e: std::io::Error) -> Self {
        Why::Io(e)
    }
}

impl From<jpeg_decoder::Error> for Why {
    fn from(e: jpeg_decoder::Error) -> Self {
        Why::Format(e.to_string())
    }
}

impl From<image::ImageError> for Why {
    fn from(e: image::ImageError) -> Self {
        match e {
            image::ImageError::Limits(_) => Why::TooLarge,
            image::ImageError::IoError(e) => Why::Io(e),
            e => Why::Format(e.to_string()),
        }
    }
}

fn limits() -> image::Limits {
    let mut l = image::Limits::default();
    l.max_image_width = Some(MAX_SIDE);
    l.max_image_height = Some(MAX_SIDE);
    l.max_alloc = Some(MAX_ONE);
    l
}

/// The memory one decode takes, as its header says: the part of `MAX_ALLOC` it holds until it
/// is dropped, or all of it and more. The preview reads a few files at once, and rows' small
/// pictures are made beside it; without this, five large photos took five times `MAX_ALLOC`.
struct Room {
    bytes: u64,
    row: bool,
}

/// What the decodes under way hold.
#[derive(Default)]
struct Taken {
    all: u64,
    /// Of that, the rows'.
    rows: u64,
    /// The previews waiting for theirs.
    previews: usize,
}

impl Taken {
    /// Whether a decode of `bytes` waits.
    fn full(&self, bytes: u64, row: bool) -> bool {
        // A row goes after any preview: each would start as another ends, and none leave room for
        // a large one.
        let rows = || self.previews > 0 || self.rows > 0 && self.rows + bytes > MAX_ROW;
        self.all > 0 && self.all + bytes > MAX_ALLOC || row && rows()
    }
}

static TAKEN: (Mutex<Taken>, Condvar) = (
    Mutex::new(Taken {
        all: 0,
        rows: 0,
        previews: 0,
    }),
    Condvar::new(),
);

impl Room {
    /// Wait until `bytes` fit beside the other decodes. `stopped` is asked after the wait.
    fn take(bytes: u64, who: For, stopped: &dyn Fn() -> bool) -> Result<Room, Why> {
        let row = matches!(who, For::Row(_));
        if bytes > if row { MAX_ROW } else { MAX_ONE } {
            return Err(Why::TooLarge);
        }
        let (taken, freed) = &TAKEN;
        let mut taken = taken.lock().unwrap_or_else(PoisonError::into_inner);
        if taken.full(bytes, row) {
            taken.previews += usize::from(!row);
            (taken, _) = freed
                .wait_timeout_while(taken, ROOM_WAIT, |t| t.full(bytes, row))
                .unwrap_or_else(PoisonError::into_inner);
            taken.previews -= usize::from(!row);
            // For the rows that waited for this one.
            freed.notify_all();
        }
        if stopped() {
            return Err(Why::Stopped);
        }
        // The decoders ask for it without a way to fail: one that does ends the program.
        let bytes_now = usize::try_from(bytes).map_err(|_| Why::TooLarge)?;
        let mut probe = Vec::<u8>::new();
        // Unused, it might be compiled away.
        if std::hint::black_box(&mut probe)
            .try_reserve_exact(bytes_now)
            .is_err()
        {
            return Err(Why::TooLarge);
        }
        drop(probe);
        taken.all += bytes;
        taken.rows += if row { bytes } else { 0 };
        Ok(Room { bytes, row })
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let mut taken = TAKEN.0.lock().unwrap_or_else(PoisonError::into_inner);
        taken.all -= self.bytes;
        taken.rows -= if self.row { self.bytes } else { 0 };
        TAKEN.1.notify_all();
    }
}

/// Decode `path` to the size `who` wants; not once `stopped`, which is asked before the work
/// that takes long.
pub fn decode(path: &Path, who: For, stopped: &dyn Fn() -> bool) -> Result<Picture, Why> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Why::Unknown);
    }
    if meta.len() > MAX_FILE {
        return Err(Why::TooLarge);
    }
    let mut r = BufReader::with_capacity(64 << 10, file);
    // By content first: a PNG named .jpg is common enough (downloads, screenshots).
    let mut magic = [0u8; 32];
    let n = read_up_to(&mut r, &mut magic)?;
    r.seek(SeekFrom::Start(0))?;
    let format = image::guess_format(&magic[..n])
        .ok()
        .or_else(|| ImageFormat::from_path(path).ok())
        .ok_or(Why::Unknown)?;
    // A panic in a decoder is a bug in it, not a reason to take the window down.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if format == ImageFormat::Jpeg {
            jpeg(r, who, stopped)
        } else {
            other(r, format, who, stopped)
        }
    }))
    .unwrap_or_else(|_| Err(Why::Format("decoder panicked".into())))
}

fn read_up_to(r: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

fn other(
    r: BufReader<File>,
    format: ImageFormat,
    who: For,
    stopped: &dyn Fn() -> bool,
) -> Result<Picture, Why> {
    let mut reader = ImageReader::with_format(r, format);
    reader.limits(limits());
    let mut dec = reader.into_decoder()?;
    // The limits hold for what the decoder takes beside the picture. The picture itself only
    // `ImageReader::decode` counts, which does not say how it is turned (EXIF).
    let bytes = dec.total_bytes();
    let mut left = limits();
    left.reserve(bytes)?;
    // TIFF's decoder takes the picture off by itself.
    if format != ImageFormat::Tiff {
        dec.set_limits(left)?;
    }
    let _room = Room::take(bytes, who, stopped)?;
    let orientation = dec.orientation().unwrap_or(Orientation::NoTransforms);
    let img = DynamicImage::from_decoder(dec)?;
    let (w, h) = (img.width(), img.height());
    let (tw, th) = fit(w, h, who.long((w, h)));
    // Scaled down as it was decoded, and RGBA only then: the other way round a large photo
    // without transparency is in memory twice, the second time a third larger.
    let img = if (tw, th) == (w, h) {
        img
    } else {
        img.thumbnail_exact(tw, th)
    };
    Ok(finish(img.into_rgba8(), orientation, (w, h)))
}

/// Bytes jpeg-decoder keeps for the whole of a JPEG at its full size, however small the scale
/// it is decoded at: nothing much for most, but two for every sample of a progressive one,
/// whose scans each refine the last, and six of a lossless one.
fn kept(r: &mut (impl Read + Seek), info: &jpeg_decoder::ImageInfo) -> u64 {
    use jpeg_decoder::CodingProcess as P;
    let each = match info.coding_process {
        P::DctSequential => return 0,
        P::DctProgressive => 2,
        P::Lossless => 6,
    };
    let (w, h) = (u64::from(info.width), u64::from(info.height));
    let parts = parts(info);
    // The most there can be: every component as large as the picture, in whole blocks.
    let most = (w + 31) * (h + 31) * parts;
    each * samples(r, (w, h), parts).unwrap_or(most)
}

/// Components of a JPEG: one for grey, three for colour, four for print.
fn parts(info: &jpeg_decoder::ImageInfo) -> u64 {
    use jpeg_decoder::PixelFormat as F;
    match info.pixel_format {
        F::L8 | F::L16 => 1,
        F::RGB24 => 3,
        F::CMYK32 => 4,
    }
}

/// How many samples the components of the JPEG at the start of `r` have in all: in most photos
/// the two of colour are a quarter the size of the picture. jpeg-decoder does not say. Nothing
/// when the header is not laid out as expected, or not of a `w` by `h` picture of `parts`.
fn samples(r: &mut (impl Read + Seek), (w, h): (u64, u64), parts: u64) -> Option<u64> {
    r.seek(SeekFrom::Start(2)).ok()?;
    loop {
        // Each part of the header: FF, its kind, and the length of the rest and of itself.
        let mut part = [0; 4];
        r.read_exact(&mut part).ok()?;
        let [0xff, kind, hi, lo] = part else {
            return None;
        };
        let len = u16::from_be_bytes([hi, lo]).checked_sub(2)?;
        match kind {
            // The frame.
            0xc0..=0xc3 => {}
            // Tables, comments and what programs add.
            0xc4 | 0xdb | 0xdd | 0xe0..=0xef | 0xfe => {
                r.seek_relative(len.into()).ok()?;
                continue;
            }
            _ => return None,
        }
        let mut frame = vec![0; len.into()];
        r.read_exact(&mut frame).ok()?;
        let [_, h1, h0, w1, w0, n, each @ ..] = frame.as_slice() else {
            return None;
        };
        let size = (
            u64::from(u16::from_be_bytes([*w1, *w0])),
            u64::from(u16::from_be_bytes([*h1, *h0])),
        );
        // How many blocks across and down each has in a unit of the picture.
        let blocks: Vec<(u64, u64)> = each
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| (u64::from(c[1] >> 4), u64::from(c[1] & 15)))
            .collect();
        if size != (w, h) || u64::from(*n) != parts || blocks.len() as u64 != parts {
            return None;
        }
        let across = 8 * blocks.iter().map(|b| b.0).max()?.max(1);
        let down = 8 * blocks.iter().map(|b| b.1).max()?.max(1);
        let unit: u64 = blocks.iter().map(|b| b.0 * b.1 * 64).sum();
        return Some(w.div_ceil(across) * h.div_ceil(down) * unit);
    }
}

fn jpeg(mut r: BufReader<File>, who: For, stopped: &dyn Fn() -> bool) -> Result<Picture, Why> {
    let mut dec = Decoder::new(&mut r);
    dec.read_info()?;
    let info = dec.info().ok_or(Why::Unknown)?;
    let (w, h) = (u32::from(info.width), u32::from(info.height));
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(Why::TooLarge);
    }
    let (tw, th) = fit(w, h, who.long((w, h)));
    let exif = dec.exif_data();
    let orientation = exif
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    if let (For::Row(_), Some(exif)) = (who, exif) {
        if let Some(img) = embedded(exif, (w, h), (tw, th)) {
            return Ok(finish(img, orientation, (w, h)));
        }
    }
    drop(dec);
    let kept = kept(&mut r, &info);
    r.seek(SeekFrom::Start(0))?;
    let mut dec = Decoder::new(r);
    dec.set_max_decoding_buffer_size(MAX_ONE as usize);
    let (sw, sh) = scale(&mut dec, &info, (tw, th))?;
    // Each component decoded, all of them as one picture, and that as RGBA.
    let scaled = u64::from(sw) * u64::from(sh) * (2 * parts(&info) + 4);
    let _room = Room::take(kept + scaled, who, stopped)?;
    let img = pixels(dec, (sw, sh))?;
    Ok(finish(small(img, tw, th), orientation, (w, h)))
}

/// Have `dec` decode at the smallest of 1/8, 1/4, 1/2 and 1 of the size that is still at least
/// (tw, th): what size that is. Of a lossless JPEG there is only the whole: it has no blocks to
/// take the coarse part of, and jpeg-decoder would give the start of the picture's data as if it
/// were that small.
fn scale(
    dec: &mut Decoder<impl Read>,
    info: &jpeg_decoder::ImageInfo,
    (tw, th): (u32, u32),
) -> Result<(u32, u32), Why> {
    if info.coding_process == jpeg_decoder::CodingProcess::Lossless {
        return Ok((info.width.into(), info.height.into()));
    }
    let (sw, sh) = dec.scale(tw as u16, th as u16)?;
    Ok((sw.into(), sh.into()))
}

/// The whole of a JPEG that `dec` decodes to (w, h).
fn pixels(mut dec: Decoder<impl Read>, (w, h): (u32, u32)) -> Result<RgbaImage, Why> {
    use jpeg_decoder::PixelFormat as F;
    let px = dec.decode()?;
    let format = dec.info().ok_or(Why::Unknown)?.pixel_format;
    let n = (w * h) as usize;
    // More than 8 bits a channel, as only a lossless one has: nothing says how many.
    if format == F::L16 || px.len() != n * format.pixel_bytes() {
        return Err(Why::Format("not 8 bits a channel".into()));
    }
    let mut out = Vec::with_capacity(n * 4);
    match format {
        F::L8 | F::L16 => {
            for l in px {
                out.extend_from_slice(&[l, l, l, 255]);
            }
        }
        F::RGB24 => {
            for p in px.as_chunks::<3>().0 {
                out.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
        }
        F::CMYK32 => {
            for p in px.as_chunks::<4>().0 {
                let [r, g, b] = cmyk(p[0], p[1], p[2], p[3]);
                out.extend_from_slice(&[r, g, b, 255]);
            }
        }
    }
    RgbaImage::from_raw(w, h, out).ok_or(Why::Unknown)
}

/// The small picture a camera wrote into a photo's EXIF data, scaled to fit (tw, th) as the photo
/// of (w, h) would be; none where it has fewer pixels, or another shape. Many cameras write one
/// of 160 by 120 for every photo, with black bars where it is wider than that, and some editors
/// leave the one of the photo before it was cropped. It costs a sixtieth of what the photo does
/// (12 MP, `time_decode`).
fn embedded(exif: &[u8], (w, h): (u32, u32), (tw, th): (u32, u32)) -> Option<RgbaImage> {
    let mut dec = Decoder::new(second_picture(exif)?);
    dec.read_info().ok()?;
    let info = dec.info()?;
    let (ew, eh) = (u32::from(info.width), u32::from(info.height));
    // To a pixel, as either is rounded.
    let enough = ew + 1 >= tw && eh + 1 >= th;
    let alike = (u64::from(ew) * u64::from(h)).abs_diff(u64::from(eh) * u64::from(w));
    // What it takes is not counted (`Room`), so not much.
    if !enough || alike > u64::from(w.max(h)) || ew.max(eh) > 1024 {
        return None;
    }
    let size = scale(&mut dec, &info, (tw, th)).ok()?;
    let img = pixels(dec, size).ok()?;
    let (tw, th) = fit(size.0, size.1, tw.max(th));
    Some(small(img, tw, th))
}

/// The JPEG in EXIF data, which is a TIFF file: its first directory tells of the photo, and the
/// second where the small picture is.
fn second_picture(exif: &[u8]) -> Option<&[u8]> {
    let little = match exif.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let number = |at: usize, long: bool| {
        let bytes = exif.get(at..)?.get(..if long { 4 } else { 2 })?;
        let add = |n: usize, b: &u8| n << 8 | usize::from(*b);
        Some(if little {
            bytes.iter().rev().fold(0, add)
        } else {
            bytes.iter().fold(0, add)
        })
    };
    // A directory: how many entries, 12 bytes for each, and where the next directory is.
    let first = number(4, true)?;
    let next = first.checked_add(2 + 12 * number(first, false)?)?;
    let second = number(next, true).filter(|at| *at > 0)?;
    let entry = |tag: usize| {
        let mut entries = (0..number(second, false)?).map(|i| second + 2 + 12 * i);
        let at = entries.find(|at| number(*at, false) == Some(tag))?;
        number(at + 8, true)
    };
    // JPEGInterchangeFormat and JPEGInterchangeFormatLength.
    exif.get(entry(0x201)?..)?.get(..entry(0x202)?)
}

/// CMYK as jpeg-decoder gives it (Adobe's inverted form already undone) to RGB, as the image
/// crate did when it decoded JPEG with jpeg-decoder.
fn cmyk(c: u8, m: u8, y: u8, k: u8) -> [u8; 3] {
    let f = |v: u8| f32::from(v) / 255.0;
    let k = f(k);
    let ch = |v: u8| {
        let v = f(v) * (1.0 - k) + k;
        ((1.0 - v) * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [ch(c), ch(m), ch(y)]
}

/// Scale down to (tw, th) unless already that size.
fn small(img: RgbaImage, tw: u32, th: u32) -> RgbaImage {
    if img.width() == tw && img.height() == th {
        img
    } else {
        image::imageops::thumbnail(&img, tw, th)
    }
}

fn finish(img: RgbaImage, orientation: Orientation, (w, h): (u32, u32)) -> Picture {
    let mut img = DynamicImage::ImageRgba8(img);
    img.apply_orientation(orientation);
    let turned = matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let full = if turned { (h, w) } else { (w, h) };
    let img = img.into_rgba8();
    Picture {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
        full: Some(full),
        source: Source::Decoded,
    }
}

/// The size of (w, h) scaled to fit in `max` x `max`, keeping its shape; never enlarged.
pub fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    if w <= max && h <= max {
        return (w.max(1), h.max(1));
    }
    let long = w.max(h) as u64;
    let s = |v: u32| ((v as u64 * max as u64 + long / 2) / long).max(1) as u32;
    (s(w), s(h))
}

/// Raw RGBA scaled to fit in `max` x `max`.
pub fn fit_rgba(w: u32, h: u32, rgba: Vec<u8>, max: u32) -> (u32, u32, Vec<u8>) {
    let (tw, th) = fit(w, h, max);
    if (tw, th) == (w, h) {
        return (w, h, rgba);
    }
    match RgbaImage::from_raw(w, h, rgba) {
        Some(img) => {
            let img = image::imageops::thumbnail(&img, tw, th);
            (tw, th, img.into_raw())
        }
        None => (0, 0, Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageEncoder, Rgb, RgbImage};

    fn at(path: &Path, max: u32) -> Result<Picture, Why> {
        decode(path, For::Preview(max), &|| false)
    }

    fn gradient(w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 90])
        })
    }

    #[test]
    fn fit_keeps_shape_and_never_enlarges() {
        assert_eq!(fit(4000, 3000, 840), (840, 630));
        assert_eq!(fit(3000, 4000, 840), (630, 840));
        assert_eq!(fit(100, 50, 840), (100, 50));
        assert_eq!(fit(10_000, 1, 100), (100, 1));
        assert_eq!(fit(0, 0, 100), (1, 1));
    }

    #[test]
    fn png_is_scaled_to_fit() {
        let dir = testkit::TempDir::new();
        let p = dir.join("wide.png");
        gradient(1200, 300).save(&p).unwrap();
        let pic = at(&p, 400).unwrap();
        assert_eq!((pic.width, pic.height), (400, 100));
        assert_eq!(pic.full, Some((1200, 300)));
        assert_eq!(pic.rgba.len(), 400 * 100 * 4);
    }

    /// A 64x48 baseline JPEG of a red-green gradient (made with Pillow, quality 85): our
    /// image features have no JPEG encoder, so the test carries one small file.
    fn jpeg_bytes() -> Vec<u8> {
        include_bytes!("testdata/grad64x48.jpg").to_vec()
    }

    #[test]
    fn jpeg_decodes_scaled() {
        let dir = testkit::TempDir::new();
        let p = dir.join("grad.jpg");
        std::fs::write(&p, jpeg_bytes()).unwrap();
        let pic = at(&p, 16).unwrap();
        assert_eq!(pic.full, Some((64, 48)));
        assert_eq!((pic.width, pic.height), (16, 12));
        // Left edge dark red, right edge bright: the gradient survived.
        let red = |x: u32| pic.rgba[(6 * 16 + x) as usize * 4];
        assert!(red(0) < red(15), "{} {}", red(0), red(15));
        let full = at(&p, 1000).unwrap();
        assert_eq!((full.width, full.height), (64, 48));
    }

    #[test]
    fn png_named_jpg_still_decodes() {
        let dir = testkit::TempDir::new();
        let p = dir.join("really-png.jpg");
        gradient(20, 10)
            .save_with_format(&p, ImageFormat::Png)
            .unwrap();
        let pic = at(&p, 100).unwrap();
        assert_eq!((pic.width, pic.height), (20, 10));
    }

    #[test]
    fn exif_rotation_is_applied() {
        // A 4x2 PNG with an eXIf chunk saying "rotate 90".
        let dir = testkit::TempDir::new();
        let p = dir.join("turned.png");
        let mut bytes = Vec::new();
        let mut enc = image::codecs::png::PngEncoder::new(&mut bytes);
        // Little-endian TIFF with one IFD entry: 0x0112 SHORT 1 = 6 (rotate 90 cw).
        let exif: Vec<u8> = vec![
            b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0,
            0,
        ];
        enc.set_exif_metadata(exif).unwrap();
        enc.write_image(
            gradient(4, 2).as_raw(),
            4,
            2,
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
        std::fs::write(&p, bytes).unwrap();
        let pic = at(&p, 100).unwrap();
        assert_eq!((pic.width, pic.height), (2, 4));
        assert_eq!(pic.full, Some((2, 4)));
    }

    #[test]
    fn garbage_and_huge_claims_fail_cleanly() {
        let dir = testkit::TempDir::new();
        let p = dir.join("junk.png");
        std::fs::write(&p, b"\x89PNG\r\n\x1a\nthis is not a png at all").unwrap();
        assert!(at(&p, 100).is_err());
        // A PNG header claiming 100000 x 100000 pixels.
        let p = dir.join("huge.png");
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend_from_slice(&100_000u32.to_be_bytes());
        b.extend_from_slice(&100_000u32.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        std::fs::write(&p, b).unwrap();
        assert!(matches!(at(&p, 100), Err(Why::TooLarge | Why::Format(_))));
        let p = dir.join("junk.jpg");
        std::fs::write(&p, b"\xff\xd8\xff\xe0 nope").unwrap();
        assert!(at(&p, 100).is_err());
    }

    /// A file of a few hundred bytes whose header asks for 4 GB: refused before anything of
    /// that size is asked of the system (`tests/alloc_budget.rs` counts it).
    #[test]
    fn a_header_that_asks_for_gigabytes_is_too_large() {
        let dir = testkit::TempDir::new();
        let p = dir.join("claims.png");
        std::fs::write(&p, png_claiming(MAX_SIDE, MAX_SIDE)).unwrap();
        assert!(matches!(at(&p, 100), Err(Why::TooLarge)));
        // A progressive JPEG keeps every coefficient, though it is decoded at an eighth.
        let p = dir.join("claims.jpg");
        std::fs::write(&p, jpeg_header(0xc2, 30_000, 30_000, 0x22)).unwrap();
        assert!(matches!(at(&p, 100), Err(Why::TooLarge)));
        // An ordinary one does not: this one only lacks its data.
        std::fs::write(&p, jpeg_header(0xc0, 30_000, 30_000, 0x22)).unwrap();
        assert!(matches!(at(&p, 100), Err(Why::Format(_))));
    }

    /// A PNG of a header and no more than the start of its data.
    fn png_claiming(w: u32, h: u32) -> Vec<u8> {
        let mut b = Vec::new();
        let mut enc = png::Encoder::new(&mut b, w, h);
        enc.set_color(png::ColorType::Rgba);
        let mut enc = enc.write_header().unwrap();
        enc.write_chunk(png::chunk::IDAT, &[0x78, 0x9c, 0, 0])
            .unwrap();
        drop(enc);
        b
    }

    /// A colour JPEG's header, up to its first scan: frame kind `sof`, the first component
    /// sampled as `luma` says and the two others once.
    fn jpeg_header(sof: u8, w: u16, h: u16, luma: u8) -> Vec<u8> {
        let ([h1, h0], [w1, w0]) = (h.to_be_bytes(), w.to_be_bytes());
        let mut b = vec![0xff, 0xd8, 0xff, 0xe0, 0, 16];
        b.extend(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        b.extend([0xff, sof, 0, 17, 8, h1, h0, w1, w0, 3]);
        b.extend([1, luma, 0, 2, 0x11, 0, 3, 0x11, 0]);
        b.extend([0xff, 0xda, 0, 12, 3, 1, 0, 2, 0, 3, 0, 0, 63, 0]);
        b
    }

    #[test]
    fn a_progressive_jpegs_colours_count_as_large_as_they_are() {
        let info = |sof, w, h, luma| {
            let mut r = std::io::Cursor::new(jpeg_header(sof, w, h, luma));
            let mut dec = jpeg_decoder::Decoder::new(&mut r);
            dec.read_info().unwrap();
            let info = dec.info().unwrap();
            drop(dec);
            kept(&mut r, &info)
        };
        // In blocks of 16 by 16 pixels, with one of 8 by 8 for each colour.
        assert_eq!(info(0xc2, 160, 161, 0x22), 2 * 160 * 176 * 3 / 2);
        assert_eq!(info(0xc2, 160, 161, 0x11), 2 * 160 * 168 * 3);
        assert_eq!(info(0xc0, 160, 161, 0x22), 0);
        // So a 100 MP photo shows, its colours at full size too, though not beside another.
        assert!(info(0xc2, 10_000, 10_000, 0x22) < MAX_ALLOC);
        assert!((MAX_ALLOC..MAX_ONE * 9 / 10).contains(&info(0xc2, 10_000, 10_000, 0x11)));
        // A header with something unexpected in it counts as the most it can be.
        let mut odd = jpeg_header(0xc2, 160, 160, 0x22);
        odd.splice(2..2, [0xff, 0xd0]);
        let mut r = std::io::Cursor::new(odd);
        assert_eq!(samples(&mut r, (160, 160), 3), None);
    }

    #[test]
    fn decodes_wait_for_the_memory_of_others_and_not_once_unwanted() {
        const ONE: For = For::Preview(100);
        let held = Room::take(MAX_ALLOC, ONE, &|| false).unwrap();
        let second = std::thread::spawn(|| Room::take(1, ONE, &|| false).is_ok());
        let unwanted = std::thread::spawn(|| Room::take(1, ONE, &|| true).err());
        std::thread::sleep(Duration::from_millis(20));
        assert!(!second.is_finished() && !unwanted.is_finished());
        drop(held);
        assert!(second.join().unwrap());
        assert!(matches!(unwanted.join().unwrap(), Some(Why::Stopped)));
        // More than all of it is had alone.
        let small = Room::take(1, ONE, &|| false).unwrap();
        let large = std::thread::spawn(|| Room::take(MAX_ALLOC + 1, ONE, &|| false).unwrap());
        std::thread::sleep(Duration::from_millis(20));
        assert!(!large.is_finished());
        drop(small);
        let large = large.join().unwrap();
        let third = std::thread::spawn(|| Room::take(1, ONE, &|| false).is_ok());
        std::thread::sleep(Duration::from_millis(20));
        assert!(!third.is_finished());
        drop(large);
        assert!(third.join().unwrap());
        // A row's small picture is not worth so much as the preview's.
        for (who, most) in [(ONE, MAX_ONE), (For::Row(100), MAX_ROW)] {
            let more = Room::take(most + 1, who, &|| false);
            assert!(matches!(more, Err(Why::TooLarge)));
        }
        // The rows leave room for a preview, however many there are, and go after one that waits.
        let row = Room::take(MAX_ROW, For::Row(100), &|| false).unwrap();
        let next = std::thread::spawn(|| Room::take(1, For::Row(100), &|| false).is_ok());
        let shown = Room::take(MAX_ALLOC - MAX_ROW, ONE, &|| false).unwrap();
        let waits = std::thread::spawn(|| Room::take(MAX_ALLOC, ONE, &|| false).unwrap());
        std::thread::sleep(Duration::from_millis(20));
        assert!(!next.is_finished() && !waits.is_finished());
        drop(row);
        std::thread::sleep(Duration::from_millis(20));
        assert!(!next.is_finished(), "a preview waits");
        drop(shown);
        drop(waits.join().unwrap());
        assert!(next.join().unwrap());
    }

    /// A lossless JPEG of `parts` components, eight bits each, of what `pixel` gives at each
    /// place, which nothing here can write otherwise. Each value is what it is more than the one
    /// at its left (the first of a line, than the one above): how many bits that takes, in four
    /// bits, and those bits.
    fn lossless(w: u16, h: u16, parts: u8, pixel: impl Fn(u16, u16) -> [u8; 3]) -> Vec<u8> {
        let ([h1, h0], [w1, w0]) = (h.to_be_bytes(), w.to_be_bytes());
        let mut b = vec![0xff, 0xd8];
        b.extend([0xff, 0xc4, 0, 28, 0, 0, 0, 0, 9]);
        b.extend([0; 12]);
        b.extend(0..9);
        b.extend([0xff, 0xc3, 0, 8 + 3 * parts, 8, h1, h0, w1, w0, parts]);
        b.extend((1..=parts).flat_map(|c| [c, 0x11, 0]));
        b.extend([0xff, 0xda, 0, 6 + 2 * parts, parts]);
        b.extend((1..=parts).flat_map(|c| [c, 0]));
        b.extend([1, 0, 0]);
        let (mut bits, mut held) = (0u32, 0);
        let mut put = |value: u32, n: u32| {
            for i in (0..n).rev() {
                bits = bits << 1 | value >> i & 1;
                held += 1;
                if held == 8 {
                    b.push(bits as u8);
                    b.extend((bits as u8 == 0xff).then_some(0));
                    (bits, held) = (0, 0);
                }
            }
        };
        for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
            for c in 0..usize::from(parts) {
                let before = match (x, y) {
                    (0, 0) => 128,
                    (0, _) => pixel(x, y - 1)[c],
                    _ => pixel(x - 1, y)[c],
                };
                let more = i32::from(pixel(x, y)[c]) - i32::from(before);
                let n = 32 - more.unsigned_abs().leading_zeros();
                put(n, 4);
                // One less than nothing is all zeros, and so on.
                put((more + if more < 0 { (1 << n) - 1 } else { 0 }) as u32, n);
            }
        }
        put(0x7f, 7);
        b.extend([0xff, 0xd9]);
        b
    }

    #[test]
    fn a_lossless_jpeg_is_scaled_down_whole() {
        let dir = testkit::TempDir::new();
        let p = dir.join("lossless.jpg");
        let pixel = |x: u16, y: u16| [(x / 2) as u8, (y / 2) as u8, 90];
        for parts in [1, 3] {
            std::fs::write(&p, lossless(400, 320, parts, pixel)).unwrap();
            for (max, size) in [(1000, (400, 320)), (100, (100, 80)), (50, (50, 40))] {
                let pic = at(&p, max).unwrap();
                assert_eq!((pic.width, pic.height), size);
                assert_eq!(pic.full, Some((400, 320)));
                let step = 400 / pic.width as usize;
                for (i, got) in pic.rgba.as_chunks::<4>().0.iter().enumerate() {
                    let (x, y) = (i % size.0 as usize, i / size.0 as usize);
                    let at = |n: usize| ((n * step + step / 2) / 2) as u8;
                    let want = match parts {
                        1 => [at(x); 3],
                        _ => [at(x), at(y), 90],
                    };
                    let off = want.iter().zip(got).map(|(a, b)| a.abs_diff(*b)).max();
                    assert!(off <= Some(1), "{parts}, {max}, at {x}, {y}: {got:?}");
                }
            }
        }
    }

    /// EXIF data of a photo turned as `turned` says, with the small picture `small`.
    fn exif(little: bool, turned: u16, small: &[u8]) -> Vec<u8> {
        let mut b = if little { b"II*\0" } else { b"MM\0*" }.to_vec();
        let mut put = |numbers: &[(u32, usize)]| {
            for (n, bytes) in numbers {
                let (le, be) = (n.to_le_bytes(), n.to_be_bytes());
                b.extend(if little {
                    &le[..*bytes]
                } else {
                    &be[4 - bytes..]
                });
            }
        };
        put(&[(8, 4), (1, 2)]);
        put(&[(0x112, 2), (3, 2), (1, 4), (turned.into(), 2), (0, 2)]);
        // The second directory, right after, and the picture after that.
        put(&[(26, 4), (3, 2)]);
        put(&[(0x103, 2), (3, 2), (1, 4), (6, 2), (0, 2)]);
        put(&[(0x201, 2), (4, 2), (1, 4), (26 + 2 + 36 + 4, 4)]);
        put(&[(0x202, 2), (4, 2), (1, 4), (small.len() as u32, 4), (0, 4)]);
        b.extend(small);
        b
    }

    /// `photo` with that in it.
    fn with_exif(photo: &[u8], exif: &[u8]) -> Vec<u8> {
        let mut b = vec![0xff, 0xd8, 0xff, 0xe1];
        b.extend((exif.len() as u16 + 8).to_be_bytes());
        b.extend(b"Exif\0\0");
        b.extend(exif);
        b.extend(&photo[2..]);
        b
    }

    /// A row shows the small picture a camera wrote into its photo, turned as the photo is, where
    /// it is large enough and all of it is the photo.
    #[test]
    fn a_row_takes_the_small_picture_in_a_photo() {
        let dir = testkit::TempDir::new();
        let p = dir.join("photo.jpg");
        // The photo is light, and the picture in it dark, more so in its left half.
        let photo = |w, h| lossless(w, h, 1, |_, _| [200; 3]);
        let small = |w, h| lossless(w, h, 1, |x, _| [if x < w / 2 { 20 } else { 60 }; 3]);
        let shown = |photo: &[u8], exif: &[u8], who| {
            std::fs::write(&p, with_exif(photo, exif)).unwrap();
            let pic = decode(&p, who, &|| false).unwrap();
            let last = pic.rgba.len() - 4;
            ((pic.width, pic.height), pic.rgba[0], pic.rgba[last])
        };
        let row = For::Row(120);
        for little in [true, false] {
            let exif = |turned, w, h| exif(little, turned, &small(w, h));
            let four_by_three = photo(640, 480);
            let of = |exif: &[u8], who| shown(&four_by_three, exif, who);
            assert_eq!(of(&exif(1, 160, 120), row), ((160, 120), 20, 60));
            // Turned right, its left is at the top; turned round, at the right.
            assert_eq!(of(&exif(6, 160, 120), row), ((120, 160), 20, 60));
            assert_eq!(of(&exif(3, 160, 120), row), ((160, 120), 60, 20));
            // A larger one is scaled down.
            assert_eq!(of(&exif(1, 320, 240), row), ((160, 120), 20, 60));
            // Too small, or not of the same shape: it has bars, or the photo was cropped.
            assert_eq!(of(&exif(1, 160, 120), For::Row(180)).1, 200);
            assert_eq!(of(&exif(1, 180, 120), row).1, 200);
            assert_eq!(shown(&photo(600, 400), &exif(1, 160, 120), row).1, 200);
            assert_eq!(shown(&photo(480, 640), &exif(1, 160, 120), row).1, 200);
            // The preview shows the photo.
            let whole = shown(&four_by_three, &exif(1, 160, 120), For::Preview(160));
            assert_eq!(whole, ((160, 120), 200, 200));
        }
        // Whatever is wrong with it, the photo shows.
        let whole = exif(true, 1, &small(160, 120));
        assert!(second_picture(&whole).is_some());
        for cut in 0..80 {
            assert!(second_picture(&whole[..cut]).is_none(), "{cut}");
            let mut odd = whole.clone();
            odd[cut] ^= 0xff;
            let _ = second_picture(&odd);
        }
        let mut broken = whole.clone();
        broken[80..].fill(0);
        assert_eq!(shown(&photo(640, 480), &broken, row).1, 200);
    }

    /// Timings on real files: `PICTURES_BENCH="a.jpg b.png" cargo test -p dizzy-ui --release
    /// --lib time_decode -- --ignored --nocapture`. For a row, then for panes of two sizes.
    #[test]
    #[ignore]
    fn time_decode() {
        let files = std::env::var("PICTURES_BENCH").unwrap_or_default();
        for f in files.split_whitespace() {
            for who in [For::Row(120), For::Preview(420), For::Preview(840)] {
                let mut t = Vec::new();
                for _ in 0..7 {
                    let s = std::time::Instant::now();
                    let p = decode(Path::new(f), who, &|| false).unwrap();
                    t.push(s.elapsed().as_secs_f64() * 1e3);
                    assert!(p.width.max(p.height) <= who.long(p.full.unwrap()));
                }
                t.sort_by(f64::total_cmp);
                println!("{f} -> {who:?}: median {:.1} ms", t[3]);
            }
            if std::env::var_os("PICTURES_BENCH_SPLIT").is_some() {
                let s = std::time::Instant::now();
                let big = at(Path::new(f), MAX_SIDE).unwrap();
                println!("  full decode {:.1} ms", s.elapsed().as_secs_f64() * 1e3);
                let img = RgbaImage::from_raw(big.width, big.height, big.rgba).unwrap();
                let s = std::time::Instant::now();
                let (tw, th) = fit(img.width(), img.height(), 840);
                let _ = image::imageops::thumbnail(&img, tw, th);
                println!(
                    "  thumbnail to 840 {:.1} ms",
                    s.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }

    #[test]
    fn cmyk_corners() {
        assert_eq!(cmyk(0, 0, 0, 0), [255, 255, 255]);
        assert_eq!(cmyk(0, 0, 0, 255), [0, 0, 0]);
        assert_eq!(cmyk(255, 0, 0, 0), [0, 255, 255]);
    }
}
