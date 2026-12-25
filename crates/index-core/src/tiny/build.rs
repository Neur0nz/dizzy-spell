//! Writing the tiny file.
//!
//! One pass over the folders of a `Source` in depth-first order writes the rows in tree order
//! and the folder paths, and sends each row to its name's list and to each sorted copy, and
//! each folder's record, through external sorts (`sort`). A pass over the names in order then
//! writes the lists, the name pages and their grams, and scatters each row's name by row;
//! the gram directory, the blocks of names in tree order with their grams, and the sorted
//! copies follow. Each large section streams into a temporary file of its own (or a vector, for a
//! file kept in memory), hashing its pages as they fill, and the container is assembled from
//! them at the end.
//!
//! Besides what the source holds, the writing holds about the grant it is given: the sorts
//! and the gram table write runs into the file's folder when they would hold more.

use super::format::*;
use super::pack::{Packer, MAX_COLS};
use super::sort::{Grams, Sorter, Temp};
use super::worker::Worker;
use crate::attr::bias;
use crate::attr::{Attr, AttrSet, Attrs};
use crate::base::ROOT;
use crate::classes::class_of_name;
use crate::fold::{fold_byte, fold_name, Fold, SEP};
use crate::hash::xxh64;
use crate::keep_free::Metered;
use crate::phases::phase;
use crate::snapshot::Snapshot;
use crate::store::container::{self, Kind};
use crate::tree::FolderId;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The path of a file only this write uses, removed when dropped: a write that fails leaves
/// nothing behind (on a full drive, the room it took).
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Where a section's bytes go while it is written.
enum Store {
    Mem(Vec<u8>),
    File(Part, BufWriter<Metered>),
}

/// A section being written: its bytes, and a hash of each whole page so far.
struct Out {
    id: u32,
    len: u64,
    /// The page being filled.
    page: Vec<u8>,
    /// XXH64 of each full page, unseeded: they make the file's nonce.
    hashes: Vec<u64>,
    store: Store,
}

static PARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Out {
    fn new(id: u32, dir: Option<&Path>) -> io::Result<Out> {
        let store = match dir {
            None => Store::Mem(Vec::new()),
            Some(d) => {
                // Unique to this write: two writes in one folder never share a file.
                let n = PARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let p = d.join(format!("tiny-{id}-{}-{n}.part", std::process::id()));
                Store::File(
                    Part(p.clone()),
                    BufWriter::with_capacity(64 << 10, Metered::new(File::create(&p)?, d)),
                )
            }
        };
        Ok(Out {
            id,
            len: 0,
            page: Vec::with_capacity(PAGE),
            hashes: Vec::new(),
            store,
        })
    }

    fn write(&mut self, mut b: &[u8]) -> io::Result<()> {
        self.len += b.len() as u64;
        while !b.is_empty() {
            let n = (PAGE - self.page.len()).min(b.len());
            self.page.extend_from_slice(&b[..n]);
            b = &b[n..];
            if self.page.len() == PAGE {
                self.flush_page()?;
            }
        }
        Ok(())
    }

    fn flush_page(&mut self) -> io::Result<()> {
        self.hashes.push(xxh64(&self.page));
        match &mut self.store {
            Store::Mem(v) => v.extend_from_slice(&self.page),
            Store::File(_, w) => w.write_all(&self.page)?,
        }
        self.page.clear();
        Ok(())
    }

    /// Zeros to the next page boundary, counted in the section's length.
    fn pad(&mut self) -> io::Result<()> {
        if !self.page.is_empty() {
            let n = PAGE - self.page.len();
            self.write(&vec![0u8; n])?;
        }
        Ok(())
    }

    /// Room left in the current page.
    fn room(&self) -> usize {
        PAGE - self.page.len()
    }

    /// The last page padded with zeros (not counted in the length).
    fn close(mut self) -> io::Result<Closed> {
        if !self.page.is_empty() {
            self.page.resize(PAGE, 0);
            self.flush_page()?;
        }
        let data = match self.store {
            Store::Mem(v) => Data::Mem(v),
            Store::File(p, w) => {
                // A part is read back once, through the page cache, and removed: it needs no
                // sync (the assembled file is synced).
                w.into_inner().map_err(|e| e.into_error())?;
                Data::File(p)
            }
        };
        Ok(Closed {
            id: self.id,
            len: self.len,
            hashes: self.hashes,
            data,
        })
    }
}

enum Data {
    Mem(Vec<u8>),
    File(Part),
}

struct Closed {
    id: u32,
    len: u64,
    hashes: Vec<u64>,
    data: Data,
}

/// Assemble the container: the header, then each section's pages, checksummed.
fn assemble(sections: Vec<Closed>, out: &mut (impl Write + Seek)) -> io::Result<()> {
    let places: Vec<(u32, u64)> = sections.iter().map(|s| (s.id, s.len)).collect();
    let nonce = container::nonce(Kind::Tiny, &places, sections.iter().map(|s| &s.hashes[..]));
    out.seek(SeekFrom::Start(container::head_len(&places)))?;
    let mut sums = Vec::new();
    let mut buf = vec![0u8; PAGE];
    for s in sections {
        let mut file = match &s.data {
            Data::Mem(_) => None,
            Data::File(path) => Some(io::BufReader::with_capacity(1 << 20, File::open(&path.0)?)),
        };
        for k in 0..s.hashes.len() {
            match (&s.data, &mut file) {
                (Data::Mem(v), _) => buf.copy_from_slice(&v[k * PAGE..(k + 1) * PAGE]),
                (_, Some(f)) => f.read_exact(&mut buf)?,
                _ => unreachable!(),
            }
            sums.push(container::page_sum(nonce, sums.len() as u64, &buf));
            out.write_all(&buf)?;
        }
        // The section's part goes once read.
        drop(file);
        drop(s);
    }
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&container::header(Kind::Tiny, nonce, &places, &sums))
}

