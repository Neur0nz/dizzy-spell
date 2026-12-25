//! Reading saved sections page by page instead of holding them in RAM.
//!
//! A `PagedFile` is a saved file whose large sections stay on disk. Reading a 4 KiB page of it
//! goes through the `Pager`, which keeps recently read pages under the budget's `Cache` tag:
//!
//! - **Positioned reads, on Windows one handle per reader.** On Unix every reader shares the
//!   file's one descriptor. On Windows a shared synchronous handle serializes reads (4k
//!   IOPS against 75-121% of IOCP with one handle per worker), so a read takes a handle from
//!   the file's pool (opening another when every handle is busy) and puts it back after. The
//!   pool's handles are opened unbuffered (no double caching; equal or faster for cold 4 KiB
//!   reads).
//! - **Checked on first read.** A page read from disk is checked against the file's per-page
//!   checksum (format 2) before anything sees it, and its values against the bound its array
//!   allows, so a reader never indexes out of bounds. A page that fails either is handed out
//!   clamped (every value in bounds) and marks the pager damaged, for the engine to rebuild;
//!   the audit reports the same file.
//! - **Clean-first eviction, no usage counters.** Cached pages are never written, so every
//!   page is clean and evicting one is dropping it. The pool is CLOCK, one reference bit per
//!   page: recency only, no frequency kept (the top 20% of pages take 32-34% of reads, too
//!   flat for counters to pay).
//! - **Read-ahead neither evicts nor is evicted by what it serves.** A page read ahead enters
//!   referenced, so the hand passes it once before it can go, and its first read leaves it
//!   unreferenced, as a page read on demand is after the read that loaded it: a scan's pages
//!   already read go before the pages it has yet to read. One read-ahead asks for at most an
//!   eighth of the cache (`prefetch_room`), so the two a reader keeps in flight fit in a
//!   quarter of it, beside the pages it reads on demand. (With half the cache per read-ahead
//!   and first reads marking pages referenced, a Windows run at a 1 MB cache read 2-4x the
//!   pages and was 3-9x slower than with no read-ahead.)
//! - **Many reads in flight when the next pages are known.** A reader that knows which pages
//!   it will want (a query about to read many names' lists) hands them to `prefetch_start`, which
//!   reads the missing ones on the pager's I/O workers while the reader goes on with pages it
//!   already has. Consecutive pages go in one read.
//! - **Sweeps bypass the cache.** A reader that wants a whole section (a merge, the audit,
//!   saving) reads it through `PagedFile::read_all`, which checks every page and caches none.
//! - **Counted, and for benchmarks modeled.** Every positioned read is counted (`PagerStats`:
//!   reads, bytes, the most in flight). A benchmark or test can set a simulated device
//!   (`set_device`, `crate::device`) that every read of this pager goes through, sleeping or in
//!   virtual time; without one a read costs one atomic load more.

use crate::budget::{Budget, Charge, Tag};
use crate::device::{Device, DeviceSpec, ReadKind};
use crate::hash::{page_seed, xxh64_seeded};
use crate::source::Source;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

// Under `--cfg shuttle` this module's own tests run on shuttle's locks and threads, which
// choose the schedule (`shuttle_tests`).
#[cfg(all(test, shuttle))]
use shuttle::{
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize},
    sync::{Condvar, Mutex},
    thread,
};
#[cfg(not(all(test, shuttle)))]
use std::{
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize},
    sync::{Condvar, Mutex},
    thread,
};

/// Bytes in a page, the unit of reading and checking.
pub(crate) const PAGE: usize = 4096;
/// `u32` values in a page.
pub(crate) const PER_PAGE: usize = PAGE / 4;
/// The fewest pages the cache keeps, whatever the budget: a query's working set of a few
/// pages per segment must fit, or every value read would be a disk read.
const MIN_PAGES: usize = 256;
const SHARDS: usize = 16;
/// I/O workers per pager: reads in flight at once (16-64 keep an SSD busy).
const WORKERS: usize = if cfg!(all(test, shuttle)) { 2 } else { 32 };
/// The most pages one read-ahead asks for: more would be planned on what the query knew too
/// long ago (a sorted walk's bound tightens as it goes).
const MAX_AHEAD: usize = 256;
/// The most consecutive pages one prefetch read takes.
const RUN_PAGES: usize = 16;
/// The most frames dropped from the cache that the pager keeps to read the next pages into
/// (`Pager::frame`): what its workers have in flight, 2 MiB. With the cache full, every page
/// read evicts one, so frames go round instead of being freed by one thread and allocated by
/// another, which with glibc left each worker's arena holding its own high-water mark of
/// freed pages.
const SPARE_FRAMES: usize = RUN_PAGES * WORKERS;
/// The read buffer of a run of pages: room for `RUN_PAGES` and the page that aligns them.
const RUN_BUFFER: usize = (RUN_PAGES + 1) * PAGE;

/// The bytes of a page, checked: little-endian `u32` values (`value`), or records.
pub(crate) type Frame = [u8; PAGE];

/// The `i`-th value of a page.
#[inline]
pub(crate) fn value(page: &Frame, i: usize) -> u32 {
    u32::from_le_bytes(page.as_chunks::<4>().0[i])
}

/// A page's values.
pub(crate) fn values(page: &Frame) -> impl Iterator<Item = u32> + '_ {
    page.as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
}

/// A buffer the operating system can read an unbuffered page into: aligned to the page.
#[repr(C, align(4096))]
struct Aligned([u8; PAGE]);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    file: u64,
    page: u64,
}

/// Multiply-shift hashing of two words: keys are small integers, so SipHash would cost more
/// than the lookup.
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(26) ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type KeyMap = HashMap<Key, usize, BuildHasherDefault<KeyHasher>>;

struct Slot {
    key: Key,
    frame: Arc<Frame>,
    referenced: bool,
    /// Read ahead and not looked up since: entered referenced, so the hand passes it once.
    pending: bool,
    _charge: Charge,
}

