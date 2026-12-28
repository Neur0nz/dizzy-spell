//! Spill files: scratch space on disk for a build that would not fit in its memory allowance.
//!
//! A spill file is a temporary file that holds any number of streams, each a run of records
//! written once, front to back, and read back front to back as many times as needed. A stream
//! is cut into blocks of up to `block` bytes; a record never straddles two blocks, so a reader
//! hands out each record as a slice of the block it has decoded. Each block is compressed in
//! the LZ4 block format when that saves at least an eighth (run files shrink to 0.29-0.38
//! and rows to 0.39-0.61 of their size), and carries a checksum of what was stored, so a block
//! damaged on disk fails the build instead of changing the index.
//!
//! The file is removed as soon as it is made on Unix and is made delete-on-close and
//! temporary on Windows, so a crash leaves nothing behind and Windows keeps it in its cache
//! while there is room. Only the owner reads and writes it, at positions it keeps itself.

use crate::error::BuildError;
use crate::keep_free::Meter;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Raw bytes per block.
pub(crate) const BLOCK: usize = 64 << 10;

/// Bytes in front of each stored block: raw length, stored length (top bit set when the block
/// is stored compressed), and the checksum of the stored bytes.
const HEADER: usize = 16;
const COMPRESSED: u32 = 1 << 31;

/// Where one block of a stream is, as written.
#[derive(Clone, Copy, Debug)]
struct Block {
    at: u64,
    stored: u32,
    raw: u32,
}

/// A stream as written: its blocks in order.
#[derive(Default, Debug)]
pub(crate) struct Stream {
    blocks: Vec<Block>,
    /// Raw bytes in the stream.
    pub(crate) bytes: u64,
}

/// A temporary file of streams.
pub(crate) struct Spill {
    file: File,
    /// Where the next block goes.
    end: u64,
    block: usize,
    lz: Lz4,
    /// The stored form of the block being written.
    out: Vec<u8>,
    /// Blocks written so far, and for tests the number after which every write fails.
    written: usize,
    meter: Meter,
    #[cfg(test)]
    pub(crate) fail_after: Option<usize>,
}

impl Spill {
    /// A new, empty spill file in the folder `dir`, with blocks of `block` raw bytes.
    pub(crate) fn create(dir: &Path, block: usize) -> io::Result<Spill> {
        let file = scratch_file(dir)?;
        Ok(Spill {
            file,
            end: 0,
            block: block.max(1),
            lz: Lz4::default(),
            out: Vec::new(),
            written: 0,
            meter: Meter::new(dir),
            #[cfg(test)]
            fail_after: None,
        })
    }

    /// Bytes written to the file so far.
    pub(crate) fn len(&self) -> u64 {
        self.end
    }

    /// Store one block of `raw` at the end of the file, compressed if `compress` and that
    /// saves enough.
    fn put(&mut self, raw: &[u8], compress: bool) -> io::Result<Block> {
        #[cfg(test)]
        if self.fail_after.is_some_and(|n| self.written >= n) {
            return Err(io::Error::other("a write failed, as the test asked"));
        }
        self.out.clear();
        self.out.resize(HEADER, 0);
        if compress {
            self.lz.compress(raw, &mut self.out);
        }
        let packed = self.out.len() - HEADER;
        let compressed = compress && packed < raw.len() - raw.len() / 8;
        if !compressed {
            self.out.truncate(HEADER);
            self.out.extend_from_slice(raw);
        }
        let stored = (self.out.len() - HEADER) as u32;
        let sum = checksum(&self.out[HEADER..]);
        self.out[0..4].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        let tag = if compressed {
            stored | COMPRESSED
        } else {
            stored
        };
        self.out[4..8].copy_from_slice(&tag.to_le_bytes());
        self.out[8..16].copy_from_slice(&sum.to_le_bytes());
        self.meter.add(self.out.len())?;
        write_all_at(&self.file, &self.out, self.end)?;
        let b = Block {
            at: self.end,
            stored,
            raw: raw.len() as u32,
        };
        self.end += self.out.len() as u64;
        self.written += 1;
        Ok(b)
    }

