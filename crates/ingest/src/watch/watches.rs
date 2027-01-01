//! The watches themselves: which folders notify, and which are polled for want of a watch.

use super::WatchStats;
use crate::walk::ToWatch;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use notify::RecommendedWatcher;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use notify::Watcher as _;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What holds the system's watches. On Linux and Android, one inotify instance whose watches
/// the walk's threads add side by side, a system call each (`crate::inotify`). Elsewhere, one
/// notify watcher, watching each root whole; its lock comes after `Watches`'.
#[cfg(any(target_os = "linux", target_os = "android"))]
type Backend = crate::inotify::Inotify;

#[cfg(not(any(target_os = "linux", target_os = "android")))]
type Backend = Mutex<RecommendedWatcher>;

/// The watches, which folders have a watch of their own, and which are polled (Linux).
pub(super) struct Watches {
    pub(super) backend: Arc<Backend>,
    /// Folders without a watch, with their modified time when last looked at.
    pub(super) polled: BTreeMap<PathBuf, Option<SystemTime>>,
    pub(super) budget: usize,
    /// The user's limit on watches that the budget is a share of, as last read, and that share;
    /// `None` with a budget of its own (`WatchOptions::max_watches`).
    pub(super) limit: Option<(usize, f64)>,
    /// The last polled folder that a free watch was offered to; `None` once all had the offer.
    pub(super) offered: Option<PathBuf>,
    /// Folders on a network mount are polled, never watched: inotify reports only changes
    /// made by this machine, so a watch there would stay silent while others change the
    /// share.
    pub(super) net: Arc<crate::net::NetMounts>,
    /// Watches being added outside the lock, counted against the budget.
    pub(super) pending: usize,
}

/// Whether this platform watches one folder at a time.
pub(super) const PER_FOLDER: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// Watch folders (Linux) while the budget lasts; poll the rest. Called by the walkers before
/// the folders are listed, so a polled folder's time is read before its listing.
///
/// Registering a watch is a system call and a path lookup. With notify it was also a round trip
/// to notify's own thread, about 13 us a folder, and holding the `Watches` lock for it made
/// every walker wait for every other: at 1M entries the lock was held 1.7 s of a 2.0 s walk
/// against 0.73 s for the walk alone. So the lock is taken only to decide and to record, and
/// the registering, and the reading of polled folders' times, happen outside it, where one
/// walker lists while another registers.
pub(super) fn add_watches(watches: &Mutex<Watches>, batch: &[ToWatch<'_>], stats: &WatchStats) {
    // Decide, and reserve room in the budget for what is wanted.
    let (want, over, was_polled, backend) = {
        let mut w = watches.lock().unwrap();
        // Folders on a network mount are polled, never watched.
        let mut remote: Vec<&Path> = Vec::new();
        let mut want: Vec<&Path> = batch
            .iter()
            .map(|(p, _)| *p)
            .filter(|p| !w.is_watched(p))
            .filter(|p| {
                let r = w.net.is_remote(p);
                if r {
                    remote.push(p);
                }
                !r
            })
            .collect();
        let room = w.free();
        let mut over = if want.len() > room {
            want.split_off(room)
        } else {
            Vec::new()
        };
        over.extend(remote);
        // A folder already polled keeps the time it was last listed at (`poll_at`), so its
        // time need not be read again.
        over.retain(|p| !w.polled.contains_key(*p));
        let was_polled: HashSet<&Path> = want
            .iter()
            .copied()
            .filter(|p| w.polled.contains_key(*p))
            .collect();
        w.pending += want.len();
        (want, over, was_polled, Arc::clone(&w.backend))
    };
    let Each {
        added,
        failed,
        full,
    } = watch_each(&backend, &want);
    let failed: HashSet<&Path> = failed.into_iter().collect();
    // Times of the folders to poll, read before they are listed: by the computer that did so
    // where it was another. Its listing may be older than the last one here, so the time goes with
    // it even for a folder that was polled already.
    let told = batch.iter().filter_map(|&(p, secs)| Some((p, secs?)));
    let told: HashMap<&Path, i64> = told.collect();
    let earlier = |p: &Path| {
        let secs = u64::try_from(*told.get(p)?).ok()?;
        UNIX_EPOCH.checked_add(Duration::from_secs(secs))
    };
    let times: Vec<(&Path, Option<SystemTime>)> = want
        .iter()
        .copied()
        .filter(|p| failed.contains(*p) && !was_polled.contains(*p))
        .chain(over.iter().copied())
        .map(|p| (p, earlier(p).or_else(|| modified(p))))
        .collect();
    let mut w = watches.lock().unwrap();
    w.pending -= want.len();
    // Only the `Run` thread forgets folders. One it forgets while a long walk runs beside it
    // may be recorded here after that: it forgets it again when the walk ends (`Aside`).
    for (p, new) in added {
        w.polled.remove(p);
        if new {
            stats.watches.fetch_add(1, Relaxed);
        }
    }
    if full {
        // The system limit is lower than our share of it: stop asking.
        w.budget = w.watched();
    }
    for (p, t) in times {
        w.poll_at(p, t);
    }
    for &p in told.keys() {
        if let (Some(at), Some(t)) = (w.polled.get_mut(p), earlier(p)) {
            *at = Some(t);
        }
    }
    stats.unwatched.store(w.polled.len() as u64, Relaxed);
}

/// What `watch_each` did.
struct Each<'a> {
    /// The folders watched, each with whether it was not watched already.
    added: Vec<(&'a Path, bool)>,
    /// The folders that could not be watched.
    failed: Vec<&'a Path>,
    /// The system's limit was reached, which failed the rest.
    full: bool,
}

/// Watch each folder of `want` on its own.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn watch_each<'a>(backend: &Backend, want: &[&'a Path]) -> Each<'a> {
    let mut e = Each {
        added: Vec::with_capacity(want.len()),
        failed: Vec::new(),
        full: false,
    };
    for (i, &p) in want.iter().enumerate() {
        match backend.add(p) {
            Ok((_, new)) => e.added.push((p, new)),
            Err(crate::inotify::AddError::Other) => e.failed.push(p),
            Err(crate::inotify::AddError::Full) => {
                e.failed.extend_from_slice(&want[i..]);
                e.full = true;
                break;
            }
        }
    }
    e
}

