//! What search inside files (crates/content) and the preview pane read alike, so that the text
//! a search finds is the text the pane shows.
//!
//! A text file's encoding: UTF-16 is known by its byte-order mark (Notepad's old default), or
//! without one by zero bytes in every other position; a zero byte anywhere else in the first
//! 8 KiB marks the file as binary, ripgrep's rule. Any other file is UTF-8, or when it is not,
//! in the system's legacy code page, as Notepad reads it: Windows-1255 on Hebrew Windows,
//! Windows-1252 where the code page is unknown.
//!
//! Of Office files, `office`: the parts that both readers need, each in its own way.

use std::borrow::Cow;

use encoding_rs::{CoderResult, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252};

pub use encoding_rs::Encoding;

pub mod office;

/// How much of a file the binary and UTF-16 checks look at.
pub const HEAD: usize = 8192;

/// A file that holds no text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binary;

/// An encoding known by a file's start, and the length of the mark that says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known {
    pub encoding: &'static Encoding,
    pub mark: usize,
}

/// The encoding of a file that starts with `head` (its first `HEAD` bytes, or all of it), if
/// that is enough to tell. `None`: UTF-8 or the legacy code page, which `Utf8Check` tells apart.
pub fn known(head: &[u8]) -> Result<Option<Known>, Binary> {
    let known = |encoding, mark| Ok(Some(Known { encoding, mark }));
    if head.starts_with(b"\xEF\xBB\xBF") {
        return known(UTF_8, 3);
    }
    if head.starts_with(b"\xFF\xFE") {
        return known(UTF_16LE, 2);
    }
    if head.starts_with(b"\xFE\xFF") {
        return known(UTF_16BE, 2);
    }
    let head = &head[..head.len().min(HEAD)];
    if memchr::memchr(0, head).is_none() {
        return Ok(None);
    }
    utf16_without_bom(head).map_or(Err(Binary), |encoding| known(encoding, 0))
}

/// Tells UTF-8 from a legacy code page, a file read in pieces. Text with bytes that are not
/// UTF-8 is still UTF-8 where more characters beyond ASCII are than are not: a log cut in the
/// middle of one, or with some damage. Text in a legacy code page almost never looks like that.
#[derive(Debug, Default)]
pub struct Utf8Check {
    /// The start of a character that the last piece ended in.
    cut: Vec<u8>,
    /// Characters beyond ASCII, and bytes that are none.
    good: u64,
    bad: u64,
}

impl Utf8Check {
    /// This many bad bytes and fewer good characters settle it: the rest is not looked at.
    const SETTLED: u64 = 4096;

    /// The next piece, known to be UTF-8 already.
    pub fn feed_valid(&mut self, piece: &str) {
        self.good += piece.bytes().filter(|&b| b >= 0xC0).count() as u64;
    }

    pub fn feed(&mut self, mut piece: &[u8]) {
        if self.bad >= Self::SETTLED && self.bad >= self.good {
            return;
        }
        while let ([next, rest @ ..], false) = (piece, self.cut.is_empty()) {
            self.cut.push(*next);
            match std::str::from_utf8(&self.cut) {
                Ok(_) => {
                    self.good += 1;
                    self.cut.clear();
                    piece = rest;
                }
                Err(e) if e.error_len().is_none() => piece = rest,
                Err(_) => {
                    // The byte that broke it may start the next one.
                    self.bad += 1;
                    self.cut.clear();
                }
            }
        }
        loop {
            let (valid, error) = match std::str::from_utf8(piece) {
                Ok(_) => (piece.len(), None),
                Err(e) => (e.valid_up_to(), Some(e.error_len())),
            };
            let (text, rest) = piece.split_at(valid);
            self.good += text.iter().filter(|&&b| b >= 0xC0).count() as u64;
            match error {
                None => return,
                Some(None) => {
                    self.cut.extend(rest);
                    return;
                }
                Some(Some(n)) => {
                    self.bad += 1;
                    piece = &rest[n..];
                }
            }
        }
    }

    /// The encoding of what was read. A character cut off at the very end is no sign against
    /// UTF-8.
    pub fn encoding(&self, legacy: &'static Encoding) -> &'static Encoding {
        if self.bad == 0 || self.good > self.bad {
            UTF_8
        } else {
            legacy
        }
    }
}

/// A file's text, whole or its start.
pub struct Decoded<'a> {
    pub text: Cow<'a, str>,
    /// Decoding stopped with input left: `text` is the start of the file's text.
    pub more: bool,
}

