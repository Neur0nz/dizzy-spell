//! When a saved index is built again, and what holds meanwhile.

use super::support::*;
use crate::identity::{few_cut_short, identity_attrs};
use crate::*;
use index_core::Store;
use std::time::UNIX_EPOCH;

/// A save that opens but fails its audit is searchable while it is checked, then built again
/// from a walk and saved anew, and the next start opens the new save.
#[test]
fn a_save_that_fails_its_audit_is_built_again() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 3, "aud");
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    assert_eq!(app.search("aud-", Sort::default()).unwrap().count(), 6);
    app.shutdown();
    drop(app);
    let app = Engine::saved(vec![root.clone()], store.clone());
    *app.shared.fail_audit.lock().unwrap() = Some("a crafted part".into());
    app.index_now();
    // The catch-up attaches the watcher, and the failed audit then asks for a rebuild, which
    // catches up again (a walk) and clears the damage once it saved the new index.
    let rebuilt = || {
        let h = app.shared.history.lock().unwrap();
        h.iter()
            .filter(|s| matches!(s, Status::CatchingUp(_)))
            .count()
            >= 2
            && matches!(h.last(), Some(Status::Ready { .. }))
    };
    wait_until(&app, "the damaged index is built again", || {
        rebuilt() && app.shared.damaged.lock().unwrap().is_none()
    });
    finds(&app, "aud-", 6);
    let history = app.shared.history.lock().unwrap().clone();
    assert!(
        !history.iter().any(|s| matches!(s, Status::Failed(_))),
        "{history:?}"
    );
    app.shutdown();
    drop(app);

    // The new save opens and passes.
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    finds(&app, "aud-", 6);
    app.shutdown();
}

/// The old index's writer may take seconds to end (a merge, its last checkpoint). What the
/// window asks on its own thread is answered meanwhile, and `shutdown` waits for that writer.
#[test]
fn the_window_is_answered_while_a_rebuild_ends_the_old_writer() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 3, "end");
    let app = Engine::saved(vec![root], store);
    app.index_now();
    finds(&app, "end-", 6);
    let (ending, ends) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    app.shared
        .run
        .lock()
        .unwrap()
        .writers
        .push(Box::new(move || {
            ending.send(()).unwrap();
            let _ = wait.recv();
        }));
    let rebuild = std::thread::spawn({
        let app = app.clone();
        move || app.rebuild_index()
    });
    ends.recv_timeout(Duration::from_secs(60)).unwrap();

    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn({
        let app = app.clone();
        move || {
            app.follows_settings();
            app.watch_stats();
            app.status();
            let _ = tell.send("answered");
            app.shutdown();
            let _ = tell.send("stopped");
        }
    });
    assert_eq!(told.recv_timeout(Duration::from_secs(30)), Ok("answered"));
    assert!(
        told.recv_timeout(Duration::from_millis(200)).is_err(),
        "shutdown waits for the writer"
    );
    go.send(()).unwrap();
    assert_eq!(told.recv_timeout(Duration::from_secs(60)), Ok("stopped"));
    let _ = rebuild.join().unwrap();
}

/// A rebuild the person asks for walks everything again, saves it anew and goes on following
/// changes. One that cannot be done says why, and the index before stays, still followed.
#[test]
fn a_rebuild_asked_for_replaces_the_index_or_leaves_it_as_it_was() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 3, "ask");
    let app = Engine::saved(vec![root.clone()], store.clone());
    assert!(app.rebuild_index().is_err(), "nothing indexed yet");
    assert_eq!(app.status(), Status::Idle);
    app.index_now();
    finds(&app, "ask-", 6);

    *app.shared.unwhole.lock().unwrap() = Some("a drive is away".into());
    assert_eq!(app.rebuild_index(), Err("a drive is away".into()));
    assert!(
        matches!(app.status(), Status::Ready { .. }),
        "{:?}",
        app.status()
    );
    assert_eq!(app.settings_problem(), None);
    std::fs::write(root.join("ask-after-failure"), "").unwrap();
    finds(&app, "ask-", 7);

    *app.shared.unwhole.lock().unwrap() = None;
    let install = app.shared.installs.load(Ordering::SeqCst);
    app.rebuild_index().unwrap();
    assert!(app.shared.installs.load(Ordering::SeqCst) > install);
    assert!(app.follows_settings());
    finds(&app, "ask-", 7);
    std::fs::write(root.join("ask-after-rebuild"), "").unwrap();
    finds(&app, "ask-", 8);
    app.shutdown();
    assert!(app.rebuild_index().is_err(), "stopped");
    drop(app);

    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    finds(&app, "ask-", 8);
    app.shutdown();
}

