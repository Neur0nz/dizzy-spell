//! The data of a PDF's streams, decompressed.
//!
//! Nearly all are deflate and nothing more. hayro-syntax sets up a decompressor for each, 50 KB
//! of tables, and grows a new buffer for what comes out, while a page's content is a few KB.
//! Here one decompressor and a few buffers serve one stream after the other, in this document
//! and the next ones. Any other stream, and any damaged one, is left to hayro-syntax.

use std::borrow::Cow;
use std::cell::RefCell;

use flate2::{Decompress, FlushDecompress, Status};
use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::{Array, Name, Stream};

/// The largest buffer kept for the next stream. Most pages need less than 100 KB.
const KEEP: usize = 1 << 20;
/// How many are kept: a page, a form on it, one on that, and a font's map. Forms may nest
/// deeper, but that is rare.
const KEEP_BUFFERS: usize = 4;

thread_local! {
    static INFLATE: RefCell<Decompress> = RefCell::new(Decompress::new(false));
    static BUFFERS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
}

/// Lends `f` an empty buffer.
pub(super) fn with_buffer<R>(f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
    let mut buffer = BUFFERS.with_borrow_mut(|b| b.pop()).unwrap_or_default();
    let r = f(&mut buffer);
    if buffer.capacity() <= KEEP {
        buffer.clear();
        BUFFERS.with_borrow_mut(|b| {
            if b.len() < KEEP_BUFFERS {
                b.push(buffer);
            }
        });
    }
    r
}

/// The stream's data, in `buffer` when it had to be decompressed. `None` when it cannot be.
pub(super) fn data<'b>(stream: &Stream<'b>, buffer: &'b mut Vec<u8>) -> Option<Cow<'b, [u8]>> {
    if inflate(stream, buffer) {
        return Some(Cow::Borrowed(buffer));
    }
    stream.decoded_data().ok()
}

/// Adds the stream's data to `out`, if it can be decompressed.
pub(super) fn append(stream: &Stream<'_>, out: &mut Vec<u8>) -> bool {
    if inflate(stream, out) {
        return true;
    }
    match stream.decoded_data() {
        Ok(data) => out.extend_from_slice(&data),
        Err(_) => return false,
    }
    true
}

/// Adds the data of a stream that is deflate, or deflate written in ASCII, to `out`. `false`,
/// with `out` as it was, for any other stream and for one that does not end as it should.
fn inflate(stream: &Stream<'_>, out: &mut Vec<u8>) -> bool {
    let dict = stream.dict();
    // Data in another file, or changed before it was compressed.
    if [F, DP, DECODE_PARMS].iter().any(|k| dict.contains_key(k)) {
        return false;
    }
    let is_flate = |n: &[u8]| matches!(n, FLATE_DECODE | FLATE_DECODE_ABBREVIATION);
    if let Some(filter) = dict.get::<Name<'_>>(FILTER) {
        return is_flate(&filter) && inflate_data(&stream.raw_data(), out);
    }
    let Some(filters) = dict.get::<Array<'_>>(FILTER) else {
        return false;
    };
    let mut filters = filters.iter::<Name<'_>>();
    match [filters.next(), filters.next(), filters.next()] {
        [Some(only), None, None] => is_flate(&only) && inflate_data(&stream.raw_data(), out),
        // As ReportLab writes them.
        [Some(first), Some(second), None] if *first == *ASCII85_DECODE && is_flate(&second) => {
            with_buffer(|binary| {
                from_ascii85(&stream.raw_data(), binary) && inflate_data(binary, out)
            })
        }
        _ => false,
    }
}

fn inflate_data(data: &[u8], out: &mut Vec<u8>) -> bool {
    let [method, flags, body @ ..] = data else {
        return false;
    };
    // The header zlib asks for. The checksum after the data is not looked at: hayro takes the
    // data whether it is right or not, and it was a fortieth of the time.
    let header = u16::from_be_bytes([*method, *flags]);
    if method & 0x0F != 8 || method >> 4 > 7 || flags & 0x20 != 0 || !header.is_multiple_of(31) {
        return false;
    }
    let start = out.len();
    let whole = INFLATE.with_borrow_mut(|inflate| {
        inflate.reset(false);
        // Content is usually a third to a tenth of its size compressed. More than this only as
        // it fills: a helper has little memory, and the stream may be damaged.
        out.reserve(body.len().saturating_mul(4).clamp(4096, KEEP));
        loop {
            let read = inflate.total_in() as usize;
            match inflate.decompress_vec(&body[read..], out, FlushDecompress::Finish) {
                Ok(Status::StreamEnd) => return true,
                Ok(_) if out.len() == out.capacity() => out.reserve(out.len() - start),
                _ => return false,
            }
        }
    });
    if !whole {
        out.truncate(start);
    }
    whole
}