/// The text of a file in the given legacy encoding when it is not UTF-8 or UTF-16: all of it,
/// or a start of at least `want` bytes. Valid UTF-8 is borrowed whole; any other text is
/// converted only that far, so a big file in a legacy code page (3 bytes of UTF-8 per byte at
/// worst, and encoding_rs reserves that much to convert it whole) costs `want` bytes, not
/// three times the file.
pub fn decode<'a>(
    bytes: &'a [u8],
    legacy: &'static Encoding,
    want: usize,
) -> Result<Decoded<'a>, Binary> {
    if let Some(k) = known(bytes)? {
        let rest = &bytes[k.mark..];
        return Ok(match std::str::from_utf8(rest) {
            Ok(s) if k.encoding == UTF_8 => whole(s),
            _ => start(k.encoding, rest, want),
        });
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Ok(whole(s));
    }
    let mut check = Utf8Check::default();
    check.feed(bytes);
    Ok(start(check.encoding(legacy), bytes, want))
}

fn whole(s: &str) -> Decoded<'_> {
    Decoded {
        text: Cow::Borrowed(s),
        more: false,
    }
}

/// `bytes` decoded from `enc` (malformed input replaced, as the whole-file decode does) until
/// at least `want` bytes of text are out or the input ends. The result is a prefix of the
/// whole file's decode, held in at most `want` bytes and one character's room.
fn start(enc: &'static Encoding, bytes: &[u8], want: usize) -> Decoded<'static> {
    let mut d = enc.new_decoder_without_bom_handling();
    let mut s = String::new();
    let mut read = 0;
    loop {
        // Room for what is missing, or for the rest of the input when that needs less.
        // encoding_rs needs 4 bytes of room to make progress, and may stop short of the end
        // of the room it has: then the loop asks again.
        let rest = d
            .max_utf8_buffer_length(bytes.len() - read)
            .unwrap_or(usize::MAX);
        s.reserve_exact(want.saturating_sub(s.len()).min(rest).max(4));
        let (r, n, _) = d.decode_to_string(&bytes[read..], &mut s, true);
        read += n;
        match r {
            CoderResult::InputEmpty => {
                return Decoded {
                    text: Cow::Owned(s),
                    more: false,
                }
            }
            CoderResult::OutputFull if s.len() >= want => {
                return Decoded {
                    text: Cow::Owned(s),
                    more: true,
                }
            }
            CoderResult::OutputFull => {}
        }
    }
}

/// UTF-16 without a byte-order mark: zeros in at least a third of the odd (little-endian) or
/// even (big-endian) positions of the head and none in the others, which is what mostly
/// Latin text looks like in UTF-16. A head of an odd length is a whole file, and not UTF-16.
fn utf16_without_bom(head: &[u8]) -> Option<&'static Encoding> {
    let pairs = head.len() / 2;
    if pairs < 2 || !head.len().is_multiple_of(2) {
        return None;
    }
    let (mut even, mut odd) = (0, 0);
    for p in head.as_chunks::<2>().0 {
        even += (p[0] == 0) as usize;
        odd += (p[1] == 0) as usize;
    }
    if even == 0 && odd * 3 >= pairs {
        Some(UTF_16LE)
    } else if odd == 0 && even * 3 >= pairs {
        Some(UTF_16BE)
    } else {
        None
    }
}

/// The system's legacy ("ANSI") code page.
pub fn legacy() -> &'static Encoding {
    ansi_code_page().and_then(code_page).unwrap_or(WINDOWS_1252)
}

fn code_page(cp: u32) -> Option<&'static Encoding> {
    let label = match cp {
        874 => "windows-874",
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        1250..=1258 => return Encoding::for_label(format!("windows-{cp}").as_bytes()),
        _ => return None,
    };
    Encoding::for_label(label.as_bytes())
}

#[cfg(windows)]
fn ansi_code_page() -> Option<u32> {
    // SAFETY: GetACP takes no arguments and only reads process state.
    Some(unsafe { windows_sys::Win32::Globalization::GetACP() })
}

