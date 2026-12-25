//! What the engine holds and is doing, gathered for the status panel: how the index is laid
//! out, what it costs, the walk running now, and how fresh each share is. Everything here is a
//! fact; how it is shown is the client's choice.

use oskit::lock;
use std::path::PathBuf;

use crate::{CatchUpReport, Engine, Profile, Query, Sort, WalkReport};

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
    /// Folders that could not be listed, and why (`Engine::failed_folders`).
    pub failed: crate::FailedFolders,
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
        let (shares, journals) = lock(&self.shared.run)
            .watch
            .as_ref()
            .map(|h| (h.shares_now(), h.journals_now()))
            .unwrap_or_default();
        Overview {
            storage: self.storage(),
            memory: self.index_memory().map(|m| m.total()),
            limit: self.memory_settings().limit.bytes(),
            walk: self.shared.pace.now(),
            shares,
            journals,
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

    /// How many entries the index holds beneath each of `places`, the place itself left out.
    /// Runs one count per place: call it off the interface thread.
    pub fn place_counts(&self, places: &[PathBuf]) -> Vec<(PathBuf, u64)> {
        places
            .iter()
            .map(|p| {
                let q = Query {
                    scope: Some(p.clone()),
                    ..Query::default()
                };
                (p.clone(), self.search_query(q, Sort::default()).count())
            })
            .collect()
    }
}
