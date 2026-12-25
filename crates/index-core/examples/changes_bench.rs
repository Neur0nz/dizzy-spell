//! Measure the live-changes layer: the writer, the delta, the order map and the publishing cell.
//!
//!   cargo run --release -p index-core --example changes_bench -- <names-file> [flags]
//!
//! Flags: `--part <list>` runs only some parts. The list is separated by commas and holds any
//! of `scope`, `changes`, `first`, `delta`, `moves`, `merge`, `keyed`, `pin`. The default is all of them.
//! `--lines N` uses only the first N lines of the names file, for a quick check on a small tree.
//!
//! Every non-empty line of the names file is one entry's name. A tree is synthesized around the
//! names with a fixed seed, exactly as `rows_bench` does, and a base is built from it. The parts
//! are scoped searches, single changes, the first index, queries over a delta, folder moves,
//! merges, and what pinning a snapshot costs.
//!
//! The input holds real file names. This program prints only counts, bytes, times and labels
//! fixed in this source. It never prints a name, a path or an error text that could hold one.

use index_core::{
    Attr, Base, BuildOptions, Cell, CellKind, ChangeError, EntryInput, FolderId, Kind, Options,
    Outcome, RowOptions, RowQuery, Snapshot, SortKey, Writer, WriterOptions, NO_PARENT, ROOT,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hint::black_box;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

#[path = "support/tree.rs"]
mod tree;
use tree::*;

/// "No folder", for an entry that is a file.
const NO_ID: u32 = u32::MAX;
/// Queries are timed as the best of this many runs.
const QUERY_RUNS: usize = 7;
/// The parts, in the order they run.
const PARTS: [&str; 8] = [
    "scope", "changes", "first", "delta", "moves", "merge", "keyed", "pin",
];

impl Rng {
    /// Uniform in `0..n`.
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

// ---------------------------------------------------------------------------------------------
// Timing and small helpers

fn best_ms_of(runs: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..runs {
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    best
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

/// Stop with a message fixed in this source. Error values are never printed.
fn fail(message: &'static str) -> ! {
    eprintln!("changes_bench: {message}");
    std::process::exit(1);
}

/// The value at fraction `p` of a sorted list. Zero for an empty list.
fn at_fraction(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

fn sorted(values: &[f64]) -> Vec<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v
}

fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Let the lines printed so far be seen while a long part runs.
fn flush() {
    let _ = std::io::stdout().flush();
}

// ---------------------------------------------------------------------------------------------
// Arguments

struct Args {
    names_file: String,
    parts: Vec<String>,
    lines: Option<usize>,
}

impl Args {
    fn has(&self, part: &str) -> bool {
        self.parts.iter().any(|p| p == part)
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: changes_bench <names-file> [--part scope,changes,first,delta,moves,merge,keyed,pin] [--lines N]"
    );
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut names_file = None;
    let mut parts: Vec<String> = PARTS.iter().map(|p| p.to_string()).collect();
    let mut lines = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--part" => {
                let list = it.next().unwrap_or_else(|| usage());
                parts = list.split(',').map(str::to_string).collect();
                if parts.iter().any(|p| !PARTS.contains(&p.as_str())) {
                    usage();
                }
            }
            "--lines" => match it.next().and_then(|s| s.parse().ok()) {
                Some(n) if n > 0 => lines = Some(n),
                _ => usage(),
            },
            _ if a.starts_with("--") => usage(),
            _ => names_file = Some(a),
        }
    }
    Args {
        names_file: names_file.unwrap_or_else(|| usage()),
        parts,
        lines,
    }
}

// ---------------------------------------------------------------------------------------------
// What the benchmark knows about the tree it built

/// The synthesized entries with the folder ID the base gave each folder. The parts draw their
/// changes from it, so no part has to read the tree back out of a snapshot.
struct Known<'a> {
    entries: Vec<EntryInput<'a>>,
    /// The folder ID of each entry that is a folder. `NO_ID` for a file.
    id_of: Vec<u32>,
    /// The entry of each folder ID. `NO_PARENT` for the root, which has no entry.
    entry_of: Vec<u32>,
    /// The entries that are files, and those that are folders, in input order.
    files: Vec<u32>,
    dirs: Vec<u32>,
}

impl<'a> Known<'a> {
    /// Find each folder's ID by looking it up under its parent. The synthesizer always places a
    /// folder before its children, so one pass in input order is enough.
    fn new(entries: Vec<EntryInput<'a>>, snap: &Snapshot) -> Known<'a> {
        let mut id_of = vec![NO_ID; entries.len()];
        let mut entry_of = vec![NO_PARENT; snap.folders() as usize];
        let (mut files, mut dirs) = (Vec::new(), Vec::new());
        for (i, e) in entries.iter().enumerate() {
            if !e.is_dir {
                files.push(i as u32);
                continue;
            }
            let parent = match e.parent {
                NO_PARENT => ROOT,
                p => id_of[p as usize],
            };
            if parent == NO_ID {
                fail("a folder came before its parent in the synthesized tree");
            }
            let id = snap
                .lookup(parent, e.name)
                .and_then(|hit| snap.entry(hit))
                .and_then(|found| found.folder);
            let Some(id) = id else {
                fail("a folder of the synthesized tree is not in the base");
            };
            id_of[i] = id;
            entry_of[id as usize] = i as u32;
            dirs.push(i as u32);
        }
        if files.is_empty() || dirs.len() < 2 {
            fail("the tree is too small: it needs files and at least two folders");
        }
        Known {
            entries,
            id_of,
            entry_of,
            files,
            dirs,
        }
    }

    /// Folders of the base, the root included. Their IDs are `0..folders`.
    fn folders(&self) -> usize {
        self.entry_of.len()
    }

    /// The ID of the folder an entry is in.
    fn parent_id(&self, entry: u32) -> FolderId {
        match self.entries[entry as usize].parent {
            NO_PARENT => ROOT,
            p => self.id_of[p as usize],
        }
    }

    fn name(&self, entry: u32) -> &'a [u8] {
        self.entries[entry as usize].name
    }

    fn any_folder(&self, rng: &mut Rng) -> FolderId {
        rng.below(self.folders()) as FolderId
    }

    fn any_file(&self, rng: &mut Rng) -> u32 {
        self.files[rng.below(self.files.len())]
    }

    /// The name of any entry: a name the index already knows.
    fn any_name(&self, rng: &mut Rng) -> &'a [u8] {
        self.entries[rng.below(self.entries.len())].name
    }

    /// `count` different files, or all of them when there are fewer.
    fn distinct_files(&self, rng: &mut Rng, count: usize) -> Vec<u32> {
        let count = count.min(self.files.len());
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(count);
        while out.len() < count {
            let e = self.any_file(rng);
            if seen.insert(e) {
                out.push(e);
            }
        }
        out
    }
}

/// A name the index has not seen: a counter in front of a name it has. The extension and most
/// of the bytes stay those of a real name, so needles match new names as often as old ones.
fn fresh_name(out: &mut Vec<u8>, counter: u64, like: &[u8]) {
    out.clear();
    out.extend_from_slice(format!("n{counter}-").as_bytes());
    out.extend_from_slice(like);
}

// ---------------------------------------------------------------------------------------------
// Part: scope

