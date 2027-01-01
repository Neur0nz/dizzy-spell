//! The memory limit and the index profile the person chose, and how they are
//! saved.
//!
//! They live apart from the indexing settings (`indexing.conf`) on purpose: those are hashed
//! into the restart catch-up marks, so a field there would make every change of limit walk
//! the folders again. A limit changes how the index is held, never what it holds.
//!
//! The engine stores and reports the choice, and opens the saved index under it: the limit is
//! the pager's budget (a new limit applies at once), and the profile and the disk say where the
//! row side lives and how the names are held (at the next opening; `placement`). Packed also
//! packs the folder tables, directory and name-to-entries lists in RAM. Tiny searches a file
//! of its own once the index has caught up (the engine's `tiny` module); it is refused on a
//! hard drive, where it acts as Auto.

use index_core::{NamePlace, RowPlace};
use std::fmt;
use std::io;
use std::path::Path;

/// How much memory the app may use for the index, its caches and its scratch: all of the
/// app's memory but the operating system's file cache and the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryLimit {
    /// The engine chooses from the index's size, the disk it is on and the memory free.
    #[default]
    Auto,
    /// At most this many bytes. At least `MemoryLimit::MIN`.
    Bytes(u64),
}

impl MemoryLimit {
    /// The lowest limit accepted: the tiny profile's floor at 20M entries with
    /// room for its cache and the app.
    pub const MIN: u64 = 64 << 20;

    /// The limit in bytes, `None` for `Auto`.
    pub fn bytes(self) -> Option<u64> {
        match self {
            MemoryLimit::Auto => None,
            MemoryLimit::Bytes(b) => Some(b),
        }
    }
}

/// How the index is laid out between memory and disk. `Auto` picks one from the limit and the
/// disk; the others force one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Profile {
    #[default]
    Auto,
    /// Everything in memory, as fast as the index gets.
    Full,
    /// Everything in memory, bit-packed: about a third smaller, scans up to 1.5x slower.
    Packed,
    /// Names and folders in memory, the per-entry rows read from disk as needed.
    RowsOnDisk,
    /// Almost everything on disk: tens of megabytes at any size, slower counts. Changes are
    /// picked up when the app starts; refused on a hard drive.
    Tiny,
}

impl Profile {
    pub const ALL: [Profile; 5] = [
        Profile::Auto,
        Profile::Full,
        Profile::Packed,
        Profile::RowsOnDisk,
        Profile::Tiny,
    ];

    /// The word saved in the file.
    pub fn key(self) -> &'static str {
        match self {
            Profile::Auto => "auto",
            Profile::Full => "full",
            Profile::Packed => "packed",
            Profile::RowsOnDisk => "rows_on_disk",
            Profile::Tiny => "tiny",
        }
    }

    pub fn from_key(k: &str) -> Option<Profile> {
        Profile::ALL.into_iter().find(|p| p.key() == k)
    }
}

/// Where the row side of the saved index lives and how its names are held, for `profile` on a
/// hard drive or not. The store weighs the index's size against the limit for every `Auto`:
/// rows go to disk when the saved index is larger than the limit, then names are compressed
/// when what stays in RAM is still larger (raw while they fit, then compressed).
/// Under Auto the index is then packed when what it holds once read leaves less than
/// `index_core::MIN_CACHE` of the limit (`StoreOptions::pack_to_fit`), and the tiny profile
/// is taken when even that does not fit (`Engine::tiny_soon`), or straight from the first walk
/// when that shows it cannot (`room::FirstEnding`). With no limit set, the limit is what the
/// machine has room for (`auto_limit`). On a hard drive the row side stays in RAM whatever the
/// limit: a cold screen there costs 0.2-1.2 s, while compressed names cost no reads. Tiny keeps
/// the rows on disk until its own file is written and the index is let go.
pub fn placement(profile: Profile, spinning: bool) -> (RowPlace, NamePlace) {
    match profile {
        Profile::Full => (RowPlace::Ram, NamePlace::Ram),
        Profile::RowsOnDisk => (RowPlace::Disk, NamePlace::Auto),
        Profile::Tiny if !spinning => (RowPlace::Disk, NamePlace::Auto),
        Profile::Auto | Profile::Packed | Profile::Tiny if spinning => {
            (RowPlace::Ram, NamePlace::Auto)
        }
        Profile::Auto | Profile::Packed | Profile::Tiny => (RowPlace::Auto, NamePlace::Auto),
    }
}