#[derive(Default)]
struct Shard {
    map: KeyMap,
    slots: Vec<Slot>,
    hand: usize,
}

impl Shard {
    /// The page to drop next, CLOCK order: the first under the hand not referenced since the
    /// hand last passed it. The hand stops on it. Not empty.
    fn victim(&mut self) -> usize {
        loop {
            if self.hand >= self.slots.len() {
                self.hand = 0;
            }
            let s = &mut self.slots[self.hand];
            if !s.referenced {
                return self.hand;
            }
            s.referenced = false;
            self.hand += 1;
        }
    }

    /// Drop one page, the `victim`; its frame, for `Pager::spare`.
    fn evict(&mut self, frames: &AtomicUsize, wasted: &AtomicU64) -> Option<Arc<Frame>> {
        if self.slots.is_empty() {
            return None;
        }
        let i = self.victim();
        let gone = self.slots.swap_remove(i);
        self.map.remove(&gone.key);
        if let Some(moved) = self.slots.get(i) {
            self.map.insert(moved.key, i);
        }
        frames.fetch_sub(1, Ordering::Relaxed);
        Self::gone(&gone, wasted);
        Some(gone.frame)
    }

    /// Put `slot` in the place of the `victim`, just behind the hand: the hand comes back to
    /// it only after passing every other page. Not empty. The victim's frame, for
    /// `Pager::spare`.
    fn replace(&mut self, slot: Slot, wasted: &AtomicU64) -> Arc<Frame> {
        let i = self.victim();
        let key = slot.key;
        let gone = std::mem::replace(&mut self.slots[i], slot);
        self.map.remove(&gone.key);
        self.map.insert(key, i);
        self.hand = i + 1;
        Self::gone(&gone, wasted);
        gone.frame
    }

    /// A page read ahead and dropped before any read of it is counted `wasted`.
    fn gone(slot: &Slot, wasted: &AtomicU64) {
        if slot.pending {
            wasted.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What the pager has done, for reports and benchmarks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PagerStats {
    /// Page reads served from the cache.
    pub hits: u64,
    /// Pages read from disk into the cache.
    pub misses: u64,
    /// Pages read from disk by sweeps, not cached.
    pub swept: u64,
    /// Of `misses`, the pages read ahead by `prefetch`.
    pub prefetched: u64,
    /// Of `prefetched`, the pages evicted before anything read them.
    pub wasted: u64,
    /// Pages in the cache now.
    pub pages: u64,
    /// Whether a page failed its checksum, its bounds or its read.
    pub damaged: bool,
    /// Positioned reads issued (a read-ahead run of consecutive pages is one read).
    pub reads: u64,
    /// Bytes those reads read.
    pub bytes: u64,
    /// The most reads in flight at once, on this machine, since the pager started or
    /// `reset_max_in_flight`.
    pub max_in_flight: u64,
    /// With a simulated device (`set_device`), its latest completion, ns from when it was set:
    /// in virtual mode, the time the device would have taken for every read so far, readers
    /// waiting on it. 0 without one.
    pub device_ns: u64,
}

struct Inner {
    budget: Budget,
    shards: Vec<Mutex<Shard>>,
    frames: AtomicUsize,
    next_file: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    swept: AtomicU64,
    prefetched: AtomicU64,
    wasted: AtomicU64,
    damaged: AtomicBool,
    io: OnceLock<Arc<IoPool>>,
    reads: AtomicU64,
    bytes: AtomicU64,
    in_flight: AtomicU64,
    max_in_flight: AtomicU64,
    /// Benchmarks and tests only: the simulated device every read goes through, see
    /// `set_device`. `device_on` says whether there is one, so that without one a read costs
    /// one load more.
    device: Mutex<Option<Arc<Device>>>,
    device_on: AtomicBool,
    /// Frames no one holds, to read pages into; charged to `Scratch`.
    spares: Mutex<Spares>,
    read_ahead: AtomicBool,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(io) = self.io.get() {
            io.close();
        }
    }
}

/// A read for the I/O workers, given a read buffer to use (`RUN_BUFFER` bytes or more).
type Job = Box<dyn FnOnce(&mut Vec<u8>) + Send>;

/// Frames dropped from the cache that no reader holds, kept for the next pages read.
struct Spares {
    frames: Vec<Arc<Frame>>,
    charge: Charge,
}

/// The pager's I/O workers: a queue of reads and threads that take them, started on the first
/// prefetch. They stop when the pager is dropped.
struct IoPool {
    queue: Mutex<(VecDeque<Job>, bool)>,
    ready: Condvar,
    /// The workers' read buffers, one each, under `Io`.
    _charge: Mutex<Option<Charge>>,
}

impl IoPool {
    fn start(budget: &Budget) -> Arc<IoPool> {
        let io = Arc::new(IoPool {
            queue: Mutex::new((VecDeque::new(), false)),
            ready: Condvar::new(),
            _charge: Mutex::new(None),
        });
        let mut started = 0;
        for i in 0..WORKERS {
            let w = io.clone();
            // Each worker reads through one buffer for its life, made here, instead of one a
            // run; the frames it fills are spares (`Pager::frame`) once the cache is full.
            let mut buf = vec![0u8; RUN_BUFFER];
            let spawned = thread::Builder::new()
                .name(format!("dizzy-io-{i}"))
                .stack_size(256 << 10)
                .spawn(move || {
                    while let Some(job) = w.next(true) {
                        job(&mut buf)
                    }
                });
            if spawned.is_err() {
                // Fewer workers: the thread that prefetches also runs jobs while it waits.
                break;
            }
            started += 1;
        }
        *io._charge.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(budget.charge(Tag::Io, (started * RUN_BUFFER) as u64));
        io
    }

    /// The next job; with `block`, waits for one until the pool closes.
    fn next(&self, block: bool) -> Option<Job> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(j) = q.0.pop_front() {
                return Some(j);
            }
            if q.1 || !block {
                return None;
            }
            q = self.ready.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn push(&self, jobs: Vec<Job>) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let n = jobs.len();
        q.0.extend(jobs);
        drop(q);
        // As many workers as there is work for: the others would wake to an empty queue.
        for _ in 0..n.min(WORKERS) {
            self.ready.notify_one();
        }
    }

    fn close(&self) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
        self.ready.notify_all();
    }
}