    /// Read block `b` back into `raw`, using `scratch` for its stored form.
    fn get(&self, b: Block, raw: &mut Vec<u8>, scratch: &mut Vec<u8>) -> Result<(), BuildError> {
        let damaged = |why: &str| BuildError::Damaged(format!("spill file: {why}"));
        scratch.clear();
        scratch.resize(HEADER + b.stored as usize, 0);
        read_exact_at(&self.file, scratch, b.at)
            .map_err(|e| BuildError::Damaged(format!("spill file: {e}")))?;
        let word = |i: usize| u32::from_le_bytes(scratch[i..i + 4].try_into().expect("4 bytes"));
        let raw_len = word(0);
        let tag = word(4);
        let sum = u64::from_le_bytes(scratch[8..16].try_into().expect("8 bytes"));
        if raw_len != b.raw || tag & !COMPRESSED != b.stored {
            return Err(damaged("a block header changed"));
        }
        if checksum(&scratch[HEADER..]) != sum {
            return Err(damaged("a block's checksum does not match"));
        }
        raw.clear();
        if tag & COMPRESSED != 0 {
            raw.reserve(raw_len as usize);
            if !decompress(&scratch[HEADER..], raw, raw_len as usize) {
                return Err(damaged("a block does not decompress"));
            }
        } else {
            raw.extend_from_slice(&scratch[HEADER..]);
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) fn write_all_at(f: &File, buf: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, at)
}

#[cfg(unix)]
pub(crate) fn read_exact_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, at)
}

/// In a browser (WebAssembly) nothing else moves the file's position: there is one thread.
#[cfg(target_family = "wasm")]
pub(crate) fn write_all_at(mut f: &File, buf: &[u8], at: u64) -> io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    f.seek(SeekFrom::Start(at))?;
    f.write_all(buf)
}

#[cfg(target_family = "wasm")]
pub(crate) fn read_exact_at(mut f: &File, buf: &mut [u8], at: u64) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    f.seek(SeekFrom::Start(at))?;
    f.read_exact(buf)
}

