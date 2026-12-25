//! Extracted text on disk, compressed and encrypted.
//!
//! Texts are packed into blocks of about [`BLOCK`] bytes; each block is compressed with zstd
//! and sealed with AES-256-GCM. Each store has a random key of its own, which never leaves
//! memory: once the store is closed, nothing can read its file. A block's number is its nonce,
//! as no other block of the store has it, so a block moved within the file fails its check.
//! The file holds the sealed blocks and nothing else; where each one is, the store knows. The
//! block being filled stays in memory until it is full.
//!
//! Several threads put and get texts at once. Compressing, sealing, writing and reading are
//! done outside the store's lock, and a block that several threads want is read by one of them.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::seal::{invalid, write_at, Number, Seal};

/// The size a block is filled to before it is sealed. A text bigger than this gets a block of
/// its own. A search that reads texts in another order than they were put reads a block for
/// each, so blocks are small, and compressed with zstd's quickest level: 23 to 24% of source
/// code's text is left, where blocks of 1 MiB at level 3 leave 20 to 22% (2026-12-23).
pub const BLOCK: usize = 256 << 10;

const ZSTD_LEVEL: i32 = 1;
/// Blocks kept as they were last read: a few more than the threads that read them, and no more
/// bytes than so many full ones and a big one take.
const RECENT: usize = 8;
const RECENT_BYTES: usize = 4 << 20;

/// Where a text is: its block, and its bytes within it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextRef {
    pub block: u32,
    pub start: u32,
    pub len: u32,
}

impl TextRef {
    fn within(self, block: &[u8]) -> io::Result<&str> {
        let bytes = block
            .get(self.start as usize..self.start as usize + self.len as usize)
            .ok_or_else(|| invalid("text past its block"))?;
        std::str::from_utf8(bytes).map_err(|_| invalid("text not UTF-8"))
    }
}

pub struct Store {
    path: PathBuf,
    seal: Seal,
    file: File,
    blocks: Mutex<Blocks>,
}

#[derive(Default)]
struct Blocks {
    sealed: Vec<Sealed>,
    /// The block being filled, whose number is `sealed.len()`.
    open: Vec<u8>,
    /// Where the next block goes in the file.
    end: u64,
    /// The blocks read last, the latest at the end.
    recent: Vec<(u32, Arc<Plain>)>,
}

/// A block's text, once one of the threads that want it has read it.
type Plain = OnceLock<Option<Vec<u8>>>;

enum Sealed {
    /// Full, and on its way to the file.
    Leaving(Arc<Vec<u8>>),
    At {
        offset: u64,
        /// Bytes in the file, and bytes of text.
        len: u32,
        plain: u32,
    },
    /// Could not be written.
    Lost,
}

