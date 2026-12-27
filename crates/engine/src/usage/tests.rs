use super::*;
use crate::tests::{engine_of, path_in, tree, Gen, E};
use crate::{Engine, Sort, Why};
use index_core::NO_PARENT;
use std::collections::BTreeSet;

const NOW: i64 = 1_800_000_000;

fn ev(at: i64, kind: Kind, path: &str, text: &str) -> Event {
    Event {
        at,
        kind,
        path: path.as_bytes().to_vec(),
        text: text.into(),
    }
}

#[test]
fn decayed_scores_equal_the_sum_of_their_uses() {
    let mut g = Gen(7);
    for _ in 0..50 {
        let mut m = Model::new();
        let mut uses = Vec::new();
        for _ in 0..1 + g.below(30) {
            let at = NOW - g.below(400 * 86_400) as i64;
            let kind = [Kind::Open, Kind::Reveal, Kind::Jump, Kind::Seed(0.3)][g.below(4) as usize];
            uses.push((at, weight(kind)));
            m.apply(&ev(at, kind, "/r/x", ""));
        }
        let now = NOW as f64;
        let it = m.get(b"/r/x").unwrap();
        for (days, got) in [
            (SHORT_HALF_LIFE_DAYS, m.short(it, now)),
            (LONG_HALF_LIFE_DAYS, m.long(it, now)),
        ] {
            let want: f64 = uses
                .iter()
                .map(|&(at, w)| w * 0.5f64.powf((now - at as f64) / (days * DAY)))
                .sum();
            assert!(
                (got - want).abs() <= 1e-9 * want.max(1e-300) + 1e-300,
                "{got} vs {want}"
            );
        }
    }
}

#[test]
fn typed_text_counts_for_itself_and_the_text_it_starts_with() {
    let mut m = Model::new();
    m.apply(&ev(NOW, Kind::Open, "/r/alpha", "alp ext:rs"));
    let id = m.id_of(b"/r/alpha").unwrap();
    // The filters are not part of the text.
    for key in ["alp", "al", "a"] {
        assert!(m.typed_boost(key).contains_key(&id), "{key}");
    }
    for key in ["alpha", "b", "alp x"] {
        assert!(!m.typed_boost(key).contains_key(&id), "{key}");
    }
    // The exact text counts double.
    assert!(m.typed_boost("alp")[&id].0 > m.typed_boost("al")[&id].0);
    // Case and accents do not matter.
    m.apply(&ev(NOW, Kind::Open, "/r/cafe", "Café"));
    let cafe = m.id_of(b"/r/cafe").unwrap();
    assert!(m.typed_boost("caf").contains_key(&cafe));
}

/// A tree under `/r` whose entries changed in the last few days, as `tree` makes it.
fn recent_tree(seed: u64, n: usize) -> Vec<E> {
    let mut es = tree(seed, n);
    let mut g = Gen(seed ^ 0x55);
    let now = crate::now();
    for e in es.iter_mut() {
        if g.below(3) == 0 {
            e.modified = now - g.below(10 * 86_400) as i64;
        }
    }
    es
}

/// An engine over `es` that keeps its history in `usage.tsv` of the folder.
fn attached(es: &[E]) -> (Engine, testkit::TempDir) {
    let e = engine_of(es);
    let dir = testkit::TempDir::new();
    e.attach_history(dir.join("usage.tsv"));
    (e, dir)
}

fn all_rows(e: &Engine, q: &str) -> BTreeSet<PathBuf> {
    let h = e.search(q, Sort::default()).unwrap();
    let n = h.count() as usize;
    h.rows(0, n).into_iter().map(|r| r.path).collect()
}

