//! A PDF's bytes without its images.
//!
//! A scan is nearly all images, which hold no text to read here. The file is read in order, and
//! where the dictionary before a stream says that it is an image and how long, the reading goes
//! on after it. The image's bytes stay zero, and as nothing looks at them, that part of the
//! buffer never takes any memory.

use std::fs::File;
use std::io;

use memchr::memmem;

use crate::file::{read_at, Pieces};

/// How far before its stream a dictionary is looked for.
const DICT: usize = 4 << 10;

/// The bytes of `file`, which is `len` long, read `step` at a time. After an image, less is read
/// at first: another may follow, and a scan is a row of them with little in between. An image is
/// passed over when more of it is left than that.
pub fn read_without(file: &File, len: usize, step: usize, piece: Pieces) -> io::Result<Vec<u8>> {
    let little = step / 4;
    let mut bytes = vec![0; len];
    let stream = memmem::Finder::new(b"stream");
    // Read up to here, and searched up to here.
    let (mut read, mut seen) = (0, 0);
    while read < len {
        let end = len.min(read + step);
        let n = read_at(file, &mut bytes[read..end], read as u64)?;
        if n < end - read {
            // Shorter than it was.
            bytes.truncate(read + n);
            return Ok(bytes);
        }
        read = end;
        if read == len {
            break;
        }
        piece();
        while let Some(i) = stream.find(&bytes[seen..read]) {
            let at = seen + i;
            // The line's end after the word may not have been read yet.
            if at + 8 > read {
                break;
            }
            seen = at + 6;
            let Some(image) = image(&bytes[..read], at) else {
                continue;
            };
            let after = image.end;
            if after <= read + little || after >= len {
                continue;
            }
            let end = len.min(after + little);
            let n = read_at(file, &mut bytes[after..end], after as u64)?;
            if n < end - after || !ends(&bytes[after..end]) {
                // Not as long as it said: read it after all.
                bytes[after..end].fill(0);
                continue;
            }
            (read, seen) = (end, after);
            piece();
        }
        // The word may be cut in two.
        seen = seen.max(read.saturating_sub(8));
    }
    Ok(bytes)
}

/// Where the data is of the stream whose keyword is at `at`, if it is an image.
fn image(bytes: &[u8], at: usize) -> Option<std::ops::Range<usize>> {
    let before = &bytes[at.saturating_sub(DICT)..at];
    let dict = &before[memmem::rfind(before, b"obj")? + 3..];
    let dict = dict.trim_ascii().strip_prefix(b"<<")?.strip_suffix(b">>")?;
    let start = at + 6;
    let start = match bytes.get(start..)? {
        [b'\r', b'\n', ..] => start + 2,
        [b'\n', ..] => start + 1,
        _ => return None,
    };
    let is_image = value(dict, b"/Subtype")?.strip_prefix(b"/Image")?;
    if is_image.first().is_some_and(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let length = value(dict, b"/Length")?;
    let digits = length.iter().take_while(|b| b.is_ascii_digit()).count();
    let (digits, rest) = length.split_at(digits);
    // `12 0 R` is where the length is, not the length.
    let next = rest.trim_ascii_start().first();
    if !matches!(next, None | Some(b'/' | b'>' | b'%')) {
        return None;
    }
    let length: usize = std::str::from_utf8(digits).ok()?.parse().ok()?;
    Some(start..start.checked_add(length)?)
}

/// What comes after `key` in a dictionary, but not in one inside it.
fn value<'d>(dict: &'d [u8], key: &[u8]) -> Option<&'d [u8]> {
    memmem::find_iter(dict, key).find_map(|i| {
        let after = &dict[i + key.len()..];
        // `/Length1` is another key.
        let whole = after
            .first()
            .is_some_and(|b| b"/ \t\r\n0123456789".contains(b));
        let whole = whole && !(key == b"/Length" && after[0].is_ascii_digit());
        let count = |of: &[u8]| memmem::find_iter(&dict[..i], of).count();
        (whole && count(b"<<") == count(b">>")).then(|| after.trim_ascii_start())
    })
}