/// Whether the index opens packed: when the profile says so, and under Auto (or a saved Tiny)
/// on a hard drive when the saved index (`saved` bytes, asked only then) is larger than the
/// limit, since there it is held in RAM rather than paged.
pub(crate) fn packs(
    profile: Profile,
    spinning: bool,
    limit: Option<u64>,
    saved: impl FnOnce() -> Option<u64>,
) -> bool {
    match profile {
        Profile::Packed => true,
        Profile::Auto | Profile::Tiny if spinning => {
            limit.is_some_and(|l| saved().is_some_and(|d| d > l))
        }
        _ => false,
    }
}

/// A drive too slow to read the index from at every search (`Engine::slow_drive`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlowDrive {
    HardDrive,
    /// Slow, and it may go at any time: an index held in memory is searched without it.
    Network,
}

/// What an index on a hard drive needs of the memory limit (hard drive mode). There the index
/// is never read from disk at search time, where every cold screen would cost 0.2 to 1.2 s
/// of seeks: it is held whole in RAM, raw (`full`), or bit-packed with its names compressed
/// when the limit is below that (`floor`). A limit below the floor is not kept: the index
/// takes the floor anyway.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardDriveNeed {
    /// The drive it is on: a network drive asks the same.
    pub on: SlowDrive,
    /// Bytes to hold the index raw and unpacked: as fast as it gets.
    pub full: u64,
    /// Bytes to hold it packed with compressed names: the least it takes on a hard drive.
    pub floor: u64,
}

/// Compressed names take this share of the raw dictionary (0.43 of the name bytes measured
/// at 20M, rounded up for the starts and counts they keep).
const NAMES_KEPT: f64 = 0.5;
/// The packed folder tables, directory and lists take this share of their plain forms (root
/// 20M: 226 to 106 MB, rounded up).
const PACKED_KEPT: f64 = 0.55;
/// Room over the index for the app around it: caches, scratch, the allocator's slack. RSS
/// over the index's own bytes measured at 20M: 2-4%.
const HEADROOM: f64 = 1.1;

impl HardDriveNeed {
    /// From what the index would hold plain (`IndexMemory::plain_of`: names raw, nothing
    /// packed, the row side in RAM), so that the need is the same whatever form the index is
    /// in now. The floor scales the names and the parts the packed profile packs by what
    /// those forms keep; the row columns are left whole, so the floor errs high.
    pub fn of(plain: &crate::IndexMemory, on: SlowDrive) -> HardDriveNeed {
        let f = |x: u64| x as f64;
        let total = f(plain.total());
        let saved = f(plain.names) * (1.0 - NAMES_KEPT)
            + (f(plain.folders) + f(plain.postings)) * (1.0 - PACKED_KEPT);
        let mb = |x: f64| ((x * HEADROOM) as u64).next_multiple_of(1 << 20);
        HardDriveNeed {
            on,
            full: mb(total),
            floor: mb(total - saved),
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Profile::Auto => "Auto",
            Profile::Full => "Full",
            Profile::Packed => "Packed",
            Profile::RowsOnDisk => "Rows on disk",
            Profile::Tiny => "Tiny",
        })
    }
}

/// The memory limit and profile, as set in Settings and saved in `memory.conf`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemorySettings {
    pub limit: MemoryLimit,
    pub profile: Profile,
}

const HEADER: &str = "# Dizzy Spell memory settings. One `key = value` per line.";

impl MemorySettings {
    /// Refuses a limit below `MemoryLimit::MIN`.
    pub fn check(&self) -> Result<(), String> {
        match self.limit {
            MemoryLimit::Bytes(b) if b < MemoryLimit::MIN => Err(format!(
                "a memory limit below {} MB is too small to hold the index",
                MemoryLimit::MIN >> 20
            )),
            _ => Ok(()),
        }
    }

    pub fn to_text(&self) -> String {
        let limit = match self.limit {
            MemoryLimit::Auto => "auto".to_string(),
            MemoryLimit::Bytes(b) => format!("{}", b >> 20),
        };
        format!(
            "{HEADER}\n# memory_limit_mb: auto or a number of megabytes (MiB).\nmemory_limit_mb = {limit}\nprofile = {}\n",
            self.profile.key()
        )
    }

