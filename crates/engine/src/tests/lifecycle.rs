//! Starting, saving, following changes, catching up and shutting down.

use super::support::*;
use crate::start::{Walking, NO_WALK};
use crate::*;
use index_core::{OpenError, Store, StoreOptions, Writer, WriterOptions};

#[test]
fn follows_changes() {
    let dir = testkit::TempDir::new();
    std::fs::create_dir_all(dir.join("a")).unwrap();
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_now();
    assert!(
        matches!(engine.status(), Status::Ready { .. }),
        "{:?}",
        engine.status()
    );
    let seen = engine.generation();
    std::fs::write(dir.join("a").join("fresh-file.txt"), b"x").unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let mut found = false;
    while Instant::now() < end && !found {
        engine.wait_change(seen, Duration::from_millis(200));
        found = engine
            .search("fresh-file", Sort::default())
            .unwrap()
            .count()
            == 1;
    }
    assert!(found, "a new file shows up");
    let start = Instant::now();
    std::fs::remove_file(dir.join("a").join("fresh-file.txt")).unwrap();
    finds(&engine, "fresh-file", 0);
    eprintln!("removal seen after {:?}", start.elapsed());
}

#[test]
fn saved_index_survives_a_restart() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::write(root.join("a").join("first.txt"), b"1").unwrap();
    let count = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();

    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    assert!(
        matches!(app.status(), Status::Ready { .. }),
        "{:?}",
        app.status()
    );
    assert_eq!(count(&app, "first"), 1);

    // A second process while the app runs reads the save without taking it.
    let other = Engine::saved(vec![root.clone()], store.clone());
    other.index_now();
    assert!(
        matches!(other.status(), Status::ReadOnly(_)),
        "{:?}",
        other.status()
    );
    assert_eq!(count(&other, "first"), 1);
    other.shutdown();
    let cli = Engine::saved(vec![root.clone()], store.clone());
    cli.index_once();
    assert!(
        matches!(cli.status(), Status::ReadOnly(_)),
        "{:?}",
        cli.status()
    );

    app.shutdown();
    drop(app);
    let saved =
        index_core::Store::open_read(&store, &identity(std::slice::from_ref(&root), by_default()))
            .unwrap();
    assert_eq!(
        saved.rows() as usize,
        components(&root).len() + 2,
        "the root path, a and first.txt are saved"
    );
    // Changed while the app was closed.
    std::fs::write(root.join("a").join("second.txt"), b"2").unwrap();
    std::fs::remove_file(root.join("a").join("first.txt")).unwrap();

    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    assert!(
        matches!(app.status(), Status::Ready { unsaved: None, .. }),
        "{:?}",
        app.status()
    );
    // Opened from the save, not rebuilt: searchable from the save while catching up, never
    // walking as a first index, and Ready only once caught up.
    let history = app.shared.history.lock().unwrap().clone();
    assert_eq!(
        history.first(),
        Some(&Status::CatchingUp(Progress::Starting)),
        "{history:?}"
    );
    assert!(
        !history.iter().any(|s| matches!(s, Status::Indexing(_))),
        "{history:?}"
    );
    assert!(
        matches!(history.last(), Some(Status::Ready { .. })),
        "{history:?}"
    );
    assert_eq!(
        history
            .iter()
            .filter(|s| matches!(s, Status::Ready { .. }))
            .count(),
        1,
        "{history:?}"
    );
    // Ready means the changes made while closed are applied and searchable: no waiting here.
    assert_eq!(count(&app, "second"), 1, "a file added while closed");
    assert_eq!(count(&app, "first"), 0, "a file removed while closed");
    app.shutdown();

    // Other roots never open this save.
    let elsewhere = Engine::saved(vec![root.join("a")], store.clone());
    elsewhere.index_now();
    assert_eq!(count(&elsewhere, "second"), 1);
    elsewhere.shutdown();
}