/// The reads of one `prefetch_start`, until they are done.
pub(crate) struct Reading {
    io: Arc<IoPool>,
    latch: Arc<Latch>,
    /// In virtual time, the device and when the reads complete on it.
    modeled: Option<(Arc<Device>, u64)>,
}

impl Reading {
    /// Wait until every page asked for is cached, running queued reads meanwhile: with no
    /// worker started they still run.
    pub(crate) fn wait(self) {
        let mut buf = Vec::new();
        while *self.latch.left.lock().unwrap_or_else(|e| e.into_inner()) > 0 {
            match self.io.next(false) {
                Some(job) => job(&mut buf),
                None => break,
            }
        }
        let mut left = self.latch.left.lock().unwrap_or_else(|e| e.into_inner());
        while *left > 0 {
            left = self
                .latch
                .done
                .wait(left)
                .unwrap_or_else(|e| e.into_inner());
        }
        if let Some((dev, done)) = self.modeled {
            dev.waited(done);
        }
    }
}

/// Counts down the jobs of one prefetch.
struct Latch {
    left: Mutex<usize>,
    done: Condvar,
}

impl Latch {
    fn count_down(&self) {
        let mut l = self.left.lock().unwrap_or_else(|e| e.into_inner());
        *l -= 1;
        if *l == 0 {
            self.done.notify_all();
        }
    }
}

/// The page cache of an index's paged sections, under a budget. Clones share one cache.
#[derive(Clone)]
pub struct Pager(Arc<Inner>);

impl std::fmt::Debug for Pager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pager")
            .field("stats", &self.stats())
            .finish()
    }
}

impl Pager {
    /// Whether `other` is this pager (a clone of it), not another with the same settings.
    pub(crate) fn same(&self, other: &Pager) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn new(budget: Budget) -> Pager {
        let spares = budget.charge(Tag::Scratch, 0);
        Pager(Arc::new(Inner {
            budget,
            shards: (0..SHARDS).map(|_| Mutex::default()).collect(),
            frames: AtomicUsize::new(0),
            next_file: AtomicU64::new(1),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            swept: AtomicU64::new(0),
            prefetched: AtomicU64::new(0),
            wasted: AtomicU64::new(0),
            damaged: AtomicBool::new(false),
            io: OnceLock::new(),
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            in_flight: AtomicU64::new(0),
            max_in_flight: AtomicU64::new(0),
            device: Mutex::new(None),
            device_on: AtomicBool::new(false),
            spares: Mutex::new(Spares {
                frames: Vec::new(),
                charge: spares,
            }),
            read_ahead: AtomicBool::new(true),
        }))
    }

    pub fn budget(&self) -> &Budget {
        &self.0.budget
    }

    /// Whether a page read since this pager started failed its checksum, its bounds or its
    /// read (see `PagerStats::damaged`).
    pub fn damaged(&self) -> bool {
        self.0.damaged.load(Ordering::Relaxed)
    }

    pub fn stats(&self) -> PagerStats {
        let i = &self.0;
        PagerStats {
            hits: i.hits.load(Ordering::Relaxed),
            misses: i.misses.load(Ordering::Relaxed),
            swept: i.swept.load(Ordering::Relaxed),
            prefetched: i.prefetched.load(Ordering::Relaxed),
            wasted: i.wasted.load(Ordering::Relaxed),
            pages: i.frames.load(Ordering::Relaxed) as u64,
            damaged: i.damaged.load(Ordering::Relaxed),
            reads: i.reads.load(Ordering::Relaxed),
            bytes: i.bytes.load(Ordering::Relaxed),
            max_in_flight: i.max_in_flight.load(Ordering::Relaxed),
            device_ns: self.device().map_or(0, |d| d.end_ns()),
        }
    }

    /// Drop every cached page: the next read of each comes from disk. For benchmarks of cold
    /// reads, and for giving memory back under pressure. Up to `SPARE_FRAMES` of the frames
    /// are kept for the pages read next; the rest are freed.
    pub fn clear(&self) {
        for sh in &self.0.shards {
            let mut sh = sh.lock().unwrap_or_else(|e| e.into_inner());
            let n = sh.slots.len();
            for slot in sh.slots.drain(..) {
                self.spare(slot.frame);
            }
            sh.map.clear();
            sh.hand = 0;
            self.0.frames.fetch_sub(n, Ordering::Relaxed);
        }
    }

    /// A frame to read a page into, held by the caller alone: a spare one, else a new one.
    /// Its values are whatever it held; the reader overwrites every one.
    fn frame(&self) -> Arc<Frame> {
        let mut s = self.0.spares.lock().unwrap_or_else(|e| e.into_inner());
        match s.frames.pop() {
            Some(f) => {
                let bytes = (s.frames.len() * PAGE) as u64;
                s.charge.set(bytes);
                f
            }
            None => {
                drop(s);
                Arc::new([0; PAGE])
            }
        }
    }

    /// Keep `f`, a frame dropped from the cache, for the next page read, if no reader holds
    /// it and fewer than `SPARE_FRAMES` are kept; else it is freed.
    fn spare(&self, mut f: Arc<Frame>) {
        if Arc::get_mut(&mut f).is_none() {
            return;
        }
        let mut s = self.0.spares.lock().unwrap_or_else(|e| e.into_inner());
        if s.frames.len() < SPARE_FRAMES {
            s.frames.push(f);
            let bytes = (s.frames.len() * PAGE) as u64;
            s.charge.set(bytes);
        }
    }