    /// Settings from text written by `to_text`. Missing keys take their defaults and unknown
    /// keys are ignored, so an older version reads a newer file. A limit below the minimum is
    /// refused, as `check` does, and so is text with no setting at all, which is what a write
    /// cut short leaves.
    pub fn from_text(text: &str) -> io::Result<MemorySettings> {
        let mut s = MemorySettings::default();
        oskit::conf::read(text, |k, v| {
            match k {
                "memory_limit_mb" => {
                    s.limit = if v == "auto" {
                        MemoryLimit::Auto
                    } else {
                        let mb: u64 = v
                            .parse()
                            .map_err(|_| "expected auto or a whole number of megabytes")?;
                        let bytes = mb.checked_mul(1 << 20);
                        MemoryLimit::Bytes(bytes.ok_or("the limit is too large")?)
                    }
                }
                "profile" => {
                    s.profile = Profile::from_key(v)
                        .ok_or("expected one of auto, full, packed, rows_on_disk, tiny")?
                }
                _ => {}
            }
            Ok(())
        })?;
        s.check().map_err(invalid)?;
        Ok(s)
    }

    /// Read settings saved at `path`; the defaults when there is no file.
    pub fn load(path: &Path) -> io::Result<MemorySettings> {
        match std::fs::read_to_string(path) {
            Ok(t) => MemorySettings::from_text(&t),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(MemorySettings::default()),
            Err(e) => Err(e),
        }
    }

    /// Save to `path`, replacing it whole.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        self.check().map_err(invalid)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        oskit::file::replace(path, self.to_text().as_bytes())
    }
}

/// About the most bytes per entry a first build takes on the staged path (no limit), with
/// the stage the engine shows kept while it builds the next one (`Engine::show_stage`):
/// 159 at 20M NAS-like entries (`nas_store ... keep-stages raw-build`, 3.18 GB) and 238 at 2M
/// entries of the folder-heavy /usr copy with the engine's walk, watcher and opened index
/// (`perf first-index`, 477 MB), where fixed costs weigh more (docs/perf/build-memory.md).
pub const STAGED_BYTES_PER_ENTRY: u64 = 192;

/// The share of the room this process has (`memory::room_for_process`) that a staged first
/// build may take under Auto: half, so that the estimate per entry may be off and the rest
/// of the machine may grow during the build without the build being killed (Linux without
/// swap, a cgroup or job limit) or paged out (Windows).
pub const STAGED_SHARE_OF_ROOM: (u64, u64) = (1, 2);

/// How a first build is bounded: past `limit / per_entry` entries it takes no more stages and
/// is saved as it is built (`ingest::SaveFirst`), each step of the save holding about `grant`
/// besides the folder tables; below that it builds as usual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildLimit {
    pub limit: u64,
    pub per_entry: u64,
    pub grant: u64,
}

impl BuildLimit {
    /// Whether a first build of `entries` entries is saved as it is built.
    pub fn saves(&self, entries: u64) -> bool {
        entries.saturating_mul(self.per_entry) > self.limit
    }
}

/// The bound on a first build under `set`:
/// - a memory limit: that limit, `per_entry` bytes an entry (`ingest::BUILD_BYTES_PER_ENTRY`,
///   since such a build compresses names and pages rows past the limit) and the budget's build
///   grant, as before;
/// - Auto: half the room the process has now (`room`, read once as the build starts) against
///   `STAGED_BYTES_PER_ENTRY`, so that a staged build that would not fit in the memory there
///   is saved as it is built instead, with a grant of a quarter of that, at most
///   `index_core::SPILL_OVER` (256 MiB, as under a 1 GiB limit). A build that fits keeps the
///   staged path, and with 2 GiB of room or more spills exactly as before. `None` when the room
///   cannot be read: nothing bounds the build, as before.
pub fn build_limit(
    set: MemoryLimit,
    room: impl FnOnce() -> Option<u64>,
    per_entry: u64,
) -> Option<BuildLimit> {
    let grant = |l: u64| {
        index_core::Budget::new(Some(l))
            .build_grant()
            .unwrap_or(u64::MAX)
    };
    match set {
        MemoryLimit::Bytes(l) => Some(BuildLimit {
            limit: l,
            per_entry,
            grant: grant(l),
        }),
        MemoryLimit::Auto => {
            let (num, den) = STAGED_SHARE_OF_ROOM;
            let limit = room()? / den * num;
            Some(BuildLimit {
                limit,
                per_entry: STAGED_BYTES_PER_ENTRY,
                grant: grant(limit).min(index_core::SPILL_OVER as u64),
            })
        }
    }
}