/// A page of the saved index that fails its check when a search reads it (the file changed
/// on disk after opening) makes the engine build the index again, as a failed audit does:
/// once, though searches go on in the damaged one meanwhile.
#[test]
fn a_page_found_damaged_while_searching_makes_the_index_be_built_again() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 4, "pd");
    let app = with_damaged_pages(&root, &store);
    search_through_a_rebuild(&app);
    finds(&app, "pd-", 12);
    app.shutdown();
    drop(app);
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    finds(&app, "pd-", 12);
    assert!(!app.pager().unwrap().damaged());
    app.shutdown();
}

/// As above where the new index cannot be saved: it is kept in memory, and the damaged one is
/// not found again and again.
#[test]
fn a_damaged_index_is_built_again_once_when_the_new_one_cannot_be_saved() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 4, "pd");
    let app = with_damaged_pages(&root, &store);
    // A file in the way of the index folder.
    std::fs::rename(&store, base.join("aside")).unwrap();
    std::fs::write(&store, b"").unwrap();
    search_through_a_rebuild(&app);
    assert!(unsaved_of(&app).is_some());
    finds(&app, "pd-", 12);
    app.shutdown();
}

/// The saved index of `root`, opened with its rows on disk, then every row page changed under
/// it and one read, so that the next search finds the damage.
fn with_damaged_pages(root: &Path, store: &Path) -> Engine {
    let app = Engine::saved(vec![root.to_path_buf()], store.to_path_buf());
    app.index_now();
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Bytes(64 << 20),
        profile: Profile::RowsOnDisk,
    })
    .unwrap();
    app.shutdown();
    drop(app);
    let app = Engine::saved(vec![root.to_path_buf()], store.to_path_buf());
    app.index_now();
    let pager = app.pager().expect("opened from the save");
    // Every page past each segment file's header.
    for f in std::fs::read_dir(store).unwrap() {
        let path = f.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy();
        if name.starts_with("seg-") {
            let mut bytes = std::fs::read(&path).unwrap();
            for b in bytes.iter_mut().skip(4096) {
                *b ^= 0x5a;
            }
            std::fs::write(&path, bytes).unwrap();
        }
    }
    // Read again from the files, not from the pages cached since opening.
    pager.clear();
    let _ = app.search("pd", Sort::default()).unwrap().rows(0, 100);
    assert!(pager.damaged(), "{:?}", pager.stats());
    app
}