impl Store {
    /// A new, empty store at `path`, replacing any file there.
    pub fn create(path: &Path) -> io::Result<Store> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(true);
        Store::with_file(path, options.open(path)?)
    }

    fn with_file(path: &Path, file: File) -> io::Result<Store> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(io::Error::other)?;
        let seal = Seal::new(&key);
        // Not a guarantee (copies may exist), but the key does not linger in freed memory.
        crate::sys::wipe(&mut key);
        Ok(Store {
            path: path.to_path_buf(),
            seal,
            file,
            blocks: Mutex::default(),
        })
    }

    /// [`Store::create`] for a store that outlives no one: its file is gone once the store
    /// is closed or the process ends, even by a crash. On Unix the name is removed at once
    /// (the open file lives on); on Windows the file is deleted when its last handle closes.
    pub fn create_temporary(path: &Path) -> io::Result<Store> {
        #[cfg(windows)]
        let store = {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_DELETE_ON_CLOSE; std shares the file for deleting by default.
            const DELETE_ON_CLOSE: u32 = 0x0400_0000;
            let mut options = OpenOptions::new();
            options
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .custom_flags(DELETE_ON_CLOSE);
            Store::with_file(path, options.open(path)?)?
        };
        #[cfg(not(windows))]
        let store = {
            let store = Store::create(path)?;
            std::fs::remove_file(path)?;
            store
        };
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bytes written to the file so far (the open block not counted).
    pub fn bytes_on_disk(&self) -> u64 {
        self.blocks.lock().unwrap().end
    }

    /// Adds a text; it can be read back at once.
    pub fn put(&self, text: &str) -> io::Result<TextRef> {
        if text.len() > 1 << 30 {
            return Err(io::Error::other("text over 1 GiB"));
        }
        let len = text.len() as u32;
        let mut g = self.blocks.lock().unwrap();
        let full = match !g.open.is_empty() && g.open.len() + text.len() > BLOCK {
            true => Some(g.close()),
            false => None,
        };
        let r = TextRef {
            block: g.sealed.len() as u32,
            start: g.open.len() as u32,
            len,
        };
        g.open.extend_from_slice(text.as_bytes());
        // A text with a block of its own does not wait in memory for the next one.
        let alone = match g.open.len() >= BLOCK {
            true => Some(g.close()),
            false => None,
        };
        drop(g);
        // Each is written whatever becomes of the other: one never written stays in memory.
        let full = full.map_or(Ok(()), |(block, plain)| self.write(block, &plain));
        let alone = alone.map_or(Ok(()), |(block, plain)| self.write(block, &plain));
        full.and(alone).map(|()| r)
    }

    /// Writes the open block to the file.
    pub fn seal(&self) -> io::Result<()> {
        let mut g = self.blocks.lock().unwrap();
        if g.open.is_empty() {
            return Ok(());
        }
        let (block, plain) = g.close();
        drop(g);
        self.write(block, &plain)
    }

    /// Forget the blocks read last: they only make the next read quicker.
    pub fn rest(&self) {
        let recent = std::mem::take(&mut self.blocks.lock().unwrap().recent);
        drop(recent);
    }

    /// Compresses, seals and writes a block that is full.
    fn write(&self, block: u32, plain: &[u8]) -> io::Result<()> {
        let written = self.seal.seal(number(block), plain, ZSTD_LEVEL, |packed| {
            let len = packed.len() as u32;
            let mut g = self.blocks.lock().unwrap();
            let offset = g.end;
            g.end += len as u64;
            drop(g);
            write_at(&self.file, packed, offset)?;
            Ok(Sealed::At {
                offset,
                len,
                plain: plain.len() as u32,
            })
        });
        let (sealed, out) = match written {
            Ok(at) => (at, Ok(())),
            Err(e) => (Sealed::Lost, Err(e)),
        };
        self.blocks.lock().unwrap().sealed[block as usize] = sealed;
        out
    }

    /// Give a text put earlier to `f`. Fails if the file was changed or damaged underneath.
    pub fn read<T>(&self, r: TextRef, f: impl FnOnce(&str) -> T) -> io::Result<T> {
        let mut g = self.blocks.lock().unwrap();
        let (offset, len, size) = match g.sealed.get(r.block as usize) {
            None if r.block as usize == g.sealed.len() => {
                // Copied, so that `f` does not hold up the others.
                let text = r.within(&g.open)?.to_string();
                drop(g);
                return Ok(f(&text));
            }
            None => return Err(invalid("no block there")),
            Some(Sealed::Lost) => return Err(invalid("block not written")),
            Some(Sealed::Leaving(plain)) => {
                let plain = plain.clone();
                drop(g);
                return Ok(f(r.within(&plain)?));
            }
            Some(&Sealed::At { offset, len, plain }) => (offset, len, plain),
        };
        let recent = match g.recent.iter().position(|b| b.0 == r.block) {
            Some(i) => g.recent.remove(i),
            None => (r.block, Arc::default()),
        };
        let plain = recent.1.clone();
        g.recent.push(recent);
        g.forget_the_oldest();
        drop(g);
        let plain = plain.get_or_init(|| self.unseal(r.block, offset, len, size).ok());
        match plain {
            Some(plain) => Ok(f(r.within(plain)?)),
            None => Err(invalid("block fails its check")),
        }
    }

    /// The text of a block of `size` bytes, from its `len` bytes in the file at `offset`.
    fn unseal(&self, block: u32, offset: u64, len: u32, size: u32) -> io::Result<Vec<u8>> {
        let mut plain = Vec::new();
        self.seal
            .open(number(block), &self.file, offset, len, size, &mut plain)?;
        Ok(plain)
    }
}

impl Blocks {
    /// Keep no more of the blocks read last than [`RECENT`] and [`RECENT_BYTES`] allow, and the
    /// last one whatever its size.
    fn forget_the_oldest(&mut self) {
        let mut bytes = 0;
        let kept = self.recent.iter().rev().take(RECENT).take_while(|b| {
            let first = bytes == 0;
            if let Some(Sealed::At { plain, .. }) = self.sealed.get(b.0 as usize) {
                bytes += *plain as usize;
            }
            first || bytes <= RECENT_BYTES
        });
        let gone = self.recent.len() - kept.count();
        self.recent.drain(..gone);
    }

    /// Close the block being filled: its number, and its text to write.
    fn close(&mut self) -> (u32, Arc<Vec<u8>>) {
        let plain = Arc::new(std::mem::take(&mut self.open));
        self.sealed.push(Sealed::Leaving(plain.clone()));
        (self.sealed.len() as u32 - 1, plain)
    }
}

