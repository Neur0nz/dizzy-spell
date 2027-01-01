//! The tiny profile: searching the file on disk.

use super::support::*;
use crate::*;

/// A tiny file found damaged while it catches up is built again once the catch-up is in.
#[test]
fn a_tiny_file_found_damaged_during_its_catch_up_is_built_again() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 4, "td");
    let open = || {
        let app = Engine::saved(vec![root.clone()], store.clone());
        app.set_memory_settings(MemorySettings {
            limit: MemoryLimit::Auto,
            profile: Profile::Tiny,
        })
        .unwrap();
        app
    };
    let app = open();
    app.index_now();
    wait_tiny(&app);
    app.shutdown();
    drop(app);
    let app = open();
    *app.shared.damaged.lock().unwrap() = Some("found while catching up".into());
    app.index_now();
    wait_until(&app, "the damaged file is let go of", || {
        app.shared.damaged.lock().unwrap().is_none()
    });
    wait_until(&app, "the new index is installed", || {
        app.shared.installs.load(Ordering::SeqCst) >= 2
    });
    // Its own file is written once it is in.
    wait_tiny(&app);
    finds(&app, "td-", 12);
    app.shutdown();
}

/// A catch-up under the tiny profile returns once searches see what it found, whatever else
/// counts an event meanwhile.
#[test]
fn a_tiny_catch_up_is_seen_when_it_returns() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 4, "ts");
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    })
    .unwrap();
    app.index_now();
    wait_tiny(&app);
    app.shutdown();
    drop(app);
    for i in 0..20u64 {
        std::fs::write(root.join(format!("new-{i}.txt")), b"x").unwrap();
        let app = Engine::saved(vec![root.clone()], store.clone());
        let done = AtomicBool::new(false);
        let n = std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    app.shared.bump();
                    std::thread::yield_now();
                }
            });
            app.index_now();
            let n = app.search("new-", Sort::default()).unwrap().count();
            done.store(true, Ordering::Relaxed);
            n
        });
        assert!(app.uses_tiny());
        assert_eq!(n, i + 1);
        app.shutdown();
    }
}

/// A search of the tiny file is current until the file's changes are, or an index in memory
/// takes its place; one of that index then is, though the tiny file's view is still held.
#[test]
fn a_tiny_search_is_current_until_an_index_replaces_it() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 4, "tc");
    let app = Engine::saved(vec![root.clone()], store.clone());
    let kept_as = |profile| MemorySettings {
        limit: MemoryLimit::Auto,
        profile,
    };
    app.set_memory_settings(kept_as(Profile::Tiny)).unwrap();
    app.index_now();
    wait_tiny(&app);
    wait_status(&app, |s| matches!(s, Status::Ready { .. }));
    // Asked again should the file's view move on between the two.
    let current = || {
        let mut h = None;
        wait_until(&app, "a new search is current", || {
            let new = h.insert(app.search("tc-", Sort::default()).unwrap());
            app.is_current(new)
        });
        h.unwrap()
    };
    let before = current();
    std::fs::write(root.join("tc-new.txt"), b"x").unwrap();
    finds(&app, "tc-", 13);
    assert!(!app.is_current(&before), "a file came");

    let tiny = current();
    app.set_memory_settings(kept_as(Profile::Full)).unwrap();
    app.rebuild_index().unwrap();
    assert!(!app.uses_tiny());
    assert!(app.tiny().is_some(), "the file's view is still held");
    assert!(!app.is_current(&tiny), "an index was installed");
    current();
    app.shutdown();
}