/// Five characters from `!` to `u` for every four bytes, up to a `~`. `false` when there is
/// anything else but white space.
fn from_ascii85(text: &[u8], out: &mut Vec<u8>) -> bool {
    out.reserve(text.len() / 5 * 4 + 4);
    let mut at = 0;
    loop {
        // A line of whole groups.
        while let Some(group) = text[at..].first_chunk::<5>() {
            if !group.iter().all(|b| matches!(b, b'!'..=b'u')) {
                break;
            }
            let Some(value) = value85(group) else {
                return false;
            };
            out.extend_from_slice(&value.to_be_bytes());
            at += 5;
        }
        // One group with a line's end in it, or shorter: the last.
        let (mut group, mut n) = ([b'u'; 5], 0);
        while n < 5 {
            let b = text.get(at).copied().unwrap_or(b'~');
            at += 1;
            match b {
                b'!'..=b'u' => {
                    group[n] = b;
                    n += 1;
                }
                b'\0' | b'\t' | b'\n' | b'\x0C' | b'\r' | b' ' => {}
                b'z' if n == 0 => out.extend_from_slice(&[0; 4]),
                b'~' if n != 1 => {
                    let bytes = value85(&group).map(u32::to_be_bytes);
                    out.extend_from_slice(&bytes.unwrap_or_default()[..n.saturating_sub(1)]);
                    return n == 0 || bytes.is_some();
                }
                _ => return false,
            }
        }
        let Some(value) = value85(&group) else {
            return false;
        };
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// `None` for a group past the largest, `s8W-!`.
fn value85(group: &[u8; 5]) -> Option<u32> {
    let value = group.iter().fold(0u64, |v, b| v * 85 + (b - b'!') as u64);
    value.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hayro_syntax::object::FromBytes;
    use std::io::Write;
    use testkit::Rng;

    fn to_ascii85(data: &[u8], rng: &mut Rng) -> Vec<u8> {
        let mut out = Vec::new();
        for four in data.chunks(4) {
            let mut bytes = [0; 4];
            bytes[..four.len()].copy_from_slice(four);
            let value = u32::from_be_bytes(bytes);
            if value == 0 && four.len() == 4 {
                out.push(b'z');
                continue;
            }
            let digits = [85 * 85 * 85 * 85, 85 * 85 * 85, 85 * 85, 85, 1];
            for d in &digits[..four.len() + 1] {
                out.push(b'!' + (value / d % 85) as u8);
                if rng.below(20) == 0 {
                    out.push(b'\n');
                }
            }
        }
        out.extend(b"~>");
        out
    }

    /// Data over four times its compressed size takes more room than is made for it at first.
    #[test]
    fn data_that_packs_well_comes_out_whole() {
        let plain = b"0 0 m 9 0 l S\n".repeat(200_000);
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
        z.write_all(&plain).unwrap();
        let data = z.finish().unwrap();
        assert!(data.len() * 16 < plain.len(), "{} bytes", data.len());
        let mut out = b"before ".to_vec();
        assert!(inflate_data(&data, &mut out));
        assert!(out.strip_prefix(b"before ") == Some(&plain[..]));
        out.truncate(7);
        assert!(!inflate_data(&data[..data.len() / 2], &mut out));
        assert_eq!(out, b"before ");
    }

    /// Streams of every filter this reads itself, whole and damaged, give what hayro gives.
    #[test]
    fn data_is_what_hayro_gives() {
        let mut rng = Rng(11);
        let mut here = 0;
        for _ in 0..testkit::scaled(3000) {
            let n = rng.below(3000) as usize;
            let plain: Vec<u8> = match rng.below(3) {
                0 => (0..n).map(|_| rng.next() as u8).collect(),
                1 => (0..n).map(|_| *rng.pick(b"\0\0\0\0a")).collect(),
                _ => b"BT /F1 12 Tf (text) Tj ET\n".repeat(n / 27),
            };
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
            z.write_all(&plain).unwrap();
            let mut data = z.finish().unwrap();
            let filter = *rng.pick(&[
                "/FlateDecode",
                "[/Fl]",
                "[/ASCII85Decode/FlateDecode]",
                "/FlateDecode/DecodeParms<</Predictor 1>>",
                "/ASCIIHexDecode",
            ]);
            if filter.contains("ASCII85") {
                data = to_ascii85(&data, &mut rng);
            }
            if rng.below(3) == 0 {
                let at = rng.below(data.len() as u64) as usize;
                match rng.below(3) {
                    0 => data[at] = rng.next() as u8,
                    1 => data.truncate(at),
                    _ => data[at] ^= 1,
                }
            }
            let mut object = format!("<</Filter{filter}/Length {}>>\nstream\n", data.len());
            // The characters of a stream's end would end it early.
            if data.windows(9).any(|w| w == b"endstream") {
                object.clear();
            }
            let mut object = object.into_bytes();
            object.extend(&data);
            object.extend(b"\nendstream");
            let Some(stream) = Stream::from_bytes(&object) else {
                continue;
            };
            let want = stream.decoded_data().ok();
            let mut buffer = b"before".to_vec();
            let took = inflate(&stream, &mut buffer);
            assert!(buffer.starts_with(b"before"));
            if took {
                here += 1;
                assert_eq!(Some(&buffer[6..]), want.as_deref(), "{filter}");
            } else {
                assert_eq!(buffer.len(), 6);
            }
            buffer.clear();
            assert_eq!(super::data(&stream, &mut buffer), want);
        }
        assert!(here > testkit::scaled(3000) / 3, "{here} read here");
    }
}