/// What a build wrote, for reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TinyWritten {
    pub rows: u64,
    pub folders: u64,
    pub names: u64,
    pub grams: u64,
    /// Bytes of the file.
    pub bytes: u64,
}

/// The grams (one to four bytes) of `form`, each once, into `out` as keys.
fn grams_of(form: &[u8], out: &mut Vec<u64>) {
    for len in 1..=4usize {
        if form.len() < len {
            break;
        }
        for w in form.windows(len) {
            out.push(gram_key(w));
        }
    }
}

/// A name's three forms: ASCII-folded bytes (queries that are not UTF-8), case-folded and
/// accent-folded. For an ASCII name all three are one.
pub(crate) fn forms(name: &[u8]) -> [Vec<u8>; 3] {
    let ascii: Vec<u8> = name.iter().map(|&b| fold_byte(b)).collect();
    if name.is_ascii() {
        return [ascii.clone(), ascii.clone(), ascii];
    }
    [
        ascii,
        fold_name(name, Fold::Case),
        fold_name(name, Fold::Bare),
    ]
}

/// An entry as a source gives it: the ID its name has in the file being written, and what it
/// holds.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Row {
    pub(crate) name: u32,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: i64,
    pub(crate) extra: Attrs,
}

/// What a tiny file is written from: an index's names and its folders, walked depth first.
pub(crate) trait Source {
    type Folder: Copy;
    /// The optional attributes kept.
    fn attrs(&self) -> AttrSet;
    /// How many names the file has: each has at least one entry.
    fn names(&self) -> usize;
    /// Each name's bytes, in ID order (dictionary order, `cmp_folded`).
    fn each_name(&self, f: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>;
    fn root(&self) -> Self::Folder;
    /// Folder `f`'s children in name order to `each`; and, in the same order, each that is a
    /// folder with its name's ID into `kids`. Called in depth-first order.
    fn children(
        &self,
        f: Self::Folder,
        each: &mut dyn FnMut(&Row) -> io::Result<()>,
        kids: &mut Vec<(Self::Folder, u32)>,
    ) -> io::Result<()>;
    /// The name of folder `f` (not the root), whose ID is `id`, into `out`. Called in
    /// depth-first order, just before `children` of the same folder.
    fn folder_name(&self, f: Self::Folder, id: u32, out: &mut Vec<u8>) -> io::Result<()>;
    /// When folder `f` was last listed by the client itself (`Snapshot::listed`). Called in
    /// depth-first order.
    fn listed(&self, f: Self::Folder) -> Option<i64>;
    /// Where the client's change journal stood for the state the source holds.
    fn mark(&self) -> Option<Vec<u8>>;
}

/// A snapshot, held whole, as a source.
struct SnapSource<'a> {
    snap: &'a Snapshot,
    view: crate::view::View<'a>,
    /// The file's name IDs: the living names in dictionary order.
    live: Vec<u32>,
    tiny_of: Vec<u32>,
}

impl<'a> SnapSource<'a> {
    fn new(snap: &'a Snapshot) -> SnapSource<'a> {
        let view = snap.view();
        let count = view.name_count();
        let mut live: Vec<u32> = (0..count).filter(|&id| view.weight(id) > 0).collect();
        live.sort_by_key(|&id| view.rank(id));
        let mut tiny_of = vec![u32::MAX; count as usize];
        for (t, &id) in live.iter().enumerate() {
            tiny_of[id as usize] = t as u32;
        }
        SnapSource {
            snap,
            view,
            live,
            tiny_of,
        }
    }
}

impl Source for SnapSource<'_> {
    type Folder = FolderId;
    fn attrs(&self) -> AttrSet {
        self.snap.attrs()
    }
    fn names(&self) -> usize {
        self.live.len()
    }
    fn each_name(&self, f: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        for &id in &self.live {
            f(&self.view.name(id))?;
        }
        Ok(())
    }
    fn root(&self) -> FolderId {
        ROOT
    }
    fn children(
        &self,
        folder: FolderId,
        each: &mut dyn FnMut(&Row) -> io::Result<()>,
        kids: &mut Vec<(FolderId, u32)>,
    ) -> io::Result<()> {
        let mut living = Vec::new();
        self.view.living_rows_into(folder, &mut living);
        for &(id, r) in &living {
            let (_, found) = self.view.row(r);
            let t = self.tiny_of[id as usize];
            each(&Row {
                name: t,
                is_dir: found.is_dir,
                size: found.size,
                modified: found.modified,
                extra: found.extra,
            })?;
            if found.is_dir {
                if let Some(k) = found.folder {
                    kids.push((k, t));
                }
            }
        }
        Ok(())
    }
    fn folder_name(&self, _: FolderId, id: u32, out: &mut Vec<u8>) -> io::Result<()> {
        out.extend_from_slice(&self.view.name(self.live[id as usize]));
        Ok(())
    }
    fn listed(&self, f: FolderId) -> Option<i64> {
        self.snap.listed(f)
    }
    fn mark(&self) -> Option<Vec<u8>> {
        self.snap.mark().map(<[u8]>::to_vec)
    }
}

/// Write the tiny file of `snap`. `source` is recorded in the head (see `Tiny::source`), and
/// `identity` beside it (`Tiny::identity`).
/// With `dir`, the file is `dir/<file>` (written as a temporary and renamed); without, it is
/// returned in memory. The writing holds about `grant` bytes besides the snapshot.
pub(crate) fn write(
    snap: &Snapshot,
    source: u64,
    identity: &[u8],
    dir: Option<(&Path, &str)>,
    grant: usize,
) -> io::Result<(TinyWritten, Option<Vec<u8>>)> {
    build(&SnapSource::new(snap), source, identity, dir, grant)
}

