//! Plain text and markup, in the encodings `filetext` tells apart.
//!
//! [`stream`] gives a text file's text in pieces as it is read, whatever its size, and stops
//! when enough was seen: for the app itself, where there is no decoder to keep away from it.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

use encoding_rs::{CoderResult, Encoding, UTF_8};
use filetext::{decode, known, legacy, Binary, Utf8Check};

use crate::{Refusal, Sink};

impl From<Binary> for Refusal {
    fn from(_: Binary) -> Refusal {
        Refusal::Binary
    }
}

/// Markup is decoded up to this many times the text it may give: past that, a file whose
/// encoding must be converted is cut short rather than converted whole.
const MARKUP_PER_TEXT: usize = 4;

/// Bytes of a text file read at a time. The processor's second cache holds them, and a file of
/// source code is one piece.
const PIECE: usize = 256 << 10;
/// Text converted from another encoding is given in pieces of this many bytes.
const CONVERTED: usize = 32 << 10;
/// How much of a file is looked at, from its first bytes that are not UTF-8, to tell UTF-8 with
/// some damage from a legacy code page.
const TOLD_BY: u64 = 4 << 20;

/// Gives the text of `file`, `len` bytes long as it was opened, to `take`, in pieces that end
/// between characters, until it ends or `take` returns false. `buf` is room to read into, kept
/// from file to file. The text is what [`text`] gives, but never cut short. In a file longer
/// than a piece the encoding is told once a piece is not UTF-8, by the pieces before it, which
/// were given as such, and [`TOLD_BY`] bytes from there on.
pub(crate) fn stream(
    file: &mut File,
    len: u64,
    buf: &mut Vec<u8>,
    take: &mut dyn FnMut(&str) -> bool,
) -> Result<(), Refusal> {
    stream_by(PIECE, file, len, buf, take)
}

/// [`stream`], reading `piece` bytes at a time, which are at least `filetext::HEAD`.
fn stream_by(
    piece: usize,
    file: &mut File,
    len: u64,
    buf: &mut Vec<u8>,
    take: &mut dyn FnMut(&str) -> bool,
) -> Result<(), Refusal> {
    buf.resize(piece, 0);
    let mut r = Pieces {
        file,
        buf,
        at: 0,
        held: 0,
        len,
    };
    r.fill(0)?;
    let known = known(r.held())?;
    let mut start = known.map_or(0, |k| k.mark);
    if let Some(k) = known.filter(|k| k.encoding != UTF_8) {
        return r.convert(start, k.encoding, take);
    }
    let mut check = Utf8Check::default();
    loop {
        // A character may go on in the next piece.
        let cut = r.held().len() - unfinished(r.held());
        let cut = if r.ended() { r.held().len() } else { cut };
        let Ok(text) = std::str::from_utf8(&r.held()[start..cut]) else {
            let encoding = match known {
                Some(k) => k.encoding,
                None => r.told(check)?,
            };
            return r.convert(start, encoding, take);
        };
        if !text.is_ascii() {
            check.feed_valid(text);
        }
        if !take(text) || r.ended() {
            return Ok(());
        }
        r.fill(cut)?;
        start = 0;
    }
}

/// Bytes at the end of `b` that start a character and do not finish it.
fn unfinished(b: &[u8]) -> usize {
    for n in 1..=b.len().min(3) {
        let wants = match b[b.len() - n] {
            0x80..0xC0 => continue,
            0xC0..0xE0 => 2,
            0xE0..0xF0 => 3,
            0xF0.. => 4,
            _ => 1,
        };
        return if n < wants { n } else { 0 };
    }
    0
}

/// A file read a piece at a time.
struct Pieces<'a> {
    file: &'a mut File,
    buf: &'a mut Vec<u8>,
    /// Where in the file the piece starts, and how long it is.
    at: u64,
    held: usize,
    /// The file's length as it was opened: what is written meanwhile is not read.
    len: u64,
}