/// Whether a stream's data ends before `bytes`.
fn ends(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(16)]
        .trim_ascii_start()
        .starts_with(b"endstream")
}

#[cfg(test)]
mod tests {
    use super::*;
    use testkit::Rng;

    /// A stream, and where its data is if it is an image that says so.
    fn stream(rng: &mut Rng) -> (Vec<u8>, Option<std::ops::Range<usize>>) {
        let n = *rng.pick(&[0, 10, 90, 250, 1000, 5000]) + rng.below(9) as usize;
        // As in an image, any byte, and now and then what a stream's end looks like.
        let mut data: Vec<u8> = (0..n).map(|_| 1 + rng.below(255) as u8).collect();
        if n > 100 && rng.below(4) == 0 {
            data[40..56].copy_from_slice(b"\nendstream\nendob");
        }
        let (dict, told) = match rng.below(12) {
            0 => (format!("/Subtype/Image/Length {}", n + 7), false),
            1 => ("/Subtype/Image/Length 9 0 R".to_string(), false),
            2 => (format!("/Length {n}/Resources<</Subtype/Image>>"), false),
            3 => (format!("/Length {n}/Subtype/Form/ProcSet[/Image]"), false),
            4 => (format!("/Subtype/Images/Length {n}"), false),
            5 => (format!("/Subtype/Image/Length1 {n}"), false),
            6 => (format!("/Length {n}"), false),
            7 => (
                format!("/DecodeParms<</Length 5>>/Length {n}/Subtype /Image"),
                true,
            ),
            8 => (format!(" /Subtype /Image\n/Length {n}\n"), true),
            _ => (
                format!("/Type/XObject/Subtype/Image/Length {n}/Width 9"),
                true,
            ),
        };
        let line = rng.pick(&["\n", "\r\n"]);
        let mut all = format!("7 0 obj\n<<{dict}>>{line}stream{line}").into_bytes();
        let start = all.len();
        all.extend(&data);
        let image = told.then_some(start..all.len());
        all.extend(
            rng.pick(&["\nendstream\nendobj\n", "endstream endobj\r\n"])
                .bytes(),
        );
        (all, image)
    }

    /// Only images are left out, and all those that are worth it.
    #[test]
    fn what_is_left_out_is_images() {
        let dir = testkit::TempDir::new();
        let path = dir.join("a.pdf");
        let mut rng = Rng(3);
        let (mut left_out, mut images) = (0, 0);
        for _ in 0..testkit::scaled(1500) {
            let (mut whole, mut without) = (b"%PDF-1.4\n".to_vec(), b"%PDF-1.4\n".to_vec());
            for _ in 0..1 + rng.below(6) {
                let (bytes, image) = stream(&mut rng);
                let at = whole.len();
                whole.extend(&bytes);
                without.extend(&bytes);
                if let Some(image) = image {
                    images += image.len();
                    without[at + image.start..at + image.end].fill(0);
                }
            }
            whole.extend(b"xref and trailer");
            without.extend(b"xref and trailer");
            std::fs::write(&path, &whole).unwrap();
            let file = File::open(&path).unwrap();
            let step = 30 + rng.below(400) as usize;
            let read = read_without(&file, whole.len(), step, &|| ()).unwrap();
            assert_eq!(read.len(), whole.len());
            for (i, b) in read.iter().enumerate() {
                assert!(*b == whole[i] || *b == without[i], "byte {i}, step {step}");
                left_out += (*b != whole[i]) as usize;
            }
        }
        assert!(left_out > images / 2, "{left_out} of {images}");
    }

    #[test]
    fn a_file_shorter_than_it_was_ends_where_it_does() {
        let dir = testkit::TempDir::new();
        let path = dir.join("a.pdf");
        std::fs::write(&path, [1; 250]).unwrap();
        let file = File::open(&path).unwrap();
        assert_eq!(read_without(&file, 1000, 100, &|| ()).unwrap(), [1; 250]);
        assert_eq!(read_without(&file, 0, 100, &|| ()).unwrap(), []);
    }
}