#[cfg(windows)]
pub(crate) fn write_all_at(f: &File, mut buf: &[u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match f.seek_write(buf, at) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn read_exact_at(f: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match f.seek_read(buf, at) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// How the names of scratch files begin. On Windows they can be seen while they are open, also
/// in an index's folder, where the store leaves them alone.
pub(crate) const SCRATCH_NAME: &str = "dizzy-spill-";

/// Remove the scratch files a power cut left in `dir`: for a caller that owns the folder and has
/// none open there.
pub fn remove_scratch(dir: &Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if f.file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(SCRATCH_NAME))
        {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// A new temporary file in the folder `dir`, removed at once on Unix and on close on Windows,
/// so that a crash leaves nothing behind.
pub(crate) fn scratch_file(dir: &Path) -> io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // The time as well as the process: a container restarted after a crash may have the
    // same process ID, and on Windows a file left open by a crashed process keeps its name.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = format!(
        "{SCRATCH_NAME}{}-{stamp}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let path = dir.join(name);
    let mut opt = OpenOptions::new();
    opt.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        // Delete on close needs the right to delete.
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const DELETE: u32 = 0x0001_0000;
        opt.access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
            .attributes(FILE_ATTRIBUTE_TEMPORARY)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    let file = opt.open(&path)?;
    #[cfg(not(windows))]
    {
        // The open handle keeps the file; the name is not needed.
        if let Err(e) = std::fs::remove_file(&path) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
    }
    Ok(file)
}

/// A temporary file of raw bytes (`scratch_file`), appended to through a buffer and read at
/// positions once flushed.
pub(crate) struct Scratch {
    file: File,
    /// Bytes on disk.
    end: u64,
    buf: Vec<u8>,
    meter: Meter,
}

impl Scratch {
    pub(crate) fn create(dir: &Path) -> io::Result<Scratch> {
        Ok(Scratch {
            file: scratch_file(dir)?,
            end: 0,
            buf: Vec::new(),
            meter: Meter::new(dir),
        })
    }

    /// Add `b` at the end. The buffer is written out when `b` would not fit in it, and kept
    /// for the next bytes, so a long run of appends reuses one buffer of `BUF` bytes rather
    /// than allocating (and faulting in) a fresh one, and growing it, every `BUF` bytes. A `b`
    /// of `BUF` bytes or more is written as it is, not copied.
    pub(crate) fn append(&mut self, b: &[u8]) -> io::Result<()> {
        const BUF: usize = 1 << 20;
        if !self.buf.is_empty() && self.buf.len() + b.len() > BUF {
            self.write_out()?;
        }
        if b.len() >= BUF {
            self.meter.add(b.len())?;
            write_all_at(&self.file, b, self.end)?;
            self.end += b.len() as u64;
            return Ok(());
        }
        if self.buf.capacity() < BUF {
            self.buf.reserve_exact(BUF);
        }
        self.buf.extend_from_slice(b);
        Ok(())
    }

    /// Put what is buffered on disk; frees the buffer.
    pub(crate) fn flush(&mut self) -> io::Result<()> {
        self.write_out()?;
        self.buf = Vec::new();
        Ok(())
    }

    /// Put what is buffered on disk, keeping the buffer.
    fn write_out(&mut self) -> io::Result<()> {
        self.meter.add(self.buf.len())?;
        write_all_at(&self.file, &self.buf, self.end)?;
        self.end += self.buf.len() as u64;
        self.buf.clear();
        Ok(())
    }

    /// Bytes at `at`, which must be on disk.
    pub(crate) fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<()> {
        debug_assert!(at + buf.len() as u64 <= self.end, "flushed first");
        read_exact_at(&self.file, buf, at)
    }
}

/// Writes one stream: records gathered into blocks, each block stored when full.
#[derive(Default)]
pub(crate) struct Writer {
    raw: Vec<u8>,
    stream: Stream,
    compress: bool,
}

impl Writer {
    /// A writer that compresses its blocks: worth it for names, which shrink to about a third,
    /// and not for rows, whose sizes and times shrink less and cost about as much to
    /// compress as the rest of spilling them.
    pub(crate) fn compressed() -> Writer {
        Writer {
            compress: true,
            ..Writer::default()
        }
    }

    /// Append one record. It goes whole into one block: into this one if it fits, otherwise
    /// into the next (a record larger than a block gets a block of its own).
    pub(crate) fn record(&mut self, spill: &mut Spill, rec: &[u8]) -> io::Result<()> {
        if !self.raw.is_empty() && self.raw.len() + rec.len() > spill.block {
            self.flush(spill)?;
        }
        self.raw.extend_from_slice(rec);
        if self.raw.len() >= spill.block {
            self.flush(spill)?;
        }
        Ok(())
    }

    fn flush(&mut self, spill: &mut Spill) -> io::Result<()> {
        if !self.raw.is_empty() {
            let b = spill.put(&self.raw, self.compress)?;
            self.stream.bytes += self.raw.len() as u64;
            self.stream.blocks.push(b);
            self.raw.clear();
        }
        Ok(())
    }

    /// The stream, with its last block stored.
    pub(crate) fn finish(mut self, spill: &mut Spill) -> io::Result<Stream> {
        self.flush(spill)?;
        Ok(self.stream)
    }
}

/// Reads one stream back, a record at a time.
pub(crate) struct Reader<'s> {
    spill: &'s Spill,
    blocks: &'s [Block],
    raw: Vec<u8>,
    at: usize,
    scratch: Vec<u8>,
}

impl<'s> Reader<'s> {
    pub(crate) fn new(spill: &'s Spill, stream: &'s Stream) -> Reader<'s> {
        Reader {
            spill,
            blocks: &stream.blocks,
            raw: Vec::new(),
            at: 0,
            scratch: Vec::new(),
        }
    }

    /// The next `n` bytes, which must be one record or the start of one, as written; an
    /// error when the stream ends first.
    pub(crate) fn take(&mut self, n: usize) -> Result<&[u8], BuildError> {
        if self.at == self.raw.len() {
            let Some((&b, rest)) = self.blocks.split_first() else {
                return Err(BuildError::Damaged(
                    "spill file: a stream ends early".into(),
                ));
            };
            self.blocks = rest;
            self.spill.get(b, &mut self.raw, &mut self.scratch)?;
            self.at = 0;
        }
        if self.raw.len() - self.at < n {
            return Err(BuildError::Damaged(
                "spill file: a record crosses a block".into(),
            ));
        }
        self.at += n;
        Ok(&self.raw[self.at - n..self.at])
    }

    /// The rest of the record whose start `take` handed out: `n` more bytes in the same block.
    pub(crate) fn more(&mut self, n: usize) -> Result<&[u8], BuildError> {
        if self.raw.len() - self.at < n {
            return Err(BuildError::Damaged(
                "spill file: a record crosses a block".into(),
            ));
        }
        self.at += n;
        Ok(&self.raw[self.at - n..self.at])
    }

    /// Whether every record was read.
    #[cfg(test)]
    pub(crate) fn done(&self) -> bool {
        self.at == self.raw.len() && self.blocks.is_empty()
    }
}

/// A fast checksum of stored bytes: enough to catch a torn or damaged block, not a forged one
/// (nobody but this process writes the file).
fn checksum(b: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (b.len() as u64).wrapping_mul(K);
    let (words, rest) = b.as_chunks::<8>();
    for w in words {
        let v = u64::from_le_bytes(*w);
        h = (h ^ v).wrapping_mul(K).rotate_left(29);
    }
    for &x in rest {
        h = (h ^ x as u64).wrapping_mul(K).rotate_left(29);
    }
    h ^ (h >> 31)
}

/// A greedy compressor to the LZ4 block format, with its hash table kept
/// between blocks.
pub(crate) struct Lz4 {
    table: Vec<u32>,
}

const HASH_BITS: u32 = 14;
/// Literals the format wants at the end of a block, and the end before which a match must
/// start.
const LAST_LITERALS: usize = 5;
const MF_LIMIT: usize = 12;
const MIN_MATCH: usize = 4;

impl Default for Lz4 {
    fn default() -> Lz4 {
        Lz4 {
            table: vec![0; 1 << HASH_BITS],
        }
    }
}

fn push_len(dst: &mut Vec<u8>, mut l: usize) {
    while l >= 255 {
        dst.push(255);
        l -= 255;
    }
    dst.push(l as u8);
}

impl Lz4 {
    /// Append `src` compressed to `dst`.
    pub(crate) fn compress(&mut self, src: &[u8], dst: &mut Vec<u8>) {
        let n = src.len();
        let rd = |i: usize| u32::from_le_bytes(src[i..i + 4].try_into().expect("4 bytes"));
        let hash = |v: u32| (v.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize;
        // Positions are stored plus one, so that 0 means none; clear what an earlier block
        // left.
        self.table.fill(0);
        let mut anchor = 0;
        let mut i = 0;
        let mut misses = 0usize;
        let limit = n.saturating_sub(MF_LIMIT);
        while i < limit {
            let v = rd(i);
            let h = hash(v);
            let c = self.table[h] as usize;
            self.table[h] = i as u32 + 1;
            if c > 0 && i - (c - 1) <= 65_535 && rd(c - 1) == v {
                let c = c - 1;
                let mut m = MIN_MATCH;
                while i + m < n - LAST_LITERALS && src[c + m] == src[i + m] {
                    m += 1;
                }
                let lit = i - anchor;
                let ml = m - MIN_MATCH;
                dst.push(((lit.min(15) as u8) << 4) | ml.min(15) as u8);
                if lit >= 15 {
                    push_len(dst, lit - 15);
                }
                dst.extend_from_slice(&src[anchor..i]);
                dst.extend_from_slice(&((i - c) as u16).to_le_bytes());
                if ml >= 15 {
                    push_len(dst, ml - 15);
                }
                i += m;
                anchor = i;
                misses = 0;
            } else {
                misses += 1;
                i += 1 + (misses >> 6);
            }
        }
        let lit = n - anchor;
        dst.push((lit.min(15) as u8) << 4);
        if lit >= 15 {
            push_len(dst, lit - 15);
        }
        dst.extend_from_slice(&src[anchor..]);
    }
}

/// Append the decompressed form of the LZ4 block `src` to `dst`; false, with `dst` in any
/// state, when `src` is not a block that decodes to exactly `len` bytes.
pub(crate) fn decompress(src: &[u8], dst: &mut Vec<u8>, len: usize) -> bool {
    let start = dst.len();
    let end = start + len;
    let mut i = 0;
    let read_len = |i: &mut usize, mut l: usize| -> Option<usize> {
        if l == 15 {
            loop {
                let b = *src.get(*i)?;
                *i += 1;
                l = l.checked_add(b as usize)?;
                if b != 255 {
                    break;
                }
            }
        }
        Some(l)
    };
    loop {
        let Some(&tok) = src.get(i) else {
            return false;
        };
        i += 1;
        let Some(lit) = read_len(&mut i, (tok >> 4) as usize) else {
            return false;
        };
        let Some(literals) = src.get(i..i.saturating_add(lit)) else {
            return false;
        };
        if dst.len() + lit > end {
            return false;
        }
        dst.extend_from_slice(literals);
        i += lit;
        if i == src.len() {
            return dst.len() == end;
        }
        let Some(off) = src.get(i..i + 2) else {
            return false;
        };
        let off = u16::from_le_bytes([off[0], off[1]]) as usize;
        i += 2;
        let Some(ml) = read_len(&mut i, (tok & 15) as usize) else {
            return false;
        };
        let ml = ml + MIN_MATCH;
        if off == 0 || off > dst.len() - start || dst.len() + ml > end {
            return false;
        }
        let from = dst.len() - off;
        if off >= ml {
            dst.extend_from_within(from..from + ml);
        } else {
            // The match overlaps what it writes: copy in steps of the offset.
            let mut left = ml;
            while left > 0 {
                let step = left.min(off);
                let at = dst.len() - off;
                dst.extend_from_within(at..at + step);
                left -= step;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Appends of any size read back in order, through one buffer of 1 MiB that is kept from
    /// append to append (never grown, moved or let go) until `flush` lets it go.
    #[test]
    fn scratch_keeps_one_buffer_and_reads_back() {
        let mut s = Scratch::create(&std::env::temp_dir()).unwrap();
        let mut want = Vec::new();
        let mut first = None;
        for (i, n) in [3, 1 << 19, (1 << 19) + 1, 7, 1 << 20, 5, (1 << 20) + 3, 1]
            .into_iter()
            .enumerate()
        {
            let b: Vec<u8> = (0..n).map(|k| (k * 31 + i) as u8).collect();
            s.append(&b).unwrap();
            want.extend_from_slice(&b);
            assert_eq!(s.buf.capacity(), 1 << 20, "append {i}");
            assert_eq!(
                *first.get_or_insert(s.buf.as_ptr()),
                s.buf.as_ptr(),
                "append {i}"
            );
        }
        s.flush().unwrap();
        assert_eq!(s.buf.capacity(), 0);
        let mut got = vec![0; want.len()];
        s.read_at(&mut got, 0).unwrap();
        assert!(got == want);
    }

    fn round_trip(src: &[u8]) {
        let mut c = Vec::new();
        Lz4::default().compress(src, &mut c);
        let mut d = Vec::new();
        assert!(decompress(&c, &mut d, src.len()), "decodes");
        assert_eq!(d, src);
    }

    #[test]
    fn compresses_repeats_and_round_trips_edges() {
        for n in 0..40 {
            round_trip(&vec![7u8; n]);
            round_trip(&(0..n as u8).collect::<Vec<_>>());
        }
        let mut c = Vec::new();
        let src: Vec<u8> = b"abcdefgh".iter().copied().cycle().take(10_000).collect();
        Lz4::default().compress(&src, &mut c);
        assert!(c.len() < 200, "{} bytes", c.len());
        round_trip(&src);
    }

    proptest! {
        #![proptest_config(testkit::config(256))]
        #[test]
        fn any_bytes_round_trip(
            parts in proptest::collection::vec(
                (proptest::collection::vec(0u8..4, 0..40), 1usize..30), 0..30),
        ) {
            // Short alphabets and repeated parts, so that matches of every kind occur.
            let mut src = Vec::new();
            for (p, times) in parts {
                for _ in 0..times {
                    src.extend_from_slice(&p);
                }
            }
            round_trip(&src);
        }

        /// Whatever bytes are handed to the decoder, it neither panics nor writes past the
        /// length asked for.
        #[test]
        fn any_input_decodes_safely(src in proptest::collection::vec(proptest::num::u8::ANY, 0..200), len in 0usize..400) {
            let mut d = vec![1, 2, 3];
            if decompress(&src, &mut d, len) {
                prop_assert_eq!(d.len(), 3 + len);
            }
            prop_assert!(d.len() <= 3 + len);
        }

        /// Records written to several interleaved streams read back as written, block size
        /// whatever it is.
        #[test]
        fn streams_read_back_as_written(
            block in 1usize..100,
            recs in proptest::collection::vec(
                (0usize..3, proptest::collection::vec(0u8..3, 1..150)), 0..60),
        ) {
            let mut spill = Spill::create(&std::env::temp_dir(), block).unwrap();
            let mut w: Vec<Writer> = vec![Writer::default(), Writer::compressed(), Writer::compressed()];
            for (s, r) in &recs {
                w[*s].record(&mut spill, r).unwrap();
            }
            let streams: Vec<Stream> = w.into_iter().map(|w| w.finish(&mut spill).unwrap()).collect();
            for (s, stream) in streams.iter().enumerate() {
                let mut r = Reader::new(&spill, stream);
                for (_, rec) in recs.iter().filter(|(t, _)| *t == s) {
                    prop_assert_eq!(r.take(rec.len()).unwrap(), &rec[..]);
                }
                prop_assert!(r.done());
                prop_assert!(r.take(1).is_err());
            }
        }
    }

    #[test]
    fn a_damaged_block_fails_the_read() {
        let mut spill = Spill::create(&std::env::temp_dir(), 64).unwrap();
        let mut w = Writer::compressed();
        for i in 0..100u32 {
            w.record(&mut spill, &i.to_le_bytes()).unwrap();
        }
        let stream = w.finish(&mut spill).unwrap();
        // Flip one stored byte of the second block.
        let at = stream.blocks[1].at + HEADER as u64 + 1;
        let mut b = [0u8];
        read_exact_at(&spill.file, &mut b, at).unwrap();
        write_all_at(&spill.file, &[b[0] ^ 1], at).unwrap();
        let mut r = Reader::new(&spill, &stream);
        let mut failed = false;
        for _ in 0..100 {
            if r.take(4).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed);
    }
}
