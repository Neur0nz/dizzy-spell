//! What the engine holds and is doing, gathered for the status panel: how the index is laid
//! out, what it costs, the walk running now, and how fresh each share is. Everything here is a
//! fact; how it is shown is the client's choice.

use oskit::lock;
use std::path::PathBuf;
use std::sync::Arc;

use crate::handle::{Pinned, Scope};
use crate::{
    components, Activity, CatchUpReport, Engine, Handle, Profile, Query, Sort, WalkReport,
};

/// How the index is held now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Storage {
    /// The profile chosen in the memory settings, and the one the index was laid out by
    /// (they differ until the next start or full build).
    pub chosen: Profile,
    pub in_use: Profile,
    /// Whether there is an index to hold: none while the first one is read, or a saved one
    /// opens. The rest says how it is held.
    pub loaded: bool,
    /// The tiny profile: almost everything on disk.
    pub tiny: bool,
    /// Bit-packed folder tables and lists.
    pub packed: bool,
    /// The per-entry rows are read from disk as needed.
    pub rows_on_disk: bool,
    /// The names are held as compressed pages.
    pub names_compressed: bool,
}

/// The engine's state for the status panel (`Engine::overview`).
#[derive(Clone, Debug, Default)]
pub struct Overview {
    pub storage: Storage,
    /// Heap bytes the index holds.
    pub memory: Option<u64>,
    /// The memory limit, when one is set.
    pub limit: Option<u64>,
    /// The walk running now.
    pub walk: Option<ingest::WalkNow>,
    /// Shares kept current by rescans, and roots offline.
    pub shares: Vec<ingest::ShareNow>,
    /// The roots' change journals, and how long each holds at the rate it fills.
    pub journals: Vec<ingest::JournalNow>,
    /// When the index's last full listing of its shares began (Unix seconds).
    pub full_listing: Option<i64>,
    /// How the saved index was brought up to date at start, and what the last whole walk
    /// left out.
    pub catch_up: Option<CatchUpReport>,
    pub walk_report: Option<WalkReport>,
    /// Roots whose walk waits until the PC is idle: the index has them as they were saved.
    pub waiting: Vec<PathBuf>,
    /// Folders that could not be listed, and why (`Engine::failed_folders`).
    pub failed: crate::FailedFolders,
}

/// The entries of the places, and of the whole index (`Engine::place_counts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaceCounts {
    pub total: u64,
    pub places: Vec<(PathBuf, u64)>,
}

impl Engine {
    /// How the index is held now. Cheap, unlike all of `overview`.
    pub fn storage(&self) -> Storage {
        let chosen = Storage {
            chosen: self.memory_settings().profile,
            in_use: self.profile_in_use(),
            ..Storage::default()
        };
        let Some(snap) = self.pin() else {
            let tiny = self.tiny().is_some();
            return Storage {
                loaded: tiny,
                tiny,
                ..chosen
            };
        };
        let b = snap.base();
        Storage {
            loaded: true,
            packed: b.is_packed(),
            rows_on_disk: b.rows_on_disk(),
            names_compressed: b.names().dictionary().is_compressed(),
            ..chosen
        }
    }

    /// The engine's state for a status panel. Costs a walk over the index's segments: for
    /// a panel that refreshes every few seconds, not for every frame.
    pub fn overview(&self) -> Overview {
        let snap = self.pin();
        let (shares, journals, waiting) = lock(&self.shared.run)
            .watch
            .as_ref()
            .map(|h| (h.shares_now(), h.journals_now(), h.stats().waiting_roots()))
            .unwrap_or_default();
        Overview {
            storage: self.storage(),
            memory: self.index_memory().map(|m| m.total()),
            limit: self.memory_settings().limit.bytes(),
            walk: self.shared.pace.now(),
            shares,
            journals,
            waiting,
            full_listing: snap
                .as_ref()
                .and_then(|s| s.full_listing())
                .map(|f| f.began),
            catch_up: self.catch_up_report(),
            walk_report: self.walk_report(),
            failed: self.failed_folders(),
        }
    }

    /// The change journals of the drives indexed, each with how far back it reaches. Asks the
    /// drives: call it off the interface thread.
    pub fn journal_reach(&self) -> Vec<ingest::JournalReach> {
        ingest::journal_reach(&self.shared.roots())
    }

    /// How far the user's limit on watched folders goes (Linux); `None` elsewhere, and while no
    /// watcher runs. May go through every folder that is polled: call it off the interface
    /// thread.
    pub fn watch_room(&self) -> Option<ingest::WatchRoom> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let memory = self.total_memory()?;
        // Not asked with `run` held, which the status and every view of the settings take.
        let watching = lock(&self.shared.run).watch.as_ref()?.watching();
        watching.room(memory)
    }

    /// How many entries the index holds at and beneath each of `places`, and in all, of one
    /// moment. The folders on the way to a place are entries too, and count with the first
    /// place, so that the places that lie in no other add up to the whole. `None` while there is
    /// no index. Runs a count for each place where there are several: call it off the interface
    /// thread. Not taken for a search of the person's (`Activity`).
    pub fn place_counts(&self, places: &[PathBuf]) -> Option<PlaceCounts> {
        let count_of = |p: &PathBuf| {
            let q = Query {
                scope: Some(p.clone()),
                ..Query::default()
            };
            self.search_as(q, Sort::default(), Arc::new(Activity::new()))
        };
        // Pinned at once and counted after: all of one version, unless it changes just then.
        let mut each: Vec<Handle> = places.iter().map(count_of).collect();
        for _ in 0..4 {
            if each.iter().all(|h| self.is_current(h)) {
                break;
            }
            each = places.iter().map(count_of).collect();
        }
        let all = match each.first() {
            Some(h) => h.snap.clone(),
            None => self.pinned(),
        }?;
        let total = match &all {
            Pinned::Snap(s) => s.rows(),
            Pinned::Tiny(t) => t.rows(),
        };
        let names: Vec<_> = places.iter().map(|p| components(p)).collect();
        let outer: Vec<usize> = (0..places.len())
            .filter(|&i| {
                let within = |(j, n): (usize, &Vec<Vec<u8>>)| {
                    names[i].starts_with(n) && (n.len() < names[i].len() || j < i)
                };
                !names.iter().enumerate().any(within)
            })
            .collect();
        let mut counts: Vec<u64> = each
            .iter()
            .enumerate()
            .map(|(i, h)| match outer[..] == [i] {
                // The only one holds everything.
                true => total,
                false if matches!(h.scope(), Scope::Nothing) => 0,
                false => h.count() + 1,
            })
            .collect();
        if outer.len() > 1 {
            let sum: u64 = outer.iter().map(|&i| counts[i]).sum();
            let way: usize = outer.iter().map(|&i| names[i].len() - 1).sum();
            // More than what leads to them is of places on their way out of the index.
            let left = Some(total.saturating_sub(sum)).filter(|&n| n <= way as u64);
            if let Some(&first) = outer.iter().find(|&&i| counts[i] > 0) {
                counts[first] += left.unwrap_or(0);
            }
        }
        Some(PlaceCounts {
            total,
            places: places.iter().cloned().zip(counts).collect(),
        })
    }
}
