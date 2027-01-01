//! The index's state on every surface that says it, in every state it can be in: no number that
//! says nothing (a 0 for what is not known or not begun), and no empty place for one.
//!
//! A new surface, or a new state, belongs in the lists here. What fails is worded in
//! `appcore::status`.

use super::testing::{count, placed, touch_window, Live};
use super::*;
use appcore::settings::{Applying, Rebuild};
use engine::admin::Reading;
use engine::{FailedFolders, FlightNow, FolderFailure, Progress, ShareNow, Storage, WalkNow};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// What is wrong with `words` as something said of the index, if anything is.
fn wrong(words: &str) -> Option<&'static str> {
    // The readout in the bottom bar has its parts further apart.
    let words = words.replace("  \u{b7}  ", " \u{b7} ");
    // An empty field, or a widget's way to leave something out.
    if words.is_empty() {
        return None;
    }
    if words.contains("  ") {
        return Some("a gap where something should be");
    }
    if words.split(" \u{b7} ").any(|part| part.trim().is_empty()) {
        return Some("an empty part");
    }
    if matches!(
        words.trim(),
        "\u{2026}" | "-" | "\u{2013}" | "\u{2014}" | "?"
    ) {
        return Some("a mark in place of a number");
    }
    let no_number = |w: &str| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric());
        // "0", "0%", "0.0"; also what a sum gone wrong prints.
        let digits = w.trim_end_matches('%');
        let zero = !digits.is_empty() && digits.chars().all(|c| matches!(c, '0' | '.'));
        zero || matches!(w, "NaN" | "inf" | "None")
    };
    let mut each = words.split_whitespace();
    each.any(no_number).then_some("a number that says nothing")
}

#[test]
fn what_is_wrong_is_seen() {
    for bad in [
        "Catching up \u{b7} 0 found \u{b7} 0 a second",
        "Catching up, 0 so far",
        "each listing waiting  against  before",
        "Live \u{b7} ",
        "\u{2026}",
        "Rescanning a share for 0 s.",
        "Indexing, 0%",
        "0.0 ms",
        "(0 at most)",
    ] {
        assert!(wrong(bad).is_some(), "{bad:?}");
    }
    for good in [
        "1,000 entries",
        "RAM 1 MB  \u{b7}  CPU 0.4%",
        "100%",
        "",
        "10 a second",
    ] {
        assert_eq!(wrong(good), None, "{good:?}");
    }
}

/// Every state, by a name for the failure.
fn states() -> Vec<(String, Status)> {
    let progress = [
        Progress::Starting,
        Progress::listing(0, Some(1000)),
        Progress::listing(1, None),
        Progress::listing(1, Some(1_000_000)),
        Progress::listing(1_234_567, Some(1_234_000)),
        Progress::Finishing,
    ];
    let ready = |entries, unsaved: Option<&str>| Status::Ready {
        entries,
        unsaved: unsaved.map(String::from),
    };
    let mut all = vec![
        Status::Idle,
        ready(0, None),
        ready(1, None),
        ready(1_961_697, None),
        ready(1_961_697, Some("no space left")),
        Status::ReadOnly("another copy has it open".into()),
        Status::Failed("the folder is gone".into()),
    ];
    all.extend(progress.map(Status::Indexing));
    all.extend(progress.map(Status::CatchingUp));
    all.into_iter().map(|s| (format!("{s:?}"), s)).collect()
}

fn walk(flight: Option<FlightNow>) -> WalkNow {
    WalkNow {
        took: Duration::ZERO,
        threads: 8,
        most: 64,
        workers: 0,
        listing: 0,
        waiting: 0,
        remote: flight.is_some(),
        spinning: false,
        low_priority: true,
        held_back: false,
        flight,
    }
}

