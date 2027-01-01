//! Index settings: saving them, reading them and applying them to a live index.

use super::support::*;
use crate::*;

#[test]
fn new_settings_are_saved_and_applied_to_the_live_index() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("node_modules/pkg/dep-file.js"), b"1").unwrap();
    std::fs::write(root.join("src/own-file.rs"), b"1").unwrap();
    std::fs::write(root.join("src/noise.log"), b"1").unwrap();
    let count = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();
    let app = Engine::saved(vec![root.clone()], store.clone());
    assert_eq!(app.settings(), IndexSettings::default());
    app.index_now();
    // Defaults: node_modules is left out.
    assert_eq!(count(&app, "dep-file"), 0);
    assert_eq!(count(&app, "own-file"), 1);
    assert_eq!(count(&app, "noise"), 1);
    let report = app.walk_report().unwrap();
    assert!(report.skipped_by_name.contains(&("node_modules".into(), 1)));

    // Index node_modules, skip logs.
    let mut s = app.settings();
    s.skip_names = vec!["*.log".into()];
    app.set_settings(s.clone()).unwrap();
    finds(&app, "dep-file", 1);
    finds(&app, "noise", 0);
    wait_status(&app, |s| matches!(s, Status::Ready { .. }));
    // The watcher follows the new rules too.
    std::fs::write(root.join("src/more.log"), b"1").unwrap();
    std::fs::write(root.join("node_modules/pkg/later-dep.js"), b"1").unwrap();
    finds(&app, "later-dep", 1);
    assert_eq!(count(&app, "more.log"), 0);
    app.shutdown();
    drop(app);

    // Saved beside the index, and read back by the next start.
    assert!(settings_path(&store).exists());
    let again = Engine::saved(vec![root.clone()], store.clone());
    assert_eq!(again.settings(), s);
    again.index_now();
    assert_eq!(count(&again, "dep-file"), 1);
    assert_eq!(count(&again, "noise"), 0);
    again.shutdown();
}

#[test]
fn settings_changed_during_the_first_walk_are_applied_after_it() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 50, 40, "early");
    std::fs::write(root.join("skip-me.log"), b"1").unwrap();
    let engine = Engine::open(vec![root.clone()]);
    let mut s = IndexSettings::default();
    s.skip_names.push("*.log".into());
    engine.set_settings(s).unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let ready = matches!(engine.status(), Status::Ready { .. });
        let n = engine.search("skip-me", Sort::default()).unwrap().count();
        let all = engine
            .search("early-49-39", Sort::default())
            .unwrap()
            .count();
        if ready && n == 0 && all == 1 {
            break;
        }
        assert!(Instant::now() < end, "{:?} {n} {all}", engine.status());
        std::thread::sleep(Duration::from_millis(20));
    }
    engine.shutdown();
}

#[test]
fn settings_set_at_once_from_many_threads_are_the_ones_saved() {
    let base = testkit::TempDir::new();
    let store = base.join("store");
    let engine = Engine::saved(vec![base.join("root")], store.clone());
    for round in 0..40 {
        let hs: Vec<_> = (0..4)
            .map(|t| {
                let e = engine.clone();
                std::thread::spawn(move || {
                    e.set_settings(IndexSettings {
                        skip_names: vec![format!("r{round}-t{t}")],
                        ..IndexSettings::default()
                    })
                })
            })
            .collect();
        for h in hs {
            h.join().unwrap().unwrap();
        }
        let saved = IndexSettings::load(&settings_path(&store)).unwrap();
        assert_eq!(saved, engine.settings(), "round {round}");
    }
}

/// The window's thread reads the settings at every change to the index, and a disk may take
/// seconds to save them: they are free to read while a save's unfinished file is there.
#[test]
fn settings_are_free_to_read_while_new_ones_are_saved() {
    let base = testkit::TempDir::new();
    let store = base.join("store");
    let engine = Engine::saved(vec![base.join("root")], store.clone());
    let conf = settings_path(&store);
    let dir = conf.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let unfinished = || {
        let files = std::fs::read_dir(&dir).unwrap().flatten();
        files
            .map(|f| f.path())
            .find(|p| p.extension().is_some_and(|x| x == "tmp"))
    };
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            for n in 1u32.. {
                if done.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let mut new = IndexSettings::default();
                new.skip_names = vec![format!("n{n}")];
                engine.set_settings(new).unwrap();
            }
        });
        // One save, whose file was there before the settings were read and still is after.
        let end = Instant::now() + Duration::from_secs(10);
        let mut free = false;
        while !free && Instant::now() < end {
            if let Some(saving) = unfinished() {
                free = engine.shared.settings.try_lock().is_ok() && saving.exists();
            }
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(free, "every save held the settings");
    });
}