/// The memory an index may hold under Auto with no limit set, on a machine with `total` bytes
/// of memory and `room` left for this process now: half of what is left, but never less than a
/// quarter of the machine's, so that a moment with little free does not lay out an index of
/// ordinary size (1.5 GB at 20M entries) on disk.
pub fn auto_limit(room: u64, total: u64) -> u64 {
    (room / 2).max(total / 4).max(MemoryLimit::MIN)
}

/// Bytes the files in `dir` take, not following links; `None` when it cannot be listed.
pub(crate) fn disk_use(dir: &Path) -> Option<u64> {
    let mut total = 0;
    for e in std::fs::read_dir(dir).ok()? {
        let Ok(e) = e else { continue };
        let Ok(m) = e.metadata() else { continue };
        total += if m.is_dir() {
            disk_use(&e.path()).unwrap_or(0)
        } else {
            m.len()
        };
    }
    Some(total)
}

fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_keeps_rows_in_ram_on_a_hard_drive_and_names_raw_only_when_full() {
        assert_eq!(
            placement(Profile::Full, false),
            (RowPlace::Ram, NamePlace::Ram)
        );
        assert_eq!(
            placement(Profile::RowsOnDisk, true),
            (RowPlace::Disk, NamePlace::Auto)
        );
        for p in [Profile::Auto, Profile::Packed] {
            assert_eq!(placement(p, false), (RowPlace::Auto, NamePlace::Auto));
            assert_eq!(placement(p, true), (RowPlace::Ram, NamePlace::Auto));
        }
        // Tiny keeps rows on disk until its own file replaces the index; refused on a hard
        // drive, it acts as Auto there.
        assert_eq!(
            placement(Profile::Tiny, false),
            (RowPlace::Disk, NamePlace::Auto)
        );
        assert_eq!(
            placement(Profile::Tiny, true),
            (RowPlace::Ram, NamePlace::Auto)
        );
    }

    #[test]
    fn a_hard_drive_packs_under_auto_only_when_the_index_is_over_the_limit() {
        let gb = 1u64 << 30;
        assert!(packs(Profile::Packed, false, None, || None));
        assert!(!packs(Profile::Auto, false, Some(gb), || Some(2 * gb)));
        assert!(packs(Profile::Auto, true, Some(gb), || Some(2 * gb)));
        assert!(packs(Profile::Tiny, true, Some(gb), || Some(2 * gb)));
        assert!(!packs(Profile::Auto, true, Some(gb), || Some(gb / 2)));
        assert!(!packs(Profile::Auto, true, None, || Some(2 * gb)));
        assert!(!packs(Profile::Full, true, Some(gb), || Some(2 * gb)));
        assert!(!packs(Profile::RowsOnDisk, true, Some(gb), || Some(2 * gb)));
    }

    #[test]
    fn a_hard_drive_needs_more_than_its_floor() {
        let mb = 1u64 << 20;
        let plain = crate::IndexMemory {
            names: 200 * mb,
            name_helpers: 50 * mb,
            folders: 100 * mb,
            rows: 300 * mb,
            postings: 120 * mb,
            changes: 0,
            entries: 0,
            spare: 0,
        };
        let n = HardDriveNeed::of(&plain, SlowDrive::HardDrive);
        assert!(n.floor < n.full, "{n:?}");
        assert!(n.full >= plain.total(), "{n:?}");
        assert!(n.floor >= plain.rows + plain.name_helpers, "{n:?}");
    }

    #[test]
    fn settings_round_trip_through_text() {
        for profile in Profile::ALL {
            for limit in [
                MemoryLimit::Auto,
                MemoryLimit::Bytes(512 << 20),
                MemoryLimit::Bytes(8 << 30),
            ] {
                let s = MemorySettings { limit, profile };
                assert_eq!(MemorySettings::from_text(&s.to_text()).unwrap(), s);
            }
        }
    }

    #[test]
    fn missing_and_unknown_keys_read_as_defaults() {
        assert_eq!(
            MemorySettings::from_text("future = 1\n").unwrap(),
            MemorySettings::default()
        );
        assert_eq!(
            MemorySettings::from_text("future = 1\nprofile = packed\n").unwrap(),
            MemorySettings {
                profile: Profile::Packed,
                ..MemorySettings::default()
            }
        );
    }

    #[test]
    fn bad_values_are_refused() {
        for t in [
            "",
            HEADER,
            "memory_limit_mb = lots",
            "memory_limit_mb = 16",
            "memory_limit_mb = 99999999999999999",
            "profile = huge",
            "no equals sign",
        ] {
            assert!(MemorySettings::from_text(t).is_err(), "{t}");
        }
        let small = MemorySettings {
            limit: MemoryLimit::Bytes(1 << 20),
            ..MemorySettings::default()
        };
        assert!(small.check().is_err());
    }

    #[test]
    fn saved_settings_load_back_and_no_file_is_the_default() {
        let d = testkit::TempDir::new();
        let p = d.join("x/memory.conf");
        assert_eq!(MemorySettings::load(&p).unwrap(), MemorySettings::default());
        let s = MemorySettings {
            limit: MemoryLimit::Bytes(1 << 30),
            profile: Profile::RowsOnDisk,
        };
        s.save(&p).unwrap();
        assert_eq!(MemorySettings::load(&p).unwrap(), s);
    }

    #[test]
    fn disk_use_counts_every_file_below() {
        let d = testkit::TempDir::new();
        std::fs::write(d.join("a"), [0u8; 100]).unwrap();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/b"), [0u8; 23]).unwrap();
        assert_eq!(disk_use(&d), Some(123));
        assert_eq!(disk_use(&d.join("missing")), None);
    }

    #[test]
    fn auto_holds_half_the_room_and_never_under_a_quarter_of_the_machine() {
        let gib = 1u64 << 30;
        assert_eq!(auto_limit(12 * gib, 16 * gib), 6 * gib);
        assert_eq!(auto_limit(gib, 16 * gib), 4 * gib);
        assert_eq!(auto_limit(0, 0), MemoryLimit::MIN);
    }

    #[test]
    fn a_set_limit_bounds_the_build_as_before_and_reads_no_room() {
        let b = build_limit(MemoryLimit::Bytes(1 << 30), || panic!("no room read"), 128).unwrap();
        assert_eq!(
            b,
            BuildLimit {
                limit: 1 << 30,
                per_entry: 128,
                grant: 256 << 20
            }
        );
        // About 8.4M entries at 1 GiB, as docs/perf/build-memory.md says.
        assert!(!b.saves(8_388_608));
        assert!(b.saves(8_388_609));
    }

    #[test]
    fn auto_saves_a_build_only_when_its_staged_peak_would_pass_half_the_room() {
        // Room unknown: nothing bounds the build, as before.
        assert_eq!(build_limit(MemoryLimit::Auto, || None, 128), None);
        let gib = 1u64 << 30;
        let auto = |room: u64| build_limit(MemoryLimit::Auto, || Some(room), 128).unwrap();
        // Plenty of room: 20M NAS-like entries keep the staged path, and the grant is the
        // spill threshold the staged path always had.
        let b = auto(12 * gib);
        assert_eq!(b.limit, 6 * gib);
        assert_eq!(b.per_entry, STAGED_BYTES_PER_ENTRY);
        assert_eq!(b.grant, index_core::SPILL_OVER as u64);
        assert!(!b.saves(20_000_000));
        // The staged path takes up to half the room: the boundary is exact.
        let fits = 6 * gib / STAGED_BYTES_PER_ENTRY;
        assert!(!b.saves(fits));
        assert!(b.saves(fits + 1));
        // 4 GiB of room: 20M entries would take about 3.2-3.8 GB staged, so they are saved as
        // they are built, with the grant a 1 GiB limit has.
        let b = auto(4 * gib);
        assert!(b.saves(20_000_000));
        assert_eq!(b.grant, 256 << 20);
        // Less room, a smaller grant, never below the budget's least.
        assert_eq!(auto(gib).grant, 128 << 20);
        assert_eq!(auto(0).grant, index_core::MIN_BUILD_GRANT);
        assert!(auto(0).saves(1));
    }
}
