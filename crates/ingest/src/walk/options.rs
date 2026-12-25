//! The options of a walk.

use crate::flight::Flights;
use crate::pace::Pace;
use crate::settings::IndexSettings;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Arc;

/// How to walk.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WalkOptions {
    /// Worker threads. Listing is bound by the number of folders opened, and scaling flattens
    /// early on one disk.
    pub threads: usize,
    /// The most listings in flight on a network share. Listing a share waits on round trips,
    /// not on the CPU: the walk takes about (folders x round trips per folder x round-trip
    /// time) / listings in flight, so more in flight hide the latency, until the server or
    /// the link queues them. How many it takes is found while walking (`flight`): from
    /// `flight::START`, while listings take no longer than the least they have taken, more;
    /// once they queue, fewer. A thread is started for each listing in flight, as the limit
    /// grows, so a walk that settles low holds few threads. On a simulated share of
    /// 94k entries: at 5 ms round trips 2.55 s with a fixed 64, 1.66 s adapting; at
    /// 20 ms 8.77 s and 3.27 s; on a server that answers four requests at a time, the same
    /// 34 s with at most 16 in flight instead of 64, and 16 MB instead of 20.
    pub remote_threads: usize,
    /// Decide how many listings are in flight on each server, from their latency: shared by
    /// the walks, rescans and polls of one watcher, so that each starts from what the last
    /// found. `None`: the walk makes its own.
    pub flight: Option<Arc<Flights>>,
    /// Paths left out entirely, with everything beneath them: the app's own index folder, and
    /// whatever the user excludes.
    pub skip: Vec<PathBuf>,
    /// What the person chose to leave out. Its `skip_system` also lists pseudo file system
    /// mount points (`/proc`, `/sys`, ...) as entries without going into them (Linux).
    pub settings: IndexSettings,
    /// Counts entries as they are listed, for "indexing, 1.2M so far".
    pub progress: Option<Arc<AtomicU64>>,
    /// A walk that can take its time, because an index answers searches meanwhile: while the
    /// flag is set when the walk starts, its threads run at below-normal CPU and I/O priority,
    /// and a walk of roots that are all on hard drives uses one thread in Windows' background
    /// mode (see `polite`). `None`, for a first index: full speed.
    pub low_priority: Option<Arc<AtomicBool>>,
    /// The indexing speed the person chose (`Pace`), read before each batch of folders: it can
    /// lower or raise the walk's priority, and hold back how many folders are listed at once,
    /// while the walk runs. `None`: `Speed::Auto` throughout.
    pub pace: Option<Arc<Pace>>,
    /// Set, the walk stops at its next folder and returns what it found so far: an
    /// incomplete walk, never to be sent. For the watcher, whose `stop` must not wait on a
    /// long walk.
    pub cancel: Option<Arc<AtomicBool>>,
    /// The roots are the places marked Index in the settings, not folders the caller named:
    /// one that is gone is waited for, as one out of reach is, rather than failing the walk of
    /// the others (`path::roots`). A folder named on the command line that is not there is a
    /// mistake, and fails.
    pub roots_are_places: bool,
    /// Where the walk records the folders it could not list, and why (`Failures`): the
    /// engine's log, so that it can show them while and after it walks. `None`: a log of the
    /// walk's own.
    pub failures: Option<Arc<crate::failed::Failures>>,
    /// The waits before listing again a folder on a share whose listing failed in a way that
    /// may pass (`failed::transient`: the connection dropped or timed out), within the walk:
    /// one try after each, each taking its place in flight anew. The folder is set aside
    /// meanwhile and the walk goes on with the others. One that still fails is recorded, and
    /// the watcher walks it again later (as any folder cut short, on a share or not). Empty:
    /// no retry within the walk.
    pub list_retries: Vec<std::time::Duration>,
    /// How long the walk waits for a server that stopped answering altogether (`outage`: a NAS
    /// that restarts, a VPN that reconnects) before it gives up on its folders. They are set
    /// aside meanwhile, using up none of `list_retries`, and the walk goes on with its other
    /// roots. Shorter for a watcher's walks (`WATCHER_OUTAGE_WAIT`).
    pub outage_wait: std::time::Duration,
    /// Listings that were read from the drives' own tables: a folder that is in one is listed
    /// from there, and any other as usual. Each is used once, so these are for one walk.
    pub tables: crate::table::Tables,
}

impl Default for WalkOptions {
    fn default() -> WalkOptions {
        WalkOptions {
            threads: std::thread::available_parallelism()
                .map_or(4, |n| n.get())
                .clamp(2, 16),
            remote_threads: 256,
            flight: None,
            skip: Vec::new(),
            settings: IndexSettings::default(),
            progress: None,
            low_priority: None,
            pace: None,
            cancel: None,
            roots_are_places: false,
            failures: None,
            list_retries: vec![
                std::time::Duration::from_secs(1),
                std::time::Duration::from_secs(4),
            ],
            outage_wait: std::time::Duration::from_secs(300),
            tables: crate::table::Tables::default(),
        }
    }
}

/// `WalkOptions::outage_wait` once an index answers searches: no change in the
/// walked tree is applied meanwhile, and what the walk gives up on stays in the index as it was, to be
/// walked again later.
pub(crate) const WATCHER_OUTAGE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