/// The store has its key to itself, so its blocks are told apart by their place in it.
fn number(block: u32) -> Number {
    Number { file: 0, block }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(i: usize) -> String {
        format!("document {i}: שלום עולם, quarterly report {} ", i * 7).repeat(1 + i % 300)
    }

    fn get(s: &Store, r: TextRef) -> io::Result<String> {
        s.read(r, str::to_string)
    }

    #[test]
    fn texts_read_back_across_blocks_open_and_sealed() {
        let d = testkit::TempDir::new();
        let s = Store::create(&d.join("t.bin")).unwrap();
        let mut refs = Vec::new();
        for i in 0..400 {
            refs.push(s.put(&text(i)).unwrap());
        }
        let huge = "x".repeat(3 * BLOCK);
        refs.push(s.put(&huge).unwrap());
        refs.push(s.put("").unwrap());
        assert!(s.bytes_on_disk() > 0, "some blocks sealed");
        // Read back out of order, from sealed blocks and the open one.
        for (i, r) in refs.iter().enumerate().rev() {
            let want = match i {
                400 => huge.clone(),
                401 => String::new(),
                _ => text(i),
            };
            assert_eq!(get(&s, *r).unwrap(), want);
        }
        s.seal().unwrap();
        s.rest();
        assert_eq!(get(&s, refs[400]).unwrap(), huge);
        // Compressed well below the text.
        let total: usize = (0..400).map(|i| text(i).len()).sum::<usize>() + huge.len();
        assert!(
            s.bytes_on_disk() < total as u64 / 5,
            "{} of {total}",
            s.bytes_on_disk()
        );
    }

    #[test]
    fn the_blocks_read_last_are_kept_up_to_a_limit() {
        let d = testkit::TempDir::new();
        let s = Store::create(&d.join("t.bin")).unwrap();
        let put = |bytes: usize| s.put(&"x".repeat(bytes)).unwrap();
        let small: Vec<TextRef> = (0..RECENT + 2).map(|_| put(BLOCK)).collect();
        let big: Vec<TextRef> = (0..3).map(|_| put(RECENT_BYTES / 2)).collect();
        let huge = put(2 * RECENT_BYTES);
        let kept = || {
            let g = s.blocks.lock().unwrap();
            g.recent.iter().map(|b| b.0).collect::<Vec<_>>()
        };
        let read = |refs: &[TextRef]| {
            for r in refs {
                s.read(*r, |_| ()).unwrap();
            }
            refs.iter().map(|r| r.block).collect::<Vec<_>>()
        };
        assert_eq!(read(&small)[2..], kept());
        assert_eq!(read(&big)[1..], kept());
        assert_eq!(read(&[huge]), kept());
        s.rest();
        assert_eq!(kept(), []);
    }

    /// On a full disk nothing is kept, in memory either.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_block_that_cannot_be_written_is_let_go() {
        let full = OpenOptions::new().read(true).write(true).open("/dev/full");
        let s = Store::with_file(Path::new("/dev/full"), full.unwrap()).unwrap();
        // The second text closes the first one's block, and one of its own.
        s.put("first").unwrap();
        assert!(s.put(&"x".repeat(BLOCK)).is_err());
        let g = s.blocks.lock().unwrap();
        assert_eq!(g.sealed.len(), 2);
        assert!(g.sealed.iter().all(|b| matches!(b, Sealed::Lost)));
    }

    #[test]
    fn threads_put_and_get_at_once() {
        let d = testkit::TempDir::new();
        let s = Store::create(&d.join("t.bin")).unwrap();
        std::thread::scope(|scope| {
            for t in 0..4 {
                let s = &s;
                scope.spawn(move || {
                    let mut refs = Vec::new();
                    for i in (t..400).step_by(4) {
                        refs.push((i, s.put(&text(i)).unwrap()));
                        // Its latest, and one from long ago.
                        for (i, r) in [refs[refs.len() - 1], refs[refs.len() / 3]] {
                            assert_eq!(get(s, r).unwrap(), text(i));
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn the_file_holds_no_text_in_the_clear() {
        let d = testkit::TempDir::new();
        let s = Store::create(&d.join("t.bin")).unwrap();
        s.put("the secret merger plan").unwrap();
        s.seal().unwrap();
        let raw = std::fs::read(s.path()).unwrap();
        assert!(!raw.is_empty());
        assert!(memchr::memmem::find(&raw, b"merger").is_none());
    }

    #[test]
    fn a_flipped_byte_a_moved_block_or_another_key_fails_the_check() {
        let d = testkit::TempDir::new();
        let path = d.join("t.bin");
        let s = Store::create(&path).unwrap();
        // Two blocks of one length.
        let a = s.put("hello").unwrap();
        s.seal().unwrap();
        let b = s.put("world").unwrap();
        s.seal().unwrap();
        assert_eq!(get(&s, a).unwrap(), "hello");
        assert_eq!(get(&s, b).unwrap(), "world");
        s.rest();
        let failed = |s: &Store, r| {
            s.rest();
            get(s, r).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData)
        };
        let raw = std::fs::read(&path).unwrap();
        let half = raw.len() / 2;
        // The blocks the other way round.
        std::fs::write(&path, [&raw[half..], &raw[..half]].concat()).unwrap();
        assert!(failed(&s, a) && failed(&s, b));
        // One flipped byte in the second.
        let mut flipped = raw.clone();
        *flipped.last_mut().unwrap() ^= 1;
        std::fs::write(&path, flipped).unwrap();
        assert!(!failed(&s, a) && failed(&s, b));
        // Another store, with its own key, over the same bytes.
        let other = Store::create(&d.join("u.bin")).unwrap();
        other.put("hello").unwrap();
        other.seal().unwrap();
        std::fs::write(d.join("u.bin"), &raw).unwrap();
        assert!(failed(&other, a));
        // A reference outside the store.
        let outside = TextRef {
            block: 999,
            start: 0,
            len: 1,
        };
        assert!(failed(&s, outside));
    }
}