/// A row's columns (`Layout`): `rec[..layout.cols]`.
fn row_cols(layout: &Layout, rec: &mut [u64; MAX_COLS], r: &Row, parent: u32) {
    rec[C_NAME] = r.name as u64;
    rec[C_PARENT] = parent as u64;
    rec[C_SIZE] = r.size;
    rec[C_MODIFIED] = bias(r.modified);
    rec[C_KIND] = r.is_dir as u64 | (r.extra.flags as u64) << 1;
    if let Some(at) = layout.created {
        rec[at] = bias(r.extra.created);
    }
    if let Some(at) = layout.accessed {
        rec[at] = bias(r.extra.accessed);
    }
    if let Some(at) = layout.owner {
        rec[at] = r.extra.owner as u64;
    }
}

/// A packed section being written (`pack`): its pages and their fences.
struct PackOut {
    out: Out,
    packer: Packer,
}

impl PackOut {
    fn new(id: u32, cols: usize, dir: Option<&Path>) -> io::Result<PackOut> {
        Ok(PackOut {
            out: Out::new(id, dir)?,
            packer: Packer::new(cols),
        })
    }

    fn push(&mut self, e: &[u64]) -> io::Result<()> {
        if let Some(page) = self.packer.push(e) {
            self.out.write(page)?;
            self.out.pad()?;
        }
        Ok(())
    }

    /// The section, and its fences as section `fences`.
    fn close(mut self, fences: u32) -> io::Result<[Closed; 2]> {
        if let Some(page) = self.packer.finish() {
            self.out.write(page)?;
            self.out.pad()?;
        }
        let fences = small(fences, le32(&self.packer.fences))?;
        Ok([self.out.close()?, fences])
    }
}

/// Folder paths, front coded a page at a time.
struct Paths {
    out: Out,
    fences: Vec<u32>,
    buf: Vec<u8>,
    n: u16,
    prev: Vec<u8>,
}

impl Paths {
    fn add(&mut self, f: u32, path: &[u8]) -> io::Result<()> {
        let long = path.len() > PATH_MAX;
        let entry = |shared: usize| {
            let mut e = Vec::with_capacity(path.len() - shared + 8);
            put_varint(&mut e, shared as u64);
            if long {
                put_varint(&mut e, LONG_PATH);
            } else {
                put_varint(&mut e, (path.len() - shared) as u64);
                e.extend_from_slice(&path[shared..]);
            }
            e
        };
        let shared = if self.n == 0 || long {
            0
        } else {
            path.iter()
                .zip(&self.prev)
                .take_while(|(a, b)| a == b)
                .count()
        };
        let mut e = entry(shared);
        if 2 + self.buf.len() + e.len() > PAGE {
            self.flush()?;
            e = entry(0);
        }
        if self.n == 0 {
            self.fences.push(f);
        }
        self.buf.extend_from_slice(&e);
        self.n += 1;
        self.prev.clear();
        if !long {
            self.prev.extend_from_slice(path);
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.n > 0 {
            self.out.write(&self.n.to_le_bytes())?;
            self.out.write(&self.buf)?;
            self.out.pad()?;
            self.buf.clear();
            self.n = 0;
        }
        Ok(())
    }
}

/// Each row's name and kind, given in name order and handed back in row order: scattered by
/// row into buckets of neighbouring rows (temporary files when writing to a folder), each
/// sorted in memory in turn. Every row is given once.
struct RowNames {
    rows: u64,
    per: u64,
    buckets: Vec<Bucket>,
}

enum Bucket {
    Mem(Vec<u8>),
    File(Temp),
}

/// Bytes a row's entry is taken to cost when choosing the buckets: row, length, name.
const ROW_NAME_GUESS: u64 = 40;

impl RowNames {
    fn new(rows: u64, dir: Option<&Path>, grant: usize) -> io::Result<RowNames> {
        let held = (grant as u64 / 2).max(1024);
        let n = match dir {
            None => 1,
            Some(_) => (rows.saturating_mul(ROW_NAME_GUESS) / held + 1).min(512),
        };
        let per = rows.div_ceil(n).max(1);
        let n = rows.div_ceil(per).max(1);
        let mut buckets = Vec::with_capacity(n as usize);
        for _ in 0..n {
            buckets.push(match dir {
                None => Bucket::Mem(Vec::new()),
                Some(d) => Bucket::File(Temp::new(d, "rownames")?),
            });
        }
        Ok(RowNames { rows, per, buckets })
    }

    fn push(&mut self, row: u64, is_dir: bool, name: &[u8], e: &mut Vec<u8>) -> io::Result<()> {
        e.clear();
        e.extend_from_slice(&(row as u32).to_le_bytes());
        put_varint(e, (name.len() as u64) << 1 | is_dir as u64);
        e.extend_from_slice(name);
        match self
            .buckets
            .get_mut((row / self.per) as usize)
            .ok_or_else(|| io::Error::other("a row past the source's rows"))?
        {
            Bucket::Mem(v) => v.extend_from_slice(e),
            Bucket::File(t) => t.write(e)?,
        }
        Ok(())
    }

