//! Search inside files: the `content:` stage of a handle.
//!
//! A query with `content:` words (`Query::content`) finds, first, what the rest of the query
//! finds: those are the candidates, in the list's order. A scan then reads the text of each
//! candidate a `TextSource` can read, several at a time, and keeps those whose text holds
//! every word (`words`). The engine does not read files itself: the window installs a source
//! (`Engine::set_text_source`) that reads text files and runs the decoders of documents in
//! helper processes (crates/content), and the engine stays free of them.
//!
//! The scan lists every candidate before it reads any, so that it can ask first when the
//! reading would be long (`Guard`): past the guard, it lists on but holds its reading until
//! `Handle::consent`. Rows come out once it may read, in the list's order, as soon as every
//! candidate before them is decided, so a window of rows never changes once returned.
//!
//! Files on a network share cost more to read: every byte crosses the network, the server
//! serves others too, and reading documents in bulk off a file server is what company
//! security software watches for. So the scan asks sooner when candidates are on a share
//! (`Guard::share_bytes`), and has its own number of them to read at once
//! (`TextSource::share_parallel`).
//!
//! A search is typed letter by letter, and refined. What a scan found not to hold its words
//! cannot hold longer ones, or more of them, so the next scan does not read those files again
//! while the index has them as they were (`Memory`).
//!
//! A source may have an index of the words some files hold (`TextSource::recall`). Files it
//! tells of are not read for the search: those that lack a word are left out, and those that
//! hold every word are found at once, their hit lines read once the rows are shown
//! (`Scan::read_lines`).

use std::collections::{HashSet, VecDeque};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher, RandomState};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{FileType, Fold, Handle, Hits, Row, TypeCounts};
use words::{Search, Words};

mod known;
mod words;

pub use known::{KnownFiles, KnownInside};
pub use words::TextWords;

// Under `--cfg shuttle` this module's own tests run on shuttle's locks and threads, which
// choose the schedule (`shuttle_tests`).
#[cfg(all(test, shuttle))]
use shuttle::{
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Condvar, Mutex, MutexGuard,
    },
    thread,
};
#[cfg(not(all(test, shuttle)))]
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        Condvar, Mutex, MutexGuard,
    },
    thread,
};

/// What reads the text of files for `content:` searches. Called from several threads at
/// once.
pub trait TextSource: Send + Sync {
    /// The extensions of the files the source reads, in lower case. Other files are not
    /// candidates, and are not counted.
    fn extensions(&self) -> &[&[u8]];

    /// Give the file's text to `take`, in order and in pieces of any size, until it ends or
    /// `take` returns false: it has seen enough. May take seconds. `size` and `modified` are as
    /// the index has them, for a source that keeps texts it has read. Once `stop` says so
    /// nobody wants the text any more: what is returned then means nothing, and should come
    /// soon.
    fn text(
        &self,
        path: &Path,
        size: u64,
        modified: i64,
        stop: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), Unread>;

    /// What an index of files' words tells of `words`, which are folded as the search folds
    /// them; `None` without one, or once `stop` says that nobody wants to know. Asked once a
    /// search, and may take some milliseconds.
    fn recall(
        &self,
        _words: &[String],
        _stop: &(dyn Fn() -> bool + Sync),
    ) -> Option<Box<dyn Recall>> {
        None
    }

    /// What that index knows a file by, from what the index of names has of it.
    fn recall_id(&self, _path: &Path, _size: u64, _modified: i64) -> u64 {
        0
    }

    /// The folders whose files that index is of, written as the index of names has them. A file
    /// elsewhere may be in it too.
    fn recalls(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// A search has ended: a source that keeps something only to read the next file sooner
    /// may let go of it.
    fn rest(&self) {}

    /// How many files on this machine to read at once.
    fn parallel(&self) -> usize {
        4
    }

    /// Whether the file is on a network share, by its path alone (no disk access): then the
    /// scan reads at most `share_parallel` such files at once, and counts them against the
    /// guard's share limits too.
    fn on_share(&self, _path: &Path) -> bool {
        false
    }

    /// How many files on network shares to ask for at once. The source may read fewer of them,
    /// when the server is slow to answer. Two keep the network busy while one file is
    /// decoded.
    fn share_parallel(&self) -> usize {
        2
    }
}

/// The hit line of a file found by its scanned pages.
pub const SCANNED: &str = "On a scanned page";

/// What is known of one search's words without reading files.
pub trait Recall: Send + Sync {
    /// What is known of the file with this id (`TextSource::recall_id`).
    fn of(&self, id: u64) -> Recalled;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recalled {
    /// Nothing for certain: it is to be read.
    Unknown,
    /// Its text lacks one of the words, even with accents ignored.
    Lacks,
    /// Its text holds every word, with accents ignored.
    Holds,
    /// Its pages that are pictures hold every word, which reading its text does not show: it is
    /// found, though the words may not be the phrase they are in the search.
    Scanned,
    /// Its text cannot be read.
    Unread,
}

/// Why a file's text was not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// The file is not what its name says, is encrypted, too big or damaged, or could not be
    /// opened.
    Refused,
    /// Reading it took too long, or crashed the reader, now or before.
    Failed,
    /// The source cannot read anything now (no helper starts): the scan stops.
    Unavailable,
}

/// When a scan asks before it reads: past this many candidates, or this many bytes of them;
/// or past the share limits, counting only candidates on network shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guard {
    pub files: u64,
    pub bytes: u64,
    pub share_files: u64,
    pub share_bytes: u64,
}

impl Default for Guard {
    fn default() -> Guard {
        Guard {
            files: 20_000,
            bytes: 2_000_000_000,
            // 500 MB is about 5 s on a gigabit LAN, but a minute or more over Wi-Fi or a VPN;
            // 2 GB, the local limit, would be several minutes there. Each file also costs
            // round trips to open, so fewer files too.
            share_files: 5_000,
            share_bytes: 500_000_000,
        }
    }
}

/// How far a scan has got (`Handle::content_progress`). The counts are of candidates decided
/// in any order; rows come out in the list's order, so `Handle::rows` may give fewer than
/// `found` for now. Once the scan is stopped, they stay as they were.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContentProgress {
    /// Candidates listed so far: files the source can read among the query's other matches.
    /// Those an earlier search shows not to match are here and in `read` at once.
    pub candidates: u64,
    /// Their total size in bytes, as the index has it.
    pub bytes: u64,
    /// Of those, the ones on network shares that are to be read, and their size.
    pub share_candidates: u64,
    pub share_bytes: u64,
    /// Whether every candidate is listed, so that `candidates` and `bytes` are final.
    pub listed: bool,
    /// Candidates read, or given up on.
    pub read: u64,
    pub read_bytes: u64,
    /// Candidates read whose text holds every word.
    pub found: u64,
    /// Candidates whose text could not be read (`Unread`).
    pub unread: u64,
    /// The scan is past its guard and waits for `Handle::consent` before reading.
    pub held: bool,
    /// The scan has ended: every candidate is decided, or it was stopped (`Handle::cancel`,
    /// or `unavailable`).
    pub done: bool,
    /// Nothing could be read, for want of a source that works or of threads; the scan stopped.
    pub unavailable: bool,
}

/// Matches looked at between two looks at the scan's state.
const PAGE: usize = if cfg!(test) { 16 } else { 4096 };
/// The longest `Handle::rows` waits for rows still being read.
pub(crate) const ROWS_WAIT: Duration = Duration::from_millis(150);

/// What the last scans read and found not to hold their words, for the scans after them.
#[derive(Default)]
pub(crate) struct Memory {
    // Held for a few instructions at a time, and part of no schedule worth testing: the
    // system's own lock under shuttle too.
    scans: std::sync::Mutex<VecDeque<Arc<Lacking>>>,
    hash: RandomState,
}

/// The files one scan found not to hold its words.
struct Lacking {
    words: Arc<Words>,
    files: std::sync::Mutex<HashSet<u64, BuildHasherDefault<Hashed>>>,
}

/// Scans remembered: a few letters typed, and taken back.
const SCANS_KEPT: usize = 4;
/// Files remembered of each at most, in about 1 MB; the others are read again.
const FILES_KEPT: usize = 60_000;

/// The hash of a key that is one already.
#[derive(Default)]
struct Hashed(u64);

impl Hasher for Hashed {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("keys are u64")
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

impl Memory {
    /// Remember a scan for `words` that starts now, and the earlier ones that tell something
    /// about it.
    fn begin(&self, words: &Arc<Words>) -> Known<'_> {
        let mut scans = self.scans.lock().unwrap();
        let earlier = scans
            .iter()
            .filter(|s| words.narrow(&s.words))
            .cloned()
            .collect();
        let now = Arc::new(Lacking {
            words: words.clone(),
            files: Default::default(),
        });
        scans.push_front(now.clone());
        scans.truncate(SCANS_KEPT);
        Known {
            earlier,
            now,
            hash: &self.hash,
        }
    }
}

/// What is known of the files of one scan.
struct Known<'m> {
    earlier: Vec<Arc<Lacking>>,
    now: Arc<Lacking>,
    hash: &'m RandomState,
}