/// The walks there can be, from before they have done anything on.
fn walks() -> Vec<Option<WalkNow>> {
    let flight = |last, down| FlightNow {
        in_flight: 0,
        limit: 16,
        peak: 16,
        base: None,
        last,
        down,
    };
    let ms = Duration::from_millis;
    let known = FlightNow {
        in_flight: 9,
        base: Some(ms(1)),
        ..flight(Some(ms(90)), None)
    };
    vec![
        None,
        Some(walk(None)),
        Some(WalkNow {
            workers: 8,
            ..walk(None)
        }),
        Some(WalkNow {
            took: ms(90_000),
            workers: 8,
            listing: 3,
            waiting: 9,
            ..walk(None)
        }),
        Some(WalkNow {
            waiting: 9,
            workers: 8,
            ..walk(Some(flight(None, None)))
        }),
        Some(WalkNow {
            waiting: 9,
            ..walk(Some(flight(Some(ms(90)), None)))
        }),
        Some(walk(Some(known))),
        Some(walk(Some(flight(None, Some(Duration::ZERO))))),
    ]
}

fn failure(i: usize, next_try: Option<Instant>) -> FolderFailure {
    FolderFailure {
        path: PathBuf::from(format!("/data/locked/folder {i}")),
        kind: match next_try {
            Some(_) => engine::FailureKind::ReadError,
            None => engine::FailureKind::NoPermission,
        },
        error: "Access is denied. (os error 5)".into(),
        at: std::time::SystemTime::now(),
        attempts: 1,
        next_try,
    }
}

/// A window with its status panel open, on two places, a share nothing is known of yet, and a
/// place whose walk waits.
fn window() -> App {
    let roots = vec![PathBuf::from("/home/ada"), PathBuf::from("/data")];
    let mut app = App::blank(engine::Engine::new(roots));
    (app.width, app.height) = (1000.0, 1400.0);
    let _ = app.update(Message::OpenMenu(MenuKind::Status));
    let now = Instant::now();
    let o = &mut app.status_panel.as_mut().unwrap().overview;
    o.shares = vec![ShareNow {
        path: PathBuf::from("/mnt/nas"),
        rescanned: Some(now),
        full: Some(oskit::now()),
        every: Some(Duration::from_millis(300)),
        ..Default::default()
    }];
    o.waiting = vec![PathBuf::from("/data")];
    o.full_listing = Some(oskit::now());
    o.failed = FailedFolders {
        folders: vec![
            failure(1, None),
            failure(2, Some(now)),
            failure(3, Some(now + Duration::from_secs(60))),
        ],
        not_kept: 0,
    };
    app
}

/// The faults of all that `app`'s window says now, but what is in `not`.
fn faults(app: &App, of: &str, not: &[&str], found: &mut Vec<String>) {
    let size = iced::Size::new(app.width, app.height);
    for (words, _) in placed(app, size) {
        if let Some(why) = wrong(&words).filter(|_| !not.contains(&words.as_str())) {
            found.push(format!("{why}: {words:?} ({of})"));
        }
    }
}

fn none(found: Vec<String>) {
    assert!(
        found.is_empty(),
        "{} faults:\n{}",
        found.len(),
        found.join("\n")
    );
}

/// The panel in each state, with nothing known yet of the rest: not counted, no index to count
/// in, places with nothing in them, no figures of memory and disk.
#[test]
fn the_panel_has_no_empty_number_in_any_state() {
    let mut found = Vec::new();
    for (name, status) in states() {
        for counted in ["nothing", "no index", "none", "some"] {
            let mut app = window();
            app.status = status.clone();
            app.usage = Some(crate::usage::Usage::default());
            match counted {
                "nothing" => app.counted = Default::default(),
                "no index" => {
                    app.counted = Default::default();
                    let (at, now) = (app.engine.generation(), Instant::now());
                    assert!(app.counted.begin(&app.engine.roots(), at, &status, now));
                    app.counted.came(Ok(None), now);
                }
                "none" => count(&mut app, &[0, 0, 0]),
                _ => count(&mut app, &[1_200_000, 761_000, 697]),
            }
            app.follow_walk();
            faults(&app, &format!("{name}, {counted} counted"), &[], &mut found);
        }
    }
    none(found);
}