    /// Each row in order to `f`, with its kind and name.
    fn each(self, mut f: impl FnMut(u64, bool, &[u8]) -> io::Result<()>) -> io::Result<()> {
        let bad = || io::Error::other("the rows of the source do not add up");
        let mut want = 0u64;
        for b in self.buckets {
            let bytes = match b {
                Bucket::Mem(v) => v,
                Bucket::File(mut t) => {
                    t.done_writing()?;
                    let mut v = Vec::new();
                    io::BufReader::with_capacity(1 << 20, t.reopen()?).read_to_end(&mut v)?;
                    v
                }
            };
            let mut at_of: Vec<(u32, u32)> = Vec::new();
            let mut at = 0usize;
            while at < bytes.len() {
                let row = u32_at(&bytes, at);
                at_of.push((row, at as u32));
                at += 4;
                let ld = get_varint(&bytes, &mut at).ok_or_else(bad)?;
                at += (ld >> 1) as usize;
            }
            at_of.sort_unstable();
            for (row, at) in at_of {
                if row as u64 != want {
                    return Err(bad());
                }
                want += 1;
                let mut at = at as usize + 4;
                let ld = get_varint(&bytes, &mut at).ok_or_else(bad)?;
                let name = bytes.get(at..at + (ld >> 1) as usize).ok_or_else(bad)?;
                f(row as u64, ld & 1 != 0, name)?;
            }
        }
        if want != self.rows {
            return Err(bad());
        }
        Ok(())
    }
}

/// The grams of one to three bytes of `name` in any of its three forms, into `out` as keys.
fn block_grams_of(name: &[u8], out: &mut KeySet, fold: &mut Vec<u8>) {
    let grams = |form: &[u8], out: &mut KeySet| {
        for len in 1..=3 {
            for w in form.windows(len) {
                out.insert(gram_key(w));
            }
        }
    };
    if name.is_ascii() {
        fold.clear();
        fold.extend(name.iter().map(|&b| fold_byte(b)));
        grams(fold, out);
        return;
    }
    for form in forms(name) {
        grams(&form, out);
    }
}

/// Distinct gram keys, in the order first given: a small open-addressing set, emptied in
/// time proportional to what it holds, so that a block's grams need no sort to dedup.
#[derive(Default)]
struct KeySet {
    /// `EMPTY` or a key.
    slots: Vec<u64>,
    /// The keys held, in the order given.
    keys: Vec<u64>,
    /// The slot of each of `keys`.
    at: Vec<u32>,
}

impl KeySet {
    /// No key: a gram key is at most 36 bits.
    const EMPTY: u64 = u64::MAX;