/// Search until the damaged index has been replaced and for a while after: it is replaced
/// once.
fn search_through_a_rebuild(app: &Engine) {
    let installs = || app.shared.installs.load(Ordering::SeqCst);
    let before = installs();
    let end = Instant::now() + Duration::from_secs(20);
    let mut quiet = None;
    loop {
        let _ = app.search("pd", Sort::default()).unwrap().rows(0, 100);
        assert!(Instant::now() < end, "never rebuilt: {:?}", app.status());
        if installs() > before && matches!(app.status(), Status::Ready { .. }) {
            let since = *quiet.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_millis(500) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(installs(), before + 1, "built again once");
    assert!(app.shared.damaged.lock().unwrap().is_none());
}

#[test]
fn identity_tells_apart_names_with_separators() {
    let identity = |r: &[PathBuf]| identity(r, AttrSet::EMPTY);
    let a = identity(&[PathBuf::from("/x\ny")]);
    let b = identity(&[PathBuf::from("/x"), PathBuf::from("/y")]);
    assert_ne!(a, b);
    let c = identity(&[PathBuf::from("/x/y")]);
    let d = identity(&[PathBuf::from("/x\0y")]);
    assert_ne!(c, d);
    assert_eq!(
        identity(&[
            PathBuf::from("/b"),
            PathBuf::from("/a"),
            PathBuf::from("/b")
        ]),
        identity(&[PathBuf::from("/a"), PathBuf::from("/b")]),
        "order and repeats do not matter"
    );
}

#[test]
fn identity_names_attributes_only_when_there_are_any() {
    let roots = [PathBuf::from("/ab")];
    // As saved before attributes existed: one root, "ab" (below the drive, `C:`, on Windows).
    let mut before = Vec::new();
    let comps = components(&roots[0]);
    for n in [1, comps.len()] {
        before.extend_from_slice(&(n as u64).to_le_bytes());
    }
    for c in &comps {
        before.extend_from_slice(&(c.len() as u64).to_le_bytes());
        before.extend_from_slice(c);
    }
    assert_eq!(identity(&roots, AttrSet::EMPTY), before);
    let created = identity(&roots, AttrSet::CREATED);
    assert_eq!(created[..before.len()], before[..]);
    assert_eq!(created[before.len()..], [AttrSet::CREATED.bits()]);
    assert_ne!(created, identity(&roots, AttrSet::FLAGS));
}

/// Changing the attributes builds the live index again and replaces its save with one named
/// by them; the next start and the command line open that save without walking.
#[test]
fn new_attributes_rebuild_the_save_and_reopen_without_a_walk() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 3, 3, "attr");
    let roots = vec![root.clone()];
    let opens =
        |attrs: AttrSet| Store::open_read(&store, &identity(&roots, attrs.union(always()))).is_ok();
    let count = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();

    // A `dc:` word and the created time of a row: values where the file system keeps a birth
    // time, none (and no match) where it does not.
    let file = root.join("d2/attr-2-2.txt");
    let born = std::fs::symlink_metadata(&file)
        .unwrap()
        .created()
        .ok()
        .map(|t| t.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64);
    let has_created = |e: &Engine| {
        let h = e.search("attr-2-2 dc:7d", Sort::default()).unwrap();
        assert_eq!(h.refused(), None);
        assert_eq!(h.count(), u64::from(born.is_some()));
        let by_created = Sort {
            by: SortBy::Created,
            descending: false,
        };
        let rows = e.search("attr-2-2", by_created).unwrap().rows(0, 10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].created, born);
    };
    let refuses_created = |e: &Engine| {
        let h = e.search("attr-2-2 dc:7d", Sort::default()).unwrap();
        let created = Some(NotIndexed::Attribute(AttrSet::CREATED));
        assert_eq!(h.refused(), created);
        let rows = e.search("attr-2-2", Sort::default()).unwrap().rows(0, 10);
        assert_eq!(rows[0].created, None);
    };

    let app = Engine::saved(roots.clone(), store.clone());
    turn_attributes_off(&app);
    app.index_now();
    ready_with(&app, "attr-2-2", 1);
    assert!(opens(AttrSet::EMPTY));
    refuses_created(&app);
    let installs = app.shared.installs.load(Ordering::SeqCst);

    let mut s = app.settings();
    s.attributes.created = true;
    app.set_settings(s.clone()).unwrap();
    wait_until(&app, "the save keeps creation times", || {
        opens(AttrSet::CREATED) && matches!(app.status(), Status::Ready { .. })
    });
    // Built again and installed, not caught up in place; the old save no longer opens.
    assert!(app.shared.installs.load(Ordering::SeqCst) > installs);
    assert!(!opens(AttrSet::EMPTY));
    assert!(matches!(app.status(), Status::Ready { unsaved: None, .. }));
    has_created(&app);
    // Still following changes.
    std::fs::write(root.join("attr-later"), b"1").unwrap();
    ready_with(&app, "attr-later", 1);
    app.shutdown();
    drop(app);

    // The next start reads the settings and opens the save: no first walk.
    let again = Engine::saved(roots.clone(), store.clone());
    assert_eq!(again.settings(), s);
    again.index_now();
    let history = again.shared.history.lock().unwrap().clone();
    assert_eq!(
        history.first(),
        Some(&Status::CatchingUp(Progress::Starting)),
        "{history:?}"
    );
    assert!(
        !history.iter().any(|s| matches!(s, Status::Indexing(_))),
        "{history:?}"
    );
    assert_eq!(count(&again, "attr-later"), 1);
    has_created(&again);

    // The command line, with the same settings beside the save, reads it without walking.
    let cli = Engine::saved(roots.clone(), store.clone());
    cli.index_once();
    assert_eq!(
        cli.status(),
        Status::ReadOnly("read without following changes".into())
    );
    assert_eq!(count(&cli, "attr-later"), 1);
    has_created(&cli);

    // Turned off again: the save goes back to the identity without attributes.
    s.attributes.created = false;
    again.set_settings(s).unwrap();
    wait_until(&again, "the save keeps no attributes", || {
        opens(AttrSet::EMPTY) && matches!(again.status(), Status::Ready { .. })
    });
    assert!(!opens(AttrSet::CREATED));
    refuses_created(&again);
    again.shutdown();
}

