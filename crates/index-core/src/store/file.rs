//! The container every saved file except the log uses (format 2): a header page, then the
//! sections, each starting on a 4 KiB page and padded with zeros to a whole page. The header
//! holds a checksum of every data page, seeded with a nonce of the file, so a page is checked
//! when it is first read, and a page from another file or another place does not pass.
//!
//! ```text
//! magic     8 bytes  "DIZZYIX\0"
//! kind      u32      what the file holds
//! format    u32      FORMAT; any other value is discarded, never migrated
//! sections  u32      number of sections
//! reserved  u32      zero
//! nonce     u64      of this file: a hash of its contents, so equal files have equal bytes
//! head      u64      length of the header in bytes, a whole number of pages
//! pages     u64      number of data pages after the header
//! checksum  u64      XXH64 of the header's bytes with this field zero, seeded with the nonce
//! reserved  u64      zero
//! table     sections x (id u32, zero u32, offset u64, length u64)
//! sums      pages x u64: XXH64 of each data page, seeded with `page_seed(nonce, page)`
//! padding   zeros to the end of the header
//! data      each section at its offset, a whole number of pages, the first right after the
//!           header and each after the one before, zero padded
//! ```
//!
//! A file is untrusted input. Reading checks the magic, kind, format and header checksum and
//! the place of every section before any section is handed out, and every page's checksum as
//! the page is read: a page is never handed out unchecked. Nothing read here is used as an
//! index without a further bounds check by its reader. The checksums catch damage, not a file
//! made to pass; for that, opening checks the shape of what it reads (lengths and bounds), and
//! the audit (`store::audit`) checks everything else in the background.

use crate::hash::{page_seed, xxh64, xxh64_seeded, Xxh64};
use crate::source::Source;
use std::io;

pub(crate) const MAGIC: &[u8; 8] = b"DIZZYIX\0";
/// Raised whenever the meaning of any saved byte changes. Files of another format are rebuilt.
pub(crate) const FORMAT: u32 = 2;
/// The unit of placement and checking.
pub(crate) const PAGE: usize = 4096;
pub(crate) const FIXED: usize = 64;
pub(crate) const ENTRY: usize = 24;
/// Where the checksum sits in the header.
pub(crate) const SUM_AT: usize = 48;

/// What a file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum Kind {
    Manifest = 1,
    Names = 2,
    Segment = 3,
    Delta = 4,
    Log = 5,
    Tree = 6,
    /// The tiny profile's file (`tiny`), written beside the store, never named by a manifest.
    Tiny = 7,
}

/// A file being assembled in memory.
pub(crate) struct Builder {
    kind: Kind,
    sections: Vec<(u32, Vec<u8>)>,
}

impl Builder {
    pub(crate) fn new(kind: Kind) -> Builder {
        Builder {
            kind,
            sections: Vec::new(),
        }
    }

    pub(crate) fn bytes(&mut self, id: u32, data: Vec<u8>) -> &mut Builder {
        debug_assert!(
            self.sections.iter().all(|s| s.0 != id),
            "a section is written once"
        );
        self.sections.push((id, data));
        self
    }

    /// `bytes` without the check that no ID is written twice: for crafted files.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn any_bytes(&mut self, id: u32, data: Vec<u8>) -> &mut Builder {
        self.sections.push((id, data));
        self
    }

    pub(crate) fn u32s(&mut self, id: u32, v: &[u32]) -> &mut Builder {
        self.bytes(id, v.iter().flat_map(|x| x.to_le_bytes()).collect())
    }

    pub(crate) fn u64s(&mut self, id: u32, v: &[u64]) -> &mut Builder {
        self.bytes(id, v.iter().flat_map(|x| x.to_le_bytes()).collect())
    }

    /// The whole file.
    pub(crate) fn finish(&self) -> Vec<u8> {
        let mut plan = Plan::new(self.kind);
        for (id, data) in &self.sections {
            // Not `reserve`: a crafted file may hold a section twice.
            plan.sections.push((*id, data.len() as u64));
            plan.job(vec![plan.sections.len() - 1], move |s| s.put(0, data));
        }
        plan.into_vec()
    }
}

/// The length of the header of a file of these sections (ID and length): where its data starts.
pub(crate) fn head_len(sections: &[(u32, u64)]) -> u64 {
    let fixed = (FIXED + sections.len() * ENTRY) as u64;
    (fixed + data_pages(sections) * 8).next_multiple_of(PAGE as u64)
}

fn data_pages(sections: &[(u32, u64)]) -> u64 {
    sections.iter().map(|s| s.1.div_ceil(PAGE as u64)).sum()
}

/// The nonce of a file of these sections, each with a hash of its contents, or several: a hash
/// of what the file holds, so that the same contents always make the same bytes, and files
/// that differ have different nonces.
pub(crate) fn nonce<'a>(
    kind: Kind,
    sections: &[(u32, u64)],
    hashes: impl IntoIterator<Item = &'a [u64]>,
) -> u64 {
    let mut id = Vec::with_capacity(8 + sections.len() * 20);
    id.extend_from_slice(&(kind as u32).to_le_bytes());
    id.extend_from_slice(&(sections.len() as u32).to_le_bytes());
    for (&(sid, len), hashes) in sections.iter().zip(hashes) {
        id.extend_from_slice(&sid.to_le_bytes());
        id.extend_from_slice(&len.to_le_bytes());
        id.extend(hashes.iter().flat_map(|h| h.to_le_bytes()));
    }
    xxh64(&id)
}