impl Known<'_> {
    /// A file as the index has it. Two files have the same number once in 2^64 pairs: 60,000
    /// files hold one such pair in ten billion searches.
    fn key(&self, r: &Row) -> u64 {
        let path = r.path.as_os_str().as_encoded_bytes();
        self.hash.hash_one((path, r.size, r.modified))
    }

    /// Whether an earlier scan read `r` as it is and it cannot match now either.
    fn lacks(&self, r: &Row) -> bool {
        if self.earlier.is_empty() {
            return false;
        }
        let key = self.key(r);
        let had = |s: &Arc<Lacking>| s.files.lock().unwrap().contains(&key);
        let lacks = self.earlier.iter().any(had);
        if lacks {
            // For the scan after this one, when the earlier ones are no longer kept.
            self.add(key);
        }
        lacks
    }

    fn add(&self, key: u64) {
        let mut files = self.now.files.lock().unwrap();
        if files.len() < FILES_KEPT {
            files.insert(key);
        }
    }
}

/// One `content:` scan, owned by its handle; dropping it stops the scan.
pub(crate) struct Scan {
    state: Arc<State>,
    /// The handle of the query without its `content:` words, which lists the candidates.
    names: Arc<Handle>,
    words: Arc<Words>,
    source: Arc<dyn TextSource>,
}

#[derive(Default)]
struct State {
    inner: Mutex<Inner>,
    /// Told of what readers wait for: files to read, room to read one more, the end.
    work: Condvar,
    /// Told of what the scan's owner waits for: rows, a question to answer, the end.
    changed: Condvar,
    stop: AtomicBool,
}

/// A file to read: its row is made again from its hit when it is read or shown, so that a
/// scan of a million files holds a few bytes for each.
#[derive(Clone, Copy)]
struct Candidate {
    /// Its place among the hits (`Inner::hits`).
    hit: u32,
    kind: FileType,
    /// Whether it is on a network share.
    share: bool,
    /// It is known to match: it is not read for the search.
    holds: bool,
    /// By its scanned pages ([`Recalled::Scanned`]).
    scanned: bool,
}

/// What became of a candidate.
#[derive(Clone)]
enum Decided {
    /// Its text does not match, or could not be read.
    Out,
    /// It matches, and this is the line that shows it, if the file was read.
    Found(Option<Box<str>>),
}

#[derive(Default)]
struct Inner {
    /// Every match of the name handle, once it has them.
    hits: Option<Arc<Hits>>,
    candidates: Vec<Candidate>,
    /// What reading `candidates` takes, as the guard counts it.
    cost: Cost,
    /// Readers reading a file now: one on this machine, and one on a share.
    reading: [usize; 2],
    /// Readers waiting for `State::work`.
    waiting: usize,
    /// Candidates before this one are all decided.
    settled: usize,
    /// The candidates from `settled` on that are decided before one ahead of them.
    decided: VecDeque<Option<Decided>>,
    /// The candidates found, by their place in `candidates`, and their hit lines, as far as
    /// they are read; in order.
    found: Vec<(u32, Option<Box<str>>)>,
    /// The next candidate to hand to a reader.
    next: usize,
    /// Reading may start: under the guard once listed, or consented to.
    go: bool,
    /// When it did, and how long it then took to read every candidate.
    began: Option<Instant>,
    took: Option<Duration>,
    progress: ContentProgress,
}

#[derive(Default)]
struct Cost {
    files: u64,
    bytes: u64,
    share_files: u64,
    share_bytes: u64,
}

impl Cost {
    fn add(&mut self, size: u64, share: bool) {
        self.files += 1;
        self.bytes = self.bytes.saturating_add(size);
        if share {
            self.share_files += 1;
            self.share_bytes = self.share_bytes.saturating_add(size);
        }
    }

    fn over(&self, g: &Guard) -> bool {
        self.files > g.files
            || self.bytes > g.bytes
            || self.share_files > g.share_files
            || self.share_bytes > g.share_bytes
    }
}

impl Scan {
    /// Start scanning the candidates `names` finds for `words`, compared under `fold`.
    /// `memory`: what the scans before this one found.
    pub(crate) fn start(
        names: Arc<Handle>,
        words: &[String],
        fold: Fold,
        source: Arc<dyn TextSource>,
        guard: Guard,
        memory: Arc<Memory>,
    ) -> Scan {
        let state = Arc::new(State::default());
        let words = Arc::new(Words::new(words, fold));
        let scan = Scan {
            state: state.clone(),
            names: names.clone(),
            words: words.clone(),
            source: source.clone(),
        };
        let run = move || {
            Run {
                state: &state,
                names: &names,
                words: &words,
                known: memory.begin(&words),
                source: &*source,
                guard,
            }
            .run()
        };
        // A page in a browser has one thread: the scan is done when this returns.
        if cfg!(target_family = "wasm") {
            run();
            return scan;
        }
        let started = thread::Builder::new()
            .name("dizzy-content".into())
            .spawn(run);
        if started.is_err() {
            scan.state.give_up();
        }
        scan
    }

    /// Stop the scan. It is done at once, though a reader may still be in
    /// `TextSource::text`: what it then reads is dropped.
    pub(crate) fn stop(&self) {
        self.state.stop.store(true, Ordering::Release);
        self.names.cancel();
        // Under the lock, so that no waiter misses the stop between its test and its wait.
        self.state.inner.lock().unwrap().progress.done = true;
        self.state.tell_all();
    }

    /// The handle that lists the candidates.
    pub(crate) fn names(&self) -> &Handle {
        &self.names
    }

    pub(crate) fn stopped(&self) -> bool {
        self.state.stopped()
    }

    pub(crate) fn consent(&self) {
        let mut g = self.state.inner.lock().unwrap();
        g.begin();
        g.progress.held = false;
        drop(g);
        self.state.tell_all();
    }

    pub(crate) fn progress(&self) -> ContentProgress {
        self.state.inner.lock().unwrap().progress
    }

    /// How long the scan read, once it has read all there was.
    pub(crate) fn took(&self) -> Option<Duration> {
        self.state.inner.lock().unwrap().took
    }

    /// How many files the scan was to read, and the innermost folder that has them all.
    pub(crate) fn read_beneath(&self) -> (u64, PathBuf) {
        let (hits, read) = {
            let g = self.state.inner.lock().unwrap();
            let read = g.candidates.iter().filter(|c| !c.holds);
            (
                g.hits.clone(),
                read.map(|c| c.hit as usize).collect::<Vec<_>>(),
            )
        };
        let mut beneath: Option<PathBuf> = None;
        for page in read.chunks(PAGE) {
            let rows = hits
                .as_ref()
                .map(|h| self.names.rows_at(h, page.iter().copied()));
            for r in rows.into_iter().flatten() {
                let folder = beneath.get_or_insert_with(|| r.folder.clone());
                while !r.folder.starts_with(&folder) && folder.pop() {}
            }
        }
        (read.len() as u64, beneath.unwrap_or_default())
    }

    /// Whether rows may still come: the scan is listing or reading, not held, ended or
    /// stopped.
    pub(crate) fn scanning(&self) -> bool {
        let p = self.progress();
        !p.done && !p.held
    }

    /// The found rows from `offset`, at most `limit`, waiting up to `wait` for the window to
    /// fill while the scan runs. None before it may read, though an index may tell of some: the
    /// scan may yet ask, which they would hide.
    pub(crate) fn rows(&self, offset: usize, limit: usize, wait: Duration) -> Vec<Row> {
        let (hits, places) = {
            let g = self.wait_rows(offset.saturating_add(limit), wait);
            if !g.go {
                return Vec::new();
            }
            let end = offset.saturating_add(limit).min(g.found.len());
            let found = &g.found[offset.min(end)..end];
            let places: Vec<usize> = found
                .iter()
                .map(|f| g.candidates[f.0 as usize].hit as usize)
                .collect();
            (g.hits.clone(), places)
        };
        hits.map_or_else(Vec::new, |h| self.names.rows_at(&h, places.into_iter()))
    }

    /// The hit lines of `rows(offset, limit)`'s rows, without waiting: `None` for one that
    /// `read_lines` has yet to read.
    pub(crate) fn hit_lines(&self, offset: usize, limit: usize) -> Vec<Option<String>> {
        let g = self.state.inner.lock().unwrap();
        let end = offset.saturating_add(limit).min(g.found.len());
        let line = |(_, l): &(u32, Option<Box<str>>)| l.as_ref().map(|l| l.to_string());
        g.found[offset.min(end)..end].iter().map(line).collect()
    }

    /// Read the hit lines of these rows that are not read yet, which takes as long as reading
    /// their files does, or until `stop`. The line of a file that no longer matches, or cannot
    /// be read now, is empty.
    pub(crate) fn read_lines(&self, offset: usize, limit: usize, stop: &(dyn Fn() -> bool + Sync)) {
        let (hits, places) = {
            let g = self.state.inner.lock().unwrap();
            let end = offset.saturating_add(limit).min(g.found.len());
            let unread = (offset.min(end)..end).filter(|&i| g.found[i].1.is_none());
            let hit = |i: usize| g.candidates[g.found[i].0 as usize];
            let places: Vec<(usize, Candidate)> = unread.map(|i| (i, hit(i))).collect();
            (g.hits.clone(), places)
        };
        let Some(hits) = hits else {
            return;
        };
        read_each(
            &*self.source,
            &self.words,
            (places.len(), places.iter().any(|(_, c)| c.share)),
            &|i| {
                let hit = places[i].1.hit as usize;
                self.names.rows_at(&hits, std::iter::once(hit)).pop()
            },
            stop,
            &|i, line| self.state.inner.lock().unwrap().found[places[i].0].1 = Some(line),
        );
    }