/// The indexing speed changes how hard walks work, never what they find; a walk of the whole
/// index again expects what the index held.
#[test]
fn every_speed_indexes_the_same_and_a_rebuild_expects_the_old_count() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 6, 5, "speed");
    let roots = vec![root.clone()];
    let mut seen = Vec::new();
    for speed in [Speed::Background, Speed::Auto, Speed::Fast] {
        let store = base.join(format!("store-{speed:?}"));
        let app = Engine::saved(roots.clone(), store);
        turn_attributes_off(&app);
        app.set_speed(speed);
        assert_eq!(app.speed(), speed);
        app.index_now();
        ready_with(&app, "speed-5-4", 1);
        let told = |after: usize| {
            let h = app.shared.history.lock().unwrap();
            let listed = h[after..].iter().filter_map(|s| match s.progress()? {
                Progress::Listing(l) => Some(l.of()),
                _ => None,
            });
            listed.collect::<Vec<_>>()
        };
        assert!(
            told(0).iter().all(|of| of.is_none()),
            "a first index cannot tell"
        );
        assert_eq!(app.walk_attrs(), Some(app.attrs()));
        let Status::Ready { entries, .. } = app.status() else {
            unreachable!()
        };
        seen.push(entries);
        if speed == Speed::Background {
            // New attributes walk everything again, expecting what the index holds.
            let before = app.shared.history.lock().unwrap().len();
            let mut s = app.settings();
            s.attributes.created = true;
            app.set_settings(s).unwrap();
            wait_until(&app, "the walk again ends", || {
                app.attrs() == AttrSet::CREATED && matches!(app.status(), Status::Ready { .. })
            });
            // One this small may be over between two looks.
            assert!(told(before).iter().all(|of| *of == Some(entries)));
            assert_eq!(app.walk_attrs(), Some(AttrSet::CREATED));
        }
        app.shutdown();
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
}

/// A speed chosen for a walk goes back to Auto when that walk ends, in the engine itself: the
/// window that chose it may be hidden or closed by then, or see the next walk start before
/// it saw this one end, and the speed would carry over to every walk after.
#[test]
fn a_speed_lasts_until_its_walk_ends() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 3, 3, "ends");
    for speed in [Speed::Fast, Speed::Background] {
        let app = Engine::saved(vec![root.clone()], base.join(format!("store-{speed:?}")));
        app.set_speed(speed);
        app.index_now();
        ready_with(&app, "ends-2-2", 1);
        assert_eq!(app.speed(), Speed::Auto, "after a walk under {speed:?}");
        app.shutdown();
    }
}

/// A walk for new attributes that fails leaves the old index in place and following
/// changes, says so, and the next settings change tries again.
#[test]
fn a_rebuild_that_cannot_walk_keeps_the_old_index_following_changes() {
    let base = testkit::TempDir::new();
    let (a, b) = (base.join("a"), base.join("b"));
    fill(&a, 1, 1, "fa");
    fill(&b, 1, 1, "fb");
    let e = Engine::new(vec![a.clone(), b.clone()]);
    turn_attributes_off(&e);
    e.index_now();
    ready_with(&e, "fb-0-0", 1);
    let watching = e.watch_stats().unwrap();
    // A root that is gone: no walk of the roots can start.
    std::fs::remove_dir_all(&b).unwrap();
    let mut s = e.settings();
    s.attributes.created = true;
    e.set_settings(s.clone()).unwrap();
    let failed = wait_status(&e, |s| matches!(s, Status::Failed(_)));
    let Status::Failed(why) = failed else {
        unreachable!()
    };
    assert!(why.contains("new attributes"), "{why}");
    assert!(why.contains("still follows changes"), "{why}");
    assert!(Arc::ptr_eq(&watching, &e.watch_stats().unwrap()));
    assert_eq!(e.pin().unwrap().attrs(), always());
    let refused = e.search("dc:7d", Sort::default()).unwrap().refused();
    assert_eq!(refused, Some(NotIndexed::Attribute(AttrSet::CREATED)));
    // Still following changes into the old index.
    std::fs::write(a.join("d0/later-file"), b"1").unwrap();
    finds(&e, "later-file", 1);

    // The root is back; the next change of settings builds the index again.
    fill(&b, 1, 1, "fb");
    s.attributes.flags = true;
    e.set_settings(s).unwrap();
    let both = AttrSet::CREATED.union(AttrSet::FLAGS).union(always());
    wait_until(&e, "both attributes are kept", || {
        e.pin().unwrap().attrs() == both && matches!(e.status(), Status::Ready { .. })
    });
    ready_with(
        &e,
        "fb-0-0 dc:7d attrib:-h",
        u64::from(created_known(&b.join("d0/fb-0-0.txt"))),
    );
    ready_with(&e, "later-file", 1);
    e.shutdown();
}

