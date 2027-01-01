//! The tiny profile: once the saved index has caught up with the disk,
//! write the index's tiny file beside the save, end the writer, let the in-memory index go,
//! and answer every search from the file through a page cache sized to what the memory limit
//! leaves (`index_core::Tiny`), with the changes since beside it.
//!
//! The watcher keeps running: its changes go to the live layer (`index_core::TinyLive`), a
//! writer of its own over the folders the changes touched, read in from the file. A search
//! merges the file's rows, less those the changes replaced, with the live layer's.
//!
//! When the live layer holds more than `DELTA_CAP`, or holds a quarter of it and the changes
//! have paused for `IDLE`, the file is written again from the file and the layer, on a thread
//! of its own and under the build grant (`index_core::Frozen::write`), alternating between two
//! names so that the open file is never replaced. Changes go on meanwhile, kept by their paths,
//! and are applied over the new file when it opens.
//!
//! Refused on a hard drive: every first screen is a few rounds of random reads, about 200 ms
//! on one; and on a network drive, which may also go at any time. There the index stays in
//! memory and `tiny_problem` says why.

use crate::left_off::{Saved, LEFT_OFF};
use crate::start::Cause;
use crate::{path_of, Engine, Profile, Progress, Row, Status};
use index_core::{
    AttrSet, Budget, Change, Feed, Pager, SendError, Snapshot, Tag, Tiny, TinyEntry, TinyLive,
};
use oskit::lock;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The tiny file's name in the save folder.
pub(crate) const FILE: &str = "tiny";
/// The least page cache the tiny index reads through: 8 MB.
pub(crate) const CACHE: u64 = 8 << 20;
/// What the tiny index may hold with no memory limit set: its resident part, the changes and
/// the page cache, which fills what the rest leaves.
pub(crate) const NO_LIMIT: u64 = 256 << 20;

/// The budget the tiny index holds to under the limit `limit` (`None`: no limit): the page
/// cache gets what the resident part and the changes leave (`Pager` sizes it by `room_for`).
pub(crate) fn budget_limit(limit: Option<u64>) -> u64 {
    limit.unwrap_or(NO_LIMIT).max(CACHE + DELTA_CAP)
}
/// What the changes since the file may hold before the file is written again; while they
/// hold less, the cache may use the rest.
pub(crate) const DELTA_CAP: u64 = 4 << 20;
/// Changes waiting for the live layer: the flood limit, as the writer's queue.
const QUEUE: usize = 4096;
/// Changes applied before a view is published.
const BATCH: usize = 256;
/// The least time between two views.
const INTERVAL: Duration = Duration::from_millis(100);
/// How long the changes pause before a live layer of a quarter of `DELTA_CAP` or more is
/// written into the file.
const IDLE: Duration = Duration::from_secs(60);
/// After a failed write, the least wait before the next.
const RETRY: Duration = Duration::from_secs(600);
/// After a failed write, with the layer held paused: the watcher waits on it.
const RETRY_PAUSED: Duration = Duration::from_secs(30);
/// What writing the file again takes beside it, in quarters of its size: the new file and its
/// scratch files (372 B an entry at the most, for a file of 168 B, at 20M NAS-like entries).
const REWRITE_TAKES: u64 = 9;
/// What the live layer may hold while the file is written again before it stops taking
/// changes: the watcher's queue then fills and the walk or the watcher waits, until the new
/// file takes the changes in.
const PAUSE_OVER: u64 = 4 * DELTA_CAP;

/// The file the tiny index is written to after `name`: two names in turn, so that a file open
/// for searches is never replaced.
fn other_file(name: &str) -> &'static str {
    if name == FILE {
        FILE_B
    } else {
        FILE
    }
}

/// The tiny file's second name (see `other_file`).
pub(crate) const FILE_B: &str = "tiny.b";

/// Beside the tiny file when Auto chose the profile: what the saved index needed of the limit
/// then, laid out as Auto lays it out (`Need`), so that a later start weighs the file against
/// the limit by what the index measured, not by a rate per entry. Folder-heavy trees need
/// more per entry than others: 25-27 B at 20M with 35-36% folders (the Windows tree, a /usr
/// copy grown so), against 22 B for root.
pub(crate) const NEED: &str = "tiny.need";

/// Without a recorded need (a file the tiny profile wrote, or one from before the record), the
/// least an index can need of a limit per entry under Auto: rows on disk, names compressed,
/// packed, with its cache of decoded names full. Measured at 20M (`paged_bench <store> auto`):
/// 12.1 B for /usr (9% folders), 15.4 B for a /usr copy with 36% folders, each with
/// `MIN_CACHE` more. A file whose entries need more than the limit at this rate is of an
/// index that cannot fit, and is taken without opening the store; below it the store is
/// opened and measured, and the file written again if it still does not fit.
const LEAST_PER_ENTRY: u64 = 10;

/// What a saved index needed of a memory limit under Auto: the bytes it held in RAM, with
/// `MIN_CACHE` for the page cache when its rows were on disk, at `rows` entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Need {
    pub(crate) bytes: u64,
    pub(crate) rows: u64,
}

impl Need {
    /// The need at `rows` entries, at the same bytes per entry.
    fn at(self, rows: u64) -> u64 {
        (u128::from(self.bytes) * u128::from(rows) / u128::from(self.rows.max(1)))
            .min(u128::from(u64::MAX)) as u64
    }

    /// Record the need in `dir` (`NEED`).
    fn save(self, dir: &Path) -> std::io::Result<()> {
        let text = format!("{} {}\n", self.bytes, self.rows);
        oskit::file::replace_unsynced(&dir.join(NEED), text.as_bytes())
    }