/// The tiny file cannot be opened once the writer has ended: the engine goes on from the saved
/// index, following changes, and the next start tries the file again.
#[test]
fn a_switch_to_the_tiny_file_that_fails_late_goes_on_following() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 4, "tl");
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    app.shutdown();
    drop(app);

    let app = Engine::saved(vec![root.clone()], store.clone());
    app.shared.tiny_unreadable.store(true, Ordering::SeqCst);
    let tiny = |limit| MemorySettings {
        limit,
        profile: Profile::Tiny,
    };
    app.set_memory_settings(tiny(MemoryLimit::Auto)).unwrap();
    app.index_now();
    wait_until(&app, "the tiny file fails", || app.tiny_problem().is_some());
    std::fs::write(root.join("after-the-failure.txt"), b"x").unwrap();
    finds(&app, "after-the-failure", 1);
    finds(&app, "tl-", 12);
    wait_status(&app, |s| matches!(s, Status::Ready { .. }));
    assert!(!app.uses_tiny());
    assert!(app.tiny_problem().unwrap().contains("read back"));
    assert!(!store.join("tiny").exists());
    app.shutdown();
    drop(app);

    // The next start tries again, and its searches read the file.
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(tiny(MemoryLimit::Auto)).unwrap();
    app.index_now();
    wait_tiny(&app);
    finds(&app, "after-the-failure", 1);
    app.shutdown();
}

/// A slow window of rows under the tiny profile tells how far it has read; a count does not.
#[test]
fn a_tiny_search_tells_its_progress() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 10, 400, "tp");
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    })
    .unwrap();
    app.index_now();
    wait_tiny(&app);
    // No name to look for and nothing that large: the window reads every row.
    let by_path = Sort {
        by: SortBy::Path,
        descending: false,
    };
    let h = app.search("size:>1tb", by_path).unwrap();
    assert_eq!(h.count(), 0);
    assert_eq!(h.progress(), None);
    assert!(h.rows(0, 10).is_empty());
    assert!(h.progress().is_some());
    app.shutdown();
}

/// A start from the tiny file catches up by walking the roots and comparing each folder's
/// listing with the file on the walk's own threads: the folders that did not change are not
/// sent, and what changed while the app was closed, at any depth and whatever the folders'
/// times say, is found as a fresh index finds it.
#[test]
fn a_start_from_the_tiny_file_sends_only_the_folders_that_changed() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    let mut folders = 1;
    for a in 0..4 {
        for b in 0..4 {
            for c in 0..3 {
                let dir = root.join(format!("a{a}/b{b}/c{c}"));
                std::fs::create_dir_all(&dir).unwrap();
                for n in 0..5 {
                    std::fs::write(dir.join(format!("f-{a}-{b}-{c}-{n}.txt")), b"x").unwrap();
                }
                folders += 1;
            }
            folders += 1;
        }
        folders += 1;
    }
    // Folder times set, not left to the clock: a change within the second of the build
    // would leave its folder's time as it was, and one after it would not.
    let set_time = |dir: &Path, secs: u64| {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(secs);
        std::fs::File::open(dir).unwrap().set_modified(t).unwrap();
    };
    let mut dirs = vec![root.clone()];
    let mut i = 0;
    while i < dirs.len() {
        for e in std::fs::read_dir(&dirs[i]).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                dirs.push(e.path());
            }
        }
        i += 1;
    }
    for d in &dirs {
        set_time(d, 1_600_000_000);
    }
    let tiny = MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    };
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(tiny).unwrap();
    app.index_now();
    wait_tiny(&app);
    wait_status(&app, |s| matches!(s, Status::Ready { .. }));
    app.shutdown();
    drop(app);

    // Changed while the app was closed: deep and shallow, a file changed in place (its folder's
    // time stays), folders gone, renamed and new.
    std::fs::write(root.join("a1/b2/c0/deep-new.txt"), b"1").unwrap();
    std::fs::write(root.join("a2/b1/c1/f-2-1-1-0.txt"), b"longer than before").unwrap();
    std::fs::remove_file(root.join("a3/b3/c2/f-3-3-2-4.txt")).unwrap();
    std::fs::remove_dir_all(root.join("a0/b1")).unwrap();
    std::fs::rename(root.join("a2/b3"), root.join("a2/b3-renamed")).unwrap();
    std::fs::create_dir_all(root.join("a3/new-folder/inner")).unwrap();
    std::fs::write(root.join("a3/new-folder/inner/x-new.txt"), b"1").unwrap();
    // The folders whose entries changed, as the clock would have it a second later: their
    // parents' listings differ, and their own are still compared.
    for d in ["", "a0", "a2", "a3", "a1/b2/c0", "a3/b3/c2"] {
        set_time(&root.join(d), 1_600_000_100);
    }

    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(tiny).unwrap();
    app.index_now();
    assert!(app.uses_tiny(), "{:?}", app.status());
    wait_status(&app, |s| matches!(s, Status::Ready { .. }));
    let report = app.catch_up_report().expect("a catch-up ran");
    assert!(
        report.same_as_file > folders / 2 && report.same_as_file < folders,
        "{report:?} of {folders}"
    );
    let fresh = Engine::new(vec![root.clone()]);
    fresh.index_now();
    let answers = |e: &Engine| {
        let mut out = Vec::new();
        for q in [
            "f-",
            "deep-new",
            "x-new",
            "b3",
            "renamed",
            "inner",
            "c2",
            "f-2-1-1-0",
            "f-3-3-2-4",
            "a0",
            "b1",
        ] {
            // Not by size: the tiny profile keeps no folder totals.
            for by in [SortBy::Name, SortBy::Path, SortBy::Type] {
                let h = e
                    .search(
                        q,
                        Sort {
                            by,
                            descending: false,
                        },
                    )
                    .unwrap();
                let rows: Vec<(PathBuf, bool, u64)> = h
                    .rows(0, 10_000)
                    .into_iter()
                    .map(|r| (r.path, r.is_dir, if r.is_dir { 0 } else { r.size }))
                    .collect();
                out.push((q, by, h.count(), rows));
            }
        }
        out
    };
    let (got, want) = (answers(&app), answers(&fresh));
    for (g, w) in got.iter().zip(&want) {
        assert_eq!(g, w);
    }
    assert_eq!(app.search("deep-new", Sort::default()).unwrap().count(), 1);
    // Followed after such a start too.
    std::fs::write(root.join("a1/b1/c1/after-start.txt"), b"1").unwrap();
    finds(&app, "after-start", 1);
    app.shutdown();
    fresh.shutdown();
}

