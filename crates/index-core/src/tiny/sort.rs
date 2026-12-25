//! External sorting for the tiny writer: records gathered in any order, held up to a byte
//! allowance, sorted and written out as runs to a temporary file when the allowance is spent,
//! and read back merged. With no folder to write runs into, everything stays in memory.
//!
//! The gram table spills the same way, but its entries are aggregates that grow (`Grams`): a
//! run is the table as it stood, sorted by key, and the merge adds up the entries of one key.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::format::{get_varint, put_varint, u32_at, u64_at};
use super::worker::Worker;
use crate::keep_free::Metered;
use crate::spill::read_exact_at;

/// An entry of the sorted runs.
pub(crate) trait Entry: Sized + Send + 'static {
    /// What entries are sorted by.
    type Key: Ord;
    fn key(&self) -> Self::Key;
    fn put(&self, out: &mut Vec<u8>);
    fn read(from: &mut impl Read) -> io::Result<Self>;
    /// Whether a merge adds up the entries of one key, in run order, with `join`.
    const JOINS: bool = false;
    fn join(&mut self, _next: Self) -> io::Result<()> {
        unreachable!("not added up")
    }
}

impl<const N: usize> Entry for [u64; N] {
    type Key = Self;
    fn key(&self) -> Self {
        *self
    }
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(self.map(u64::to_le_bytes).as_flattened());
    }
    fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut b = [[0u8; 8]; N];
        from.read_exact(b.as_flattened_mut())?;
        Ok(b.map(u64::from_le_bytes))
    }
}

/// Buffers for writing runs and for reading one back.
const READ_BUF: usize = 64 << 10;

/// The most runs merged at once: one open file and one `READ_BUF` each. More runs are merged
/// in passes, each into a new temporary file, `FAN_IN` consecutive runs at a time.
const FAN_IN: usize = 64;

/// A temporary file of this process, unique, removed when dropped: written once, then read.
pub(crate) struct Temp {
    path: PathBuf,
    w: Option<BufWriter<Metered>>,
    at: u64,
    read: std::sync::OnceLock<File>,
}

static TEMPS: AtomicU64 = AtomicU64::new(0);