/// A start whose settings ask for other attributes than the save keeps opens that save
/// anyway and builds the index again from it, as a settings change does: when the walk
/// fails, the save stays searchable and on disk, rather than nothing or a walk that lacks
/// what could not be read; once it succeeds, the save is replaced by one for the settings.
#[test]
fn a_start_for_other_attributes_keeps_the_save_until_it_can_walk() {
    let base = testkit::TempDir::new();
    let (a, b, store) = (base.join("a"), base.join("b"), base.join("store"));
    fill(&a, 1, 1, "fa");
    fill(&b, 1, 1, "fb");
    let roots = vec![a.clone(), b.clone()];
    let opens =
        |attrs: AttrSet| Store::open_read(&store, &identity(&roots, attrs.union(always()))).is_ok();
    let first = Engine::saved(roots.clone(), store.clone());
    turn_attributes_off(&first);
    first.index_now();
    ready_with(&first, "fb-0-0", 1);
    first.shutdown();
    drop(first);
    assert!(opens(AttrSet::EMPTY));

    // Settings changed while the app was closed; a root cannot be walked now.
    let mut s = IndexSettings::default();
    s.attributes.created = true;
    s.save(&settings_path(&store)).unwrap();
    std::fs::remove_dir_all(&b).unwrap();
    let e = Engine::saved(roots.clone(), store.clone());
    e.index_now();
    // No walk of the roots can start, for the new attributes or the old: the save is
    // searchable, without following changes.
    let Status::Failed(why) = wait_status(&e, |s| matches!(s, Status::Failed(_))) else {
        unreachable!()
    };
    assert!(why.contains("changes are not followed"), "{why}");
    let why = settings_error(&e).unwrap();
    assert!(why.contains("new attributes are not applied"), "{why}");
    assert_eq!(e.pin().unwrap().attrs(), always());
    finds(&e, "fb-0-0", 1);
    e.shutdown();
    drop(e);
    assert!(opens(AttrSet::EMPTY));
    assert!(!opens(AttrSet::CREATED));

    // The root is back: the next start builds the index for the settings and saves it.
    fill(&b, 1, 1, "fb");
    let e = Engine::saved(roots.clone(), store.clone());
    e.index_now();
    wait_until(&e, "creation times are kept", || {
        e.pin().map(|p| p.attrs()) == Some(AttrSet::CREATED.union(always()))
            && matches!(e.status(), Status::Ready { .. })
    });
    ready_with(&e, "fb-0-0", 1);
    e.shutdown();
    assert!(opens(AttrSet::CREATED));
    assert!(!opens(AttrSet::EMPTY));
}

/// A start whose rebuild for the settings' attributes is not whole (a share out of reach)
/// still follows changes under the roots it can read, with the attributes the save keeps, and
/// `settings_problem` says why. A later change of settings tries again, and so do the same
/// settings set again.
#[test]
fn a_start_whose_rebuild_is_not_whole_follows_changes_and_tries_again() {
    let base = testkit::TempDir::new();
    let (a, store) = (base.join("a"), base.join("store"));
    fill(&a, 1, 1, "fa");
    let roots = vec![a.clone()];
    let opens =
        |attrs: AttrSet| Store::open_read(&store, &identity(&roots, attrs.union(always()))).is_ok();
    let first = Engine::saved(roots.clone(), store.clone());
    turn_attributes_off(&first);
    first.index_now();
    ready_with(&first, "fa-0-0", 1);
    first.shutdown();
    drop(first);

    let mut s = IndexSettings::default();
    s.attributes.created = true;
    s.save(&settings_path(&store)).unwrap();
    let e = Engine::saved(roots.clone(), store.clone());
    *e.shared.unwhole.lock().unwrap() = Some("//nas/share cannot be reached".into());
    e.index_now();
    assert!(
        matches!(e.status(), Status::Ready { unsaved: None, .. }),
        "{:?}",
        e.status()
    );
    assert!(!e.follows_settings());
    let why = settings_error(&e).unwrap();
    assert!(why.contains("not applied yet"), "{why}");
    assert!(why.contains("//nas/share cannot be reached"), "{why}");
    assert!(matches!(
        e.settings_problem(),
        Some(crate::SettingsProblem::NotApplied(_))
    ));
    assert_eq!(e.pin().unwrap().attrs(), always());
    assert!(opens(AttrSet::EMPTY));
    std::fs::write(a.join("d0/later-file"), b"1").unwrap();
    finds(&e, "later-file", 1);

    // Another change of settings tries again; still not whole, the index keeps following.
    s.attributes.flags = true;
    e.set_settings(s.clone()).unwrap();
    let Status::Failed(why) = wait_status(&e, |s| matches!(s, Status::Failed(_))) else {
        unreachable!()
    };
    assert!(why.contains("still follows changes"), "{why}");
    assert!(!e.follows_settings());
    assert!(settings_error(&e).is_some());
    std::fs::write(a.join("d0/later-again"), b"1").unwrap();
    finds(&e, "later-again", 1);

    // The share is back: the same settings set again build the index for them.
    *e.shared.unwhole.lock().unwrap() = None;
    e.set_settings(s).unwrap();
    let both = AttrSet::CREATED.union(AttrSet::FLAGS).union(always());
    wait_until(&e, "the settings are applied", || {
        e.follows_settings() && matches!(e.status(), Status::Ready { .. })
    });
    assert_eq!(e.pin().unwrap().attrs(), both);
    assert_eq!(settings_error(&e), None);
    finds(&e, "later-again", 1);
    e.shutdown();
    assert!(opens(both));
    assert!(!opens(AttrSet::EMPTY));
}

