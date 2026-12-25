//! Room on the drive the index is kept on: what a build needs of it, what is left for other
//! programs, and how a first index ends when nothing says beforehand how large the tree is
//! (`FirstEnding`).
//!
//! A small drive next to a large NAS is where this matters: the index of 200M entries takes
//! tens of gigabytes, and its build about twice that.

use crate::{Engine, Profile, WeakEngine};
use index_core::{FirstTotals, FolderLock, FreeSpace, KeepFree};
use ingest::End;
use oskit::lock;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The most a build leaves free for other programs; with less than four times this free to
/// begin with, a quarter of what is free.
const RESERVE: u64 = 1 << 30;

/// Bytes to leave free on a drive with `free` bytes free now.
pub(crate) fn reserve(free: u64) -> u64 {
    RESERVE.min(free / 4)
}

/// What an index takes on its drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Need {
    /// The most the saved index and its scratch files take while it is built, beyond the
    /// spill file.
    pub(crate) save: u64,
    /// The saved index once done.
    pub(crate) store: u64,
    /// The most the tiny file and its scratch files take while it is written.
    pub(crate) tiny: u64,
}

impl Need {
    /// For `entries` entries whose distinct names take `names` bytes: so much an entry and so
    /// much a byte of name, fitted to two trees far apart in both (`nas_store`, 0.9 distinct
    /// names an entry; `root.src`, 0.3; the test below holds what was measured).
    pub(crate) fn of(entries: u64, names: u64) -> Need {
        let f = |entry: f64, name: f64| (entries as f64 * entry + names as f64 * name) as u64;
        Need {
            save: f(SAVE.0, SAVE.1),
            store: f(STORE.0, STORE.1),
            tiny: f(TINY.0, TINY.1),
        }
    }

    /// For the first index `t`. What it still holds in memory is spilled before the tiny file
    /// is written, and before a save too once it spills at all; the spill file stays until the
    /// end.
    fn of_first(t: &FirstTotals) -> Need {
        let mut n = Need::of(t.entries, t.name_bytes);
        let rest = (t.entries * SPILLED).saturating_sub(t.spilled);
        n.tiny += rest;
        if t.spilled > 0 || t.held > index_core::SPILL_OVER as u64 / 2 {
            n.save += rest;
        }
        n
    }
}

const SAVE: (f64, f64) = (5.0, 4.1);
const STORE: (f64, f64) = (12.0, 2.7);
const TINY: (f64, f64) = (42.0, 13.0);
/// Bytes an entry takes in a first index's spill file (907 MB at 20M NAS-like entries).
const SPILLED: u64 = 46;

/// Bytes in the words the window uses.
pub(crate) fn words(b: u64) -> String {
    let mb = b as f64 / f64::from(1 << 20);
    if mb < 1000.0 {
        format!("{:.0} MB", mb.max(1.0))
    } else {
        format!("{:.1} GB", mb / 1024.0)
    }
}

/// Why an index of about `need` bytes does not go into `dir`.
pub(crate) fn too_little(need: u64, free: u64, dir: &Path) -> String {
    format!(
        "not enough free space to save the index: about {} is needed and {} is free on the \
         drive of {}",
        words(need.saturating_add(reserve(free))),
        words(free),
        dir.display()
    )
}

