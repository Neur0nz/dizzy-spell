//! What is told of a walk, whatever builds the index and however it is stored. Every other test
//! that indexes checks `Status::then` too: `Shared::put_status` fails on a path that breaks it.

use super::support::*;
use crate::status::CUT_SHORT;
use crate::*;
use ingest::Place;

/// Statuses of every kind. The counts matter to `Status::then` only by which is larger, and the
/// estimates by whether they are the same: three of one and two of the other show every case.
fn each_status() -> Vec<Status> {
    let mut all = vec![
        Status::Idle,
        Status::Ready {
            entries: 1,
            unsaved: None,
        },
        Status::ReadOnly("why".into()),
        Status::Failed("why".into()),
    ];
    let mut far = vec![Progress::Starting, Progress::Finishing];
    for n in 1..=3 {
        far.extend([None, Some(2), Some(3)].map(|of| Progress::listing(n, of)));
    }
    all.extend(far.iter().map(|p| Status::Indexing(*p)));
    all.extend(far.iter().map(|p| Status::CatchingUp(*p)));
    all
}

/// Whether a client that was told `a` may be told `b` next.
fn follows(a: &Status, b: &Status) -> bool {
    let same_walk = std::mem::discriminant(a) == std::mem::discriminant(b);
    match (a.progress().filter(|_| same_walk), b.progress()) {
        // Any end of a walk, and the start of any.
        (_, None | Some(Progress::Starting)) => true,
        (None, Some(_)) => false,
        (Some(Progress::Starting), Some(_)) => true,
        (Some(Progress::Listing(a)), Some(Progress::Listing(b))) => {
            a.of() == b.of() && a.entries() <= b.entries()
        }
        (Some(Progress::Listing(_)), Some(Progress::Finishing)) => true,
        (Some(Progress::Finishing), Some(b)) => b == Progress::Finishing,
    }
}

/// The proof that no order of reports makes what is told go backwards: `then` looks at the last
/// status told and the next alone, so every pair of them is every step of every sequence.
#[test]
fn whatever_is_reported_what_is_told_never_goes_back() {
    let all = each_status();
    for a in &all {
        for b in &all {
            let told = a.then(b.clone());
            assert!(follows(a, &told), "{a:?}, then {b:?}: told {told:?}");
            assert!(!follows(a, b) || told == *b, "{a:?}: {b:?} is kept");
            let kind = std::mem::discriminant;
            assert_eq!(kind(&told), kind(b), "{a:?}: {told:?} for {b:?}");
        }
    }
}

/// Work that ends without saying so, by an early return or a panic, does not leave "catching up"
/// there for good.
#[test]
fn a_walk_is_not_told_once_nothing_indexes() {
    let app = Engine::new(Vec::new());
    let walking = || Status::CatchingUp(Progress::Starting);
    let outer = app.job();
    {
        let _inner = app.job();
        app.report(None, walking());
    }
    assert_eq!(app.status(), walking(), "the outer one goes on");
    drop(outer);
    assert_eq!(app.status(), Status::Failed(CUT_SHORT.into()));

    let e = app.clone();
    let died = std::thread::spawn(move || {
        let _job = e.job();
        e.report(None, walking());
        panic!("on purpose");
    });
    assert!(died.join().is_err());
    assert_eq!(app.status(), Status::Failed(CUT_SHORT.into()));

    // One that said how it ended is left as it is.
    let job = app.job();
    app.report(None, Status::ReadOnly("why".into()));
    drop(job);
    assert_eq!(app.status(), Status::ReadOnly("why".into()));
}

/// Asked for twice at once, with new settings between, the index is still built one walk at a
/// time: what either tells is not told over the other.
#[test]
fn walks_asked_for_at_once_come_one_after_the_other() {
    let root = testkit::TempDir::new();
    fill(&root, 3, 4, "told");
    let app = Engine::new(vec![root.to_path_buf()]);
    app.index_now();
    std::thread::scope(|s| {
        for name in ["d0", "d1", "d2"] {
            let app = &app;
            s.spawn(move || {
                let mut settings = app.settings();
                settings.skip_names = vec![name.into()];
                app.set_settings(settings).unwrap();
                app.index_now();
            });
        }
    });
    ready_with(&app, "told-", 8);
    let told = lock(&app.shared.history).clone();
    for w in told.windows(2) {
        assert!(follows(&w[0], &w[1]), "{told:?}");
    }
    app.shutdown();
}