    /// Wait up to `wait` for the first `n` rows to be found, while the scan runs.
    fn wait_rows(&self, n: usize, wait: Duration) -> MutexGuard<'_, Inner> {
        let until = Instant::now() + wait;
        let mut g = self.state.inner.lock().unwrap();
        let waits = |g: &Inner| (g.found.len() < n || !g.go) && !g.progress.done;
        while waits(&g) && !g.progress.held && !self.stopped() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = self.state.changed.wait_timeout(g, left).unwrap().0;
        }
        g
    }

    /// Wait for the scan to end (or stop), and return its progress then.
    pub(crate) fn wait_done(&self) -> ContentProgress {
        let mut g = self.state.inner.lock().unwrap();
        // Not `stopped` too: a stop says so before it marks the progress done, under this lock.
        while !g.progress.done {
            g = self.state.changed.wait(g).unwrap();
        }
        g.progress
    }

    /// The found rows per type tab, once the scan has ended. The scan reads only what the
    /// query's own `type:` admits, so with one the other tabs count nothing.
    pub(crate) fn type_counts(&self) -> TypeCounts {
        self.wait_done();
        let g = self.state.inner.lock().unwrap();
        let mut c = TypeCounts::default();
        // Stopped before it might read, it gives no rows.
        let found = g.go.then_some(&g.found).into_iter().flatten();
        for &(i, _) in found {
            *c.get_mut(g.candidates[i as usize].kind) += 1;
            c.all += 1;
        }
        c
    }
}

impl State {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn tell_all(&self) {
        self.work.notify_all();
        self.changed.notify_all();
    }

    /// End the scan because nothing can be read.
    fn give_up(&self) {
        self.stop.store(true, Ordering::Release);
        let mut g = self.inner.lock().unwrap();
        g.progress.unavailable = true;
        g.progress.done = true;
        drop(g);
        self.tell_all();
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What the scan's threads work with.
struct Run<'a> {
    state: &'a State,
    names: &'a Handle,
    words: &'a Words,
    known: Known<'a>,
    source: &'a dyn TextSource,
    guard: Guard,
}

impl Run<'_> {
    /// The scan's thread: list the candidates, and read them meanwhile, as many at once as
    /// the source says.
    fn run(&self) {
        let most = [self.source.parallel(), self.source.share_parallel()].map(|n| n.max(1));
        thread::scope(|s| {
            // The readers wait for what is listed: a panic here, or a system out of threads,
            // must let them go.
            let listed = catch_unwind(AssertUnwindSafe(|| {
                let mut readers = 0;
                self.list(&mut |share| {
                    while !cfg!(target_family = "wasm") && readers < most[usize::from(share)] {
                        s.spawn(move || self.read(most));
                        readers += 1;
                    }
                });
            }));
            if listed.is_err() {
                self.state.give_up();
            }
        });
        if cfg!(target_family = "wasm") {
            self.read(most);
        }
        self.source.rest();
        // Every reader has returned, which a reader does once every candidate is decided or the
        // scan is stopped: done already, but for a `Scan::stop` that has yet to take the lock.
        // A stopped scan's progress stays as it was, `listed` included.
        self.state.inner.lock().unwrap().progress.done = true;
        self.state.tell_all();
    }

    /// List the candidates among everything `names` finds. Calls `start` before the first ones
    /// to read, on this machine or on a share.
    fn list(&self, start: &mut dyn FnMut(bool)) {
        let state = self.state;
        let readable: HashSet<&[u8]> = self.source.extensions().iter().copied().collect();
        let recall = self.source.recall(&self.words.texts(), &|| state.stopped());
        let told = |r: &Row| match &recall {
            _ if self.known.lacks(r) => Recalled::Lacks,
            None => Recalled::Unknown,
            Some(recall) => match recall.of(self.source.recall_id(&r.path, r.size, r.modified)) {
                Recalled::Holds if !self.words.bare() => Recalled::Unknown,
                told => told,
            },
        };
        let hits = Arc::new(self.names.every_hit().unwrap_or(Hits::Snap(Vec::new())));
        state.inner.lock().unwrap().hits = Some(hits.clone());
        let mut at = 0;
        while !state.stopped() {
            let page = at..hits.len().min(at + PAGE);
            at = page.end;
            let ended = at == hits.len();
            let rows = self.names.rows_at(&hits, page.clone());
            debug_assert_eq!(
                rows.len(),
                page.len(),
                "every hit of a pinned index has a row"
            );
            let files: Vec<(Candidate, u64, Recalled)> = page
                .zip(&rows)
                .filter(|(_, r)| !r.is_dir && readable.contains(r.ext.as_bytes()))
                .map(|(i, r)| {
                    let told = told(r);
                    let c = Candidate {
                        hit: i as u32,
                        kind: FileType::of(false, r.ext.as_bytes()),
                        share: self.source.on_share(&r.path),
                        holds: matches!(told, Recalled::Holds | Recalled::Scanned),
                        scanned: told == Recalled::Scanned,
                    };
                    (c, r.size, told)
                })
                .collect();
            for share in [false, true] {
                let to_read = |(c, _, told): &(Candidate, u64, Recalled)| {
                    *told == Recalled::Unknown && c.share == share
                };
                if files.iter().any(to_read) {
                    start(share);
                }
            }
            let mut g = state.inner.lock().unwrap();
            if state.stopped() {
                return;
            }
            for &(c, size, told) in &files {
                let p = &mut g.progress;
                p.candidates += 1;
                p.bytes = p.bytes.saturating_add(size);
                if told == Recalled::Unknown {
                    if c.share {
                        p.share_candidates += 1;
                        p.share_bytes = p.share_bytes.saturating_add(size);
                    }
                    g.cost.add(size, c.share);
                    g.candidates.push(c);
                    continue;
                }
                p.read += 1;
                p.read_bytes = p.read_bytes.saturating_add(size);
                p.unread += u64::from(told == Recalled::Unread);
                if c.holds {
                    p.found += 1;
                    let i = g.candidates.len();
                    g.candidates.push(c);
                    g.decide(i, Decided::Found(c.scanned.then(|| SCANNED.into())));
                }
            }
            if g.cost.over(&self.guard) && !g.go {
                g.progress.held = true;
            }
            if ended {
                g.progress.listed = true;
                if !g.progress.held {
                    g.begin();
                }
                g.settle();
            }
            drop(g);
            state.tell_all();
            if ended {
                return;
            }
        }
    }

    /// One reader: take the next candidate, read it, decide it; until none is left. A candidate
    /// waits while `most` readers read others where it is, on this machine or on shares, and
    /// the readers behind it wait too: rows come out in order, so reading past it would gain
    /// little.
    fn read(&self, most: [usize; 2]) {
        let state = self.state;
        let stopped = || state.stopped();
        let mut search = Search::new(self.words);
        loop {
            let (i, hits, file) = {
                let mut g = state.inner.lock().unwrap();
                loop {
                    if stopped() || g.progress.done {
                        return;
                    }
                    if g.may_read(most) {
                        break;
                    }
                    g.waiting += 1;
                    g = state.work.wait(g).unwrap();
                    g.waiting -= 1;
                }
                let i = g.next;
                g.next += 1;
                let file = g.candidates[i];
                g.reading[usize::from(file.share)] += 1;
                // Those who wait were told of what they waited for, but not of what the readers
                // since then made room for.
                if g.waiting > 0 && g.may_read(most) {
                    state.work.notify_one();
                }
                (i, g.hits.clone().expect("listed from the hits"), file)
            };
            // A panic on one file counts it as unread, and the scan goes on.
            let (size, got) = catch_unwind(AssertUnwindSafe(|| {
                let rows = self
                    .names
                    .rows_at(&hits, std::iter::once(file.hit as usize));
                let Some(r) = rows.first() else {
                    return (0, Err(Unread::Refused));
                };
                let line = read_one(self.source, &mut search, r, &stopped);
                // What a stopped read gave may not be the whole text.
                if matches!(line, Ok(None)) && !stopped() {
                    self.known.add(self.known.key(r));
                }
                (r.size, line)
            }))
            .unwrap_or((0, Err(Unread::Failed)));
            let mut g = state.inner.lock().unwrap();
            g.reading[usize::from(file.share)] -= 1;
            if stopped() {
                // Stopped while reading: the scan is done, and its progress stays as it was.
                return;
            }
            g.progress.read += 1;
            g.progress.read_bytes = g.progress.read_bytes.saturating_add(size);
            let found = g.found.len();
            let hit = match got {
                Ok(Some(line)) => {
                    g.progress.found += 1;
                    Decided::Found(Some(line))
                }
                Ok(None) => Decided::Out,
                Err(Unread::Unavailable) => {
                    g.progress.unread += 1;
                    g.progress.unavailable = true;
                    g.progress.done = true;
                    state.stop.store(true, Ordering::Release);
                    Decided::Out
                }
                Err(_) => {
                    g.progress.unread += 1;
                    Decided::Out
                }
            };
            g.decide(i, hit);
            let (rows, done) = (g.found.len() > found, g.progress.done);
            drop(g);
            if rows || done {
                state.changed.notify_all();
            }
            if done {
                state.work.notify_all();
            }
        }
    }
}