impl Temp {
    pub(crate) fn new(dir: &Path, tag: &str) -> io::Result<Temp> {
        let n = TEMPS.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("tiny-{tag}-{}-{n}.sort", std::process::id()));
        let w = BufWriter::with_capacity(READ_BUF, Metered::new(File::create(&path)?, dir));
        Ok(Temp {
            path,
            w: Some(w),
            at: 0,
            read: std::sync::OnceLock::new(),
        })
    }

    pub(crate) fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.at += b.len() as u64;
        self.w.as_mut().expect("open for writing").write_all(b)
    }

    pub(crate) fn done_writing(&mut self) -> io::Result<()> {
        if let Some(w) = self.w.take() {
            w.into_inner().map_err(|e| e.into_error())?;
        }
        Ok(())
    }

    /// A handle to write the file through, from its start (the caller buffers and flushes).
    pub(crate) fn file(&mut self) -> io::Result<Metered> {
        self.done_writing()?;
        let dir = self.path.parent().unwrap_or(Path::new(""));
        Ok(Metered::new(File::create(&self.path)?, dir))
    }

    /// Writing is over.
    pub(crate) fn written(&mut self) {
        self.w = None;
    }

    /// A handle reading from the start.
    pub(crate) fn reopen(&self) -> io::Result<File> {
        File::open(&self.path)
    }

    /// Fill `buf` from offset `at`.
    pub(crate) fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<()> {
        let f = match self.read.get() {
            Some(f) => f,
            None => {
                let f = File::open(&self.path)?;
                self.read.get_or_init(|| f)
            }
        };
        read_exact_at(f, buf, at)
    }

    fn reader(&self, at: u64) -> io::Result<BufReader<File>> {
        let mut f = File::open(&self.path)?;
        f.seek(SeekFrom::Start(at))?;
        Ok(BufReader::with_capacity(READ_BUF, f))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        self.w = None;
        if let Some(f) = self.read.take() {
            drop(f);
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// Sorted runs in a temporary file.
struct Runs {
    dir: PathBuf,
    tag: &'static str,
    temp: Temp,
    /// Each run's offset and entry count.
    at: Vec<(u64, u64)>,
}

impl Runs {
    fn new(dir: &Path, tag: &'static str) -> io::Result<Runs> {
        Ok(Runs {
            dir: dir.to_path_buf(),
            tag,
            temp: Temp::new(dir, tag)?,
            at: Vec::new(),
        })
    }

    /// Write a run: the entries `next` gives, which come in order.
    fn add<E: Entry>(&mut self, mut next: impl FnMut() -> io::Result<Option<E>>) -> io::Result<()> {
        let start = self.temp.at;
        let mut n = 0u64;
        let mut b = Vec::with_capacity(READ_BUF + 1024);
        while let Some(e) = next()? {
            e.put(&mut b);
            n += 1;
            if b.len() >= READ_BUF {
                self.temp.write(&b)?;
                b.clear();
            }
        }
        self.temp.write(&b)?;
        self.at.push((start, n));
        Ok(())
    }

    /// The runs' entries in order.
    fn merged<E: Entry>(mut self) -> io::Result<Sorted<E>> {
        self.temp.done_writing()?;
        // Consecutive runs merge into one, so entries of one key stay in run order.
        while self.at.len() > FAN_IN {
            let mut out = Runs::new(&self.dir, self.tag)?;
            for group in self.at.chunks(FAN_IN) {
                let mut m = Merger::<E>::new(&self.temp, group)?;
                out.add(|| m.next())?;
            }
            out.temp.done_writing()?;
            self = out;
        }
        Ok(Sorted::Merge {
            m: Merger::new(&self.temp, &self.at)?,
            _temp: self.temp,
        })
    }
}

/// Runs being merged.
pub(crate) struct Merger<E: Entry> {
    /// The key of each run's next entry, and the run.
    heap: BinaryHeap<Reverse<(E::Key, usize)>>,
    runs: Vec<Run<E>>,
}

struct Run<E> {
    file: BufReader<File>,
    /// Entries not read yet.
    left: u64,
    next: Option<E>,
}

impl<E: Entry> Merger<E> {
    fn new(temp: &Temp, runs: &[(u64, u64)]) -> io::Result<Merger<E>> {
        let mut m = Merger {
            heap: BinaryHeap::with_capacity(runs.len()),
            runs: Vec::with_capacity(runs.len()),
        };
        for (k, &(at, left)) in runs.iter().enumerate() {
            let file = temp.reader(at)?;
            m.runs.push(Run {
                file,
                left,
                next: None,
            });
            m.read(k)?;
        }
        Ok(m)
    }

    /// Read run `k`'s next entry.
    fn read(&mut self, k: usize) -> io::Result<()> {
        let run = &mut self.runs[k];
        if run.left > 0 {
            run.left -= 1;
            let e = E::read(&mut run.file)?;
            self.heap.push(Reverse((e.key(), k)));
            run.next = Some(e);
        }
        Ok(())
    }

    /// Run `k`'s next entry, the run being just out of the heap.
    fn take(&mut self, k: usize) -> io::Result<E> {
        let e = self.runs[k].next.take().expect("an entry read");
        self.read(k)?;
        Ok(e)
    }

    fn next(&mut self) -> io::Result<Option<E>> {
        let Some(Reverse((_, k))) = self.heap.pop() else {
            return Ok(None);
        };
        let mut e = self.take(k)?;
        while E::JOINS && self.heap.peek().is_some_and(|n| n.0 .0 == e.key()) {
            let Reverse((_, k)) = self.heap.pop().expect("just seen");
            e.join(self.take(k)?)?;
        }
        Ok(Some(e))
    }
}

/// Sorted entries, read back.
pub(crate) enum Sorted<E: Entry> {
    Mem(std::vec::IntoIter<E>),
    Merge { m: Merger<E>, _temp: Temp },
}

impl<E: Entry> Sorted<E> {
    pub(crate) fn next(&mut self) -> io::Result<Option<E>> {
        match self {
            Sorted::Mem(it) => Ok(it.next()),
            Sorted::Merge { m, .. } => m.next(),
        }
    }
}

/// Records gathered for sorting. Once runs are written, each is sorted and written on a
/// thread of the sorter's own while the next fills, so the gathering waits on neither.
pub(crate) struct Sorter<T> {
    buf: Vec<T>,
    /// Records held before a run is written.
    cap: usize,
    dir: Option<PathBuf>,
    tag: &'static str,
    /// The thread writing runs, from the first on.
    runs: Option<Worker<Vec<T>, Runs>>,
}

impl<T: Entry> Sorter<T> {
    /// Hold up to `bytes` of records before writing runs into `dir`; never, without one.
    pub(crate) fn new(dir: Option<&Path>, tag: &'static str, bytes: usize) -> Sorter<T> {
        // Half the allowance a buffer: one fills while the one before is written.
        let cap = match dir {
            Some(_) => (bytes / 2 / std::mem::size_of::<T>()).max(1024),
            None => usize::MAX,
        };
        Sorter {
            buf: Vec::new(),
            cap,
            dir: dir.map(Path::to_path_buf),
            tag,
            runs: None,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, v: T) -> io::Result<()> {
        self.buf.push(v);
        if self.buf.len() >= self.cap {
            self.spill()?;
        }
        Ok(())
    }

    /// Pass the held records on to be written as a run.
    fn spill(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        if self.runs.is_none() {
            let dir = self.dir.as_deref().expect("a folder to spill into");
            let runs = Runs::new(dir, self.tag)?;
            // No queue: a buffer is taken only when the one before is written, so at most two
            // are held, the one being written and the one filling.
            self.runs = Some(Worker::spawn(
                "dizzy-sort",
                0,
                runs,
                |r, mut buf: Vec<T>| {
                    buf.sort_unstable_by_key(T::key);
                    let mut buf = buf.into_iter();
                    r.add(|| Ok(buf.next()))
                },
            )?);
        }
        let full = std::mem::replace(&mut self.buf, Vec::with_capacity(self.cap));
        self.runs.as_mut().expect("started").send(full)
    }

    /// Spill what is held when runs are written already, so that it costs no memory while
    /// other work runs before `finish`.
    pub(crate) fn seal(&mut self) -> io::Result<()> {
        if self.runs.is_some() {
            self.spill()?;
            self.buf = Vec::new();
        }
        Ok(())
    }

    /// The records in order.
    pub(crate) fn finish(mut self) -> io::Result<Sorted<T>> {
        let Some(mut writing) = self.runs.take() else {
            let mut v = std::mem::take(&mut self.buf);
            v.sort_unstable_by_key(T::key);
            return Ok(Sorted::Mem(v.into_iter()));
        };
        if !self.buf.is_empty() {
            writing.send(std::mem::take(&mut self.buf))?;
        }
        writing.finish()?.merged()
    }
}

/// One gram's entry while the table is built: its name pages (delta varints from 0) and the
/// rows its names hold.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(crate) struct GramAcc {
    pub(crate) last: u32,
    pub(crate) pages: u32,
    pub(crate) list: Vec<u8>,
    pub(crate) rows: [u64; 3],
    /// Bare form: folders, and files of each class.
    pub(crate) tabs: [u64; 4],
}

impl GramAcc {
    fn count(&mut self, rows: [u64; 3], tabs: [u64; 4]) {
        for (sum, n) in self.rows.iter_mut().zip(rows) {
            *sum += n;
        }
        for (sum, n) in self.tabs.iter_mut().zip(tabs) {
            *sum += n;
        }
    }
}

/// A hasher for gram keys (at most 36 bits, no defence against chosen collisions needed): one
/// multiply. SipHash was most of the gram table's time.
#[derive(Default, Clone, Copy)]
pub(crate) struct GramHasher(u64);

impl std::hash::Hasher for GramHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x51_7C_C1_B7_27_22_0A_95);
        }
    }
    #[inline]
    fn write_u64(&mut self, k: u64) {
        self.0 = k.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 29
    }
}

