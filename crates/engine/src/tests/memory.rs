//! The memory an index takes, its limit, and the room a first index needs.

use super::support::*;
use crate::limit::STAGED_BYTES_PER_ENTRY;
use crate::*;
use index_core::WriterOptions;

/// Under Auto with no limit set, a first build that would not fit in the memory the process
/// has (`pretend_room`) is saved as it is built, as under a limit, and finds the same; with
/// room to spare, or when the room cannot be read, it is built staged and saved after, as
/// before.
#[test]
fn auto_saves_a_first_index_as_it_is_built_only_when_memory_is_short() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 6, 9, "ab");
    let queries = ["ab", "ab-3", "folder:", "size:>0", ""];
    let results = |e: &Engine| -> Vec<(String, Vec<PathBuf>)> {
        queries
            .iter()
            .map(|q| {
                let rows = e.search(q, Sort::default()).unwrap().rows(0, 10_000);
                (q.to_string(), rows.into_iter().map(|r| r.path).collect())
            })
            .collect()
    };
    let gib = 1u64 << 30;
    let mut want = None;
    // Plenty of room, then none: only the second saves as it builds.
    for (room, saves) in [(Some(16 * gib), false), (Some(0), true)] {
        let e = Engine::saved(vec![root.clone()], base.join(format!("store-{saves}")));
        assert_eq!(e.memory_settings().limit, MemoryLimit::Auto);
        e.pretend_room(room);
        e.index_now();
        let b = e
            .last_build_limit()
            .expect("Auto with a room bounds the build");
        assert_eq!(b.limit, room.unwrap() / 2);
        assert_eq!(b.per_entry, STAGED_BYTES_PER_ENTRY);
        assert_eq!(e.first_saves(), u64::from(saves));
        assert!(e.pager().is_some(), "follows the saved store");
        let got = results(&e);
        assert_eq!(&got, want.get_or_insert_with(|| got.clone()));
        // It follows changes.
        std::fs::write(root.join("d1").join("ab-new.txt"), b"x").unwrap();
        finds(&e, "ab-new", 1);
        std::fs::remove_file(root.join("d1").join("ab-new.txt")).unwrap();
        finds(&e, "ab-new", 0);
        e.shutdown();
    }
    // A set limit is the bound whatever the room.
    let set = Engine::saved(vec![root.clone()], base.join("store-set"));
    set.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Bytes(64 << 20),
        profile: Profile::Auto,
    })
    .unwrap();
    set.pretend_room(Some(0));
    set.index_now();
    let b = set.last_build_limit().unwrap();
    assert_eq!(
        (b.limit, b.per_entry),
        (64 << 20, ingest::BUILD_BYTES_PER_ENTRY)
    );
    assert_eq!(set.first_saves(), 0);
    set.shutdown();
}

#[test]
fn index_memory_reads_the_installed_index() {
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    assert_eq!(engine.index_memory(), None, "nothing is indexed yet");
    let base = Arc::new(bare_base());
    // Installing warms the snapshot (the shared name index and its own type-class table) on
    // a thread; warm it first so that what is measured here is what the engine reads,
    // whenever that thread runs.
    let mut fresh = Snapshot::new(base);
    fresh.warm();
    // Installing counts the folder totals before the snapshot is searchable.
    fresh.count_folder_sizes();
    let want = fresh.bytes().total() as u64;
    let _feed = engine.install_snapshot(fresh, WriterOptions::default());
    let m = engine.index_memory().expect("an index is installed");
    assert_eq!(m.total(), want);
    assert_eq!(m.entries, 1);
    if cfg!(any(target_os = "linux", windows)) {
        let p = crate::process_memory().expect("readable on this platform");
        assert!(p.private > 0 && p.resident > 0, "{p:?}");
        assert!((1..=p.resident).contains(&p.private_resident), "{p:?}");
    }
}

/// The benches that cannot call `tune_allocator` (index-core's) copy its settings from
/// testkit; the two must not drift.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn bench_allocator_settings_match_the_app() {
    assert_eq!(
        testkit::bench::APP_MMAP_THRESHOLD,
        crate::MMAP_THRESHOLD as usize
    );
    assert_eq!(testkit::bench::APP_ARENA_MAX, crate::ARENA_MAX);
}