/// Do `what`, wait until the engine is done with it, and check what it told meanwhile. `lists`
/// when it has to list folders: a walk that does not say so is one a client sees nothing of.
fn told(app: &Engine, name: &str, lists: bool, what: impl FnOnce()) {
    let from = lock(&app.shared.history).len();
    what();
    let since = || lock(&app.shared.history)[from..].to_vec();
    wait_until(app, name, || {
        let walked = since().iter().any(|s| s.progress().is_some());
        walked && app.shared.jobs.load(Ordering::SeqCst) == 0
    });
    let told = since();
    for w in told.windows(2) {
        assert!(follows(&w[0], &w[1]), "{name}: {told:?}");
    }
    let finishing = |s: &Status| s.progress() == Some(Progress::Finishing);
    assert!(!lists || told.iter().any(finishing), "{name}: {told:?}");
    // The walk's last word, before how it ended.
    for w in told.windows(2) {
        if matches!(w[0].progress(), Some(Progress::Listing(_))) {
            assert!(w[1].progress().is_some(), "{name}: {told:?}");
        }
    }
    let ready = |s: &Status| matches!(s, Status::Ready { .. });
    assert!(told.last().is_some_and(ready), "{name}: {told:?}");
}

/// The counts a client shows add up: the index's own, and its places'.
fn adds_up(app: &Engine, name: &str, files: u64) {
    ready_with(app, "told-", files);
    let places = app.shared.roots();
    wait_until(app, &format!("{name}: the counts agree"), || {
        let Status::Ready { entries, .. } = app.status() else {
            return false;
        };
        let c = app.place_counts(&places).unwrap();
        // The folders above the places are the index's too.
        let inside: u64 = c.places.iter().map(|p| p.1).sum();
        c.total == entries && files < inside && inside <= entries
    });
}

/// Everything that builds the index or brings it up to date, with the index held as `profile`
/// says.
fn every_way(profile: Profile) {
    let base = testkit::TempDir::new();
    let aside = testkit::TempDir::new();
    let (a, b) = (base.join("a"), base.join("b"));
    fill(&a, 3, 4, "told");
    fill(&b, 2, 5, "told");
    let (store, other) = (aside.join("store"), aside.join("other"));
    std::fs::create_dir_all(&other).unwrap();
    let start = |profile| {
        let app = Engine::saved(Vec::new(), store.clone());
        app.set_memory_settings(MemorySettings {
            limit: MemoryLimit::Auto,
            profile,
        })
        .unwrap();
        app
    };
    let set = |app: &Engine, change: &dyn Fn(&mut IndexSettings)| {
        let mut s = app.settings();
        change(&mut s);
        app.set_settings(s).unwrap();
    };
    let places = |of: &[&PathBuf]| of.iter().map(Place::index).collect::<Vec<_>>();

    IndexSettings {
        places: places(&[&a]),
        ..IndexSettings::default()
    }
    .save(&settings_path(&store))
    .unwrap();
    let app = start(profile);
    told(&app, "a first index", true, || app.index_now());
    adds_up(&app, "a first index", 12);
    told(&app, "built again", true, || app.rebuild_index().unwrap());
    adds_up(&app, "built again", 12);
    told(&app, "a place added", true, || {
        set(&app, &|s| s.places = places(&[&a, &b]))
    });
    adds_up(&app, "a place added", 22);
    told(&app, "a place removed", false, || {
        set(&app, &|s| s.places = places(&[&b]))
    });
    adds_up(&app, "a place removed", 10);
    told(&app, "a name left out", true, || {
        set(&app, &|s| s.skip_names = vec!["d1".into()])
    });
    adds_up(&app, "a name left out", 5);
    told(&app, "one more column", true, || {
        set(&app, &|s| s.attributes.accessed = true)
    });
    adds_up(&app, "one more column", 5);
    app.set_index_folder(Some(&other)).unwrap();
    app.shutdown();
    let end = app.status();
    assert!(end.progress().is_none(), "{end:?}");
    drop(app);

    // What changed while it was closed, with the index moved to another folder.
    std::fs::write(b.join("d0/told-new.txt"), b"x").unwrap();
    let app = start(profile);
    told(&app, "the next start", false, || app.index_now());
    adds_up(&app, "the next start", 6);
    app.shutdown();
    drop(app);

    // The index held another way from the next start on.
    for next in Profile::ALL.into_iter().filter(|p| *p != profile) {
        let app = start(next);
        let name = format!("then {next:?}");
        told(&app, &name, false, || app.index_now());
        adds_up(&app, &name, 6);
        app.shutdown();
    }

    // Read by a client that follows nothing.
    let once = start(profile);
    once.index_once();
    assert!(matches!(once.status(), Status::ReadOnly(_)));
    assert!(lock(&once.shared.history)
        .iter()
        .all(|s| s.progress().is_none()));
}

#[test]
fn every_way_to_index_tells_how_far_it_is_under_auto() {
    every_way(Profile::Auto);
}

#[test]
fn every_way_to_index_tells_how_far_it_is_in_memory() {
    every_way(Profile::Full);
}

#[test]
fn every_way_to_index_tells_how_far_it_is_packed() {
    every_way(Profile::Packed);
}

#[test]
fn every_way_to_index_tells_how_far_it_is_with_rows_on_disk() {
    every_way(Profile::RowsOnDisk);
}

#[test]
fn every_way_to_index_tells_how_far_it_is_from_the_tiny_file() {
    every_way(Profile::Tiny);
}
