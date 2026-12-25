//! A hex view: any file, read a window at a time, so scrolling a 10 GB file costs the same as a
//! 1 KB one.

use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::Result;

/// Bytes on one line of the view.
pub const PER_LINE: usize = 16;

/// A window of a file's bytes.
#[derive(Clone, Debug)]
pub struct Window {
    /// Where `bytes` starts in the file; a multiple of [`PER_LINE`].
    pub offset: u64,
    pub bytes: Vec<u8>,
    /// The file's length, so the view knows how far it scrolls.
    pub file_len: u64,
}

impl Window {
    /// The window's lines, as [`line`] draws them.
    pub fn lines(&self) -> impl Iterator<Item = String> + '_ {
        self.bytes
            .chunks(PER_LINE)
            .enumerate()
            .map(|(i, c)| line(self.offset + (i * PER_LINE) as u64, c))
    }

    /// How many lines the whole file takes.
    pub fn total_lines(&self) -> u64 {
        self.file_len.div_ceil(PER_LINE as u64)
    }
}

/// Reads `lines` lines from line `first` on (clamped to the file).
pub fn read(path: &Path, first: u64, lines: usize) -> Result<Window> {
    crate::guarded(|| {
        let file_len = crate::file_len(path)?;
        let offset = (first * PER_LINE as u64).min(file_len / PER_LINE as u64 * PER_LINE as u64);
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(offset))?;
        let want = (lines * PER_LINE) as u64;
        let mut bytes = Vec::with_capacity(want.min(file_len - offset) as usize);
        f.take(want).read_to_end(&mut bytes)?;
        Ok(Window {
            offset,
            bytes,
            file_len,
        })
    })
}

/// `00000010  48 65 6c 6c 6f 2c 20 77  6f 72 6c 64 0a 00 00 00  |Hello, world....|`
///
/// A short last line keeps the text column where the full lines have it.
pub fn line(offset: u64, bytes: &[u8]) -> String {
    let mut s = String::with_capacity(80);
    let _ = write!(s, "{offset:08x}  ");
    for i in 0..PER_LINE {
        match bytes.get(i) {
            Some(b) => {
                let _ = write!(s, "{b:02x} ");
            }
            None => s.push_str("   "),
        }
        if i == 7 {
            s.push(' ');
        }
    }
    s.push(' ');
    s.push('|');
    s.extend(bytes.iter().map(|&b| {
        if (0x20..0x7f).contains(&b) {
            b as char
        } else {
            '.'
        }
    }));
    s.push('|');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_layout() {
        assert_eq!(
            line(0x10, b"Hello, world\n\0\0\0"),
            "00000010  48 65 6c 6c 6f 2c 20 77  6f 72 6c 64 0a 00 00 00  |Hello, world....|"
        );
        let short = line(0x20, b"ab");
        assert_eq!(short.find('|'), line(0, &[0; 16]).find('|'));
        assert!(short.ends_with("|ab|"));
    }

    #[test]
    fn windows_clamp_to_the_file() {
        let d = testkit::TempDir::new();
        let p = d.join("f.bin");
        std::fs::write(&p, (0u8..=99).collect::<Vec<_>>()).unwrap();
        let w = read(&p, 1, 2).unwrap();
        assert_eq!((w.offset, w.bytes.len(), w.total_lines()), (16, 32, 7));
        assert_eq!(w.bytes[0], 16);
        let end = read(&p, 1000, 4).unwrap();
        assert_eq!((end.offset, end.bytes.len()), (96, 4));
        assert_eq!(end.lines().count(), 1);
        let empty = d.join("e");
        std::fs::write(&empty, b"").unwrap();
        assert!(read(&empty, 0, 4).unwrap().bytes.is_empty());
    }
}