/// Read a large buffer at a stride of one cache line, so that what the search needs is no
/// longer in the cache.
fn disturb(buffer: &[u8]) {
    let mut sum = 0u64;
    let mut i = 0;
    while i < buffer.len() {
        sum += u64::from(buffer[i]);
        i += 64;
    }
    black_box(sum);
}

/// Mean microseconds per call over a sample, warm: the best of five passes.
fn stretch_warm(snap: &Snapshot, sample: &[FolderId], use_hint: bool) -> f64 {
    let ms = best_ms_of(5, || {
        for &f in sample {
            black_box(snap.stretch_of(f, use_hint));
        }
    });
    ms * 1e3 / sample.len().max(1) as f64
}

/// Mean microseconds per call over a sample, with the cache disturbed before each call.
fn stretch_disturbed(snap: &Snapshot, sample: &[FolderId], use_hint: bool, buffer: &[u8]) -> f64 {
    let mut total = Duration::ZERO;
    for &f in sample {
        disturb(buffer);
        let t = Instant::now();
        black_box(snap.stretch_of(f, use_hint));
        total += t.elapsed();
    }
    total.as_secs_f64() * 1e6 / sample.len().max(1) as f64
}

fn part_scope(snap: &Snapshot, known: &Known<'_>) {
    const DISTURB_BYTES: usize = 256 << 20;
    let folders = known.folders();
    // Folders in each folder's subtree, itself included. Children come after their parents in
    // the input, so one pass backwards adds every subtree to its parent.
    let mut beneath = vec![1u32; folders];
    for &e in known.dirs.iter().rev() {
        let own = beneath[known.id_of[e as usize] as usize];
        beneath[known.parent_id(e) as usize] += own;
    }
    let mut rng = Rng(0x5C09_E5C0_9E5C_09E1);
    let random: Vec<FolderId> = (0..1_000).map(|_| known.any_folder(&mut rng)).collect();
    let mut middle: Vec<FolderId> = (0..folders as u32)
        .filter(|&f| (100..=10_000).contains(&beneath[f as usize]))
        .collect();
    let middle_all = middle.len();
    // A partial shuffle: the first thousand are a random thousand.
    let keep = middle.len().min(1_000);
    for i in 0..keep {
        let j = i + rng.below(middle.len() - i);
        middle.swap(i, j);
    }
    middle.truncate(keep);
    let mut largest: Vec<FolderId> = (0..folders as u32).collect();
    largest.sort_by_key(|&f| (std::cmp::Reverse(beneath[f as usize]), f));
    largest.truncate(2_000);

    let buffer = vec![1u8; DISTURB_BYTES];
    let disturb_ms = best_ms_of(3, || disturb(&buffer));

    println!("\n== scope: the stretch search per folder, on the base snapshot with no changes ==");
    println!(
        "mean microseconds per call. warm: best of 5 passes over the sample. disturbed: one \
         pass; before each call {} MB are read at a stride of 64 bytes, outside the timed \
         region (one such read takes {:.1} ms)",
        DISTURB_BYTES >> 20,
        disturb_ms
    );
    println!(
        "folders with 100 to 10,000 folders in their stretch: {middle_all}; a stretch counts \
         the folder itself"
    );
    println!(
        "{:<34} {:>7} {:>12} | {:>10} {:>12} | {:>14} {:>17}",
        "sample",
        "folders",
        "mean stretch",
        "warm hint",
        "warm no hint",
        "disturbed hint",
        "disturbed no hint"
    );
    let samples = [
        ("1,000 drawn at random", &random),
        ("1,000 with a stretch of 100-10,000", &middle),
        ("the 2,000 largest", &largest),
    ];
    for (label, sample) in samples {
        let mean = sample
            .iter()
            .map(|&f| f64::from(beneath[f as usize]))
            .sum::<f64>()
            / sample.len().max(1) as f64;
        let warm = [true, false].map(|hint| stretch_warm(snap, sample, hint));
        let cold = [true, false].map(|hint| stretch_disturbed(snap, sample, hint, &buffer));
        println!(
            "{:<34} {:>7} {:>12.1} | {:>10.3} {:>12.3} | {:>14.3} {:>17.3}",
            label,
            sample.len(),
            mean,
            warm[0],
            warm[1],
            cold[0],
            cold[1]
        );
        flush();
    }
    let mut mismatches = 0usize;
    let mut missing = 0usize;
    for f in 0..folders as u32 {
        let with = snap.stretch_of(f, true);
        mismatches += usize::from(with != snap.stretch_of(f, false));
        missing += usize::from(with.is_none());
    }
    println!(
        "every folder checked ({folders}): answers that differ with and without the hint: \
         {mismatches}; folders with no stretch: {missing}"
    );
}

// ---------------------------------------------------------------------------------------------
// Part: changes

/// What a run of calls of one kind did.
#[derive(Default)]
struct Tally {
    calls: usize,
    changed: usize,
    unchanged: usize,
    refused: usize,
    /// Time inside the calls counted in `timed`.
    seconds: f64,
    timed: usize,
}

impl Tally {
    fn note(&mut self, result: Result<Outcome, ChangeError>) {
        self.calls += 1;
        match result {
            Ok(Outcome::Changed) => self.changed += 1,
            Ok(Outcome::Unchanged) => self.unchanged += 1,
            Err(_) => self.refused += 1,
        }
    }

    fn micros_per_call(&self) -> f64 {
        self.seconds * 1e6 / self.timed.max(1) as f64
    }
}

fn print_tally_header() {
    println!(
        "{:<46} {:>7} {:>8} {:>10} {:>8} {:>10} {:>11}",
        "kind", "calls", "changed", "unchanged", "refused", "us/call", "publish ms"
    );
}

fn print_tally(label: &str, tally: &Tally, publish_ms: f64) {
    println!(
        "{:<46} {:>7} {:>8} {:>10} {:>8} {:>10.3} {:>11.3}",
        label,
        tally.calls,
        tally.changed,
        tally.unchanged,
        tally.refused,
        tally.micros_per_call(),
        publish_ms
    );
    flush();
}

/// Time one kind of change: a fresh writer over the base snapshot, every call in one timed
/// loop, then one publish, timed apart. The arguments are made before the clock starts.
fn time_kind<A>(
    label: &str,
    snap: &Snapshot,
    calls: &[A],
    mut change: impl FnMut(&mut Writer, &A) -> Result<Outcome, ChangeError>,
) {
    let mut w = Writer::new(snap, WriterOptions::default());
    let mut tally = Tally::default();
    let t = Instant::now();
    for call in calls {
        let result = change(&mut w, call);
        tally.note(result);
    }
    tally.seconds = t.elapsed().as_secs_f64();
    tally.timed = tally.calls;
    let t = Instant::now();
    black_box(w.publish());
    print_tally(label, &tally, ms_since(t));
}

/// What `random_moves` skipped before calling the writer.
#[derive(Default)]
struct MoveSkips {
    /// The new parent already had an entry of that name. Moving there would remove it.
    name_taken: usize,
}