/// The header of a file of these sections, which follow it in this order; `sums` holds each
/// data page's checksum (`page_sum`).
pub(crate) fn header(kind: Kind, nonce: u64, sections: &[(u32, u64)], sums: &[u64]) -> Vec<u8> {
    debug_assert_eq!(sums.len() as u64, data_pages(sections));
    let head = head_len(sections);
    let mut h = Vec::with_capacity(head as usize);
    h.extend_from_slice(MAGIC);
    h.extend_from_slice(&(kind as u32).to_le_bytes());
    h.extend_from_slice(&FORMAT.to_le_bytes());
    h.extend_from_slice(&(sections.len() as u32).to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(&nonce.to_le_bytes());
    h.extend_from_slice(&head.to_le_bytes());
    h.extend_from_slice(&(sums.len() as u64).to_le_bytes());
    h.extend_from_slice(&0u64.to_le_bytes()); // the checksum, filled in below
    h.extend_from_slice(&0u64.to_le_bytes());
    let mut at = head;
    for &(sid, len) in sections {
        h.extend_from_slice(&sid.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h.extend_from_slice(&at.to_le_bytes());
        h.extend_from_slice(&len.to_le_bytes());
        at += len.next_multiple_of(PAGE as u64);
    }
    h.extend(sums.iter().flat_map(|s| s.to_le_bytes()));
    h.resize(head as usize, 0);
    let sum = xxh64_seeded(&h, nonce);
    h[SUM_AT..SUM_AT + 8].copy_from_slice(&sum.to_le_bytes());
    h
}

/// The checksum of data page `p` of the file with this nonce.
pub(crate) fn page_sum(nonce: u64, p: u64, page: &[u8]) -> u64 {
    xxh64_seeded(page, page_seed(nonce, p))
}

/// Where a streamed file goes: positioned writes, and reads of what was written (for the page
/// checksums, which need the file's nonce, known only once every section is written).
pub(crate) trait Out {
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()>;
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl Out for Vec<u8> {
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        let (a, b) = (at as usize, at as usize + data.len());
        if self.len() < b {
            self.resize(b, 0);
        }
        self[a..b].copy_from_slice(data);
        Ok(())
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let a = at as usize;
        let src = self
            .get(a..a + buf.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

impl Out for std::fs::File {
    fn write_at(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        self.seek(SeekFrom::Start(at))?;
        self.write_all(data)
    }

    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        self.seek(SeekFrom::Start(at))?;
        self.read_exact(buf)
    }
}

/// Bytes a section holds back before writing them out.
const SECTION_BUF: usize = 256 << 10;

/// A section being written: where it goes, what is written of it and its running checksum.
pub(crate) struct Section {
    id: u32,
    at: u64,
    len: u64,
    /// Bytes handed in so far.
    put: u64,
    /// Of them, bytes written out.
    out: u64,
    sum: Xxh64,
    buf: Vec<u8>,
}

/// The sections of one job of a `Plan`, written as the job makes them.
pub(crate) struct Sink<'o> {
    out: &'o mut dyn Out,
    secs: Vec<Section>,
}

impl Sink<'_> {
    /// Add `data` to the job's `k`th section.
    pub(crate) fn put(&mut self, k: usize, data: &[u8]) -> io::Result<()> {
        let s = &mut self.secs[k];
        s.put += data.len() as u64;
        if s.put > s.len {
            return Err(io::Error::other(format!(
                "section {} is longer than planned",
                s.id
            )));
        }
        s.sum.update(data);
        if s.buf.len() + data.len() > SECTION_BUF {
            Sink::flush(self.out, s)?;
            if data.len() >= SECTION_BUF {
                self.out.write_at(s.at + s.out, data)?;
                s.out += data.len() as u64;
                return Ok(());
            }
        }
        s.buf.extend_from_slice(data);
        Ok(())
    }

    pub(crate) fn put_u32s(&mut self, k: usize, v: &[u32]) -> io::Result<()> {
        let mut b = Vec::with_capacity(SECTION_BUF.min(v.len() * 4));
        for c in v.chunks(SECTION_BUF / 4) {
            b.clear();
            b.extend(c.iter().flat_map(|x| x.to_le_bytes()));
            self.put(k, &b)?;
        }
        Ok(())
    }

    pub(crate) fn put_u64s(&mut self, k: usize, v: &[u64]) -> io::Result<()> {
        let mut b = Vec::with_capacity(SECTION_BUF.min(v.len() * 8));
        for c in v.chunks(SECTION_BUF / 8) {
            b.clear();
            b.extend(c.iter().flat_map(|x| x.to_le_bytes()));
            self.put(k, &b)?;
        }
        Ok(())
    }

    /// Add the values of `it` to the `k`th section as little-endian u32s.
    pub(crate) fn put_u32_iter(
        &mut self,
        k: usize,
        it: impl IntoIterator<Item = u32>,
    ) -> io::Result<()> {
        let mut b = Vec::with_capacity(SECTION_BUF);
        for x in it {
            b.extend_from_slice(&x.to_le_bytes());
            if b.len() >= SECTION_BUF {
                self.put(k, &b)?;
                b.clear();
            }
        }
        self.put(k, &b)
    }

    /// As `put_u32_iter`, for u64s.
    pub(crate) fn put_u64_iter(
        &mut self,
        k: usize,
        it: impl IntoIterator<Item = u64>,
    ) -> io::Result<()> {
        let mut b = Vec::with_capacity(SECTION_BUF);
        for x in it {
            b.extend_from_slice(&x.to_le_bytes());
            if b.len() >= SECTION_BUF {
                self.put(k, &b)?;
                b.clear();
            }
        }
        self.put(k, &b)
    }

    fn flush(out: &mut dyn Out, s: &mut Section) -> io::Result<()> {
        if !s.buf.is_empty() {
            out.write_at(s.at + s.out, &s.buf)?;
            s.out += s.buf.len() as u64;
            s.buf.clear();
        }
        Ok(())
    }

    /// Write out what is held, and the zeros after the section to its page's end; the
    /// section's checksum.
    fn close(out: &mut dyn Out, mut s: Section) -> io::Result<u64> {
        if s.put != s.len {
            return Err(io::Error::other(format!(
                "section {} is shorter than planned",
                s.id
            )));
        }
        let pad = (s.len.next_multiple_of(PAGE as u64) - s.len) as usize;
        s.buf.resize(s.buf.len() + pad, 0);
        Sink::flush(out, &mut s)?;
        Ok(s.sum.finish())
    }
}

type Job<'a> = (
    Vec<usize>,
    Box<dyn FnOnce(&mut Sink<'_>) -> io::Result<()> + 'a>,
);

/// A file written section by section as each is made, to an `Out`, instead of assembled in
/// memory as `Builder` does, while holding a buffer per section being written.
/// Every section's length is given when it is planned, so that the header's length and every
/// section's place are known before any is written; a job then makes one or more sections
/// (several when one pass over the data makes them all, as the names, their starts and the
/// rank table from compressed pages), in any order.
pub(crate) struct Plan<'a> {
    kind: Kind,
    sections: Vec<(u32, u64)>,
    jobs: Vec<Job<'a>>,
}

impl<'a> Plan<'a> {
    pub(crate) fn new(kind: Kind) -> Plan<'a> {
        Plan {
            kind,
            sections: Vec::new(),
            jobs: Vec::new(),
        }
    }

    /// Plan section `id` of `len` bytes, next in the file, for a job to write: its slot.
    pub(crate) fn reserve(&mut self, id: u32, len: u64) -> usize {
        debug_assert!(
            self.sections.iter().all(|s| s.0 != id),
            "a section is written once"
        );
        self.sections.push((id, len));
        self.sections.len() - 1
    }

    /// A job writing the sections of `slots`, which `f` calls `0..slots.len()`.
    pub(crate) fn job(
        &mut self,
        slots: Vec<usize>,
        f: impl FnOnce(&mut Sink<'_>) -> io::Result<()> + 'a,
    ) -> &mut Plan<'a> {
        self.jobs.push((slots, Box::new(f)));
        self
    }

    /// Section `id` of `len` bytes, made by `f`.
    pub(crate) fn made(
        &mut self,
        id: u32,
        len: u64,
        f: impl FnOnce(&mut Sink<'_>) -> io::Result<()> + 'a,
    ) -> &mut Plan<'a> {
        let slot = self.reserve(id, len);
        self.job(vec![slot], f)
    }

    pub(crate) fn bytes(&mut self, id: u32, data: &'a [u8]) -> &mut Plan<'a> {
        self.made(id, data.len() as u64, move |s| s.put(0, data))
    }

    pub(crate) fn owned(&mut self, id: u32, data: Vec<u8>) -> &mut Plan<'a> {
        self.made(id, data.len() as u64, move |s| s.put(0, &data))
    }

    pub(crate) fn u32s(&mut self, id: u32, v: &'a [u32]) -> &mut Plan<'a> {
        self.made(id, v.len() as u64 * 4, move |s| s.put_u32s(0, v))
    }

    pub(crate) fn u64s(&mut self, id: u32, v: &'a [u64]) -> &mut Plan<'a> {
        self.made(id, v.len() as u64 * 8, move |s| s.put_u64s(0, v))
    }

    /// Section `id` of the `n` values of `it`, as u32s.
    pub(crate) fn u32_iter(
        &mut self,
        id: u32,
        n: usize,
        it: impl IntoIterator<Item = u32> + 'a,
    ) -> &mut Plan<'a> {
        self.made(id, n as u64 * 4, move |s| s.put_u32_iter(0, it))
    }

    /// Section `id` of the `n` values of `it`, as u64s.
    pub(crate) fn u64_iter(
        &mut self,
        id: u32,
        n: usize,
        it: impl IntoIterator<Item = u64> + 'a,
    ) -> &mut Plan<'a> {
        self.made(id, n as u64 * 8, move |s| s.put_u64_iter(0, it))
    }

    /// Write the whole file to `out`, which starts empty.
    pub(crate) fn write(self, out: &mut dyn Out) -> io::Result<()> {
        let head = head_len(&self.sections);
        let mut place = Vec::with_capacity(self.sections.len());
        let mut at = head;
        for &(_, len) in &self.sections {
            place.push(at);
            at += len.next_multiple_of(PAGE as u64);
        }
        let mut sums: Vec<Option<u64>> = vec![None; self.sections.len()];
        for (slots, f) in self.jobs {
            let secs = slots
                .iter()
                .map(|&k| {
                    debug_assert!(sums[k].is_none(), "a section is written by one job");
                    let (id, len) = self.sections[k];
                    Section {
                        id,
                        at: place[k],
                        len,
                        put: 0,
                        out: 0,
                        sum: Xxh64::new(0),
                        buf: Vec::with_capacity(SECTION_BUF.min(len as usize + PAGE)),
                    }
                })
                .collect();
            let mut sink = Sink { out, secs };
            f(&mut sink)?;
            let Sink { out: o, secs } = sink;
            for (s, &k) in secs.into_iter().zip(&slots) {
                sums[k] = Some(Sink::close(o, s)?);
            }
        }
        let mut hashes = Vec::with_capacity(sums.len());
        for (s, sum) in self.sections.iter().zip(&sums) {
            hashes
                .push(sum.ok_or_else(|| io::Error::other(format!("section {} not written", s.0)))?);
        }
        let nonce = nonce(self.kind, &self.sections, hashes.chunks(1));
        let pages = data_pages(&self.sections);
        let mut sums = Vec::with_capacity(pages as usize);
        // The page checksums are seeded with the nonce: read the data back to make them.
        let mut buf = vec![0u8; PAGE * 256];
        let mut p = 0u64;
        while p < pages {
            let k = (pages - p).min(256) as usize;
            let chunk = &mut buf[..k * PAGE];
            out.read_at(head + p * PAGE as u64, chunk)?;
            for page in chunk.as_chunks::<PAGE>().0 {
                sums.push(page_sum(nonce, p, page));
                p += 1;
            }
        }
        out.write_at(0, &header(self.kind, nonce, &self.sections, &sums))
    }

    /// The whole file in memory.
    pub(crate) fn into_vec(self) -> Vec<u8> {
        let mut v = Vec::new();
        self.write(&mut v).expect("writes to memory");
        v
    }
}