/// With nothing chosen, an index that cannot fit the machine's memory however it is laid out
/// goes straight into the tiny file, and the next start opens that.
#[test]
fn auto_writes_a_first_index_too_large_for_the_machine_as_the_tiny_file() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 5, 20, "machine");
    for start in 0..2 {
        let e = on_a_drive_with(1 << 40, &root, &store, Profile::Auto);
        e.pretend_total_memory(Some(1000));
        e.index_now();
        assert!(e.uses_tiny(), "start {start}: {:?}", e.status());
        assert_eq!(e.search("machine-3", Sort::default()).unwrap().count(), 20);
        e.shutdown();
    }
    // An index only the tiny file holds is over the limit of any machine.
    assert!(tiny::over_limit(Some(tiny::ONLY), 1, 1 << 50));
    assert!(tiny::over_limit(Some(tiny::ONLY), 200_000_000, 1 << 50));
}

/// Changes over the tiny file that no longer fit the drive are told as not saved, and still
/// found.
#[test]
fn a_full_drive_under_the_tiny_file_is_told() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 5, 20, "full");
    let e = on_a_drive_with(1 << 40, &root, &store, Profile::Tiny);
    e.index_now();
    assert!(e.uses_tiny());
    assert_eq!(unsaved_of(&e), None);
    e.pretend_free_space(Some(Arc::new(|_: &Path| Some(1000))));
    std::fs::write(root.join("d1").join("later.txt"), b"1").unwrap();
    finds(&e, "later", 1);
    e.tiny_rewrite_soon();
    let s = wait_status(&e, |s| {
        matches!(
            s,
            Status::Ready {
                unsaved: Some(_),
                ..
            }
        )
    });
    assert!(format!("{s:?}").contains("not enough free space"), "{s:?}");
    assert_eq!(index_files(&store), [tiny::FILE]);
    finds(&e, "later", 1);

    // Built again into a store, it is saved: what the tiny file could not take is past.
    e.pretend_free_space(None);
    e.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Full,
    })
    .unwrap();
    assert!(unsaved_of(&e).is_some());
    e.rebuild_index().unwrap();
    assert!(!e.uses_tiny());
    assert_eq!(unsaved_of(&e), None);
    finds(&e, "later", 1);
    e.shutdown();
}

