//! The memory limit and profile, and what the index takes under them.

use crate::handle::Pinned;
use crate::limit::BuildLimit;
use crate::settings_files::SettingsFile;
use crate::{
    limit, memory, prefault, process_memory, tiny, Engine, HardDriveNeed, IndexMemory, MemoryLimit,
    MemorySettings, Profile, SlowDrive,
};
use index_core::StoreOptions;
use oskit::lock;
use std::path::Path;
use std::sync::atomic::Ordering;

impl Engine {
    /// Heap bytes the current index holds, by part; `None` with nothing indexed. Costs a walk
    /// over the index's segments and chunks, not its entries: cheap enough for a settings
    /// screen, not for every frame.
    pub fn index_memory(&self) -> Option<IndexMemory> {
        self.pin().map(|s| IndexMemory::of(&s))
    }

    /// Bytes the saved index takes on disk: every file in its save folder. `None` for an
    /// index kept in memory only, or a folder that cannot be listed. Lists the folder: cheap
    /// enough for a settings screen, not for every frame.
    pub fn index_disk_use(&self) -> Option<u64> {
        limit::disk_use(&self.shared.store_dir()?)
    }

    /// The memory limit and profile chosen. `profile_in_use` has the one the index is laid out
    /// by now.
    pub fn memory_settings(&self) -> MemorySettings {
        lock(&self.shared.memory).0
    }

    /// Why the saved memory settings could not be read, until `set_memory_settings` replaces
    /// them; the defaults are in use meanwhile.
    pub fn memory_settings_error(&self) -> Option<String> {
        lock(&self.shared.memory).1.clone()
    }

    /// Use a new memory limit and profile: save them (when the engine has a
    /// save folder) and use them from now on, walking nothing again. Errs, changing
    /// nothing, when the limit is below `MemoryLimit::MIN` or the file cannot be written.
    /// The same settings again are not saved again, unless the saved ones could not be read.
    /// Waits for the disk; `memory_settings` does not meanwhile.
    pub fn set_memory_settings(&self, settings: MemorySettings) -> Result<(), String> {
        settings.check()?;
        let saving = lock(&self.shared.memory_saving);
        if *lock(&self.shared.memory) == (settings, None) {
            return Ok(());
        }
        if let Some(SettingsFile { path: p, .. }) = &self.shared.memory_file {
            settings.save(p).map_err(|e| {
                format!(
                    "the memory settings cannot be saved to {}: {e}",
                    p.display()
                )
            })?;
        }
        *lock(&self.shared.memory) = (settings, None);
        drop(saving);
        self.shared.tiny_failed.store(false, Ordering::SeqCst);
        // A refusal of the tiny profile says nothing once another profile is chosen.
        if settings.profile != Profile::Tiny {
            *lock(&self.shared.tiny_problem) = None;
        }
        if let Some(p) = &*lock(&self.shared.pager) {
            p.budget().set_limit(if self.uses_tiny() {
                Some(tiny::budget_limit(settings.limit.bytes()))
            } else {
                self.layout_limit()
            });
        }
        self.shared.bump();
        Ok(())
    }

    /// Whether the memory profile asks for the packed in-RAM forms of the folder tables,
    /// directory and name-to-entries lists (`Profile::Packed`). A change applies at the next
    /// start or full build.
    pub(crate) fn packed(&self) -> bool {
        self.lay_out() == Profile::Packed
    }

    /// The profile chosen now, noted as the one the index is laid out by: called where a
    /// layout is made (open, create, full build).
    fn lay_out(&self) -> Profile {
        let p = self.memory_settings().profile;
        *lock(&self.shared.laid_out) = p;
        p
    }

    /// The profile the index is laid out by now. A new choice in `set_memory_settings`
    /// applies at the next start or full build, so the two differ until then and the
    /// settings screen says so.
    pub fn profile_in_use(&self) -> Profile {
        *lock(&self.shared.laid_out)
    }