#[test]
fn the_allocator_is_trimmed_only_once_what_it_keeps_grew_or_when_asked() {
    use crate::memory::trim_due;
    let mb = |n: u64| n << 20;
    assert!(
        !trim_due(mb(10), 0, mb(32), false),
        "little kept: nothing to give back"
    );
    assert!(trim_due(mb(32), 0, mb(32), false));
    // After a trim left 40 MB held, the next waits until 32 MB more are held...
    assert!(!trim_due(mb(71), mb(40), mb(32), false));
    assert!(trim_due(mb(72), mb(40), mb(32), false));
    // ...unless code that let go of memory asks (`ask_for_trim`): freed blocks glibc keeps
    // resident, though private bytes did not grow.
    assert!(trim_due(mb(40), mb(40), mb(32), true));
    assert!(
        !trim_due(u64::MAX - 1, u64::MAX - 1, mb(32), false),
        "no overflow"
    );
    // The trim itself returns, wherever it runs (a no-op off glibc).
    crate::trim_allocator();
    if cfg!(any(target_os = "linux", windows)) {
        assert!(crate::memory::private_now().is_some_and(|p| p > 0));
    }
}

#[test]
fn prefault_touches_the_index_and_runs_only_when_it_was_trimmed() {
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    assert_eq!(engine.prefault_now(false), 0, "nothing is indexed yet");
    assert!(!engine.prefault(), "nothing is indexed yet");
    let fresh = Snapshot::new(Arc::new(bare_base()));
    fresh.warm();
    let first: u64 = fresh
        .sections()
        .iter()
        .filter(|s| s.first())
        .map(|s| s.bytes() as u64)
        .sum();
    let all: u64 = fresh.sections().iter().map(|s| s.bytes() as u64).sum();
    let _feed = engine.install_snapshot(fresh, WriterOptions::default());
    assert_eq!(engine.prefault_now(true), first);
    assert_eq!(engine.prefault_now(false), all);
    assert!(first > 0 && all > first);
    // Whether the summon prefault starts depends on what the OS left resident; either way it
    // returns at once, and a second call while one runs starts nothing.
    if engine.prefault() {
        let _ = engine.prefault();
    }
    // The searches still answer as before.
    assert_eq!(engine.search("", Sort::default()).unwrap().count(), 1);
}

/// The Windows run (windows-planner-tiny-prefault): summoned with the touch in the
/// background, the first query 50-150 ms later took 4.7-5.6 ms against 0.9 ms once the touch
/// was done: its own page faults waited behind four threads faulting at full speed. The
/// touch now makes way while a search runs, for a bounded time.
#[test]
fn the_summon_touch_makes_way_for_searches_for_a_bounded_time() {
    let s = Snapshot::new(Arc::new(bare_base()));
    s.warm();
    let all: u64 = s.sections().iter().map(|x| x.bytes() as u64).sum();
    // A search that runs throughout: each thread waits out its allowance, then touches all.
    let t = Instant::now();
    assert_eq!(prefault::touch_yielding(&s, false, &|| true), all);
    assert!(t.elapsed() >= prefault::YIELD_AT_MOST, "{:?}", t.elapsed());
    // A search that ends sooner: the touch (microseconds for this index) waits for it.
    let ends = Duration::from_millis(60);
    let t = Instant::now();
    assert_eq!(
        prefault::touch_yielding(&s, false, &|| t.elapsed() < ends),
        all
    );
    assert!(t.elapsed() >= ends, "{:?}", t.elapsed());
    // No search: no wait.
    assert_eq!(prefault::touch_yielding(&s, false, &|| false), all);
}

#[test]
fn search_calls_count_as_busy_while_they_run_and_a_little_after() {
    let a = Activity::new();
    let long = Duration::from_secs(3600);
    assert!(!a.busy(long), "no search yet");
    {
        let _one = a.enter();
        let _nested = a.enter();
        assert!(a.busy(Duration::ZERO));
    }
    assert!(!a.busy(Duration::ZERO), "every call ended");
    assert!(a.busy(long), "one ended just now");
    // The engine's searches mark it.
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let _feed = engine.install_snapshot(
        Snapshot::new(Arc::new(bare_base())),
        WriterOptions::default(),
    );
    assert!(!engine.shared.searched.busy(long));
    let h = engine.search("r", Sort::default()).unwrap();
    assert_eq!(h.rows(0, 10).len(), 1);
    assert!(!engine.shared.searched.busy(Duration::ZERO));
    assert!(engine.shared.searched.busy(long));
}