#[test]
fn top_hits_are_always_rows_of_the_query() {
    // The three-letter words find similar names too, which become top hits once picked.
    let words = [
        "a", "b", "ab", "A b", "c", "ba", "a !b", "!c a", "abc", "bca", "a aab", "cab !b",
    ];
    let filters = [
        "",
        "ext:rs",
        "file:",
        "folder:",
        "size:>100",
        "type:doc",
        "dm:2025-01-01..",
        "*.txt",
    ];
    let (mut shown, mut fresh_only, mut pins, mut similar) = (0, 0, 0, 0);
    // Seven seeds, not five: on Windows the drive above /r (`C:`) reshapes the random trees,
    // and five gave only 7 similar top hits there (per seed it ranges from 0 to 14).
    for seed in 1..8u64 {
        let es = recent_tree(seed, 300);
        let (e, _dir) = attached(&es);
        let mut g = Gen(seed * 31);
        let now = crate::now();
        // Uses of random entries, some with text.
        for _ in 0..80 {
            let i = (g.below(es.len() as u64 - 2) + 2) as usize;
            let typed = words[g.below(words.len() as u64) as usize];
            let how = [Use::Open, Use::Reveal, Use::Copy][g.below(3) as usize];
            e.record_use_at(
                &path_in(&es, i),
                how,
                typed,
                now - g.below(30 * 86_400) as i64,
            );
        }
        // A pin, a lowered entry and a scope.
        let pin = (2..es.len())
            .find(|&i| es[i].name.to_ascii_lowercase().contains(&b'a') && i != 6)
            .unwrap();
        e.pin_for_text(&path_in(&es, pin), "a", true);
        e.lower(&path_in(&es, 6), true);
        let some_dir = (2..es.len()).find(|&i| es[i].is_dir).unwrap();
        let scope = format!("in:\"{}\"", path_in(&es, some_dir).display());
        for w in words {
            for f in filters.iter().chain([&scope.as_str()]) {
                let q = format!("{w} {f}");
                let h = e.search(&q, Sort::default()).unwrap();
                let top = e.top_hits(&h, 5);
                let all = all_rows(&e, &q);
                let like: BTreeSet<PathBuf> = e
                    .similar(&h, usize::MAX)
                    .into_iter()
                    .map(|r| r.row.path)
                    .collect();
                assert!(top.len() <= 5);
                similar += top.iter().filter(|t| t.why.similar.is_some()).count();
                let mut seen = BTreeSet::new();
                shown += top.len();
                fresh_only += top.iter().filter(|t| t.why.uses == 0).count();
                pins += top.iter().filter(|t| t.why.pinned).count();
                for t in &top {
                    let rows = if t.why.similar.is_some() { &like } else { &all };
                    assert!(
                        rows.contains(&t.row.path),
                        "{q:?}: {:?} is not a row ({:?})",
                        t.row.path,
                        t.why.similar
                    );
                    assert!(seen.insert(t.row.path.clone()), "{q:?}: twice");
                    assert_ne!(t.row.path, path_in(&es, 6), "{q:?}: lowered");
                }
                // Scores fall, pins first.
                for pair in top.windows(2) {
                    assert!(
                        pair[0].why.pinned >= pair[1].why.pinned
                            && (pair[0].why.pinned || pair[0].score >= pair[1].score),
                        "{q:?}: out of order"
                    );
                }
                let pinned = path_in(&es, pin);
                if all.contains(&pinned) && typed_key(&h.q.terms).starts_with('a') {
                    assert_eq!(top[0].row.path, pinned, "{q:?}: the pin is first");
                }
            }
        }
    }
    // Not vacuous: rows of every source were shown.
    assert!(
        shown > 500 && fresh_only > 20 && pins > 10 && similar > 10,
        "{shown} {fresh_only} {pins} {similar}"
    );
}

/// `/r/d/<names...>`, files.
fn named(names: &[&str]) -> Vec<E> {
    let mut es = tree(1, 0);
    let d = es.len() as u32;
    es.push(E {
        parent: d - 1,
        name: b"d".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    });
    for n in names {
        es.push(E {
            parent: d,
            name: n.as_bytes().to_vec(),
            is_dir: false,
            size: 1,
            modified: 0,
        });
    }
    es
}

fn top(e: &Engine, q: &str) -> Vec<String> {
    let h = e.search(q, Sort::default()).unwrap();
    e.top_hits(&h, 5).into_iter().map(|t| t.row.name).collect()
}

fn path(es: &[E], name: &str) -> PathBuf {
    let i = es.iter().position(|e| e.name == name.as_bytes()).unwrap();
    path_in(es, i)
}

#[test]
fn picking_for_a_text_puts_it_first_for_that_text() {
    let es = named(&["alpha.txt", "alpine.txt", "beta.txt"]);
    let (e, _dir) = attached(&es);
    let at = crate::now() - 60;
    e.record_use_at(&path(&es, "alpine.txt"), Use::Open, "", at);
    e.record_use_at(&path(&es, "alpha.txt"), Use::Open, "alp", at);
    assert_eq!(top(&e, "alp"), ["alpha.txt", "alpine.txt"]);
    assert_eq!(top(&e, "al"), ["alpha.txt", "alpine.txt"]);
    // Nothing never used is a top hit, and a query no used name matches has none.
    assert_eq!(top(&e, "beta"), Vec::<String>::new());
    // A query without words has no top hits: its first view is the suggestions.
    assert_eq!(top(&e, "ext:txt"), Vec::<String>::new());
}

