//! Parts of a file, read where they are wanted.

use std::fs::File;
use std::io::{self, BufRead, Read, Seek, SeekFrom};

use crate::Refusal;

/// How much of a file is read in one go: about what a gigabit network brings while a server 2 ms
/// away answers. Each piece that comes shows that the reading goes on ([`Pieces`]).
pub const STEP: usize = 256 << 10;

/// Told of each piece of a file read, but for the last.
pub type Pieces<'a> = &'a dyn Fn();

/// The whole file, which is `len` long as far as known.
pub fn read(file: &File, len: usize, piece: Pieces) -> io::Result<Vec<u8>> {
    // One more, to find its end with no more room.
    let mut bytes = Vec::with_capacity(len + 1);
    while file.take(STEP as u64).read_to_end(&mut bytes)? == STEP {
        piece();
    }
    Ok(bytes)
}

/// Fills `buf` from `offset` on, up to the end of the file; how much that was.
pub fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        #[cfg(unix)]
        let read = std::os::unix::fs::FileExt::read_at(file, &mut buf[n..], offset + n as u64);
        #[cfg(windows)]
        let read = std::os::windows::fs::FileExt::seek_read(file, &mut buf[n..], offset + n as u64);
        match read {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// The most that is read of one file through a [`Window`]. A zip can list a million parts that
/// lie far from each other, each a read of its own. An honest Office file stays well below: its
/// text ends at four times [`crate::Limits::max_inflate`], a quarter of this, and the rest is
/// enough for 3,000 parts that lie apart.
pub const MOST: u64 = 1 << 30;

/// Reads a part of a file, from an offset on ([`read_at`]).
pub type ReadAt<'a> = &'a dyn Fn(&mut [u8], u64) -> io::Result<usize>;

/// A file as a zip's reader sees it: only what it asks for is read, `step` bytes at a time.
/// A file no longer than that is read once.
pub struct Window<'a> {
    file: ReadAt<'a>,
    len: u64,
    step: usize,
    /// Where the next read is from.
    at: u64,
    /// The bytes read last, and where they are from.
    held: Vec<u8>,
    start: u64,
    /// How much was read of the file.
    fetched: u64,
    piece: Pieces<'a>,
    /// Why no more is read of the file, once that failed or came to [`MOST`]. For whoever reads
    /// through this to look at in the end: to the readers of zips and XML in between, an error
    /// is as good as damage.
    pub refused: Option<Refusal>,
}

impl<'a> Window<'a> {
    pub fn new(file: ReadAt<'a>, len: u64, step: usize, piece: Pieces<'a>) -> Window<'a> {
        Window {
            file,
            len,
            step,
            at: 0,
            held: Vec::new(),
            start: 0,
            fetched: 0,
            piece,
            refused: None,
        }
    }

    /// Reads the file from where the next read is.
    fn fetch(&mut self) -> Result<(), Refusal> {
        // Near the end, all that is left and what comes before: a zip lists its parts there,
        // and its reader looks for the list from the end.
        let last = self.len.saturating_sub(self.step as u64);
        self.start = self.at.min(last);
        let n = (self.len - self.start).min(self.step as u64);
        self.fetched += n;
        if self.fetched > MOST {
            return Err(Refusal::TooBig(self.fetched));
        }
        self.held.resize(n as usize, 0);
        let read = (self.file)(&mut self.held, self.start)?;
        self.held.truncate(read);
        if n < self.len {
            (self.piece)();
        }
        Ok(())
    }
}

impl BufRead for Window<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let held = self.start..self.start + self.held.len() as u64;
        if !held.contains(&self.at) && self.at < self.len {
            if self.refused.is_none() {
                self.refused = self.fetch().err();
            }
            if let Some(why) = &self.refused {
                self.held.clear();
                return Err(io::Error::other(why.clone()));
            }
        }
        let from = self.at.saturating_sub(self.start) as usize;
        Ok(self.held.get(from..).unwrap_or_default())
    }

    fn consume(&mut self, n: usize) {
        self.at += n as u64;
    }
}

impl Read for Window<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

impl Seek for Window<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads and seeks give what a cursor over the same bytes gives.
    /// A folder opens as a file does on Unix, and gives an error for its bytes.
    #[cfg(unix)]
    #[test]
    fn a_read_that_fails_ends_the_reading() {
        let dir = testkit::TempDir::new();
        let folder = File::open(dir.join(".")).unwrap();
        let read = read_at(&folder, &mut [0; 10], 0);
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::IsADirectory);
    }

    #[test]
    fn a_window_reads_as_the_whole_file_does() {
        let dir = testkit::TempDir::new();
        let path = dir.join("f");
        let mut rng = testkit::Rng(5);
        for len in [0, 1, 99, 100, 101, 1000] {
            let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            std::fs::write(&path, &bytes).unwrap();
            let file = File::open(&path).unwrap();
            let read = |buf: &mut [u8], at| read_at(&file, buf, at);
            let mut window = Window::new(&read, len, 100, &|| ());
            let mut whole = io::Cursor::new(&bytes);
            for _ in 0..testkit::scaled(2000) {
                if rng.below(3) == 0 {
                    let n = rng.below(len + 20);
                    let to = match rng.below(3) {
                        0 => SeekFrom::Start(n),
                        1 => SeekFrom::End(-(n as i64)),
                        _ => SeekFrom::Current(n as i64 - (len / 2) as i64),
                    };
                    assert_eq!(window.seek(to).ok(), whole.seek(to).ok(), "{to:?}");
                    continue;
                }
                let n = rng.below(150);
                let (mut a, mut b) = (Vec::new(), Vec::new());
                (&mut window).take(n).read_to_end(&mut a).unwrap();
                (&mut whole).take(n).read_to_end(&mut b).unwrap();
                assert_eq!(a, b);
            }
        }
    }
}