#[test]
fn memory_settings_are_saved_and_read_back_by_the_next_engine() {
    let base = testkit::TempDir::new();
    let store = base.join("index");
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let e = Engine::saved(vec![root.clone()], store.clone());
    assert_eq!(e.memory_settings(), MemorySettings::default());
    assert_eq!(e.memory_settings_error(), None);
    assert_eq!(e.index_disk_use(), None, "nothing saved yet");
    let gen = e.generation();
    let chosen = MemorySettings {
        limit: MemoryLimit::Bytes(1 << 30),
        profile: Profile::Packed,
    };
    e.set_memory_settings(chosen).unwrap();
    assert_eq!(e.memory_settings(), chosen);
    assert_eq!(
        e.profile_in_use(),
        Profile::Auto,
        "a new profile waits for the next opening"
    );
    assert_ne!(
        e.generation(),
        gen,
        "a client re-reads on a change of generation"
    );
    let small = MemorySettings {
        limit: MemoryLimit::Bytes(1 << 20),
        ..chosen
    };
    assert!(e.set_memory_settings(small).is_err());
    assert_eq!(
        e.memory_settings(),
        chosen,
        "a refused limit changes nothing"
    );
    assert_eq!(
        e.settings(),
        IndexSettings::default(),
        "the indexing settings are apart"
    );
    e.shutdown();
    drop(e);

    let e = Engine::saved(vec![root.clone()], store.clone());
    assert_eq!(e.memory_settings(), chosen);
    assert_eq!(
        e.profile_in_use(),
        Profile::Packed,
        "and is in use after it"
    );
    e.shutdown();
    drop(e);

    // A file that cannot be read: the defaults, why, and a set replaces it.
    std::fs::write(memory_settings_path(&store), "profile = huge\n").unwrap();
    let e = Engine::saved(vec![root], store.clone());
    assert_eq!(e.memory_settings(), MemorySettings::default());
    assert!(e.memory_settings_error().is_some());
    e.set_memory_settings(MemorySettings::default()).unwrap();
    assert_eq!(e.memory_settings_error(), None);
    assert_eq!(
        MemorySettings::load(&memory_settings_path(&store)).unwrap(),
        MemorySettings::default()
    );
    e.shutdown();
}

#[test]
fn rows_on_disk_open_from_the_save_and_answer_as_in_memory() {
    let base = testkit::TempDir::new();
    let store = base.join("index");
    let root = base.join("root");
    fill(&root, 3, 40, "rod-");
    let listing = |e: &Engine| {
        let h = e.search("rod", Sort::default()).unwrap();
        let rows: Vec<PathBuf> = h.rows(0, 10_000).into_iter().map(|r| r.path).collect();
        (h.count(), rows)
    };
    let e = Engine::saved(vec![root.clone()], store.clone());
    e.index_now();
    let in_memory = listing(&e);
    assert!(in_memory.0 > 0);
    assert_eq!(
        e.pager().unwrap().stats().misses,
        0,
        "a fresh build stays in RAM"
    );
    e.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Bytes(64 << 20),
        profile: Profile::RowsOnDisk,
    })
    .unwrap();
    e.shutdown();
    drop(e);

    let e = Engine::saved(vec![root], store.clone());
    e.index_now();
    let pager = e.pager().expect("opened from the save");
    assert_eq!(pager.budget().limit(), Some(64 << 20));
    assert_eq!(listing(&e), in_memory);
    let s = pager.stats();
    assert!(s.misses > 0 && !s.damaged, "{s:?}");
    // A new limit applies to the open index at once; with none set, what the machine has room
    // for.
    e.pretend_room(Some(12 << 30));
    e.pretend_total_memory(Some(16 << 30));
    e.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::RowsOnDisk,
    })
    .unwrap();
    assert_eq!(pager.budget().limit(), Some(6 << 30));
    assert_eq!(e.first_options().spill_over, index_core::SPILL_OVER);
    assert_eq!(e.first_options().names_over, None);
    // Under a limit, a first index spills past the budget's build grant, and compresses its
    // names once they alone pass the limit.
    e.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Bytes(1 << 30),
        profile: Profile::RowsOnDisk,
    })
    .unwrap();
    assert_eq!(e.first_options().spill_over, 256 << 20);
    assert_eq!(e.first_options().names_over, Some(1 << 30));
    // RowsOnDisk pages the rows whatever their size.
    assert_eq!(e.first_options().rows_over.map(|r| r.0), Some(0));
    // The spill file and the save's scratch go beside the saved index when the temporary
    // folder is held in memory; an index kept in memory only has nowhere else.
    assert_eq!(e.first_options().scratch_on_disk, Some(store.clone()));
    assert_eq!(
        Engine::new(vec![base.to_path_buf()])
            .first_options()
            .scratch_on_disk,
        None
    );
    e.shutdown();
}