#[test]
fn pins_lowers_and_forgetting() {
    let es = named(&["alpha.txt", "alpine.txt", "beta.txt", "gamma.txt"]);
    let (e, dir) = attached(&es);
    let file = dir.join("usage.tsv");
    let now = crate::now();
    for k in 0..5 {
        e.record_use_at(&path(&es, "alpha.txt"), Use::Open, "", now - k * 60);
    }
    e.record_use_at(&path(&es, "alpine.txt"), Use::Open, "", now - 3600);
    assert_eq!(top(&e, "alp"), ["alpha.txt", "alpine.txt"]);

    e.pin_for_text(&path(&es, "alpine.txt"), "alpi", true);
    assert_eq!(top(&e, "alpi")[0], "alpine.txt");
    assert_eq!(top(&e, "alpine")[0], "alpine.txt");
    // Only for text that starts with the pin's.
    assert_eq!(top(&e, "alp")[0], "alpha.txt");
    e.pin_for_text(&path(&es, "alpine.txt"), "alpi", false);
    assert_eq!(top(&e, "alpi"), ["alpine.txt"]);

    e.lower(&path(&es, "alpha.txt"), true);
    assert_eq!(top(&e, "alp"), ["alpine.txt"]);
    assert!(e.suggestions(5).iter().all(|s| s.row.name != "alpha.txt"));
    e.lower(&path(&es, "alpha.txt"), false);
    assert_eq!(top(&e, "alp"), ["alpha.txt", "alpine.txt"]);

    // Pins to the first view come first, in the order pinned, used or not.
    e.pin_home(&path(&es, "gamma.txt"), true);
    e.pin_home(&path(&es, "beta.txt"), true);
    let s: Vec<String> = e.suggestions(5).into_iter().map(|s| s.row.name).collect();
    assert_eq!(s[..2], ["gamma.txt", "beta.txt"]);
    assert_eq!(s.len(), 4);
    e.pin_home(&path(&es, "gamma.txt"), false);
    let s: Vec<String> = e.suggestions(5).into_iter().map(|s| s.row.name).collect();
    assert_eq!(s[0], "beta.txt");

    // Forgetting a folder deletes everything under it, from the file too.
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("alpha.txt"));
    let gone = e.forget(path(&es, "alpha.txt").parent().unwrap()).unwrap();
    assert!(gone >= 8, "{gone}");
    assert_eq!(top(&e, "alp"), Vec::<String>::new());
    assert!(e.suggestions(5).is_empty());
    assert!(e.used_items().is_empty());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("alpha") && !text.contains("gamma"), "{text}");
}

#[test]
fn two_processes_share_one_history() {
    let es = named(&["alpha.txt", "alpine.txt"]);
    let (a, dir) = attached(&es);
    let file = dir.join("usage.tsv");
    let b = engine_of(&es);
    b.attach_history(file.clone());
    a.record_use(&path(&es, "alpha.txt"), Use::Open, "");
    assert_eq!(top(&b, "alp"), ["alpha.txt"]);
    b.record_use(&path(&es, "alpine.txt"), Use::Open, "");
    assert_eq!(a.used_items().len(), 2);
    b.forget(&path(&es, "alpha.txt")).unwrap();
    assert_eq!(top(&a, "alp"), ["alpine.txt"]);
    // A third reads it all from the start.
    let c = engine_of(&es);
    c.attach_history(file);
    assert_eq!(top(&c, "alp"), ["alpine.txt"]);
}

/// The file is read beside the window that already shows: what is used before it is in counts, and
/// is in the file for the next start.
#[test]
fn what_is_used_before_the_file_is_read_is_kept() {
    let es = named(&["alpha.txt", "alpine.txt"]);
    let (a, dir) = attached(&es);
    let file = dir.join("usage.tsv");
    a.record_use(&path(&es, "alpha.txt"), Use::Open, "");
    let b = engine_of(&es);
    b.record_use(&path(&es, "alpha.txt"), Use::Open, "");
    b.pin_home(&path(&es, "alpine.txt"), true);
    b.attach_history(file.clone());
    let c = engine_of(&es);
    c.attach_history(file);
    for e in [&a, &b, &c] {
        let used = e.used_items();
        assert_eq!(used.len(), 2);
        let uses = |n| used.iter().find(|u| u.path.ends_with(n)).unwrap().uses;
        assert_eq!((uses("alpha.txt"), uses("alpine.txt")), (2, 0));
    }
    // What was in the file before is not put in the next one.
    b.attach_history(dir.join("other.tsv"));
    assert!(b.used_items().is_empty());
}