    /// The need recorded in `dir`, if a readable one is there.
    fn load(dir: &Path) -> Option<Need> {
        let text = std::fs::read_to_string(dir.join(NEED)).ok()?;
        let mut w = text.split_whitespace().map(str::parse::<u64>);
        let (Some(Ok(bytes)), Some(Ok(rows)), None) = (w.next(), w.next(), w.next()) else {
            return None;
        };
        Some(Need { bytes, rows })
    }
}

/// Whether an index of `rows` entries cannot fit `limit` under Auto: by the `need` recorded
/// when Auto chose the tiny profile, scaled to `rows`, or without one by `LEAST_PER_ENTRY`.
pub(crate) fn over_limit(need: Option<Need>, rows: u64, limit: u64) -> bool {
    match need {
        Some(need) => need.at(rows) > limit,
        None => rows.saturating_mul(LEAST_PER_ENTRY) > limit,
    }
}

/// The need recorded for an index that only the tiny file can hold (more names than a store
/// takes): over any limit.
pub(crate) const ONLY: Need = Need {
    bytes: u64::MAX / 2,
    rows: 1,
};

/// Make room in `dir` for a first tiny file: leftovers of a write that did not finish, and a
/// store there, which is not this index or could not be read, or the start had opened it. The
/// note of folders not read goes too: it was of the index before.
pub(crate) fn clear_for_tiny(dir: &Path) {
    retire_tiny(dir);
    for note in [crate::FAILED, LEFT_OFF] {
        let _ = std::fs::remove_file(dir.join(note));
    }
    index_core::Store::clear(dir);
}

/// The tiny files in `dir` are no longer the index: the store took over, and changes after
/// now go to it alone. A later start must not take them up again.
pub(crate) fn retire_tiny(dir: &Path) {
    for f in [FILE, FILE_B, NEED, MARK] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    remove_leftovers(dir);
}

/// The tiny file in `dir`, if one is there: the newer of the two names, if both are (a rewrite
/// cut short).
pub(crate) fn newest(dir: &Path) -> Option<&'static str> {
    let at = |f: &str| std::fs::metadata(dir.join(f)).ok()?.modified().ok();
    let files = [FILE, FILE_B].into_iter().filter_map(|f| Some((at(f)?, f)));
    // `FILE` for the same time.
    files.rev().max_by_key(|f| f.0).map(|f| f.1)
}

/// Why `Engine::read_tiny` does not read the file there.
#[derive(Debug)]
pub(crate) enum Unread {
    /// An index of other folders, or walked with other settings.
    Other,
    Broken(String),
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unread::Other => f.write_str("the saved index is of other folders or settings"),
            Unread::Broken(e) => write!(f, "the saved index cannot be read ({e})"),
        }
    }
}

/// The set the tiny file at `path` keeps.
pub(crate) fn keeps(path: &Path) -> Option<AttrSet> {
    let tiny = Tiny::open(path, &Pager::new(Budget::new(None))).ok()?;
    Some(tiny.attrs())
}

/// Where the change journal stood for the tiny file and no change over it, saved beside the
/// file: the nonce of the file (`Tiny::nonce`), then the mark. A catch-up that finds nothing
/// changed leaves the file as it is, and its mark as old as the file; without this, each start
/// read the journal from that old mark, and once the journal had dropped it (or the file was
/// a first index, written with none), walked everything again: 215 s for C: on Windows
/// instead of 0.2 s (2026-12-13). Writing the file again for a new mark alone would cost a
/// whole write.
const MARK: &str = "tiny.mark";

/// The mark saved beside the tiny file whose nonce is `nonce`, if one is.
fn saved_mark(dir: &Path, nonce: u64) -> Option<Vec<u8>> {
    let b = std::fs::read(dir.join(MARK)).ok()?;
    let (n, mark) = b.split_first_chunk::<8>()?;
    (u64::from_le_bytes(*n) == nonce && !mark.is_empty()).then(|| mark.to_vec())
}

/// Save `mark` beside the tiny file whose nonce is `nonce`. A power cut may lose it, which
/// costs a walk.
fn save_mark(dir: &Path, nonce: u64, mark: &[u8]) -> std::io::Result<()> {
    let mut b = nonce.to_le_bytes().to_vec();
    b.extend_from_slice(mark);
    oskit::file::replace_unsynced(&dir.join(MARK), &b)
}

/// Remove what a write that did not finish left in `dir`: its sections, sort runs and file.
fn remove_leftovers(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        if n.starts_with("tiny") && [".part", ".sort", ".tmp"].iter().any(|e| n.ends_with(e)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A source for a file written from `old` and a live layer at shadow version `version`.
fn source_after(old: u64, version: u64) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (old, version).hash(&mut h);
    h.finish()
}

/// What a tiny file written from `snap` records as its source.
fn source_of(snap: &Snapshot) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    snap.version().hash(&mut h);
    snap.rows().hash(&mut h);
    h.finish()
}

impl Engine {
    /// With the tiny profile chosen, or under Auto when the index does not fit the limit
    /// (`auto_wants_tiny`), switch install `n` to it on a thread of its own, unless the save is
    /// on a slow drive or a switch has failed.
    pub(crate) fn tiny_soon(&self, n: u64) {
        if self.shared.tiny_failed.load(Ordering::SeqCst) {
            return;
        }
        let m = self.memory_settings();
        let chosen = m.profile == Profile::Tiny;
        let need = if m.profile == Profile::Auto {
            self.auto_wants_tiny()
        } else {
            None
        };
        if !chosen && need.is_none() {
            return;
        }
        let Some(dir) = self.shared.store_dir() else {
            return;
        };
        if let Some(on) = self.slow_drive() {
            // Auto on a slow drive holds the index in RAM; nothing to say.
            if chosen {
                let why = match on {
                    crate::SlowDrive::HardDrive => {
                        "the tiny profile is not used on a hard drive, where every search would \
                         wait on seeks (about 200 ms a screen); the index is kept in memory"
                    }
                    crate::SlowDrive::Network => {
                        "the tiny profile is not used on a network drive, where every search \
                         would wait on the network; the index is kept in memory"
                    }
                };
                self.tiny_refused(why.into());
            }
            return;
        }
        let e = self.clone();
        let _ = std::thread::Builder::new()
            .name("dizzy-tiny".into())
            .spawn(move || e.switch_to_tiny(n, &dir, need));
    }