#[test]
fn index_disk_use_counts_the_save_folder() {
    let base = testkit::TempDir::new();
    let store = base.join("index");
    let root = base.join("root");
    fill(&root, 3, 4, "du-");
    let e = Engine::saved(vec![root], store.clone());
    e.index_now();
    let used = e.index_disk_use().expect("the index is saved");
    let want: u64 = std::fs::read_dir(&store)
        .unwrap()
        .map(|f| f.unwrap().metadata().unwrap().len())
        .sum();
    assert!(used > 0);
    assert_eq!(used, want);
    assert_eq!(Engine::new(vec![base.to_path_buf()]).index_disk_use(), None);
    e.shutdown();
}

#[test]
fn a_hard_drive_holds_the_index_in_ram_and_reads_nothing_at_search() {
    let base = testkit::TempDir::new();
    let store = base.join("index");
    let root = base.join("root");
    fill(&root, 3, 40, "hdd-");
    let listing = |e: &Engine| {
        let h = e.search("hdd", Sort::default()).unwrap();
        let rows: Vec<PathBuf> = h.rows(0, 10_000).into_iter().map(|r| r.path).collect();
        (h.count(), rows, format!("{:?}", h.type_counts()))
    };
    let e = Engine::saved(vec![root.clone()], store.clone());
    e.index_now();
    let in_memory = listing(&e);
    assert!(in_memory.0 > 0);
    assert_eq!(e.hard_drive_need(), None, "not on a hard drive");
    e.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Bytes(64 << 20),
        profile: Profile::Tiny,
    })
    .unwrap();
    e.shutdown();
    drop(e);

    // A saved Tiny, and a limit the index is far under: opened whole, read front to back.
    let e = Engine::saved(vec![root], store);
    e.pretend_slow_drive(Some(crate::SlowDrive::HardDrive));
    e.index_now();
    assert!(e.on_slow_drive());
    let pager = e.pager().expect("opened from the save");
    assert_eq!(listing(&e), in_memory);
    assert_eq!(pager.stats().misses, 0, "no search reads the index's pages");
    let need = e.hard_drive_need().expect("on a hard drive");
    assert!(need.floor <= need.full && need.full > 0, "{need:?}");
    assert!(
        e.tiny_problem().is_some_and(|p| p.contains("hard drive")),
        "a saved Tiny acts as Auto there"
    );
    e.shutdown();
}

/// On a network drive no setting has the index read from there: it may go at any time. What
/// is saved stops with it, and a search does not.
#[test]
fn a_network_drive_is_not_read_at_search() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("index"));
    fill(&root, 3, 40, "net-");
    for profile in [Profile::RowsOnDisk, Profile::Tiny] {
        let e = Engine::saved(vec![root.clone()], store.clone());
        e.set_memory_settings(MemorySettings {
            limit: MemoryLimit::Bytes(64 << 20),
            profile,
        })
        .unwrap();
        e.pretend_slow_drive(Some(crate::SlowDrive::Network));
        // Made the first time, then opened from the save.
        e.index_now();
        let pager = e.pager().expect("opened from the save");
        // Windows moves no folder that has open files in it.
        if cfg!(unix) {
            std::fs::rename(&store, base.join("away")).unwrap();
        }
        let h = e.search("net", Sort::default()).unwrap();
        assert!(h.count() > 0 && h.rows(0, 10_000).len() as u64 == h.count());
        assert_eq!(pager.stats().misses, 0);
        assert!(!pager.damaged() && !e.uses_tiny());
        if cfg!(unix) {
            std::fs::rename(base.join("away"), &store).unwrap();
        }
        e.shutdown();
    }
}

