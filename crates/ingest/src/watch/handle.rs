//! What a program holds of a running watcher: how to ask it things, and to stop it.

use super::checks::{LeftOff, StartCheck};
use super::room::WatchRoom;
use super::shares::rescan_millis;
use super::watches::{max_user_watches, Watches};
use super::{Outbox, WatchStats};
use crate::settings::IndexSettings;
use notify::{Event, EventKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A running watcher. Dropping it stops it.
pub struct WatchHandle {
    pub(super) stop: Arc<AtomicBool>,
    pub(super) stats: Arc<WatchStats>,
    pub(super) rescan_every: Arc<AtomicU64>,
    pub(super) share_listings: Arc<AtomicBool>,
    pub(super) used: Arc<Mutex<Vec<PathBuf>>>,
    pub(super) gone: Arc<Mutex<Vec<PathBuf>>>,
    pub(super) places: Arc<Mutex<Option<PlacesRequest>>>,
    /// Wakes the watcher thread (`wake_event`).
    pub(super) wake: Outbox,
    /// The settings the watcher walks with, as last asked for.
    pub(super) settings: Mutex<IndexSettings>,
    /// Each share's rescan clock and the roots offline, as of the watcher's last look.
    pub(super) shown: Arc<Mutex<Vec<ShareNow>>>,
    /// The change journals and how fast they fill, as of the watcher's last sample.
    pub(super) journals: Arc<Mutex<Vec<crate::JournalNow>>>,
    pub(super) watches: Arc<Mutex<Watches>>,
    /// How the watcher left the shares, once it stopped (`stop`).
    pub(super) left: Arc<Mutex<Option<LeftOff>>>,
    pub(super) thread: Option<JoinHandle<()>>,
}

/// A share the watcher keeps current, or a root it lost, as `WatchHandle::shares_now` tells.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShareNow {
    /// The folder a rescan walks (a root on a share, or a network mount below a root), or a
    /// root of any kind that is offline.
    pub path: PathBuf,
    /// Not reachable now: its entries are kept as last listed until it is back.
    pub offline: bool,
    /// When it was last walked whole (or the watcher started), and when last seen in use.
    pub rescanned: Option<Instant>,
    /// How long before `rescanned` that was: it was walked in an earlier run, and not since.
    pub behind: Duration,
    pub used: Option<Instant>,
    /// When its last full listing began (Unix seconds), once that is over.
    pub full: Option<i64>,
    /// How often it is walked again while in use (`WatchOptions::share_rescan`); `None` when
    /// shares are not rescanned.
    pub every: Option<Duration>,
    /// How it was brought up to date after the start; `None` for one first walked in this run.
    pub start: Option<StartCheck>,
    /// Why its listing could not be written for the other computers (`WatchOptions::sharing`).
    pub not_shared: Option<String>,
}

/// The watches of a watcher, apart from its handle: whoever keeps that behind a lock lets go of
/// it before it asks, as the answer waits for the walks and may go through every folder that is
/// polled.
#[derive(Clone)]
pub struct Watching(Arc<Mutex<Watches>>);

impl Watching {
    /// How far the user's limit on watched folders goes, on a computer with `memory` bytes, by
    /// the limit as it is now: where it was raised, polled folders get watches from the watcher's
    /// next look on. `None` where folders are not watched one at a time, or with a number of
    /// watches of its own (`WatchOptions::max_watches`).
    pub fn room(&self, memory: u64) -> Option<WatchRoom> {
        let limit = max_user_watches();
        let mut w = self.0.lock().unwrap();
        w.set_limit(limit);
        w.room(memory)
    }
}

/// A change of places for the watcher thread to make (`WatchHandle::change_places`).
pub(super) struct PlacesRequest {
    pub(super) roots: Vec<PathBuf>,
    pub(super) settings: IndexSettings,
    pub(super) admin: Option<u64>,
    /// Counts the entries it lists (`WalkOptions::progress`).
    pub(super) listed: Arc<AtomicU64>,
    pub(super) done: Sender<Result<PlacesChanged, String>>,
}

/// What a change of places did (`WatchHandle::change_places`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlacesChanged {
    /// Folders whose entries were removed, with everything below them.
    pub removed: Vec<PathBuf>,
    /// Folders walked whole (or, inside a left-out place, along the way to what it
    /// re-includes): the roots added and the places that changed.
    pub walked: Vec<PathBuf>,
    /// Folders listed again, for a file in them that is a place whose mark changed.
    pub listed: Vec<PathBuf>,
}

impl WatchHandle {
    pub fn stats(&self) -> &Arc<WatchStats> {
        &self.stats
    }