#[test]
fn an_identity_names_its_attributes() {
    let roots = [
        Path::new("/"),
        Path::new("/a"),
        Path::new("/some/longer/place"),
    ];
    for n in 0..=roots.len() {
        let roots: Vec<PathBuf> = roots[..n].iter().map(PathBuf::from).collect();
        for attrs in (0..=u8::MAX).filter_map(AttrSet::from_bits) {
            let id = identity(&roots, attrs);
            assert_eq!(identity_attrs(&id), Some(attrs), "{roots:?}");
            assert_eq!(identity_attrs(&[&id[..], b"xy"].concat()), None);
        }
    }
    assert_eq!(identity_attrs(b"other"), None);
}

/// A save from before the index kept some attribute that no setting names (`Engine::lag`,
/// here `flags`, turned on in the settings), and an engine that takes it up under `memory`.
struct Lagging {
    _base: testkit::TempDir,
    root: PathBuf,
    store: PathBuf,
    settings: IndexSettings,
    memory: MemorySettings,
    room: Option<u64>,
}

impl Lagging {
    fn new(memory: MemorySettings) -> Lagging {
        let base = testkit::TempDir::new();
        let (root, store) = (base.join("root"), base.join("store"));
        fill(&root, 2, 3, "old");
        let mut l = Lagging {
            _base: base,
            root,
            store,
            settings: IndexSettings {
                attributes: Attributes::NONE,
                ..IndexSettings::default()
            },
            memory,
            room: Some(16 << 30),
        };
        l.settings.save(&settings_path(&l.store)).unwrap();
        let first = l.start(false);
        assert_eq!(l.kept(&first), always());
        first.shutdown();
        l.settings.attributes.flags = true;
        l.settings.save(&settings_path(&l.store)).unwrap();
        l
    }

    /// Start with a root out of reach, or with every one in reach.
    fn start(&self, away: bool) -> Engine {
        let e = Engine::saved(vec![self.root.clone()], self.store.clone());
        e.set_memory_settings(self.memory).unwrap();
        e.pretend_room(self.room);
        *e.shared.lag.lock().unwrap() = AttrSet::FLAGS;
        *e.shared.unwhole.lock().unwrap() = away.then(|| "//nas cannot be reached".into());
        e.index_now();
        wait_status(&e, |s| matches!(s, Status::Ready { .. }));
        if self.memory.profile == Profile::Tiny {
            wait_tiny(&e);
        }
        ready_with(&e, "old-0-0", 1);
        e
    }

    fn kept(&self, e: &Engine) -> AttrSet {
        match e.pin() {
            Some(s) => s.attrs(),
            None => e.tiny().unwrap().tiny().attrs(),
        }
    }

    /// Follows changes and the settings, and says nothing of what it lacks.
    fn goes_on(&self, e: &Engine, file: &str) {
        std::fs::write(self.root.join("d0").join(file), b"1").unwrap();
        finds(e, file, 1);
        assert_eq!(settings_error(e), None);
        assert!(e.follows_settings());
    }

    /// Goes on as it is while a root is away, then is built again once: whether as it was
    /// saved.
    fn kept_then_built_again(mut self) -> bool {
        let e = self.start(true);
        assert_eq!(self.kept(&e), always());
        assert_eq!(e.first_saves(), 0);
        self.goes_on(&e, "while-away");
        // Another setting is followed all the same.
        self.settings.skip_names.push("old-1-*".into());
        e.set_settings(self.settings.clone()).unwrap();
        finds(&e, "old-1-0", 0);
        wait_status(&e, |s| matches!(s, Status::Ready { .. }));
        assert_eq!(self.kept(&e), always());
        self.goes_on(&e, "after-settings");
        e.shutdown();
        drop(e);

        let e = self.start(false);
        let all = always().union(AttrSet::FLAGS);
        assert_eq!(self.kept(&e), all);
        self.goes_on(&e, "built-again");
        finds(&e, "while-away", 1);
        finds(&e, "old-1-0", 0);
        let into_its_folder = e.first_saves() == 1;
        e.shutdown();
        drop(e);
        let again = self.start(true);
        assert_eq!(self.kept(&again), all, "saved as built");
        again.shutdown();
        into_its_folder
    }
}