/// The tiny file is chosen and the drive is too small for it: the one walk ends in the saved
/// index where that fits, in memory where nothing does (saying so), and with the reason when
/// memory is too short as well. Nothing is left on the drive by what was not kept.
#[test]
fn a_first_index_ends_where_the_drive_and_the_memory_have_room() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 5, 20, "room");
    let found = |e: &Engine| e.search("room-2", Sort::default()).unwrap().count();

    // 15 KB beside the reserve: the store takes some 7, the tiny file 25.
    let store = base.join("saved");
    let e = on_a_drive_with(20_000, &root, &store, Profile::Tiny);
    e.index_now();
    assert_eq!((e.first_saves(), found(&e)), (1, 20));
    assert_eq!(unsaved_of(&e), None);
    assert!(!e.uses_tiny());
    assert!(!store.join(tiny::FILE).exists());
    e.shutdown();

    for profile in [Profile::Tiny, Profile::Auto] {
        let store = base.join(format!("memory-{}", profile.key()));
        let e = on_a_drive_with(1000, &root, &store, profile);
        e.index_now();
        assert_eq!((e.first_saves(), found(&e)), (0, 20));
        let why = unsaved_of(&e).expect("it says that nothing is saved");
        assert!(why.contains("not enough free space"), "{why}");
        assert_eq!(index_files(&store), Vec::<String>::new());
        e.shutdown();
    }

    let store = base.join("nowhere");
    let e = on_a_drive_with(1000, &root, &store, Profile::Tiny);
    e.pretend_room(Some(0));
    e.index_now();
    match e.status() {
        Status::Failed(why) => assert!(
            why.contains("not enough free space") && why.contains("memory is too short"),
            "{why}"
        ),
        s => panic!("{s:?}"),
    }
    assert_eq!(index_files(&store), Vec::<String>::new());
    e.shutdown();
}

/// Indexing again after a failure is for one that left nothing: a failed rebuild leaves an
/// index that is searched and followed, whose writer has the save folder.
#[test]
fn only_an_engine_with_nothing_installed_indexes_again() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 5, 20, "again");
    for (i, profile) in [Profile::Auto, Profile::Tiny].into_iter().enumerate() {
        let store = base.join(format!("live-{i}"));
        let e = on_a_drive_with(1 << 40, &root, &store, profile);
        assert!(!e.index_if_stopped(), "nothing failed yet");
        e.index_now();
        assert_eq!(e.uses_tiny(), profile == Profile::Tiny);
        assert!(e.report(None, Status::Failed("a rebuild failed".into())));
        let installs = e.shared.installs.load(Ordering::SeqCst);
        assert!(!e.index_if_stopped());
        assert_eq!(e.shared.installs.load(Ordering::SeqCst), installs);
        finds(&e, "again-2", 20);
        e.shutdown();
    }

    let e = on_a_drive_with(1000, &root, &base.join("nowhere"), Profile::Tiny);
    e.pretend_room(Some(0));
    e.index_now();
    assert!(matches!(e.status(), Status::Failed(_)), "{:?}", e.status());
    e.pretend_free_space(None);
    assert!(e.index_if_stopped());
    finds(&e, "again-2", 20);
    e.shutdown();
}

/// The need Settings asks for is the full index's, whatever form it is held in now: paged rows
/// count 0 bytes and packed parts less, so it is measured from the plain form.
#[test]
fn a_hard_drive_needs_the_same_whatever_form_the_index_is_in() {
    let base = testkit::TempDir::new();
    let store = base.join("index");
    let root = base.join("root");
    fill(&root, 3, 40, "need-");
    let e = Engine::saved(vec![root.clone()], store.clone());
    e.index_now();
    e.shutdown();
    drop(e);
    let mut needs = Vec::new();
    for profile in [Profile::Full, Profile::Packed, Profile::RowsOnDisk] {
        let e = Engine::saved(vec![root.clone()], store.clone());
        e.set_memory_settings(MemorySettings {
            limit: MemoryLimit::Bytes(64 << 20),
            profile,
        })
        .unwrap();
        e.pretend_slow_drive(Some(crate::SlowDrive::HardDrive));
        e.index_now();
        let s = e.pin().unwrap();
        match profile {
            Profile::Packed => assert!(s.base().is_packed()),
            Profile::RowsOnDisk => {
                let _ = e.search("need", Sort::default()).unwrap().rows(0, 100);
                assert!(
                    e.pager().unwrap().stats().misses > 0,
                    "the rows are on disk"
                );
            }
            _ => {}
        }
        assert!(e.hard_drive_need().is_some(), "on a hard drive");
        // Without the changes since the build, which are not the form's: the index keeps the
        // times of the folders above the root, and any other program moves that of `/tmp`.
        let plain = crate::IndexMemory {
            changes: 0,
            ..crate::IndexMemory::plain_of(&s)
        };
        needs.push((
            profile,
            crate::HardDriveNeed::of(&plain, crate::SlowDrive::HardDrive),
        ));
        e.shutdown();
    }
    assert!(needs.iter().all(|n| n.1 == needs[0].1), "{needs:?}");
}