type GramMap = HashMap<u64, GramAcc, std::hash::BuildHasherDefault<GramHasher>>;

/// Bytes a table entry costs beyond its list, about: key, the entry, the map's own slot.
const ENTRY_COST: usize = 8 + std::mem::size_of::<GramAcc>() + 16;
/// The fixed part of a spilled entry: key, last, pages, rows, tabs, list length.
const SPILLED: usize = 8 + 4 + 4 + 24 + 32 + 4;

/// A gram's key and its entry.
type Gram = (u64, GramAcc);

impl Entry for Gram {
    type Key = u64;
    fn key(&self) -> u64 {
        self.0
    }

    fn put(&self, out: &mut Vec<u8>) {
        let (key, g) = self;
        out.extend_from_slice(&key.to_le_bytes());
        out.extend_from_slice(&g.last.to_le_bytes());
        out.extend_from_slice(&g.pages.to_le_bytes());
        for v in g.rows.iter().chain(&g.tabs) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(g.list.len() as u32).to_le_bytes());
        out.extend_from_slice(&g.list);
    }

    fn read(from: &mut impl Read) -> io::Result<Gram> {
        let mut h = [0u8; SPILLED];
        from.read_exact(&mut h)?;
        let mut g = GramAcc {
            last: u32_at(&h, 8),
            pages: u32_at(&h, 12),
            list: vec![0u8; u32_at(&h, SPILLED - 4) as usize],
            rows: std::array::from_fn(|i| u64_at(&h, 16 + 8 * i)),
            tabs: std::array::from_fn(|i| u64_at(&h, 40 + 8 * i)),
        };
        from.read_exact(&mut g.list)?;
        Ok((u64_at(&h, 0), g))
    }

    const JOINS: bool = true;
    /// The pages of `next` follow this entry's.
    fn join(&mut self, (_, next): Gram) -> io::Result<()> {
        let g = &mut self.1;
        let mut at = 0;
        let first = get_varint(&next.list, &mut at)
            .ok_or_else(|| io::Error::other("a damaged gram run"))?;
        put_varint(&mut g.list, first - g.last as u64);
        g.list.extend_from_slice(&next.list[at..]);
        g.last = next.last;
        g.pages += next.pages;
        g.count(next.rows, next.tabs);
        Ok(())
    }
}