/// A one-shot reader answers from the tiny file, not from the store beside it, which stopped
/// following the disk; and it takes nothing from the app that has the file open.
#[test]
fn a_reader_answers_from_the_tiny_file() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 10, "seen");
    let found = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();
    let reader = |roots: &Path| Engine::saved(vec![roots.to_path_buf()], store.clone());
    let app = reader(&root);
    app.index_now();
    app.shutdown();
    drop(app);
    let saved: Vec<_> = std::fs::read_dir(&store).unwrap().flatten().collect();
    let keep = base.join("before");
    std::fs::create_dir(&keep).unwrap();
    for f in &saved {
        std::fs::copy(f.path(), keep.join(f.file_name())).unwrap();
    }

    std::fs::write(root.join("later-one.txt"), b"1").unwrap();
    let app = reader(&root);
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    })
    .unwrap();
    app.index_now();
    wait_tiny(&app);
    // The old store beside the file, as a drive or a crash may leave it.
    for f in &saved {
        let to = store.join(f.file_name());
        if !to.exists() {
            std::fs::copy(keep.join(f.file_name()), to).unwrap();
        }
    }
    // Not in the save: neither answers with it, so neither walked.
    std::fs::write(root.join("unsaved.txt"), b"1").unwrap();
    for read in [Engine::index_once, |e: &Engine| e.read_save().unwrap()] {
        let e = reader(&root);
        read(&e);
        assert!(
            matches!(e.status(), Status::ReadOnly(_)),
            "{:?}",
            e.status()
        );
        assert!(e.uses_tiny());
        assert_eq!([found(&e, "later-one"), found(&e, "unsaved")], [1, 0]);
        assert_eq!(found(&e, "seen"), found(&app, "seen"));
    }
    // Other folders are walked, as with a store of others.
    let other = reader(&root.join("d1"));
    other.index_once();
    assert!(!other.uses_tiny());
    assert!(other.read_save().is_err());
    app.shutdown();
    drop(app);

    for f in ["tiny", "tiny.b"] {
        if store.join(f).exists() {
            std::fs::write(store.join(f), b"no index").unwrap();
        }
    }
    let e = reader(&root);
    e.index_once();
    assert!(matches!(e.status(), Status::Failed(_)), "{:?}", e.status());
    assert_eq!(found(&e, "seen"), 0);
}

