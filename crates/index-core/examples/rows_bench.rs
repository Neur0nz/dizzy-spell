//! Time row queries over a base built from a file of names or from a real directory tree.
//!
//!   cargo run --release -p index-core --example rows_bench -- <names-file> [flags]
//!   cargo run --release -p index-core --example rows_bench -- --walk <directory> [flags]
//!
//! Flags: `--segment-rows N`, `--block-rows N`, `--validate`, `--all-off`, `--no-queries`.
//!
//! With a names file, every non-empty line is one entry's name and a tree is synthesized around
//! the names with a fixed seed. With `--walk`, the tree, sizes and times are the real ones.
//!
//! The input holds real file names. This program prints only counts, bytes, times and the query
//! strings fixed in this source. It never prints a name, a path or an error text that could
//! hold one.

use index_core::{
    validate_base, Base, BaseQuery, BuildOptions, EntryInput, Expand, RowOptions, NO_PARENT, SEP,
};
use std::path::PathBuf;
use std::time::{Instant, UNIX_EPOCH};

#[path = "support/tree.rs"]
mod tree;
use tree::*;

// ---------------------------------------------------------------------------------------------
// Timing

fn best_ms_of(runs: usize, mut f: impl FnMut()) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..runs {
        let t = Instant::now();
        f();
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    best
}

/// Every optimization on, with one change. `RowOptions` cannot be written as a literal outside
/// its crate, so that new switches can be added.
fn all_on_but(change: impl FnOnce(&mut RowOptions)) -> RowOptions {
    let mut opt = RowOptions::default();
    change(&mut opt);
    opt
}

// ---------------------------------------------------------------------------------------------
// Arguments

struct Args {
    names_file: Option<String>,
    walk: Option<String>,
    build: BuildOptions,
    validate: bool,
    all_off: bool,
    no_queries: bool,
}

fn usage() -> ! {
    eprintln!(
        "usage: rows_bench <names-file> | --walk <directory>  \
         [--segment-rows N] [--block-rows N] [--validate] [--all-off] [--no-queries]"
    );
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut args = Args {
        names_file: None,
        walk: None,
        build: BuildOptions::default(),
        validate: false,
        all_off: false,
        no_queries: false,
    };
    let mut it = std::env::args().skip(1);
    let number = |v: Option<String>| -> usize {
        match v.and_then(|s| s.parse().ok()) {
            Some(n) if n > 0 => n,
            _ => usage(),
        }
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--walk" => args.walk = Some(it.next().unwrap_or_else(|| usage())),
            "--segment-rows" => args.build.segment_rows = number(it.next()),
            "--block-rows" => args.build.block_rows = number(it.next()),
            "--validate" => args.validate = true,
            "--all-off" => args.all_off = true,
            "--no-queries" => args.no_queries = true,
            _ if a.starts_with("--") => usage(),
            _ => args.names_file = Some(a),
        }
    }
    if args.names_file.is_some() == args.walk.is_some() {
        usage();
    }
    args
}

// ---------------------------------------------------------------------------------------------
// Mode 2: a real directory tree

/// One entry found by the walk. Its name is `arena[start..end]`.
struct Walked {
    parent: u32,
    start: usize,
    end: usize,
    is_dir: bool,
    size: u64,
    modified: i64,
}

#[derive(Default)]
struct Walk {
    arena: Vec<u8>,
    found: Vec<Walked>,
    unreadable: usize,
    links_skipped: usize,
    names_skipped: usize,
}

/// Whether the entry is a symlink or any other reparse point (a junction, a cloud placeholder).
fn is_link(file_type: &std::fs::FileType, meta: Option<&std::fs::Metadata>) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if meta.is_some_and(|m| m.file_attributes() & REPARSE_POINT != 0) {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = meta;
    file_type.is_symlink()
}