    /// Whether Auto should use the tiny profile, and what the index needs of the limit if so:
    /// a memory limit is set and the index, as Auto opened it (rows on disk, names compressed,
    /// packed, each as needed), holds more than the limit less the least page cache
    /// (`index_core::fits`), its cache of decoded names counted full as the store counted it.
    ///
    /// Only once the store has packed it: a plain index that fitted at opening and has grown
    /// past the limit since (changes caught up, tables built on first use) opens packed next
    /// time, with room to spare, so it is not worth a tiny file (gigabytes, minutes at 20M).
    fn auto_wants_tiny(&self) -> Option<Need> {
        let limit = self.tiny_limit()?;
        let s = self.pin()?;
        let on_disk = s.base().rows_on_disk();
        let pretend = lock(&self.shared.pretend).index_bytes;
        if pretend.is_none() && !s.base().is_packed() {
            return None;
        }
        let held = pretend.unwrap_or_else(|| s.bytes_when_full());
        if index_core::fits(held, on_disk, limit) {
            return None;
        }
        let cache = if on_disk { index_core::MIN_CACHE } else { 0 };
        Some(Need {
            bytes: held.saturating_add(cache),
            rows: s.rows(),
        })
    }

    /// The identity a tiny file is written with: the store's (roots and attributes), then a
    /// hash of what the walk settings of generation `gen` leave out; one that no start
    /// accepts when the settings have moved on since `gen`. A start takes a file only when
    /// the walk it holds is the one the settings now ask for.
    pub(crate) fn tiny_identity(&self, attrs: AttrSet, gen: u64) -> Vec<u8> {
        let mut id = crate::identity(&self.shared.roots(), attrs);
        let (opt, now) = self.watch_options();
        id.extend_from_slice(b"\0walk");
        if now == gen {
            let s = &opt.walk.settings;
            // The index's own folder is always left out, wherever it is: as the default one,
            // so that the file is still this index after a move.
            let mut skip = opt.walk.skip.clone();
            if let (Some(home), Some(now)) = (&self.shared.home_dir, self.shared.store_dir()) {
                skip.iter_mut()
                    .filter(|p| **p == now)
                    .for_each(|p| p.clone_from(home));
            }
            let key = format!(
                "{:?}",
                (
                    &s.skip_names,
                    &s.places,
                    s.skip_system,
                    s.skip_hidden,
                    s.show_unreadable,
                    &skip,
                )
            );
            id.extend_from_slice(&oskit::fnv1a(key.bytes()).to_le_bytes());
        } else {
            id.extend_from_slice(b"\0stale");
        }
        id
    }

    /// The settings generation now.
    pub(crate) fn settings_gen(&self) -> u64 {
        lock(&self.shared.settings).gen
    }

    fn tiny_refused(&self, why: String) {
        *lock(&self.shared.tiny_problem) = Some(why);
        self.shared.bump();
    }