/// With the tiny profile and nothing saved, the first index is walked straight into the tiny
/// file: no index is held in memory, searches answer as an index held whole, changes are
/// followed, and the next start opens the file.
#[test]
fn the_tiny_profile_writes_a_first_index_straight_into_its_file() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 5, 20, "first");
    let full = Engine::new(vec![root.clone()]);
    full.index_now();
    let queries = ["first", "first-2", "d3", "first-4-19", "nothing-here"];
    let sorts = [
        Sort::default(),
        Sort {
            by: SortBy::Path,
            descending: false,
        },
    ];
    let answers = |e: &Engine| -> Vec<(u64, Vec<PathBuf>)> {
        let mut out = Vec::new();
        for q in queries {
            for s in sorts {
                let h = e.search(q, s).unwrap();
                out.push((
                    h.count(),
                    h.rows(0, 50).into_iter().map(|r| r.path).collect(),
                ));
            }
        }
        out
    };
    let want = answers(&full);
    full.shutdown();

    let tiny_settings = MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    };
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(tiny_settings).unwrap();
    app.index_now();
    assert!(
        app.uses_tiny(),
        "{:?} {:?}",
        app.status(),
        app.tiny_problem()
    );
    assert!(app.pin().is_none());
    assert!(store.join("tiny").exists());
    assert_eq!(answers(&app), want);
    std::fs::write(root.join("d1").join("later-one.txt"), b"1").unwrap();
    let found = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();
    finds(&app, "later-one", 1);
    // A search typed past stops: nothing, a count of 0 not kept; the next one answers.
    let h = app.search("first", Sort::default()).unwrap();
    h.cancel();
    assert!(h.cancelled());
    assert!(h.rows(0, 50).is_empty());
    assert_eq!(h.count(), 0);
    assert_eq!(answers(&app)[0].1.len(), want[0].1.len());
    app.shutdown();
    drop(app);

    let again = Engine::saved(vec![root.clone()], store.clone());
    again.set_memory_settings(tiny_settings).unwrap();
    again.index_now();
    assert!(again.uses_tiny());
    assert_eq!(found(&again, "later-one"), 1);
    assert_eq!(found(&again, "first-4-19"), 1);
    again.shutdown();
    drop(again);

    // A file written under other walk settings is not this index: with "d1" left out, a
    // start does not take it up (it would hold d1's files), and walks again.
    let skipping = Engine::saved(vec![root.clone()], store.clone());
    let mut skip = skipping.settings();
    skip.skip_names = vec!["d1".into()];
    skipping.set_settings(skip).unwrap();
    // What a start compares: the walk settings are part of the file's identity, and a file
    // written for settings since replaced matches none.
    let gen = skipping.settings_gen();
    let now = skipping.tiny_identity(AttrSet::EMPTY, gen);
    assert_ne!(now, skipping.tiny_identity(AttrSet::EMPTY, gen + 1));
    skipping.set_settings(IndexSettings::default()).unwrap();
    let before = skipping.tiny_identity(AttrSet::EMPTY, skipping.settings_gen());
    assert_ne!(now, before, "leaving d1 out is another index");
    let mut skip = skipping.settings();
    skip.skip_names = vec!["d1".into()];
    skipping.set_settings(skip).unwrap();
    assert_eq!(
        skipping.tiny_identity(AttrSet::EMPTY, skipping.settings_gen()),
        now
    );
    skipping.index_now();
    assert!(skipping.uses_tiny());
    assert_eq!(found(&skipping, "later-one"), 0);
    assert_eq!(found(&skipping, "first-4-19"), 1);
    skipping.shutdown();
    drop(skipping);

    // The store takes over under another profile, and retires the tiny file: a later start
    // under the tiny profile cannot take up a file older than the store.
    let full2 = Engine::saved(vec![root.clone()], store.clone());
    full2.set_settings(IndexSettings::default()).unwrap();
    full2
        .set_memory_settings(MemorySettings {
            limit: MemoryLimit::Auto,
            profile: Profile::Full,
        })
        .unwrap();
    full2.index_now();
    assert!(!full2.uses_tiny());
    assert_eq!(found(&full2, "later-one"), 1);
    assert!(!store.join("tiny").exists() && !store.join("tiny.b").exists());
    full2.shutdown();
    drop(full2);

    // Under Auto, a tiny file is taken up only for an index that cannot fit: with a limit
    // it fits in easily, the store opens and the file is retired.
    let tiny_again = Engine::saved(vec![root.clone()], store.clone());
    tiny_again.set_memory_settings(tiny_settings).unwrap();
    tiny_again.index_now();
    wait_tiny(&tiny_again);
    tiny_again.shutdown();
    drop(tiny_again);
    assert!(store.join("tiny").exists() || store.join("tiny.b").exists());
    let auto = Engine::saved(vec![root.clone()], store.clone());
    auto.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Bytes(1 << 30),
        profile: Profile::Auto,
    })
    .unwrap();
    auto.index_now();
    assert!(!auto.uses_tiny(), "{:?}", auto.status());
    assert!(!store.join("tiny").exists() && !store.join("tiny.b").exists());
    assert_eq!(found(&auto, "first-4-19"), 1);
    auto.shutdown();
}