    /// For benchmarks and tests on a machine whose disk is not the one to model: every read
    /// through the pager then also goes through one simulated device shared by all of them
    /// (`crate::device`), sleeping or in virtual time. `None` turns it off. A new device starts
    /// idle at time 0.
    #[doc(hidden)]
    pub fn set_device(&self, spec: Option<DeviceSpec>) {
        let mut d = self.0.device.lock().unwrap_or_else(|e| e.into_inner());
        *d = spec.map(|s| Arc::new(Device::new(s)));
        self.0.device_on.store(d.is_some(), Ordering::Relaxed);
    }

    /// The simulated device, if one is set.
    #[doc(hidden)]
    pub fn device(&self) -> Option<Arc<Device>> {
        if !self.0.device_on.load(Ordering::Relaxed) {
            return None;
        }
        self.0
            .device
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Start counting `PagerStats::max_in_flight` again.
    #[doc(hidden)]
    pub fn reset_max_in_flight(&self) {
        self.0.max_in_flight.store(0, Ordering::Relaxed);
    }

    /// Whether queries read ahead (`prefetch`); on unless a benchmark turns it off to compare.
    #[doc(hidden)]
    pub fn set_read_ahead(&self, on: bool) {
        self.0.read_ahead.store(on, Ordering::Relaxed);
    }

    pub(crate) fn reads_ahead(&self) -> bool {
        self.0.read_ahead.load(Ordering::Relaxed)
    }

    /// The most pages the cache may hold now.
    fn capacity(&self) -> usize {
        let room = self.0.budget.room_for(Tag::Cache);
        ((room / PAGE as u64).min(usize::MAX as u64 / 2) as usize).max(MIN_PAGES)
    }

    fn shard(&self, k: &Key) -> &Mutex<Shard> {
        let mut h = KeyHasher::default();
        h.write_u64(k.file);
        h.write_u64(k.page);
        &self.0.shards[(h.finish() >> 60) as usize % SHARDS]
    }

    fn cached(&self, k: Key) -> bool {
        let sh = self.shard(&k).lock().unwrap_or_else(|e| e.into_inner());
        sh.map.contains_key(&k)
    }

    /// The most pages one `prefetch` should ask for, so that what it reads is still cached
    /// when the reader gets to it: an eighth of the cache, so that the batch being read and
    /// the one being used take at most a quarter of it, and the hand, which passes a page
    /// read ahead once, comes back to one only after most of the cache has been replaced.
    pub(crate) fn prefetch_room(&self) -> usize {
        (self.capacity() / 8).min(MAX_AHEAD)
    }

    /// Start reading the pages `want` names (sections and page numbers in them) into the
    /// cache, many at once on the I/O workers; `Reading::wait` returns once they are all
    /// cached. Pages already cached are not read; consecutive pages of a file are read
    /// together. `want` is left empty.
    pub(crate) fn prefetch_start(&self, want: &mut Vec<(&OnDisk, usize)>) -> Option<Reading> {
        self.start(
            want.drain(..)
                .map(|(d, p)| (&d.file, d.at / PAGE as u64 + p as u64, d.max)),
        )
    }

    /// `prefetch_start` of pages given by their file, their number in it and the largest value
    /// they may hold.
    fn start<'a>(
        &self,
        want: impl Iterator<Item = (&'a Arc<PagedFile>, u64, u32)>,
    ) -> Option<Reading> {
        let mut keys: Vec<(&Arc<PagedFile>, u64, u32)> = want
            .filter(|&(f, page, _)| !self.cached(Key { file: f.id, page }))
            .collect();
        if keys.is_empty() {
            return None;
        }
        keys.sort_unstable_by_key(|&(f, p, _)| (f.id, p));
        keys.dedup_by_key(|&mut (f, p, _)| (f.id, p));
        // Runs of consecutive pages of one section.
        let mut jobs: Vec<(Arc<PagedFile>, u64, usize, u32)> = Vec::new();
        for &(f, p, m) in &keys {
            match jobs.last_mut() {
                Some((file, at, n, max))
                    if file.id == f.id
                        && *max == m
                        && *n < RUN_PAGES
                        && *at / PAGE as u64 + *n as u64 == p =>
                {
                    *n += 1
                }
                _ => jobs.push((f.clone(), p * PAGE as u64, 1, m)),
            }
        }
        self.0
            .misses
            .fetch_add(keys.len() as u64, Ordering::Relaxed);
        self.0
            .prefetched
            .fetch_add(keys.len() as u64, Ordering::Relaxed);
        // In virtual time the reads are placed on the device now, in this order, at this
        // thread's clock; the workers' reads of them are not modeled again.
        let modeled = self.device().filter(|d| d.spec().virtual_time).map(|d| {
            let done = d.start(
                jobs.iter()
                    .map(|(f, at, n, _)| (f.id, *at, (n * PAGE) as u64)),
            );
            (d, done)
        });
        let io = self
            .0
            .io
            .get_or_init(|| IoPool::start(&self.0.budget))
            .clone();
        let latch = Arc::new(Latch {
            left: Mutex::new(jobs.len()),
            done: Condvar::new(),
        });
        let jobs: Vec<Job> = jobs
            .into_iter()
            .map(|(file, at, n, max)| {
                let latch = latch.clone();
                Box::new(move |buf: &mut Vec<u8>| {
                    let mut frames: Vec<Arc<Frame>> = (0..n).map(|_| file.pager.frame()).collect();
                    file.load_run(at, max, ReadKind::Ahead, buf, &mut frames);
                    for (k, f) in frames.into_iter().enumerate() {
                        let at = at + (k * PAGE) as u64;
                        file.pager.insert(file.key(at), f, true);
                    }
                    latch.count_down();
                }) as Job
            })
            .collect();
        if modeled.is_some() {
            // In virtual time the reads run here, before the reader goes on: what is cached
            // then does not hang on how the workers were scheduled, so the same queries read
            // the same pages, and the device's time is already placed.
            let mut buf = Vec::new();
            jobs.into_iter().for_each(|j| j(&mut buf));
        } else {
            io.push(jobs);
        }
        Some(Reading { io, latch, modeled })
    }

    fn lookup(&self, k: Key) -> Option<Arc<Frame>> {
        let mut sh = self.shard(&k).lock().unwrap_or_else(|e| e.into_inner());
        let &i = sh.map.get(&k)?;
        let s = &mut sh.slots[i];
        // The first read of a page read ahead is the read a page read on demand gets when it
        // is loaded: it leaves the page unreferenced. Marking it would keep a scan's pages
        // already read over the ones it has yet to read.
        s.referenced = !std::mem::replace(&mut s.pending, false);
        Some(s.frame.clone())
    }

    /// Cache a page; `ahead` when it was read ahead (`prefetch_start`) and no one has read it.
    fn insert(&self, k: Key, frame: Arc<Frame>, ahead: bool) {
        let cap = self.capacity();
        let mut sh = self.shard(&k).lock().unwrap_or_else(|e| e.into_inner());
        if sh.map.contains_key(&k) {
            self.spare(frame);
            return;
        }
        // Evict from this shard only: shards fill evenly, so the total stays near the cap
        // without a global lock. Over the cap (it shrank), drop pages until at it.
        while self.0.frames.load(Ordering::Relaxed) > cap && !sh.slots.is_empty() {
            if let Some(f) = sh.evict(&self.0.frames, &self.0.wasted) {
                self.spare(f);
            }
        }
        let slot = Slot {
            key: k,
            frame,
            referenced: ahead,
            pending: ahead,
            _charge: self.0.budget.charge(Tag::Cache, PAGE as u64),
        };
        if self.0.frames.load(Ordering::Relaxed) >= cap && !sh.slots.is_empty() {
            let f = sh.replace(slot, &self.0.wasted);
            self.spare(f);
            return;
        }
        let i = sh.slots.len();
        sh.slots.push(slot);
        sh.map.insert(k, i);
        self.0.frames.fetch_add(1, Ordering::Relaxed);
    }

    fn forget(&self, file: u64) {
        for sh in &self.0.shards {
            let mut sh = sh.lock().unwrap_or_else(|e| e.into_inner());
            let before = sh.slots.len();
            if !sh.slots.iter().any(|s| s.key.file == file) {
                continue;
            }
            let (gone, kept): (Vec<Slot>, Vec<Slot>) = std::mem::take(&mut sh.slots)
                .into_iter()
                .partition(|s| s.key.file == file);
            sh.slots = kept;
            for slot in gone {
                self.spare(slot.frame);
            }
            let gone = before - sh.slots.len();
            if gone > 0 {
                let Shard { map, slots, hand } = &mut *sh;
                map.clear();
                map.extend(slots.iter().enumerate().map(|(i, s)| (s.key, i)));
                *hand = 0;
                self.0.frames.fetch_sub(gone, Ordering::Relaxed);
            }
        }
    }

    fn damage(&self) {
        self.0.damaged.store(true, Ordering::Relaxed);
    }
}

/// A saved file some of whose sections are read through the pager.
pub(crate) struct PagedFile {
    pager: Pager,
    id: u64,
    nonce: u64,
    /// Where the data pages start: the header's length.
    head: u64,
    /// The checksum of each data page.
    sums: Vec<u64>,
    /// The file as it was opened: read through when it gives no more handles (`Source::reopen`).
    source: Box<dyn Source>,
    /// Further handles, not in use.
    pool: Mutex<Vec<Box<dyn Source>>>,
}

impl PagedFile {
    pub(crate) fn new(
        pager: &Pager,
        src: Box<dyn Source>,
        nonce: u64,
        head: u64,
        sums: Vec<u64>,
    ) -> Arc<PagedFile> {
        Arc::new(PagedFile {
            id: pager.0.next_file.fetch_add(1, Ordering::Relaxed),
            pager: pager.clone(),
            nonce,
            head,
            sums,
            source: src,
            pool: Mutex::new(Vec::new()),
        })
    }