/// With a window about to show, the catch-up starts once its first search is done, or after a
/// while without one; it finds what changed meanwhile.
#[test]
fn the_catch_up_lets_a_window_search_first() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 1, 1, "old");
    let e = Engine::saved(vec![root.clone()], store.clone());
    e.index_now();
    e.shutdown();
    for (search, name) in [(true, "first"), (false, "second")] {
        std::fs::write(root.join(format!("{name}.txt")), b"1").unwrap();
        let began = Instant::now();
        let e = Engine::open_saved_for_window(vec![root.clone()], store.clone());
        if search {
            finds(&e, "old", 1);
        }
        // Without searching, which would put the catch-up off.
        while !matches!(e.status(), Status::Ready { .. }) {
            assert!(began.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(search || began.elapsed() >= crate::start::WINDOW_FIRST);
        finds(&e, name, 1);
        e.shutdown();
    }
}

/// Started while another copy was still ending, an engine reads the save, and takes it over once
/// that copy is gone: it catches up and follows changes, without another start.
#[test]
fn a_save_let_go_by_a_copy_that_ended_is_taken_over() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 1, 1, "old");
    let start = || {
        let e = Engine::saved(vec![root.clone()], store.clone());
        e.index_now();
        e
    };
    let (ending, next) = (start(), start());
    assert!(matches!(next.status(), Status::ReadOnly(_)));
    std::fs::write(root.join("meanwhile.txt"), b"1").unwrap();
    ending.shutdown();
    finds(&next, "meanwhile", 1);
    std::fs::write(root.join("later.txt"), b"1").unwrap();
    finds(&next, "later", 1);
    assert!(matches!(next.status(), Status::Ready { unsaved: None, .. }));
    next.shutdown();
}

/// A first index too large for its memory limit is saved as it is built, not built whole:
/// it answers every search as the index built without a limit does, before and after a
/// restart, and follows changes.
#[test]
fn a_first_index_saved_as_it_is_built_finds_what_a_built_one_finds() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 6, 9, "sf");
    for (k, n) in ["Résumé.PDF", "main.rs", "a.tar.gz", "photo 2014.JPG"]
        .iter()
        .enumerate()
    {
        std::fs::write(root.join(format!("d{k}")).join(n), vec![b'x'; 100 * k]).unwrap();
    }
    let queries = [
        "sf",
        "sf-3",
        "resume",
        "ext:rs",
        "*.gz",
        "folder:",
        "size:>150",
        "d2",
        "photo",
        "",
    ];
    let results = |e: &Engine| -> Vec<(String, Vec<PathBuf>)> {
        queries
            .iter()
            .map(|q| {
                let rows = e.search(q, Sort::default()).unwrap().rows(0, 10_000);
                (q.to_string(), rows.into_iter().map(|r| r.path).collect())
            })
            .collect()
    };
    let plain = Engine::saved(vec![root.clone()], base.join("plain"));
    plain.index_now();
    let want = results(&plain);
    plain.shutdown();
    drop(plain);

    let store = base.join("limited");
    let limited = Engine::saved(vec![root.clone()], store.clone());
    limited
        .set_memory_settings(MemorySettings {
            limit: MemoryLimit::Bytes(64 << 20),
            profile: Profile::Auto,
        })
        .unwrap();
    // Any walk passes the limit at this many bytes an entry.
    limited
        .shared
        .save_per_entry
        .store(1 << 40, Ordering::Relaxed);
    limited.index_now();
    assert_eq!(limited.shared.first_saves.load(Ordering::Relaxed), 1);
    assert!(limited.pager().is_some(), "follows the saved store");
    assert_eq!(results(&limited), want);
    // It follows changes, and the save opens again after a restart.
    std::fs::write(root.join("d1").join("sf-new.txt"), b"x").unwrap();
    finds(&limited, "sf-new", 1);
    limited.shutdown();
    drop(limited);
    let again = Engine::saved(vec![root.clone()], store);
    again.index_now();
    finds(&again, "sf-new", 1);
    std::fs::remove_file(root.join("d1").join("sf-new.txt")).unwrap();
    finds(&again, "sf-new", 0);
    assert_eq!(results(&again), want);
    again.shutdown();
}