/// Why a file was not read.
pub(crate) type Bad = String;

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"))
}

fn dword(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"))
}

/// Whether `file` was written by a version with another `FORMAT`, in words.
pub(crate) fn other_format(file: &[u8]) -> Option<String> {
    let ours = file.len() >= FIXED && &file[..8] == MAGIC;
    let format = ours.then(|| word(file, 12)).filter(|&f| f != FORMAT)?;
    Some(format!("format {format} where {FORMAT} was expected"))
}

/// A header read and checked: where every section is and every data page's checksum.
struct Head {
    nonce: u64,
    head: u64,
    /// `(id, offset, length)`, in file order.
    table: Vec<(u32, u64, u64)>,
    sums: Vec<u64>,
}

impl Head {
    /// The header length a file claims, from its first `FIXED` bytes, checked against what
    /// the file can hold: the most that must be read before the header can be checked.
    fn length(fixed: &[u8], kind: Kind, file_len: u64) -> Result<usize, Bad> {
        if fixed.len() < FIXED || &fixed[..8] != MAGIC {
            return Err("not an index file".into());
        }
        if word(fixed, 8) != kind as u32 {
            return Err(format!(
                "a file of kind {} where {kind:?} was expected",
                word(fixed, 8)
            ));
        }
        if let Some(why) = other_format(fixed) {
            return Err(why);
        }
        let head = dword(fixed, 32);
        if head < FIXED as u64 || !head.is_multiple_of(PAGE as u64) || head > file_len {
            return Err("the header's length is out of range".into());
        }
        Ok(head as usize)
    }