    /// How the saved index in `dir` is opened under the memory settings: the limit, where the
    /// row side lives and how the names are held (`limit::placement`, from the profile and
    /// whether `dir` is on a slow drive; the store's own rules weigh the index's size against
    /// the limit), and whether it is packed (`Profile::Packed`).
    ///
    /// On a slow drive (`slow_drive`) the files are read front to back, and under Auto an
    /// index larger than the limit opens packed (and its names compressed, by the store's
    /// `NamePlace::Auto`) rather than paged.
    pub(crate) fn store_options(&self, dir: &Path) -> StoreOptions {
        self.lay_out();
        let profile = self.profile_there();
        let mut o = StoreOptions::default();
        o.memory_limit = self.layout_limit();
        let slow = self.on_slow_drive();
        o.hard_drive = slow;
        o.network = self.slow_drive() == Some(SlowDrive::Network);
        (o.rows, o.names) = limit::placement(profile, slow);
        o.packed = limit::packs(profile, slow, o.memory_limit, || limit::disk_use(dir));
        // Auto's last rung before the tiny profile: packed when what it holds leaves less than
        // the least page cache under the limit.
        o.pack_to_fit = profile == Profile::Auto;
        o
    }

    /// What the index may hold in memory as it is laid out: the limit set, or under Auto what
    /// the machine has room for (`limit::auto_limit`), read as the layout is made. `None` when
    /// nothing is set and the memory cannot be read: then nothing bounds it.
    fn layout_limit(&self) -> Option<u64> {
        match self.memory_settings().limit {
            MemoryLimit::Bytes(b) => Some(b),
            MemoryLimit::Auto => Some(limit::auto_limit(self.room()?, self.total_memory()?)),
        }
    }

    /// What the index may need of memory before Auto takes the tiny file: the limit set, or
    /// without one half the machine's memory. Not what is free now: writing the tiny file
    /// takes minutes and gigabytes, and a choice that followed the free memory of the day
    /// would change its mind at the next start.
    pub(crate) fn tiny_limit(&self) -> Option<u64> {
        match self.memory_settings().limit {
            MemoryLimit::Bytes(b) => Some(b),
            MemoryLimit::Auto => Some(self.total_memory()? / 2),
        }
    }

    /// The memory this process could ever have, or what `pretend_total_memory` set.
    pub(crate) fn total_memory(&self) -> Option<u64> {
        let pretend = lock(&self.shared.pretend).total_memory;
        pretend.or_else(memory::total_for_process)
    }

    /// Take the machine's memory as `bytes`, or read it again with `None`. For tests.
    #[doc(hidden)]
    pub fn pretend_total_memory(&self, bytes: Option<u64>) {
        lock(&self.shared.pretend).total_memory = bytes;
    }

    /// What makes the save folder too slow to read at every search, probed once: it is on a
    /// network drive, or on a hard drive (polite.rs's probe: Windows' seek penalty, Linux's
    /// rotational flag). `None` for an index kept in memory only, or a disk that cannot tell.
    /// On a slow drive the index is held in RAM whatever the profile but rows on a hard drive
    /// (`HardDriveNeed`), its files are read front to back, and the tiny profile acts as
    /// Auto (`tiny_problem` says why).
    pub fn slow_drive(&self) -> Option<SlowDrive> {
        let mut h = lock(&self.shared.slow_drive);
        if let Some(known) = *h {
            return known;
        }
        let dir = self.shared.store_dir()?;
        // Before it: a drive that is not connected cannot be told from the folder it would be at,
        // so what is found then is not kept.
        let there = dir.is_dir();
        // Tests decide which disks turn (`pretend_slow_drive`); the machine running them may well
        // have one.
        let found = if ingest::on_network(&dir) {
            Some(SlowDrive::Network)
        } else if !cfg!(test) && ingest::on_spinning_disk(&dir) == Some(true) {
            Some(SlowDrive::HardDrive)
        } else {
            None
        };
        if there {
            *h = Some(found);
        }
        found
    }

    /// Whether the index is on a `slow_drive`.
    pub(crate) fn on_slow_drive(&self) -> bool {
        self.slow_drive().is_some()
    }

    /// The profile chosen, as the drive of the save folder allows it: never rows on a network
    /// drive. A page that cannot be read counts as damage, after which the index is built
    /// again, and a share that drops for a minute is no reason for that.
    pub(crate) fn profile_there(&self) -> Profile {
        match self.memory_settings().profile {
            Profile::RowsOnDisk if self.slow_drive() == Some(SlowDrive::Network) => Profile::Auto,
            p => p,
        }
    }