    /// Write the tiny file of install `n`'s index, end its writer, and search the file with
    /// the changes since beside it (`TinyLive`): the watcher keeps running, its changes routed
    /// to the live layer from the moment the writer is told to end. Searches read the
    /// installed index until the switch.
    /// Under Auto, `need` is what the index needed of the limit, recorded beside the file for
    /// the next start (`start_from_tiny`).
    fn switch_to_tiny(&self, n: u64, dir: &Path, need: Option<Need>) {
        let _one = lock(&self.shared.to_tiny);
        if self.shared.stopped(n) {
            return;
        }
        // None once a switch before this one is done.
        let Some(first) = self.pin() else {
            return;
        };
        remove_leftovers(dir);
        let _ = std::fs::remove_file(dir.join(NEED));
        let grant = self.tiny_grant();
        let gen = lock(&self.shared.run).watch_gen;
        let id = self.tiny_identity(first.attrs(), gen);
        let names = first.base().names().dictionary().len_bytes() as u64;
        let takes = crate::room::Need::of(first.rows(), names).tiny;
        if let Some(why) = self.no_space_for(takes, 0, dir) {
            return self.tiny_refused(format!("the smallest layout is not used: {why}"));
        }
        let floors = self.keep_floors(&[dir]);
        if let Err(e) = Tiny::write_within(&first, source_of(&first), &id, dir, FILE, grant) {
            self.tiny_refused(format!(
                "the tiny profile's file could not be written ({e}); the index is kept in memory"
            ));
            return;
        }
        // Without the record a later start under Auto opens the store and measures again.
        if let Some(need) = need {
            let _ = need.save(dir);
        }
        // Settings set meanwhile are either in the index by now, and so in the file, or walked
        // for once the live layer takes changes: a walk under way would lose what it sends, and
        // still be told of after `Ready`.
        let _settled = lock(&self.shared.reindexing);
        let written = id;
        let id = self.tiny_identity(first.attrs(), lock(&self.shared.run).watch_gen);
        // From here the watcher's changes wait for the live layer; the writer applies what
        // came before and saves its last checkpoint.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Change>(QUEUE);
        let (feed, writers) = {
            let mut r = lock(&self.shared.run);
            if self.shared.stopped(n) {
                return;
            }
            let Some(route) = r.route.clone() else {
                return;
            };
            route.to_live(tx);
            (r.feed.take(), std::mem::take(&mut r.writers))
        };
        drop(feed);
        for join in writers {
            join();
        }
        // The store let the folder go with its writer: the profile owns it from now on.
        let folder = index_core::lock_folder(dir).ok();
        // The writer is gone: go on from the store, as the next start would.
        let refuse = |folder: Option<index_core::FolderLock>, why: String| {
            self.shared.tiny_failed.store(true, Ordering::SeqCst);
            self.tiny_refused(why);
            let watch = {
                let mut r = lock(&self.shared.run);
                if self.shared.stopped(n) {
                    return;
                }
                if let Some(route) = r.route.take() {
                    route.close();
                }
                r.watch.take()
            };
            drop(watch);
            remove_leftovers(dir);
            let _ = std::fs::remove_file(dir.join(FILE));
            let _ = std::fs::remove_file(dir.join(NEED));
            drop(folder);
            let _job = self.job();
            self.index_saved(dir, true, Cause::Unasked);
        };
        let Some(last) = self.pin() else {
            return;
        };
        // Changes published while the file was written, or settings that changed no entry: write
        // it again from the last state.
        if last.version() != first.version() || id != written {
            if let Err(e) = Tiny::write_within(&last, source_of(&last), &id, dir, FILE, grant) {
                drop((floors, first, last));
                return refuse(
                    folder,
                    format!(
                        "the tiny profile's file could not be written ({e}); the index is kept \
                         in memory"
                    ),
                );
            }
        }
        drop(floors);
        drop(first);
        drop(last);
        let budget = Budget::new(Some(budget_limit(self.memory_settings().limit.bytes())));
        let pager = Pager::new(budget.clone());
        let opened = Tiny::open(&dir.join(FILE), &pager);
        #[cfg(test)]
        let opened = match self.shared.tiny_unreadable.load(Ordering::SeqCst) {
            true => Err("held by another program".to_string()),
            false => opened,
        };
        let tiny = match opened {
            Ok(t) => Arc::new(t),
            Err(e) => {
                return refuse(
                    folder,
                    format!(
                        "the tiny profile's file could not be read back ({e}); the index is \
                         kept in memory"
                    ),
                );
            }
        };
        let live = TinyLive::new(tiny.clone());
        let mut r = lock(&self.shared.run);
        // After the run lock, as an install takes it (`begin`).
        let mut s = lock(&self.shared.status);
        if self.shared.stopped(n) {
            return;
        }
        let _ = std::fs::remove_file(dir.join(FILE_B));
        *lock(&self.shared.tiny_id) = Some(id);
        r.lock = folder;
        let before = self.go_live(&mut r, live, rx, budget, pager, dir, FILE);
        drop(r);
        self.shared.put_status(
            &mut s,
            Status::Ready {
                entries: tiny.rows(),
                unsaved: None,
            },
        );
        drop(s);
        drop(before);
    }

