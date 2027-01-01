//! Sharing what is found on network shares with the person's other computers
//! (`IndexSettings::share_listings`): what the watcher needs of the engine for it.

use crate::catch_up::Guarded;
use crate::start::most_for_tables;
use crate::{memory, Engine};
use index_core::Snapshot;
use oskit::lock;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// The file beside the saved index that says on which shares this computer wrote a listing.
pub(crate) const SHARED_ON: &str = "shared-on";

impl Engine {
    /// `None` for an index that is not saved: it is another one at each start, which no other
    /// computer should wait for.
    pub(crate) fn sharing(&self) -> Option<ingest::Sharing> {
        let dir = self.shared.store_dir()?;
        let limit = self.memory_settings().limit.bytes();
        let engine = self.downgrade();
        Some(ingest::Sharing {
            me: who(&dir),
            notes: dir.join(SHARED_ON),
            index: Arc::new(move || engine.upgrade()?.settled()),
            // Asks no engine: the walk that wants to know is waited for as the engine goes.
            room: Arc::new(move || most_for_tables(limit, memory::room_for_process())),
        })
    }

    /// The installed index with everything that was sent to it until now.
    fn settled(&self) -> Option<Arc<Snapshot>> {
        let id = self.shared.installs.load(Ordering::SeqCst);
        let sink = Guarded {
            feed: self.feed_for(id)?,
            shared: &self.shared,
            id,
        };
        if !self.settle(sink) {
            return None;
        }
        lock(&self.shared.index).as_ref().map(|i| i.reader.pin())
    }
}

/// A number for the index saved in `dir` on this computer, the same at each start. Copies of a
/// system on two computers may have the same one, which are then no help to each other.
fn who(dir: &Path) -> u64 {
    let read = |p: &str| std::fs::read(p).unwrap_or_default();
    let computer = [
        // Windows: no two on a network have the same.
        std::env::var_os("COMPUTERNAME").map_or_else(Vec::new, |n| n.into_encoded_bytes()),
        read("/etc/machine-id"),
        read("/proc/sys/kernel/hostname"),
    ];
    let dir = dir.as_os_str().as_encoded_bytes().iter().copied();
    oskit::fnv1a(computer.into_iter().flatten().chain([0]).chain(dir))
}