#[test]
fn a_save_from_before_an_attribute_waits_for_every_root_then_is_built_again() {
    let l = Lagging::new(MemorySettings::default());
    assert!(!l.kept_then_built_again());
}

#[test]
fn a_save_from_before_an_attribute_is_built_into_its_folder_when_memory_is_short() {
    let mut l = Lagging::new(MemorySettings::default());
    l.room = Some(0);
    assert!(l.kept_then_built_again());
}

#[test]
fn a_tiny_file_from_before_an_attribute_waits_for_every_root_then_is_built_again() {
    let memory = MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    };
    Lagging::new(memory).kept_then_built_again();
}

/// Whether the file system keeps a birth time for `p`.
fn created_known(p: &Path) -> bool {
    std::fs::symlink_metadata(p).unwrap().created().is_ok()
}

/// An index walked with one attribute on keeps exactly that one, with the values the file
/// system gives, answers its words, refuses the others, and follows changes to it.
#[cfg(unix)]
#[test]
fn a_walked_index_keeps_each_attribute_it_is_set_to() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let base = testkit::TempDir::new();
    let root = base.join("root");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("plain-file.txt"), b"abc").unwrap();
    std::fs::write(sub.join(".dot-file"), b"1").unwrap();
    std::fs::write(sub.join("locked-file"), b"1").unwrap();
    let mode = |name: &str, m: u32| {
        std::fs::set_permissions(sub.join(name), std::fs::Permissions::from_mode(m)).unwrap()
    };
    mode("locked-file", 0o444);
    let secs = |t: std::time::SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let meta = |name: &str| std::fs::symlink_metadata(sub.join(name)).unwrap();
    let row = |e: &Engine, name: &str| {
        let rows = e.search(name, Sort::default()).unwrap().rows(0, 100);
        rows.into_iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("{name}"))
    };
    let count = |e: &Engine, q: &str| {
        let h = e.search(q, Sort::default()).unwrap();
        assert_eq!(h.refused(), None, "{q}");
        h.count()
    };
    // The files made here are owned by this process's effective user.
    let me = meta("plain-file.txt").uid();
    assert_eq!(std::fs::metadata(&base).unwrap().uid(), me);

    let words = [
        (AttrSet::CREATED, "dc:7d"),
        (AttrSet::ACCESSED, "da:7d"),
        (AttrSet::OWNER, "owner:0"),
        (AttrSet::FLAGS, "attrib:h"),
    ];
    for (attr, _) in words {
        let e = Engine::new(vec![root.clone()]);
        let mut s = e.settings();
        s.attributes = Attributes {
            created: attr == AttrSet::CREATED,
            accessed: attr == AttrSet::ACCESSED,
            owner: attr == AttrSet::OWNER,
            flags: attr == AttrSet::FLAGS,
        };
        e.set_settings(s).unwrap();
        assert_eq!(settings_error(&e), None, "owner is indexed here");
        e.index_now();
        assert_eq!(e.pin().unwrap().attrs(), attr.union(always()));
        for (other, word) in words {
            let h = e.search(word, Sort::default()).unwrap();
            let refused = (other != attr).then_some(NotIndexed::Attribute(other));
            assert_eq!(h.refused(), refused, "{word} with {attr:?}");
        }
        let plain = row(&e, "plain-file.txt");
        match attr {
            AttrSet::CREATED => {
                let born = meta("plain-file.txt").created().ok().map(secs);
                assert_eq!(plain.created, born);
                assert_eq!(count(&e, "plain-file dc:7d"), u64::from(born.is_some()));
                assert_eq!(count(&e, "plain-file dc:<2000"), 0);
            }
            AttrSet::ACCESSED => {
                // Nothing reads the file: its access time is the one it was made with.
                let read = secs(meta("plain-file.txt").accessed().unwrap());
                assert_eq!(plain.accessed, Some(read));
                assert_eq!(count(&e, "plain-file da:7d"), 1);
                assert_eq!(count(&e, "plain-file da:<2000"), 0);
            }
            AttrSet::OWNER => {
                assert_eq!(plain.owner, Some(users::name_of(me)));
                assert_eq!(count(&e, &format!("file owner:{me}")), 3);
                let other = if me == 0 { 1 } else { 0 };
                assert_eq!(count(&e, &format!("file owner:{other}")), 0);
                let by_owner = Sort {
                    by: SortBy::Owner,
                    descending: false,
                };
                assert_eq!(e.search("file", by_owner).unwrap().refused(), None);
            }
            AttrSet::FLAGS => {
                assert_eq!(plain.flags, Some(0));
                assert_eq!(row(&e, ".dot-file").flags, Some(Flags::HIDDEN));
                assert_eq!(row(&e, "locked-file").flags, Some(Flags::READONLY));
                assert_eq!(count(&e, "file attrib:h"), 1);
                assert_eq!(count(&e, "file attrib:r"), 1);
                assert_eq!(count(&e, "file attrib:-h-r"), 1);
                // A chmod reaches the index through the watcher.
                mode("plain-file.txt", 0o444);
                ready_with(&e, "plain-file attrib:r", 1);
                assert_eq!(row(&e, "plain-file.txt").flags, Some(Flags::READONLY));
                mode("plain-file.txt", 0o644);
                ready_with(&e, "plain-file attrib:r", 0);
            }
            _ => unreachable!(),
        }
        for (other, get) in [
            (AttrSet::CREATED, plain.created.is_some()),
            (AttrSet::ACCESSED, plain.accessed.is_some()),
            (AttrSet::OWNER, plain.owner.is_some()),
            (AttrSet::FLAGS, plain.flags.is_some()),
        ] {
            if other != attr {
                assert!(!get, "{other:?} is not kept with {attr:?}");
            }
        }
        e.shutdown();
    }
}