#[test]
fn recently_changed_files_in_a_used_folder_are_top_hits() {
    let mut es = named(&["notes.txt", "notes-new.txt", "other.txt"]);
    let now = crate::now();
    let new = es.iter().position(|e| e.name == b"notes-new.txt").unwrap();
    es[new].modified = now - 600;
    let (e, _dir) = attached(&es);
    // Unused folder: nothing.
    assert_eq!(top(&e, "notes"), Vec::<String>::new());
    e.record_use_at(&path(&es, "other.txt"), Use::Open, "", now - 60);
    let hits = {
        let h = e.search("notes", Sort::default()).unwrap();
        e.top_hits(&h, 5)
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].row.name, "notes-new.txt");
    assert!(hits[0].why.changed.is_some() && hits[0].why.in_used_folder);
    assert_eq!(
        hits[0].why.describe(now),
        "Changed 10 minutes ago; in a folder you use"
    );
}

#[test]
fn why_reads_as_a_sentence() {
    let now = NOW;
    let w = Why {
        uses: 12,
        last_used: Some(now - 86_400 - 5),
        picked: 4,
        ..Why::default()
    };
    assert_eq!(
        w.describe(now),
        "Used 12 times, last yesterday; picked for this text 4 times"
    );
    let w = Why {
        uses: 1,
        last_used: Some(now - 3 * 3600),
        pinned: true,
        ..Why::default()
    };
    assert_eq!(
        w.describe(now),
        "Pinned for this text; Used once, last 3 hours ago"
    );
}

#[test]
fn an_unreadable_history_is_reported_and_search_still_works() {
    let es = named(&["alpha.txt"]);
    let e = engine_of(&es);
    let dir = testkit::TempDir::new();
    // A folder where the file should be: it cannot be read or appended to.
    let file = dir.join("usage.tsv");
    std::fs::create_dir_all(&file).unwrap();
    e.attach_history(file);
    assert!(e.history_error().is_some());
    e.record_use(&path(&es, "alpha.txt"), Use::Open, "");
    // Kept in memory meanwhile.
    assert_eq!(top(&e, "alp"), ["alpha.txt"]);
    assert!(e.history_error().is_some());
    let _ = NO_PARENT;
}

#[test]
fn suggestions_with_no_room_left_after_the_pins_are_the_pins() {
    let es = named(&["alpha.txt", "beta.txt"]);
    let (e, _dir) = attached(&es);
    e.record_use(&path(&es, "alpha.txt"), Use::Open, "");
    e.pin_home(&path(&es, "beta.txt"), true);
    let names = |n| -> Vec<String> { e.suggestions(n).into_iter().map(|s| s.row.name).collect() };
    assert_eq!(names(5), ["beta.txt", "alpha.txt"]);
    // The pin fills the one place: nothing is left for the rest.
    assert_eq!(names(1), ["beta.txt"]);
    assert_eq!(names(0), Vec::<String>::new());
    // And the history still answers afterwards.
    assert_eq!(e.used_items().len(), 2);
}

#[test]
fn a_panic_while_the_history_is_held_does_not_break_it_for_good() {
    let es = named(&["alpha.txt"]);
    let (e, _dir) = attached(&es);
    e.record_use(&path(&es, "alpha.txt"), Use::Open, "");
    let held = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = e.shared.usage.lock().unwrap();
        panic!("while holding the history");
    }));
    assert!(held.is_err());
    assert!(e.shared.usage.is_poisoned());
    assert_eq!(top(&e, "alp"), ["alpha.txt"]);
    e.record_use(&path(&es, "alpha.txt"), Use::Open, "");
    assert_eq!(e.used_items()[0].uses, 2);
}

/// `file` as a history of `n` opens, the newest now, one a second before it, over a few paths.
fn long_file(file: &Path, n: usize, now: i64) {
    let mut text = String::from("# dizzy-spell usage 1 7\n");
    for i in 0..n {
        let at = now - (n - i) as i64;
        text.push_str(&log::line(&ev(
            at,
            Kind::Open,
            &format!("/r/f{}", i % 97),
            "",
        )));
    }
    std::fs::write(file, text).unwrap();
}

#[test]
fn compaction_keeps_the_newest_events_well_under_the_limit_and_runs_once() {
    let now = crate::now();
    let dir = testkit::TempDir::new();
    let file = dir.join("usage.tsv");
    long_file(&file, COMPACT_AT + 100, now);
    // All recent: the age limit alone keeps every one.
    assert!(std::fs::read_to_string(&file).unwrap().lines().count() > COMPACT_AT);
    let h = History::open(file.clone());
    assert_eq!(h.error, None);
    assert_eq!(h.events().len(), COMPACT_TO);
    // The newest are the ones kept.
    let newest = h.events().iter().map(|e| e.at).max().unwrap();
    let oldest = h.events().iter().map(|e| e.at).min().unwrap();
    assert_eq!(newest, now - 1);
    assert_eq!(oldest, now - COMPACT_TO as i64);
    let after = std::fs::read(&file).unwrap();
    // Opening it again leaves it alone.
    let h = History::open(file.clone());
    assert_eq!(h.events().len(), COMPACT_TO);
    assert_eq!(std::fs::read(&file).unwrap(), after);
}