impl Pieces<'_> {
    fn held(&self) -> &[u8] {
        &self.buf[..self.held]
    }

    /// Whether the piece ends the file.
    fn ended(&self) -> bool {
        self.at + self.held as u64 >= self.len
    }

    /// The next piece, which starts with the last one's bytes from `from` on.
    fn fill(&mut self, from: usize) -> io::Result<()> {
        self.buf.copy_within(from..self.held, 0);
        self.at += from as u64;
        self.held -= from;
        while self.held < self.buf.len() && !self.ended() {
            match self.file.read(&mut self.buf[self.held..]) {
                // Shorter than it was.
                Ok(0) => self.len = self.at + self.held as u64,
                Ok(n) => self.held += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Go back to where the file was at `at`.
    fn rewind(&mut self, at: u64) -> io::Result<()> {
        if self.at != at {
            self.file.seek(SeekFrom::Start(at))?;
            (self.at, self.held) = (at, 0);
            self.fill(0)?;
        }
        Ok(())
    }

    /// The encoding of a file whose piece has bytes that are not UTF-8, when `check` was fed
    /// what is before it. The piece is the same afterwards.
    fn told(&mut self, mut check: Utf8Check) -> io::Result<&'static Encoding> {
        let start = self.at;
        check.feed(self.held());
        while !self.ended() && self.at - start < TOLD_BY {
            self.fill(self.held)?;
            check.feed(self.held());
        }
        self.rewind(start)?;
        Ok(check.encoding(legacy()))
    }

    /// Give the text from byte `from` of the piece on, converted from `encoding`, with a mark
    /// for what it has no character for.
    fn convert(
        mut self,
        mut from: usize,
        encoding: &'static Encoding,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), Refusal> {
        let mut decoder = encoding.new_decoder_without_bom_handling();
        let mut text = String::with_capacity(CONVERTED);
        loop {
            let last = self.ended();
            let (result, read, _) = decoder.decode_to_string(&self.held()[from..], &mut text, last);
            from += read;
            if !text.is_empty() && !take(&text) {
                return Ok(());
            }
            text.clear();
            match result {
                CoderResult::OutputFull => {}
                CoderResult::InputEmpty if last => return Ok(()),
                CoderResult::InputEmpty => {
                    self.fill(self.held)?;
                    from = 0;
                }
            }
        }
    }
}

pub fn text(bytes: &[u8], out: &mut Sink) -> Result<(), Refusal> {
    let d = decode(bytes, legacy(), out.room())?;
    out.push_str(&d.text);
    if d.more {
        out.mark_cut();
    }
    Ok(())
}

/// HTML or XML: the text between tags, entities decoded, scripts, styles and comments left
/// out, and a line break at the tags that start a block.
pub fn markup(bytes: &[u8], out: &mut Sink) -> Result<(), Refusal> {
    let src = decode(bytes, legacy(), out.room().saturating_mul(MARKUP_PER_TEXT))?;
    let mut rest: &str = &src.text;
    while !rest.is_empty() && !out.full() {
        let Some(lt) = rest.find('<') else {
            entities(rest, out);
            break;
        };
        entities(&rest[..lt], out);
        rest = &rest[lt..];
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = r.find("-->").map_or("", |e| &r[e + 3..]);
            continue;
        }
        if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let end = r.find("]]>").unwrap_or(r.len());
            out.push_str(&r[..end]);
            rest = r.get(end + 3..).unwrap_or("");
            continue;
        }
        let end = rest.find('>').map_or(rest.len(), |e| e + 1);
        let closing = rest[1..].starts_with('/');
        // `<script src="x"/>`, which XML and SVG have, holds nothing to skip.
        let empty = rest[..end].ends_with("/>");
        let name = tag_name(&rest[1..end]);
        rest = &rest[end..];
        if name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style") {
            if !closing && !empty {
                rest = after_closing(rest, name);
            }
        } else if is_block(name) {
            out.line();
        } else if !closing && (name.eq_ignore_ascii_case("td") || name.eq_ignore_ascii_case("th")) {
            out.gap();
        }
    }
    if src.more {
        out.mark_cut();
    }
    Ok(())
}

/// What follows the closing tag of `name` in `text`, whatever its case; nothing without one.
fn after_closing<'a>(text: &'a str, name: &str) -> &'a str {
    let closes = |at: usize| {
        let tag = text.as_bytes().get(at + 2..at + 2 + name.len());
        tag.is_some_and(|t| t.eq_ignore_ascii_case(name.as_bytes()))
    };
    let close = text.match_indices("</").find(|&(at, _)| closes(at));
    let after = close.and_then(|(at, _)| text[at..].split_once('>'));
    after.map_or("", |(_, after)| after)
}

/// The element name of a tag's inside (`/p class=x` gives `p`).
fn tag_name(inside: &str) -> &str {
    let s = inside.trim_start_matches(['/', '?', '!']);
    let end = s
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(s.len());
    &s[..end]
}

fn is_block(name: &str) -> bool {
    const BLOCKS: &[&str] = &[
        "p",
        "br",
        "div",
        "li",
        "tr",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "title",
        "section",
        "article",
        "header",
        "footer",
        "blockquote",
        "pre",
        "table",
        "ul",
        "ol",
        "dt",
        "dd",
        "hr",
        "body",
        "nav",
        "aside",
        "figcaption",
        "caption",
    ];
    BLOCKS.iter().any(|b| b.eq_ignore_ascii_case(name))
}