    /// Check a whole header, of a file `file_len` bytes long.
    fn parse(h: &[u8], file_len: u64) -> Result<Head, Bad> {
        let n = word(h, 16) as usize;
        let nonce = dword(h, 24);
        let head = h.len() as u64;
        let pages = dword(h, 40);
        let fits = n
            .checked_mul(ENTRY)
            .and_then(|t| t.checked_add(FIXED))
            .and_then(|t| {
                (pages as usize)
                    .checked_mul(8)
                    .and_then(|s| s.checked_add(t))
            })
            .is_some_and(|end| end as u64 <= head);
        if !fits
            || pages
                .checked_mul(PAGE as u64)
                .and_then(|d| d.checked_add(head))
                != Some(file_len)
        {
            return Err("the header does not describe the file's length".into());
        }
        let mut copy = h.to_vec();
        copy[SUM_AT..SUM_AT + 8].fill(0);
        if word(h, 20) != 0 || dword(h, 56) != 0 || xxh64_seeded(&copy, nonce) != dword(h, SUM_AT) {
            return Err("the header checksum fails".into());
        }
        let mut table = Vec::with_capacity(n);
        // Sections follow the header in order, each a whole number of pages, and the file ends
        // with the last: every page of the file belongs to exactly one section.
        let mut at = head;
        for k in 0..n {
            let e = &h[FIXED + k * ENTRY..FIXED + (k + 1) * ENTRY];
            let (id, zero, off, len) = (word(e, 0), word(e, 4), dword(e, 8), dword(e, 16));
            let end = off
                .checked_add(len)
                .filter(|&end| zero == 0 && off == at && end <= file_len)
                .ok_or_else(|| format!("section {id} is not where it belongs"))?;
            at = end.next_multiple_of(PAGE as u64);
            if table.iter().any(|s: &(u32, u64, u64)| s.0 == id) {
                return Err(format!("section {id} appears twice"));
            }
            table.push((id, off, len));
        }
        if at != file_len {
            return Err("the file is longer than its sections".into());
        }
        let sums_at = FIXED + n * ENTRY;
        let sums = (0..pages as usize)
            .map(|p| dword(h, sums_at + p * 8))
            .collect();
        if h[sums_at + pages as usize * 8..].iter().any(|&b| b != 0) {
            return Err("the header's padding is damaged".into());
        }
        Ok(Head {
            nonce,
            head,
            table,
            sums,
        })
    }

