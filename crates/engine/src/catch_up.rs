//! Bringing an index up to date with the disk, and following changes from then on.

use crate::identity::{attributes_of, FAILED};
use crate::left_off::Left;
use crate::start::{walk_roots, Walking, IDLE_BEFORE_WALK, NO_WALK};
use crate::{tiny, CatchUpReport, Engine, Feed, Shared, Status};
use index_core::{Change, FullListing, Item, SendError, Writer};
use oskit::lock;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The feed of an index path's own install: refuses items once that path must stop, so that
/// a send in progress lets go of the writer promptly at shutdown.
pub(crate) struct Guarded<'a> {
    pub(crate) feed: Feed,
    pub(crate) shared: &'a Shared,
    pub(crate) id: u64,
}

impl Guarded<'_> {
    /// Send an item on the writer itself.
    fn send_item(&self, item: Item) -> Result<(), SendError> {
        if self.shared.stopped(self.id) {
            return Err(SendError::Closed);
        }
        self.feed.send(item)
    }
}

impl ingest::Sink for Guarded<'_> {
    fn send(&self, item: Change) -> Result<(), SendError> {
        self.send_item(Box::new(move |w: &mut Writer| item(w)))
    }
}

/// Have the running watcher `h` take over what of `settings` changes no walk.
pub(crate) fn follow_shares(h: &ingest::WatchHandle, settings: &ingest::IndexSettings) {
    h.set_share_rescan(settings.share_rescan());
    h.set_share_listings(settings.share_listings);
}

/// The writer of install `id`, for a catch-up's walk to ask which share folders did not change
/// (`ingest::Watcher::catch_up_skipping`). It holds no feed between items, so a walk in
/// progress never keeps the writer alive; once the install stops, every ask answers no.
struct Asking {
    shared: Arc<Shared>,
    id: u64,
}

impl ingest::Sink for Asking {
    fn send(&self, item: Change) -> Result<(), SendError> {
        let feed = {
            let r = lock(&self.shared.run);
            if self.shared.stopped(self.id) {
                return Err(SendError::Closed);
            }
            r.feed.clone()
        };
        match feed {
            Some(f) => f.send(Box::new(move |w: &mut Writer| item(w))),
            None => Err(SendError::Closed),
        }
    }
}