/// Text with `&amp;`, `&#1488;` and the like turned into characters.
fn entities(s: &str, out: &mut Sink) {
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // The longest entity, `&#x10FFFF;`, ends within 12 bytes. Bytes, not a `str` slice:
        // byte 12 may fall inside a character, and a `;` found is always a boundary.
        let semi = memchr::memchr(b';', &rest.as_bytes()[..rest.len().min(12)]);
        let decoded = semi.and_then(|e| entity(&rest[1..e]).map(|c| (c, e + 1)));
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
}

fn entity(name: &str) -> Option<char> {
    if let Some(n) = name.strip_prefix('#') {
        let code = match n.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => n.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "shy" => return None,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: usize = filetext::HEAD;

    /// `bytes` as a file, read in pieces of `HEAD` bytes.
    fn streamed(dir: &testkit::TempDir, bytes: &[u8]) -> Result<String, Refusal> {
        let path = dir.join("f");
        std::fs::write(&path, bytes).unwrap();
        let mut file = File::open(&path).unwrap();
        let mut got = String::new();
        let mut take = |piece: &str| {
            got.push_str(piece);
            true
        };
        // A buffer used before.
        let mut buf = vec![0xFF; 3];
        stream_by(HEAD, &mut file, bytes.len() as u64, &mut buf, &mut take)?;
        Ok(got)
    }

    fn whole(bytes: &[u8]) -> Result<String, Refusal> {
        let mut out = Sink::new(usize::MAX);
        text(bytes, &mut out)?;
        Ok(out.finish().text)
    }

    /// Files in each encoding, some cut in the middle of a character or damaged, of about one
    /// piece, two, and several.
    #[test]
    fn a_file_read_in_pieces_gives_the_text_it_gives_whole() {
        let dir = testkit::TempDir::new();
        let mut rng = testkit::Rng(7);
        let utf16 = |t: &str, order: fn(u16) -> [u8; 2]| -> Vec<u8> {
            t.encode_utf16().flat_map(order).collect()
        };
        for round in 0..testkit::scaled(600) {
            let pieces = 1 + rng.below(4) as usize;
            // Around a multiple of the piece, so that characters cross its end.
            let size = pieces * HEAD + rng.below(9) as usize - rng.below(9) as usize;
            let kind = rng.below(4);
            let letters: &[&str] = match kind {
                0 => &["plain text, ", "and more\r\n"],
                // Letters beyond ASCII so rare that most pieces have none.
                1 => &["the quick brown fox jumps over the lazy dog and runs on, "],
                2 => &["שלום", " ", "עולם", "x"],
                _ => &["a", "é", "日本", "🦀", "\n"],
            };
            let mut t = String::new();
            while t.len() < size {
                t.push_str(rng.pick(letters));
                if rng.below(500) == 0 {
                    t.push('é');
                }
            }
            let mut bytes = match rng.below(7) {
                0 => [b"\xEF\xBB\xBF", t.as_bytes()].concat(),
                1 => [b"\xFF\xFE".to_vec(), utf16(&t, u16::to_le_bytes)].concat(),
                2 => [b"\xFE\xFF".to_vec(), utf16(&t, u16::to_be_bytes)].concat(),
                3 => utf16(&"ascii text ".repeat(size / 22), u16::to_le_bytes),
                // Legacy: each letter beyond ASCII is one byte, and ASCII follows.
                4 => t
                    .chars()
                    .flat_map(|c| match c.is_ascii() {
                        true => vec![c as u8],
                        false => vec![0xC0 + (c as u32 % 0x3F) as u8, b'-'],
                    })
                    .collect(),
                _ => t.into_bytes(),
            };
            if rng.below(2) == 0 {
                bytes.truncate(size);
            }
            // Damage, but no zeros: they decide between text and binary by the first bytes,
            // which both ways look at. And none where the few letters before it, given as UTF-8
            // by then, are outnumbered.
            for _ in 0..rng.below(if kind < 2 { 1 } else { 3 }) {
                let at = rng.below(bytes.len() as u64) as usize;
                bytes[at] = 0x80 + rng.below(0x80) as u8;
            }
            let (got, want) = (streamed(&dir, &bytes), whole(&bytes));
            assert!(got == want, "round {round}: {} bytes", bytes.len());
        }
    }

    #[test]
    fn short_and_binary_files_are_told_as_whole_ones_are() {
        let dir = testkit::TempDir::new();
        let files: [&[u8]; 9] = [
            b"",
            b"x",
            b"caf\xC3",
            b"caf\xE9",
            b"\xEF\xBB\xBF",
            b"\xFF\xFEa",
            b"\xFF\xFEa\0\x05",
            b"\0\x01\x02binary\0",
            "שלום".as_bytes(),
        ];
        for bytes in files {
            assert_eq!(streamed(&dir, bytes), whole(bytes), "{bytes:?}");
        }
    }

    /// The encoding is told by what the file holds in all, not by its first odd byte.
    #[test]
    fn a_log_cut_in_a_character_is_still_utf8() {
        let dir = testkit::TempDir::new();
        let odd = [b"\xA9".as_slice(), "שלום\n".repeat(HEAD).as_bytes()].concat();
        let ascii_first = [vec![b'x'; 3 * HEAD], odd].concat();
        let got = streamed(&dir, &ascii_first).unwrap();
        assert!(got.contains("x\u{FFFD}שלום\nשלום"));
        assert!(got == whole(&ascii_first).unwrap());
    }

    /// A file that got shorter since it was opened ends where it now ends.
    #[test]
    fn a_file_cut_short_while_read_ends_there() {
        let dir = testkit::TempDir::new();
        let path = dir.join("f");
        std::fs::write(&path, vec![b'x'; 3 * HEAD]).unwrap();
        let mut file = File::open(&path).unwrap();
        let mut got = 0;
        let mut take = |piece: &str| {
            if got == 0 {
                let cut = File::options().write(true).open(&path).unwrap();
                cut.set_len(HEAD as u64 + 5).unwrap();
            }
            got += piece.len();
            true
        };
        let len = 3 * HEAD as u64;
        stream_by(HEAD, &mut file, len, &mut Vec::new(), &mut take).unwrap();
        assert_eq!(got, HEAD + 5);
    }

    #[test]
    fn legacy_markup_is_converted_only_so_far_and_marked_cut() {
        // Not UTF-8, so read in the system's code page, whichever it is.
        let page = b"<p>caf\xE9</p>".repeat(100);
        assert!(std::str::from_utf8(&page).is_err());
        let full = html_bytes(&page, 1 << 20);
        assert!(!full.cut);
        let t = html_bytes(&page, 9);
        assert!(t.cut);
        assert!(t.text.len() > 4 && full.text.starts_with(&t.text), "{t:?}");
        // Markup that converts to more than the cap allows for tags, with little text in it.
        let page = [b"<b class='x'>".repeat(100), b"\xE9".to_vec()].concat();
        let t = html_bytes(&page, 10);
        assert_eq!((t.text.as_str(), t.cut), ("", true));
    }

    fn html(s: &str) -> String {
        html_bytes(s.as_bytes(), 1 << 20).text
    }

    fn html_bytes(b: &[u8], max: usize) -> crate::Text {
        let mut out = Sink::new(max);
        markup(b, &mut out).unwrap();
        out.finish()
    }

    /// Each closing tag is looked for from its opening one, not through the rest of the page.
    #[test]
    fn a_page_of_many_scripts_is_read_in_one_pass() {
        let page = format!("{}<p>end", "<script>a</b</SCRIPT >".repeat(200_000));
        let mut out = Sink::new(1 << 20);
        let start = std::time::Instant::now();
        markup(page.as_bytes(), &mut out).unwrap();
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
        assert_eq!(out.finish().text.trim(), "end");
    }

    #[test]
    fn markup_keeps_text_and_drops_tags_scripts_and_comments() {
        let page = "<html><head><title>Plan</title><style>p{x:1}</style>\
                    <script type=x>var a = '<p>';</SCRIPT></head><body><!-- note -->\
                    <p>Fish &amp; <b>chips</b>&#33;</p><table><tr><td>a</td><td>b</td></tr>\
                    </table><p>&#x5E9;&#1500;&nbsp;x &bogus; &</p></body></html>";
        assert_eq!(html(page), "Plan\nFish & chips!\na b\nשל x &bogus; &\n");
    }

    #[test]
    fn markup_goes_on_after_a_script_or_style_that_holds_nothing() {
        assert_eq!(
            html(r#"<svg><style/><script href="a.js"/>one</svg>"#),
            "one"
        );
        assert_eq!(html("one </script>two </STYLE>three"), "one two three");
        assert_eq!(html("<script/>one<script>x</script>two"), "onetwo");
    }

    #[test]
    fn markup_survives_multibyte_text_right_after_an_ampersand() {
        // Byte 12 after the `&` falls inside a two-byte letter in each of these.
        let entity = "<p>Fish &amp;שלום world</p>";
        let at = entity.find('&').unwrap();
        assert!(!entity[at..].is_char_boundary(12));
        assert_eq!(html(entity), "Fish &שלום world\n");
        let bare = "<p>a &שלוםשלום</p>";
        let at = bare.find('&').unwrap();
        assert!(!bare[at..].is_char_boundary(12));
        assert_eq!(html(bare), "a &שלוםשלום\n");
        // And every cut of a long run of such text, a bare `&` at the end included.
        let long = "&amp;&שלום;&#1488;שלום&";
        for i in (0..=long.len()).filter(|&i| long.is_char_boundary(i)) {
            html(&long[i..]);
        }
    }

    #[test]
    fn markup_keeps_cdata_and_survives_an_open_tag() {
        assert_eq!(html("<a><![CDATA[x < y]]></a> z <b"), "x < y z ");
    }
}