    /// Check whole pages read from offset `at`: each page's checksum.
    fn check_pages(&self, at: u64, bytes: &[u8]) -> Result<(), Bad> {
        debug_assert!(
            bytes.len().is_multiple_of(PAGE) && (at - self.head).is_multiple_of(PAGE as u64)
        );
        let first = (at - self.head) / PAGE as u64;
        for (k, page) in bytes.as_chunks::<PAGE>().0.iter().enumerate() {
            let p = first + k as u64;
            if xxh64_seeded(page, page_seed(self.nonce, p)) != self.sums[p as usize] {
                return Err(format!("page {p}'s checksum fails"));
            }
        }
        Ok(())
    }

    fn find(&self, id: u32) -> Option<usize> {
        self.table.iter().position(|s| s.0 == id)
    }
}

/// A file read and checked whole: its sections, by ID, borrowed from the file's bytes. For the
/// small files (the manifest, the delta), and for tests and the fuzzer.
pub(crate) struct Parsed<'a> {
    sections: Vec<(u32, &'a [u8])>,
}

impl<'a> Parsed<'a> {
    /// Check `file` and split it into sections. Every failure is a description, never a panic.
    pub(crate) fn parse(file: &'a [u8], kind: Kind) -> Result<Parsed<'a>, Bad> {
        let head = Head::length(file, kind, file.len() as u64)?;
        let h = Head::parse(&file[..head], file.len() as u64)?;
        h.check_pages(h.head, &file[head..])?;
        let mut sections = Vec::with_capacity(h.table.len());
        for &(id, off, len) in &h.table {
            let (a, b) = (off as usize, (off + len) as usize);
            if file[b..b.next_multiple_of(PAGE)].iter().any(|&x| x != 0) {
                return Err(format!("section {id}'s padding is damaged"));
            }
            sections.push((id, &file[a..b]));
        }
        Ok(Parsed { sections })
    }

    /// Every section, in file order.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn sections(&self) -> &[(u32, &'a [u8])] {
        &self.sections
    }

    /// Whether the file has a section with this ID.
    pub(crate) fn has(&self, id: u32) -> bool {
        self.sections.iter().any(|s| s.0 == id)
    }

    /// The bytes of a section.
    pub(crate) fn bytes(&self, id: u32) -> Result<&'a [u8], Bad> {
        self.sections
            .iter()
            .find(|s| s.0 == id)
            .map(|s| s.1)
            .ok_or_else(|| format!("section {id} is missing"))
    }

    pub(crate) fn u32s(&self, id: u32) -> Result<Vec<u32>, Bad> {
        let b = self.bytes(id)?;
        let mut out = Vec::new();
        push_u32s(id, b, &mut out)?;
        Ok(out)
    }

    pub(crate) fn u64s(&self, id: u32) -> Result<Vec<u64>, Bad> {
        let b = self.bytes(id)?;
        let mut out = Vec::new();
        push_u64s(id, b, &mut out)?;
        Ok(out)
    }
}

fn push_u32s(id: u32, b: &[u8], out: &mut Vec<u32>) -> Result<(), Bad> {
    if !b.len().is_multiple_of(4) {
        return Err(format!(
            "section {id} is not a whole number of 4-byte values"
        ));
    }
    out.extend(b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)));
    Ok(())
}

fn push_u64s(id: u32, b: &[u8], out: &mut Vec<u64>) -> Result<(), Bad> {
    if !b.len().is_multiple_of(8) {
        return Err(format!(
            "section {id} is not a whole number of 8-byte values"
        ));
    }
    out.extend(b.as_chunks::<8>().0.iter().map(|c| u64::from_le_bytes(*c)));
    Ok(())
}

/// Appends the little-endian values of a section's bytes to a buffer.
type Push<T> = fn(u32, &[u8], &mut Vec<T>) -> Result<(), Bad>;