#[test]
fn choices_survive_compaction_and_old_uses_go() {
    let now = crate::now();
    let old = now - (KEEP_DAYS + 1) * 86_400;
    let mut h = History::in_memory();
    let mut events = vec![
        ev(old, Kind::Pin, "/r/old-pin", "old"),
        ev(old, Kind::Open, "/r/old-use", ""),
    ];
    events.extend((0..COMPACT_TO as i64).map(|i| ev(now - i, Kind::Open, "/r/new", "")));
    h.push(events);
    h.compact(now, 0).unwrap();
    assert!(h.model.pinned_for("old").is_some());
    assert!(h.model.get(b"/r/old-use").is_none());
    // The pin is kept, and the newest uses fill the rest.
    assert_eq!(h.events().len(), COMPACT_TO);
    assert_eq!(
        h.model.get(b"/r/new").unwrap().uses as usize,
        COMPACT_TO - 1
    );
}

#[test]
fn each_event_counts_once_while_another_process_appends() {
    let dir = testkit::TempDir::new();
    let file = dir.join("usage.tsv");
    const N: u32 = 400;
    let run = |p: &'static str, file: PathBuf| {
        std::thread::spawn(move || {
            let mut h = History::open(file);
            for i in 0..N {
                h.push(vec![ev(NOW + i as i64, Kind::Open, p, "")]);
            }
            h
        })
    };
    let a = run("/r/a", file.clone());
    let b = run("/r/b", file.clone());
    for h in [a.join().unwrap(), b.join().unwrap()] {
        let mut h = h;
        h.refresh();
        assert_eq!(h.error, None);
        assert_eq!(h.events().len(), 2 * N as usize);
        for p in [b"/r/a", b"/r/b"] {
            assert_eq!(h.model.get(p).unwrap().uses, N);
        }
    }
}

#[test]
fn forgetting_splits_paths_only_at_the_platform_separators() {
    let mut h = History::in_memory();
    h.push(vec![
        ev(NOW, Kind::Open, "/r/a", ""),
        ev(NOW, Kind::Open, "/r/a/in", ""),
        ev(NOW, Kind::Open, "/r/a\\b", ""),
        ev(NOW, Kind::Open, "/r/c\\", ""),
        ev(NOW, Kind::Open, "/r/c\\d", ""),
    ]);
    assert_eq!(h.events().len(), 5);
    assert_eq!(
        h.forget(b"/r/a").unwrap(),
        if cfg!(windows) { 3 } else { 2 }
    );
    assert_eq!(
        h.forget(b"/r/c\\").unwrap(),
        if cfg!(windows) { 2 } else { 1 }
    );
    if !cfg!(windows) {
        // Names with a backslash in them are names, not folders.
        assert!(h.model.get(b"/r/a\\b").is_some());
        assert!(h.model.get(b"/r/c\\d").is_some());
    }
}

#[test]
fn a_pin_holds_for_text_whose_words_start_with_its_words() {
    let mut m = Model::new();
    m.apply(&ev(NOW, Kind::Pin, "/r/report", "rep"));
    m.apply(&ev(NOW, Kind::Pin, "/r/ab", "a b"));
    let rep = m.id_of(b"/r/report");
    let ab = m.id_of(b"/r/ab");
    assert!(rep.is_some() && ab.is_some() && rep != ab);
    // The last word may still be being typed: "rep" holds for "reply" as for "repo".
    for key in ["rep", "reply", "rep x", "reply to"] {
        assert_eq!(m.pinned_for(key), rep, "{key}");
    }
    for key in ["re", "x rep", "r"] {
        assert_eq!(m.pinned_for(key), None, "{key}");
    }
    // Earlier words must be whole.
    for key in ["a b", "a bc", "a b c"] {
        assert_eq!(m.pinned_for(key), ab, "{key}");
    }
    for key in ["ab", "ax b", "a", "b"] {
        assert_eq!(m.pinned_for(key), None, "{key}");
    }
}