/// Move random folders to random other folders until `want` moves are done. A refused move is
/// counted and skipped. `moved` holds the present parent of every folder moved so far, and is
/// kept up to date. Only the calls that moved a folder are timed.
fn random_moves(
    w: &mut Writer,
    known: &Known<'_>,
    rng: &mut Rng,
    moved: &mut HashMap<FolderId, FolderId>,
    want: usize,
) -> (Tally, MoveSkips) {
    let mut tally = Tally::default();
    let mut skips = MoveSkips::default();
    let folders = known.folders();
    let mut tries = 0usize;
    while tally.changed < want && tries < want.saturating_mul(50) {
        tries += 1;
        // Never the root.
        let folder = 1 + rng.below(folders - 1) as FolderId;
        let to = known.any_folder(rng);
        let entry = known.entry_of[folder as usize];
        let name = known.name(entry);
        let parent = moved
            .get(&folder)
            .copied()
            .unwrap_or_else(|| known.parent_id(entry));
        if to == folder || to == parent {
            continue;
        }
        if w.find(to, name).is_some() {
            skips.name_taken += 1;
            continue;
        }
        let t = Instant::now();
        let result = w.rename(parent, name, to, name);
        let took = t.elapsed().as_secs_f64();
        if result == Ok(Outcome::Changed) {
            tally.seconds += took;
            tally.timed += 1;
            moved.insert(folder, to);
        }
        tally.note(result);
    }
    (tally, skips)
}

/// Remove `want` random folders that have `rows` entries beneath them, each call timed alone.
/// A folder beneath one already removed is not drawn. Returns the tally and the rows beneath
/// the folders removed.
fn remove_folders(
    snap: &Snapshot,
    known: &Known<'_>,
    rng: &mut Rng,
    rows: std::ops::RangeInclusive<u32>,
    want: usize,
) -> (Tally, u64, f64) {
    let base = snap.base();
    let mut w = Writer::new(snap, WriterOptions::default());
    let mut gone: HashSet<FolderId> = HashSet::new();
    let mut tally = Tally::default();
    let mut rows_beneath = 0u64;
    let mut tries = 0usize;
    while tally.changed < want && tries < 4_000_000 {
        tries += 1;
        let folder = 1 + rng.below(known.folders() - 1) as FolderId;
        let under = base.entries_under(folder).unwrap_or(0);
        if !rows.contains(&under) {
            continue;
        }
        // Walk up to the root: skip a folder that is itself gone or beneath one that is.
        let mut up = folder;
        let mut lost = false;
        while up != ROOT {
            if gone.contains(&up) {
                lost = true;
                break;
            }
            up = known.parent_id(known.entry_of[up as usize]);
        }
        if lost {
            continue;
        }
        let entry = known.entry_of[folder as usize];
        let (parent, name) = (known.parent_id(entry), known.name(entry));
        let t = Instant::now();
        let outcome = w.remove(parent, name);
        tally.seconds += t.elapsed().as_secs_f64();
        tally.timed += 1;
        tally.note(Ok(outcome));
        if outcome == Outcome::Changed {
            gone.insert(folder);
            rows_beneath += u64::from(under);
        }
    }
    let t = Instant::now();
    black_box(w.publish());
    (tally, rows_beneath, ms_since(t))
}

/// Put one new file in a random folder. Every second one has a name the index already knows,
/// the others a name it has not seen.
/// A new file in a random folder, named like a random entry. Its time is any in the five years,
/// or with `recent` within the last day.
fn put_new_file(
    w: &mut Writer,
    known: &Known<'_>,
    rng: &mut Rng,
    counter: u64,
    scratch: &mut Vec<u8>,
    recent: bool,
) -> Result<Outcome, ChangeError> {
    let like = known.any_name(rng);
    let folder = known.any_folder(rng);
    let modified = if recent {
        rng.between(GEN_NOW - DAY, GEN_NOW + 1)
    } else {
        draw_any_time(rng)
    };
    let size = draw_size(rng, like);
    if counter.is_multiple_of(2) {
        w.put_file(folder, like, size, modified)
    } else {
        fresh_name(scratch, counter, like);
        w.put_file(folder, scratch, size, modified)
    }
}

fn part_changes(snap: &Snapshot, known: &Known<'_>) {
    const CALLS: usize = 10_000;
    let mut rng = Rng(0xC4A9_6E5C_4A96_E5C1);
    println!("\n== changes: the cost of each kind of change, per call ==");
    println!(
        "each kind on a fresh writer over the base snapshot, about {CALLS} calls in one timed \
         loop, arguments drawn before the clock starts, then one publish timed apart. folder \
         moves and removals are timed call by call"
    );
    print_tally_header();

    // New files, with a name the index has not seen and with one it knows.
    let mut scratch = Vec::new();
    let fresh: Vec<(FolderId, Vec<u8>)> = (0..CALLS)
        .map(|i| {
            fresh_name(&mut scratch, i as u64, known.any_name(&mut rng));
            (known.any_folder(&mut rng), scratch.clone())
        })
        .collect();
    time_kind(
        "a new file, a name not seen before",
        snap,
        &fresh,
        |w, c| w.put_file(c.0, &c.1, 4_096, GEN_NOW),
    );
    let familiar: Vec<(FolderId, &[u8])> = (0..CALLS)
        .map(|_| (known.any_folder(&mut rng), known.any_name(&mut rng)))
        .collect();
    time_kind(
        "a new file, a name the index knows",
        snap,
        &familiar,
        |w, c| w.put_file(c.0, c.1, 4_096, GEN_NOW),
    );

    // Changes to files of the base.
    let resized = known.distinct_files(&mut rng, CALLS);
    time_kind("a file's size changed", snap, &resized, |w, &e| {
        let was = &known.entries[e as usize];
        w.put_file(known.parent_id(e), was.name, was.size + 1, was.modified)
    });
    let removed = known.distinct_files(&mut rng, CALLS);
    time_kind("a file removed", snap, &removed, |w, &e| {
        Ok(w.remove(known.parent_id(e), known.name(e)))
    });
    let renamed: Vec<(u32, Vec<u8>)> = known
        .distinct_files(&mut rng, CALLS)
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            fresh_name(&mut scratch, i as u64, known.name(e));
            (e, scratch.clone())
        })
        .collect();
    time_kind(
        "a file renamed within its folder",
        snap,
        &renamed,
        |w, c| {
            let parent = known.parent_id(c.0);
            w.rename(parent, known.name(c.0), parent, &c.1)
        },
    );

    // Folders.
    time_kind("a new folder", snap, &fresh, |w, c| {
        w.put_folder(c.0, &c.1, GEN_NOW).map(|_| Outcome::Changed)
    });
    let mut w = Writer::new(snap, WriterOptions::default());
    let (tally, skips) = random_moves(&mut w, known, &mut rng, &mut HashMap::new(), CALLS);
    let t = Instant::now();
    black_box(w.publish());
    print_tally(
        "a folder moved to another random folder",
        &tally,
        ms_since(t),
    );
    drop(w);
    let small = remove_folders(snap, known, &mut rng, 1..=1_000, 1_000);
    print_tally("a folder removed, 1-1,000 rows beneath", &small.0, small.2);
    let large = remove_folders(snap, known, &mut rng, 1_001..=100_000, 100);
    print_tally(
        "a folder removed, 1,001-100,000 rows beneath",
        &large.0,
        large.2,
    );
    println!(
        "folder moves: us/call is over the moves that were done; refused moves are counted \
         and not timed; moves skipped because the new parent had an entry of that name: {}",
        skips.name_taken
    );
    for (label, (tally, rows, _)) in [("1-1,000", &small), ("1,001-100,000", &large)] {
        println!(
            "folder removal, {} rows beneath: {} removed, {:.1} rows beneath on average, \
             {:.4} us per row beneath",
            label,
            tally.changed,
            *rows as f64 / tally.changed.max(1) as f64,
            tally.seconds * 1e6 / (*rows).max(1) as f64
        );
    }

    println!("\n== changes: the cost of a publish alone, by batch size ==");
    println!(
        "a fresh writer over the base snapshot per batch size, default run merge settings; \
         each batch is new files in random folders, half with names not seen before; 9 \
         publishes per size, 3 for the largest; the median, least and most"
    );
    println!(
        "{:>8} {:>10} {:>15} {:>12} {:>12} {:>12} {:>11}",
        "batch", "publishes", "apply us/change", "median ms", "least ms", "most ms", "runs after"
    );
    let mut counter = 0u64;
    for batch in [1usize, 16, 256, 4_096, 65_536] {
        let repeats = if batch > 4_096 { 3 } else { 9 };
        let mut w = Writer::new(snap, WriterOptions::default());
        let mut times = Vec::new();
        let mut apply = 0.0;
        let mut runs = 0;
        for _ in 0..repeats {
            let t = Instant::now();
            for _ in 0..batch {
                let _ = put_new_file(&mut w, known, &mut rng, counter, &mut scratch, false);
                counter += 1;
            }
            apply += t.elapsed().as_secs_f64();
            let t = Instant::now();
            let published = w.publish();
            times.push(ms_since(t));
            if let Some(s) = published {
                runs = s.stats().runs;
            }
        }
        let times = sorted(&times);
        println!(
            "{:>8} {:>10} {:>15.3} {:>12.4} {:>12.4} {:>12.4} {:>11}",
            batch,
            repeats,
            apply * 1e6 / (batch * repeats) as f64,
            at_fraction(&times, 0.5),
            times[0],
            times[times.len() - 1],
            runs
        );
        flush();
    }
}