    /// The shares kept current by rescans and the roots offline, as of the watcher's last look
    /// (when one is used, and as a rescan is due, begins and ends). Sorted by path.
    pub fn shares_now(&self) -> Vec<ShareNow> {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The roots' change journals (Windows, NTFS), how much each holds and how fast it fills,
    /// as of the watcher's last journal position (every few seconds while changes come, else once
    /// a minute). Empty where there are none.
    pub fn journals_now(&self) -> Vec<crate::JournalNow> {
        self.journals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// What tells how far the user's limit on watched folders goes.
    pub fn watching(&self) -> Watching {
        Watching(self.watches.clone())
    }

    /// Change how often shares are walked again (`WatchOptions::share_rescan`). The next
    /// rescan is then due that long after the last one, or after the watcher started: at
    /// once, if that time has passed.
    pub fn set_share_rescan(&self, every: Option<Duration>) {
        self.rescan_every.store(rescan_millis(every), Relaxed);
        self.wake();
    }

    /// Share what is found on the shares with other computers, or not (`WatchOptions::sharing`).
    /// Turned off, what this one wrote there goes.
    pub fn set_share_listings(&self, on: bool) {
        self.share_listings.store(on, Relaxed);
        self.wake();
    }

    /// The user just used `p` (opened it, or showed it in its folder): if it is on a share,
    /// the share's disks are awake, and a rescan that is due runs now rather than wake them
    /// later. Costs a push; paths on no share are dropped by the watcher.
    pub fn share_used(&self, p: &Path) {
        let mut u = self.used.lock().unwrap();
        // Only whether a share was used lately matters, not every use.
        if u.len() < USED_INBOX && !u.iter().any(|q| q == p) {
            u.push(p.to_path_buf());
        }
        drop(u);
        // With no share indexed there is nothing to do about it.
        let shares = !self
            .shown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if shares {
            self.wake();
        }
    }

    /// This program just deleted, or moved away, what was at each of `paths`: the watcher takes
    /// the entries out of the index now. Its event for them would do so by listing their folder
    /// again, which can wait seconds where the folder is large or changes often
    /// (`WatchOptions`, `Paces`), and on a share until it is looked at next. What is still there
    /// stays.
    pub fn gone(&self, paths: &[PathBuf]) {
        self.gone.lock().unwrap().extend_from_slice(paths);
        self.wake();
    }

    /// Change the places (`IndexSettings::places`) the watcher follows, and the index with
    /// them, while it runs: `roots` are the folders to walk now (`places::walk_roots`) and
    /// `settings` the settings to walk with, which must differ from the ones in use only in
    /// their places (`IndexSettings::same_walk_but_places`); `None` when they do not, and
    /// nothing changes. The watcher removes the entries of what is no longer indexed, without
    /// reading the disk, and walks only what is newly indexed: a root added, or a place
    /// inside a root whose mark changed. The index then holds what a fresh walk of the new
    /// places would. The answer comes once the writer has applied every change, or `Err`
    /// when the roots could not be read and nothing changed; the channel closes without one
    /// when the watcher stops first. `admin`: as `WatchOptions::admin`, for whole drives that
    /// are newly indexed. `listed` counts the entries it lists, for how far it is.
    pub fn change_places(
        &self,
        roots: &[PathBuf],
        settings: &IndexSettings,
        admin: Option<u64>,
        listed: Arc<AtomicU64>,
    ) -> Option<Receiver<Result<PlacesChanged, String>>> {
        let mut now = self.settings.lock().unwrap();
        if !now.same_walk_but_places(settings) {
            return None;
        }
        let (done, rx) = channel();
        *self.places.lock().unwrap() = Some(PlacesRequest {
            roots: roots.to_vec(),
            settings: settings.clone(),
            admin,
            listed,
            done,
        });
        *now = settings.clone();
        self.wake();
        Some(rx)
    }

    /// Wake the watcher thread to look at what was asked of it now.
    fn wake(&self) {
        self.wake.send(wake_event());
    }

    /// Stop and wait for the watcher thread, which drops its end of the feed. Returns how it left
    /// the shares, for the next start on the index with all it sent (`Watcher::set_left_off`).
    pub fn stop(mut self) -> Option<LeftOff> {
        self.halt();
        self.left.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    fn halt(&mut self) {
        self.stop.store(true, Relaxed);
        self.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.halt();
    }
}

/// The event that wakes the watcher thread: no change of its own.
pub(super) fn wake_event() -> notify::Result<Event> {
    Ok(Event::new(EventKind::Other).set_info(WAKE))
}

const WAKE: &str = "dizzy-wake";

pub(super) fn is_wake(ev: &notify::Result<Event>) -> bool {
    matches!(ev, Ok(e) if e.kind == EventKind::Other && e.info() == Some(WAKE))
}

/// The most uses `WatchHandle::share_used` holds between two looks.
const USED_INBOX: usize = 64;
