//! The places the settings name, and indexes that follow them.

use super::support::*;
use crate::*;
use index_core::Store;

/// Without folders named by the caller the engine walks the places marked Index. Adding one
/// builds the index again for the new folders, names the save by them, and the next start
/// opens that save; a place marked Leave out inside one is walked around, and a place marked
/// Index inside that is walked again.
#[test]
fn places_choose_the_folders_walked() {
    let base = testkit::TempDir::new();
    let (a, b, store) = (base.join("a"), base.join("b"), base.join("store"));
    for d in [a.join("tmp/keep"), a.join("docs"), b.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(a.join("docs/in-a.txt"), b"1").unwrap();
    std::fs::write(a.join("tmp/scratch-file.txt"), b"1").unwrap();
    std::fs::write(a.join("tmp/keep/kept-file.txt"), b"1").unwrap();
    std::fs::write(b.join("in-b.txt"), b"1").unwrap();
    let only_a = IndexSettings {
        places: vec![
            Place::index(&a),
            Place::leave_out(a.join("tmp")),
            Place::index(a.join("tmp/keep")),
        ],
        ..IndexSettings::default()
    };
    only_a.save(&settings_path(&store)).unwrap();
    let count = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();
    let app = Engine::saved(Vec::new(), store.clone());
    assert_eq!(app.roots(), vec![a.clone()]);
    app.index_now();
    assert_eq!(count(&app, "in-a"), 1);
    assert_eq!(count(&app, "in-b"), 0);
    assert_eq!(count(&app, "scratch-file"), 0);
    assert_eq!(count(&app, "kept-file"), 1);

    let mut both = only_a.clone();
    both.places.push(Place::index(&b));
    app.set_settings(both.clone()).unwrap();
    finds(&app, "in-b", 1);
    wait_for_roots(&app, &[a.clone(), b.clone()]);
    assert_eq!(count(&app, "in-a"), 1);
    assert_eq!(count(&app, "kept-file"), 1);
    app.shutdown();
    drop(app);

    let again = Engine::saved(Vec::new(), store.clone());
    assert_eq!(again.settings(), both);
    again.index_now();
    assert_eq!(count(&again, "in-b"), 1);
    assert_eq!(count(&again, "scratch-file"), 0);
    again.shutdown();
}

/// Wait until the engine walks `want`. After a change of places the index has the new entries
/// as soon as the writer applies them; the roots change a moment later, once the engine hears
/// that the watcher is done (`Engine::change_places`), so a test that saw the entries may not
/// see the roots yet on a busy machine.
fn wait_for_roots(e: &Engine, want: &[PathBuf]) {
    wait_until(e, "the roots follow the places", || e.roots() == want);
}

/// Places changed while the app runs are changed in the index by the watcher that follows it:
/// what is no longer indexed goes, only what is new is walked, and the index is not built
/// again. Each time it then shows what a fresh index of the same places shows, and so does the
/// save opened at the next start, without being built again; also when the places changed
/// while the app was closed.
#[test]
fn changing_places_changes_the_index_without_building_it_again() {
    let base = testkit::TempDir::new();
    // Beside the folders indexed, not among them: the save changes its own folder's parent,
    // which, above the roots, nothing follows and a fresh walk would read anew.
    let aside = testkit::TempDir::new();
    let store = aside.join("store");
    let (a, b) = (base.join("a"), base.join("b"));
    for f in [
        "a/docs/in-a.txt",
        "a/tmp/scratch-file.txt",
        "a/tmp/keep/kept-file.txt",
        "b/in-b.txt",
        "c/in-c.txt",
    ] {
        std::fs::create_dir_all(base.join(f).parent().unwrap()).unwrap();
        std::fs::write(base.join(f), f.as_bytes()).unwrap();
    }
    let rows = |e: &Engine| -> Vec<(PathBuf, bool, u64, i64)> {
        let h = e.search("", Sort::default()).unwrap();
        let n = h.count() as usize;
        let mut v: Vec<_> = h
            .rows(0, n)
            .into_iter()
            .filter(|r| r.path.starts_with(&base))
            .map(|r| (r.path, r.is_dir, r.size, r.modified))
            .collect();
        v.sort();
        v
    };
    let fresh = |places: &[Place]| {
        let base = testkit::TempDir::new();
        let other = base.join("store");
        let settings = IndexSettings {
            places: places.to_vec(),
            ..IndexSettings::default()
        };
        settings.save(&settings_path(&other)).unwrap();
        let e = Engine::saved(Vec::new(), other.clone());
        e.index_now();
        let got = rows(&e);
        e.shutdown();
        got
    };
    let wait_for = |e: &Engine, want: &[(PathBuf, bool, u64, i64)]| {
        wait_until(e, "the rows are those of the places", || {
            rows(e) == want && matches!(e.status(), Status::Ready { .. })
        });
    };

    let mut places = vec![Place::index(&a)];
    IndexSettings {
        places: places.clone(),
        ..IndexSettings::default()
    }
    .save(&settings_path(&store))
    .unwrap();
    let app = Engine::saved(Vec::new(), store.clone());
    app.index_now();
    assert_eq!(rows(&app), fresh(&places));
    let watcher = app.watch_stats().expect("following changes");
    let change = |places: &[Place]| {
        let mut s = app.settings();
        s.places = places.to_vec();
        app.set_settings(s).unwrap();
        wait_for(&app, &fresh(places));
        let now = app.watch_stats().unwrap();
        assert!(
            Arc::ptr_eq(&watcher, &now),
            "the same watcher: no rebuild, no catch-up"
        );
    };
    // A drive or share added, a folder left out with one inside it kept, the kept one taken
    // back, and a root taken away.
    places.push(Place::index(&b));
    change(&places);
    wait_for_roots(&app, &[a.clone(), b.clone()]);
    places.push(Place::leave_out(a.join("tmp")));
    places.push(Place::index(a.join("tmp/keep")));
    change(&places);
    places.pop();
    change(&places);
    places.retain(|p| p.path != a);
    change(&places);
    wait_for_roots(&app, std::slice::from_ref(&b));
    app.shutdown();
    drop(app);

    // The save opens as it is, under the name it was made with.
    let named = Store::saved_identity(&store).unwrap();
    let again = Engine::saved(Vec::new(), store.clone());
    again.index_now();
    assert_eq!(rows(&again), fresh(&places));
    again.shutdown();
    let name = || Store::saved_identity(&store).unwrap();
    assert_eq!(name(), named, "opened, not built again");
    drop(again);

    // Changed while closed: the old root's entries go, the new root is walked.
    let places = vec![Place::index(base.join("c"))];
    IndexSettings {
        places: places.clone(),
        ..IndexSettings::default()
    }
    .save(&settings_path(&store))
    .unwrap();
    let last = Engine::saved(Vec::new(), store.clone());
    last.index_now();
    wait_for(&last, &fresh(&places));
    last.shutdown();
    assert_eq!(name(), named, "opened, not built again");
}

/// A place marked Index that is gone (a folder deleted since, or one on a share that is not
/// mounted now) does not stop the others being indexed: it is waited for, as a share out of
/// reach is, and indexed once it is there.
#[test]
fn a_place_that_is_gone_does_not_stop_the_others() {
    let base = testkit::TempDir::new();
    let (a, gone, store) = (base.join("a"), base.join("gone"), base.join("store"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::write(a.join("in-a.txt"), b"1").unwrap();
    assert!(base.exists());
    assert!(!gone.exists());
    IndexSettings {
        places: vec![Place::index(&a), Place::index(&gone)],
        ..IndexSettings::default()
    }
    .save(&settings_path(&store))
    .unwrap();
    let count = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();

    let app = Engine::saved(Vec::new(), store.clone());
    app.index_now();
    assert_eq!(count(&app, "in-a"), 1, "{:?}", app.status());
    // Once it is there it is walked.
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::write(gone.join("in-gone.txt"), b"1").unwrap();
    finds(&app, "in-gone", 1);
    app.shutdown();
    drop(app);

    // Named by the caller, a folder that is not there is still a mistake that fails.
    let given = Engine::new(vec![a.clone(), base.join("missing")]);
    given.index_now();
    assert!(
        matches!(given.status(), Status::Failed(_)),
        "{:?}",
        given.status()
    );
}

/// A place deleted while the app was closed loses its entries at the next start: it is gone,
/// not out of reach, so the catch-up removes them as for any folder that is gone, while the
/// other places are caught up as usual.
#[test]
fn a_place_deleted_while_closed_loses_its_entries() {
    let base = testkit::TempDir::new();
    let (a, b, store) = (base.join("a"), base.join("b"), base.join("store"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("in-a.txt"), b"1").unwrap();
    std::fs::write(b.join("in-b.txt"), b"1").unwrap();
    IndexSettings {
        places: vec![Place::index(&a), Place::index(&b)],
        ..IndexSettings::default()
    }
    .save(&settings_path(&store))
    .unwrap();
    let count = |e: &Engine, q: &str| e.search(q, Sort::default()).unwrap().count();

    let app = Engine::saved(Vec::new(), store.clone());
    app.index_now();
    assert_eq!(count(&app, "in-b"), 1, "{:?}", app.status());
    app.shutdown();
    drop(app);

    std::fs::remove_dir_all(&b).unwrap();
    assert!(!b.exists());
    let again = Engine::saved(Vec::new(), store.clone());
    again.index_now();
    finds(&again, "in-b", 0);
    assert_eq!(count(&again, "in-a"), 1);
    assert!(
        !matches!(again.status(), Status::Failed(_)),
        "{:?}",
        again.status()
    );
    again.shutdown();
}

/// The places are made from the home folder once. An app from before places saved its
/// settings only when they were set, so an index saved in the folder counts as a run of it,
/// as a settings file without places does: both are upgraded (`ingest::upgraded`, which keeps
/// the shares mounted under home), and only a folder with neither starts fresh. A file
/// written since places is never upgraded again, whatever places it holds.
#[test]
fn places_are_made_once_and_an_old_index_counts_as_a_run() {
    let home = oskit::dirs::home().expect("a home folder");
    let base = testkit::TempDir::new();
    let (a, store) = (base.join("a"), base.join("store"));
    std::fs::create_dir_all(&a).unwrap();
    assert!(!indexed_before(&store));
    // An old app's run: an index saved, no settings file.
    let old = Engine::saved(vec![a.clone()], store.clone());
    old.index_now();
    old.shutdown();
    drop(old);
    assert!(!settings_path(&store).exists());
    assert!(indexed_before(&store));
    let up = Engine::saved(Vec::new(), store.clone());
    assert_eq!(up.settings().places, ingest::upgraded(&[], &home));
    assert!(!up.settings().before_places);
    drop(up);
    // Saved in the new form, it is read as it is from then on.
    let saved = IndexSettings::load(&settings_path(&store)).unwrap();
    assert!(!saved.before_places);
    assert_eq!(saved.places, ingest::upgraded(&[], &home));

    // A file from before places: its skipped folders are kept, below the home folder.
    std::fs::write(settings_path(&store), "skip_path = /x\n").unwrap();
    let up = Engine::saved(Vec::new(), store.clone());
    let want = ingest::upgraded(&[Place::leave_out("/x")], &home);
    assert_eq!(up.settings().places, want);
    drop(up);

    // Written since places with no folder marked Index: kept as it is, not upgraded again.
    let none = IndexSettings {
        places: vec![Place::leave_out("/x")],
        ..IndexSettings::default()
    };
    none.save(&settings_path(&store)).unwrap();
    assert_eq!(Engine::saved(Vec::new(), store.clone()).settings(), none);
}