fn seconds(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

/// Walk `root` with one thread and an explicit stack, without following links.
fn walk(root: &str) -> Walk {
    let mut w = Walk::default();
    let mut pending: Vec<(PathBuf, u32)> = vec![(PathBuf::from(root), NO_PARENT)];
    while let Some((dir, parent)) = pending.pop() {
        let Ok(listing) = std::fs::read_dir(&dir) else {
            w.unreadable += 1;
            continue;
        };
        for item in listing.flatten() {
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            let meta = item.metadata().ok();
            if is_link(&file_type, meta.as_ref()) {
                w.links_skipped += 1;
                continue;
            }
            let os_name = item.file_name();
            let name = os_name.to_string_lossy();
            let name = name.as_bytes();
            if name.is_empty() || name.contains(&0) || name.contains(&SEP) {
                w.names_skipped += 1;
                continue;
            }
            let is_dir = file_type.is_dir();
            let index = w.found.len() as u32;
            let start = w.arena.len();
            w.arena.extend_from_slice(name);
            w.found.push(Walked {
                parent,
                start,
                end: w.arena.len(),
                is_dir,
                size: match (&meta, is_dir) {
                    (Some(m), false) => m.len(),
                    _ => 0,
                },
                modified: meta.as_ref().map_or(0, seconds),
            });
            if is_dir {
                pending.push((item.path(), index));
            }
        }
    }
    w
}

fn walked_inputs(w: &Walk) -> Vec<EntryInput<'_>> {
    w.found
        .iter()
        .map(|e| EntryInput {
            parent: e.parent,
            name: &w.arena[e.start..e.end],
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Reports

fn report_build(base: &Base, seconds: f64) {
    println!(
        "built in {:.2} s: {} rows, {} folders, {} segments, {} distinct names, {} distinct extensions",
        seconds,
        base.rows(),
        base.folders(),
        base.segments(),
        base.names().dictionary().names(),
        base.names().extensions().len()
    );
}

fn report_bytes(base: &Base) {
    let b = base.bytes();
    let rows = f64::from(base.rows().max(1));
    println!(
        "\nheap bytes by part\n{:<14} {:>10} {:>12}",
        "part", "MB", "bytes/entry"
    );
    let parts = [
        ("dictionary", b.dictionary),
        ("name_helpers", b.name_helpers),
        ("folders", b.folders),
        ("name_ids", b.name_ids),
        ("flags", b.flags),
        ("size", b.size),
        ("modified", b.modified),
        ("postings", b.postings),
        ("total", b.total()),
    ];
    for (label, bytes) in parts {
        println!(
            "{:<14} {:>10.2} {:>12.2}",
            label,
            bytes as f64 / (1024.0 * 1024.0),
            bytes as f64 / rows
        );
    }
    let distinct = base.names().dictionary().names().max(1) as f64;
    println!(
        "per distinct name: dictionary {:.2} bytes, name_helpers {:.2} bytes",
        b.dictionary as f64 / distinct,
        b.name_helpers as f64 / distinct
    );
    println!("distinct names / entries: {:.2}%", 100.0 * distinct / rows);
}

fn report_validation(base: &Base) {
    let t = Instant::now();
    // The error text may quote a name, so only the outcome is printed.
    let ok = validate_base(base).is_ok();
    println!(
        "\nvalidated in {:.2} s: {}",
        t.elapsed().as_secs_f64(),
        if ok { "passed" } else { "FAILED" }
    );
    if !ok {
        std::process::exit(1);
    }
}

/// What tighter encodings would save, from numbers the public API gives.
fn report_compaction(base: &Base) {
    let b = base.bytes();
    let rows = f64::from(base.rows().max(1));
    let distinct = base.names().dictionary().names().max(2);
    let id_bits = (distinct - 1).ilog2() + 1;
    let ids_now = b.name_ids as f64 / rows;
    let ids_packed = f64::from(id_bits) / 8.0;
    let flags_now = b.flags as f64 / rows;
    let flags_packed = 1.0 / 8.0;
    let total = b.total() as f64 / rows;
    let saved = (ids_now - ids_packed) + (flags_now - flags_packed);
    println!("\nwhat compaction would save (bytes per entry)");
    println!("name IDs at {id_bits} bits instead of 32: {ids_now:.2} -> {ids_packed:.2}");
    println!("flags at 1 bit instead of 8:        {flags_now:.2} -> {flags_packed:.2}");
    println!(
        "total with both:                    {:.2} -> {:.2} ({:.1}% smaller)",
        total,
        total - saved,
        100.0 * saved / total
    );
    println!(
        "folder table: {:.2} bytes per folder, {:.2} per entry",
        b.folders as f64 / f64::from(base.folders().max(1)),
        b.folders as f64 / rows
    );
}

/// The configurations to time: a short label, the options, and how many runs to take the best of.
fn configurations(all_off: bool) -> Vec<(&'static str, RowOptions, usize)> {
    let mut configs = vec![
        ("all on", RowOptions::default(), 7),
        ("exp=Rows", all_on_but(|o| o.expand = Expand::Rows), 7),
        ("exp=Lists", all_on_but(|o| o.expand = Expand::Lists), 7),
        ("-scope_rows", all_on_but(|o| o.scope_rows = false), 7),
        ("-zone_maps", all_on_but(|o| o.zone_maps = false), 7),
        ("-early_exit", all_on_but(|o| o.early_exit = false), 7),
        ("-top_k", all_on_but(|o| o.top_k = false), 7),
        ("-key_bounds", all_on_but(|o| o.key_bounds = false), 7),
        ("-direct", all_on_but(|o| o.direct_names = false), 7),
        ("-blk_decode", all_on_but(|o| o.block_decode = false), 7),
    ];
    if all_off {
        // Slow, so the best of two.
        configs.push(("all off", RowOptions::all_off(), 2));
    }
    configs
}

/// What to say after a query's times: whether all on is above a frame, and whether switching
/// one thing off was more than 1.5 times faster, which means the automatic choice was wrong.
/// `times[0]` is all on and `single` are the single-switch columns.
fn remarks(times: &[f64], single: &[(&'static str, f64)]) -> String {
    let mut out = String::new();
    let on = times[0];
    if on > 16.0 {
        out.push_str("  >16ms");
    }
    let best = single.iter().copied().min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((label, ms)) = best {
        // Below a tenth of a millisecond the difference is timer noise.
        if on > 1.5 * ms && on > 0.1 {
            out.push_str(&format!("  {:.1}x slower than {label}", on / ms));
        }
    }
    out
}

/// Time every query under every configuration. Also counts configurations whose answer differs
/// from the all-on answer, which should never happen.
fn report_queries(base: &Base, scopes: &[Scope], range: (i64, i64), all_off: bool) {
    let configs = configurations(all_off);
    let mut list = QueryList::default();
    list.add_needles(scopes, range);
    list.add_unfiltered(scopes);
    list.add_extras();
    println!(
        "\ntimes in ms, best of seven (all off: best of two), window = first 50 rows; \
         '-' before a switch means all on with that switch off"
    );
    print!("{:<46} {:>9} {:>4} |", "query", "total", "rows");
    for (label, _, _) in &configs {
        print!(" {label:>11}");
    }
    println!();
    let (mut mismatches, mut over_frame, mut wrong_choice) = (0usize, 0usize, 0usize);
    for (label, q) in &list.queries {
        let hits = base.query(q, &RowOptions::default()).expect("valid query");
        let total = hits.total.map_or("-".to_string(), |t| t.to_string());
        print!("{:<46} {:>9} {:>4} |", label, total, hits.rows.len());
        let mut times = Vec::new();
        for (_, opt, runs) in &configs {
            let mut last = None;
            let ms = best_ms_of(*runs, || {
                last = Some(std::hint::black_box(base.query(q, opt)));
            });
            if last != Some(Ok(hits.clone())) {
                mismatches += 1;
            }
            print!(" {ms:>11.3}");
            times.push(ms);
        }
        let single: Vec<(&'static str, f64)> = configs
            .iter()
            .zip(&times)
            .skip(1)
            .filter(|((label, _, _), _)| *label != "all off")
            .map(|((label, _, _), &ms)| (*label, ms))
            .collect();
        let note = remarks(&times, &single);
        over_frame += usize::from(note.contains(">16ms"));
        wrong_choice += usize::from(note.contains("slower than"));
        println!("{note}");
    }
    println!("configurations whose answer differed from all on: {mismatches}");
    println!("queries above 16 ms with all on: {over_frame}");
    println!("queries where all on is over 1.5x slower than one switch changed: {wrong_choice}");
}

/// Build the base from `entries` and print every report.
fn run(entries: &[EntryInput<'_>], args: &Args) {
    let newest = entries.iter().map(|e| e.modified).max().unwrap_or(0);
    let oldest = entries.iter().map(|e| e.modified).min().unwrap_or(0);
    let t = Instant::now();
    // A build error holds only a position, never a name.
    let base = Base::build(entries, &args.build).expect("build");
    report_build(&base, t.elapsed().as_secs_f64());
    report_bytes(&base);
    if args.validate {
        report_validation(&base);
    }
    if args.no_queries {
        return;
    }
    let scopes = pick_scopes(&base);
    println!(
        "range: the most recent {} days of a modified-time span of {} days",
        RANGE_DAYS,
        (newest - oldest) / DAY
    );
    let range = (newest - RANGE_DAYS * DAY, newest);
    report_queries(&base, &scopes, range, args.all_off);
    report_compaction(&base);
}

fn main() {
    let args = parse_args();
    if let Some(dir) = &args.walk {
        let t = Instant::now();
        let w = walk(dir);
        println!(
            "walked in {:.2} s: {} entries, {} folders, {} unreadable folders, {} links skipped, {} names skipped",
            t.elapsed().as_secs_f64(),
            w.found.len(),
            w.found.iter().filter(|e| e.is_dir).count(),
            w.unreadable,
            w.links_skipped,
            w.names_skipped
        );
        run(&walked_inputs(&w), &args);
    } else if let Some(path) = &args.names_file {
        let data = std::fs::read(path).expect("read names file");
        let t = Instant::now();
        let (entries, stats) = synthesize(&data);
        println!(
            "synthesized in {:.2} s: {} entries, {} folders, {} deferred and placed, {} skipped, max depth {}, largest folder {}, root children {} ({} of them added at the end for deferred names)",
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
        run(&entries, &args);
    }
}

testkit::global_allocator!();
