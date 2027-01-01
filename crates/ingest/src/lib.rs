//! Ingest: walks folders into a base, and keeps a running writer current as they change.
//!
//! ```text
//! let watcher = ingest::Watcher::new(&roots, &WatchOptions::default())?; // events queue from here
//! let walked = watcher.walk();               // watches each folder before listing it
//! let first = walked.snapshot(&BuildOptions::default())?; // a base, with share listing times
//! // the engine: Writer, index_core::spawn -> Feed
//! let handle = watcher.attach(feed);         // drop it to stop
//! ```
//!
//! Searchable while it indexes: `watcher.walk_staged(&build_opt, &mut |stage| show(stage))`
//! feeds a first index and hands over a snapshot at each stage; it returns the last one, to
//! start the writer from, then `attach` as above.
//!
//! Starting from a saved index instead: spawn the writer thread on the saved snapshot, then
//! `ingest::send(&Arc::new(watcher.walk()), &feed)` and `watcher.attach(feed)`.
//!
//! Paths become names under the base's root: `/home/u` is `home`, `u`; `C:\Users` is `C:`,
//! `Users`. Every root is one chain of folders under that root, so one base holds them all.

pub mod admin;
mod apply;
mod changes;
#[cfg(target_os = "linux")]
mod dirfd;
mod drives;
mod failed;
#[cfg(windows)]
mod find;
mod flight;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod inotify;
mod journal;
mod list;
mod measure;
mod media;
mod net;
mod outage;
mod pace;
mod path;
mod places;
mod polite;
mod reach;
mod settings;
mod shared;
#[cfg(windows)]
mod smb;
mod space;
mod table;
mod tuning;
mod walk;
mod watch;

pub use apply::{Closed, Sink};
pub use drives::{drives, drives_after, Drive};
pub use failed::{FailedFolders, FailureKind, Failures, FolderFailure};
pub use flight::{Control, Flight, FlightNow, Flights, Ticket, START};
pub use journal::{JournalNow, WhyWalked, FILL_SPAN};
pub use measure::{
    measure, Indexed, Measure, MeasureOptions, MeasuredFile, MeasuredFolder, Sums, KINDS,
};
pub use media::{set_media_store, MediaError, MediaRow, MediaStore};
pub use net::{may_fetch, root_away, unanswered, Shares};
pub use pace::{Limit, Pace, Speed, WalkNow, BUSY_LISTINGS};
pub use path::{real_roots, seconds};
pub use places::{mounted_shares_under, shares, upgraded, walk_roots, Share};
pub use polite::{in_memory_fs, lower_this_thread, on_spinning_disk};
pub use reach::{journal_reach, JournalReach};
pub use settings::{
    Attributes, Background, IndexSettings, Place, WalkReport, DEFAULT_SKIP_NAMES, SHARE_COPY_NAMES,
    SYSTEM_NAMES,
};
pub use shared::Sharing;
#[cfg(windows)]
pub use smb::OWN_SMB;
pub use space::{free_space, on_network, remote, same_drive};
pub use table::Tables;
#[doc(hidden)]
pub use tuning::tune_from_env;
pub use walk::{
    walk, walk_staged, Baseline, Compare, End, Ending, First, FirstOptions, SaveFirst, TinyOut,
    WalkOptions, Walked, BUILD_BYTES_PER_ENTRY,
};
pub use watch::{
    remove_entries, CatchUp, CheckHow, CheckNow, EverythingWhy, LeftOff, PlacesChanged, Searched,
    ShareNow, StartCheck, WatchHandle, WatchOptions, WatchRoom, WatchStats, Watcher, Watching,
    SHORT_BREAK,
};

use index_core::{Base, BuildError, BuildOptions};
use std::path::PathBuf;
use std::sync::Arc;

/// Why ingest could not produce a base.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Build(BuildError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "walking failed: {e}"),
            Error::Build(e) => write!(f, "building the base failed: {e:?}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

impl From<BuildError> for Error {
    fn from(e: BuildError) -> Error {
        Error::Build(e)
    }
}

/// The names the index stores for `path`, from its root down: `/home/u` is `home`, `u`, and
/// `c:\users` is `C:`, `Users` when that folder exists. The part of `path` that exists is
/// resolved as roots are (links, the case Windows stores, no `\\?\`), so a path typed by a
/// person finds what the walker stored. `path` must be absolute.
pub fn index_components(path: &std::path::Path) -> Vec<Vec<u8>> {
    path::components(&path::normalise_lenient(path))
}

/// A path's components as the index stores them, read from the path alone: no link is
/// resolved and the disk is not asked. For a path that is already in the index's form, as the
/// paths the engine gives out are.
pub fn plain_components(path: &std::path::Path) -> Vec<Vec<u8>> {
    path::components(path)
}

/// Walk the roots and build a base from what was found, without watching.
pub fn build(roots: &[PathBuf], walk_opt: &WalkOptions, opt: &BuildOptions) -> Result<Base, Error> {
    Ok(walk(roots, walk_opt)?.build(opt)?)
}

/// Bring a running writer up to date with a walk: one item per folder, parent-first, each
/// making that folder hold exactly what was listed. For starting from a saved index.
pub fn send(walked: &Arc<Walked>, sink: &dyn Sink) -> Result<(), Closed> {
    apply::send_walk(sink, walked)
}

/// Walk the roots and `send` the result, without watching.
pub fn reconcile(
    roots: &[PathBuf],
    opt: &WalkOptions,
    sink: &dyn Sink,
) -> Result<Arc<Walked>, Error> {
    let walked = Arc::new(walk(roots, opt)?);
    send(&walked, sink)
        .map_err(|e| Error::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, e)))?;
    Ok(walked)
}