    /// The pager this file is read through.
    pub(crate) fn pager(&self) -> &Pager {
        &self.pager
    }

    /// Another handle to this file, if one can be opened and it is this file: the name may
    /// since stand for another file (a fresh index saved over this one), told by its nonce.
    fn fresh_handle(&self) -> Option<Box<dyn Source>> {
        let h = self.source.reopen().ok()??;
        let mut head = Box::new(Aligned([0u8; PAGE]));
        h.read_at(0, &mut head.0).ok()?;
        let nonce = u64::from_le_bytes(head.0[24..32].try_into().expect("8 bytes"));
        (nonce == self.nonce).then_some(h)
    }

    /// Read whole pages at byte `at` of the file into `buf`; `kind` says why, for the counters,
    /// traces and the simulated device.
    fn read_pages(&self, at: u64, buf: &mut [u8], kind: ReadKind) -> io::Result<()> {
        let p = &self.pager.0;
        p.reads.fetch_add(1, Ordering::Relaxed);
        p.bytes.fetch_add(buf.len() as u64, Ordering::Relaxed);
        let n = p.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        p.max_in_flight.fetch_max(n, Ordering::Relaxed);
        let traced = crate::source::tracing();
        if traced {
            crate::source::read_kind(kind);
        }
        let r = self.read_handle(at, buf);
        if traced {
            crate::source::read_kind(ReadKind::Other);
        }
        p.in_flight.fetch_sub(1, Ordering::Relaxed);
        if let Some(d) = self.pager.device() {
            // In virtual time a read-ahead was placed when it started.
            if !(d.spec().virtual_time && kind == ReadKind::Ahead) {
                d.read(self.id, at, buf.len() as u64);
            }
        }
        r
    }

    fn read_handle(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let taken = self.pool.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let Some(h) = taken.or_else(|| self.fresh_handle()) else {
            return self.source.read_at(at, buf);
        };
        let r = h.read_at(at, buf);
        self.pool.lock().unwrap_or_else(|e| e.into_inner()).push(h);
        r
    }