/// Pages read and converted at a time by `Reader`'s typed reads.
const CHUNK_PAGES: usize = 64;

/// A file read section by section through positioned reads, each page checked as it is read,
/// so that reading holds no copy of the file: each section goes straight into a buffer of its
/// final size. Reading a section twice reads and checks it twice.
pub(crate) struct Reader {
    src: Box<dyn Source>,
    head: Head,
    /// Whether each section has been read (and so its pages checked).
    read: Vec<bool>,
    /// Sections left on disk (`place`): a sequential read stops short of them.
    placed: Vec<bool>,
    /// For a file on a hard drive (`sequential`), bytes read ahead in one long read, as
    /// (offset in the file, bytes).
    ahead: Option<(u64, Vec<u8>)>,
}

/// How far a sequential reader reads ahead in one read. A hard drive reads about 1.2 MB in the
/// time of one seek (8 ms at 150 MB/s), so reads this long spend under 4% of their time
/// seeking; a segment file (about 18 MB at 20M entries) is read in one.
const AHEAD: usize = 32 << 20;

fn io_bad(e: std::io::Error) -> Bad {
    format!("the file could not be read: {e}")
}

impl Reader {
    /// Read and check the header of a file of `kind`.
    pub(crate) fn open(src: Box<dyn Source>, kind: Kind) -> Result<Reader, Bad> {
        let len = src.len();
        let mut fixed = [0u8; FIXED];
        if len < FIXED as u64 {
            return Err("not an index file".into());
        }
        src.read_at(0, &mut fixed).map_err(io_bad)?;
        let head = Head::length(&fixed, kind, len)?;
        let mut h = vec![0u8; head];
        h[..FIXED].copy_from_slice(&fixed);
        // On from where the first read ended, so that a disk reads the two as one stream.
        src.read_at(FIXED as u64, &mut h[FIXED..]).map_err(io_bad)?;
        let head = Head::parse(&h, len)?;
        let read = vec![false; head.table.len()];
        let placed = read.clone();
        Ok(Reader {
            src,
            head,
            read,
            placed,
            ahead: None,
        })
    }

    /// Read the file in long reads from here on, for a file on a hard drive: a read that
    /// misses what was read ahead reads on to `AHEAD` bytes (stopping before any section left
    /// on disk with `place`), so the readers' many small reads, in whatever order, cost a few
    /// long ones. Sections placed are best placed before the first read.
    pub(crate) fn sequential(&mut self) {
        self.ahead = Some((0, Vec::new()));
    }

    /// Fill `buf` from offset `at`, from what was read ahead when the reader is sequential.
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> Result<(), Bad> {
        let Some((from, ahead)) = &mut self.ahead else {
            return self.src.read_at(at, buf).map_err(io_bad);
        };
        let end = at + buf.len() as u64;
        if at >= *from && end <= *from + ahead.len() as u64 {
            let a = (at - *from) as usize;
            buf.copy_from_slice(&ahead[a..a + buf.len()]);
            return Ok(());
        }
        if buf.len() >= AHEAD {
            // Long enough on its own: straight into place, no copy.
            ahead.clear();
            return self.src.read_at(at, buf).map_err(io_bad);
        }
        // Read on from `at` to the first placed section after the request, the end of the
        // file, or `AHEAD` bytes.
        let mut stop = (at + AHEAD as u64).min(self.src.len()).max(end);
        for (k, &(_, off, _)) in self.head.table.iter().enumerate() {
            if self.placed[k] && off >= end {
                stop = stop.min(off);
                break;
            }
        }
        ahead.clear();
        ahead.resize((stop - at) as usize, 0);
        *from = at;
        if let Err(e) = self.src.read_at(at, ahead) {
            ahead.clear();
            return Err(io_bad(e));
        }
        buf.copy_from_slice(&ahead[..buf.len()]);
        Ok(())
    }

    pub(crate) fn has(&self, id: u32) -> bool {
        self.head.find(id).is_some()
    }

    /// The length in bytes of section `id`, if the file has it, leaving it unread.
    pub(crate) fn len_of(&self, id: u32) -> Option<u64> {
        self.head.find(id).map(|k| self.head.table[k].2)
    }

    fn section(&mut self, id: u32) -> Result<(u64, u64), Bad> {
        let k = self
            .head
            .find(id)
            .ok_or_else(|| format!("section {id} is missing"))?;
        self.read[k] = true;
        Ok((self.head.table[k].1, self.head.table[k].2))
    }

    /// Read `len` bytes at `off` (a section's) into the end of `out`, through its zero padding,
    /// checking every page; `out` ends with exactly the section's bytes. `spare` more bytes are
    /// reserved, so that a caller that pads the buffer does not make it grow.
    fn read_into(
        &mut self,
        id: u32,
        off: u64,
        len: u64,
        out: &mut Vec<u8>,
        spare: usize,
    ) -> Result<(), Bad> {
        let (len, padded) = (len as usize, (len as usize).next_multiple_of(PAGE));
        let start = out.len();
        out.reserve_exact((padded + spare).max(len + spare));
        out.resize(start + padded, 0);
        self.read_at(off, &mut out[start..])?;
        self.head.check_pages(off, &out[start..])?;
        if out[start + len..].iter().any(|&b| b != 0) {
            return Err(format!("section {id}'s padding is damaged"));
        }
        out.truncate(start + len);
        Ok(())
    }