/// Read files for the lines that show the search's words, as many at once as a search reads: `n`
/// of them, of which some are on a share or none is. `put` gets each line, empty for a file that
/// does not match any more or cannot be read now; none once `stop` says so.
fn read_each(
    source: &dyn TextSource,
    words: &Words,
    (n, shared): (usize, bool),
    row: &(dyn Fn(usize) -> Option<Row> + Sync),
    stop: &(dyn Fn() -> bool + Sync),
    put: &(dyn Fn(usize, Box<str>) + Sync),
) {
    if n == 0 {
        return;
    }
    let most = match shared {
        true => source.share_parallel(),
        false => source.parallel(),
    };
    let next = AtomicUsize::new(0);
    let read = || {
        let mut search = Search::new(words);
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                return;
            }
            let line = row(i).and_then(|r| {
                let line = read_one(source, &mut search, &r, stop);
                line.ok().flatten()
            });
            if stop() {
                return;
            }
            put(i, line.unwrap_or_default());
        }
    };
    thread::scope(|s| {
        for _ in 1..most.min(n) {
            s.spawn(read);
        }
        read();
    });
    source.rest();
}

/// Look for the search's words in one file: the line that shows them, if it holds them all.
fn read_one(
    source: &dyn TextSource,
    search: &mut Search,
    r: &Row,
    stop: &dyn Fn() -> bool,
) -> Result<Option<Box<str>>, Unread> {
    search.start();
    let mut take = |piece: &str| search.piece(piece);
    source.text(&r.path, r.size, r.modified, stop, &mut take)?;
    Ok(search.finish())
}

impl Inner {
    /// Whether the next candidate to read is there, and may be read beside those being read.
    fn may_read(&mut self, most: [usize; 2]) -> bool {
        while self.candidates.get(self.next).is_some_and(|c| c.holds) {
            self.next += 1;
        }
        let next = self.candidates.get(self.next);
        let place = next.map(|c| usize::from(c.share));
        self.go && place.is_some_and(|p| self.reading[p] < most[p])
    }

    /// Candidate `i` is decided: move the decided candidates at the front into `found`, in
    /// order.
    fn decide(&mut self, i: usize, hit: Decided) {
        let k = i - self.settled;
        if self.decided.len() <= k {
            self.decided.resize(k + 1, None);
        }
        self.decided[k] = Some(hit);
        while let Some(Some(_)) = self.decided.front() {
            if let Some(Some(Decided::Found(line))) = self.decided.pop_front() {
                self.found.push((self.settled as u32, line));
            }
            self.settled += 1;
        }
        self.settle();
    }

    fn begin(&mut self) {
        self.go = true;
        self.began.get_or_insert_with(Instant::now);
    }