#[test]
fn the_panel_has_no_empty_number_for_any_walk() {
    let mut found = Vec::new();
    let starting = Status::CatchingUp(Progress::Starting);
    let live = Status::Ready {
        entries: 5,
        unsaved: None,
    };
    for status in [starting, live] {
        for walk in walks() {
            let mut app = window();
            app.status = status.clone();
            app.status_panel.as_mut().unwrap().overview.walk = walk;
            // Read, but with nothing in them.
            let o = &mut app.status_panel.as_mut().unwrap().overview;
            (o.memory, o.storage) = (Some(0), Storage::default());
            app.usage = Some(crate::usage::Usage {
                ram: Some(0),
                disk: Some(0),
                cpu: None,
            });
            faults(&app, &format!("{status:?}, {walk:?}"), &[], &mut found);
        }
    }
    none(found);
}

/// How a share was brought up to date after the start, closed for no time at all as well.
#[test]
fn the_panel_has_no_empty_number_for_any_check_at_the_start() {
    use engine::{CheckHow, CheckNow, EverythingWhy, StartCheck};
    let mut found = Vec::new();
    let closed = Duration::ZERO;
    for how in [
        CheckHow::Skipped { closed },
        CheckHow::Changes,
        CheckHow::Copied,
        CheckHow::Everything(EverythingWhy::NotKept),
        CheckHow::Everything(EverythingWhy::OtherSettings),
        CheckHow::Everything(EverythingWhy::Old),
    ] {
        for now in [
            CheckNow::Waiting,
            CheckNow::Running,
            CheckNow::Done,
            CheckNow::Partly,
        ] {
            let mut app = window();
            app.status = Status::Ready {
                entries: 5,
                unsaved: None,
            };
            let start = StartCheck { how, now };
            let o = &mut app.status_panel.as_mut().unwrap().overview;
            o.shares[0].start = Some(start);
            faults(&app, &format!("{start:?}"), &[], &mut found);
        }
    }
    none(found);
}

/// A drive's own table being read, from before its size is known.
#[test]
fn reading_a_drive_has_no_empty_number() {
    let mut found = Vec::new();
    for (done, total) in [(0, 0), (0, 900), (1, 900), (900, 900)] {
        let mut app = window();
        app.status = Status::Indexing(Progress::Starting);
        app.reading = Some(Reading::Table { done, total });
        faults(&app, &format!("{done} of {total}"), &[], &mut found);
    }
    none(found);
}

/// The bottom bar and the empty list, in a window that searched for what is not there.
#[test]
fn the_search_window_has_no_empty_number_in_any_state() {
    let mut found = Vec::new();
    for (name, status) in states() {
        for typed in ["", "nowhere"] {
            let mut app = App::blank(engine::Engine::new(vec![PathBuf::from("/home/ada")]));
            (app.width, app.height) = (1000.0, 700.0);
            app.line.text = typed.into();
            app.status = status.clone();
            app.follow_walk();
            faults(&app, &format!("{name}, {typed:?} typed"), &[], &mut found);
        }
    }
    none(found);
}

/// Settings: its bottom bar at rest and while a change is applied, and the rebuild's row.
#[test]
fn settings_has_no_empty_number_in_any_state() {
    let mut found = Vec::new();
    for (name, status) in states() {
        for doing in ["nothing", "applying", "rebuilding"] {
            let mut app = App::blank(engine::Engine::new(vec![PathBuf::from("/home/ada")]));
            // All of the page.
            (app.width, app.height) = (1000.0, 12_000.0);
            app.settings_open = true;
            app.status = status.clone();
            match doing {
                "applying" => {
                    app.settings.applying = Some(Applying {
                        before: 1_961_697,
                        previous: app.engine.settings(),
                        rewalk: true,
                        saved: true,
                    });
                }
                "rebuilding" => app.settings.rebuild = Some(Rebuild::Running),
                _ => {}
            }
            app.follow_walk();
            faults(&app, &format!("{name}, {doing}"), &[], &mut found);
        }
    }
    none(found);
}

