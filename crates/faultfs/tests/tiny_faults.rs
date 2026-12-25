//! The tiny profile's file read through faultfs: failed, short, flipped and stalled reads.
//! Every query must finish, a page that cannot be trusted marks the file damaged, and a query
//! stalled on the disk that is cancelled (QueryWatch) gets out after the read in flight.

#![cfg(target_os = "linux")]

mod common;

use common::*;
use faultfs::{mount_for_test, Fault, Mount, Options, Rule};
use index_core::{
    Attr, Budget, Fold, Order, Pager, QueryWatch, RowQuery, SortKey, Store, Tiny, TinyCount,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ROWS: usize = 40_000;

struct Fixture {
    mount: Mount,
    clean: Vec<String>,
    /// Holds what is mounted, so it goes last.
    _base: testkit::TempDir,
}

/// A tiny file written from a saved index, its answers read straight from the source, and
/// the source mounted.
fn fixture() -> Option<Fixture> {
    let base = testkit::TempDir::new();
    let src = base.join("src");
    save_store(&src.join("store"), 7, ROWS);
    let snap = Store::open_read(&src.join("store"), ID).unwrap();
    Tiny::write(&snap, 1, &src, "tiny").unwrap();
    drop(snap);
    let (tiny, pager) = open_tiny(&src.join("tiny"));
    let clean = answers_tiny(&tiny, &pager, None);
    assert!(!tiny.damaged());
    let mount = mount_for_test(&src, Options::default())?;
    Some(Fixture {
        mount,
        clean,
        _base: base,
    })
}

/// Open through a 1 MiB page cache, so that queries read many pages.
fn open_tiny(path: &std::path::Path) -> (Arc<Tiny>, Pager) {
    let pager = Pager::new(Budget::new(Some(1 << 20)));
    let tiny = Tiny::open(path, &pager).expect("opens");
    (Arc::new(tiny), pager)
}

const TEXTS: &[&str] = &["con", "lib", "photo", "zeta", "readme", "1"];

fn orders() -> [Order; 3] {
    [
        Order {
            key: SortKey::Name,
            descending: false,
        },
        Order {
            key: SortKey::Attr(Attr::Size),
            descending: true,
        },
        Order {
            key: SortKey::Attr(Attr::Modified),
            descending: true,
        },
    ]
}

/// Each text in each order, cold: the first 30 rows' names and the exact count, then the
/// quick count.
fn answers_tiny(t: &Tiny, pager: &Pager, watch: Option<&QueryWatch>) -> Vec<String> {
    let mut out = Vec::new();
    for text in TEXTS {
        for order in orders() {
            pager.clear();
            let mut q = RowQuery::default();
            q.text = Some(text.as_bytes());
            q.fold = Fold::Bare;
            q.limit = 30;
            q.want_total = true;
            q.order = order;
            q.watch = watch;
            match t.query(&q) {
                Ok(h) => {
                    let names: Vec<String> = t
                        .entries(&h.rows)
                        .iter()
                        .map(|e| String::from_utf8_lossy(e.name()).into_owned())
                        .collect();
                    out.push(format!(
                        "{text} {order:?}: {} | {:?}",
                        names.join(","),
                        h.total
                    ));
                }
                Err(e) => out.push(format!("{text} {order:?}: error {e:?}")),
            }
        }
        let mut q = RowQuery::default();
        q.text = Some(text.as_bytes());
        q.fold = Fold::Bare;
        q.want_total = true;
        pager.clear();
        let c: Result<TinyCount, _> = t.quick_count(&q);
        out.push(format!("{text} quick {c:?}"));
    }
    out
}

/// Open through the mount, then run the queries under `rules` (set after opening, so the
/// open itself reads clean). Returns (answers, damaged, faults).
fn under(f: &Fixture, rules: Vec<Rule>) -> (Vec<String>, bool, u64) {
    let (tiny, pager) = open_tiny(&f.mount.path().join("tiny"));
    assert_eq!(
        answers_tiny(&tiny, &pager, None),
        f.clean,
        "through the mount, no faults"
    );
    f.mount.set_rules(rules);
    let before = f.mount.stats().faults;
    let (t, p) = (tiny.clone(), pager.clone());
    let got = within(120, move || answers_tiny(&t, &p, None));
    let faults = f.mount.stats().faults - before;
    f.mount.set_rules(Vec::new());
    (got, tiny.damaged(), faults)
}

#[test]
fn eio_on_tiny_pages_marks_it_damaged() {
    let Some(f) = fixture() else { return };
    // Every other 64 KiB of the file past its first page fails.
    let rules = (1..64u64)
        .step_by(2)
        .map(|k| Rule::new("tiny", Fault::Eio).range(k << 16, (k << 16) + 4096))
        .collect();
    let (_, damaged, faults) = under(&f, rules);
    assert!(faults > 0, "the rules never fired");
    assert!(damaged);
}

#[test]
fn flipped_tiny_pages_mark_it_damaged() {
    let Some(f) = fixture() else {
        return;
    };
    let (_, damaged, faults) = under(
        &f,
        vec![Rule::new("tiny", Fault::Flip(1)).range(4096, u64::MAX)],
    );
    assert!(faults > 0, "the rule never fired");
    assert!(damaged);
}

#[test]
fn short_tiny_reads_change_nothing() {
    let Some(f) = fixture() else {
        return;
    };
    let (got, damaged, faults) = under(&f, vec![Rule::new("tiny", Fault::Short(777))]);
    assert!(faults > 0, "the rule never fired");
    assert!(!damaged);
    assert_eq!(got, f.clean);
}

/// A query stopped while the disk stalls returns after the reads it makes before it looks at
/// its watch (finding its candidates and the first batch of its window), not after all its
/// reads. Measured 2026-12-22: 43 reads in all, 6 with the watch already stopped, and the
/// stalled run stopped at 250 ms returned after 6 reads of 100 ms (0.6-0.8 s).
#[test]
fn a_cancelled_query_gets_out_of_a_stalled_disk() {
    let Some(f) = fixture() else {
        return;
    };
    let (tiny, pager) = open_tiny(&f.mount.path().join("tiny"));
    // The query: the largest matches and the exact count of a long word, which tests every
    // candidate name. Returns the reads it made.
    let run = |watch: Arc<QueryWatch>| {
        let (t, p) = (tiny.clone(), pager.clone());
        let r0 = f.mount.stats().reads;
        within(120, move || {
            p.clear();
            let mut q = RowQuery::default();
            q.text = Some(b"readme");
            q.fold = Fold::Bare;
            q.limit = 300;
            q.want_total = true;
            q.order = orders()[1];
            q.watch = Some(&watch);
            let _ = t.query(&q);
        });
        f.mount.stats().reads - r0
    };
    let all = run(Arc::new(QueryWatch::default()));
    let stopped = Arc::new(QueryWatch::default());
    stopped.stop();
    let setup = run(stopped);
    assert!(
        all >= 2 * setup + 10,
        "the query reads too little to tell a cancel apart: {all} reads, {setup} before it looks"
    );

    let stall = Duration::from_millis(100);
    f.mount
        .set_rules(vec![Rule::new("tiny", Fault::Stall(stall))]);
    let watch = Arc::new(QueryWatch::default());
    let w = watch.clone();
    let stop_at = Duration::from_millis(250);
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(stop_at);
        w.stop();
    });
    let t = Instant::now();
    let stalled = run(watch);
    let took = t.elapsed();
    stopper.join().unwrap();
    f.mount.set_rules(Vec::new());
    eprintln!(
        "{all} reads in all, {setup} with the watch stopped first; stopped at {} ms of a disk \
         stalling {} ms a read: returned in {:.0} ms after {stalled} reads",
        stop_at.as_millis(),
        stall.as_millis(),
        took.as_secs_f64() * 1e3,
    );
    // Out after its setup and the reads in flight (one per counting thread, at most 8).
    assert!(
        stalled <= setup + 8,
        "{stalled} reads, {setup} of setup, {all} in all"
    );
    // The reads it made, two more, and a second of slack for a busy shared machine; the count
    // of reads above is what tells a cancel that works.
    assert!(
        took < stall * (stalled as u32 + 2) + Duration::from_secs(1),
        "{took:?} for {stalled} reads"
    );
    assert!(!tiny.damaged(), "a stall is not damage");
}
