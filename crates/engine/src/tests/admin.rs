//! When Windows may ask for administrator rights (`IndexSettings::admin_access`): for what the
//! person just did, and for nothing the engine does by itself.

use super::support::*;
use crate::start::{may_ask, most_for_tables, Cause};
use crate::*;

#[test]
fn windows_may_ask_only_for_what_the_person_just_did() {
    for damaged in [false, true] {
        assert!(may_ask(true, Cause::Asked, damaged));
        assert_eq!(may_ask(true, Cause::Settings, damaged), !damaged);
        assert!(!may_ask(true, Cause::Unasked, damaged));
        for cause in [Cause::Asked, Cause::Settings, Cause::Unasked] {
            assert!(!may_ask(false, cause, damaged));
        }
    }
}

/// The listings leave most of the memory limit, as of what is free, to the index built from
/// them.
#[test]
fn the_listings_take_a_third_of_what_there_is() {
    const G: u64 = 1 << 30;
    assert_eq!(most_for_tables(None, Some(6 * G)), 2 * G);
    assert_eq!(most_for_tables(Some(3 * G), Some(6 * G)), G);
    assert_eq!(most_for_tables(Some(6 * G), Some(3 * G)), G);
    assert_eq!(most_for_tables(Some(3 * G), None), G);
}

/// Whether each walk since the last call might have asked.
fn asked(e: &Engine) -> Vec<bool> {
    std::mem::take(&mut *e.shared.may_ask.lock().unwrap())
}

/// The settings of an index of `root` with administrator access.
fn with_access(root: &Path) -> IndexSettings {
    IndexSettings {
        places: vec![Place::index(root)],
        admin_access: true,
        ..IndexSettings::default()
    }
}

/// An engine that a window opens, with `settings` saved before.
fn window(settings: &IndexSettings, store: &Path) -> Engine {
    settings.save(&settings_path(store)).unwrap();
    let e = Engine::saved(Vec::new(), store.to_path_buf());
    e.shared.window_first.store(true, Ordering::Relaxed);
    e
}

fn follows(e: &Engine) {
    wait_until(e, "the settings are followed", || {
        e.follows_settings() && matches!(e.status(), Status::Ready { .. })
    });
}

/// Have the index built again once nothing else changes it: the thread that followed the last
/// settings may still be at its end.
fn rebuild(e: &Engine) {
    wait_until(e, "the index is built again", || e.rebuild_index().is_ok());
}

/// A window that opens has its first index made, or a damaged save or one from before an
/// attribute made again: none of it is what the person asked for just now.
#[test]
fn a_start_never_asks() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 3, "start");
    let mut settings = with_access(&root);
    let start = |settings: &IndexSettings| {
        let e = window(settings, &store);
        *e.shared.lag.lock().unwrap() = AttrSet::FLAGS;
        e.index_now();
        follows(&e);
        finds(&e, "start-", 6);
        e
    };
    let e = start(&settings);
    assert_eq!(asked(&e), [false], "the first index");
    e.shutdown();
    drop(e);

    for f in index_files(&store) {
        std::fs::write(store.join(f), b"damaged").unwrap();
    }
    let e = start(&settings);
    assert_eq!(asked(&e), [false], "a save that does not open");
    e.shutdown();
    drop(e);

    settings.attributes.flags = true;
    let e = start(&settings);
    let all = asked(&e);
    assert!(!all.is_empty() && !all.contains(&true), "{all:?}");
    e.shutdown();
}

/// An index found damaged while it is used is built again without a question.
#[test]
fn mending_a_damaged_index_never_asks() {
    let base = testkit::TempDir::new();
    let (root, store) = (base.join("root"), base.join("store"));
    fill(&root, 2, 3, "mend");
    let e = window(&with_access(&root), &store);
    e.index_now();
    e.shutdown();
    drop(e);
    let e = window(&with_access(&root), &store);
    *e.shared.fail_audit.lock().unwrap() = Some("a crafted part".into());
    let installs = || e.shared.installs.load(Ordering::SeqCst);
    e.index_now();
    let opened = installs();
    wait_until(&e, "the damaged index is built again", || {
        installs() > opened && e.shared.damaged.lock().unwrap().is_none()
    });
    let all = asked(&e);
    assert!(!all.is_empty() && !all.contains(&true), "{all:?}");
    e.shutdown();
}

/// A rebuild, other attributes and a place added are asked about, unless the setting is off.
#[test]
fn what_the_person_does_may_ask() {
    let base = testkit::TempDir::new();
    let (root, more, store) = (base.join("root"), base.join("more"), base.join("store"));
    fill(&root, 2, 3, "do");
    fill(&more, 2, 3, "do");
    let e = window(&with_access(&root), &store);
    e.index_now();
    follows(&e);
    asked(&e);
    rebuild(&e);
    assert_eq!(asked(&e), [true]);

    let mut settings = e.settings();
    settings.places.push(Place::index(&more));
    e.set_settings(settings.clone()).unwrap();
    follows(&e);
    finds(&e, "do-", 12);
    assert_eq!(asked(&e), [true]);

    settings.attributes.flags = true;
    e.set_settings(settings.clone()).unwrap();
    follows(&e);
    assert!(asked(&e).ends_with(&[true]));

    settings.admin_access = false;
    e.set_settings(settings).unwrap();
    rebuild(&e);
    assert_eq!(asked(&e), [false]);
    e.shutdown();
}

/// Where nothing could be indexed, the person picks another folder for the index, and waits for
/// it to be made.
#[test]
fn an_index_made_once_the_person_picked_its_folder_may_ask() {
    let base = testkit::TempDir::new();
    let root = base.join("root");
    fill(&root, 5, 20, "pick");
    let e = on_a_drive_with(1000, &root, &base.join("store"), Profile::Tiny);
    let settings = IndexSettings {
        admin_access: true,
        ..e.settings()
    };
    e.set_settings(settings).unwrap();
    e.pretend_room(Some(0));
    e.index_now();
    assert!(matches!(e.status(), Status::Failed(_)), "{:?}", e.status());
    assert_eq!(asked(&e), [false]);
    e.pretend_free_space(None);
    assert!(e.index_if_stopped());
    finds(&e, "pick-", 100);
    assert_eq!(asked(&e), [true]);
    e.shutdown();
}