/// When Auto takes the tiny profile for an index that does not fit, it records what the index
/// needed, and later starts weigh the file by that need. Under the same limit a restart starts
/// from the file, without opening the store, whatever the file's entry count: a rate per entry
/// said a folder-heavy 20M index (25-27 B an entry) fits 450 MiB, so every start opened the
/// store over the limit and wrote the file again. Under a limit the need fits, the store opens
/// and the file and its record are retired.
#[test]
fn auto_starts_from_the_tiny_file_by_the_need_it_recorded() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 4, 20, "need");
    let auto = |limit: u64| MemorySettings {
        limit: MemoryLimit::Bytes(limit),
        profile: Profile::Auto,
    };
    let found = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();
    let first = Engine::saved(vec![root.clone()], store.clone());
    first.index_now();
    first.shutdown();
    drop(first);

    // Taken: the index (pretended) cannot fit 64 MiB.
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.pretend_index_bytes(Some(1 << 40));
    app.set_memory_settings(auto(64 << 20)).unwrap();
    app.index_now();
    wait_tiny(&app);
    let recorded = std::fs::read_to_string(store.join(tiny::NEED)).expect("the need is recorded");
    let bytes: u64 = recorded.split_whitespace().next().unwrap().parse().unwrap();
    assert!(bytes >= 1 << 40, "{recorded}");
    app.shutdown();
    drop(app);
    let written = std::fs::metadata(store.join(tiny::FILE))
        .unwrap()
        .modified()
        .unwrap();

    // The same limit: the start takes the file, measuring nothing (no pretence now).
    let again = Engine::saved(vec![root.clone()], store.clone());
    again.set_memory_settings(auto(64 << 20)).unwrap();
    again.index_now();
    assert!(again.uses_tiny(), "{:?}", again.status());
    assert_eq!(found(&again, "need-2-7"), 1);
    again.shutdown();
    drop(again);
    assert_eq!(
        std::fs::metadata(store.join(tiny::FILE))
            .unwrap()
            .modified()
            .unwrap(),
        written,
        "the file was not written again"
    );

    // A limit the recorded need fits: the store opens and the file goes with its record.
    let roomy = Engine::saved(vec![root.clone()], store.clone());
    roomy.set_memory_settings(auto(4 << 40)).unwrap();
    roomy.index_now();
    assert!(!roomy.uses_tiny(), "{:?}", roomy.status());
    assert!(!store.join(tiny::FILE).exists() && !store.join(tiny::NEED).exists());
    assert_eq!(found(&roomy, "need-2-7"), 1);
    roomy.shutdown();
}

/// Under Auto a tiny file is weighed by the need recorded with it, scaled to its entries, and
/// without a record (written by the tiny profile) by the least any index needs per entry: a
/// file of 60M entries is taken under 450 MiB without opening the store, one of 20M is not.
#[test]
fn auto_weighs_a_tiny_file_by_its_need_or_the_least_per_entry() {
    let mib = |m: u64| m << 20;
    let need = tiny::Need {
        bytes: 533_400_000 + index_core::MIN_CACHE,
        rows: 20_000_000,
    };
    assert!(tiny::over_limit(Some(need), 20_000_000, mib(450)));
    assert!(!tiny::over_limit(Some(need), 15_000_000, mib(450)));
    assert!(!tiny::over_limit(Some(need), 20_000_000, mib(600)));
    assert!(!tiny::over_limit(None, 20_000_000, mib(450)));
    assert!(tiny::over_limit(None, 60_000_000, mib(450)));
}