    fn sum_ok(&self, at: u64, page: &[u8]) -> bool {
        let p = (at - self.head) / PAGE as u64;
        self.sums
            .get(p as usize)
            .is_some_and(|&s| xxh64_seeded(page, page_seed(self.nonce, p)) == s)
    }

    /// The page-aligned stretch of `raw` for `n` pages, as an unbuffered read needs, in safe
    /// Rust: `raw` grown to room for one more page (and kept so by its owner, from run to run).
    fn aligned(raw: &mut Vec<u8>, n: usize) -> &mut [u8] {
        if raw.len() < (n + 1) * PAGE {
            raw.resize((n + 1) * PAGE, 0);
        }
        let skip = (PAGE - raw.as_ptr() as usize % PAGE) % PAGE;
        &mut raw[skip..skip + n * PAGE]
    }

    /// Copy `page`, the page at byte `at` as read (`read`: the read succeeded), to `dst`,
    /// checked, its values clamped to `max`. Never fails: a page that cannot be read or fails a
    /// check comes back in bounds (zeros when its sum fails) and marks the pager damaged.
    fn check_into(&self, at: u64, page: &Frame, read: bool, max: u32, dst: &mut Frame) {
        if !(read && self.sum_ok(at, page)) {
            self.pager.damage();
            dst.fill(0);
            return;
        }
        *dst = *page;
        if max < u32::MAX && values(page).fold(false, |over, x| over | (x > max)) {
            for b in dst.as_chunks_mut::<4>().0 {
                *b = u32::from_le_bytes(*b).min(max).to_le_bytes();
            }
            self.pager.damage();
        }
    }

    /// Read and check as many pages as `frames` holds from byte `at` in one read, into
    /// `frames` (each held by the caller alone), values clamped to `max`, through `raw`, the
    /// caller's read buffer; `kind` as for `read_pages`.
    fn load_run(
        &self,
        at: u64,
        max: u32,
        kind: ReadKind,
        raw: &mut Vec<u8>,
        frames: &mut [Arc<Frame>],
    ) {
        let buf = Self::aligned(raw, frames.len());
        let read = self.read_pages(at, buf, kind).is_ok();
        for (k, (page, f)) in buf.as_chunks::<PAGE>().0.iter().zip(frames).enumerate() {
            let f = Arc::get_mut(f).expect("a frame no one else holds");
            self.check_into(at + (k * PAGE) as u64, page, read, max, f);
        }
    }

    /// One page, into a frame of its own, read through a buffer on the stack.
    fn load(&self, at: u64, max: u32) -> Arc<Frame> {
        let mut buf = Aligned([0u8; PAGE]);
        let read = self.read_pages(at, &mut buf.0, ReadKind::Demand).is_ok();
        let mut f = self.pager.frame();
        let dst = Arc::get_mut(&mut f).expect("a frame no one else holds");
        self.check_into(at, &buf.0, read, max, dst);
        f
    }

    fn key(&self, at: u64) -> Key {
        Key {
            file: self.id,
            page: at / PAGE as u64,
        }
    }

    /// The page at byte `at` (page-aligned), from the cache or from disk.
    pub(crate) fn page(&self, at: u64, max: u32) -> Arc<Frame> {
        let k = self.key(at);
        if let Some(f) = self.pager.lookup(k) {
            self.pager.0.hits.fetch_add(1, Ordering::Relaxed);
            return f;
        }
        self.pager.0.misses.fetch_add(1, Ordering::Relaxed);
        let f = self.load(at, max);
        self.pager.insert(k, f.clone(), false);
        f
    }

    /// The file's nonce, a hash of what it holds: files with the same contents have the same.
    pub(crate) fn nonce(&self) -> u64 {
        self.nonce
    }

    /// Heap bytes held besides the page cache: the pages' checksums.
    pub(crate) fn resident_bytes(&self) -> usize {
        self.sums.capacity() * 8
    }

    /// Where the data pages start: the header's length.
    pub(crate) fn head(&self) -> u64 {
        self.head
    }

    /// The data pages from byte `at` (page-aligned) to the end of the file.
    pub(crate) fn pages_from(&self, at: u64) -> u64 {
        (self.sums.len() as u64).saturating_sub(at.saturating_sub(self.head) / PAGE as u64)
    }

    /// `dst.len()` pages from byte `at` (page-aligned) in one read, each checked and clamped
    /// to `max`, into `dst`; none cached. `raw` is the caller's read buffer, kept from run to
    /// run. For a reader that goes through a section in order and keeps what it read itself
    /// (`TinyComparer`): one read of a run instead of one per page, on Windows each straight
    /// from the disk.
    pub(crate) fn run_into(&self, at: u64, max: u32, raw: &mut Vec<u8>, dst: &mut [Frame]) {
        let buf = Self::aligned(raw, dst.len());
        let read = self.read_pages(at, buf, ReadKind::Sweep).is_ok();
        for (k, (page, f)) in buf
            .as_chunks::<PAGE>()
            .0
            .iter()
            .zip(dst.iter_mut())
            .enumerate()
        {
            self.check_into(at + (k * PAGE) as u64, page, read, max, f);
        }
        self.pager
            .0
            .misses
            .fetch_add(dst.len() as u64, Ordering::Relaxed);
    }

    /// `Pager::prefetch_start` for the pages `pages` of the section at byte `at`, whose values
    /// have no bound.
    pub(crate) fn prefetch_start(self: &Arc<Self>, at: u64, pages: &[u64]) -> Option<Reading> {
        let first = at / PAGE as u64;
        self.pager
            .start(pages.iter().map(|&p| (self, first + p, u32::MAX)))
    }