    /// Take the index as holding `bytes` in memory when Auto weighs it against the limit,
    /// whatever it holds. For tests.
    #[doc(hidden)]
    pub fn pretend_index_bytes(&self, bytes: Option<u64>) {
        lock(&self.shared.pretend).index_bytes = bytes;
    }

    /// Take the room this process has in memory (`memory::room_for_process`) as `bytes`,
    /// whatever the system says, or read it again with `None`. For tests and benchmarks.
    #[doc(hidden)]
    pub fn pretend_room(&self, bytes: Option<u64>) {
        lock(&self.shared.pretend).room = bytes;
    }

    /// The room this process has in memory now, or what `pretend_room` set.
    pub(crate) fn room(&self) -> Option<u64> {
        let pretend = lock(&self.shared.pretend).room;
        pretend.or_else(memory::room_for_process)
    }

    /// The bound the last first build of a saved index ran under (`limit::build_limit`):
    /// `None` for none. For tests and benchmarks.
    #[doc(hidden)]
    pub fn last_build_limit(&self) -> Option<BuildLimit> {
        *lock(&self.shared.last_build_limit)
    }

    /// First indexes saved as they were built rather than built whole: for tests and
    /// benchmarks.
    #[doc(hidden)]
    pub fn first_saves(&self) -> u64 {
        self.shared.first_saves.load(Ordering::Relaxed)
    }

    /// Take the save folder as on this slow drive, or on none, whatever the probe says. For
    /// tests and benchmarks.
    #[doc(hidden)]
    pub fn pretend_slow_drive(&self, on: Option<SlowDrive>) {
        *lock(&self.shared.slow_drive) = Some(on);
    }

    /// What the index needs of the memory limit when its save folder is on a slow drive, for
    /// Settings to ask for a larger allowance; `None` elsewhere, or with nothing indexed.
    pub fn hard_drive_need(&self) -> Option<HardDriveNeed> {
        let on = self.slow_drive()?;
        let s = self.pin()?;
        Some(HardDriveNeed::of(&IndexMemory::plain_of(&s), on))
    }

    /// The page cache of the saved index the engine owns, with the budget it charges: what
    /// is read from disk and how much memory the index holds by kind. `None` before a saved
    /// index is opened.
    #[doc(hidden)]
    pub fn pager(&self) -> Option<index_core::Pager> {
        lock(&self.shared.pager).clone()
    }

    /// For the window to call as it is summoned: when the operating system has taken much
    /// of the index out of this process's working set (Windows trims idle programs), touch
    /// it back in on background threads, the parts a first screen reads most of first, so that
    /// the first keystroke runs at warm speed. The touch makes way while a search runs, so
    /// that the first keystroke's search does not wait behind it. Returns at once; returns whether a prefault
    /// started. Does nothing while one runs, when the index is resident, when the system has
    /// not twice the missing memory available (the trim came from real pressure), or where
    /// memory cannot be read. See the `prefault` module for the numbers.
    pub fn prefault(&self) -> bool {
        let Some(p) = process_memory() else {
            return false;
        };
        let Some(s) = self.pin() else {
            return false;
        };
        if !prefault::trimmed(p.private, p.resident, IndexMemory::of(&s).total())
            || !memory::available_memory().is_some_and(|a| prefault::room(p.private, p.resident, a))
        {
            return false;
        }
        // The first keystroke's search goes first: the touch makes way while it runs.
        let searched = self.shared.searched.clone();
        prefault::start(
            s,
            self.shared.prefaulting.clone(),
            Box::new(move || searched.busy(prefault::YIELD_GRACE)),
        )
    }

    /// Touch the index in now, whatever the working set, waiting for it: only the sections a
    /// first screen (rows and type-tab counts) reads with `first_only`. Returns the bytes
    /// touched. For benchmarks.
    #[doc(hidden)]
    pub fn prefault_now(&self, first_only: bool) -> u64 {
        self.pin().map_or(0, |s| prefault::touch(&s, first_only))
    }

    /// Why the tiny profile is chosen but not in use, if it is not.
    pub fn tiny_problem(&self) -> Option<String> {
        lock(&self.shared.tiny_problem).clone()
    }

    /// Whether searches read the tiny profile's file.
    pub fn uses_tiny(&self) -> bool {
        matches!(self.pinned(), Some(Pinned::Tiny(_)))
    }
}