/// Whether nothing holds the store folder: a writer that still runs holds its lock.
fn store_is_free(store: &Path, roots: &[PathBuf]) -> bool {
    !matches!(
        Store::open(
            store,
            &identity(roots, by_default()),
            StoreOptions::default()
        ),
        Err(OpenError::Locked)
    )
}

#[test]
fn shutdown_during_catch_up_returns_and_starts_nothing_after() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 20, 20, "f");
    let roots = vec![root.clone()];
    let first = Engine::saved(roots.clone(), store.clone());
    first.index_now();
    first.shutdown();
    drop(first);
    assert!(
        store_is_free(&store, &roots),
        "the first run let go of the store"
    );

    let app = Engine::saved(roots.clone(), store.clone());
    let a = app.clone();
    let indexing = std::thread::spawn(move || a.index_now());
    // Asked of every status so far: a catch-up this small can be over between two looks.
    wait_until(&app, "catch-up starts", || {
        let history = app.shared.history.lock().unwrap();
        let mut seen = history.iter();
        seen.any(|s| matches!(s, Status::CatchingUp(_)))
    });
    let a = app.clone();
    assert!(
        within(20, move || a.shutdown()).is_some(),
        "shutdown during catch-up returns"
    );
    indexing.join().unwrap();
    assert!(
        app.watch_stats().is_none(),
        "nothing watches after shutdown"
    );
    assert!(
        store_is_free(&store, &roots),
        "no writer runs after shutdown"
    );
    assert!(
        matches!(app.status(), Status::ReadOnly(_)),
        "{:?}",
        app.status()
    );
    assert_eq!(app.search("f-3-4", Sort::default()).unwrap().count(), 1);
}

/// A walk under way is cut short by `shutdown`, and what it found is not used.
#[test]
fn shutdown_ends_a_walk_under_way() {
    let app = Engine::new(vec![PathBuf::from("/r")]);
    let _job = app.job();
    let mut opt = ingest::WatchOptions::default();
    let walking = Walking::of(&mut opt);
    let (began, wait) = std::sync::mpsc::channel();
    let stopping = app.clone();
    let stop = std::thread::spawn(move || {
        wait.recv().unwrap();
        stopping.shutdown();
    });
    let status = Status::Indexing;
    let found = app.run_walk(&walking, None, status, move || {
        began.send(()).unwrap();
        let cancel = opt.walk.cancel.unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !cancel.load(Ordering::Relaxed) {
            assert!(Instant::now() < end, "never told to stop");
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    stop.join().unwrap();
    assert!(found.is_none(), "a cut walk is not used");
}

/// A first index that is saved as it is built, stopped part way, is not saved: the next start
/// would take it for the whole.
#[test]
fn a_first_index_cut_short_is_not_saved() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 60, 50, "cs");
    for wait in [0, 1, 3, 6, 12, 25, 50] {
        let _ = std::fs::remove_dir_all(&store);
        let app = Engine::saved(vec![root.clone()], store.clone());
        // Any walk passes the limit at this many bytes an entry.
        app.shared.save_per_entry.store(1 << 40, Ordering::Relaxed);
        app.set_memory_settings(MemorySettings {
            limit: MemoryLimit::Bytes(64 << 20),
            profile: Profile::Auto,
        })
        .unwrap();
        let a = app.clone();
        let indexing = std::thread::spawn(move || a.index_now());
        std::thread::sleep(Duration::from_millis(wait));
        app.shutdown();
        indexing.join().unwrap();
        drop(app);
        let id = identity(std::slice::from_ref(&root), by_default());
        if let Ok(s) = Store::open_read(&store, &id) {
            let rows = s.rows();
            assert!(rows >= 3060, "{rows} saved, stopped after {wait} ms");
        }
    }
}

/// A thread that panics while it holds one of the engine's locks does not take down those
/// that look after it.
#[test]
fn a_panic_under_a_lock_leaves_the_engine_answering() {
    let e = Engine::new(vec![PathBuf::from("/r")]);
    let _feed = e.install(base_of(&tree(3, 50)));
    let broken = e.clone();
    let panicked = std::thread::spawn(move || {
        let _held = (
            broken.shared.status.lock().unwrap(),
            broken.shared.run.lock().unwrap(),
            broken.shared.index.lock().unwrap(),
        );
        panic!("while holding three locks");
    });
    assert!(panicked.join().is_err());
    assert!(matches!(e.status(), Status::Ready { entries, .. } if entries > 0));
    assert!(e.search("", Sort::default()).unwrap().count() > 0);
    e.shutdown();
}

#[test]
fn shutdown_before_indexing_starts_nothing() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 2, "f");
    let roots = vec![root.clone()];
    let app = Engine::saved(roots.clone(), store.clone());
    app.shutdown();
    let a = app.clone();
    assert!(within(20, move || a.index_now()).is_some());
    assert!(
        app.watch_stats().is_none(),
        "nothing watches after shutdown"
    );
    assert!(
        store_is_free(&store, &roots),
        "no writer runs after shutdown"
    );
    let a = app.clone();
    assert!(
        within(20, move || a.shutdown()).is_some(),
        "a second shutdown returns"
    );
}