    /// `n` pages from byte `at`, each checked, clamped to `max` and handed to `f` in order; none
    /// cached, read 64 at a time.
    fn sweep(&self, at: u64, n: usize, max: u32, mut f: impl FnMut(&Frame)) {
        const RUN: usize = 64;
        // One read buffer and one page for the whole sweep.
        let (mut raw, mut page) = (Vec::new(), [0; PAGE]);
        let mut p = 0;
        while p < n {
            let run = (n - p).min(RUN);
            let at = at + (p * PAGE) as u64;
            let buf = Self::aligned(&mut raw, run);
            let read = self.read_pages(at, buf, ReadKind::Sweep).is_ok();
            for (k, b) in buf.as_chunks::<PAGE>().0.iter().enumerate() {
                self.check_into(at + (k * PAGE) as u64, b, read, max, &mut page);
                f(&page);
            }
            self.pager.0.swept.fetch_add(run as u64, Ordering::Relaxed);
            p += run;
        }
    }

    /// `len` values from byte `at`, as `sweep`.
    pub(crate) fn read_all(&self, at: u64, len: usize, max: u32) -> Vec<u32> {
        let mut out = Vec::with_capacity(len);
        self.sweep(at, len.div_ceil(PER_PAGE), max, |page| {
            out.extend(values(page).take(len - out.len()));
        });
        out
    }

    /// The bytes of `n` pages from byte `at`, as `sweep`.
    pub(crate) fn read_bytes(&self, at: u64, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n * PAGE);
        self.sweep(at, n, u32::MAX, |page| out.extend_from_slice(page));
        out
    }
}

impl PagedFile {
    /// Whether any page its pager read (of this file or another) failed a check.
    pub(crate) fn damaged(&self) -> bool {
        self.pager.0.damaged.load(Ordering::Relaxed)
    }

    /// Mark the pager damaged: a reader found a value that does not fit the file (a forged
    /// or broken file whose sums hold), for the engine to rebuild.
    pub(crate) fn mark_damaged(&self) {
        self.pager.damage();
    }
}

impl Drop for PagedFile {
    fn drop(&mut self) {
        self.pager.forget(self.id);
    }
}

/// A section of `u32` values on disk.
#[derive(Clone)]
pub(crate) struct OnDisk {
    pub(crate) file: Arc<PagedFile>,
    /// The section's first byte in the file, page-aligned.
    pub(crate) at: u64,
    pub(crate) len: usize,
    /// The largest value the array may hold; larger ones are damage.
    pub(crate) max: u32,
}

impl OnDisk {
    pub(crate) fn new(file: Arc<PagedFile>, at: u64, len: usize, max: u32) -> OnDisk {
        debug_assert!(at.is_multiple_of(PAGE as u64));
        OnDisk { file, at, len, max }
    }

    pub(crate) fn pager(&self) -> &Pager {
        &self.file.pager
    }