    /// Make `live` what searches read and start its thread, taking changes from `rx`; the
    /// file is `dir/file`. Called with the run lock held. Returns the index before
    /// (`set_index`).
    #[allow(clippy::too_many_arguments)]
    fn go_live(
        &self,
        r: &mut crate::Running,
        live: TinyLive,
        rx: Receiver<Change>,
        budget: Budget,
        pager: Pager,
        dir: &Path,
        file: &'static str,
    ) -> Option<crate::Index> {
        *lock(&self.shared.tiny) = Some(live.view());
        let before = self.set_index(None);
        *lock(&self.shared.pager) = Some(pager.clone());
        *lock(&self.shared.tiny_problem) = None;
        *lock(&self.shared.tiny_unsaved) = None;
        *lock(&self.shared.tiny_file) = Some(dir.join(file));
        // Searches read the tiny file now, not the index.
        self.shared.bump();
        let e = self.clone();
        let at = Place {
            dir: dir.to_path_buf(),
            file,
            pager,
            grant: self.tiny_grant(),
            route: r.route.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("dizzy-tiny-live".into())
            .spawn(move || e.follow_live(live, rx, budget, at))
            .expect("the live thread starts");
        r.writers.push(Box::new(move || {
            let _ = thread.join();
        }));
        before
    }

    /// At a start with a save folder: search the tiny file there, if the profile reads one and
    /// the file is this index's (its roots, attributes and walk settings), without opening the
    /// saved index; then catch up from the file's journal mark (or by walking) into the live
    /// layer. False to open the saved index instead; the store then retires the file
    /// (`retire_tiny`), so a tiny file left in the folder is always the latest index. Under Auto
    /// the file is taken only when the index still cannot fit the limit: by the need Auto
    /// recorded when it chose the profile (`NEED`), scaled to the file's entries. Without a
    /// record (a file the tiny profile wrote) only when its entries cannot fit at the least
    /// any index needs (`LEAST_PER_ENTRY`); otherwise the store is opened and measured.
    ///
    /// `attrs` is what the file must keep; `late` when the settings want what an index from
    /// before lacks (`Engine::lags`), which it then goes on without.
    pub(crate) fn start_from_tiny(&self, dir: &Path, attrs: AttrSet, late: bool) -> bool {
        let m = self.memory_settings();
        let wanted = matches!(m.profile, Profile::Tiny | Profile::Auto);
        if !wanted || self.on_slow_drive() {
            return false;
        }
        let Some(file) = newest(dir) else {
            return false;
        };
        let Ok(folder) = index_core::lock_folder(dir) else {
            return false;
        };
        let budget = Budget::new(Some(budget_limit(m.limit.bytes())));
        let pager = Pager::new(budget.clone());
        let Ok(tiny) = Tiny::open(&dir.join(file), &pager) else {
            return false;
        };
        let id = self.tiny_identity(attrs, self.settings_gen());
        if tiny.identity() != id.as_slice() || tiny.attrs() != attrs {
            return false;
        }
        // Under Auto the file is taken only for an index that cannot fit the limit now: a
        // limit raised since, or a file left by the tiny profile of an index that might fit,
        // opens the store instead.
        if m.profile == Profile::Auto {
            let limit = self.tiny_limit().unwrap_or(u64::MAX / 4);
            let over = over_limit(Need::load(dir), tiny.rows(), limit);
            if !over {
                return false;
            }
        }
        *lock(&self.shared.tiny_id) = Some(id);
        let _ = std::fs::remove_file(dir.join(if file == FILE { FILE_B } else { FILE }));
        remove_leftovers(dir);
        self.take_left_off(dir, Some(Saved::Tiny(tiny.nonce())));
        // A mark saved since the file was written, when nothing had changed over it, is
        // newer than the file's own.
        let mark = saved_mark(dir, tiny.nonce()).or_else(|| tiny.mark().map(<[u8]>::to_vec));
        let tiny = Arc::new(tiny);
        let live = TinyLive::new(tiny.clone());
        let (tx, rx) = std::sync::mpsc::sync_channel::<Change>(QUEUE);
        let (n, before) = {
            let mut r = lock(&self.shared.run);
            if self.shared.closing.load(Ordering::SeqCst) {
                return true;
            }
            let old = std::mem::take(&mut *r);
            r.writers = old.writers;
            r.attrs = attrs;
            r.lock = Some(folder);
            r.route = Some(Route::live(tx));
            let before = self.go_live(&mut r, live, rx, budget, pager, dir, file);
            // The layer has no change yet: the catch-up's walk compares with the file, on
            // its own threads, and sends only what changed.
            *lock(&self.shared.tiny_baseline) = Some(tiny);
            (self.begin(Status::CatchingUp(Progress::Starting)), before)
        };
        drop(before);
        self.after_first_search(n);
        self.catch_up_with(n, true, late, mark, None);
        true
    }

    /// Search the tiny file in `dir` as it is, for a client that follows no changes: the app
    /// may have it open and keeps the folder. `None` when there is none, and the store is the
    /// index; else the store, if any, stopped following the disk when the file took over, and
    /// is not to be read.
    pub(crate) fn read_tiny(&self, dir: &Path, attrs: AttrSet) -> Option<Result<(), Unread>> {
        let file = newest(dir)?;
        let limit = self.memory_settings().limit.bytes();
        let pager = Pager::new(Budget::new(Some(budget_limit(limit))));
        let tiny = match Tiny::open(&dir.join(file), &pager) {
            Ok(t) => t,
            Err(e) => return Some(Err(Unread::Broken(e.to_string()))),
        };
        let id = self.tiny_identity(attrs, self.settings_gen());
        if tiny.identity() != id.as_slice() || tiny.attrs() != attrs {
            return Some(Err(Unread::Other));
        }
        *lock(&self.shared.tiny) = Some(TinyLive::new(Arc::new(tiny)).view());
        *lock(&self.shared.index) = None;
        *lock(&self.shared.pager) = Some(pager);
        self.shared.bump();
        let why = "read without following changes".into();
        self.report(None, Status::ReadOnly(why));
        Some(Ok(()))
    }

    /// How a first index saved in `dir` ends. Holds the folder from now on when the profile is
    /// the tiny one, whose file is written there by this process alone.
    pub(crate) fn first_ending(
        &self,
        dir: &Path,
        bound: Option<crate::BuildLimit>,
    ) -> crate::room::FirstEnding {
        let profile = self.memory_settings().profile;
        let tiny_allowed = !self.on_slow_drive();
        let folder = index_core::lock_folder(dir).ok();
        if folder.is_some() {
            // None of them is this index, or the start had taken it.
            retire_tiny(dir);
            index_core::remove_scratch(dir);
        }
        crate::room::FirstEnding {
            engine: self.downgrade(),
            dir: dir.to_path_buf(),
            profile,
            tiny_allowed,
            tiny_limit: self.tiny_limit(),
            bound,
            freed: crate::limit::disk_use(dir).unwrap_or(0),
            lock: Mutex::new(folder.filter(|_| profile == Profile::Tiny && tiny_allowed)),
        }
    }

    /// Where a first index goes as a tiny file: `dir`, for a walk that keeps `attrs` under the
    /// settings of generation `gen`.
    pub(crate) fn tiny_out(&self, dir: &Path, attrs: AttrSet, gen: u64) -> ingest::TinyOut {
        ingest::TinyOut {
            dir: dir.to_path_buf(),
            name: FILE.into(),
            source: 0,
            identity: self.tiny_identity(attrs, gen),
            grant: self.tiny_grant(),
            mark: None,
        }
    }

    /// Search the tiny file a first walk wrote in `dir`, with its watcher `w` following
    /// changes into the live layer.
    pub(crate) fn follow_first_tiny(
        &self,
        dir: &Path,
        folder: Option<index_core::FolderLock>,
        w: crate::Watch,
    ) {
        let m = self.memory_settings();
        let budget = Budget::new(Some(budget_limit(m.limit.bytes())));
        let pager = Pager::new(budget.clone());
        let tiny = match Tiny::open(&dir.join(FILE), &pager) {
            Ok(t) => Arc::new(t),
            Err(e) => {
                self.report(
                    None,
                    Status::Failed(format!("the index was written but does not read back: {e}")),
                );
                return;
            }
        };
        let by_rate = self
            .tiny_limit()
            .is_some_and(|l| over_limit(None, tiny.rows(), l));
        if m.profile == Profile::Auto && !by_rate {
            // Not for its weight but its names: a later start takes the file all the same.
            let _ = ONLY.save(dir);
        }
        let live = TinyLive::new(tiny);
        let (tx, rx) = std::sync::mpsc::sync_channel::<Change>(QUEUE);
        let (n, before) = {
            let mut r = lock(&self.shared.run);
            if self.shared.closing.load(Ordering::SeqCst) {
                return;
            }
            let old = std::mem::take(&mut *r);
            r.writers = old.writers;
            r.attrs = w.attrs;
            r.lock = folder;
            r.route = Some(Route::live(tx));
            let before = self.go_live(&mut r, live, rx, budget, pager, dir, FILE);
            let ready = Status::Ready {
                entries: 0,
                unsaved: None,
            };
            (self.begin(ready), before)
        };
        drop(before);
        self.attach(n, w.w, w.gen, true);
    }

    /// What writing a tiny file may hold: the build grant of the memory limit.
    fn tiny_grant(&self) -> usize {
        Budget::new(self.memory_settings().limit.bytes())
            .build_grant()
            .map_or(index_core::WRITE_GRANT, |g| g as usize)
    }

    /// Apply the watcher's changes to the live layer, publishing a view for searches at most
    /// every `INTERVAL`, until the route closes; write the file again when the layer grows or
    /// the changes pause (see the module).
    fn follow_live(&self, mut live: TinyLive, rx: Receiver<Change>, budget: Budget, mut at: Place) {
        let mut held = budget.charge(Tag::Delta, 0);
        // The layer as it stands but for what `dirty` says; making a view goes through every
        // folder that changed.
        let mut view = live.view();
        let mut resident = budget.charge(Tag::Resident, view.tiny().resident_bytes() as u64);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut dirty = false;
        let mut last_change = Instant::now();
        let mut writing: Option<Writing> = None;
        let mut not_before = Instant::now();
        // The last write failed (a full disk, say): until one succeeds the layer is held to
        // `PAUSE_OVER` too, and the write is tried again sooner.
        let mut failing = false;
        // The mark last saved beside the file, with the file's nonce (`save_mark`).
        let mut saved: Option<(u64, Vec<u8>)> = None;
        // Whether the file (by its nonce) has a journal mark of its own or saved beside it.
        let mut marked: Option<(u64, bool)> = None;
        // When the file is to be written again if nothing else comes: until then, or for good
        // with `None`, the thread sleeps until the next change.
        let mut write_at = None;
        // Every change sent was taken in.
        let mut whole = true;
        loop {
            // While the file is written again, or cannot be, a layer past `PAUSE_OVER` takes
            // no more: the watcher waits (its queue fills), and the layer's memory stays
            // bounded.
            let paused = (writing.is_some() || failing) && live.held_bytes() as u64 > PAUSE_OVER;
            let next = if paused {
                // Paused, the queue's end is not read: a closed route ends the thread here.
                if at.route.as_ref().is_none_or(|r| r.closed()) {
                    whole = false;
                    break;
                }
                std::thread::sleep(INTERVAL);
                Err(RecvTimeoutError::Timeout)
            } else {
                let wait = if writing.is_some() {
                    Some(INTERVAL)
                } else {
                    write_at.map(|t: Instant| t.saturating_duration_since(Instant::now()))
                };
                match wait {
                    Some(t) => rx.recv_timeout(t),
                    None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                }
            };
            match next {
                Ok(change) => {
                    change(&mut live);
                    dirty = true;
                    // Apply what is queued before publishing, up to a batch.
                    for _ in 0..BATCH {
                        if (writing.is_some() || failing) && live.held_bytes() as u64 > PAUSE_OVER {
                            break;
                        }
                        match rx.try_recv() {
                            Ok(c) => c(&mut live),
                            Err(_) => break,
                        }
                    }
                    last_change = Instant::now();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if writing.as_ref().is_some_and(|w| w.join.is_finished()) {
                let w = writing.take().expect("checked");
                match w.join.join() {
                    Ok(Ok(_)) => match Tiny::open(&at.dir.join(w.file), &at.pager) {
                        Ok(t) => {
                            resident.set(t.resident_bytes() as u64);
                            let mut next = TinyLive::new(Arc::new(t));
                            next.replay(live.take_log());
                            live = next;
                            let old = std::mem::replace(&mut at.file, w.file);
                            *lock(&self.shared.tiny_file) = Some(at.dir.join(at.file));
                            failing = false;
                            self.tiny_unsaved(None);
                            dirty = true;
                            // The old file goes once no search holds it; the next write
                            // replaces it if it is still held now.
                            let old = at.dir.join(old);
                            view = live.view();
                            *lock(&self.shared.tiny) = Some(view.clone());
                            let _ = std::fs::remove_file(old);
                            // Counted last: who sees the rewrite sees the old file's removal too.
                            self.shared.tiny_rewrites.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => {
                            live.take_log();
                            failing = true;
                            self.tiny_unsaved(Some(e.to_string()));
                            not_before = Instant::now() + retry(&live);
                        }
                    },
                    r => {
                        live.take_log();
                        remove_leftovers(&at.dir);
                        failing = true;
                        self.tiny_unsaved(Some(match r {
                            Ok(Err(e)) => e.to_string(),
                            _ => "the write stopped".into(),
                        }));
                        not_before = Instant::now() + retry(&live);
                    }
                }
            }
            if dirty {
                view = live.view();
                // Nothing changed over the file: a new mark holds for the file as it is, so
                // it is saved beside it, and the next start reads the journal from there.
                if view.unchanged() {
                    if let Some(m) = view.shadow().mark() {
                        let nonce = view.tiny().nonce();
                        if saved
                            .as_ref()
                            .is_none_or(|(n, s)| *n != nonce || s[..] != *m)
                            && save_mark(&at.dir, nonce, m).is_ok()
                        {
                            saved = Some((nonce, m.to_vec()));
                            marked = Some((nonce, true));
                        }
                    }
                }
                held.set(live.held_bytes() as u64);
                *lock(&self.shared.tiny) = Some(view.clone());
                self.shared.tiny_views.fetch_add(1, Ordering::Release);
                self.shared.bump();
                dirty = false;
            }
            let bytes = live.held_bytes() as u64;
            // A file with no mark (written before marks were kept, or from a walk that had no
            // journal to start from) while the layer has one: the next start would walk the
            // whole tree again, however little changed, so the file is written again now,
            // with the layer's mark. Saving the mark alone (above) waits for a layer with no
            // change, which a drive in use seldom has.
            let nonce = view.tiny().nonce();
            if marked.is_none_or(|m| m.0 != nonce) {
                let has = view.tiny().mark().is_some()
                    || saved.as_ref().is_some_and(|s| s.0 == nonce)
                    || saved_mark(&at.dir, nonce).is_some();
                marked = Some((nonce, has));
            }
            let unmarked = marked.is_some_and(|m| !m.1) && view.shadow().mark().is_some();
            let now = Instant::now();
            let asked = self.shared.tiny_rewrite_now.swap(false, Ordering::Relaxed);
            write_at = if view.unchanged() {
                None
            } else if bytes > DELTA_CAP || unmarked || (asked && now >= not_before) {
                Some(not_before)
            } else if bytes > DELTA_CAP / 4 {
                Some(not_before.max(last_change + IDLE))
            } else {
                None
            };
            if writing.is_none() && write_at.is_some_and(|t| now >= t) {
                // The new file is written whole beside the old one, with its scratch files.
                let size = std::fs::metadata(at.dir.join(at.file)).map_or(0, |m| m.len());
                if let Some(why) = self.no_space_for(size / 4 * REWRITE_TAKES, 0, &at.dir) {
                    failing = true;
                    self.tiny_unsaved(Some(why));
                    not_before = Instant::now() + retry(&live);
                    write_at = Some(not_before);
                    continue;
                }
                let floors = self.keep_floors(&[&at.dir]);
                let mut frozen = live.freeze();
                if let Some(id) = lock(&self.shared.tiny_id).clone() {
                    frozen.set_identity(id);
                }
                live.start_log();
                let file = other_file(at.file);
                let (dir, grant) = (at.dir.clone(), at.grant);
                let source = source_after(
                    frozen.view().tiny().source(),
                    frozen.view().shadow().version(),
                );
                let join = std::thread::Builder::new()
                    .name("dizzy-tiny-write".into())
                    .spawn({
                        let stop = stop.clone();
                        move || {
                            let _floors = floors;
                            frozen.write_until(source, &dir, file, grant, &stop)
                        }
                    })
                    .expect("the writing thread starts");
                writing = Some(Writing { join, file });
            }
        }
        // A write under way is stopped and waited for: the next install may write a file of
        // its own in the same folder.
        if let Some(w) = writing {
            stop.store(true, Ordering::Relaxed);
            let _ = w.join.join();
            remove_leftovers(&at.dir);
        }
        if whole && self.is_shut_down() {
            *lock(&self.shared.tiny_layer) = Some(live);
        }
    }

    /// Say why the changes are not being written into the tiny file, or that they are again.
    fn tiny_unsaved(&self, why: Option<String>) {
        let changed = {
            let mut now = lock(&self.shared.tiny_unsaved);
            let changed = *now != why;
            *now = why;
            changed
        };
        if changed {
            self.shared.bump();
        }
    }

    /// The tiny file's path, when the engine saves an index.
    #[doc(hidden)]
    pub fn tiny_path(&self) -> Option<PathBuf> {
        let now = lock(&self.shared.tiny_file).clone();
        now.or_else(|| self.shared.store_dir().map(|d| d.join(FILE)))
    }

    /// How many times the tiny file was written again from the changes. For tests.
    #[doc(hidden)]
    pub fn tiny_rewrites(&self) -> u64 {
        self.shared.tiny_rewrites.load(Ordering::Relaxed)
    }

    /// Write the tiny file again from the changes at the next chance, whatever they hold. For
    /// tests.
    #[doc(hidden)]
    pub fn tiny_rewrite_soon(&self) {
        self.shared.tiny_rewrite_now.store(true, Ordering::Relaxed);
        // A change of nothing, for the thread that follows changes to look.
        let route = lock(&self.shared.run).route.clone();
        if let Some(route) = route {
            let _ = ingest::Sink::send(&RouteSink(route), Box::new(|_| ()));
        }
    }
}

/// Where the live layer's file is, and how it is written again.
struct Place {
    dir: PathBuf,
    /// The file open now: `FILE` or `FILE_B`.
    file: &'static str,
    pager: Pager,
    grant: usize,
    /// The route the layer's changes come by: closed, the thread ends even while paused.
    route: Option<Arc<Route>>,
}

/// How long after a failed write to try again: soon while the layer is held paused, else
/// `RETRY`.
fn retry(live: &TinyLive) -> Duration {
    if live.held_bytes() as u64 > PAUSE_OVER {
        RETRY_PAUSED
    } else {
        RETRY
    }
}

/// A file being written from the file and the live layer.
struct Writing {
    join: std::thread::JoinHandle<std::io::Result<index_core::TinyWritten>>,
    file: &'static str,
}

/// A result row from an entry of the tiny file.
pub(crate) fn row(t: &Tiny, e: TinyEntry) -> Row {
    let comps: Vec<&[u8]> = e.path.iter().map(Vec::as_slice).collect();
    let path = path_of(&comps);
    Row::new(
        path,
        e.name(),
        e.is_dir,
        e.size,
        e.modified,
        t.attrs(),
        &e.extra,
    )
}

/// Where the watcher's changes go: the installed index's writer, then, once the tiny profile
/// takes over, the live layer over its file.
pub(crate) struct Route(Mutex<To>);

enum To {
    Writer(Feed),
    Live(SyncSender<Change>),
    Closed,
}

impl Route {
    pub(crate) fn new(feed: Feed) -> Arc<Route> {
        Arc::new(Route(Mutex::new(To::Writer(feed))))
    }

    /// A route to a live layer's queue from the start.
    pub(crate) fn live(tx: SyncSender<Change>) -> Arc<Route> {
        Arc::new(Route(Mutex::new(To::Live(tx))))
    }

    fn to_live(&self, tx: SyncSender<Change>) {
        *lock(&self.0) = To::Live(tx);
    }

    /// Send nothing more: the writer's feed or the live layer's queue is let go.
    pub(crate) fn close(&self) {
        *lock(&self.0) = To::Closed;
    }

    fn closed(&self) -> bool {
        matches!(*lock(&self.0), To::Closed)
    }
}

/// The watcher's end of a route.
pub(crate) struct RouteSink(pub(crate) Arc<Route>);

impl ingest::Sink for RouteSink {
    fn send(&self, item: Change) -> Result<(), SendError> {
        match &*lock(&self.0 .0) {
            To::Writer(feed) => ingest::Sink::send(feed, item),
            To::Live(tx) => tx.try_send(item).map_err(|e| match e {
                TrySendError::Full(_) => SendError::Full,
                TrySendError::Disconnected(_) => SendError::Closed,
            }),
            To::Closed => Err(SendError::Closed),
        }
    }
}

/// A tiny file with no change over it, as the baseline of a catch-up's walk.
pub(crate) struct FileBaseline(pub(crate) Arc<Tiny>);

impl ingest::Baseline for FileBaseline {
    fn folder(&self, components: &[&[u8]]) -> Option<u32> {
        self.0.folder_by_path(components)
    }

    fn comparer(&self) -> Box<dyn ingest::Compare + '_> {
        Box::new(FileComparer(self.0.comparer()))
    }
}

struct FileComparer<'a>(index_core::TinyComparer<'a>);

impl ingest::Compare for FileComparer<'_> {
    fn compare(
        &mut self,
        f: u32,
        listing: &[index_core::ListedChild<'_>],
        kept: Option<i64>,
    ) -> (bool, Vec<Option<u32>>) {
        self.0.compare(f, listing, kept)
    }
}

/// The catch-up walk's end of a route to the live layer, for one install.
pub(crate) struct LiveSink<'a> {
    pub(crate) route: Arc<Route>,
    pub(crate) shared: &'a Arc<crate::Shared>,
    pub(crate) id: u64,
}

impl ingest::Sink for LiveSink<'_> {
    fn send(&self, item: Change) -> Result<(), SendError> {
        if self.shared.stopped(self.id) {
            return Err(SendError::Closed);
        }
        ingest::Sink::send(&RouteSink(self.route.clone()), item)
    }
}