    #[inline]
    fn insert(&mut self, key: u64) {
        if 2 * (self.keys.len() + 1) > self.slots.len() {
            self.grow();
        }
        let mask = self.slots.len() - 1;
        let mut i = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & mask;
        loop {
            let s = self.slots[i];
            if s == key {
                return;
            }
            if s == Self::EMPTY {
                self.slots[i] = key;
                self.keys.push(key);
                self.at.push(i as u32);
                return;
            }
            i = (i + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let n = (self.slots.len() * 2).max(1 << 12);
        self.slots = vec![Self::EMPTY; n];
        self.at.clear();
        let mask = n - 1;
        for &key in &self.keys {
            let mut i = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & mask;
            while self.slots[i] != Self::EMPTY {
                i = (i + 1) & mask;
            }
            self.slots[i] = key;
            self.at.push(i as u32);
        }
    }

    fn clear(&mut self) {
        for &i in &self.at {
            self.slots[i as usize] = Self::EMPTY;
        }
        self.keys.clear();
        self.at.clear();
    }
}

/// The blocks of names in tree order, and their grams.
struct Blocks {
    out: Out,
    fences: Vec<u32>,
    buf: Vec<u8>,
    n: u16,
    prev: Vec<u8>,
    /// The block's names whose grams are wanted (each that differs from the one before),
    /// length u32 then bytes, for the gram thread.
    gram_names: Vec<u8>,
    e: Vec<u8>,
    grams: Worker<(u32, Vec<u8>), Grams>,
}

/// The grams of block `b`'s names (`Blocks::gram_names`) into the table, each once.
fn block_grams(
    grams: &mut Grams,
    b: u32,
    names: &[u8],
    keys: &mut KeySet,
    fold: &mut Vec<u8>,
) -> io::Result<()> {
    let mut at = 0;
    while at < names.len() {
        let len = u32_at(names, at) as usize;
        block_grams_of(&names[at + 4..at + 4 + len], keys, fold);
        at += 4 + len;
    }
    // Each gram once; the order they go into the table in makes no difference to it.
    for &k in &keys.keys {
        grams.add(k, b, [0; 3], [0; 4]);
    }
    keys.clear();
    grams.page_done()
}

impl Blocks {
    fn add(&mut self, row: u64, is_dir: bool, name: &[u8]) -> io::Result<()> {
        let same = self.n > 0 && self.prev == name;
        let mut shared = if self.n == 0 {
            0
        } else {
            name.iter()
                .zip(&self.prev)
                .take_while(|(a, b)| a == b)
                .count()
        };
        let entry = |e: &mut Vec<u8>, shared: usize| {
            e.clear();
            put_varint(e, shared as u64);
            put_varint(e, ((name.len() - shared) as u64) << 1 | is_dir as u64);
            e.extend_from_slice(&name[shared..]);
        };
        entry(&mut self.e, shared);
        if self.n > 0 && (BLOCK_HEAD + self.buf.len() + self.e.len() > PAGE || self.n == u16::MAX) {
            self.flush()?;
            shared = 0;
            entry(&mut self.e, shared);
        }
        if BLOCK_HEAD + self.e.len() > PAGE {
            return Err(io::Error::other("a name too long for the tiny profile"));
        }
        if self.n == 0 {
            self.fences.push(row as u32);
        }
        self.buf.extend_from_slice(&self.e);
        self.n += 1;
        if !same || self.n == 1 {
            self.gram_names
                .extend_from_slice(&(name.len() as u32).to_le_bytes());
            self.gram_names.extend_from_slice(name);
            self.prev.clear();
            self.prev.extend_from_slice(name);
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.n == 0 {
            return Ok(());
        }
        let b = self.fences.len() as u32 - 1;
        self.out.write(&self.n.to_le_bytes())?;
        self.out.write(&self.buf)?;
        self.out.pad()?;
        self.buf.clear();
        self.n = 0;
        self.grams.send((b, std::mem::take(&mut self.gram_names)))
    }
}

/// The names of the name page being filled: bytes, entries, folders.
type PageNames = Vec<(Vec<u8>, u64, u64)>;

/// Name pages being written.
struct NamePages {
    out: Out,
    /// The first name of each page.
    fences: Vec<u32>,
    /// The entries of the page being filled, and its names.
    entries: Vec<u8>,
    names: PageNames,
    /// Where the lists and the rows of the page's first name start.
    head: (u64, u64),
    grams: Worker<(u32, PageNames), Grams>,
}

impl NamePages {
    /// Name `t`, whose entry is `e` and whose lists and rows start at `head`.
    fn add(
        &mut self,
        t: u32,
        e: &[u8],
        name: (Vec<u8>, u64, u64),
        head: (u64, u64),
    ) -> io::Result<()> {
        if NAME_HEAD + e.len() > PAGE {
            return Err(io::Error::other("a name too long for the tiny profile"));
        }
        if NAME_HEAD + self.entries.len() + e.len() > PAGE || self.names.len() == u16::MAX as usize
        {
            self.flush()?;
        }
        if self.names.is_empty() {
            self.fences.push(t);
            self.head = head;
        }
        self.entries.extend_from_slice(e);
        self.names.push(name);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.names.is_empty() {
            return Ok(());
        }
        let p = self.fences.len() as u32 - 1;
        self.out.write(&self.head.0.to_le_bytes())?;
        self.out.write(&(self.names.len() as u16).to_le_bytes())?;
        self.out.write(&self.head.1.to_le_bytes())?;
        self.out.write(&self.entries)?;
        self.out.pad()?;
        self.entries.clear();
        self.grams.send((p, std::mem::take(&mut self.names)))
    }
}

/// Work waiting for a gram thread, at most: enough to ride out a slow page, little memory.
const GRAM_QUEUE: usize = 64;

/// A gram table filled by `add` on a thread of its own: the same as when filled in line.
fn gram_worker<T: Send + 'static>(
    dir: Option<&Path>,
    grant: usize,
    add: impl FnMut(&mut Grams, T) -> io::Result<()> + Send + 'static,
) -> io::Result<Worker<T, Grams>> {
    Worker::spawn("dizzy-grams", GRAM_QUEUE, Grams::new(dir, grant / 2), add)
}

/// A gram directory and its lists as written.
struct GramSections {
    dir: Closed,
    lists: Closed,
    /// The first key of each directory page.
    fences: Vec<u64>,
    grams: u64,
}

/// Write a gram table as a directory of entries of `N` bytes and its lists, sections `ids`. An
/// entry is `GRAM`, or as much of it as there is room for (`BGRAM`).
fn write_grams<const N: usize>(
    table: Grams,
    ids: (u32, u32),
    tmp: Option<&Path>,
) -> io::Result<GramSections> {
    let (mut dir, mut lists) = (Out::new(ids.0, tmp)?, Out::new(ids.1, tmp)?);
    let (mut fences, mut grams, mut e) = (Vec::new(), 0u64, [0u8; N]);
    let mut sorted = table.finish()?;
    while let Some((key, g)) = sorted.next()? {
        if grams.is_multiple_of((PAGE / N) as u64) {
            fences.push(key);
            dir.pad()?;
        }
        e[0..8].copy_from_slice(&key.to_le_bytes());
        e[8..16].copy_from_slice(&lists.len.to_le_bytes());
        e[16..20].copy_from_slice(&(g.list.len() as u32).to_le_bytes());
        e[20..24].copy_from_slice(&g.pages.to_le_bytes());
        let sums = g.rows.iter().chain(&g.tabs);
        for (b, v) in e[24..].as_chunks_mut().0.iter_mut().zip(sums) {
            *b = v.to_le_bytes();
        }
        dir.write(&e)?;
        lists.write(&g.list)?;
        grams += 1;
    }
    Ok(GramSections {
        dir: dir.close()?,
        lists: lists.close()?,
        fences,
        grams,
    })
}

/// Add the grams of the names on name page `p` to the table.
fn page_grams(grams: &mut Grams, p: u32, names: &PageNames) -> io::Result<()> {
    let mut keys: Vec<u64> = Vec::new();
    let mut form_keys: [Vec<u64>; 3] = Default::default();
    // Each gram of each name on the page: the page once in its list, the name's rows once
    // per form that holds the gram.
    for (name, weight, dirs) in names {
        let (weight, dirs) = (*weight, *dirs);
        let class = class_of_name(name);
        let tabs_of = |held: bool| {
            let mut tabs = [0u64; 4];
            if held {
                tabs[0] = dirs;
                if class < 3 {
                    tabs[1 + class] = weight - dirs;
                }
            }
            tabs
        };
        if name.is_ascii() {
            // One form: every gram is in all three.
            let form: Vec<u8> = name.iter().map(|&b| fold_byte(b)).collect();
            keys.clear();
            grams_of(&form, &mut keys);
            keys.sort_unstable();
            keys.dedup();
            let tabs = tabs_of(true);
            for &key in &keys {
                grams.add(key, p, [weight; 3], tabs);
            }
            continue;
        }
        let fs = forms(name);
        for (k, form) in fs.iter().enumerate() {
            form_keys[k].clear();
            grams_of(form, &mut form_keys[k]);
            form_keys[k].sort_unstable();
            form_keys[k].dedup();
        }
        keys.clear();
        for fk in &form_keys {
            keys.extend_from_slice(fk);
        }
        keys.sort_unstable();
        keys.dedup();
        for &key in &keys {
            let mut rows = [0u64; 3];
            for (k, fk) in form_keys.iter().enumerate() {
                if fk.binary_search(&key).is_ok() {
                    rows[k] = weight;
                }
            }
            grams.add(key, p, rows, tabs_of(rows[2] > 0));
        }
    }
    grams.page_done()
}

/// A section held in memory.
fn small(id: u32, bytes: Vec<u8>) -> io::Result<Closed> {
    let mut o = Out::new(id, None)?;
    o.write(&bytes)?;
    o.close()
}

fn le32(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn le64(v: &[u64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Write the tiny file of `src`, holding about `grant` bytes besides what the source holds:
/// the lists, the sorted copies and the folder records go through external sorts, the gram
/// table spills in runs (`sort`), each into the folder the file is written to.
pub(crate) fn build<S: Source>(
    src: &S,
    source: u64,
    identity: &[u8],
    dir: Option<(&Path, &str)>,
    grant: usize,
) -> io::Result<(TinyWritten, Option<Vec<u8>>)> {
    let tmp = dir.map(|(d, _)| d);
    let names = src.names();
    if names >= COPY_DIR as usize {
        return Err(io::Error::other("too many names for the tiny profile"));
    }
    let p = phase("tiny.1_walk");
    let walked = walk(src, tmp, grant)?;
    drop(p);
    let p = phase("tiny.2_folders");
    let folders = write_folders(walked.folder_recs, tmp)?;
    drop(p);
    let p = phase("tiny.3_names");
    let named = write_names(src, walked.lists, walked.rows, tmp, grant)?;
    drop(p);
    let p = phase("tiny.4_grams");
    let grams = write_grams::<GRAM>(named.grams, (S_GRAM_DIR, S_GRAM_LISTS), tmp)?;
    drop(p);
    let p = phase("tiny.5_blocks");
    let (blocks, block_fences, table) = write_blocks(named.row_names, tmp, grant)?;
    let bgrams = write_grams::<BGRAM>(table, (S_BGRAM_DIR, S_BGRAM_LISTS), tmp)?;
    drop(p);
    let p = phase("tiny.6_copies");
    let copy_bits = walked.copies.iter().map(|(a, _)| 1 << a.index()).sum();
    let copies = write_copies(walked.copies, tmp)?;
    drop(p);

    let mut head = vec![0u64; HEAD_LEN];
    head[H_VERSION] = VERSION;
    head[H_ROWS] = walked.rows;
    head[H_FOLDERS] = walked.folders as u64;
    head[H_NAMES] = names as u64;
    head[H_DIRS] = walked.dirs;
    head[H_ATTRS] = src.attrs().bits() as u64;
    head[H_GRAMS] = grams.grams;
    head[H_SOURCE] = source;
    head[H_COPIES] = copy_bits;
    head[H_CLASSES..H_CLASSES + 3].copy_from_slice(&named.class_files);
    head[H_BGRAMS] = bgrams.grams;
    let mut sections = vec![
        small(S_HEAD, le64(&head))?,
        small(S_NAME_FENCES, le32(&named.fences))?,
        small(S_PATH_FENCES, le32(&walked.path_fences))?,
        small(S_GRAM_FENCES, le64(&grams.fences))?,
        small(S_IDENTITY, identity.to_vec())?,
        small(S_MARK, src.mark().unwrap_or_default())?,
        named.names,
        named.lists,
        folders,
        walked.paths,
        grams.dir,
        grams.lists,
        walked.listed,
        small(S_BLOCK_FENCES, le32(&block_fences))?,
        small(S_BGRAM_FENCES, le64(&bgrams.fences))?,
        blocks,
        bgrams.dir,
        bgrams.lists,
    ];
    sections.extend(walked.row_secs);
    sections.extend(named.vals);
    sections.extend(copies);
    let p = phase("tiny.7_assemble");
    let (bytes, held) = finish(sections, dir)?;
    drop(p);
    let written = TinyWritten {
        rows: walked.rows,
        folders: walked.folders as u64,
        names: names as u64,
        grams: grams.grams,
        bytes,
    };
    Ok((written, held))
}

/// What the pass over the folders wrote, and what it sent to be sorted.
struct Walked {
    rows: u64,
    dirs: u64,
    folders: u32,
    row_secs: [Closed; 2],
    listed: Closed,
    paths: Closed,
    path_fences: Vec<u32>,
    lists: Sorter<[u64; 3]>,
    copies: Vec<(Attr, Sorter<[u64; 2]>)>,
    folder_recs: Sorter<[u64; 4]>,
}

/// Rows in tree order, folders in depth-first order. Each row goes to its name's list (a
/// sort by name, then row) and to each sorted copy; each folder's record, once its subtree
/// is done, to a sort by folder number.
fn walk<S: Source>(src: &S, tmp: Option<&Path>, grant: usize) -> io::Result<Walked> {
    let layout = Layout::of(src.attrs());
    let mut rows_out = PackOut::new(S_ROWS, layout.cols, tmp)?;
    let mut listed_out = Out::new(S_LISTED, tmp)?;
    let mut paths = Paths {
        out: Out::new(S_PATHS, tmp)?,
        fences: Vec::new(),
        buf: Vec::new(),
        n: 0,
        prev: Vec::new(),
    };
    // By name, then row, with the row's size and modified time (`S_NAME_VALS`).
    let mut lists: Sorter<[u64; 3]> = Sorter::new(tmp, "lists", grant / 4);
    let attrs_copied: Vec<Attr> = copied(src.attrs()).collect();
    let mut copies: Vec<(Attr, Sorter<[u64; 2]>)> = attrs_copied
        .iter()
        .map(|&a| (a, Sorter::new(tmp, "copy", grant / 4 / attrs_copied.len())))
        .collect();
    let mut folder_recs: Sorter<[u64; 4]> = Sorter::new(tmp, "folders", grant / 16);
    // The folders the one being written is in, with their path's length, group start,
    // parent and name.
    let mut chain: Vec<(u32, usize, u64, u32, u32)> = Vec::new();
    let mut path: Vec<u8> = Vec::new();
    let mut stack: Vec<(S::Folder, u32, u32)> = vec![(src.root(), u32::MAX, u32::MAX)];
    let mut kids = Vec::new();
    let mut rec = [0u64; MAX_COLS];
    let mut row: u64 = 0;
    let mut dirs: u64 = 0;
    let mut nf: u32 = 0;
    // A folder's subtree is the folders after it up to the first that is not beneath it, so
    // its end is that folder's group start, and its size the count between.
    let close = |recs: &mut Sorter<[u64; 4]>,
                 (f, _, start, parent, name): (u32, usize, u64, u32, u32),
                 end: u64,
                 next: u32|
     -> io::Result<()> {
        recs.push([
            (f as u64) << 32 | (next - f) as u64,
            start,
            end,
            (parent as u64) << 32 | name as u64,
        ])
    };
    while let Some((folder, parent, name)) = stack.pop() {
        let f = nf;
        nf = nf
            .checked_add(1)
            .ok_or_else(|| io::Error::other("too many folders for the tiny profile"))?;
        while chain.last().is_some_and(|c| c.0 != parent) {
            let c = chain.pop().expect("a folder");
            close(&mut folder_recs, c, row, f)?;
        }
        path.truncate(chain.last().map_or(0, |c| c.1));
        if name != u32::MAX {
            if !path.is_empty() {
                path.push(SEP);
            }
            src.folder_name(folder, name, &mut path)?;
        }
        chain.push((f, path.len(), row, parent, name));
        paths.add(f, &path)?;
        let listed = listed_secs(src.listed(folder));
        if listed_out.room() < 4 {
            listed_out.pad()?;
        }
        listed_out.write(&listed.to_le_bytes())?;

        src.children(
            folder,
            &mut |r: &Row| {
                if row >= u32::MAX as u64 {
                    return Err(io::Error::other("too many entries for the tiny profile"));
                }
                row_cols(&layout, &mut rec, r, f);
                rows_out.push(&rec[..layout.cols])?;
                lists.push([
                    (r.name as u64) << 33 | row << 1 | r.is_dir as u64,
                    r.size,
                    bias(r.modified),
                ])?;
                let tagged = r.name | if r.is_dir { COPY_DIR } else { 0 };
                for (attr, copy) in &mut copies {
                    copy.push([stored(&layout, &rec, *attr), row << 32 | tagged as u64])?;
                }
                dirs += r.is_dir as u64;
                row += 1;
                Ok(())
            },
            &mut kids,
        )?;
        for (kid, id) in kids.drain(..).rev() {
            stack.push((kid, f, id));
        }
    }
    while let Some(c) = chain.pop() {
        close(&mut folder_recs, c, row, nf)?;
    }
    paths.flush()?;
    // What waits for later costs nothing meanwhile.
    for (_, copy) in &mut copies {
        copy.seal()?;
    }
    Ok(Walked {
        rows: row,
        dirs,
        folders: nf,
        row_secs: rows_out.close(S_ROW_FENCES)?,
        listed: listed_out.close()?,
        paths: paths.out.close()?,
        path_fences: paths.fences,
        lists,
        copies,
        folder_recs,
    })
}

/// The folder records, given in any order.
fn write_folders(recs: Sorter<[u64; 4]>, tmp: Option<&Path>) -> io::Result<Closed> {
    let mut folders_out = Out::new(S_FOLDERS, tmp)?;
    let mut s = recs.finish()?;
    let mut fb = [0u8; FOLDER];
    let mut want = 0u32;
    while let Some([fs, start, end, pn]) = s.next()? {
        if (fs >> 32) as u32 != want {
            return Err(io::Error::other("the folders of the source do not add up"));
        }
        want += 1;
        fb[0..8].copy_from_slice(&start.to_le_bytes());
        fb[8..16].copy_from_slice(&end.to_le_bytes());
        fb[16..20].copy_from_slice(&((pn >> 32) as u32).to_le_bytes());
        fb[20..24].copy_from_slice(&(pn as u32).to_le_bytes());
        fb[24..28].copy_from_slice(&(fs as u32).to_le_bytes());
        if folders_out.room() < FOLDER {
            folders_out.pad()?;
        }
        folders_out.write(&fb)?;
    }
    folders_out.close()
}

/// What the pass over the names wrote, their grams, and each row's name.
struct Named {
    names: Closed,
    /// The first name of each name page.
    fences: Vec<u32>,
    lists: Closed,
    /// `S_NAME_VALS` and their fences.
    vals: Vec<Closed>,
    class_files: [u64; 3],
    grams: Grams,
    row_names: RowNames,
}

/// Name lists (rows grouped by name, in tree order within each), name pages, and their
/// grams, in one pass over the names in order.
fn write_names<S: Source>(
    src: &S,
    lists: Sorter<[u64; 3]>,
    rows: u64,
    tmp: Option<&Path>,
    grant: usize,
) -> io::Result<Named> {
    let mut lists_out = Out::new(S_LISTS, tmp)?;
    let mut vals_out = [
        PackOut::new(S_NAME_VALS, 1, tmp)?,
        PackOut::new(S_NAME_VALS + 1, 1, tmp)?,
    ];
    let mut pages = NamePages {
        out: Out::new(S_NAMES, tmp)?,
        fences: Vec::new(),
        entries: Vec::new(),
        names: Vec::new(),
        head: (0, 0),
        // The names' grams go into their table on a thread of its own.
        grams: gram_worker(tmp, grant, |g, (p, names): (u32, PageNames)| {
            page_grams(g, p, &names)
        })?,
    };
    let mut row_names = RowNames::new(rows, tmp, grant)?;
    let mut rn_e = Vec::new();
    let mut by_name = lists.finish()?;
    let mut next = by_name.next()?;
    let mut row_off = 0u64;
    let mut class_files = [0u64; 3];
    let mut t = 0u32;
    let mut lb = Vec::new();
    let mut e = Vec::new();
    src.each_name(&mut |name: &[u8]| {
        lb.clear();
        let (mut prev, mut weight, mut folders) = (0u64, 0u64, 0u64);
        while let Some([k, size, modified]) = next {
            if (k >> 33) as u32 != t {
                break;
            }
            vals_out[0].push(&[size])?;
            vals_out[1].push(&[modified])?;
            let r = k >> 1 & 0xFFFF_FFFF;
            row_names.push(r, k & 1 != 0, name, &mut rn_e)?;
            put_varint(&mut lb, (r - prev) << 1 | (k & 1));
            prev = r;
            weight += 1;
            folders += k & 1;
            next = by_name.next()?;
        }
        if weight == 0 {
            return Err(io::Error::other("a name of the source has no entries"));
        }
        e.clear();
        put_varint(&mut e, name.len() as u64);
        e.extend_from_slice(name);
        put_varint(&mut e, weight);
        put_varint(&mut e, folders);
        put_varint(&mut e, lb.len() as u64);
        pages.add(
            t,
            &e,
            (name.to_vec(), weight, folders),
            (lists_out.len, row_off),
        )?;
        lists_out.write(&lb)?;
        let c = class_of_name(name);
        if c < 3 {
            class_files[c] += weight - folders;
        }
        row_off += weight;
        t += 1;
        Ok(())
    })?;
    pages.flush()?;
    if t as usize != src.names() || next.is_some() {
        return Err(io::Error::other("the names of the source do not add up"));
    }
    let [sizes, times] = vals_out;
    let mut vals = Vec::new();
    vals.extend(sizes.close(S_VAL_FENCES)?);
    vals.extend(times.close(S_VAL_FENCES + 1)?);
    Ok(Named {
        names: pages.out.close()?,
        fences: pages.fences,
        lists: lists_out.close()?,
        vals,
        class_files,
        grams: pages.grams.finish()?,
        row_names,
    })
}

/// The names again in tree order, in blocks: the section, the first row of each block, and the
/// blocks' grams.
fn write_blocks(
    row_names: RowNames,
    tmp: Option<&Path>,
    grant: usize,
) -> io::Result<(Closed, Vec<u32>, Grams)> {
    let mut blocks = Blocks {
        out: Out::new(S_BLOCKS, tmp)?,
        fences: Vec::new(),
        buf: Vec::new(),
        n: 0,
        prev: Vec::new(),
        gram_names: Vec::new(),
        e: Vec::new(),
        // The blocks' grams go into their table on a thread of its own.
        grams: {
            let (mut keys, mut fold) = (KeySet::default(), Vec::new());
            gram_worker(tmp, grant, move |g, (b, names): (u32, Vec<u8>)| {
                block_grams(g, b, &names, &mut keys, &mut fold)
            })?
        },
    };
    row_names.each(|r, d, name| blocks.add(r, d, name))?;
    blocks.flush()?;
    Ok((blocks.out.close()?, blocks.fences, blocks.grams.finish()?))
}

/// The sorted copies with their fences and keys, one attribute at a time.
fn write_copies(
    copies: Vec<(Attr, Sorter<[u64; 2]>)>,
    tmp: Option<&Path>,
) -> io::Result<Vec<Closed>> {
    let mut sections = Vec::new();
    for (attr, sorter) in copies {
        let mut s = sorter.finish()?;
        let id = attr.index() as u32;
        let mut out = PackOut::new(S_COPY + id, COPY_COLS, tmp)?;
        let mut keys: Vec<u64> = Vec::new();
        while let Some([k, rt]) = s.next()? {
            let before = out.packer.fences.len();
            out.push(&[k, rt >> 32, rt & 0xFFFF_FFFF])?;
            if out.packer.fences.len() > before {
                keys.push(k);
            }
        }
        sections.extend(out.close(S_COPY_FENCES + id)?);
        sections.push(small(S_COPY_KEYS + id, le64(&keys))?);
    }
    Ok(sections)
}

/// The file of `sections`, in memory or under its name in `dir`, and its length.
fn finish(sections: Vec<Closed>, dir: Option<(&Path, &str)>) -> io::Result<(u64, Option<Vec<u8>>)> {
    match dir {
        None => {
            let mut cur = io::Cursor::new(Vec::new());
            assemble(sections, &mut cur)?;
            let v = cur.into_inner();
            Ok((v.len() as u64, Some(v)))
        }
        Some((d, name)) => {
            let n = PARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let part = Part(d.join(format!("{name}-{}-{n}.part", std::process::id())));
            let mut f = Metered::new(File::create(&part.0)?, d);
            assemble(sections, &mut f)?;
            f.file().sync_all()?;
            let bytes = f.file().metadata()?.len();
            drop(f);
            fs::rename(&part.0, d.join(name))?;
            #[cfg(unix)]
            File::open(d)?.sync_all()?;
            Ok((bytes, None))
        }
    }
}

/// A listed time as `Snapshot` keeps it: seconds in `1..=u32::MAX`, 0 for none (a time
/// outside is forgotten).
pub(crate) fn listed_secs(t: Option<i64>) -> u32 {
    t.and_then(|t| u32::try_from(t).ok()).unwrap_or(0)
}

/// The stored form of `attr` in a row's columns (`row_cols`).
#[inline]
pub(crate) fn stored(layout: &Layout, rec: &[u64], attr: Attr) -> u64 {
    match attr {
        Attr::Size => rec[C_SIZE],
        Attr::Modified => rec[C_MODIFIED],
        Attr::Created => rec[layout.created.expect("kept")],
        Attr::Accessed => rec[layout.accessed.expect("kept")],
        Attr::Owner => rec[layout.owner.expect("kept")],
    }
}