    /// The bytes of a section, in a buffer with room for `spare` more.
    pub(crate) fn bytes_with(&mut self, id: u32, spare: usize) -> Result<Vec<u8>, Bad> {
        let (off, len) = self.section(id)?;
        let mut out = Vec::new();
        self.read_into(id, off, len, &mut out, spare)?;
        Ok(out)
    }

    pub(crate) fn bytes(&mut self, id: u32) -> Result<Vec<u8>, Bad> {
        self.bytes_with(id, 0)
    }

    /// A section of little-endian values, read a few pages at a time.
    fn values<T>(&mut self, id: u32, size: usize, push: Push<T>) -> Result<Vec<T>, Bad> {
        let (off, len) = self.section(id)?;
        if len % size as u64 != 0 {
            return Err(format!(
                "section {id} is not a whole number of {size}-byte values"
            ));
        }
        let mut out = Vec::with_capacity((len / size as u64) as usize);
        let mut buf = Vec::with_capacity(CHUNK_PAGES * PAGE);
        let mut at = 0u64;
        while at < len {
            let n = (len - at).min((CHUNK_PAGES * PAGE) as u64);
            buf.clear();
            self.read_into(id, off + at, n, &mut buf, 0)?;
            push(id, &buf, &mut out)?;
            at += n;
        }
        Ok(out)
    }

    pub(crate) fn u32s(&mut self, id: u32) -> Result<Vec<u32>, Bad> {
        self.values(id, 4, push_u32s)
    }

    pub(crate) fn u64s(&mut self, id: u32) -> Result<Vec<u64>, Bad> {
        self.values(id, 8, push_u64s)
    }

    /// Where section `id` starts in the file and its length in bytes, leaving it unread: for
    /// a section read through the pager (`finish_paged`).
    pub(crate) fn place(&mut self, id: u32) -> Result<(u64, u64), Bad> {
        if let Some(k) = self.head.find(id) {
            self.placed[k] = true;
        }
        self.section(id)
    }

    /// `finish`, except for the sections whose place was taken (`place`), which stay on disk:
    /// their pages are checked as the pager reads them. Hands the file to the pager.
    pub(crate) fn finish_paged(
        self,
        pager: &crate::pager::Pager,
    ) -> Result<std::sync::Arc<crate::pager::PagedFile>, Bad> {
        let mut me = self;
        me.check_unread()?;
        let Reader { src, head, .. } = me;
        Ok(crate::pager::PagedFile::new(
            pager, src, head.nonce, head.head, head.sums,
        ))
    }

    /// Check every page of the sections not read yet, so that a damaged page anywhere in the
    /// file is found even in a section its reader does not want.
    pub(crate) fn finish(mut self) -> Result<(), Bad> {
        self.check_unread()
    }