/// A few folders cut short among many do not stop a rebuild; a share that dropped (many cut
/// short, or much less found than the index holds) does.
#[test]
fn a_few_folders_cut_short_do_not_stop_a_rebuild() {
    // Three folders of a NAS out of a hundred thousand.
    assert!(few_cut_short(3, 100_000, 5_000_000, Some(5_100_000)));
    assert!(few_cut_short(3, 100_000, 5_000_000, None));
    // The share dropped after its first folders.
    assert!(!few_cut_short(20, 21, 40, Some(5_000_000)));
    assert!(!few_cut_short(3_000, 100_000, 5_000_000, None));
    // Few cut short, but they held most of what the index has.
    assert!(!few_cut_short(1, 1_000, 10_000, Some(5_000_000)));
}

/// A rebuild walks with a failure log of its own. The old index's watcher keeps retrying the
/// folders in the engine's meanwhile, for the old index, so the rebuild's walk must not empty
/// that log, and a rebuild that is not used leaves it as it was; one that is used puts its own
/// log in its place, which the new watcher retries.
#[test]
fn a_rebuild_keeps_its_own_failure_log_until_its_index_is_installed() {
    let base = testkit::TempDir::new();
    let (a, store) = (base.join("a"), base.join("store"));
    fill(&a, 1, 1, "fa");
    let e = Engine::saved(vec![a.clone()], store.clone());
    turn_attributes_off(&e);
    e.index_now();
    ready_with(&e, "fa-0-0", 1);
    let old = e.shared.failures.lock().unwrap().clone();
    assert!(old.snapshot().is_empty());
    // A folder the old watcher is to walk again later.
    old.record(&a.join("d0"), FailureKind::ReadError, &"timed out", true);
    assert_eq!(e.failed_folders().total(), 1);

    // Not whole: the old index stays, and so does its log.
    *e.shared.unwhole.lock().unwrap() = Some("//nas/share cannot be reached".into());
    let mut s = IndexSettings::default();
    s.attributes.created = true;
    e.set_settings(s.clone()).unwrap();
    let Status::Failed(why) = wait_status(&e, |s| matches!(s, Status::Failed(_))) else {
        unreachable!()
    };
    assert!(why.contains("still follows changes"), "{why}");
    assert!(Arc::ptr_eq(&e.shared.failures.lock().unwrap(), &old));
    assert_eq!(e.failed_folders().total(), 1);

    // Whole: the new index comes with what its own walk could not list, which is nothing.
    *e.shared.unwhole.lock().unwrap() = None;
    e.set_settings(s).unwrap();
    wait_until(&e, "the settings are applied", || {
        e.follows_settings() && matches!(e.status(), Status::Ready { .. })
    });
    assert!(!Arc::ptr_eq(&e.shared.failures.lock().unwrap(), &old));
    assert!(e.failed_folders().is_empty());
    // The rebuild's walk of every root did not touch the old watcher's log.
    assert_eq!(old.snapshot().total(), 1);
    e.shutdown();
}