#[test]
fn a_folder_owned_for_other_roots_still_gives_a_live_index() {
    let base = testkit::TempDir::new();
    let store = base.join("store");
    let (mine, theirs) = (base.join("mine"), base.join("theirs"));
    fill(&mine, 1, 1, "mine");
    fill(&theirs, 1, 1, "theirs");
    let owner = Engine::saved(vec![theirs.clone()], store.clone());
    owner.index_now();
    assert!(
        matches!(owner.status(), Status::Ready { .. }),
        "{:?}",
        owner.status()
    );
    assert!(
        matches!(
            Store::open(
                &store,
                &identity(std::slice::from_ref(&mine), by_default()),
                StoreOptions::default()
            ),
            Err(OpenError::Locked)
        ),
        "the folder is owned"
    );
    assert!(
        Store::open_read(&store, &identity(std::slice::from_ref(&mine), by_default())).is_err(),
        "and holds nothing for these roots"
    );

    let app = Engine::saved(vec![mine.clone()], store.clone());
    app.index_now();
    assert!(
        matches!(
            &app.status(),
            Status::Ready {
                unsaved: Some(_),
                ..
            }
        ),
        "searchable, following changes, and says it is not saved: {:?}",
        app.status()
    );
    assert_eq!(app.search("mine-0-0", Sort::default()).unwrap().count(), 1);
    std::fs::write(mine.join("d0").join("later.txt"), b"x").unwrap();
    finds(&app, "later", 1);
    app.shutdown();
    owner.shutdown();
}

#[test]
fn install_does_not_wait_for_a_feed_a_client_holds() {
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let held = engine.install(bare_base());
    let e = engine.clone();
    assert!(
        within(20, move || drop(e.install(bare_base()))).is_some(),
        "a second install returns while the first feed is held"
    );
    let e = engine.clone();
    assert!(
        within(20, move || e.shutdown()).is_some(),
        "shutdown does not wait for a writer whose feed a client holds"
    );
    drop(held);
}

#[test]
fn install_snapshot_uses_its_writer_options() {
    let base = bare_base();
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let mut opt = WriterOptions::default();
    opt.merge_rows = 1;
    let feed = engine.install_snapshot(Snapshot::new(Arc::new(base)), opt);
    let v0 = engine.search("", Sort::default()).unwrap().version();
    feed.send(Box::new(|w: &mut Writer| {
        let root = w.resolve(&[b"r"]).expect("the root folder");
        w.put_file(root, b"new.txt", 1, 0).unwrap();
    }))
    .unwrap();
    // The change is published, and with merge_rows 1 a merge follows as the next version.
    wait_until(&engine, "a merge follows the change", || {
        engine.search("", Sort::default()).unwrap().version() >= v0 + 2
    });
    assert_eq!(engine.search("new", Sort::default()).unwrap().count(), 1);
}