/// The top hits for `q`, with why.
fn top_why(e: &Engine, q: &str) -> Vec<(String, Why)> {
    let h = e.search(q, Sort::default()).unwrap();
    e.top_hits(&h, 5)
        .into_iter()
        .map(|t| (t.row.name, t.why))
        .collect()
}

#[test]
fn a_similar_name_picked_for_the_text_is_a_top_hit() {
    let es = named(&["report.txt", "repeat.txt", "notes.txt"]);
    let (e, _dir) = attached(&es);
    let now = crate::now();
    e.record_use_at(&path(&es, "report.txt"), Use::Open, "rprt", now - 60);
    let hits = top_why(&e, "rprt");
    assert_eq!(hits.len(), 1, "{hits:?}");
    let (name, why) = &hits[0];
    assert_eq!(name, "report.txt");
    assert_eq!(why.similar.as_deref(), Some("rprt"));
    assert_eq!(why.picked, 1);
    assert_eq!(
        why.describe(now),
        "Picked for \"rprt\" once; Used once, last just now \u{b7} letters in order"
    );
    // A stored text counts for any text it starts with, as for exact names.
    assert_eq!(top(&e, "rpr"), ["report.txt"]);
    assert_eq!(top(&e, "RPRT"), ["report.txt"]);
    // Not for a text it does not start with, though the letters are in order.
    assert_eq!(top(&e, "rpt"), Vec::<String>::new());
    // The exact list and its count do not change; the similar section still shows it.
    let h = e.search("rprt", Sort::default()).unwrap();
    assert_eq!(h.count(), 0);
    let similar: Vec<String> = e.similar(&h, 10).into_iter().map(|r| r.row.name).collect();
    assert_eq!(similar, ["report.txt"]);
    // More picks, said in the footer.
    e.record_use_at(&path(&es, "report.txt"), Use::Open, "rprt", now - 30);
    e.record_use_at(&path(&es, "report.txt"), Use::Open, "rprt", now - 20);
    let why = &top_why(&e, "rprt")[0].1;
    assert_eq!(why.picked, 3);
    assert!(
        why.describe(now)
            .starts_with("Picked for \"rprt\" 3 times; Used 3 times"),
        "{}",
        why.describe(now)
    );
}

#[test]
fn use_alone_does_not_make_a_similar_name_a_top_hit() {
    let es = named(&["report.txt", "notes.txt"]);
    let (e, _dir) = attached(&es);
    let now = crate::now();
    for k in 0..30 {
        e.record_use_at(&path(&es, "report.txt"), Use::Open, "", now - 60 * k);
        e.record_use_at(&path(&es, "report.txt"), Use::Open, "report", now - 60 * k);
    }
    // Picked for "report" (which does not start with "rprt"), and used a lot: still not.
    assert_eq!(top(&e, "rprt"), Vec::<String>::new());
    assert_eq!(top(&e, "rep"), ["report.txt"]);
    // A lowered item is never one, picked or not.
    e.record_use_at(&path(&es, "report.txt"), Use::Open, "rprt", now);
    assert_eq!(top(&e, "rprt"), ["report.txt"]);
    e.lower(&path(&es, "report.txt"), true);
    assert_eq!(top(&e, "rprt"), Vec::<String>::new());
}

#[test]
fn a_pin_holds_for_a_similar_name() {
    let es = named(&["report.txt", "rprt-old.txt"]);
    let (e, _dir) = attached(&es);
    let now = crate::now();
    // The exact name is used, the similar one never was.
    for k in 0..5 {
        e.record_use_at(&path(&es, "rprt-old.txt"), Use::Open, "rprt", now - 60 * k);
    }
    assert_eq!(top(&e, "rprt"), ["rprt-old.txt"]);
    e.pin_for_text(&path(&es, "report.txt"), "rprt", true);
    let hits = top_why(&e, "rprt");
    let names: Vec<&str> = hits.iter().map(|h| h.0.as_str()).collect();
    assert_eq!(names, ["report.txt", "rprt-old.txt"]);
    assert!(hits[0].1.pinned && hits[0].1.similar.is_some());
    assert!(hits[1].1.similar.is_none());
    assert_eq!(
        hits[0].1.describe(now),
        "Pinned for this text; in a folder you use \u{b7} letters in order"
    );
    e.pin_for_text(&path(&es, "report.txt"), "rprt", false);
    assert_eq!(top(&e, "rprt"), ["rprt-old.txt"]);
    // A pin holds while its last word is finished, as for exact names.
    e.pin_for_text(&path(&es, "report.txt"), "rpr", true);
    assert_eq!(top(&e, "rprt")[0], "report.txt");
}

