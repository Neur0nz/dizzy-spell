//! Merge scratch budget: what folding a batch of changes into a 1M-entry base (100k in the fast
//! tier, `testkit::scaled`) allocates at its peak, against the base it rewrites. A merge runs on
//! the writer thread while the old snapshot still serves queries, so its peak is the most the
//! index can briefly hold beyond its Budget. See docs/perf/memory.md.
//!
//! The counting allocator below is this binary's global allocator, so this file is its own
//! test binary and its counters see this process only. Not under Miri.
#![cfg(not(miri))]

use index_core::{
    Base, BuildOptions, EntryInput, Snapshot, Writer, WriterOptions, NO_PARENT, ROOT,
};
use std::sync::Arc;
use testkit::alloc::{exclusive, Counting};

#[global_allocator]
static ALLOC: Counting = Counting::new();

fn snapshot(entries: usize) -> Snapshot {
    snapshot_cut(entries, &BuildOptions::default())
}

fn snapshot_cut(entries: usize, opt: &BuildOptions) -> Snapshot {
    let tree = testkit::corpus::tree(entries, 0x9E37_79B9_7F4A_7C15);
    let inputs: Vec<EntryInput<'_>> = tree
        .iter()
        .map(|e| EntryInput {
            parent: e.parent.unwrap_or(NO_PARENT),
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    Snapshot::new(Arc::new(
        Base::build(&inputs, opt).expect("the tree builds"),
    ))
}

/// Up to `n` folders, the top ones first.
fn folders(s: &Snapshot, n: usize) -> Vec<u32> {
    let mut found = vec![ROOT];
    let mut at = 0;
    while at < found.len() && found.len() < n {
        for h in s.children(found[at]).into_iter().flatten() {
            if let Some(f) = s.entry(h).and_then(|e| e.folder) {
                found.push(f);
            }
        }
        at += 1;
    }
    found.truncate(n);
    found
}

// Measured on 2026-12-05 (4 cores): at 1M entries the base held 39.8 MB, and the merge of 1%
// changes peaked at 38.8 MB (0.976 of the base) in 2.91 allocations an entry; at 100k, 0.773 of
// the base in 3.4 an entry. Whether the changes sat in 1, 20, 200 or 5000 folders made no
// difference (0.971-0.976 at 1M): a merge of a few changes rebuilds about a base's worth of
// tables, in millions of small blocks, which is the kind of churn glibc keeps freed memory
// from (docs/perf/memory.md). The bounds are 1.5x the measured worst: a merge that held the
// old and new base whole at once (2x) fails, and so does one that allocates per entry more
// than it does now.
const PEAK_OF_BASE: f64 = 1.5;
const ALLOCATIONS_PER_ENTRY: f64 = 5.0;
// Two of 16 segments at a time (2026-12-23): 0.264 of the base at 1M entries, and 0.479 at 100k,
// where what does not grow with the entries weighs more. All 16 at once is about a base.
const PARTS_PEAK_OF_BASE: f64 = 0.7;

#[test]
fn a_merge_peaks_within_its_share_of_the_base() {
    let _one = exclusive();
    let entries = testkit::scaled(1_000_000);
    let s = snapshot(entries);
    let base = s.bytes().total();
    let before = ALLOC.counts().current;
    let parents = folders(&s, 5_000);
    let mut w = Writer::new(&s, WriterOptions::default());
    let n = entries / 100;
    for i in 0..n {
        let p = parents[(i * 7919) % parents.len()];
        let name = format!("merged_{i}.new");
        match i % 10 {
            0 => drop(w.put_folder(p, format!("mergedir_{i}").as_bytes(), i as i64)),
            9 => drop(w.remove(p, format!("merged_{}.new", i - 1).as_bytes())),
            _ => drop(w.put_file(p, name.as_bytes(), i as u64, i as i64)),
        }
    }
    let published = w.publish().expect("the changes publish");
    let (merged, used) = ALLOC.measure(|| w.merge());
    let merged = merged.expect("something to merge");
    let ratio = used.peak as f64 / base as f64;
    let per_entry = used.allocations as f64 / entries as f64;
    eprintln!(
        "merge of {n} changes at {entries} entries: base {base} B, peak {} B ({ratio:.3} of the base), held {} B, {} allocations ({per_entry:.2} an entry)",
        used.peak, used.held, used.allocations
    );
    assert!(ratio <= PEAK_OF_BASE, "merge peak {ratio:.3} of the base");
    assert!(
        per_entry <= ALLOCATIONS_PER_ENTRY,
        "merge made {per_entry:.2} allocations an entry"
    );
    assert_eq!(merged.rows(), published.rows());
    // What the merge and the changes left behind is theirs: gone once they are.
    drop((merged, published, parents, w));
    let left = ALLOC.counts().current as isize - before as isize;
    assert!(
        left.abs() <= 64 << 10,
        "{left} B left after the writer went"
    );
}

/// A merge that hands on what it has after every few segments, as the writer thread does,
/// holds about those beside the index, however many it writes: here 2 of 16 at a time, with
/// changes in all of them.
#[test]
fn a_merge_in_parts_holds_a_few_segments_beside_the_index() {
    let _one = exclusive();
    let entries = testkit::scaled(1_000_000);
    let mut cut = BuildOptions::default();
    cut.segment_rows = entries / 16;
    let s = snapshot_cut(entries, &cut);
    let base = s.bytes().total();
    let parents = folders(&s, usize::MAX);
    let mut opt = WriterOptions::default();
    opt.merge_segments = 2;
    let mut w = Writer::new(&s, opt);
    drop(s);
    for i in 0..entries / 100 {
        let p = parents[(i * 7919) % parents.len()];
        w.put_file(p, format!("merged_{i}.new").as_bytes(), i as u64, 0)
            .expect("a folder that is there");
    }
    drop(w.publish());
    let mut parts = 0;
    let ((), used) = ALLOC.measure(|| loop {
        drop(w.merge_part().expect("a part to merge"));
        parts += 1;
        if !w.merging() {
            break;
        }
    });
    let ratio = used.peak as f64 / base as f64;
    eprintln!("merge in {parts} parts at {entries} entries: peak {ratio:.3} of the base {base} B");
    assert!(parts >= 7, "{parts} parts for 16 segments of changes");
    assert!(ratio <= PARTS_PEAK_OF_BASE, "peak {ratio:.3} of the base");
    assert!(w.merge().is_none(), "nothing is left to merge");
}

/// `Snapshot::write_path` writes a row's path into the caller's buffers: once they have grown
/// to the longest path, writing the paths of every entry of the first 2,000 folders (top
/// first) allocates nothing. `Snapshot::path` before it made a `Vec` of names for each, and
/// the engine then one more `Vec` and an `OsString` for each name (2026-12-06).
#[test]
fn writing_paths_allocates_nothing_once_warm() {
    let _one = exclusive();
    let s = snapshot(testkit::scaled(1_000_000));
    let hits: Vec<_> = folders(&s, 2_000)
        .into_iter()
        .flat_map(|f| s.children(f).unwrap_or_default())
        .collect();
    let (mut out, mut stack) = (Vec::new(), Vec::new());
    let mut bytes = 0;
    for &h in &hits {
        s.write_path(h, &mut out, &mut stack)
            .expect("a living entry");
        bytes += out.len();
    }
    let (again, used) = ALLOC.measure(|| {
        let mut n = 0;
        for &h in &hits {
            s.write_path(h, &mut out, &mut stack)
                .expect("a living entry");
            n += out.len();
        }
        n
    });
    eprintln!(
        "write_path of {} entries ({bytes} B of paths): {} allocations, peak {} B",
        hits.len(),
        used.allocations,
        used.peak
    );
    assert_eq!(again, bytes);
    assert!(hits.len() > 1_000, "{} entries", hits.len());
    assert_eq!(used.allocations, 0, "write_path allocated");
    // The same path as `path`'s names joined: `/a/b/c`, or `C:\a\b` on Windows (the
    // corpus's names hold no separator).
    let sep = if cfg!(windows) { b'\\' } else { b'/' };
    for &h in hits.iter().step_by(97) {
        s.write_path(h, &mut out, &mut stack).unwrap();
        let mut joined = Vec::new();
        for (k, n) in s.path(h).unwrap().iter().enumerate() {
            if k > 0 || !cfg!(windows) {
                joined.push(sep);
            }
            joined.extend_from_slice(n);
        }
        if cfg!(windows) && !joined.contains(&sep) {
            joined.push(sep);
        }
        assert_eq!(out, joined);
    }
}