impl LiveSink<'_> {
    /// Wait until everything sent is applied and searches see it: a marker queued last runs
    /// on the live thread after all of it and reports the views published so far; the view
    /// with it is published right after. False if the live layer or the install stopped.
    pub(crate) fn settle(&self) -> bool {
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        let shared = self.shared.clone();
        let mut marker = Some(move |_: &mut dyn index_core::Target| {
            let _ = tx.send(shared.tiny_views.load(Ordering::Acquire));
        });
        let mut wait = Duration::from_micros(200);
        // The marker is sent once: a full queue hands it back only through a new closure.
        let cell = Arc::new(Mutex::new(marker.take()));
        loop {
            let c = cell.clone();
            let item: Change = Box::new(move |t: &mut dyn index_core::Target| {
                if let Some(m) = lock(&c).take() {
                    m(t)
                }
            });
            match ingest::Sink::send(self, item) {
                Ok(()) => break,
                Err(SendError::Closed) => return false,
                Err(SendError::Full) => {
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(Duration::from_millis(50));
                }
            }
        }
        let Ok(at) = rx.recv() else {
            return false;
        };
        let views = &self.shared.tiny_views;
        self.shared
            .published(self.id, || views.load(Ordering::Acquire) > at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mark saved beside the file is read back for that file only, and a write cut short
    /// leaves the one before.
    #[test]
    fn a_saved_mark_belongs_to_its_file() {
        let dir = testkit::TempDir::new();
        assert_eq!(saved_mark(&dir, 7), None);
        save_mark(&dir, 7, b"journal at 1").unwrap();
        assert_eq!(saved_mark(&dir, 7).as_deref(), Some(&b"journal at 1"[..]));
        assert_eq!(saved_mark(&dir, 8), None, "another file's mark");
        save_mark(&dir, 7, b"journal at 2").unwrap();
        assert_eq!(saved_mark(&dir, 7).as_deref(), Some(&b"journal at 2"[..]));
        // A write that did not finish is a leftover; the mark in place stays.
        std::fs::write(dir.join("tiny.mark.1-0.tmp"), b"torn").unwrap();
        remove_leftovers(&dir);
        assert!(!dir.join("tiny.mark.1-0.tmp").exists());
        assert_eq!(saved_mark(&dir, 7).as_deref(), Some(&b"journal at 2"[..]));
        retire_tiny(&dir);
        assert_eq!(saved_mark(&dir, 7), None, "retired with the file");
    }
}