#[test]
fn an_unwritable_save_folder_is_reported_while_searching_works() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 1, 1, "f");
    // A file where the folder should be: nothing can be saved there.
    std::fs::write(&store, b"not a folder").unwrap();
    assert!(store.is_file());
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    assert!(
        matches!(
            &app.status(),
            Status::Ready {
                unsaved: Some(_),
                ..
            }
        ),
        "{:?}",
        app.status()
    );
    assert_eq!(app.search("f-0-0", Sort::default()).unwrap().count(), 1);
    app.shutdown();
}

/// A job without the window catches the saved index up, saves it and lets go of the store:
/// the next run finds what changed while it was closed.
#[test]
fn catch_up_once_saves_and_stops() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 4, 4, "f");
    let roots = vec![root.clone()];
    let first = Engine::saved(roots.clone(), store.clone());
    assert!(
        first.catch_up_once(Duration::from_millis(50)).is_none(),
        "nothing saved yet: walked, not caught up"
    );
    assert!(store_is_free(&store, &roots));
    drop(first);

    std::fs::write(root.join("later.txt"), b"1").unwrap();
    let job = Engine::saved(roots.clone(), store.clone());
    let report = job
        .catch_up_once(Duration::from_millis(50))
        .expect("caught up");
    // No record of changes on this platform's test file system: walked whole.
    assert_eq!(report.walked_roots, roots);
    assert!(job.watch_stats().is_none(), "nothing watches after it");
    assert!(store_is_free(&store, &roots));
    drop(job);

    let app = Engine::saved(roots.clone(), store.clone());
    app.index_once();
    let h = app.search("later.txt", Sort::default()).unwrap();
    assert_eq!(h.count(), 1);
}

/// The background job's catch-up never walks: with no record of changes (this test file
/// system has none) it stops, says why, and leaves the save as it was and free.
#[test]
fn catch_up_without_walking_refuses_a_walk() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 2, "f");
    let roots = vec![root.clone()];
    let first = Engine::saved(roots.clone(), store.clone());
    first.index_now();
    first.shutdown();
    drop(first);

    std::fs::write(root.join("later.txt"), b"1").unwrap();
    let job = Engine::saved(roots.clone(), store.clone());
    let why = job
        .catch_up_without_walking(Duration::from_millis(50))
        .expect_err("it would have walked");
    assert!(why.contains(NO_WALK) && why.contains("NoJournal"), "{why}");
    assert!(job.watch_stats().is_none(), "nothing watches after it");
    assert!(store_is_free(&store, &roots));
    drop(job);

    let app = Engine::saved(roots.clone(), store.clone());
    app.index_once();
    let h = app.search("later.txt", Sort::default()).unwrap();
    assert_eq!(h.count(), 0, "the save is as it was");
}