/// The gram table, spilled in runs when it outgrows its allowance. Pages are added in order,
/// and runs are cut between pages, so each run's pages all follow the run before's.
pub(crate) struct Grams {
    map: GramMap,
    bytes: usize,
    cap: usize,
    dir: Option<PathBuf>,
    runs: Option<Runs>,
}

impl Grams {
    pub(crate) fn new(dir: Option<&Path>, bytes: usize) -> Grams {
        Grams {
            map: GramMap::default(),
            bytes: 0,
            cap: if dir.is_some() { bytes } else { usize::MAX },
            dir: dir.map(Path::to_path_buf),
            runs: None,
        }
    }

    /// Name page `p` holds a name with gram `key`, adding these rows.
    pub(crate) fn add(&mut self, key: u64, p: u32, rows: [u64; 3], tabs: [u64; 4]) {
        let g = match self.map.get_mut(&key) {
            Some(g) => g,
            None => {
                self.bytes += ENTRY_COST;
                self.map.entry(key).or_default()
            }
        };
        if g.pages == 0 || g.last != p {
            let before = g.list.capacity();
            put_varint(
                &mut g.list,
                (p - if g.pages == 0 { 0 } else { g.last }) as u64,
            );
            self.bytes += g.list.capacity() - before;
            g.last = p;
            g.pages += 1;
        }
        g.count(rows, tabs);
    }

    /// A name page is done: spill the table if it is over its allowance.
    pub(crate) fn page_done(&mut self) -> io::Result<()> {
        if self.bytes > self.cap {
            self.spill()?;
        }
        Ok(())
    }

    /// The grams held, in key order; none are held after.
    fn take(&mut self) -> std::vec::IntoIter<Gram> {
        self.bytes = 0;
        let mut all: Vec<Gram> = std::mem::take(&mut self.map).into_iter().collect();
        all.sort_unstable_by_key(Gram::key);
        all.into_iter()
    }

    fn spill(&mut self) -> io::Result<()> {
        if self.map.is_empty() {
            return Ok(());
        }
        let mut all = self.take();
        let runs = match &mut self.runs {
            Some(r) => r,
            None => {
                let dir = self.dir.as_deref().expect("a folder to spill into");
                self.runs.insert(Runs::new(dir, "grams")?)
            }
        };
        runs.add(|| Ok(all.next()))
    }

    /// The table in key order.
    pub(crate) fn finish(mut self) -> io::Result<Sorted<Gram>> {
        if self.runs.is_none() {
            return Ok(Sorted::Mem(self.take()));
        }
        self.spill()?;
        self.runs.take().expect("written").merged()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn a_spilled_sort_reads_back_in_order() {
        let dir = testkit::TempDir::new();
        let mut seed = 7u64;
        let mut s = Sorter::<[u64; 2]>::new(Some(&dir), "t", 16 * 1024);
        let mut all = Vec::new();
        // Over `FAN_IN` squared runs: merged in two passes before the last.
        assert_eq!(s.cap, 1024);
        for _ in 0..s.cap * (FAN_IN * FAN_IN + 3) {
            let v = [rng(&mut seed) % 500, rng(&mut seed)];
            all.push(v);
            s.push(v).unwrap();
        }
        all.sort_unstable();
        let mut out = s.finish().unwrap();
        let mut got = Vec::new();
        while let Some(v) = out.next().unwrap() {
            got.push(v);
        }
        assert_eq!(got, all);
        drop(out);
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            0,
            "temporaries removed"
        );
    }

    #[test]
    fn a_spilled_gram_table_adds_up_as_one_held_whole() {
        let dir = testkit::TempDir::new();
        let mut seed = 11u64;
        let mut spilled = Grams::new(Some(&dir), 4096);
        let mut whole = Grams::new(None, 0);
        for p in 0..3000u32 {
            for _ in 0..rng(&mut seed) % 40 {
                let key = rng(&mut seed) % 200;
                let rows = [rng(&mut seed) % 9, 1, 2];
                let tabs = [0, rng(&mut seed) % 3, 0, 1];
                spilled.add(key, p, rows, tabs);
                whole.add(key, p, rows, tabs);
            }
            spilled.page_done().unwrap();
        }
        let runs = spilled.runs.as_ref().unwrap().at.len();
        assert!(runs > 2 * FAN_IN, "{runs}");
        let (mut a, mut b) = (spilled.finish().unwrap(), whole.finish().unwrap());
        loop {
            let (x, y) = (a.next().unwrap(), b.next().unwrap());
            assert_eq!(x, y);
            if x.is_none() {
                break;
            }
        }
        drop(a);
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            0,
            "temporaries removed"
        );
    }
}