#[test]
fn unreadable_settings_are_reported_and_kept_until_new_ones_are_set() {
    let base = testkit::TempDir::new();
    let (bad, fresh) = (base.join("bad/index"), base.join("fresh/index"));
    std::fs::create_dir_all(base.join("bad")).unwrap();
    let conf = settings_path(&bad);
    std::fs::write(&conf, "skip_hidden = maybe\n").unwrap();
    let e = Engine::saved(vec![base.to_path_buf()], bad.clone());
    assert_eq!(e.settings(), IndexSettings::default());
    let why = settings_error(&e).expect("the bad file is reported");
    assert!(why.contains("line 1"), "{why}");
    e.index_now();
    // Working on the defaults, and the file is left as it was.
    assert!(matches!(e.status(), Status::Ready { .. }));
    assert_eq!(
        std::fs::read_to_string(&conf).unwrap(),
        "skip_hidden = maybe\n"
    );
    // Setting even the settings in use replaces it.
    e.set_settings(IndexSettings::default()).unwrap();
    assert_eq!(settings_error(&e), None);
    assert_eq!(
        IndexSettings::load(&conf).unwrap(),
        IndexSettings::default()
    );
    e.shutdown();

    // Settings that do not change write nothing.
    let f = Engine::saved(vec![base.to_path_buf()], fresh.clone());
    f.set_settings(IndexSettings::default()).unwrap();
    assert!(!settings_path(&fresh).exists());
}

#[test]
fn the_settings_files_are_never_indexed_when_under_a_root() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    std::fs::create_dir_all(root.join("app")).unwrap();
    std::fs::write(root.join("app/own-file"), b"1").unwrap();
    std::fs::write(root.join("app/noise.log"), b"1").unwrap();
    let e = Engine::saved(vec![root.clone()], root.join("app/index"));
    e.index_now();
    ready_with(&e, "own-file", 1);
    let mut s = e.settings();
    s.skip_names.push("*.log".into());
    // Saved under the root, then walked again.
    e.set_settings(s.clone()).unwrap();
    ready_with(&e, "noise", 0);
    // Saved again while the watcher runs.
    s.skip_names.push("*.bak".into());
    e.set_settings(s).unwrap();
    std::fs::write(root.join("app/later-file"), b"1").unwrap();
    ready_with(&e, "later-file", 1);
    assert_eq!(e.search("indexing", Sort::default()).unwrap().count(), 0);
    assert_eq!(e.search("own-file", Sort::default()).unwrap().count(), 1);
    e.shutdown();
}

/// A saved index is known by this list, among others: another one has it walked again.
#[test]
fn the_list_of_own_files_is_the_one_saved_indexes_know() {
    let base = testkit::TempDir::new();
    let e = Engine::saved(vec![base.to_path_buf()], base.join("index"));
    let names = [
        "index",
        "indexing.conf",
        "indexing.tmp",
        "memory.conf",
        "memory.tmp",
    ];
    assert_eq!(e.indexed(Vec::new()).skip, names.map(|n| base.join(n)));
}

#[test]
fn a_reindex_for_settings_already_applied_walks_nothing() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("noise.log"), b"1").unwrap();
    let e = Engine::new(vec![root.clone()]);
    e.index_now();
    let mut s = e.settings();
    s.skip_names.push("*.log".into());
    e.set_settings(s).unwrap();
    ready_with(&e, "noise", 0);
    // The walk for the new settings has attached its watcher.
    wait_until(&e, "the engine is ready", || {
        e.shared.history.lock().unwrap().last()
            == Some(&Status::Ready {
                entries: 0,
                unsaved: None,
            })
    });
    let before = e.watch_stats().unwrap();
    let statuses = e.shared.history.lock().unwrap().len();
    // A request queued behind the one that walked: nothing is left to do.
    e.reindex(e.shared.installs.load(Ordering::SeqCst));
    assert!(Arc::ptr_eq(&before, &e.watch_stats().unwrap()));
    assert_eq!(e.shared.history.lock().unwrap().len(), statuses);
    e.shutdown();
}

#[test]
fn follows_settings_turns_true_only_once_the_walk_for_them_is_in() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 50, 40, "follows");
    std::fs::write(root.join("skip-me.log"), b"1").unwrap();
    let engine = Engine::open(vec![root.clone()]);
    // Set while the first walk runs: that walk's `Ready` is not the one for these settings.
    let mut s = IndexSettings::default();
    s.skip_names.push("*.log".into());
    engine.set_settings(s.clone()).unwrap();
    assert!(!engine.follows_settings());
    let end = Instant::now() + Duration::from_secs(20);
    let mut seen = 0;
    loop {
        let g = engine.wait_change(seen, Duration::from_millis(50));
        seen = g;
        let ready = matches!(engine.status(), Status::Ready { .. });
        if ready && engine.follows_settings() {
            break;
        }
        assert!(Instant::now() < end, "{:?}", engine.status());
    }
    assert_eq!(
        engine.search("skip-me", Sort::default()).unwrap().count(),
        0
    );

    // Changed while following: false at once, until the walk again is in.
    s.skip_names.clear();
    engine.set_settings(s).unwrap();
    assert!(!engine.follows_settings());
    wait_until(&engine, "the settings are applied", || {
        engine.follows_settings() && matches!(engine.status(), Status::Ready { .. })
    });
    assert_eq!(
        engine.search("skip-me", Sort::default()).unwrap().count(),
        1
    );
    engine.shutdown();
    assert!(
        !engine.follows_settings(),
        "a stopped engine follows nothing"
    );

    // A one-shot engine never follows: settings set there wait for its next indexing.
    let once = Engine::new(vec![root.clone()]);
    once.index_once();
    assert!(!once.follows_settings());
}