#[test]
fn wait_change_wakes_on_a_publish_and_sleeps_without_one() {
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let feed = engine.install_snapshot(
        Snapshot::new(Arc::new(bare_base())),
        WriterOptions::default(),
    );
    // Nothing changes: the whole timeout passes, and the generation is the same.
    let seen = engine.generation();
    let began = Instant::now();
    assert_eq!(engine.wait_change(seen, Duration::from_millis(100)), seen);
    assert!(began.elapsed() >= Duration::from_millis(100));
    // A change from the writer wakes a waiter with a long timeout at once.
    let e = engine.clone();
    let waiter = std::thread::spawn(move || {
        let began = Instant::now();
        let g = e.wait_change(seen, Duration::from_secs(30));
        (g, began.elapsed())
    });
    std::thread::sleep(Duration::from_millis(50));
    feed.send(Box::new(|w: &mut Writer| {
        let root = w.resolve(&[b"r"]).expect("the root folder");
        w.put_file(root, b"new.txt", 1, 0).unwrap();
    }))
    .unwrap();
    let (g, took) = waiter.join().unwrap();
    assert_ne!(g, seen);
    assert!(
        took < Duration::from_secs(10),
        "woken by the publish: {took:?}"
    );
    // So does a status change.
    let seen = engine.generation();
    let e = engine.clone();
    let waiter = std::thread::spawn(move || e.wait_change(seen, Duration::from_secs(30)));
    std::thread::sleep(Duration::from_millis(50));
    let began = Instant::now();
    engine.set_status(Status::Idle);
    assert_ne!(waiter.join().unwrap(), seen);
    assert!(began.elapsed() < Duration::from_secs(10));
    // And shutting down, also from a status it leaves as it is.
    engine.set_status(Status::Failed("no disk".into()));
    let seen = engine.generation();
    let e = engine.clone();
    let waiter = std::thread::spawn(move || e.wait_change(seen, Duration::from_secs(30)));
    std::thread::sleep(Duration::from_millis(50));
    let began = Instant::now();
    assert!(!engine.is_shut_down());
    drop(feed);
    engine.shutdown();
    assert!(engine.is_shut_down());
    assert_ne!(waiter.join().unwrap(), seen);
    assert!(began.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_search_is_current_until_the_index_changes() {
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let before = engine.search("new", Sort::default()).unwrap();
    assert!(engine.is_current(&before), "there is no index yet");
    let feed = engine.install_snapshot(
        Snapshot::new(Arc::new(bare_base())),
        WriterOptions::default(),
    );
    assert!(!engine.is_current(&before), "an index was installed");
    let h = engine.search("new", Sort::default()).unwrap();
    assert!(engine.is_current(&h));
    // A status moves the generation and changes nothing a search would find.
    let seen = engine.generation();
    engine.set_status(Status::Idle);
    assert_ne!(engine.generation(), seen);
    assert!(engine.is_current(&h));
    // A change does.
    let seen = engine.generation();
    feed.send(Box::new(|w: &mut Writer| {
        let root = w.resolve(&[b"r"]).expect("the root folder");
        w.put_file(root, b"new.txt", 1, 0).unwrap();
    }))
    .unwrap();
    assert_ne!(engine.wait_change(seen, Duration::from_secs(30)), seen);
    assert!(!engine.is_current(&h));
    let h = engine.search("new", Sort::default()).unwrap();
    assert_eq!(h.count(), 1);
    assert!(engine.is_current(&h));
}

/// What a client is told of a walk: no number before anything is listed, then what is listed,
/// and once every folder is, that the rest is under way. A count that no longer grows, or one
/// of nothing, is never told.
#[test]
fn a_walk_tells_only_numbers_that_say_something() {
    let app = Engine::new(vec![PathBuf::from("/r")]);
    let _job = app.job();
    let told = |walk: fn(&AtomicU64, &AtomicBool, &dyn Fn(Progress))| {
        let before = app.shared.history.lock().unwrap().len();
        let mut opt = ingest::WatchOptions::default();
        let mut walking = Walking::of(&mut opt);
        walking.expected = Some(9);
        let (listed, all) = (walking.progress.clone(), walking.all_listed.clone());
        let e = app.clone();
        app.run_walk(&walking, None, Status::CatchingUp, move || {
            let until = |p: Progress| {
                let told =
                    || e.shared.history.lock().unwrap().last() == Some(&Status::CatchingUp(p));
                wait_until(&e, "the status", told);
            };
            walk(&listed, &all, &until);
        });
        let all = app.shared.history.lock().unwrap()[before..].to_vec();
        all.iter()
            .map(|s| s.progress().unwrap())
            .collect::<Vec<_>>()
    };
    let listing = |n| Progress::listing(n, Some(9));
    let whole = told(|listed, all, until| {
        for n in [3, 7] {
            listed.store(n, Ordering::Relaxed);
            until(Progress::listing(n, Some(9)));
        }
        all.store(true, Ordering::Relaxed);
        until(Progress::Finishing);
    });
    let (starting, over) = (Progress::Starting, Progress::Finishing);
    assert_eq!(whole, [starting, listing(3), listing(7), over]);
    // Over between two looks.
    let quick = told(|listed, _, _| listed.store(5, Ordering::Relaxed));
    assert_eq!(quick, [starting, over]);
    // The system's record of changes named nothing to list.
    assert_eq!(told(|_, _, _| ()), [starting]);
    assert_eq!(listing(0), Progress::Starting);
}