impl Engine {
    /// For a job that runs without the window (Android's JobScheduler, woken when MediaStore
    /// changes): open the saved index, catch up with the disk (from MediaStore or the change
    /// journal where the system keeps one, else by walking), save it with where that record
    /// stands now, and stop. Blocks until it is saved. Returns how the catch-up went; `None`
    /// when there was nothing saved to catch up (the first run walks whole and saves) or the
    /// engine was shut down meanwhile. `mark_wait` bounds the wait for the new mark to reach
    /// the writer (a second or two is plenty); without it the save keeps the old mark, and
    /// the next start reads the same changes again.
    pub fn catch_up_once(&self, mark_wait: Duration) -> Option<CatchUpReport> {
        self.shared.one_shot.store(true, Ordering::SeqCst);
        self.index_now();
        // The watcher sends the mark it took at its start before anything else.
        let began = Instant::now();
        while let Some(s) = self.watch_stats() {
            if s.marks.load(Ordering::Relaxed) > 0 || began.elapsed() >= mark_wait {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.shutdown();
        self.catch_up_report()
    }

    /// As `catch_up_once`, for a job in the background (Android's, with the app closed), where
    /// only the system's record of changes (MediaStore) is cheap enough: anything that would
    /// walk a root whole (a first index, a rebuild for changed settings or places, a save that
    /// does not open as it is, a root the record cannot answer for) stops instead, leaving
    /// the save as it was for the app's next start to catch up; a damaged save waits for it
    /// too (no audit, no rebuild). `Err` says why. One gap is left: in the moment between the
    /// watcher's attach and its first mark, an inotify overflow makes it walk the roots, as
    /// the app's watcher would (after the first mark, an overflow reads MediaStore instead).
    pub fn catch_up_without_walking(&self, mark_wait: Duration) -> Result<CatchUpReport, String> {
        self.shared.catch_up_only.store(true, Ordering::SeqCst);
        self.catch_up_once(mark_wait)
            .ok_or_else(|| match self.status() {
                Status::Failed(why) => why,
                other => format!("not caught up ({other:?})"),
            })
    }

    /// Bring the opened saved index of install `n` up to date with the watcher on: from the
    /// change journal since `mark` where it can tell (Windows), else by walking; send what was
    /// found as changes, wait until they are applied and published, then follow changes. The
    /// walk runs at low priority when the settings say so, since the index answers searches
    /// meanwhile. `at_start`: catching up after a restart, when roots on a hard drive that
    /// the journal cannot answer for may wait until the PC is idle
    /// (`Background::wait_for_idle`); the watcher walks them then. `listing`: the saved
    /// index's last full listing of the shares (`Snapshot::full_listing`), while recent the
    /// walk skips share folders that did not change since it listed them.
    pub(crate) fn catch_up(
        &self,
        n: u64,
        at_start: bool,
        mark: Option<Vec<u8>>,
        listing: Option<FullListing>,
    ) {
        self.catch_up_with(n, at_start, false, mark, listing)
    }

    /// As `catch_up`. With `keep`, the walk reads the attributes the index keeps, whatever the
    /// settings ask for: after a rebuild for theirs failed, the index then follows changes
    /// with its own, and the next settings change (`reindex`) tries the rebuild again.
    pub(crate) fn catch_up_with(
        &self,
        n: u64,
        at_start: bool,
        keep: bool,
        mark: Option<Vec<u8>>,
        listing: Option<FullListing>,
    ) {
        // Good for this catch-up only, which changes the live layer: taken whatever happens.
        let baseline = lock(&self.shared.tiny_baseline).take();
        // A walk is long: none for an index path that must stop already.
        if self.shared.stopped(n) {
            return;
        }
        let (mut opt, gen) = self.watch_options();
        let kept = lock(&self.shared.run).attrs;
        if keep {
            opt.walk.settings.attributes = attributes_of(kept);
        } else if opt.walk.settings.attributes.set() != kept
            || walk_roots(&opt.walk.settings, &self.shared.given) != self.shared.roots()
        {
            // Or the places marked Index changed: other folders name another save.
            // Settings set since the index was opened may keep other attributes: a walk sent
            // to this index could not add a column it lacks, and would reset one it keeps to
            // unknown.
            if self.refuse_walk(n, "the settings or places changed") {
                return;
            }
            let _ = self.rebuild(n, at_start, false);
            return;
        }
        let walking = Walking::of(&mut opt);
        opt.walk.low_priority = Some(self.shared.low_priority.clone());
        let mut w = match ingest::Watcher::new(&self.shared.roots(), &opt) {
            Ok(w) => w,
            Err(e) => {
                self.report(
                    Some(n),
                    Status::Failed(format!(
                        "the saved index is searchable but changes are not followed: {e}"
                    )),
                );
                return;
            }
        };
        if self.shared.catch_up_only.load(Ordering::SeqCst) {
            w.refuse_walks();
        }
        if let Some(t) = baseline {
            w.set_baseline(Some(Arc::new(tiny::FileBaseline(t))));
        }
        if at_start {
            w.walk_when_idle(self.shared.wait_for_idle.clone(), IDLE_BEFORE_WALK);
        }
        // A full listing of other settings is none for this watcher (`set_full_listing`).
        w.set_full_listing(listing);
        if !self.shared.one_shot.load(Ordering::SeqCst) {
            // What changed on the local drives does not wait for them.
            w.check_shares_later();
        }
        if let Some((left, ago)) = lock(&self.shared.left_off).take().map(Left::take) {
            w.set_left_off(left, ago);
        }
        let asking = Asking {
            shared: self.shared.clone(),
            id: n,
        };
        let began = Instant::now();
        *lock(&self.shared.walk_attrs) = None;
        let status = Status::CatchingUp;
        let walked = self.run_walk(&walking, Some(n), status, move || {
            let found = w.catch_up_skipping(mark.as_deref(), Some(&asking));
            (w, found)
        });
        let (w, found) = match walked {
            Some(Ok(done)) => done,
            Some(Err(_)) => {
                self.report(Some(n), Status::Failed("the walker panicked".into()));
                return;
            }
            None => return,
        };
        if !found.refused.is_empty() {
            let why: Vec<String> = found
                .refused
                .iter()
                .map(|(r, why)| format!("{} ({why:?})", r.display()))
                .collect();
            self.report(
                Some(n),
                Status::Failed(format!("{NO_WALK}: it would walk {}", why.join(", "))),
            );
            return;
        }
        // A root the journal answered for was not walked, so the walk report would miss it. It is
        // of what was walked: not of the shares, which are checked later, nor of what is skipped.
        let full = found.answered_roots.is_empty() && !found.walked_roots.is_empty();
        let mut report = CatchUpReport::from(&found);
        // Under the tiny profile the changes go to the live layer over its file.
        let live = {
            let r = lock(&self.shared.run);
            r.route.clone().filter(|_| r.feed.is_none())
        };
        let to_live = live.is_some();
        let sent = match live {
            Some(route) => self.send_live(n, w, found, route, gen),
            None => self.send_writer(n, w, found),
        };
        let Some(w) = sent else {
            if !self.shared.stopped(n) {
                self.report(Some(n), Status::Failed("the writer stopped".into()));
            }
            return;
        };
        report.took = began.elapsed();
        *lock(&self.shared.catch_up) = Some(report);
        if self.attach(n, w, gen, full) {
            self.report(
                Some(n),
                Status::Ready {
                    entries: 0,
                    unsaved: None,
                },
            );
            if !to_live {
                self.tiny_soon(n);
            }
        }
    }

    /// Send what a catch-up found to install `n`'s writer, and wait until searches see it.
    /// `None` when the writer or the install stopped first.
    fn send_writer(
        &self,
        n: u64,
        w: ingest::Watcher,
        found: ingest::CatchUp,
    ) -> Option<ingest::Watcher> {
        // The engine's feed, cloned only now: a walk in progress never keeps the writer alive.
        let sink = Guarded {
            feed: self.feed_for(n)?,
            shared: &self.shared,
            id: n,
        };
        let (w, sent) = w.send_catch_up(found, &sink);
        (sent.is_ok() && self.settle(sink)).then_some(w)
    }

    /// As `send_writer`, for the tiny profile: to the live layer, through `route`, for a walk
    /// with the settings of generation `gen`.
    fn send_live(
        &self,
        n: u64,
        w: ingest::Watcher,
        found: ingest::CatchUp,
        route: Arc<tiny::Route>,
        gen: u64,
    ) -> Option<ingest::Watcher> {
        let sink = tiny::LiveSink {
            route,
            shared: &self.shared,
            id: n,
        };
        let (w, sent) = w.send_catch_up(found, &sink);
        if sent.is_err() || !sink.settle() {
            return None;
        }
        // The catch-up read the file's records and names folder by folder to compare: pages
        // searches seldom want, which the cache would hold (73 MiB at 2M entries) until
        // searches pushed them out. Searches read what they need again.
        if let Some(p) = lock(&self.shared.pager).as_ref() {
            p.clear();
        }
        // The layer holds what the settings of `gen` walk: the next file says so.
        let attrs = lock(&self.shared.run).attrs;
        *lock(&self.shared.tiny_id) = Some(self.tiny_identity(attrs, gen));
        Some(w)
    }

    /// Wait until every item sent through `sink` has been applied and published. A marker
    /// queued last runs on the writer thread after all of them, and reports the version
    /// published then and whether changes are still unpublished. If there are, the writer
    /// publishes them next (publishing waits on no bound, as it may write a checkpoint), so
    /// wait for a later version; if not, everything is out already. False if the writer or this
    /// index path stopped first.
    pub(crate) fn settle(&self, sink: Guarded<'_>) -> bool {
        let Some(cell) = lock(&self.shared.index).as_ref().map(|i| i.cell.clone()) else {
            return false;
        };
        let (tx, rx) = std::sync::mpsc::channel::<(u64, bool)>();
        let marker = || -> Item {
            let (tx, cell) = (tx.clone(), cell.clone());
            Box::new(move |w: &mut Writer| {
                let _ = tx.send((cell.version(), w.has_unpublished()));
            })
        };
        let mut wait = Duration::from_micros(200);
        loop {
            match sink.send_item(marker()) {
                Ok(()) => break,
                Err(SendError::Closed) => return false,
                Err(SendError::Full) => {
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(Duration::from_millis(50));
                }
            }
        }
        let id = sink.id;
        drop(sink);
        drop(tx);
        let Ok((before, pending)) = rx.recv() else {
            return false;
        };
        !pending || self.shared.published(id, || cell.version() > before)
    }

    /// A clone of the engine's feed for install `n`, unless that index path must stop.
    pub(crate) fn feed_for(&self, n: u64) -> Option<Feed> {
        let r = lock(&self.shared.run);
        if self.shared.stopped(n) {
            return None;
        }
        r.feed.clone()
    }

    /// Attach `w` to install `n`'s writer, unless that index path must stop; then the
    /// watcher is dropped instead. Checked under the lock `shutdown` takes. `full`: `w` walked
    /// every root, so its report is the walk report.
    pub(crate) fn attach(&self, n: u64, w: ingest::Watcher, gen: u64, full: bool) -> bool {
        let mut r = lock(&self.shared.run);
        if self.shared.stopped(n) {
            return false;
        }
        // The installed writer, or under the tiny profile the live layer's route.
        let route = match r.feed.clone() {
            Some(feed) => {
                if let Some(old) = r.route.take() {
                    old.close();
                }
                let route = tiny::Route::new(feed);
                r.route = Some(route.clone());
                route
            }
            None => match r.route.clone() {
                Some(route) => route,
                None => return false,
            },
        };
        if full {
            *lock(&self.shared.walk_report) = Some(w.report());
        }
        let h = w.attach(tiny::RouteSink(route));
        // The interval may have been set while the walk ran, which walks nothing again.
        // So may whether listings are shared.
        follow_shares(&h, &lock(&self.shared.settings).now);
        r.watch = Some(h);
        r.watch_gen = gen;
        drop(r);
        self.note(Engine::save_failures);
        // `follows_settings` may have changed: a client waiting on it is told.
        self.shared.bump();
        // The settings changed during the walk: walk again with the new ones. Or the save
        // failed its audit meanwhile: build it again.
        if lock(&self.shared.settings).gen != gen || lock(&self.shared.damaged).is_some() {
            self.reindex_soon(n);
        }
        true
    }

    /// Keep the log of folders that could not be read beside the saved index: a start that
    /// catches up from the change journal walks nothing, and would not find them again. It is
    /// a note on the index, not part of it: one that cannot be written is only missed. An
    /// index that is only in memory leaves the one there, which is of the index saved there,
    /// maybe another program's.
    pub(crate) fn save_failures(&self) {
        let Some(dir) = self.shared.store_dir() else {
            return;
        };
        if lock(&self.shared.run).unsaved.is_some() {
            return;
        }
        let log = lock(&self.shared.failures).encode();
        let file = dir.join(FAILED);
        let _ = match log {
            Some(b) => oskit::file::replace_unsynced(&file, &b),
            None => std::fs::remove_file(&file),
        };
    }
}