/// A floor kept on the drives a build writes to, while held.
pub(crate) struct Floors(#[allow(dead_code)] Vec<KeepFree>);

impl Engine {
    /// Reads free space, or what `pretend_free_space` set.
    fn free_reader(&self) -> FreeSpace {
        match &lock(&self.shared.pretend).free_space {
            Some(f) => f.clone(),
            None => std::sync::Arc::new(ingest::free_space),
        }
    }

    /// Bytes free on the drive of `dir`; `None` when it cannot tell.
    pub(crate) fn free_space(&self, dir: &Path) -> Option<u64> {
        (self.free_reader())(dir)
    }

    /// Take the free space on drives as `free` says, or read it again with `None`. For tests.
    #[doc(hidden)]
    pub fn pretend_free_space(&self, free: Option<FreeSpace>) {
        lock(&self.shared.pretend).free_space = free;
    }

    /// Leave a reserve on the drives of `dirs` while the floors are held.
    pub(crate) fn keep_floors(&self, dirs: &[&Path]) -> Floors {
        let free = self.free_reader();
        let kept = dirs.iter().filter_map(|d| {
            let now = free(d)?;
            Some(KeepFree::on(d, reserve(now), free.clone()))
        });
        Floors(kept.collect())
    }

    /// Why `need` more bytes do not fit on the drive of `dir`, with its reserve; `None` when
    /// they do, or when the drive cannot tell. `freed`: what is there now and goes first.
    pub(crate) fn no_space_for(&self, need: u64, freed: u64, dir: &Path) -> Option<String> {
        let free = self.free_space(dir)?.saturating_add(freed);
        (need > free - reserve(free)).then(|| too_little(need, free, dir))
    }
}

/// How the engine ends a first index saved in `dir` (`ingest::Ending`).
pub(crate) struct FirstEnding {
    /// Weak: the walk's options outlive the walk in the watcher.
    pub(crate) engine: WeakEngine,
    pub(crate) dir: PathBuf,
    pub(crate) profile: Profile,
    /// Whether the tiny file may be used at all: not on a hard drive.
    pub(crate) tiny_allowed: bool,
    /// What Auto lets an index need before it takes the tiny file (`Engine::tiny_limit`).
    pub(crate) tiny_limit: Option<u64>,
    /// Whether a first index of so many entries is saved as it is built
    /// (`limit::BuildLimit::saves`).
    pub(crate) bound: Option<crate::BuildLimit>,
    /// What the index already in `dir` takes: it goes before a new one is saved.
    pub(crate) freed: u64,
    /// The hold on the folder while the index may end as a tiny file; the store takes its own.
    pub(crate) lock: Mutex<Option<FolderLock>>,
}

impl std::fmt::Debug for FirstEnding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FirstEnding")
            .field("dir", &self.dir)
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

/// The most bytes of names a store holds: its names are placed by 32-bit offsets.
const STORE_NAMES: u64 = u32::MAX as u64;

impl FirstEnding {
    /// Whether the tiny file is what this index should be: chosen, or under Auto when it
    /// cannot fit the limit however it is laid out, or has more names than a store holds.
    fn wants_tiny(&self, t: &FirstTotals) -> bool {
        self.tiny_allowed
            && match self.profile {
                Profile::Tiny => true,
                Profile::Auto => {
                    t.name_bytes > STORE_NAMES
                        || self
                            .tiny_limit
                            .is_some_and(|l| crate::tiny::over_limit(None, t.entries, l))
                }
                _ => false,
            }
    }

    /// Whether the index, built whole, fits the memory there is now, beside what the walk
    /// holds already.
    fn memory_fits(&self, e: &Engine, t: &FirstTotals) -> bool {
        let more = t
            .entries
            .saturating_mul(ingest::BUILD_BYTES_PER_ENTRY)
            .saturating_sub(t.held);
        t.name_bytes <= STORE_NAMES && e.room().is_none_or(|r| more <= r)
    }

    /// `slack`: the share of what is needed that must fit, in tenths.
    fn choose(&self, t: &FirstTotals, failed: &[(End, String)], slack: u64) -> End {
        let Some(e) = self.engine.upgrade() else {
            return End::Stop("the engine has closed".into());
        };
        // The walk was cut short: never to be saved as the index.
        if e.is_shut_down() {
            return End::Stop("the engine is stopping".into());
        }
        let tried = |end: End| failed.iter().any(|(f, _)| *f == end);
        let need = Need::of_first(t);
        let part = |n: u64| n / 10 * slack;
        let no_tiny = e.no_space_for(part(need.tiny), 0, &self.dir);
        let no_save = e.no_space_for(part(need.save), self.freed, &self.dir);
        let wants_tiny = self.wants_tiny(t);
        let too_many = failed.iter().any(|(f, why)| {
            *f == End::Save && *why == index_core::BuildError::TooLarge.to_string()
        });
        if (wants_tiny || (too_many && self.tiny_allowed && self.profile == Profile::Auto))
            && !tried(End::Tiny)
            && no_tiny.is_none()
        {
            return End::Tiny;
        }
        let large = wants_tiny || self.bound.is_some_and(|b| b.saves(t.entries));
        if large && !tried(End::Save) && t.name_bytes <= STORE_NAMES && no_save.is_none() {
            return End::Save;
        }
        if !large || self.memory_fits(&e, t) {
            return End::Build;
        }
        let why = no_save
            .or(no_tiny)
            .or_else(|| failed.last().map(|(_, why)| why.clone()))
            .unwrap_or_else(|| index_core::BuildError::TooLarge.to_string());
        End::Stop(format!(
            "{why}, and memory is too short to keep it there. Free some space, or move the \
             index to another drive in Settings"
        ))
    }
}

impl ingest::Ending for FirstEnding {
    fn end(&self, t: &FirstTotals, failed: &[(End, String)]) -> End {
        let end = self.choose(t, failed, 10);
        let mut lock = self.lock.lock().unwrap();
        if end != End::Tiny {
            // The store locks the folder itself.
            *lock = None;
            return end;
        }
        if lock.is_none() {
            *lock = index_core::lock_folder(&self.dir).ok();
        }
        if lock.is_some() {
            crate::tiny::clear_for_tiny(&self.dir);
            return end;
        }
        // Another process has the folder: as if the write had failed.
        drop(lock);
        let mut failed = failed.to_vec();
        failed.push((End::Tiny, "another process has the index folder".into()));
        self.choose(t, &failed, 10)
    }

    /// Stops once the index found so far fits nowhere, by a margin for what the estimates may
    /// be off: a longer walk only needs more.
    fn stop(&self, t: &FirstTotals) -> Option<String> {
        match self.choose(t, &[], 8) {
            // What is needed is for the part found so far.
            End::Stop(why) => Some(why.replacen("about", "at least", 1)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reserve_is_a_quarter_of_a_nearly_full_drive_and_a_gigabyte_otherwise() {
        assert_eq!(reserve(0), 0);
        assert_eq!(reserve(400 << 20), 100 << 20);
        assert_eq!(reserve(500 << 30), 1 << 30);
    }

    #[test]
    fn needs_are_close_to_what_was_measured() {
        for (entries, names, save, store, tiny) in MEASURED {
            let n = Need::of(entries, names);
            for (got, want, what) in [
                (n.save, save, "save"),
                (n.store, store, "store"),
                (n.tiny, tiny, "tiny"),
            ] {
                let r = got as f64 / want as f64;
                assert!((0.75..1.35).contains(&r), "{what} at {entries}: {r:.2}");
            }
        }
    }

    /// Entries and bytes of distinct names, then the bytes measured, less the spill file
    /// (2026-12-22, Linux, ext4): the most while saving, the saved index, and the most while
    /// writing the tiny file.
    const MEASURED: [(u64, u64, u64, u64, u64); 3] = [
        // nas_store, 5M and 20M entries.
        (
            5_000_000,
            138_300_000,
            584_000_000,
            436_000_000,
            2_010_000_000,
        ),
        (
            20_000_000,
            553_000_000,
            2_353_000_000,
            1_760_000_000,
            7_440_000_000,
        ),
        // root.src as a tree of files.
        (875_315, 5_300_000, 25_400_000, 25_400_000, 106_000_000),
    ];
}