// ---------------------------------------------------------------------------------------------
// Part: first

/// The deep window: fifty rows in tree order from the middle of the living rows, no total.
fn deep_window_ms(snap: &Snapshot) -> f64 {
    let mut q = RowQuery::default();
    q.offset = (snap.rows() / 2) as usize;
    q.limit = 50;
    q.want_total = false;
    best_ms_of(3, || {
        black_box(snap.query(&q, &RowOptions::default()).is_ok());
    })
}

fn part_first(known: &Known<'_>) {
    const BATCH: u64 = 65_536;
    const REPORT_EVERY: u64 = 500_000;
    let entries = &known.entries;
    let n = entries.len();
    // Each folder's children in input order, which is the order a walker would list them in.
    // Slot `n` is the root.
    let slot = |parent: u32| match parent {
        NO_PARENT => n,
        p => p as usize,
    };
    let mut start = vec![0u32; n + 2];
    for e in entries {
        start[slot(e.parent) + 1] += 1;
    }
    for i in 0..=n {
        start[i + 1] += start[i];
    }
    let mut next = start.clone();
    let mut kids = vec![0u32; n];
    for (i, e) in entries.iter().enumerate() {
        let s = slot(e.parent);
        kids[next[s] as usize] = i as u32;
        next[s] += 1;
    }
    drop(next);

    let Ok(empty) = Base::build(&[], &BuildOptions::default()) else {
        fail("an empty base could not be built");
    };
    let mut w = Writer::new(&Snapshot::new(Arc::new(empty)), WriterOptions::default());

    println!("\n== first: the whole tree put through a writer over an empty base ==");
    println!(
        "folder by folder, breadth first, each folder's children in the order a walker lists \
         them; a publish every {BATCH} changes, default run merge settings. a line at the \
         first publish after every {REPORT_EVERY} changes and at the end. the deep window is \
         50 rows in tree order from the middle of the living rows, no total, best of 3, and \
         is not part of the elapsed time"
    );
    println!(
        "{:>9} {:>8} {:>9} {:>12} {:>5} {:>9} {:>10} {:>11} {:>14} {:>10}",
        "changes",
        "pieces",
        "order MB",
        "directory MB",
        "runs",
        "run rows",
        "run MB",
        "publish ms",
        "deep window ms",
        "elapsed s"
    );
    let mut queue: VecDeque<(usize, FolderId)> = VecDeque::from([(n, ROOT)]);
    let (mut changes, mut since, mut refused) = (0u64, 0u64, 0u64);
    let mut next_report = REPORT_EVERY;
    let (mut apply, mut publishing) = (0.0f64, 0.0f64);
    let mut publish_times: Vec<f64> = Vec::new();
    let mut last: Option<Arc<Snapshot>> = None;
    // Publish, and print a line when one is due.
    let mut publish =
        |w: &mut Writer, changes: u64, apply: f64, publishing: &mut f64, end: bool| {
            let t = Instant::now();
            let published = w.publish();
            let took = ms_since(t);
            *publishing += took / 1e3;
            publish_times.push(took);
            let Some(s) = published else {
                return;
            };
            if end || changes >= next_report {
                while next_report <= changes {
                    next_report += REPORT_EVERY;
                }
                let st = s.stats();
                println!(
                    "{:>9} {:>8} {:>9.2} {:>12.2} {:>5} {:>9} {:>10.2} {:>11.2} {:>14.3} {:>10.2}",
                    changes,
                    st.pieces,
                    mb(st.order_bytes),
                    mb(st.directory_bytes),
                    st.runs,
                    st.run_rows,
                    mb(st.run_bytes),
                    took,
                    deep_window_ms(&s),
                    apply + *publishing
                );
                flush();
            }
            last = Some(s);
        };
    let mut t = Instant::now();
    while let Some((s, id)) = queue.pop_front() {
        for &kid in &kids[start[s] as usize..start[s + 1] as usize] {
            let e = &entries[kid as usize];
            if e.is_dir {
                match w.put_folder(id, e.name, e.modified) {
                    Ok(f) => queue.push_back((kid as usize, f)),
                    Err(_) => refused += 1,
                }
            } else if w.put_file(id, e.name, e.size, e.modified).is_err() {
                refused += 1;
            }
            changes += 1;
            since += 1;
            if since == BATCH {
                apply += t.elapsed().as_secs_f64();
                publish(&mut w, changes, apply, &mut publishing, false);
                since = 0;
                t = Instant::now();
            }
        }
    }
    apply += t.elapsed().as_secs_f64();
    publish(&mut w, changes, apply, &mut publishing, true);

    let total = apply + publishing;
    println!(
        "total {:.2} s: applying {:.2} s, publishing {:.2} s; {} changes, {} refused; {:.0} \
         changes per second",
        total,
        apply,
        publishing,
        changes,
        refused,
        changes as f64 / total.max(1e-9)
    );
    let times = sorted(&publish_times);
    println!(
        "publishes: {}; median {:.2} ms, 99th percentile {:.2} ms, slowest {:.2} ms",
        times.len(),
        at_fraction(&times, 0.5),
        at_fraction(&times, 0.99),
        at_fraction(&times, 1.0)
    );
    if let Some(s) = last {
        let st = s.stats();
        println!(
            "at the end: {} living rows, {} living folders, {} new folders in the table, {} \
             new names in {:.2} MB, counts {:.2} MB, {} dead run rows",
            st.living_rows,
            st.living_folders,
            st.new_folders,
            st.new_names,
            mb(st.name_bytes),
            mb(st.count_bytes),
            st.dead_run_rows
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Queries

impl QueryList {
    /// The largest files with no name condition. With a delta, every run row has to be filtered
    /// for it.
    fn add_largest_files(&mut self) {
        let mut q = RowQuery::default();
        q.kind = Kind::Files;
        q.order = desc(SortKey::Attr(Attr::Size));
        self.add("(all)", "files", q);
    }

    /// The whole list of `rows_bench`, then the largest files.
    fn whole(scopes: &[Scope], range: (i64, i64)) -> QueryList {
        let mut list = QueryList::default();
        list.add_needles(scopes, range);
        list.add_unfiltered(scopes);
        list.add_extras();
        list.add_largest_files();
        list
    }
}

/// The most recent `RANGE_DAYS` days of the modified times in the data.
fn time_range(known: &Known<'_>) -> (i64, i64) {
    let newest = known.entries.iter().map(|e| e.modified).max().unwrap_or(0);
    (newest - RANGE_DAYS * DAY, newest)
}

/// One column of a table of query times: a snapshot under some options.
struct Column<'s> {
    label: String,
    snap: &'s Snapshot,
    opt: RowOptions,
    /// The column this one is compared with, when it is.
    ratio_to: Option<usize>,
}

/// Time every query in every column and print one line per query: the times in milliseconds,
/// then each compared column's time over its reference. Then a summary of the ratios.
fn time_queries(list: &QueryList, columns: &[Column<'_>]) {
    print!("{:<46} |", "query, ms");
    for c in columns {
        print!(" {:>9}", c.label);
    }
    print!(" | ratio:");
    for c in columns.iter().filter(|c| c.ratio_to.is_some()) {
        print!(" {:>9}", c.label);
    }
    println!();
    // Per column: the reference time and the ratio, for each query.
    let mut ratios: Vec<Vec<(f64, f64)>> = vec![Vec::new(); columns.len()];
    let mut refused = 0usize;
    for (label, q) in &list.queries {
        print!("{label:<46} |");
        let mut times = Vec::with_capacity(columns.len());
        for c in columns {
            let mut ok = true;
            let ms = best_ms_of(QUERY_RUNS, || {
                ok &= black_box(c.snap.query(q, &c.opt)).is_ok();
            });
            refused += usize::from(!ok);
            print!(" {ms:>9.3}");
            times.push(ms);
        }
        print!(" |       ");
        for (i, c) in columns.iter().enumerate() {
            if let Some(j) = c.ratio_to {
                let ratio = times[i] / times[j].max(1e-6);
                print!(" {ratio:>9.2}");
                ratios[i].push((times[j], ratio));
            }
        }
        println!();
        flush();
    }
    println!("queries refused: {refused}");
    println!(
        "ratios to the reference column. 'slow' counts only the queries that take at least \
         0.1 ms in the reference column, where the timer's noise is small"
    );
    println!(
        "{:<12} {:<12} {:>10} {:>10} | {:>8} {:>11} {:>11}",
        "column", "reference", "median", "largest", "slow", "slow median", "slow largest"
    );
    for (i, c) in columns.iter().enumerate() {
        let Some(j) = c.ratio_to else {
            continue;
        };
        let all = sorted(&ratios[i].iter().map(|r| r.1).collect::<Vec<_>>());
        let slow: Vec<f64> = ratios[i]
            .iter()
            .filter(|r| r.0 >= 0.1)
            .map(|r| r.1)
            .collect();
        let slow = sorted(&slow);
        println!(
            "{:<12} {:<12} {:>10.2} {:>10.2} | {:>8} {:>11.2} {:>11.2}",
            c.label,
            columns[j].label,
            at_fraction(&all, 0.5),
            at_fraction(&all, 1.0),
            slow.len(),
            at_fraction(&slow, 0.5),
            at_fraction(&slow, 1.0)
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Part: delta

/// A snapshot with file changes applied, and what applying them cost.
struct Applied {
    snap: Arc<Snapshot>,
    /// New files, size changes and removals asked for.
    kinds: [usize; 3],
    apply_seconds: f64,
    /// The time of each publish, in milliseconds.
    publishes: Vec<f64>,
}

/// Batches of `every` changes that add up to `k`, the last one smaller.
fn even_batches(k: usize, every: usize) -> Vec<usize> {
    let mut batches = vec![every; k / every];
    if !k.is_multiple_of(every) {
        batches.push(k % every);
    }
    batches
}

/// `count` batches that add up to `k`, each smaller than the one before: their sizes are in
/// the proportions `count`, `count - 1`, down to 1. A run that is smaller than the one beneath
/// it is not merged when `run_ratio` is 1, so these batches leave `count` runs.
fn falling_batches(k: usize, count: usize) -> Vec<usize> {
    let unit = k / (count * (count + 1) / 2);
    let mut batches: Vec<usize> = (0..count).map(|i| unit * (count - i)).collect();
    // What the division left over goes to the first, which stays the largest.
    batches[0] += k - batches.iter().sum::<usize>();
    batches
}

/// Apply random file changes to the base snapshot: 60% new files, 30% size changes, 10%
/// removals, with a publish after each batch. The seed is fixed, so a smaller total applies a
/// prefix of what a larger one applies. The apply time includes drawing each change.
/// Random file changes in these batches, a publish after each. With `recent`, new files carry
/// times within the last day, as files written now do, instead of any time in five years.
fn apply_delta(
    base: &Arc<Snapshot>,
    known: &Known<'_>,
    batches: &[usize],
    opt: WriterOptions,
    recent: bool,
) -> Applied {
    let mut rng = Rng(0xDE17_A5EE_DDE1_7A5E);
    let mut w = Writer::new(base, opt);
    let mut out = Applied {
        snap: base.clone(),
        kinds: [0; 3],
        apply_seconds: 0.0,
        publishes: Vec::new(),
    };
    // Files removed so far. They are not drawn again, so each change is the kind it claims.
    let mut removed: HashSet<u32> = HashSet::new();
    let mut scratch = Vec::new();
    let mut done = 0usize;
    for &batch in batches {
        let t = Instant::now();
        for i in done..done + batch {
            let kind = rng.below(10);
            if kind < 6 {
                let _ = put_new_file(&mut w, known, &mut rng, i as u64, &mut scratch, recent);
                out.kinds[0] += 1;
                continue;
            }
            // A file of the base that this delta has not removed. Removals are a tenth of the
            // changes, so the draw gives up only on a tree with almost no files.
            let mut e = known.any_file(&mut rng);
            let mut tries = 0;
            while removed.contains(&e) && tries < 64 {
                e = known.any_file(&mut rng);
                tries += 1;
            }
            let (parent, name) = (known.parent_id(e), known.name(e));
            if kind < 9 {
                let size = rng.next() % (1 << 30);
                let _ = w.put_file(parent, name, size, GEN_NOW);
                out.kinds[1] += 1;
            } else {
                w.remove(parent, name);
                removed.insert(e);
                out.kinds[2] += 1;
            }
        }
        out.apply_seconds += t.elapsed().as_secs_f64();
        let t = Instant::now();
        let published = w.publish();
        out.publishes.push(ms_since(t));
        if let Some(s) = published {
            out.snap = s;
        }
        done += batch;
    }
    out
}

fn print_delta_header() {
    println!(
        "{:<10} {:>8} {:>8} {:>8} | {:>9} {:>5} {:>8} {:>7} {:>9} {:>8} {:>9} {:>8} {:>9} | \
         {:>8} {:>10} {:>9} {:>9}",
        "column",
        "new",
        "resized",
        "removed",
        "publishes",
        "runs",
        "run rows",
        "run MB",
        "dead base",
        "dead run",
        "new names",
        "names MB",
        "counts MB",
        "apply s",
        "publish ms",
        "99th ms",
        "slowest"
    );
}

fn print_delta_line(label: &str, a: &Applied) {
    let st = a.snap.stats();
    let times = sorted(&a.publishes);
    println!(
        "{:<10} {:>8} {:>8} {:>8} | {:>9} {:>5} {:>8} {:>7.2} {:>9} {:>8} {:>9} {:>8.2} {:>9.2} \
         | {:>8.3} {:>10.3} {:>9.3} {:>9.3}",
        label,
        a.kinds[0],
        a.kinds[1],
        a.kinds[2],
        a.publishes.len(),
        st.runs,
        st.run_rows,
        mb(st.run_bytes),
        st.dead_base_rows,
        st.dead_run_rows,
        st.new_names,
        mb(st.name_bytes),
        mb(st.count_bytes),
        a.apply_seconds,
        at_fraction(&times, 0.5),
        at_fraction(&times, 0.99),
        at_fraction(&times, 1.0)
    );
    flush();
}

fn part_delta(base: &Arc<Snapshot>, known: &Known<'_>) {
    const EVERY: usize = 4_096;
    println!("\n== delta: query cost against the size of the delta and the number of runs ==");
    println!(
        "from the base snapshot, k random file changes: 60% new files in random folders (half \
         with names not seen before), 30% size changes, 10% removals; a publish every {EVERY} \
         changes with the default run merge settings. the apply time includes drawing each \
         change. publish ms is the median; the slowest publish is the largest run merge"
    );
    print_delta_header();
    let mut applied: Vec<(String, Applied)> = Vec::new();
    for (label, k) in [
        ("k=0", 0usize),
        ("k=1k", 1_000),
        ("k=30k", 30_000),
        ("k=1M", 1_000_000),
    ] {
        let batches = even_batches(k, EVERY);
        let a = apply_delta(base, known, &batches, WriterOptions::default(), false);
        print_delta_line(label, &a);
        applied.push((label.to_string(), a));
    }
    println!(
        "\nk = 30,000 again, with settings chosen to leave 1, 5 and 12 runs. for 1 run: a \
         publish every {EVERY} changes and a run_floor so high that every run is merged. for \
         more: run_floor 1, run_ratio 1 and that many batches, each smaller than the one \
         before, so that no run is merged into the one beneath it"
    );
    println!(
        "{:<10} {:>6} {:>9} {:>14} {:>12} {:>11} {:>10} {:>5}",
        "column",
        "wanted",
        "publishes",
        "largest batch",
        "least batch",
        "run_floor",
        "run_ratio",
        "runs"
    );
    let mut tuned: Vec<(String, Applied)> = Vec::new();
    for target in [1usize, 5, 12] {
        let mut opt = WriterOptions::default();
        let batches = if target == 1 {
            opt.run_floor = 1 << 30;
            even_batches(30_000, EVERY)
        } else {
            opt.run_floor = 1;
            opt.run_ratio = 1;
            falling_batches(30_000, target)
        };
        let a = apply_delta(base, known, &batches, opt, false);
        let runs = a.snap.stats().runs;
        let label = format!("30k/{runs}r");
        println!(
            "{:<10} {:>6} {:>9} {:>14} {:>12} {:>11} {:>10} {:>5}",
            label,
            target,
            batches.len(),
            batches.iter().max().copied().unwrap_or(0),
            batches.iter().min().copied().unwrap_or(0),
            opt.run_floor,
            opt.run_ratio,
            runs
        );
        flush();
        tuned.push((label, a));
    }
    print_delta_header();
    for (label, a) in &tuned {
        print_delta_line(label, a);
    }

    let scopes = pick_scopes(base.base());
    let list = QueryList::whole(&scopes, time_range(known));
    let columns: Vec<Column<'_>> = applied
        .iter()
        .chain(&tuned)
        .enumerate()
        .map(|(i, (label, a))| Column {
            label: label.clone(),
            snap: &a.snap,
            opt: RowOptions::default(),
            ratio_to: (i > 0).then_some(0),
        })
        .collect();
    println!(
        "\ntimes in ms, all switches on, warm, best of {QUERY_RUNS}, window = first 50 rows. \
         '(all) | files | Size desc' is the 50 largest files: it must filter every run row. \
         'readme | - | Name asc' is name order for a needle with few matches"
    );
    time_queries(&list, &columns);

    // The cost per matching name: what the needle with few matches finds in each column.
    let mut q = RowQuery::default();
    q.text = Some(b"readme");
    q.order = asc(SortKey::Name);
    q.limit = 50;
    let names = base
        .base()
        .names()
        .search(b"readme", 0, &Options::default())
        .map_or(0, |h| h.names);
    println!(
        "\n'readme' in name order with the total, per column; the base has {names} distinct \
         names that match"
    );
    println!(
        "{:<10} {:>13} {:>9} {:>20}",
        "column", "matching rows", "ms", "us per matching row"
    );
    for c in &columns {
        let total = c
            .snap
            .query(&q, &c.opt)
            .ok()
            .and_then(|h| h.total)
            .unwrap_or(0);
        let ms = best_ms_of(QUERY_RUNS, || {
            black_box(c.snap.query(&q, &c.opt).is_ok());
        });
        println!(
            "{:<10} {:>13} {:>9.3} {:>20.4}",
            c.label,
            total,
            ms,
            ms * 1e3 / total.max(1) as f64
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Part: moves

fn part_moves(base: &Arc<Snapshot>, known: &Known<'_>) {
    println!("\n== moves: query cost after many folder moves ==");
    println!(
        "from the base snapshot, random folders moved to random other folders; refused moves \
         are skipped, and so are moves onto an entry of the same name. 1,000 moves and one \
         publish, then 9,000 more on the same writer and one publish, 10,000 in all"
    );
    println!(
        "{:<8} {:>7} {:>8} {:>11} {:>9} {:>11} {:>8} {:>9} {:>12}",
        "moves",
        "refused",
        "us/move",
        "name taken",
        "unchanged",
        "publish ms",
        "pieces",
        "order MB",
        "directory MB"
    );
    let st = base.stats();
    println!(
        "{:<8} {:>7} {:>8} {:>11} {:>9} {:>11} {:>8} {:>9.2} {:>12.2}",
        0,
        "-",
        "-",
        "-",
        "-",
        "-",
        st.pieces,
        mb(st.order_bytes),
        mb(st.directory_bytes)
    );
    let mut rng = Rng(0x30FE_530F_E530_FE53);
    let mut w = Writer::new(base, WriterOptions::default());
    let mut moved = HashMap::new();
    let mut stages: Vec<Arc<Snapshot>> = Vec::new();
    let mut done = 0usize;
    for want in [1_000usize, 9_000] {
        let (tally, skips) = random_moves(&mut w, known, &mut rng, &mut moved, want);
        done += tally.changed;
        let t = Instant::now();
        let published = w.publish();
        let took = ms_since(t);
        let snap = published.unwrap_or_else(|| stages.last().unwrap_or(base).clone());
        let st = snap.stats();
        println!(
            "{:<8} {:>7} {:>8.3} {:>11} {:>9} {:>11.3} {:>8} {:>9.2} {:>12.2}",
            done,
            tally.refused,
            tally.micros_per_call(),
            skips.name_taken,
            tally.unchanged,
            took,
            st.pieces,
            mb(st.order_bytes),
            mb(st.directory_bytes)
        );
        flush();
        stages.push(snap);
    }
    drop(w);

    let scopes = pick_scopes(base.base());
    let list = QueryList::whole(&scopes, time_range(known));
    let steps = RowOptions::default();
    let mut tag = RowOptions::default();
    tag.piece_steps = false;
    let mut columns = Vec::new();
    let snaps = [("0", base), ("1k", &stages[0]), ("10k", &stages[1])];
    for (i, (moves, snap)) in snaps.into_iter().enumerate() {
        for (j, (how, opt)) in [("steps", steps), ("tag", tag)].into_iter().enumerate() {
            columns.push(Column {
                label: format!("{moves} {how}"),
                snap,
                opt,
                // Each column is compared with the unmoved base under the same switch.
                ratio_to: (i > 0).then_some(j),
            });
        }
    }
    println!(
        "\ntimes in ms, warm, best of {QUERY_RUNS}, window = first 50 rows. 'steps' is all \
         switches on; 'tag' is piece_steps off, which tags each row with its place and sorts. \
         the scopes were picked on the unmoved base and may have gained or lost folders"
    );
    time_queries(&list, &columns);
}

// ---------------------------------------------------------------------------------------------
// Part: merge

/// Queries in tree order, where the run rows are merged into the walk: the first 50 rows from
/// either end, under the two scopes, for a common needle alone and with the time range, and a
/// window half way down.
fn tree_order_list(snap: &Snapshot, scopes: &[Scope], range: (i64, i64)) -> QueryList {
    let mut list = QueryList::default();
    for order in [asc(SortKey::Tree), desc(SortKey::Tree)] {
        let mut q = RowQuery::default();
        q.order = order;
        list.add("(all)", "-", q);
        q.text = Some(b"e");
        list.add("e", "-", q);
        q.modified = Some(range);
        list.add("e", "range", q);
    }
    for &(label, folder) in scopes {
        let mut q = RowQuery::default();
        q.scope = Some(folder);
        q.order = asc(SortKey::Tree);
        list.add("(all)", label, q);
    }
    let mut q = RowQuery::default();
    q.offset = (snap.rows() / 2) as usize;
    q.limit = 50;
    list.queries
        .push(("(all) | - | Tree asc | window at half".into(), q));
    list
}

fn part_merge(base: &Arc<Snapshot>, known: &Known<'_>) {
    println!("\n== merge: run rows merged into tree order lazily, against sorted first ==");
    println!(
        "the deltas of the delta part (k random file changes, a publish every 4,096) and the \
         10,000 folder moves of the moves part, rebuilt here with the same seeds"
    );
    let mut snaps: Vec<(String, Arc<Snapshot>)> = vec![("0".into(), base.clone())];
    for (label, k) in [("30k", 30_000usize), ("1M", 1_000_000)] {
        let a = apply_delta(
            base,
            known,
            &even_batches(k, 4_096),
            WriterOptions::default(),
            false,
        );
        snaps.push((label.into(), a.snap));
    }
    let mut rng = Rng(0x30FE_530F_E530_FE53);
    let mut w = Writer::new(base, WriterOptions::default());
    let mut moved = HashMap::new();
    random_moves(&mut w, known, &mut rng, &mut moved, 10_000);
    snaps.push(("mv10k".into(), w.publish().unwrap_or_else(|| base.clone())));
    drop(w);
    println!(
        "{:<8} {:>10} {:>10} {:>5} {:>8}",
        "column", "rows", "run rows", "runs", "pieces"
    );
    for (label, snap) in &snaps {
        let st = snap.stats();
        println!(
            "{:<8} {:>10} {:>10} {:>5} {:>8}",
            label,
            snap.rows(),
            st.run_rows,
            st.runs,
            st.pieces
        );
    }
    let scopes = pick_scopes(base.base());
    let list = tree_order_list(base, &scopes, time_range(known));
    let merge = RowOptions::default();
    let mut sort = RowOptions::default();
    sort.delta_merge = false;
    let mut columns = Vec::new();
    for (label, snap) in &snaps {
        let i = columns.len();
        columns.push(Column {
            label: format!("{label} sort"),
            snap,
            opt: sort,
            ratio_to: None,
        });
        columns.push(Column {
            label: format!("{label} merge"),
            snap,
            opt: merge,
            ratio_to: Some(i),
        });
    }
    println!(
        "\ntimes in ms, warm, best of {QUERY_RUNS}, window = first 50 rows unless the label \
         says otherwise. 'merge' is all switches on; 'sort' is delta_merge off, which builds the \
         place of every matching run row and sorts them before the walk. each ratio is merge \
         over sort on the same snapshot"
    );
    time_queries(&list, &columns);
}

// ---------------------------------------------------------------------------------------------
// Part: keyed

/// The queries of the whole list sorted by size or time, the smallest and the oldest, and the
/// common needle under a range of a year ago.
fn keyed_list(scopes: &[Scope], range: (i64, i64)) -> QueryList {
    let mut list = QueryList::whole(scopes, range);
    list.queries.retain(|(_, q)| {
        matches!(
            q.order.key,
            SortKey::Attr(Attr::Size) | SortKey::Attr(Attr::Modified)
        )
    });
    let mut q = RowQuery::default();
    q.order = asc(SortKey::Attr(Attr::Modified));
    list.add("(all)", "-", q);
    q.kind = Kind::Files;
    q.order = asc(SortKey::Attr(Attr::Size));
    list.add("(all)", "files", q);
    let mut q = RowQuery::default();
    q.text = Some(b"e");
    q.modified = Some((range.0 - 365 * DAY, range.1 - 365 * DAY));
    q.order = desc(SortKey::Attr(Attr::Modified));
    list.add("e", "range-1y", q);
    list
}

fn part_keyed(base: &Arc<Snapshot>, known: &Known<'_>) {
    println!("\n== keyed: run rows kept by key, judged block by block, against row by row ==");
    println!(
        "the deltas of the delta part (k random file changes, a publish every 4,096), and the \
         million again with new files written in the last day ('1Mnow') instead of at any \
         time in five years"
    );
    let mut snaps: Vec<(String, Arc<Snapshot>)> = Vec::new();
    for (label, k, recent) in [
        ("30k", 30_000usize, false),
        ("1M", 1_000_000, false),
        ("1Mnow", 1_000_000, true),
    ] {
        let a = apply_delta(
            base,
            known,
            &even_batches(k, 4_096),
            WriterOptions::default(),
            recent,
        );
        snaps.push((label.into(), a.snap));
    }
    println!(
        "{:<8} {:>10} {:>10} {:>5}",
        "column", "rows", "run rows", "runs"
    );
    for (label, snap) in &snaps {
        let st = snap.stats();
        println!(
            "{:<8} {:>10} {:>10} {:>5}",
            label,
            snap.rows(),
            st.run_rows,
            st.runs
        );
    }
    let scopes = pick_scopes(base.base());
    let list = keyed_list(&scopes, time_range(known));
    let on = RowOptions::default();
    let mut off = RowOptions::default();
    off.run_headers = false;
    let mut columns = Vec::new();
    for (label, snap) in &snaps {
        let i = columns.len();
        columns.push(Column {
            label: format!("{label} rows"),
            snap,
            opt: off,
            ratio_to: None,
        });
        columns.push(Column {
            label: format!("{label} blks"),
            snap,
            opt: on,
            ratio_to: Some(i),
        });
    }
    println!(
        "\ntimes in ms, warm, best of {QUERY_RUNS}, window = first 50 rows. 'blks' is all \
         switches on; 'rows' is run_headers off, which tests every run row in scope on its own. \
         each ratio is blks over rows on the same snapshot"
    );
    time_queries(&list, &columns);
}

// ---------------------------------------------------------------------------------------------
// Part: pin

/// What the main thread does while the readers pin.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Publishing {
    Never,
    EveryMillisecond,
    TightLoop,
}

/// Four readers pin in a loop for a second. Returns the publishes done and each reader's pins
/// and seconds.
fn pin_case(
    snap: &Arc<Snapshot>,
    kind: CellKind,
    publishing: Publishing,
) -> (u64, Vec<(u64, f64)>) {
    const READERS: usize = 4;
    const RUN: Duration = Duration::from_secs(1);
    let (mut publisher, cell) = Cell::new(snap.clone(), 0, READERS, kind);
    let stop = AtomicBool::new(false);
    let ready = Barrier::new(READERS + 1);
    let mut publishes = 0u64;
    let readers = std::thread::scope(|s| {
        let handles: Vec<_> = (0..READERS)
            .map(|_| {
                s.spawn(|| {
                    let reader = Cell::reader(&cell);
                    ready.wait();
                    let Some(reader) = reader else {
                        return (0u64, 0.0);
                    };
                    let mut pins = 0u64;
                    let t = Instant::now();
                    // The flag is read once per 64 pins, so the loop is almost only pins.
                    while !stop.load(Ordering::Relaxed) {
                        for _ in 0..64 {
                            black_box(reader.pin());
                        }
                        pins += 64;
                    }
                    (pins, t.elapsed().as_secs_f64())
                })
            })
            .collect();
        ready.wait();
        let t = Instant::now();
        match publishing {
            Publishing::Never => std::thread::sleep(RUN),
            Publishing::EveryMillisecond => {
                // Spin to each millisecond: a sleep on this system can be much longer.
                let mut next = Duration::from_millis(1);
                while t.elapsed() < RUN {
                    publishes += 1;
                    publisher.publish(snap.clone(), publishes);
                    while t.elapsed() < next {
                        std::hint::spin_loop();
                    }
                    next += Duration::from_millis(1);
                }
            }
            Publishing::TightLoop => {
                while t.elapsed() < RUN {
                    for _ in 0..16 {
                        publishes += 1;
                        publisher.publish(snap.clone(), publishes);
                    }
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or((0, 0.0)))
            .collect::<Vec<_>>()
    });
    (publishes, readers)
}

fn part_pin(snap: &Arc<Snapshot>) {
    println!("\n== pin: the lock-free cell against the mutex cell ==");
    println!(
        "four reader threads pin and let go in a loop for one second while the main thread \
         does not publish, publishes a clone of the same snapshot every millisecond (spinning \
         between), or publishes it in a tight loop. pins per second are per reader; ns per \
         pin is all reader time over all pins"
    );
    println!(
        "{:<10} {:<22} {:>10} {:>14} {:>14} {:>14} {:>10}",
        "cell", "publishing", "publishes", "pins/s mean", "pins/s least", "pins/s most", "ns/pin"
    );
    let kinds = [
        ("lock-free", CellKind::LockFree),
        ("mutex", CellKind::Mutex),
    ];
    let cases = [
        ("never", Publishing::Never),
        ("every millisecond", Publishing::EveryMillisecond),
        ("tight loop", Publishing::TightLoop),
    ];
    for (kind_label, kind) in kinds {
        for (case_label, case) in cases {
            let (publishes, readers) = pin_case(snap, kind, case);
            let rates: Vec<f64> = readers
                .iter()
                .map(|&(pins, secs)| pins as f64 / secs.max(1e-9))
                .collect();
            let rates = sorted(&rates);
            let pins: u64 = readers.iter().map(|r| r.0).sum();
            let seconds: f64 = readers.iter().map(|r| r.1).sum();
            println!(
                "{:<10} {:<22} {:>10} {:>14.0} {:>14.0} {:>14.0} {:>10.1}",
                kind_label,
                case_label,
                publishes,
                rates.iter().sum::<f64>() / rates.len().max(1) as f64,
                at_fraction(&rates, 0.0),
                at_fraction(&rates, 1.0),
                seconds * 1e9 / pins.max(1) as f64
            );
            flush();
        }
    }
}

// ---------------------------------------------------------------------------------------------

/// The first `lines` lines of `data`, or all of it.
fn first_lines(data: &[u8], lines: Option<usize>) -> &[u8] {
    let Some(lines) = lines else {
        return data;
    };
    let end = data
        .iter()
        .enumerate()
        .filter(|(_, &b)| b == b'\n')
        .nth(lines - 1)
        .map_or(data.len(), |(i, _)| i);
    &data[..end]
}

fn main() {
    let args = parse_args();
    // The error is not printed: it could hold the path.
    let Ok(data) = std::fs::read(&args.names_file) else {
        fail("the names file could not be read");
    };
    let data = first_lines(&data, args.lines);
    let t = Instant::now();
    let (entries, stats) = synthesize(data);
    println!(
        "synthesized in {:.2} s: {} entries, {} folders, {} deferred and placed, {} skipped, \
         max depth {}, largest folder {}, root children {} ({} of them added at the end for \
         deferred names)",
        t.elapsed().as_secs_f64(),
        entries.len(),
        stats.folders,
        stats.deferred_placed,
        stats.skipped,
        stats.max_depth,
        stats.largest_folder,
        stats.root_children,
        stats.flush_folders
    );
    let t = Instant::now();
    // A build error holds only a position, never a name. It is still not printed.
    let Ok(base) = Base::build(&entries, &BuildOptions::default()) else {
        fail("the base could not be built");
    };
    println!(
        "built in {:.2} s: {} rows, {} folders, {} segments",
        t.elapsed().as_secs_f64(),
        base.rows(),
        base.folders(),
        base.segments()
    );
    let snap = Arc::new(Snapshot::new(Arc::new(base)));
    let t = Instant::now();
    let known = Known::new(entries, &snap);
    println!(
        "folder IDs found in {:.2} s: {} files, {} folders and the root",
        t.elapsed().as_secs_f64(),
        known.files.len(),
        known.dirs.len()
    );
    flush();

    for part in PARTS {
        if !args.has(part) {
            continue;
        }
        let t = Instant::now();
        match part {
            "scope" => part_scope(&snap, &known),
            "changes" => part_changes(&snap, &known),
            "first" => part_first(&known),
            "delta" => part_delta(&snap, &known),
            "moves" => part_moves(&snap, &known),
            "merge" => part_merge(&snap, &known),
            "keyed" => part_keyed(&snap, &known),
            _ => part_pin(&snap),
        }
        println!("part {part} took {:.1} s", t.elapsed().as_secs_f64());
        flush();
    }
}

testkit::global_allocator!();