#[test]
fn a_similar_top_hit_keeps_to_the_rest_of_the_query() {
    // /r/d/report.txt and /r/e/report.md.
    let mut es = named(&["report.txt"]);
    let r = es.iter().position(|x| x.name == b"d").unwrap() as u32 - 1;
    es.push(E {
        parent: r,
        name: b"e".to_vec(),
        is_dir: true,
        size: 0,
        modified: 0,
    });
    let eid = es.len() as u32 - 1;
    es.push(E {
        parent: eid,
        name: b"report.md".to_vec(),
        is_dir: false,
        size: 5000,
        modified: 0,
    });
    let (e, _dir) = attached(&es);
    let now = crate::now();
    let txt = path(&es, "report.txt");
    let md = path(&es, "report.md");
    e.record_use_at(&txt, Use::Open, "rprt", now - 60);
    e.record_use_at(&md, Use::Open, "rprt", now - 120);
    let both = |q: &str| {
        let mut v = top(&e, q);
        v.sort();
        v
    };
    assert_eq!(both("rprt"), ["report.md", "report.txt"]);
    assert_eq!(top(&e, "rprt ext:md"), ["report.md"]);
    assert_eq!(top(&e, "rprt *.txt"), ["report.txt"]);
    assert_eq!(top(&e, "rprt size:>1000"), ["report.md"]);
    assert_eq!(top(&e, "rprt folder:"), Vec::<String>::new());
    // Folder words stay exact, and filter.
    assert_eq!(top(&e, "d/rprt"), ["report.txt"]);
    assert_eq!(top(&e, "e/rprt"), ["report.md"]);
    assert_eq!(top(&e, "x/rprt"), Vec::<String>::new());
    let scope = format!("rprt in:\"{}\"", md.parent().unwrap().display());
    assert_eq!(top(&e, &scope), ["report.md"]);
    // Excluded words too: `!port` rules out both names.
    assert_eq!(top(&e, "rprt !port"), Vec::<String>::new());
    assert_eq!(top(&e, "rprt !md"), ["report.txt"]);
    // A word that is a substring stays one: "rprt txt" needs txt in the name.
    e.record_use_at(&txt, Use::Open, "rprt txt", now - 30);
    assert_eq!(top(&e, "rprt txt"), ["report.txt"]);
}

#[test]
fn exact_top_hits_do_not_change_for_similar_ones() {
    let es = named(&["rprt-plan.txt", "report.txt", "rapport.txt", "rprt.md"]);
    let (e, _dir) = attached(&es);
    let now = crate::now();
    for k in 0..3 {
        e.record_use_at(&path(&es, "rprt-plan.txt"), Use::Open, "", now - 60 * k);
    }
    e.record_use_at(&path(&es, "rprt.md"), Use::Open, "", now - 3600);
    let mut before = top(&e, "rprt");
    assert_eq!(before.len(), 2);
    let count = e.search("rprt", Sort::default()).unwrap().count();
    // Picked once for the text: a top hit beside them, which they keep their order around.
    e.record_use_at(&path(&es, "report.txt"), Use::Open, "rprt", now - 7200);
    let after = top_why(&e, "rprt");
    let exact: Vec<&str> = after
        .iter()
        .filter(|h| h.1.similar.is_none())
        .map(|h| h.0.as_str())
        .collect();
    assert_eq!(exact, before);
    assert!(after.iter().any(|h| h.0 == "report.txt"));
    before.sort();
    assert_eq!(before, ["rprt-plan.txt", "rprt.md"]);
    // Never picked: rapport.txt is only in the similar section.
    assert!(after.iter().all(|h| h.0 != "rapport.txt"));
    assert_eq!(e.search("rprt", Sort::default()).unwrap().count(), count);
    // At most five, similar ones or not.
    let h = e.search("rprt", Sort::default()).unwrap();
    assert!(e.top_hits(&h, 1).len() == 1);
}