/// What can happen to a window as far as the index's state goes.
#[derive(Clone, Debug)]
enum Event {
    Says(Status),
    Panel(bool),
    /// The open panel is read again, as it is every so often.
    Refresh,
    /// The count under way comes, or is lost.
    Counted,
    Lost,
    Settings(bool),
}

/// Every order of up to `long` events in one window, over an index of a folder with files. At
/// the end of each the window says nothing empty, and nothing of a walk that is over; and once
/// the index is ready and what was asked for has come, it says what is so.
fn every_order(long: u32) {
    use Event::*;
    let dir = testkit::TempDir::new();
    for i in 0..7 {
        std::fs::write(dir.join(format!("file-{i}")), b"x").unwrap();
    }
    let engine = engine::Engine::new(vec![dir.path().to_path_buf()]);
    engine.index_once();
    let Status::ReadOnly(_) = engine.status() else {
        panic!("{:?}", engine.status());
    };
    let says = |app: &mut App, s: Status| {
        app.engine.set_status(s);
        let _ = app.update(Message::EngineChanged);
    };
    let ready = || Status::Ready {
        entries: 0,
        unsaved: None,
    };
    let entries = engine.place_counts(&engine.roots()).unwrap().total;
    let want = format!("Live \u{b7} {entries} entries");
    let counted = |app: &mut App| {
        if app.counted.under_way() {
            let places = crate::status::listed_places(
                &app.engine.roots(),
                &app.status_panel.clone().unwrap_or_default().overview,
            );
            let counts = app.engine.place_counts(&places);
            let _ = app.update(Message::PlaceCounts(Ok(counts)));
        }
    };
    let happens = |app: &mut App, e: Event| match e {
        Says(s) => says(app, s),
        Panel(open) => {
            if open != app.status_open() {
                let _ = app.update(match open {
                    true => Message::OpenMenu(MenuKind::Status),
                    false => Message::CloseMenu,
                });
            }
        }
        Refresh => drop(app.update(Message::StatusRefresh)),
        Counted => counted(app),
        Lost => drop(app.update(Message::PlaceCounts(Err(())))),
        Settings(open) => app.settings_open = open,
    };
    let all = [
        Says(Status::CatchingUp(Progress::Starting)),
        Says(Status::CatchingUp(Progress::listing(5, Some(9)))),
        Says(Status::CatchingUp(Progress::Finishing)),
        Says(ready()),
        Says(Status::Failed("why".into())),
        Panel(true),
        Panel(false),
        Refresh,
        Counted,
        Lost,
        Settings(true),
        Settings(false),
    ];
    // Every sequence of the length, as the digits of a number; the shorter ones are how the
    // longer begin, and are looked at with those.
    let mut found = Vec::new();
    let mut drawn = std::collections::HashSet::new();
    for n in 0..all.len().pow(long) {
        let mut app = App::blank(engine.clone());
        (app.width, app.height) = (1000.0, 1400.0);
        says(&mut app, Status::CatchingUp(Progress::Starting));
        let (mut n, mut so_far) = (n, Vec::new());
        for _ in 0..long {
            let e = all[n % all.len()].clone();
            n /= all.len();
            so_far.push(e.clone());
            happens(&mut app, e);
        }
        let mut look = |app: &App, of: &str| {
            let size = iced::Size::new(app.width, app.height);
            // Drawing is what takes long: what looks the same is drawn once.
            let (_, _, words, why) = crate::bar::state(app);
            let as_shown = (
                format!("{:?}{}", app.status, app.status_head()),
                (
                    app.status_open(),
                    app.settings_open,
                    app.counted.under_way(),
                ),
                (words, why),
                app.counted.total(&app.status),
            );
            if !drawn.insert(as_shown) {
                return;
            }
            let texts = placed(app, size);
            for (words, _) in &texts {
                if let Some(why) = wrong(words) {
                    found.push(format!("{why}: {words:?} ({so_far:?}, {of})"));
                }
                let walk = ["Catching up", "Re-indexing", "Rebuilding"];
                if !app.walking() && walk.iter().any(|w| words.starts_with(w)) {
                    found.push(format!(
                        "{words:?} of a walk that is over ({so_far:?}, {of})"
                    ));
                }
            }
        };
        look(&app, "at the end");
        // However it came to be like this.
        app.settings_open = false;
        says(&mut app, ready());
        happens(&mut app, Panel(true));
        happens(&mut app, Refresh);
        counted(&mut app);
        // One that began before the index was ready came just now.
        happens(&mut app, Refresh);
        counted(&mut app);
        assert_eq!(app.status_head(), want, "{so_far:?}");
        assert_eq!(app.counted.total(&app.status), Some(entries), "{so_far:?}");
        look(&app, "once ready");
        assert!(app.walk_clock.is_none() && app.reading.is_none());
    }
    none(found);
}