#[cfg(not(windows))]
fn ansi_code_page() -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::WINDOWS_1255;

    fn read(bytes: &[u8]) -> Result<String, Binary> {
        let d = decode(bytes, WINDOWS_1255, 1 << 20)?;
        assert!(!d.more);
        Ok(d.text.into_owned())
    }

    fn utf16(s: &str, le: bool) -> Vec<u8> {
        s.encode_utf16()
            .flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() })
            .collect()
    }

    #[test]
    fn utf8_with_and_without_bom() {
        assert_eq!(read("שלום world".as_bytes()).unwrap(), "שלום world");
        assert_eq!(read(b"\xEF\xBB\xBFhi").unwrap(), "hi");
    }

    #[test]
    fn utf16_by_bom() {
        let mut le = vec![0xFF, 0xFE];
        le.extend(utf16("שלום hi", true));
        assert_eq!(read(&le).unwrap(), "שלום hi");
        let mut be = vec![0xFE, 0xFF];
        be.extend(utf16("hello", false));
        assert_eq!(read(&be).unwrap(), "hello");
    }

    #[test]
    fn utf16_without_bom_by_its_zeros() {
        assert_eq!(
            read(&utf16("plain old text", true)).unwrap(),
            "plain old text"
        );
        assert_eq!(
            read(&utf16("plain old text", false)).unwrap(),
            "plain old text"
        );
    }

    #[test]
    fn zeros_elsewhere_are_binary() {
        assert_eq!(
            read(b"\x7FELF\x02\x01\x01\x00\x00\x00\x00\x00\x01\x02\x03"),
            Err(Binary)
        );
    }

    #[test]
    fn not_utf8_reads_in_the_legacy_code_page() {
        // "שלום" in Windows-1255.
        assert_eq!(read(b"\xF9\xEC\xE5\xED").unwrap(), "שלום");
    }

    #[test]
    fn a_character_cut_at_the_end_is_still_utf8() {
        let mut b = "abc ש".as_bytes().to_vec();
        b.pop();
        assert_eq!(read(&b).unwrap(), "abc \u{FFFD}");
    }

    #[test]
    fn a_big_file_is_converted_only_as_far_as_the_text_cap() {
        let legacy = b"\xF9\xEC\xE5\xED abc ".repeat(1000);
        let mut le = vec![0xFF, 0xFE];
        // An emoji is a surrogate pair: some caps fall between its halves.
        le.extend(utf16(&"שלום 🙂 x ".repeat(1000), true));
        let mut bom_lossy = b"\xEF\xBB\xBF".to_vec();
        bom_lossy.extend(b"ok \xFF\xE2\x82 \xE2\x82\xAC ".repeat(1000));
        let mut truncated = " abc שלום".repeat(1000).into_bytes();
        truncated.pop();
        // Invalid UTF-8 is replaced as the standard library does it.
        assert_eq!(
            read(&bom_lossy).unwrap(),
            String::from_utf8_lossy(&bom_lossy[3..])
        );
        assert_eq!(
            read(&truncated).unwrap(),
            String::from_utf8_lossy(&truncated)
        );
        for (name, file) in [
            ("legacy", &legacy),
            ("utf-16", &le),
            ("utf-8 with invalid bytes", &bom_lossy),
            ("utf-8 cut short", &truncated),
        ] {
            let full = read(file).unwrap();
            for max in [1, 7, 10, 11, 12, 13, 100, 1001] {
                let d = decode(file, WINDOWS_1255, max).unwrap();
                assert!(d.more && full.starts_with(&*d.text), "{name} at {max}");
                let len = d.text.len();
                assert!(len >= max && len < max + 4, "{len} for {name} at {max}");
            }
        }
        // Valid UTF-8 is borrowed whole, whatever the cap.
        let d = decode("שלום abc".as_bytes(), WINDOWS_1255, 3).unwrap();
        assert!(matches!(d.text, Cow::Borrowed("שלום abc")) && !d.more);
    }

    #[test]
    fn the_ansi_code_page_maps_to_an_encoding() {
        assert_eq!(code_page(1255), Some(WINDOWS_1255));
        assert_eq!(code_page(932).map(|e| e.name()), Some("Shift_JIS"));
        assert_eq!(code_page(65001), None);
    }

    #[test]
    fn damaged_utf8_is_not_taken_for_a_legacy_code_page() {
        let mut log = "שורה אחת\n".as_bytes()[1..].to_vec();
        log.extend(b"x \xFF y");
        assert_eq!(read(&log).unwrap(), String::from_utf8_lossy(&log));
        // As many bad bytes as good characters: a legacy file that happens to hold one.
        assert_eq!(read(b"\xD7\xA9 \xF9").unwrap(), "\u{5f3}\u{a9} \u{5e9}");
    }

    #[test]
    fn the_check_does_not_depend_on_how_the_file_is_cut_up() {
        let texts: [&[u8]; 5] = [
            "abc שלום 🙂 עולם".as_bytes(),
            b"\xF9\xEC\xE5\xED \xE2\x82x \xF0\x9F",
            b"\xD7\xA9\xD7\xA9 \xE2\x82\xE2\x82\xAC\xFF",
            b"\xE2\xE2\xE2",
            b"plain",
        ];
        for text in texts {
            let counts = |n: usize| {
                let mut c = Utf8Check::default();
                text.chunks(n).for_each(|p| c.feed(p));
                (c.good, c.bad, c.cut)
            };
            let whole = counts(text.len());
            for n in 1..text.len() {
                assert_eq!(counts(n), whole, "{text:x?} in {n}s");
            }
        }
    }
}