/// With the tiny profile, a saved index switches to the tiny file once it has caught up:
/// searches answer as the full index did, the in-memory index is let go, and a restart picks
/// up changes made meanwhile. On a hard drive the profile is refused and the index stays.
#[test]
fn the_tiny_profile_searches_its_file_and_follows_changes() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 6, 25, "item");
    std::fs::write(root.join("d1").join("Résumé final.pdf"), b"cv").unwrap();
    let queries = [
        "item",
        "item-3",
        "résumé",
        "resume",
        "ext:pdf",
        "d2",
        "item-1-2",
        "zzz-nothing",
        "item-?-1*",
        "regex:^item-[23]",
        "case:Résumé",
        "ww:final",
        "!*-2 item",
    ];
    let sorts = [
        Sort::default(),
        Sort {
            by: SortBy::Path,
            descending: true,
        },
        Sort {
            by: SortBy::Size,
            descending: false,
        },
    ];
    let answers = |e: &Engine| -> Vec<(u64, Vec<PathBuf>)> {
        let mut out = Vec::new();
        for q in queries {
            for s in sorts {
                let h = e.search(q, s).unwrap();
                let rows: Vec<PathBuf> = h.rows(2, 40).into_iter().map(|r| r.path).collect();
                out.push((h.count(), rows));
            }
            let h = e.search(q, Sort::default()).unwrap();
            let t = h.type_counts();
            out.push((t.all, Vec::new()));
            out.push((
                t.folders + t.code + t.documents + t.images + t.other,
                Vec::new(),
            ));
            out.push((t.documents, Vec::new()));
        }
        out
    };

    let full = Engine::saved(vec![root.clone()], store.clone());
    full.index_now();
    let want = answers(&full);
    full.shutdown();
    drop(full);

    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    })
    .unwrap();
    app.index_now();
    wait_tiny(&app);
    assert!(
        app.uses_tiny(),
        "{:?} {:?}",
        app.status(),
        app.tiny_problem()
    );
    assert!(app.pin().is_none(), "the in-memory index is let go");
    assert_eq!(answers(&app), want);
    // The quick count is exact or an upper bound, and the exact count follows.
    for q in queries {
        let h = app.search(q, Sort::default()).unwrap();
        assert!(h.bounds_count() && !h.is_small(), "{q}");
        match h.quick_count() {
            Count::Exact(n) => assert_eq!(n, h.count(), "{q}"),
            Count::AtMost(n) => assert!(n >= h.count(), "{q}"),
        }
    }
    let scoped = format!("in:{} item", root.join("d3").display());
    assert_eq!(app.search(&scoped, Sort::default()).unwrap().count(), 25);
    // Folder words are refused by name, not answered with nothing. (The handle is let go: it
    // holds the file, which a rewrite below must be free to remove.)
    {
        let h = app.search("d3/item", Sort::default()).unwrap();
        assert!(h.refused().is_some());
        assert!(h.refused().unwrap().to_string().contains("tiny"));
        assert_eq!((h.count(), h.rows(0, 10).len()), (0, 0));
    }
    // Changes while it runs are followed: a new file, a removed one, a new folder.
    std::fs::write(root.join("d2").join("live-new.txt"), b"1").unwrap();
    std::fs::remove_file(root.join("d1").join("Résumé final.pdf")).unwrap();
    std::fs::create_dir(root.join("d5").join("fresh-dir")).unwrap();
    std::fs::write(
        root.join("d5").join("fresh-dir").join("inner-live.md"),
        b"22",
    )
    .unwrap();
    let found = |q: &str| app.search(q, Sort::default()).unwrap().count();
    finds(&app, "live-new", 1);
    finds(&app, "résumé", 0);
    finds(&app, "inner-live", 1);
    let rows = app
        .search("inner-live", Sort::default())
        .unwrap()
        .rows(0, 5);
    assert_eq!(
        rows[0].path,
        root.join("d5").join("fresh-dir").join("inner-live.md")
    );
    let scoped = format!("in:{} live", root.join("d5").join("fresh-dir").display());
    assert_eq!(app.search(&scoped, Sort::default()).unwrap().count(), 1);
    // The file is written again from the changes, under its second name, and changes made
    // meanwhile and after are still followed.
    app.tiny_rewrite_soon();
    std::fs::write(root.join("d3").join("during-write.txt"), b"1").unwrap();
    wait_until(&app, "the tiny file is written again", || {
        app.tiny_rewrites() != 0
    });
    assert_eq!(app.tiny_rewrites(), 1);
    assert!(app.tiny_path().unwrap().ends_with("tiny.b"));
    assert!(!store.join("tiny").exists(), "the old file is removed");
    std::fs::write(root.join("d4").join("after-write.txt"), b"1").unwrap();
    finds(&app, "during-write", 1);
    finds(&app, "after-write", 1);
    assert_eq!(found("live-new"), 1);
    assert_eq!(found("résumé"), 0);
    assert_eq!(app.search(&scoped, Sort::default()).unwrap().count(), 1);
    // The status counts the entries the file and the changes make.
    let total = app.search("", Sort::default()).unwrap().count();
    assert!(total > 100);
    match app.status() {
        Status::Ready { entries, .. } => assert_eq!(entries, total),
        s => panic!("{s:?}"),
    }
    // A settings change walks again into the live layer: what the new rules skip is gone,
    // the engine is ready again, and later changes are still followed.
    let mut s = app.settings();
    s.skip_names.push("item-1-*".into());
    app.set_settings(s).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let ready = matches!(app.status(), Status::Ready { .. });
        if ready && found("item-1-") == 0 && found("item-2-3") >= 1 {
            break;
        }
        assert!(
            Instant::now() < end,
            "{:?} {} {}",
            app.status(),
            found("item-1-"),
            found("item-2-3")
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(app.uses_tiny());
    std::fs::write(root.join("d2").join("after-settings.txt"), b"1").unwrap();
    finds(&app, "after-settings", 1);
    let mut s = app.settings();
    s.skip_names.retain(|n| n != "item-1-*");
    app.set_settings(s).unwrap();
    wait_until(&app, "what is no longer skipped is found", || {
        matches!(app.status(), Status::Ready { .. }) && found("item-1-") > 0
    });
    app.shutdown();
    drop(app);

    // Changed while the app was closed: the next start opens the tiny file, never the saved
    // index, and catches up from it into the live layer.
    std::fs::write(root.join("d4").join("fresh-one.txt"), b"1").unwrap();
    std::fs::remove_file(root.join("d2").join("live-new.txt")).unwrap();
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    })
    .unwrap();
    app.index_now();
    assert!(app.uses_tiny(), "{:?}", app.status());
    assert!(
        matches!(app.status(), Status::Ready { .. }),
        "{:?}",
        app.status()
    );
    // Searchable from the file at once: the switch after a full open happens later, on a
    // thread of its own.
    assert!(app.pin().is_none());
    assert_eq!(app.search("fresh-one", Sort::default()).unwrap().count(), 1);
    assert_eq!(app.search("live-new", Sort::default()).unwrap().count(), 0);
    assert_eq!(
        app.search("after-settings", Sort::default())
            .unwrap()
            .count(),
        1
    );
    // A second app finds the folder owned.
    let other = Engine::saved(vec![root.clone()], store.clone());
    other
        .set_memory_settings(MemorySettings {
            limit: MemoryLimit::Auto,
            profile: Profile::Tiny,
        })
        .unwrap();
    other.index_now();
    assert!(!other.uses_tiny());
    assert!(
        matches!(other.status(), Status::ReadOnly(_)),
        "{:?}",
        other.status()
    );
    other.shutdown();
    drop(other);
    // Changes are followed after such a start too.
    std::fs::write(root.join("d1").join("after-start.txt"), b"1").unwrap();
    finds(&app, "after-start", 1);
    app.shutdown();
    drop(app);

    // Auto under a limit the index does not fit uses the tiny profile on an SSD, silently
    // stays in memory on a hard drive.
    for hard in [false, true] {
        let app = Engine::saved(vec![root.clone()], store.clone());
        app.pretend_slow_drive(hard.then_some(crate::SlowDrive::HardDrive));
        app.pretend_index_bytes(Some(1 << 40));
        app.set_memory_settings(MemorySettings {
            limit: MemoryLimit::Bytes(64 << 20),
            profile: Profile::Auto,
        })
        .unwrap();
        app.index_now();
        if hard {
            wait_status(&app, |s| matches!(s, Status::Ready { .. }));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!app.uses_tiny());
            assert!(app.tiny_problem().is_none());
        } else {
            wait_tiny(&app);
        }
        assert_eq!(app.search("fresh-one", Sort::default()).unwrap().count(), 1);
        app.shutdown();
        drop(app);
    }

    // On a hard drive the profile is refused: the index stays in memory, following changes.
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.pretend_slow_drive(Some(crate::SlowDrive::HardDrive));
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    })
    .unwrap();
    app.index_now();
    assert!(
        matches!(app.status(), Status::Ready { .. }),
        "{:?}",
        app.status()
    );
    assert!(!app.uses_tiny());
    assert!(app.tiny_problem().is_some_and(|p| p.contains("hard drive")));
    // Leaving the profile drops the refusal.
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Auto,
    })
    .unwrap();
    assert!(app.tiny_problem().is_none());
    app.shutdown();
}