/// Changing only how background walks run saves the settings and walks nothing again.
#[test]
fn background_settings_apply_without_walking_again() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 5, 5, "bg");
    let e = Engine::saved(vec![root.clone()], store.clone());
    e.index_now();
    assert!(e.follows_settings());
    assert!(e.shared.low_priority.load(Ordering::Relaxed));
    let before = e.watch_stats().unwrap();
    let statuses = e.shared.history.lock().unwrap().len();

    let mut s = e.settings();
    s.background.low_priority = false;
    s.background.wait_for_idle = false;
    e.set_settings(s.clone()).unwrap();
    assert!(e.follows_settings(), "no walk again is pending");
    assert!(!e.shared.low_priority.load(Ordering::Relaxed));
    assert!(!e.shared.wait_for_idle.load(Ordering::Relaxed));
    std::thread::sleep(Duration::from_millis(200));
    // Same watcher, no new status: nothing was walked.
    assert!(Arc::ptr_eq(&before, &e.watch_stats().unwrap()));
    assert_eq!(e.shared.history.lock().unwrap().len(), statuses);
    e.shutdown();
    drop(e);

    let again = Engine::saved(vec![root.clone()], store.clone());
    assert_eq!(again.settings(), s);
    assert!(!again.shared.wait_for_idle.load(Ordering::Relaxed));
}

#[test]
fn a_new_share_rescan_interval_is_saved_and_walks_nothing_again() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    let store = base.join("store");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("file"), b"1").unwrap();
    let e = Engine::saved(vec![root.clone()], store.clone());
    e.index_now();
    ready_with(&e, "file", 1);
    wait_until(&e, "the settings are applied", || e.follows_settings());
    let watcher = e.watch_stats().unwrap();
    let statuses = e.shared.history.lock().unwrap().len();
    let s = IndexSettings {
        share_rescan_hours: 0,
        ..e.settings()
    };
    e.set_settings(s.clone()).unwrap();
    assert_eq!(e.settings(), s);
    assert_eq!(IndexSettings::load(&settings_path(&store)).unwrap(), s);
    // Still following with the same watcher, and nothing was walked again.
    assert!(e.follows_settings());
    std::thread::sleep(Duration::from_millis(200));
    assert!(Arc::ptr_eq(&watcher, &e.watch_stats().unwrap()));
    assert_eq!(e.shared.history.lock().unwrap().len(), statuses);
    e.shutdown();
}

/// A settings file that a power cut left empty is said to be unreadable and left as it is: read
/// as settings from before places, it would have the person's places made anew and saved over it.
#[test]
fn an_empty_settings_file_is_reported_and_not_written_over() {
    let base = testkit::TempDir::new();
    let store = base.join("store");
    for text in ["", "# only a comment\n"] {
        std::fs::write(settings_path(&store), text).unwrap();
        std::fs::write(memory_settings_path(&store), text).unwrap();
        let e = Engine::saved(Vec::new(), store.clone());
        assert!(settings_error(&e).is_some(), "{text:?}");
        assert!(e.memory_settings_error().is_some(), "{text:?}");
        let now = std::fs::read_to_string(settings_path(&store)).unwrap();
        assert_eq!(now, text);
    }
}

/// What is shared with other computers is the index as it is once everything heard of is in it,
/// by a number that stays the same at each start; an index that is not saved shares nothing.
#[test]
fn a_saved_index_is_shared_as_it_is_now() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 2, "first");
    let app = Engine::saved(vec![root.clone()], store.clone());
    assert!(
        app.sharing().unwrap().index.as_ref()().is_none(),
        "no index"
    );
    app.index_now();
    let me = app.sharing().unwrap();
    std::fs::write(root.join("later"), b"1").unwrap();
    finds(&app, "later", 1);
    let held = (me.index)().unwrap();
    let names = components(&root);
    let names: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
    let in_root = held.children(held.folder_by_path(&names).unwrap()).unwrap();
    let has = |h| held.entry(h).is_some_and(|e| *e.name == *b"later");
    assert!(in_root.iter().any(|&h| has(h)));
    app.shutdown();
    assert!((me.index)().is_none(), "closed");
    drop(app);
    assert!((me.index)().is_none(), "gone");
    let again = Engine::saved(vec![root.clone()], store);
    assert_eq!(again.sharing().unwrap().me, me.me);
    let other = Engine::saved(vec![root.clone()], base.join("other"));
    assert_ne!(other.sharing().unwrap().me, me.me);
    assert!(Engine::open(vec![root]).sharing().is_none());
}