/// Folders are not watched one at a time here: nothing is ever wanted.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn watch_each<'a>(_backend: &Backend, want: &[&'a Path]) -> Each<'a> {
    Each {
        added: Vec::new(),
        failed: want.to_vec(),
        full: false,
    }
}

/// The watched folders that are gone (`Inotify::recheck`).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn recheck(backend: &Backend) -> Vec<PathBuf> {
    backend.recheck()
}

/// No folder is watched on its own here.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn recheck(_backend: &Backend) -> Vec<PathBuf> {
    Vec::new()
}

/// Watch root `r` whole (where folders are not watched one at a time): whether it is.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn watch_root(backend: &Backend, r: &Path) -> bool {
    backend
        .lock()
        .unwrap()
        .watch(r, notify::RecursiveMode::Recursive)
        .is_ok()
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn watch_root(_backend: &Backend, _r: &Path) -> bool {
    true
}

/// Stop watching root `r` whole (where folders are not watched one at a time).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn unwatch_root(backend: &Backend, r: &Path) {
    let _ = backend.lock().unwrap().unwatch(r);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn unwatch_root(_backend: &Backend, _r: &Path) {}

impl Watches {
    /// Poll a folder whose modified time was just read as `t`. One already polled keeps the
    /// time it was last listed at, so a change since then is still seen.
    fn poll_at(&mut self, p: &Path, t: Option<SystemTime>) {
        if !self.is_watched(p) {
            self.polled.entry(p.to_path_buf()).or_insert(t);
        }
    }