    /// Mark the scan done once every candidate is listed and decided.
    fn settle(&mut self) {
        if self.progress.listed && self.settled == self.candidates.len() && !self.progress.done {
            self.progress.done = true;
            self.took = self.began.map(|b| b.elapsed());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{copies_by_hand, engine_of, tree, tree_with_copies};
    use crate::{Count, Engine, Query, Sort, SortBy};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    /// A source over texts made up from each path: a file whose path hashes to 0 mod 3 holds
    /// "needle". Reads `.txt` and `.md` files; counts its reads.
    pub(super) struct Fake {
        reads: AtomicUsize,
        delay: Duration,
        /// Paths hashing to 1 mod this are refused (0: none).
        refuse_mod: u64,
        /// Reads past this many find the source unavailable.
        available_reads: usize,
        /// Reading this file waits until `release` (or 10 s).
        hold: Option<PathBuf>,
        /// Whether `hold` is being read, and whether it is released.
        held: Mutex<(bool, bool)>,
        held_changed: Condvar,
        /// Paths whose hash, shifted, is 0 mod this are on a share (0: none).
        share_mod: u64,
        /// Reading this file panics.
        panics: Option<PathBuf>,
        /// Files being read now, on this machine and on a share, and the most at once.
        now: [AtomicUsize; 2],
        peak: [AtomicUsize; 2],
        share_parallel: usize,
        /// Of so many files, one is one an index tells nothing of (0: there is no index).
        recall_mod: u64,
        /// The index tells only what files lack, as for a phrase.
        recall_lacks: bool,
        /// Of the files the index says hold the word, those whose path hashes to 0 mod this have
        /// it on scanned pages, and it is not in their text (0: none).
        scan_mod: u64,
        /// The folders the index is of.
        recalls: Vec<PathBuf>,
    }

    impl Fake {
        pub(super) fn new() -> Fake {
            Fake {
                reads: AtomicUsize::new(0),
                delay: Duration::ZERO,
                refuse_mod: 0,
                available_reads: usize::MAX,
                hold: None,
                held: Mutex::new((false, false)),
                held_changed: Condvar::new(),
                share_mod: 0,
                panics: None,
                now: Default::default(),
                peak: Default::default(),
                share_parallel: 2,
                recall_mod: 0,
                recall_lacks: false,
                scan_mod: 0,
                recalls: Vec::new(),
            }
        }

        /// A source whose index is of `folders`, but for one file in so many.
        pub(super) fn recalling(folders: Vec<PathBuf>, but_one_in: u64) -> Fake {
            Fake {
                recalls: folders,
                recall_mod: but_one_in,
                refuse_mod: 5,
                ..Fake::new()
            }
        }

        /// The same, whose read of `path` waits for `release`.
        pub(super) fn slow(self, path: PathBuf) -> Fake {
            Fake {
                hold: Some(path),
                ..self
            }
        }

        /// One in `n` of the files that hold the word has it on scanned pages.
        pub(super) fn scanning(self, scan_mod: u64) -> Fake {
            Fake { scan_mod, ..self }
        }

        /// How many files were read.
        pub(super) fn read(&self) -> usize {
            self.reads.load(AtomicOrdering::Relaxed)
        }

        pub(super) fn told(&self, path: &Path) -> Recalled {
            self.told_of(hash(path))
        }

        /// The same of the path that hashes to `id`.
        fn told_of(&self, id: u64) -> Recalled {
            if self.recall_mod == 0 || (id >> 4).is_multiple_of(self.recall_mod) {
                Recalled::Unknown
            } else if self.refuse_mod != 0 && id % self.refuse_mod == 1 {
                Recalled::Unread
            } else if !id.is_multiple_of(3) {
                Recalled::Lacks
            } else if self.recall_lacks {
                Recalled::Unknown
            } else if self.scan_mod != 0 && id.is_multiple_of(self.scan_mod) {
                Recalled::Scanned
            } else {
                Recalled::Holds
            }
        }

        /// A source whose read of `path` waits for `release`.
        fn holding(path: PathBuf) -> Fake {
            Fake::new().slow(path)
        }

        /// Wait until the held file is being read.
        fn wait_holding(&self) {
            let g = self.held.lock().unwrap();
            let (g, t) = self
                .held_changed
                .wait_timeout_while(g, Duration::from_secs(10), |h| !h.0)
                .unwrap();
            assert!(!t.timed_out() && g.0, "the held file is never read");
        }

        pub(super) fn release(&self) {
            self.held.lock().unwrap().1 = true;
            self.held_changed.notify_all();
        }

        fn released(&self) -> bool {
            self.held.lock().unwrap().1
        }
    }

    fn hash(p: &Path) -> u64 {
        oskit::fnv1a(p.as_os_str().as_encoded_bytes().iter().copied())
    }

    fn holds_needle(p: &Path) -> bool {
        hash(p).is_multiple_of(3)
    }

    fn refused_by(f: &Fake, p: &Path) -> bool {
        f.refuse_mod != 0 && hash(p) % f.refuse_mod == 1
    }

    /// Whether `r` is a file `source` reads.
    pub(super) fn readable(source: &dyn TextSource, r: &Row) -> bool {
        !r.is_dir && source.extensions().contains(&r.ext.as_bytes())
    }

    impl TextSource for Fake {
        fn extensions(&self) -> &[&[u8]] {
            &[b"txt", b"md"]
        }

        fn text(
            &self,
            path: &Path,
            _: u64,
            _: i64,
            _: &dyn Fn() -> bool,
            take: &mut dyn FnMut(&str) -> bool,
        ) -> Result<(), Unread> {
            let n = self.reads.fetch_add(1, AtomicOrdering::Relaxed);
            let place = usize::from(self.on_share(path));
            let now = self.now[place].fetch_add(1, AtomicOrdering::SeqCst) + 1;
            self.peak[place].fetch_max(now, AtomicOrdering::SeqCst);
            std::thread::sleep(self.delay);
            assert!(self.panics.as_deref() != Some(path), "a panic to survive");
            self.now[place].fetch_sub(1, AtomicOrdering::SeqCst);
            if self.hold.as_deref() == Some(path) {
                let mut g = self.held.lock().unwrap();
                g.0 = true;
                self.held_changed.notify_all();
                let _ = self
                    .held_changed
                    .wait_timeout_while(g, Duration::from_secs(10), |h| !h.1)
                    .unwrap();
            }
            if n >= self.available_reads {
                return Err(Unread::Unavailable);
            }
            if refused_by(self, path) {
                return Err(Unread::Refused);
            }
            // In two pieces, as a source may.
            if !holds_needle(path) {
                take("nothing here");
            } else if take("Title\nHello NEE") {
                take("DLE world\nend");
            }
            Ok(())
        }

        fn recall(
            &self,
            words: &[String],
            _: &(dyn Fn() -> bool + Sync),
        ) -> Option<Box<dyn Recall>> {
            if self.recall_mod == 0 {
                return None;
            }
            assert_eq!(words, ["needle"]);
            let files = Fake {
                refuse_mod: self.refuse_mod,
                recall_mod: self.recall_mod,
                recall_lacks: self.recall_lacks,
                scan_mod: self.scan_mod,
                ..Fake::new()
            };
            Some(Box::new(files))
        }

        fn recall_id(&self, path: &Path, _: u64, _: i64) -> u64 {
            hash(path)
        }

        fn recalls(&self) -> Vec<PathBuf> {
            self.recalls.clone()
        }

        fn parallel(&self) -> usize {
            3
        }

        fn on_share(&self, path: &Path) -> bool {
            self.share_mod != 0 && (hash(path) >> 8).is_multiple_of(self.share_mod)
        }

        fn share_parallel(&self) -> usize {
            self.share_parallel
        }
    }

    impl Recall for Fake {
        fn of(&self, id: u64) -> Recalled {
            self.told_of(id)
        }
    }

    pub(super) fn engine_with(source: Arc<Fake>, guard: Guard) -> Engine {
        let e = engine_of(&tree(11, 600));
        e.set_text_source(Some(source), guard);
        e
    }

    /// What a `content:needle` search must give: the rows of `names`, files the source reads
    /// whose text holds the word, in the same order.
    fn expected(e: &Engine, names: &str, sort: Sort, f: &Fake) -> Vec<PathBuf> {
        let h = e.search(names, sort).unwrap();
        h.rows(0, usize::MAX >> 1)
            .into_iter()
            .filter(|r| readable(f, r))
            .filter(|r| holds_needle(&r.path) && !refused_by(f, &r.path))
            .map(|r| r.path)
            .collect()
    }

    /// Every row, asked for page by page as the window does: a short page while the scan
    /// runs asks again.
    fn all_rows(h: &Handle) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        loop {
            let page = h.rows(out.len(), 7);
            let short = page.len() < 7;
            out.extend(page.into_iter().map(|r| r.path));
            if short && !h.scanning() {
                // One more look: rows may have settled between the page and the test.
                let rest = h.rows(out.len(), usize::MAX >> 1);
                if rest.is_empty() {
                    return out;
                }
                out.extend(rest.into_iter().map(|r| r.path));
            }
        }
    }

    /// The same rows, count and lines as without an index, and only the files it tells nothing
    /// of are read, or counted by the guard; then those whose lines are shown.
    #[test]
    fn an_index_changes_what_is_read_and_not_what_is_found() {
        for (recall_mod, recall_lacks) in [(3, false), (3, true), (u64::MAX, false)] {
            let f = Arc::new(Fake {
                refuse_mod: 5,
                share_mod: 2,
                recall_mod,
                recall_lacks,
                ..Fake::new()
            });
            let e = engine_with(f.clone(), Guard::default());
            let want = expected(&e, "", Sort::default(), &f);
            let files = e
                .search("", Sort::default())
                .unwrap()
                .rows(0, usize::MAX >> 1);
            let files: Vec<Row> = files.into_iter().filter(|r| readable(&*f, r)).collect();
            let unknown = files
                .iter()
                .filter(|r| f.told(&r.path) == Recalled::Unknown);
            let unknown = unknown.count() as u64;
            let refused = files.iter().filter(|r| refused_by(&f, &r.path)).count() as u64;
            assert!(want.len() > 20 && refused > 20 && unknown < files.len() as u64);
            // It does not ask, as it is to read no more than it may.
            let guard = Guard {
                files: unknown,
                share_files: unknown,
                ..Guard::default()
            };
            e.set_text_source(Some(f.clone()), guard);
            let h = e.search("content:needle", Sort::default()).unwrap();
            assert_eq!(all_rows(&h), want);
            assert_eq!(h.count(), want.len() as u64);
            let p = h.content_progress().unwrap();
            assert_eq!(
                (p.read, p.candidates),
                (files.len() as u64, files.len() as u64)
            );
            assert_eq!((p.found, p.unread), (want.len() as u64, refused));
            let reads = || f.reads.load(AtomicOrdering::Relaxed) as u64;
            assert_eq!(reads(), unknown);
            assert!(h.read_time().is_some());
            let read = files
                .iter()
                .filter(|r| f.told(&r.path) == Recalled::Unknown);
            let beneath = read.map(|r| r.folder.clone()).reduce(|a, b| {
                let same = a.iter().zip(&b).take_while(|(a, b)| a == b);
                same.map(|(a, _)| a).collect()
            });
            assert_eq!(h.read_beneath(), beneath.map(|b| (unknown, b)));
            // A line is there where the file was read, and read where it was not.
            let known = h.hit_lines(0, want.len());
            for (path, line) in want.iter().zip(&known) {
                assert_eq!(line.is_none(), f.told(path) == Recalled::Holds);
            }
            let line = Some("Hello NEEDLE world".to_string());
            assert_eq!(h.read_hit_lines(5, 10, &|| true), known[5..15], "stopped");
            let before = reads();
            assert_eq!(h.read_hit_lines(5, 10, &|| false), vec![line.clone(); 10]);
            let unread = known[5..15].iter().filter(|l| l.is_none()).count() as u64;
            assert_eq!(reads() - before, unread);
            h.read_hit_lines(5, 10, &|| false);
            assert_eq!(reads() - before, unread, "once");
            assert_eq!(
                h.read_hit_lines(0, usize::MAX, &|| false),
                vec![line; want.len()]
            );
        }
    }

    /// What an index found does not show while the scan asks, as nothing would say that it does.
    #[test]
    fn a_held_scan_shows_no_rows_an_index_told_of() {
        let f = Arc::new(Fake {
            recall_mod: 5,
            ..Fake::new()
        });
        let guard = Guard {
            files: 0,
            ..Guard::default()
        };
        let e = engine_with(f.clone(), guard);
        let want = expected(&e, "", Sort::default(), &f);
        let h = e.search("content:needle", Sort::default()).unwrap();
        while !h.content_progress().unwrap().listed {
            assert!(h.rows(0, 10).is_empty(), "nor before it asks");
        }
        let p = h.content_progress().unwrap();
        assert!(
            p.held && p.found > 0 && p.found < want.len() as u64,
            "{p:?}"
        );
        assert!(h.rows(0, 10).is_empty());
        h.consent();
        assert_eq!(all_rows(&h), want);
    }

    /// What an index knows is with accents ignored: a search that counts them reads the files
    /// that may match.
    #[test]
    fn with_accents_that_count_an_index_only_leaves_files_out() {
        let f = Arc::new(Fake {
            recall_mod: u64::MAX,
            ..Fake::new()
        });
        let e = engine_with(f.clone(), Guard::default());
        let want = expected(&e, "", Sort::default(), &f);
        let h = e
            .search("accents: content:needle", Sort::default())
            .unwrap();
        assert_eq!(all_rows(&h), want);
        assert_eq!(f.reads.load(AtomicOrdering::Relaxed), want.len());
    }

    /// Its text would not show the word, so it is not read: not for its line, and not where
    /// accents count.
    #[test]
    fn a_file_with_the_words_on_a_scanned_page_is_found_unread() {
        for q in ["content:needle", "accents: content:needle"] {
            let f = Arc::new(Fake {
                recall_mod: u64::MAX,
                scan_mod: 1,
                ..Fake::new()
            });
            let e = engine_with(f.clone(), Guard::default());
            let want = expected(&e, "", Sort::default(), &f);
            let h = e.search(q, Sort::default()).unwrap();
            assert_eq!(all_rows(&h), want);
            let lines = h.read_hit_lines(0, 3, &|| false);
            assert_eq!(lines, vec![Some(SCANNED.to_string()); 3]);
            assert_eq!(f.read(), 0);
        }
    }

    #[test]
    fn finds_the_files_whose_text_holds_the_words_in_the_lists_order() {
        for (names, by, descending) in [
            ("", SortBy::Name, false),
            ("a", SortBy::Size, true),
            ("b ext:md", SortBy::Modified, false),
            ("b", SortBy::Type, false),
        ] {
            let f = Arc::new(Fake::new());
            let e = engine_with(f.clone(), Guard::default());
            let sort = Sort { by, descending };
            let want = expected(&e, names, sort, &f);
            assert!(want.len() > 3, "{names}: too few to test: {}", want.len());
            let h = e.search(&format!("{names} content:needle"), sort).unwrap();
            assert_eq!(h.query().content, ["needle"]);
            assert_eq!(all_rows(&h), want, "{names}");
            assert_eq!(h.count(), want.len() as u64);
            assert_eq!(h.quick_count(), Count::Exact(want.len() as u64));
            assert_eq!(h.type_counts().all, want.len() as u64);
            assert!(h.keep() && h.is_kept() && h.kept_in_memory());
            let kept = h.rows_kept(1, 2).unwrap();
            assert_eq!(
                kept.iter().map(|r| &r.path).collect::<Vec<_>>(),
                [&want[1], &want[2]]
            );
            let line = Some("Hello NEEDLE world".to_string());
            assert_eq!(h.hit_lines(0, 2), [line.clone(), line]);
            let p = h.content_progress().unwrap();
            assert!(p.done && p.listed && !p.held, "{p:?}");
            assert_eq!(p.found, want.len() as u64);
            assert_eq!(p.read, p.candidates);
            assert_eq!(f.reads.load(AtomicOrdering::Relaxed) as u64, p.candidates);
            assert_eq!(h.progress(), Some(1000));
            assert!(e.similar(&h, 10).is_empty());
        }
    }

    #[test]
    fn a_word_no_text_holds_finds_nothing_but_reads_every_candidate() {
        let f = Arc::new(Fake::new());
        let e = engine_with(f.clone(), Guard::default());
        let h = e
            .search("content:\"needle world\" content:absent", Sort::default())
            .unwrap();
        assert_eq!(h.count(), 0);
        assert!(h.rows(0, 10).is_empty());
        let p = h.content_progress().unwrap();
        assert!(p.candidates > 0 && p.read == p.candidates, "{p:?}");
    }

    #[test]
    fn a_phrase_is_one_term() {
        let f = Arc::new(Fake::new());
        let e = engine_with(f.clone(), Guard::default());
        let want = expected(&e, "", Sort::default(), &f);
        let h = e
            .search("content:\"HELLO   needle\"", Sort::default())
            .unwrap();
        assert_eq!(all_rows(&h), want);
        let h = e
            .search("content:\"needle hello\"", Sort::default())
            .unwrap();
        assert_eq!(h.count(), 0);
    }

    #[test]
    fn a_search_inside_files_reads_every_copy() {
        let f = Arc::new(Fake::new());
        let e = engine_of(&tree_with_copies(11));
        e.set_text_source(Some(f.clone()), Guard::default());
        let sort = Sort::default();
        let want = expected(&e, "", sort, &f);
        // Copies of one file among the files it should find, which the names' search would
        // give as one row if it merged.
        let found: Vec<Row> = e
            .search("", sort)
            .unwrap()
            .rows(0, usize::MAX >> 1)
            .into_iter()
            .filter(|r| want.contains(&r.path))
            .collect();
        assert!(
            copies_by_hand(&found).iter().any(|g| g.len() > 1),
            "no copies to test"
        );
        let h = e.search("content:needle", sort).unwrap().merging(true);
        assert!(!h.merges());
        assert_eq!(all_rows(&h), want);
        assert_eq!(h.count(), want.len() as u64);
    }

    #[test]
    fn past_the_guard_it_reads_nothing_until_consent() {
        let f = Arc::new(Fake::new());
        let guard = Guard {
            files: 5,
            bytes: u64::MAX,
            ..Guard::default()
        };
        let e = engine_with(f.clone(), guard);
        let want = expected(&e, "", Sort::default(), &f);
        let h = e.search("content:needle", Sort::default()).unwrap();
        assert!(h.rows(0, 10).is_empty());
        // `rows` waits only a moment, in which a busy machine may not have begun.
        let start = Instant::now();
        while !h.content_progress().unwrap().held {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!h.content_progress().unwrap().done);
        assert!(!h.scanning());
        // The listing goes on while held, so that the question can give the whole size.
        while !h.content_progress().unwrap().listed {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        let p = h.content_progress().unwrap();
        assert!(p.candidates > 5 && p.bytes > 0 && p.read == 0, "{p:?}");
        assert_eq!(f.reads.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(h.read_time(), None);
        assert!(matches!(h.quick_count(), Count::AtMost(n) if n == p.candidates));
        assert!(!h.bounds_count(), "`content_progress` says it");
        assert!(!h.is_small(), "its rows take as long as its files do");
        h.consent();
        assert_eq!(all_rows(&h), want);
        assert!(!h.content_progress().unwrap().held);

        // By bytes alone the same.
        let e = engine_with(
            f.clone(),
            Guard {
                files: u64::MAX,
                bytes: 100,
                ..Guard::default()
            },
        );
        let h = e.search("content:needle", Sort::default()).unwrap();
        assert!(h.rows(0, 10).is_empty());
        let start = Instant::now();
        while !h.content_progress().unwrap().held {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn as_many_files_are_read_at_once_as_where_they_are_allows() {
        // On this machine, three; on shares, as many as the source says.
        for (share_mod, share_parallel) in [(0, 5), (1, 5), (1, 2), (2, 5), (2, 2)] {
            let f = Arc::new(Fake {
                share_mod,
                share_parallel,
                delay: Duration::from_millis(2),
                ..Fake::new()
            });
            let e = engine_with(f.clone(), Guard::default());
            let want = expected(&e, "", Sort::default(), &f);
            let h = e.search("content:needle", Sort::default()).unwrap();
            assert_eq!(all_rows(&h), want);
            let p = h.content_progress().unwrap();
            let peak = [0, 1].map(|i| f.peak[i].load(AtomicOrdering::SeqCst));
            let [here, share] = peak;
            assert!(here <= 3 && share <= share_parallel, "{peak:?}");
            match share_mod {
                0 => assert_eq!((peak, p.share_candidates), ([3, 0], 0)),
                1 => {
                    assert_eq!(peak, [0, share_parallel]);
                    assert_eq!(p.share_candidates, p.candidates);
                    assert_eq!(p.share_bytes, p.bytes);
                }
                _ => assert!(here > 0 && share > 0, "{peak:?}"),
            }
        }
    }

    #[test]
    fn files_on_shares_ask_sooner() {
        let guard = Guard {
            share_files: 5,
            ..Guard::default()
        };
        // Some files on a share: more than 5 of them holds the scan.
        let f = Arc::new(Fake {
            share_mod: 2,
            ..Fake::new()
        });
        let e = engine_with(f.clone(), guard);
        let want = expected(&e, "", Sort::default(), &f);
        let h = e.search("content:needle", Sort::default()).unwrap();
        let p = wait_for(&h, |p| p.listed);
        assert!(p.held && p.share_candidates > 5, "{p:?}");
        assert!(p.share_candidates < p.candidates, "{p:?}");
        h.consent();
        assert_eq!(all_rows(&h), want);
        // None on a share: the same files are under the guard.
        let e = engine_with(Arc::new(Fake::new()), guard);
        let h = e.search("content:needle", Sort::default()).unwrap();
        let p = wait_for(&h, |p| p.done);
        assert!(!p.held && p.share_candidates == 0, "{p:?}");
        // And by bytes on shares alone the same.
        let e = engine_with(
            f.clone(),
            Guard {
                share_bytes: 100,
                ..Guard::default()
            },
        );
        let h = e.search("content:needle", Sort::default()).unwrap();
        assert!(wait_for(&h, |p| p.listed).held);
    }

    #[test]
    fn under_the_guard_it_does_not_hold() {
        let f = Arc::new(Fake::new());
        let e = engine_with(
            f.clone(),
            Guard {
                files: 1_000,
                bytes: u64::MAX,
                ..Guard::default()
            },
        );
        let h = e.search("content:needle", Sort::default()).unwrap();
        h.count();
        assert!(!h.content_progress().unwrap().held);
    }

    #[test]
    fn files_it_cannot_read_are_counted_and_left_out() {
        let f = Arc::new(Fake {
            refuse_mod: 2,
            ..Fake::new()
        });
        let e = engine_with(f.clone(), Guard::default());
        let want = expected(&e, "", Sort::default(), &f);
        let h = e.search("content:needle", Sort::default()).unwrap();
        assert_eq!(all_rows(&h), want);
        let p = h.content_progress().unwrap();
        assert!(
            p.unread > 0 && p.read == p.candidates && !p.unavailable,
            "{p:?}"
        );
    }

    #[test]
    fn a_panic_on_one_file_counts_it_as_unread() {
        let e = engine_of(&tree(11, 600));
        let bad = first_candidate(&e, "");
        let f = Arc::new(Fake {
            panics: Some(bad.clone()),
            ..Fake::new()
        });
        e.set_text_source(Some(f.clone()), Guard::default());
        let mut want = expected(&e, "", Sort::default(), &f);
        want.retain(|p| *p != bad);
        let h = e.search("content:needle", Sort::default()).unwrap();
        let p = wait_for(&h, |p| p.done);
        assert_eq!((p.unread, p.read), (1, p.candidates), "{p:?}");
        assert!(!p.unavailable, "{p:?}");
        assert_eq!(all_rows(&h), want);
    }

    #[test]
    fn a_source_that_cannot_read_anything_ends_the_scan() {
        let f = Arc::new(Fake {
            available_reads: 0,
            ..Fake::new()
        });
        let e = engine_with(f.clone(), Guard::default());
        let h = e.search("content:needle", Sort::default()).unwrap();
        assert_eq!(h.count(), 0);
        let p = h.content_progress().unwrap();
        assert!(p.unavailable && p.done, "{p:?}");
        assert!(
            f.reads.load(AtomicOrdering::Relaxed) <= 3,
            "one read per reader at most"
        );
    }

    #[test]
    fn cancel_stops_the_reading() {
        let f = Arc::new(Fake {
            delay: Duration::from_millis(20),
            ..Fake::new()
        });
        let e = engine_with(f.clone(), Guard::default());
        let h = e.search("content:needle", Sort::default()).unwrap();
        let first = h.rows(0, 1);
        h.cancel();
        let at_cancel = f.reads.load(AtomicOrdering::Relaxed);
        std::thread::sleep(Duration::from_millis(100));
        let after = f.reads.load(AtomicOrdering::Relaxed);
        assert!(after <= at_cancel + 3, "{at_cancel} then {after}");
        assert!(!h.scanning());
        assert_eq!(h.count(), 0, "a stopped handle counts nothing");
        assert!(first.len() <= 1);
        // Dropping a running handle stops its scan too.
        let h = e.search("content:needle", Sort::default()).unwrap();
        h.rows(0, 1);
        drop(h);
        let at_drop = f.reads.load(AtomicOrdering::Relaxed);
        std::thread::sleep(Duration::from_millis(100));
        assert!(f.reads.load(AtomicOrdering::Relaxed) <= at_drop + 3);
    }

    #[test]
    fn a_slow_scan_gives_rows_as_they_settle() {
        let f = Arc::new(Fake {
            delay: Duration::from_millis(2),
            ..Fake::new()
        });
        let e = engine_with(f.clone(), Guard::default());
        let want = expected(&e, "", Sort::default(), &f);
        let h = e.search("content:needle", Sort::default()).unwrap();
        // Before the end the count is a bound, and the rows a prefix of the end's.
        if let Count::AtMost(n) = h.quick_count() {
            assert!(n >= want.len() as u64);
        }
        let early = h.rows(0, 3);
        assert_eq!(
            early.iter().map(|r| &r.path).collect::<Vec<_>>(),
            want.iter().take(early.len()).collect::<Vec<_>>()
        );
        assert_eq!(all_rows(&h), want);
    }

    #[test]
    fn without_a_source_content_is_refused() {
        let e = engine_of(&tree(11, 100));
        let h = e.search("a content:needle", Sort::default()).unwrap();
        let r = h.refused().expect("refused");
        assert!(r.to_string().contains("inside files"), "{r}");
        assert!(h.rows(0, 10).is_empty());
        assert_eq!(h.count(), 0);
        assert!(!h.scanning());
        // Other refusals come first: they name what the query asks of the index.
        let f = Arc::new(Fake::new());
        e.set_text_source(Some(f), Guard::default());
        let h = e.search("dc:7d content:needle", Sort::default()).unwrap();
        assert!(h
            .refused()
            .is_some_and(|r| !r.to_string().contains("inside files")));
        assert!(h.content_progress().is_none());
    }

    /// `content:` alone looks for all the words inside files, as `content:` before each does,
    /// and `files_to_read` counts what that reads.
    #[test]
    fn content_alone_looks_for_the_words_inside_files() {
        let dir = testkit::TempDir::new();
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        write("budget.txt", "nothing here");
        write("a.txt", "the net total of the Budget");
        write("b.TXT", "budget");
        write("total.md", "not a kind this source reads");
        std::fs::create_dir(dir.join("folder.txt")).unwrap();
        let e = Engine::new(vec![dir.to_path_buf()]);
        assert_eq!(e.files_to_read(&Query::default()), None, "no source");
        e.set_text_source(Some(Arc::new(Disk)), Guard::default());
        e.index_once();
        let names = |q: Query| -> Vec<String> {
            let h = e.search_query(q, Sort::default());
            h.count();
            h.rows(0, 10).into_iter().map(|r| r.name).collect()
        };
        let parse = |s: &str| crate::parse(s, 0).unwrap();
        assert_eq!(names(parse("budget content:")), ["a.txt", "b.TXT"]);
        assert_eq!(names(parse("content: budget \"net  total\"")), ["a.txt"]);
        assert_eq!(names(parse("content:net content: budget")), ["a.txt"]);
        let q = parse("Budget !b").inside_files().unwrap();
        assert_eq!(q.content, ["budget"]);
        assert_eq!(names(q.clone()), ["a.txt"], "what is not a word stays");
        assert_eq!(
            e.files_to_read(&q),
            Some(1),
            "budget.txt and b.TXT have a b"
        );
        for (words, files) in [
            ("x content:", 3),
            ("x content: type:doc", 3),
            ("x content: type:code", 0),
            ("x content: folder:", 0),
            ("x content: ext:md", 0),
            ("x content: size:<8", 1),
        ] {
            assert_eq!(e.files_to_read(&parse(words)), Some(files), "{words}");
        }
        for nothing_new in [
            "",
            "size:>1",
            "a|b c",
            "content:x",
            "x content:",
            "x folder:",
        ] {
            assert_eq!(parse(nothing_new).inside_files(), None, "{nothing_new}");
        }
        assert!(crate::parse("a|b content:", 0).is_err());
        assert!(crate::parse("a|content:", 0).is_err());
    }

    /// The text files on disk.
    struct Disk;
    impl TextSource for Disk {
        fn extensions(&self) -> &[&[u8]] {
            &[b"txt"]
        }
        fn text(
            &self,
            path: &Path,
            _: u64,
            _: i64,
            _: &dyn Fn() -> bool,
            take: &mut dyn FnMut(&str) -> bool,
        ) -> Result<(), Unread> {
            let text = std::fs::read_to_string(path).map_err(|_| Unread::Refused)?;
            take(&text);
            Ok(())
        }
    }

    #[test]
    fn reads_a_real_folder() {
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("Sub")).unwrap();
        std::fs::write(
            dir.join("Sub").join("plan.txt"),
            "The budget\nfor next year",
        )
        .unwrap();
        std::fs::write(dir.join("notes.txt"), "no money talk").unwrap();
        std::fs::write(dir.join("budget.md"), "budget, but not readable here").unwrap();
        let e = Engine::new(vec![dir.to_path_buf()]);
        e.index_now();
        e.set_text_source(Some(Arc::new(Disk)), Guard::default());
        let h = e.search("content:BUDGET", Sort::default()).unwrap();
        assert_eq!(all_rows(&h), [dir.join("Sub").join("plan.txt")]);
        assert_eq!(h.hit_lines(0, 1), [Some("The budget".to_string())]);
    }

    /// A search refined letter by letter: files that lacked the shorter word are not read for
    /// the longer one, nor counted against the guard, and the answer is the same.
    #[test]
    fn a_refined_search_reads_only_what_the_last_one_leaves() {
        let f = Arc::new(Fake {
            refuse_mod: 5,
            ..Fake::new()
        });
        let e = engine_with(f.clone(), Guard::default());
        let mut read = 0;
        let mut search = |words: &str| {
            let h = e.search(words, Sort::default()).unwrap();
            let rows = all_rows(&h);
            let p = h.content_progress().unwrap();
            assert!(p.done && p.read == p.candidates && !p.held, "{p:?}");
            let before = std::mem::replace(&mut read, f.reads.load(AtomicOrdering::Relaxed));
            (rows, (read - before) as u64, p)
        };
        let want = expected(&e, "", Sort::default(), &f);
        let (rows, reads, all) = search("content:nee");
        assert_eq!((&rows, reads), (&want, all.candidates));
        // What could not be read may be readable now.
        let left = all.found + all.unread;
        e.set_text_source(
            Some(f.clone()),
            Guard {
                files: left,
                ..Guard::default()
            },
        );
        for words in [
            "content:need",
            "content:needle",
            "content:needle content:hello",
        ] {
            let (rows, reads, p) = search(words);
            assert_eq!((&rows, reads), (&want, left), "{words}");
            assert_eq!((p.candidates, p.bytes), (all.candidates, all.bytes));
        }
        // Another name query lists fewer of the same files.
        let (rows, reads, p) = search("ext:md content:needles");
        assert!(rows.is_empty() && reads < p.candidates);
        // Neither part of the words before nor holding them.
        e.set_text_source(Some(f.clone()), Guard::default());
        let (_, reads, p) = search("content:here");
        assert_eq!(
            (reads, p.found + p.unread),
            (all.candidates, all.candidates - all.found)
        );
    }

    #[test]
    fn a_file_changed_since_the_last_search_is_read_again() {
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("a.txt"), "nothing yet").unwrap();
        let e = Engine::new(vec![dir.to_path_buf()]);
        e.index_now();
        e.set_text_source(Some(Arc::new(Disk)), Guard::default());
        let found = || all_rows(&e.search("content:budget", Sort::default()).unwrap());
        assert!(found().is_empty());
        std::fs::write(dir.join("a.txt"), "the budget at last").unwrap();
        e.index_now();
        assert_eq!(found(), [dir.join("a.txt")]);
    }

    /// Under the tiny profile the list holds the file's rows and the changes since, in order.
    #[test]
    fn reads_the_tiny_files_rows_and_the_changes_since() {
        let base = testkit::TempDir::new();
        let root = base.join("root");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..40 {
            std::fs::write(root.join(format!("n{i:02}.txt")), "the budget").unwrap();
        }
        let e = Engine::saved(vec![root.clone()], base.join("store"));
        e.set_memory_settings(crate::MemorySettings {
            limit: crate::MemoryLimit::Auto,
            profile: crate::Profile::Tiny,
        })
        .unwrap();
        e.index_now();
        crate::tests::wait_tiny(&e);
        for new in ["a.txt", "n07b.txt", "z.txt"] {
            std::fs::write(root.join(new), "a budget too").unwrap();
        }
        let end = Instant::now() + Duration::from_secs(10);
        while e.search("ext:txt", Sort::default()).unwrap().count() < 43 {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
        }
        e.set_text_source(Some(Arc::new(Disk)), Guard::default());
        let found = all_rows(&e.search("content:budget", Sort::default()).unwrap());
        let listed = e.search("ext:txt", Sort::default()).unwrap().rows(0, 100);
        assert!(e.uses_tiny());
        assert_eq!(found.len(), 43);
        assert_eq!(
            found,
            listed.into_iter().map(|r| r.path).collect::<Vec<_>>()
        );
        let f = Arc::new(Fake::recalling(vec![root], u64::MAX));
        e.set_text_source(Some(f), Guard::default());
        let found = all_rows(&e.search("content:needle", Sort::default()).unwrap());
        let q = crate::parse("content:needle", 0).unwrap();
        let files = e.known_files(&q, Sort::default(), || false).unwrap();
        let known = files.look(&q, &|| false);
        let known = known.unwrap().rows(0, 100).into_iter().map(|r| r.path);
        assert!(!found.is_empty() && known.eq(found));
        e.shutdown();
    }

    /// The first candidate of a `content:` search over `names`, in the list's order.
    fn first_candidate(e: &Engine, names: &str) -> PathBuf {
        let h = e.search(names, Sort::default()).unwrap();
        let f = Fake::new();
        h.rows(0, usize::MAX >> 1)
            .into_iter()
            .find(|r| readable(&f, r))
            .expect("a candidate")
            .path
    }

    /// Wait until `test` holds of the scan's progress.
    fn wait_for(h: &Handle, test: impl Fn(&ContentProgress) -> bool) -> ContentProgress {
        let start = Instant::now();
        loop {
            let p = h.content_progress().unwrap();
            if test(&p) {
                return p;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{p:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn the_bound_counts_hits_decided_behind_a_slow_first_candidate() {
        let e = engine_of(&tree(11, 600));
        let f = Arc::new(Fake::holding(first_candidate(&e, "")));
        e.set_text_source(Some(f.clone()), Guard::default());
        let want = expected(&e, "", Sort::default(), &f);
        let h = e.search("content:needle", Sort::default()).unwrap();
        let p = wait_for(&h, |p| p.listed && p.read + 1 == p.candidates);
        assert!(!f.released());
        assert!(!p.done, "{p:?}");
        assert!(want.len() > 3, "too few to test: {}", want.len());
        assert!(h.rows(0, 1).is_empty(), "nothing settles behind the first");
        let quick = h.quick_count();
        assert!(
            matches!(quick, Count::AtMost(n) if n >= want.len() as u64),
            "{quick:?} below the {} found, at {p:?}",
            want.len()
        );
        f.release();
        assert_eq!(h.count(), want.len() as u64);
        assert_eq!(all_rows(&h), want);
    }

    #[test]
    fn a_cancelled_scan_is_not_scanning_while_a_read_runs_on() {
        let e = engine_of(&tree(11, 600));
        let f = Arc::new(Fake::holding(first_candidate(&e, "")));
        e.set_text_source(Some(f.clone()), Guard::default());
        let h = e.search("content:needle", Sort::default()).unwrap();
        f.wait_holding();
        assert!(h.scanning());
        h.cancel();
        assert!(!f.released());
        assert!(!h.scanning(), "{:?}", h.content_progress());
        let p = h.content_progress().unwrap();
        assert!(p.done, "{p:?}");
        // What a stopped scan tells stays as it was when stopped.
        f.release();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(h.content_progress().unwrap(), p);
        assert_eq!(h.quick_count(), Count::Exact(0));
        assert_eq!(h.count(), 0);
    }

    #[test]
    fn a_source_that_stops_reading_counts_as_stopped() {
        let f = Arc::new(Fake {
            available_reads: 60,
            ..Fake::new()
        });
        let e = engine_with(f.clone(), Guard::default());
        let h = e.search("content:needle", Sort::default()).unwrap();
        let p = wait_for(&h, |p| p.done);
        assert!(p.unavailable, "{p:?}");
        assert!(p.found > 0, "too few read to test: {p:?}");
        assert_eq!(h.count(), 0);
        assert_eq!(h.quick_count(), Count::Exact(h.count()));
        assert!(!h.scanning());
    }
}

/// Scans on random thread schedules: `RUSTFLAGS='--cfg shuttle' cargo test -p engine --lib
/// shuttle_tests` (the gate's `shuttle` step). Shuttle reports a schedule in which every thread
/// waits, so a missed wake-up fails even where no assertion looks. Its timed waits never time
/// out: `ROWS_WAIT` cannot cover for one.
#[cfg(all(test, shuttle))]
mod shuttle_tests {
    use super::*;
    use crate::tests::{engine_of, tree};
    use crate::{Engine, Sort};

    /// Reads `.txt` and `.md` files: "needle" in those whose path has an even length. The
    /// third read and later find the source unavailable when `fails`.
    struct Texts {
        fails: bool,
        reads: Mutex<usize>,
    }

    impl TextSource for Texts {
        fn extensions(&self) -> &[&[u8]] {
            &[b"txt", b"md"]
        }

        fn text(
            &self,
            path: &Path,
            _: u64,
            _: i64,
            _: &dyn Fn() -> bool,
            take: &mut dyn FnMut(&str) -> bool,
        ) -> Result<(), Unread> {
            let n = {
                let mut n = self.reads.lock().unwrap();
                *n += 1;
                *n
            };
            if self.fails && n > 2 {
                return Err(Unread::Unavailable);
            }
            take(if holds(path) { "a needle" } else { "hay" });
            Ok(())
        }

        fn recall(&self, _: &[String], _: &(dyn Fn() -> bool + Sync)) -> Option<Box<dyn Recall>> {
            Some(Box::new(Told))
        }

        fn recall_id(&self, path: &Path, _: u64, _: i64) -> u64 {
            path.as_os_str().len() as u64
        }

        fn parallel(&self) -> usize {
            1
        }

        fn on_share(&self, path: &Path) -> bool {
            path.as_os_str().len().is_multiple_of(3)
        }

        fn share_parallel(&self) -> usize {
            2
        }
    }

    fn holds(p: &Path) -> bool {
        p.as_os_str().len().is_multiple_of(2)
    }

    /// An index of a third of the files.
    struct Told;

    impl Recall for Told {
        fn of(&self, id: u64) -> Recalled {
            match id % 6 {
                1 => Recalled::Lacks,
                4 => Recalled::Holds,
                _ => Recalled::Unknown,
            }
        }
    }

    /// `body` over many schedules, half of them random and half with few preemptions (PCT),
    /// with a scan of the text files of a small tree.
    fn check(fails: bool, guard: Guard, body: fn(Scan, Vec<Row>)) {
        let engine: Arc<Engine> = Arc::new(engine_of(&tree(11, 40)));
        let run = move || {
            let names = Arc::new(engine.search("", Sort::default()).unwrap());
            let source = Arc::new(Texts {
                fails,
                reads: Mutex::new(0),
            });
            let want: Vec<Row> = names
                .rows(0, usize::MAX >> 1)
                .into_iter()
                .filter(|r| tests::readable(&*source, r) && holds(&r.path))
                .collect();
            assert!(want.len() > 2, "too few to test: {}", want.len());
            let words = ["needle".to_string()];
            let memory = Arc::default();
            let scan = Scan::start(names, &words, Fold::Bare, source, guard, memory);
            body(scan, want);
        };
        testkit::shuttle::check(run);
    }

    fn paths(rows: &[Row]) -> Vec<&Path> {
        rows.iter().map(|r| r.path.as_path()).collect()
    }

    #[test]
    fn a_reader_of_rows_gets_them_all_in_order() {
        check(false, Guard::default(), |scan, want| {
            let first = scan.rows(0, 2, ROWS_WAIT);
            assert_eq!(paths(&first), paths(&want[..2]));
            let p = scan.wait_done();
            assert!(p.done && p.listed && p.read == p.candidates, "{p:?}");
            assert_eq!(paths(&scan.rows(0, 1000, ROWS_WAIT)), paths(&want));
        });
    }

    #[test]
    fn a_held_scan_goes_on_when_told_to() {
        let ask = Guard {
            files: 1,
            ..Guard::default()
        };
        check(false, ask, |scan, want| {
            scan.consent();
            assert!(scan.wait_done().done);
            assert_eq!(paths(&scan.rows(0, 1000, ROWS_WAIT)), paths(&want));
        });
    }

    #[test]
    fn a_held_scan_gives_no_rows_before_it_asks() {
        let ask = Guard {
            files: 1,
            ..Guard::default()
        };
        check(false, ask, |scan, want| {
            assert!(scan.rows(0, 1, ROWS_WAIT).is_empty());
            assert!(scan.progress().held);
            scan.consent();
            assert_eq!(paths(&scan.rows(0, 1, ROWS_WAIT)), paths(&want[..1]));
        });
    }

    #[test]
    fn a_stopped_scan_lets_everyone_go() {
        check(false, Guard::default(), |scan, want| {
            let scan = Arc::new(scan);
            let waits = {
                let scan = scan.clone();
                thread::spawn(move || scan.wait_done())
            };
            let reads = {
                let scan = scan.clone();
                thread::spawn(move || scan.rows(0, 1000, ROWS_WAIT))
            };
            scan.stop();
            assert!(waits.join().unwrap().done);
            let got = reads.join().unwrap();
            assert_eq!(paths(&got), paths(&want[..got.len()]), "a prefix");
        });
    }

    #[test]
    fn a_source_that_goes_away_ends_the_scan() {
        check(true, Guard::default(), |scan, _| {
            let p = scan.wait_done();
            assert!(p.done && p.unavailable, "{p:?}");
        });
    }
}