    pub(crate) fn page(&self, p: usize) -> Arc<Frame> {
        self.file.page(self.at + (p * PAGE) as u64, self.max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file holding `v` as one paged section, read through `pager`: a header page carrying
    /// the nonce where a saved file has it, then the data pages, each with its checksum.
    pub(super) fn test_file(pager: &Pager, v: &[u32], max: u32) -> crate::paged::U32s {
        let nonce = 0x5EED_u64;
        let mut bytes = vec![0u8; PAGE];
        bytes[24..32].copy_from_slice(&nonce.to_le_bytes());
        bytes.extend(v.iter().flat_map(|x| x.to_le_bytes()));
        bytes.resize(bytes.len().next_multiple_of(PAGE), 0);
        let sums = bytes[PAGE..]
            .chunks(PAGE)
            .enumerate()
            .map(|(i, page)| xxh64_seeded(page, page_seed(nonce, i as u64)))
            .collect();
        let f = PagedFile::new(pager, Box::new(bytes), nonce, PAGE as u64, sums);
        crate::paged::U32s::Disk(OnDisk::new(f, PAGE as u64, v.len(), max))
    }

    pub(super) fn values(n: usize) -> Vec<u32> {
        (0..n as u32)
            .map(|i| i.wrapping_mul(2_654_435_761) % 1000)
            .collect()
    }

    #[test]
    fn reads_match_ram_and_the_cache_stays_under_the_budget() {
        let v = values(PER_PAGE * 300 + 17);
        let pager = Pager::new(Budget::new(Some(0)));
        let d = test_file(&pager, &v, 999);
        assert_eq!(d.len(), v.len());
        for i in (0..v.len()).step_by(97) {
            assert_eq!(d.get(i), v[i]);
        }
        assert_eq!(&*d.range(1000, 5000), &v[1000..5000]);
        assert_eq!(&*d.load(), &v[..]);
        let mut c = d.cursor();
        assert!((0..v.len()).all(|i| c.get(i) == v[i]));
        let s = pager.stats();
        assert!(s.pages as usize <= MIN_PAGES, "{s:?}");
        assert_eq!(pager.budget().used(Tag::Cache), s.pages * PAGE as u64);
        assert!(!s.damaged);
        pager.clear();
        assert_eq!(pager.budget().used(Tag::Cache), 0);
    }

    #[test]
    fn a_full_cache_reads_into_the_frames_it_evicts() {
        let v = values(PER_PAGE * 600);
        let pager = Pager::new(Budget::new(Some(0)));
        let d = test_file(&pager, &v, 999);
        let crate::paged::U32s::Disk(disk) = &d else {
            panic!("on disk")
        };
        let mut seen = std::collections::HashSet::new();
        for p in 0..600 {
            let f = disk.page(p);
            assert!(super::values(&f).eq(v[p * PER_PAGE..(p + 1) * PER_PAGE].iter().copied()));
            seen.insert(Arc::as_ptr(&f) as usize);
        }
        // The cache holds `MIN_PAGES`; past them, each page read went into the frame of one
        // evicted before it.
        assert!(
            seen.len() <= MIN_PAGES + 2,
            "{} frames for 600 pages",
            seen.len()
        );
        let spare = pager.budget().used(Tag::Scratch);
        assert!(spare <= (SPARE_FRAMES * PAGE) as u64, "{spare}");
        pager.clear();
        assert_eq!(pager.budget().used(Tag::Cache), 0);
        assert!(pager.budget().used(Tag::Scratch) <= (SPARE_FRAMES * PAGE) as u64);
    }

    #[test]
    fn prefetched_pages_are_cached_and_read_as_in_ram() {
        let v = values(PER_PAGE * 100 + 5);
        let pager = Pager::new(Budget::new(None));
        let d = test_file(&pager, &v, 999);
        let crate::paged::U32s::Disk(disk) = &d else {
            panic!("on disk")
        };
        // Scattered, repeated and consecutive pages.
        let pages = [3, 4, 5, 6, 40, 3, 99, 100, 0, 41];
        let mut want: Vec<_> = pages.iter().map(|&p| (disk, p)).collect();
        pager
            .prefetch_start(&mut want)
            .expect("pages to read")
            .wait();
        assert!(want.is_empty());
        let s = pager.stats();
        assert_eq!((s.prefetched, s.pages), (9, 9), "{s:?}");
        let mut want: Vec<_> = pages.iter().map(|&p| (disk, p)).collect();
        assert!(pager.prefetch_start(&mut want).is_none(), "all cached");
        for &p in &pages {
            let i = p * PER_PAGE;
            assert_eq!(
                &*d.range(i, (i + PER_PAGE).min(v.len())),
                &v[i..(i + PER_PAGE).min(v.len())]
            );
        }
        assert_eq!(pager.stats().misses, 9);
        assert!(!pager.stats().damaged);
    }

    #[test]
    fn a_scan_read_ahead_in_the_least_cache_reads_each_page_once() {
        // Four times the pages the cache holds, read in order a batch at a time as a query
        // reads ahead, in the worst order: each batch read in full before the one before it is
        // used. Every page is read once, and none read ahead is evicted before its read.
        let v = values(PER_PAGE * MIN_PAGES * 4);
        let pager = Pager::new(Budget::new(Some(0)));
        let d = test_file(&pager, &v, 999);
        let crate::paged::U32s::Disk(disk) = &d else {
            panic!("on disk")
        };
        let room = pager.prefetch_room();
        assert!(room > 0 && room * 4 <= pager.capacity() / 2, "{room}");
        let pages = MIN_PAGES * 4;
        let batch = |k: usize| k * room..((k + 1) * room).min(pages);
        let read = |k: usize| {
            let mut want: Vec<_> = batch(k).map(|p| (disk, p)).collect();
            if let Some(r) = pager.prefetch_start(&mut want) {
                r.wait();
            }
        };
        read(0);
        for k in 0..pages.div_ceil(room) {
            read(k + 1);
            for p in batch(k) {
                assert_eq!(value(&disk.page(p), 0), v[p * PER_PAGE]);
            }
        }
        let s = pager.stats();
        assert_eq!(
            (s.misses, s.prefetched, s.wasted),
            (pages as u64, pages as u64, 0)
        );
        assert!(s.pages as usize <= MIN_PAGES, "{s:?}");
    }

    #[test]
    fn values_out_of_bounds_are_clamped_and_reported() {
        let v = vec![1, 2, 50, 3];
        let pager = Pager::new(Budget::new(None));
        let d = test_file(&pager, &v, 10);
        assert_eq!(d.get(2), 10);
        assert!(pager.stats().damaged);
    }

    #[test]
    fn a_dropped_file_leaves_the_cache() {
        let pager = Pager::new(Budget::new(None));
        let d = test_file(&pager, &values(PER_PAGE * 4), 999);
        let _ = d.load();
        let mut c = d.cursor();
        (0..PER_PAGE * 4).step_by(PER_PAGE).for_each(|i| {
            c.get(i);
        });
        assert_eq!(pager.stats().pages, 4);
        drop(c);
        drop(d);
        assert_eq!(pager.stats().pages, 0);
        assert_eq!(pager.budget().used(Tag::Cache), 0);
    }
}

/// The page cache on random thread schedules (the gate's `shuttle` step): readers, reading
/// ahead, clearing and the end of the pager at once.
#[cfg(all(test, shuttle))]
mod shuttle_tests {
    use super::tests::{test_file, values};
    use super::*;

    const PAGES: usize = 5;

    fn read(d: &crate::paged::U32s, v: &[u32], p: usize) {
        let i = p * PER_PAGE;
        assert_eq!(&*d.range(i, i + PER_PAGE), &v[i..i + PER_PAGE]);
    }

    fn ahead(pager: &Pager, d: &crate::paged::U32s, pages: &[usize]) -> Option<Reading> {
        let crate::paged::U32s::Disk(disk) = d else {
            panic!("on disk")
        };
        let mut want: Vec<_> = pages.iter().map(|&p| (disk, p)).collect();
        pager.prefetch_start(&mut want)
    }

    #[test]
    fn reads_beside_read_ahead_and_a_clear_see_the_right_pages() {
        let v = Arc::new(values(PER_PAGE * PAGES));
        testkit::shuttle::check(move || {
            let pager = Pager::new(Budget::new(None));
            let d = Arc::new(test_file(&pager, &v, 999));
            // The workers start here, on one thread: `OnceLock` is not one of shuttle's.
            ahead(&pager, &d, &[4]).expect("not cached yet").wait();
            let threads = [
                thread::spawn({
                    let (pager, d, v) = (pager.clone(), d.clone(), v.clone());
                    move || {
                        if let Some(r) = ahead(&pager, &d, &[0, 1, 3]) {
                            r.wait();
                        }
                        [0, 1, 3].iter().for_each(|&p| read(&d, &v, p));
                    }
                }),
                thread::spawn({
                    let (pager, d, v) = (pager.clone(), d.clone(), v.clone());
                    move || {
                        // Read ahead and not waited for, as a query that ends early does.
                        drop(ahead(&pager, &d, &[1, 2]));
                        [1, 2].iter().for_each(|&p| read(&d, &v, p));
                    }
                }),
                thread::spawn({
                    let pager = pager.clone();
                    move || pager.clear()
                }),
            ];
            threads.into_iter().for_each(|t| t.join().unwrap());
            pager.clear();
            assert!(!pager.damaged());
            // The last handles go with this scope, and the workers must then end.
        });
    }
}