    /// Poll no folder in `tree` but those to `keep`.
    pub(super) fn keep_polled(
        &mut self,
        tree: &Path,
        keep: &dyn Fn(&Path) -> bool,
        stats: &WatchStats,
    ) {
        let under = self.polled.range(tree.to_path_buf()..).map(|(p, _)| p);
        let under = under.take_while(|p| p.starts_with(tree));
        let over: Vec<PathBuf> = under.filter(|p| !keep(p)).cloned().collect();
        for p in &over {
            self.polled.remove(p);
        }
        stats.unwatched.store(self.polled.len() as u64, Relaxed);
    }

    /// Drop the watches at and beneath `p`, which moved away or was removed.
    pub(super) fn forget(&mut self, p: &Path, stats: &WatchStats) {
        let polled: Vec<PathBuf> = self
            .polled
            .range(p.to_path_buf()..)
            .take_while(|(q, _)| q.starts_with(p))
            .map(|(q, _)| q.clone())
            .collect();
        for q in &polled {
            self.polled.remove(q);
        }
        stats.unwatched.store(self.polled.len() as u64, Relaxed);
        // A watch the kernel already dropped (the folder was removed, and its own event has
        // not reached us yet) is no error, and does not stop the rest.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let gone = self.backend.forget(p);
            stats.watches.fetch_sub(gone as u64, Relaxed);
        }
    }

    /// Whether folder `p` has a watch of its own (Linux).
    pub(super) fn is_watched(&self, p: &Path) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        return self.backend.is_watched(p);
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = p;
            false
        }
    }

    /// How many folders have a watch of their own (Linux).
    pub(super) fn watched(&self) -> usize {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        return self.backend.watched();
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        0
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn to_io(e: notify::Error) -> std::io::Error {
    match e.kind {
        notify::ErrorKind::Io(e) => e,
        k => std::io::Error::other(format!("{k:?}")),
    }
}

/// Whether a folder whose modified time was `was` has the same now. One in whole seconds may be
/// another computer's, which kept no more of it (`ToWatch`).
pub(super) fn same_time(was: Option<SystemTime>, now: Option<SystemTime>) -> bool {
    let since = |t: Option<SystemTime>| t?.duration_since(UNIX_EPOCH).ok();
    let (Some(a), Some(b)) = (since(was), since(now)) else {
        return was == now;
    };
    a == b || (a.subsec_nanos() == 0 && a.as_secs() == b.as_secs())
}

/// A folder's modified time, without following links.
pub(super) fn modified(p: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok()
}

pub(super) fn max_user_watches() -> usize {
    std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(8192)
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::watch::{WatchOptions, Watcher};
    use std::time::{Duration, Instant};

    /// A watch the watcher already dropped (a folder removed whose own event is still on its
    /// way) must not stop the unwatching of the folders after it in the same batch: those
    /// watches would stay in the kernel, uncounted, on folders that moved elsewhere.
    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn forgetting_unwatches_every_folder_even_when_one_is_already_gone() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let x = root.join("a/x");
        let (xb, xz) = (x.join("b"), x.join("z"));
        std::fs::create_dir_all(&xb).unwrap();
        std::fs::create_dir_all(&xz).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let stats = watcher.stats.clone();
        let ws = &watcher.watches;
        add_watches(ws, &[(&root.join("a"), None)], &stats);
        add_watches(ws, &[(&x, None), (&xb, None), (&xz, None)], &stats);
        // b goes, and the watcher drops b's watch on its own when it reads the kernel's
        // IN_IGNORED; then x moves away with z in it, and is forgotten before b's event is
        // noted.
        std::fs::remove_dir(&xb).unwrap();
        let held = |p: &Path| {
            let w = ws.lock().unwrap();
            let paths = w.backend.watched_paths();
            paths.iter().any(|q| q == p)
        };
        let began = Instant::now();
        while held(&xb) && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !held(&xb),
            "the watcher did not drop the removed folder's watch"
        );
        std::fs::rename(&x, root.join("moved")).unwrap();
        ws.lock().unwrap().forget(&x, &stats);
        assert!(!held(&x) && !held(&xz), "a watch was left behind");
        assert!(!ws.lock().unwrap().is_watched(xz.as_path()));
    }
}