#[test]
fn use_reorders_close_similar_rows_and_no_more() {
    let es = tree(21, 600);
    let (e, _dir) = attached(&es);
    let q = "abc";
    let h = e.search(q, Sort::default()).unwrap();
    let plain = e.similar(&h, 100_000);
    assert!(plain.len() > 10, "{}", plain.len());
    assert!(plain.iter().all(|r| r.usage == 0));
    // Use the last row a lot, and one row a little.
    let now = crate::now();
    let last = plain.last().unwrap().clone();
    for k in 0..40 {
        e.record_use_at(&last.row.path, Use::Open, "", now - 60 * k);
    }
    let some = plain[plain.len() / 2].clone();
    e.record_use_at(&some.row.path, Use::Open, "", now - 86_400 * 30);
    let h = e.search(q, Sort::default()).unwrap();
    let ranked = e.similar(&h, 100_000);
    assert_eq!(ranked.len(), plain.len());
    let model = |p: &PathBuf| {
        let g = e.usage();
        let m = &g.history.model;
        let it = m.get(&rank::canonical(p)).unwrap();
        similar_bonus(m, it, now as f64)
    };
    let of = |p: &PathBuf| ranked.iter().find(|r| &r.row.path == p).unwrap().clone();
    let (l, s) = (of(&last.row.path), of(&some.row.path));
    assert_eq!(l.usage, SIMILAR_BONUS_CAP, "capped");
    assert_eq!(l.usage, model(&last.row.path));
    let want = (24.0 * (1.0f64 + 0.5f64.powf(30.0) + 0.5f64.powf(30.0 / 180.0)).ln()).round();
    assert_eq!(s.usage, want as i32);
    // Best first by score and use together; the most used row passes exactly those its cap
    // reaches.
    assert!(ranked
        .windows(2)
        .all(|w| w[0].score + w[0].usage >= w[1].score + w[1].usage));
    let above = ranked
        .iter()
        .position(|r| r.row.path == last.row.path)
        .unwrap();
    let passed = plain
        .iter()
        .filter(|r| r.score < last.score + SIMILAR_BONUS_CAP && r.row.path != some.row.path)
        .count();
    assert!(above <= plain.len() - passed, "{above} {passed}");
    assert!(ranked[..above]
        .iter()
        .all(|r| r.score + r.usage >= last.score + SIMILAR_BONUS_CAP));
    // A short cut keeps the best by the same order, used rows included.
    let few = e.similar(&h, 5);
    assert_eq!(few, ranked[..5].to_vec());
}

#[test]
fn past_searches_come_from_uses_best_first_and_once_per_text() {
    let mut h = History::in_memory();
    let day = 86_400;
    h.push(vec![
        ev(NOW - 300 * day, Kind::Open, "/r/a", "old  thing"),
        ev(NOW - 2 * day, Kind::Open, "/r/b", "invoice 2025"),
        ev(NOW - day, Kind::Reveal, "/r/b", "Invoice   2025"),
        ev(NOW - day, Kind::Open, "/r/c", "inventory ext:xlsx"),
        ev(NOW - 60, Kind::Jump, "/r/d", "jumped"),
        ev(NOW - 60, Kind::Pin, "/r/d", "pinned"),
        ev(NOW - 60, Kind::Open, "/r/e", ""),
    ]);
    let got = h.past_searches(NOW as f64, 10);
    assert_eq!(got, ["Invoice 2025", "inventory ext:xlsx", "old thing"]);
    assert_eq!(h.past_searches(NOW as f64, 1), ["Invoice 2025"]);
}

/// By the time of the last open alone: showing, copying, jumping and importing are not opening.
#[test]
fn the_last_opened_are_listed_by_time_however_much_the_others_are_used() {
    let es = named(&[
        "daily.txt",
        "once.txt",
        "copied.txt",
        "jump.txt",
        "seed.txt",
    ]);
    let (e, _dir) = attached(&es);
    let now = crate::now();
    let at = |name: &str, how, ago: i64| e.record_use_at(&path(&es, name), how, "", now - ago);
    for day in 1..20 {
        at("daily.txt", Use::Open, day * 86_400);
    }
    at("once.txt", Use::Open, 60);
    at("daily.txt", Use::Copy, 5);
    at("copied.txt", Use::Copy, 5);
    at("copied.txt", Use::Reveal, 5);
    at("jump.txt", Use::Jump, 5);
    e.import_uses(&[(path(&es, "seed.txt"), now, 1.0)]);
    // Not in the index: it takes no line.
    e.record_use(Path::new("/nowhere/gone.txt"), Use::Open, "");
    let last = |limit, listed: &[crate::TopHit]| -> Vec<String> {
        let last = e.last_opened(limit, listed).into_iter();
        last.map(|t| t.row.name).collect()
    };
    assert_eq!(last(5, &[]), ["once.txt", "daily.txt"]);
    assert_eq!(last(1, &[]), ["once.txt"]);
    let once = e.last_opened(1, &[]);
    assert_eq!(once[0].why.opened, Some(now - 60));
    assert_eq!(
        last(1, &once),
        ["daily.txt"],
        "what is listed takes no line"
    );
    e.lower(&path(&es, "once.txt"), true);
    assert_eq!(last(5, &[]), ["daily.txt"]);
    e.forget(&path(&es, "daily.txt")).unwrap();
    assert!(last(5, &[]).is_empty());
}