    fn check_unread(&mut self) -> Result<(), Bad> {
        for k in 0..self.head.table.len() {
            if !self.read[k] {
                let (id, off, len) = self.head.table[k];
                let mut sink = Vec::new();
                let mut at = 0u64;
                while at < len {
                    let n = (len - at).min((CHUNK_PAGES * PAGE) as u64);
                    sink.clear();
                    self.read_into(id, off + at, n, &mut sink, 0)?;
                    at += n;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        Builder::new(Kind::Segment)
            .u32s(1, &[1, 2, 3])
            .bytes(2, b"hello".to_vec())
            .u64s(7, &[u64::MAX])
            .bytes(9, Vec::new())
            .bytes(3, (0..5000u32).map(|i| i as u8).collect())
            .finish()
    }

    #[test]
    fn a_file_is_the_same_however_its_sections_are_handed_over() {
        let big: Vec<u8> = (0..(SECTION_BUF * 2 + 77) as u32)
            .map(|i| (i * 7) as u8)
            .collect();
        let words: Vec<u32> = (0..100_000).collect();
        let longs: Vec<u64> = (0..3000).map(|i| i * 0x0101_0101).collect();
        let built = Builder::new(Kind::Names)
            .u32s(1, &[1, 2, 3])
            .bytes(2, b"hello".to_vec())
            .bytes(9, Vec::new())
            .bytes(3, big.clone())
            .u32s(4, &words)
            .u64s(5, &longs)
            .u32s(6, &words[..9])
            .finish();
        let mut plan = Plan::new(Kind::Names);
        plan.u32_iter(1, 3, [1, 2, 3])
            .owned(2, b"hello".to_vec())
            .bytes(9, &[]);
        // Two sections made in one pass, written after the one planned behind them.
        let a = plan.reserve(3, big.len() as u64);
        let b = plan.reserve(4, words.len() as u64 * 4);
        plan.u64_iter(5, longs.len(), longs.iter().copied());
        plan.u32s(6, &words[..9]);
        plan.job(vec![b, a], |s| {
            for (c, w) in big.chunks(1000).zip(words.chunks(1)) {
                s.put(1, c)?;
                s.put_u32s(0, w)?;
            }
            s.put_u32s(0, &words[big.len().div_ceil(1000)..])
        });
        assert_eq!(plan.into_vec(), built);
        assert_eq!(
            Plan::new(Kind::Tree).into_vec(),
            Builder::new(Kind::Tree).finish()
        );
        let mut short = Plan::new(Kind::Tree);
        short.made(1, 8, |s| s.put(0, b"1234"));
        assert!(short.write(&mut Vec::new()).is_err());
        let mut long = Plan::new(Kind::Tree);
        long.made(1, 2, |s| s.put(0, b"1234"));
        assert!(long.write(&mut Vec::new()).is_err());
    }

    #[test]
    fn round_trip() {
        let f = sample();
        assert_eq!(f.len() % PAGE, 0);
        let p = Parsed::parse(&f, Kind::Segment).unwrap();
        assert_eq!(p.u32s(1).unwrap(), vec![1, 2, 3]);
        assert_eq!(p.bytes(2).unwrap(), b"hello");
        assert_eq!(p.u64s(7).unwrap(), vec![u64::MAX]);
        assert_eq!(p.bytes(9).unwrap(), b"");
        assert_eq!(p.bytes(3).unwrap().len(), 5000);
        assert!(p.bytes(4).is_err());
        assert!(p.u32s(2).is_err(), "5 bytes are not u32s");
        assert!(Parsed::parse(&sample(), Kind::Names).is_err());
        assert_eq!(f, sample(), "the same contents make the same bytes");
    }

    #[test]
    fn the_reader_reads_what_the_parse_reads() {
        let f = sample();
        let mut r = Reader::open(Box::new(f.clone()), Kind::Segment).unwrap();
        assert_eq!(r.u32s(1).unwrap(), vec![1, 2, 3]);
        assert_eq!(r.bytes(2).unwrap(), b"hello");
        assert_eq!(
            r.bytes_with(3, 100).unwrap(),
            Parsed::parse(&f, Kind::Segment).unwrap().bytes(3).unwrap()
        );
        assert!(r.u64s(2).is_err());
        assert!(r.has(7) && !r.has(4));
        r.finish().unwrap();
    }

    #[test]
    fn every_section_starts_on_a_page() {
        let f = sample();
        let p = Parsed::parse(&f, Kind::Segment).unwrap();
        for (_, s) in p.sections() {
            let at = s.as_ptr() as usize - f.as_ptr() as usize;
            assert_eq!(at % PAGE, 0);
        }
    }

    /// The bytes of a file a damaged copy must be refused for: every byte of the header and,
    /// in each data page, its first and last bytes and a few between.
    fn probes(f: &[u8]) -> Vec<usize> {
        let head = dword(f, 32) as usize;
        let mut v: Vec<usize> = (0..head).collect();
        for p in (head..f.len()).step_by(PAGE) {
            v.extend([p, p + 1, p + 7, p + 1000, p + PAGE - 1]);
        }
        v
    }

    #[test]
    fn every_flipped_bit_and_every_truncation_is_refused() {
        let f = sample();
        for i in probes(&f) {
            for bit in 0..8 {
                let mut g = f.clone();
                g[i] ^= 1 << bit;
                assert!(
                    Parsed::parse(&g, Kind::Segment).is_err(),
                    "byte {i} bit {bit} went unnoticed"
                );
                let reader = Reader::open(Box::new(g), Kind::Segment).and_then(|r| r.finish());
                assert!(
                    reader.is_err(),
                    "byte {i} bit {bit} went unnoticed by the reader"
                );
            }
        }
        for n in (0..f.len()).step_by(97).chain([f.len() - 1]) {
            assert!(Parsed::parse(&f[..n], Kind::Segment).is_err(), "cut at {n}");
            assert!(Reader::open(Box::new(f[..n].to_vec()), Kind::Segment).is_err());
        }
        let mut longer = f.clone();
        longer.push(0);
        assert!(Parsed::parse(&longer, Kind::Segment).is_err());
    }

    #[test]
    fn a_page_in_another_place_is_refused() {
        let f = sample();
        // Swap the last two data pages.
        let mut g = f.clone();
        let (a, b) = (f.len() - 2 * PAGE, f.len() - PAGE);
        g[a..b].copy_from_slice(&f[b..]);
        g[b..].copy_from_slice(&f[a..b]);
        assert!(Parsed::parse(&g, Kind::Segment).is_err());
        // Two pages with the same contents still check under the seed of their own place.
        let same = Builder::new(Kind::Segment)
            .bytes(1, vec![7; 2 * PAGE])
            .finish();
        let head = dword(&same, 32) as usize;
        let sums = FIXED + ENTRY;
        assert_ne!(same[sums..sums + 8], same[sums + 8..sums + 16]);
        assert!(Parsed::parse(&same, Kind::Segment).is_ok());
        assert_eq!(same.len(), head + 2 * PAGE);
        let other = Builder::new(Kind::Segment)
            .bytes(1, vec![8; 2 * PAGE])
            .finish();
        assert_ne!(
            dword(&same, 24),
            dword(&other, 24),
            "different files have different nonces"
        );
    }
}