#[test]
fn no_order_of_events_leaves_a_wrong_number() {
    every_order(4);
}

/// What the panel says the index holds is what its places add up to, though the index grew
/// since they were counted.
#[test]
fn the_places_add_up_to_what_the_panel_says_in_all() {
    let mut app = window();
    app.status = Status::Ready {
        entries: 1_961_697,
        unsaved: None,
    };
    count(&mut app, &[1_200_000, 761_000, 696]);
    let texts = placed(&app, iced::Size::new(1000.0, 1400.0));
    let says = |words: &str| texts.iter().any(|(s, _)| s == words);
    assert!(says("Live \u{b7} 1,961,696 entries"), "{texts:?}");
    assert!(says("1,200,000") && says("761,000") && says("696"));
}

/// Every folder that could not be read is in the panel, whose one scroll goes to the last of
/// them, on a phone as on a desktop.
#[test]
fn all_folders_that_could_not_be_read_scroll_into_view() {
    for phone in [false, true] {
        let mut app = match phone {
            true => {
                let size = iced::Size::new(390.0, 800.0);
                touch_window(appcore::columns::Table::default(), size, 1.0)
            }
            false => window(),
        };
        app.height = 800.0;
        if phone {
            let _ = app.update(Message::OpenMenu(MenuKind::Status));
        }
        app.status = Status::Ready {
            entries: 9,
            unsaved: None,
        };
        let o = &mut app.status_panel.as_mut().unwrap().overview;
        o.failed = FailedFolders {
            folders: (1..=280).map(|i| failure(i, None)).collect(),
            not_kept: 1204,
        };
        let mut live = Live::new(app);
        live.settle();
        let row = |i: usize| format!("/data/locked/folder {i}");
        let shown = |live: &mut Live, words: &str| {
            let texts = live.texts();
            texts.iter().any(|(s, _)| s == words)
        };
        assert!(shown(&mut live, &row(1)), "phone: {phone}");
        assert!(
            !shown(&mut live, &row(280)),
            "only those near the view are made"
        );
        let (head, at) = {
            let all = live.texts();
            let head = all
                .into_iter()
                .find(|(s, _)| s.starts_with("1,484 folders"));
            head.expect("the count of them")
        };
        assert!(head.ends_with("The rest was indexed."), "{head}");
        live.wheel(at.x + 20.0, at.y - 40.0, -100_000.0);
        live.settle();
        assert!(shown(&mut live, &row(280)), "phone: {phone}");
        assert!(shown(&mut live, "and 1,204 more, too many to name"));
        assert!(!shown(&mut live, &row(1)));
    }
}
