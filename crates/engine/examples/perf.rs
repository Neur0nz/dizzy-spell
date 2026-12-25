//! The wall-clock and memory baseline: every user-visible cost of the engine on one tree.
//!
//! ```text
//! cargo run --release -p engine --example perf -- core <source> <entries>
//! cargo run --release -p engine --example perf -- live <source> <entries> <work dir>
//! cargo run --release -p engine --example perf -- shares <source> <entries> [prefix bytes] [index|map]
//! ```
//!
//! Both build a synthetic tree of `entries` entries from the real tree at `source` (names,
//! shape, sizes and times): copy `k` of the source sits under a folder `copy<k>`, and in copies
//! after the first, half the file names get a suffix (`main.rs` -> `main_c3.rs`) so that the
//! dictionary keeps growing with the tree, as on a real disk, instead of repeating one copy's
//! names. The last copy is cut short to give exactly `entries`.
//!
//! `core` works in memory: build, per-structure bytes, save, open, queries through the engine
//! as the window issues them, a batch of changes with its publish, merge and dictionary
//! rewrite, and resident memory after each phase.
//!
//! `live` writes the tree to disk under the work dir and runs the engine on it as the app
//! does: the first index (walk, build, save, start watching), the watcher's latency from a
//! file system change to a search that sees it, and a restart that opens the saved index.
//!
//! `first` builds in memory and measures the first queries after an idle spell: time to the
//! first rows and the type-tab counts, and the pages each touches (Linux only).
//! `perf first <source> <entries> [queries...]`
//!
//! `idle` measures the first query after the operating system trimmed an idle process, and
//! the summon prefault (Linux with swap, or Windows): `perf idle-save <source> <entries> <dir>`
//! once, then `perf idle <dir> <case> [query]` per case, each in a fresh process; see `fn
//! idle`. `<dir>` may also be the `<work>/store` that `perf save` wrote.
//!
//! `materialize` writes the synthetic tree to disk once, and `first-index` builds the engine's
//! first index of it as the app does with no saved index, printing the time, the peak and the
//! bound the build ran under (`fn first_index`): `perf materialize <source> <entries> <tree>`,
//! then `perf first-index <tree> <store>` per run.
//!
//! `merge` measures a merge as the app does it, in the writer thread with a store and a reader
//! (`fn merge`): `perf merge <source> <entries> <work dir> <wide|near> <none|window|held>`.
//!
//! `<source>` is a folder to walk, or a file written by `perf freeze <folder> <file>`: a walk
//! of a live folder changes as the folder does, so compare commits on one frozen source.
//!
//! Output is one line per measurement, `name<TAB>value<TAB>unit`, so runs can be compared with
//! `scripts/perf_report.py`. Times are wall clock: run on a quiet machine and compare runs
//! from the same machine only. Memory is from `testkit::bench::mem` (Linux and Windows).

use engine::{Engine, Sort, SortBy, Status};
use index_core::{
    spawn_saved, AttrSet, Attrs, Base, BuildOptions, Cell, CellKind, EntryInput, FirstIndex,
    FolderId, Snapshot, Store, StoreOptions, ThreadOptions, Writer, WriterOptions, NO_PARENT, ROOT,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use testkit::bench;

// ---------- profile ----------

/// `PERF_PACKED=1` measures the packed profile (`BuildOptions::packed`): every build and open
/// asks for it.
fn packed() -> bool {
    std::env::var("PERF_PACKED").is_ok_and(|v| v == "1")
}

fn build_opt() -> BuildOptions {
    let mut o = BuildOptions::default();
    o.packed = packed();
    o
}

/// The index that `queries` and `save` use. `PERF_FLAGS=1` keeps the hidden, read-only and
/// system flags too, for a sort by marks: made up, and set on 7 entries in 64.
fn base_of(c: &Corpus) -> Base {
    let mut o = build_opt();
    let inputs = c.inputs();
    if !std::env::var("PERF_FLAGS").is_ok_and(|v| v == "1") {
        return Base::build(&inputs, &o).expect("the corpus builds");
    }
    o.attrs = AttrSet::FLAGS;
    let flags = |i| match mix(i as u64) % 64 {
        r @ 0..8 => r as u8 * 2,
        _ => 0,
    };
    let extra: Vec<Attrs> = (0..inputs.len())
        .map(|i| Attrs {
            flags: flags(i),
            ..Attrs::default()
        })
        .collect();
    Base::build_attrs(&inputs, &extra, &o).expect("the corpus builds")
}

fn store_opt() -> StoreOptions {
    let mut o = StoreOptions::default();
    o.packed = packed();
    o
}

// ---------- output and memory ----------

fn out(name: &str, value: f64, unit: &str) {
    println!("{name}\t{value:.3}\t{unit}");
}

fn ms(name: &str, d: Duration) {
    out(name, d.as_secs_f64() * 1e3, "ms");
}

/// With `DIZZY_PHASES` set, the time of each build step recorded since the last call
/// (`index_core::phases`), as `phase.<step>.<name>`, then cleared.
fn phases(step: &str) {
    for t in index_core::phases::take() {
        let n = format!("phase.{step}.{}", t.name);
        if t.wall.is_zero() {
            out(&n, t.count as f64, "x");
            continue;
        }
        out(&n, t.wall.as_secs_f64() * 1e3, "ms");
        if t.count > 1 {
            out(&format!("{n}.count"), t.count as f64, "x");
        }
        out(&format!("{n}.cpu"), t.cpu.as_secs_f64() * 1e3, "ms");
        mb(&format!("{n}.peak_rise"), t.peak_rise);
        mb(&format!("{n}.peak_rss"), t.peak_rss);
        if t.read + t.written > 0 {
            mb(&format!("{n}.io_read"), t.read);
            mb(&format!("{n}.io_written"), t.written);
            mb(&format!("{n}.to_disk"), t.to_disk);
        }
    }
}

fn mb(name: &str, bytes: u64) {
    out(name, bytes as f64 / 1e6, "MB");
}

fn rss() -> u64 {
    bench::mem().resident
}

/// What the process has asked for, touched or not (`testkit::bench::Mem::commit`): VmData on
/// Linux, Windows' committed private bytes.
fn data() -> u64 {
    bench::mem().commit
}

fn peak() -> u64 {
    bench::mem().peak
}

/// The highest peak seen before any reset, so the run's own peak survives `reset_peak`.
static RUN_PEAK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Reset the peak to the current resident size (Linux 4.0+; Windows cannot).
fn reset_peak() {
    RUN_PEAK.fetch_max(peak(), std::sync::atomic::Ordering::Relaxed);
    if !bench::reset_peak() {
        eprintln!("cannot reset the peak: the peaks printed are for the whole process");
    }
}

/// The peak resident size of the whole run.
fn run_peak() -> u64 {
    RUN_PEAK
        .load(std::sync::atomic::Ordering::Relaxed)
        .max(peak())
}

/// Give freed memory back to the system, so that resident size shows what is still held
/// (`testkit::bench::trim`: glibc, the Windows process heap, mimalloc).
fn trim() {
    bench::trim();
}

// ---------- the corpus ----------

struct Rec {
    parent: u32,
    name_at: u32,
    name_len: u16,
    is_dir: bool,
    size: u64,
    modified: i64,
}

/// A tree in input order (each folder before its contents), names in one buffer.
struct Corpus {
    names: Vec<u8>,
    recs: Vec<Rec>,
}

impl Corpus {
    fn name(&self, r: &Rec) -> &[u8] {
        &self.names[r.name_at as usize..r.name_at as usize + r.name_len as usize]
    }

    fn inputs(&self) -> Vec<EntryInput<'_>> {
        self.recs
            .iter()
            .map(|r| EntryInput {
                parent: r.parent,
                name: self.name(r),
                is_dir: r.is_dir,
                size: r.size,
                modified: r.modified,
            })
            .collect()
    }

    fn push(&mut self, parent: u32, name: &[u8], is_dir: bool, size: u64, modified: i64) {
        self.recs.push(Rec {
            parent,
            name_at: self.names.len() as u32,
            name_len: name.len() as u16,
            is_dir,
            size,
            modified,
        });
        self.names.extend_from_slice(name);
    }
}

fn mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

/// `name` with `_c<copy>` before its extension.
fn variant(name: &[u8], copy: usize) -> Vec<u8> {
    let tag = format!("_c{copy}");
    match name.iter().rposition(|&b| b == b'.') {
        Some(dot) if dot > 0 => {
            let mut v = name[..dot].to_vec();
            v.extend_from_slice(tag.as_bytes());
            v.extend_from_slice(&name[dot..]);
            v
        }
        _ => {
            let mut v = name.to_vec();
            v.extend_from_slice(tag.as_bytes());
            v
        }
    }
}

/// `entries` reordered so that every folder comes before its contents, parents renumbered.
fn topological<'a>(entries: &[EntryInput<'a>]) -> Vec<EntryInput<'a>> {
    let mut kids: Vec<Vec<u32>> = vec![Vec::new(); entries.len()];
    let mut order: Vec<u32> = Vec::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        if e.parent == NO_PARENT {
            order.push(i as u32);
        } else {
            kids[e.parent as usize].push(i as u32);
        }
    }
    let mut at = 0;
    while at < order.len() {
        let i = order[at] as usize;
        order.extend(std::mem::take(&mut kids[i]));
        at += 1;
    }
    let mut new_of = vec![0u32; entries.len()];
    for (n, &i) in order.iter().enumerate() {
        new_of[i as usize] = n as u32;
    }
    order
        .iter()
        .map(|&i| {
            let mut e = entries[i as usize];
            if e.parent != NO_PARENT {
                e.parent = new_of[e.parent as usize];
            }
            e
        })
        .collect()
}

/// What the source walk leaves out: the work dir and the temporary folder, where earlier runs
/// leave trees of their own.
fn skips(work: &Path) -> Vec<PathBuf> {
    vec![work.to_path_buf(), std::env::temp_dir()]
}

/// The source tree, folders before their contents: walked from a folder, or read from a file
/// that `perf freeze` wrote, so that runs months apart start from the same tree.
fn source_tree(source: &Path, skip: &[PathBuf]) -> Corpus {
    let t = Instant::now();
    let mut c = Corpus {
        names: Vec::new(),
        recs: Vec::new(),
    };
    if source.is_file() {
        let bytes = std::fs::read(source).expect("the frozen source can be read");
        let body = bytes
            .strip_prefix(FROZEN)
            .expect("a file written by `perf freeze`");
        let mut at = 0;
        let mut take = |n: usize| {
            let v = body
                .get(at..at + n)
                .expect("the frozen source is cut short: freeze it again");
            at += n;
            v
        };
        let count = u64::from_le_bytes(take(8).try_into().unwrap());
        for _ in 0..count {
            let parent = u32::from_le_bytes(take(4).try_into().unwrap());
            let is_dir = take(1)[0] != 0;
            let size = u64::from_le_bytes(take(8).try_into().unwrap());
            let modified = i64::from_le_bytes(take(8).try_into().unwrap());
            let len = u16::from_le_bytes(take(2).try_into().unwrap()) as usize;
            let name = take(len).to_vec();
            c.push(parent, &name, is_dir, size, modified);
        }
    } else {
        let mut opt = ingest::WalkOptions::default();
        opt.skip = skip.to_vec();
        let walked = ingest::walk(&[source.to_path_buf()], &opt).expect("the source can be walked");
        // The walk lists folders in parallel, so a child may come before its folder. Reorder,
        // folders first, so that any prefix of a copy is a whole tree.
        for e in topological(&walked.inputs()) {
            c.push(e.parent, e.name, e.is_dir, e.size, e.modified);
        }
    }
    eprintln!(
        "source {}: {} entries, read in {:?}",
        source.display(),
        c.recs.len(),
        t.elapsed()
    );
    c
}

/// The first bytes of a frozen source.
const FROZEN: &[u8] = b"dizzy-perf-source 1\n";

/// Write the tree at `source` to `file`, for later runs to start from exactly this tree.
fn freeze(source: &Path, file: &Path) {
    let c = source_tree(source, &[file.to_path_buf(), std::env::temp_dir()]);
    let mut b = FROZEN.to_vec();
    b.extend_from_slice(&(c.recs.len() as u64).to_le_bytes());
    for r in &c.recs {
        b.extend_from_slice(&r.parent.to_le_bytes());
        b.push(r.is_dir as u8);
        b.extend_from_slice(&r.size.to_le_bytes());
        b.extend_from_slice(&r.modified.to_le_bytes());
        b.extend_from_slice(&r.name_len.to_le_bytes());
        b.extend_from_slice(c.name(r));
    }
    // Write beside it and rename, so that an interrupted freeze never leaves a short file
    // that later runs would take for a whole one.
    let part = file.with_extension("part");
    std::fs::write(&part, b).expect("the frozen source can be written");
    std::fs::rename(&part, file).expect("the frozen source can be written");
    out("source.entries", c.recs.len() as f64, "entries");
}

fn corpus(source: &Path, entries: usize, skip: &[PathBuf]) -> Corpus {
    let tree = source_tree(source, skip);
    let src = tree.inputs();
    assert!(!src.is_empty(), "the source is empty");
    // Sibling names of the source, so that a variant never takes a name already there.
    let taken: std::collections::HashSet<(u32, &[u8])> =
        src.iter().map(|e| (e.parent, e.name)).collect();
    let mut c = Corpus {
        names: Vec::new(),
        recs: Vec::with_capacity(entries),
    };
    let mut copy = 0;
    while c.recs.len() < entries {
        let top = c.recs.len() as u32;
        c.push(
            NO_PARENT,
            format!("copy{copy}").as_bytes(),
            true,
            0,
            1_700_000_000,
        );
        for (i, e) in src.iter().enumerate() {
            if c.recs.len() >= entries {
                break;
            }
            let parent = if e.parent == NO_PARENT {
                top
            } else {
                top + 1 + e.parent
            };
            let h = mix((copy as u64) << 32 | i as u64);
            let renamed = copy > 0 && !e.is_dir && h & 1 == 0;
            if renamed {
                let v = variant(e.name, copy);
                if !taken.contains(&(e.parent, v.as_slice())) {
                    c.push(parent, &v, false, e.size, e.modified);
                    continue;
                }
            }
            c.push(parent, e.name, e.is_dir, e.size, e.modified);
        }
        copy += 1;
    }
    let mut distinct: std::collections::HashSet<&[u8]> = Default::default();
    for r in &c.recs {
        distinct.insert(c.name(r));
    }
    out("corpus.entries", c.recs.len() as f64, "entries");
    out(
        "corpus.folders",
        c.recs.iter().filter(|r| r.is_dir).count() as f64,
        "entries",
    );
    out("corpus.distinct_names", distinct.len() as f64, "names");
    mb("corpus.name_bytes", c.names.len() as u64);
    c
}

// ---------- core ----------

/// The queries a person types, as the window issues them. Typing is measured keystroke by
/// keystroke.
const QUERIES: &[&str] = &[
    "",
    "e",
    "re",
    "con",
    "config",
    "main.rs",
    "libstdc",
    "zzqqxj",
    "*.rs",
    "ext:so",
    "file: lib",
    "folder: src",
    "lib so",
    "lib !test",
    "size:>10mb",
    "dm:2025",
    "type:image",
    "type:code main",
    "in:/copy1/usr lib",
];

const TYPING: &str = "confi";

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

/// The window's work for one query: a handle, its first 200 rows, and the type tab counts.
fn query(engine: &Engine, text: &str, sort: Sort, rounds: usize) {
    let mut first = Vec::new();
    let mut counts = Vec::new();
    let mut total = Vec::new();
    let mut matches = 0;
    for _ in 0..rounds {
        let t = Instant::now();
        let h = engine.search(text, sort).expect("a valid query");
        let _rows = h.rows(0, 200);
        first.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        let _ = h.type_counts();
        counts.push(t.elapsed().as_secs_f64() * 1e3);
        let t = Instant::now();
        matches = h.count();
        total.push(t.elapsed().as_secs_f64() * 1e3);
    }
    let by = match (sort.by, sort.descending) {
        (SortBy::Name, false) => String::new(),
        (b, d) => format!(" sort={b:?}{}", if d { " desc" } else { "" }),
    };
    let label = format!("query[{text}]{by}");
    out(&format!("{label}.first_rows"), median(first), "ms");
    out(&format!("{label}.type_counts"), median(counts), "ms");
    out(&format!("{label}.count"), median(total), "ms");
    out(&format!("{label}.matches"), matches as f64, "rows");
    // A scrolled list: a window of 200 rows half way down and at the end (what a list that
    // fetches only the rows in view asks for), and the first 10,000 rows at once (what
    // re-running a query that keeps a selection 10,000 rows down asks for).
    let h = engine.search(text, sort).expect("a valid query");
    let n = h.count() as usize;
    for (name, at) in [("mid", n / 2), ("end", n.saturating_sub(200))] {
        let mut v = Vec::new();
        for _ in 0..rounds {
            let t = Instant::now();
            let _ = h.rows(at, 200);
            v.push(t.elapsed().as_secs_f64() * 1e3);
        }
        out(&format!("{label}.window_{name}"), median(v), "ms");
    }
    let t = Instant::now();
    let _ = h.rows(0, 10_000);
    out(
        &format!("{label}.rows_10k"),
        t.elapsed().as_secs_f64() * 1e3,
        "ms",
    );
    // Every match kept, as the window does once its list is scrolled: the cost once, then a
    // window anywhere (a fast scroll), and the memory it holds.
    let h = engine.search(text, sort).expect("a valid query");
    let _ = h.count();
    reset_peak();
    let before = rss();
    let t = Instant::now();
    let kept = h.keep();
    let took = t.elapsed();
    mb(
        &format!("{label}.keep_peak_over"),
        peak().saturating_sub(before),
    );
    out(&format!("{label}.keep"), took.as_secs_f64() * 1e3, "ms");
    if kept {
        let mut v = Vec::new();
        for i in 0..rounds.max(5) {
            let at = n * (2 * i + 1) / (2 * rounds.max(5));
            let t = Instant::now();
            let _ = h.rows_kept(at, 200);
            v.push(t.elapsed().as_secs_f64() * 1e3);
        }
        out(&format!("{label}.window_kept"), median(v), "ms");
        out(&format!("{label}.kept"), (n * 8) as f64 / 1e6, "MB");
    }
}

/// Up to `n` folder ids, breadth first.
fn folders(s: &Snapshot, n: usize) -> Vec<FolderId> {
    let mut found = vec![ROOT];
    let mut at = 0;
    while at < found.len() && found.len() < n {
        if let Some(kids) = s.children(found[at]) {
            for h in kids {
                if let Some(f) = s.entry(h).and_then(|e| e.folder) {
                    found.push(f);
                }
            }
        }
        at += 1;
    }
    found.truncate(n);
    found
}

/// Type-tab counts alone: for each query, `type_counts` and the count of each tab on its own.
fn tabs(source: &Path, entries: usize, work: &Path, queries: &[String]) {
    let c = corpus(source, entries, &skips(work));
    let base = Arc::new(Base::build(&c.inputs(), &build_opt()).expect("builds"));
    drop(c);
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot(Snapshot::new(base), WriterOptions::default());
    let best = |f: &mut dyn FnMut()| {
        let mut v = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            f();
            v.push(t.elapsed().as_secs_f64() * 1e3);
        }
        median(v)
    };
    for q in queries {
        let h = engine.search(q, Sort::default()).expect("a valid query");
        out(
            &format!("tabs[{q}].type_counts"),
            best(&mut || {
                let _ = h.type_counts();
            }),
            "ms",
        );
        for t in ["", "folder", "code", "doc", "image"] {
            let text = if t.is_empty() {
                q.clone()
            } else {
                format!("type:{t} {q}")
            };
            out(
                &format!("tabs[{q}].count[{t}]"),
                best(&mut || {
                    let _ = engine.search(&text, Sort::default()).unwrap().count();
                }),
                "ms",
            );
        }
    }
    drop(feed);
    engine.shutdown();
}

/// The first query after opening a saved index, as the app meets it: open, install (which
/// starts the engine's warm-up thread), then the query's first 200 rows at once. Three rounds
/// of that, then three in which the warm-up is run to its end first (its time is printed),
/// which shows how much of the first query is waiting on or sharing cores with the warm-up.
fn open_first(source: &Path, entries: usize, work: &Path, queries: &[String]) {
    let c = corpus(source, entries, &skips(work));
    let base = Arc::new(Base::build(&c.inputs(), &build_opt()).expect("builds"));
    drop(c);
    let dir = work.join("store");
    let _ = std::fs::remove_dir_all(&dir);
    drop(Store::create(&dir, b"perf", base.clone(), store_opt()).expect("saves"));
    drop(base);
    trim();
    let qs: Vec<String> = if queries.is_empty() {
        vec!["con".into()]
    } else {
        queries.to_vec()
    };
    for q in &qs {
        for warmed in [false, true] {
            let mode = if warmed { "warmed" } else { "cold" };
            for round in 0..3 {
                let (store, s) = Store::open(&dir, b"perf", store_opt()).expect("opens");
                let snap = (*s).clone();
                drop(s);
                if warmed {
                    let t = Instant::now();
                    snap.warm();
                    ms(&format!("open[{q}].{mode}.warm.{round}"), t.elapsed());
                }
                let engine = Engine::new(vec![PathBuf::from("/")]);
                let feed = engine.install_snapshot(snap, WriterOptions::default());
                let t = Instant::now();
                let h = engine.search(q, Sort::default()).unwrap();
                let searched = t.elapsed();
                let _ = h.rows(0, 200);
                ms(&format!("open[{q}].{mode}.first.{round}"), t.elapsed());
                ms(&format!("open[{q}].{mode}.search.{round}"), searched);
                let t = Instant::now();
                let _ = h.type_counts();
                ms(
                    &format!("open[{q}].{mode}.type_counts.{round}"),
                    t.elapsed(),
                );
                drop(h);
                drop(feed);
                engine.shutdown();
                drop(engine);
                drop(store);
                trim();
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pages of the process referenced since `clear_refs`, in bytes (Linux only): what a step
/// touched, resident or not.
fn referenced() -> u64 {
    let s = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    s.lines()
        .find(|l| l.starts_with("Referenced:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(0, |kb| kb * 1024)
}

fn clear_refs() {
    let _ = std::fs::write("/proc/self/clear_refs", "1");
}

/// The first keystrokes after an idle spell: for each query, the time to its first 200 rows
/// and its type-tab counts, and the memory those touch (pages referenced, from
/// `/proc/self/clear_refs`), on an index whose lazy tables are already warm.
fn first(source: &Path, entries: usize, work: &Path, queries: &[String]) {
    let c = corpus(source, entries, &skips(work));
    let base = Arc::new(Base::build(&c.inputs(), &build_opt()).expect("builds"));
    drop(c);
    trim();
    let snap = Snapshot::new(base);
    snap.warm();
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot(snap, WriterOptions::default());
    // Let the engine's own warm-up finish before touching anything.
    std::thread::sleep(Duration::from_secs(3));
    clear_refs();
    std::thread::sleep(Duration::from_millis(200));
    mb("first.idle_touch", referenced());
    let qs: Vec<String> = if queries.is_empty() {
        ["", "c", "co", "con", "conf", "config"]
            .map(String::from)
            .to_vec()
    } else {
        queries.to_vec()
    };
    for q in &qs {
        // The time on a warm cache, best of 5, then the touch set of one more run.
        let mut v = Vec::new();
        let mut c = Vec::new();
        for _ in 0..5 {
            let t = Instant::now();
            let h = engine.search(q, Sort::default()).expect("a valid query");
            let _ = h.rows(0, 200);
            v.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            let _ = h.type_counts();
            c.push(t.elapsed().as_secs_f64() * 1e3);
        }
        out(&format!("first[{q}].first_rows"), median(v), "ms");
        out(&format!("first[{q}].type_counts"), median(c), "ms");
        clear_refs();
        let h = engine.search(q, Sort::default()).expect("a valid query");
        let _ = h.rows(0, 200);
        mb(&format!("first[{q}].rows_touch"), referenced());
        clear_refs();
        let _ = h.type_counts();
        mb(&format!("first[{q}].counts_touch"), referenced());
    }
    drop(feed);
    engine.shutdown();
}

/// A first index as a crawl makes one: every entry added to a `FirstIndex` folder by folder,
/// breadth-first as the walker lists them, with the stages a walk builds, then the last
/// snapshot. Prints the time and the peak over the corpus held in memory. With `spill <MiB>`,
/// the first index spills to the temporary folder past that many MiB.
fn crawl(source: &Path, entries: usize, work: &Path, rest: &[String]) {
    // The app's allocator settings, so that the peak is the app's: 1395 MB over the corpus at
    // 20M against 1720 MB with glibc's own (`BENCH_MALLOC=default`).
    if bench::malloc_as_app() {
        engine::tune_allocator();
    }
    let spill: Option<usize> = rest
        .iter()
        .position(|a| a == "spill")
        .and_then(|i| rest.get(i + 1))
        .map(|v| v.parse::<usize>().expect("MiB") << 20);
    let c = corpus(source, entries, &skips(work));
    let inputs = c.inputs();
    // Children of each entry (key 0 the root, key i + 1 entry i), for a breadth-first order.
    let n = inputs.len();
    let mut start = vec![0u32; n + 2];
    let key = |e: &EntryInput<'_>| {
        if e.parent == NO_PARENT {
            0
        } else {
            e.parent as usize + 1
        }
    };
    for e in &inputs {
        start[key(e) + 1] += 1;
    }
    for k in 1..start.len() {
        start[k] += start[k - 1];
    }
    let mut next = start.clone();
    let mut kids = vec![0u32; n];
    for (i, e) in inputs.iter().enumerate() {
        let k = key(e);
        kids[next[k] as usize] = i as u32;
        next[k] += 1;
    }
    drop(next);
    let mut id_of = vec![ROOT; n];
    trim();
    let before = rss();
    mb("mem.corpus_rss", before);
    reset_peak();
    // `save <dir>`: end with `FirstIndex::save` into `dir` instead of a last snapshot.
    let save_to: Option<PathBuf> = rest
        .iter()
        .position(|a| a == "save")
        .and_then(|i| rest.get(i + 1))
        .map(PathBuf::from);
    index_core::phases::take();
    let t = Instant::now();
    let mut first = match spill {
        Some(over) => FirstIndex::spilling(std::env::temp_dir(), over),
        None => FirstIndex::new(),
    };
    let mut queue: std::collections::VecDeque<(usize, FolderId)> = [(0usize, ROOT)].into();
    let mut stages = 0;
    let mut last = None;
    while let Some((k, folder)) = queue.pop_front() {
        for &i in &kids[start[k] as usize..start[k + 1] as usize] {
            let e = &inputs[i as usize];
            if e.is_dir {
                let id = first.add_folder(folder, e.name, e.modified).expect("adds");
                id_of[i as usize] = id;
                queue.push_back((i as usize + 1, id));
            } else {
                first
                    .add_file(folder, e.name, e.size, e.modified)
                    .expect("adds");
            }
        }
        if first.stage_due() {
            // The stage before is dropped first, so that its memory is not counted twice.
            drop(last.take());
            last = Some(first.snapshot(&build_opt()).expect("a stage builds"));
            stages += 1;
        }
    }
    let added = t.elapsed();
    phases("crawl_stages");
    let t2 = Instant::now();
    drop(last);
    if let Some(dir) = save_to {
        let _ = std::fs::remove_dir_all(&dir);
        first
            .save(&dir, b"bench", &build_opt(), store_opt(), 256 << 20)
            .expect("the first index saves");
        ms("crawl.save", t2.elapsed());
        phases("crawl_save");
        ms("crawl.total", t.elapsed());
        mb("crawl.peak_over_corpus", peak().saturating_sub(before));
        mb("crawl.spilled_bytes", first.spilled_bytes());
        return;
    }
    let s = first.snapshot(&build_opt()).expect("the last stage builds");
    ms("crawl.last_snapshot", t2.elapsed());
    phases("crawl_last");
    ms("crawl.total", t.elapsed());
    ms("crawl.adds_and_stages", added);
    out("crawl.stages", stages as f64 + 1.0, "stages");
    mb("crawl.peak_over_corpus", peak().saturating_sub(before));
    mb("crawl.spilled_bytes", first.spilled_bytes());
    drop(first);
    trim();
    mb("crawl.rss_over_corpus_after", rss().saturating_sub(before));
    out("crawl.rows", s.rows() as f64, "rows");
}

/// The window's work (see `query`) for each query, once in each order given by a suffix:
/// `query@size`, `query@modified-`, `query@path`, `query@type`, `query@ext`, `query@marks`
/// (which needs `PERF_FLAGS=1`). No suffix sorts by name.
fn queries(source: &Path, entries: usize, work: &Path, queries: &[String]) {
    let c = corpus(source, entries, &skips(work));
    let base = Arc::new(base_of(&c));
    drop(c);
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot(Snapshot::new(base), WriterOptions::default());
    // Let the warm-up thread finish, so it does not share the cores with the queries timed.
    std::thread::sleep(Duration::from_secs(8));
    for q in queries {
        let (text, sort) = match q.rsplit_once('@') {
            None => (q.as_str(), Sort::default()),
            Some((text, by)) => {
                let descending = by.ends_with('-');
                let by = match by.trim_end_matches('-') {
                    "name" => SortBy::Name,
                    "path" => SortBy::Path,
                    "size" => SortBy::Size,
                    "modified" => SortBy::Modified,
                    "type" => SortBy::Type,
                    "ext" => SortBy::Extension,
                    "marks" => SortBy::Marks,
                    other => panic!("unknown sort {other}"),
                };
                (text, Sort { by, descending })
            }
        };
        query(&engine, text, sort, 5);
    }
    drop(feed);
    engine.shutdown();
}

/// `perf similar <source> <entries> <query...>`: the similar section (`Engine::similar`) of
/// each query beside its exact rows: time to the first 200 exact rows alone, time to the
/// similar rows (the name pass, then the rows), and time to the first exact rows while the
/// similar rows are computed on another thread, as the window runs them.
fn similar(source: &Path, entries: usize, work: &Path, queries: &[String]) {
    let c = corpus(source, entries, &skips(work));
    let base = Arc::new(Base::build(&c.inputs(), &build_opt()).expect("builds"));
    drop(c);
    let names = base.names().dictionary().names();
    out("similar.distinct_names", names as f64, "names");
    let alone = Snapshot::new(base.clone());
    let engine = Arc::new(Engine::new(vec![PathBuf::from("/")]));
    let feed = engine.install_snapshot(Snapshot::new(base), WriterOptions::default());
    std::thread::sleep(Duration::from_secs(8));
    const ROUNDS: usize = 5;
    for text in queries {
        let label = format!("similar[{text}]");
        // The pass over the distinct names alone, and how many it finds.
        let q = engine::parse(text, 0).expect("a valid query");
        let words: Vec<&[u8]> = q.terms.iter().map(Vec::as_slice).collect();
        let pat = index_core::fuzzy::Pattern::new(&words, index_core::Fold::Bare);
        let mut pass = Vec::new();
        let mut similar_names = 0;
        for _ in 0..ROUNDS {
            let t = Instant::now();
            similar_names = alone.similar_names(&pat, None, false).len();
            pass.push(t.elapsed().as_secs_f64() * 1e3);
        }
        out(&format!("{label}.names_pass"), median(pass), "ms");
        out(
            &format!("{label}.similar_names"),
            similar_names as f64,
            "names",
        );
        let (mut first, mut sim, mut beside) = (Vec::new(), Vec::new(), Vec::new());
        let mut found = 0;
        let mut exact = 0;
        for _ in 0..ROUNDS {
            let t = Instant::now();
            let h = engine.search(text, Sort::default()).expect("a valid query");
            exact = h.rows(0, 200).len();
            first.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            found = engine.similar(&h, engine::SIMILAR_ROWS).len();
            sim.push(t.elapsed().as_secs_f64() * 1e3);
            // Both at once, as the window asks for them.
            let h = Arc::new(engine.search(text, Sort::default()).expect("a valid query"));
            let (e2, h2) = (engine.clone(), h.clone());
            let t = Instant::now();
            let other = std::thread::spawn(move || e2.similar(&h2, engine::SIMILAR_ROWS).len());
            let _ = h.rows(0, 200);
            beside.push(t.elapsed().as_secs_f64() * 1e3);
            other.join().unwrap();
        }
        out(&format!("{label}.first_rows"), median(first), "ms");
        out(
            &format!("{label}.first_rows_beside_similar"),
            median(beside),
            "ms",
        );
        out(&format!("{label}.similar"), median(sim), "ms");
        out(&format!("{label}.exact_rows_shown"), exact as f64, "rows");
        out(&format!("{label}.similar_rows"), found as f64, "rows");
    }
    drop(feed);
}

/// `perf sizes <source> <entries>`: the cost of folder totals (`Snapshot::folder_size`): the
/// count a writer makes when it starts, the bytes it holds, and a batch of changes through
/// the writer that keeps them, against the same batch counted from scratch.
fn sizes(source: &Path, entries: usize, work: &Path) {
    let c = corpus(source, entries, &skips(work));
    let base = Arc::new(Base::build(&c.inputs(), &build_opt()).expect("builds"));
    drop(c);
    let s = Snapshot::new(base.clone());
    out("sizes.entries", s.rows() as f64, "rows");
    out("sizes.folders", s.folders() as f64, "folders");
    let mut v = Vec::new();
    for _ in 0..5 {
        let mut c = s.clone();
        let t = Instant::now();
        c.count_folder_sizes();
        v.push(t.elapsed().as_secs_f64() * 1e3);
    }
    out("sizes.count", median(v), "ms");
    let mut counted = s.clone();
    counted.count_folder_sizes();
    let b = counted.bytes();
    mb("sizes.bytes", b.sizes as u64);
    out(
        "sizes.bytes_share",
        b.sizes as f64 / b.total() as f64 * 100.0,
        "%",
    );
    out(
        "sizes.root_total",
        counted.folder_size(ROOT).unwrap_or(0) as f64 / 1e9,
        "GB",
    );
    // 10,000 changes spread over the tree, then a publish: what the writer adds per change
    // is a walk up the parents.
    let dirs = folders(&counted, 10_000);
    let mut w = Writer::new(&counted, WriterOptions::default());
    let t = Instant::now();
    for (i, &f) in dirs.iter().cycle().take(10_000).enumerate() {
        w.put_file(f, format!("sizes_{i}.bin").as_bytes(), i as u64 * 1000, 0)
            .expect("a living folder");
    }
    ms("sizes.changes_10k", t.elapsed());
    let t = Instant::now();
    let published = w.publish().expect("changes publish");
    ms("sizes.publish_10k", t.elapsed());
    assert!(published.has_folder_sizes());
    let t = Instant::now();
    let mut again = Snapshot::clone(&published);
    again.forget_folder_sizes();
    again.count_folder_sizes();
    ms("sizes.recount_after_changes", t.elapsed());
    // What sorting folders by their totals would cost the plain way: every folder a query
    // with no words matches, gathered in tree order, given its total and sorted, against the
    // size sort the window runs today (files and folders by their own sizes, first 200).
    let t = Instant::now();
    let mut q = index_core::RowQuery::default();
    q.kind = index_core::Kind::Folders;
    q.limit = usize::MAX;
    q.want_total = false;
    let hits = published
        .query(&q, &index_core::RowOptions::default())
        .expect("a query")
        .rows;
    let gathered = t.elapsed();
    let mut keyed: Vec<(u64, usize)> = hits
        .iter()
        .enumerate()
        .map(|(i, &h)| {
            let f = published.entry(h).and_then(|e| e.folder).expect("a folder");
            (published.folder_size(f).unwrap_or(0), i)
        })
        .collect();
    keyed.sort_unstable_by(|a, b| b.cmp(a));
    ms("sizes.folders_by_total.gather", gathered);
    ms("sizes.folders_by_total.all", t.elapsed());
    let mut q = index_core::RowQuery::default();
    q.limit = 200;
    q.want_total = false;
    q.order = index_core::Order {
        key: index_core::SortKey::Attr(index_core::Attr::Size),
        descending: true,
    };
    let t = Instant::now();
    let _ = published.query(&q, &index_core::RowOptions::default());
    ms("sizes.size_sort_first_200_today", t.elapsed());
}

/// `perf save <source> <entries> <dir>`: build the tree and save it in `<dir>/store` under the
/// identity `bench`, for `store_bench open` to time opening in a process of its own.
fn save(source: &Path, entries: usize, work: &Path) {
    let c = corpus(source, entries, &skips(work));
    let base = base_of(&c);
    drop(c);
    let dir = work.join("store");
    let _ = std::fs::remove_dir_all(&dir);
    let t = Instant::now();
    let (store, _snap) =
        Store::create(&dir, SAVE_IDENTITY, Arc::new(base), store_opt()).expect("saves");
    ms("store.save", t.elapsed());
    drop(store);
    let disk: u64 = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    mb("store.disk", disk);
}

fn core(source: &Path, entries: usize, work: &Path) {
    let c = corpus(source, entries, &skips(work));
    let inputs = c.inputs();
    trim();
    let before = rss();
    mb("mem.corpus_rss", before);
    reset_peak();
    index_core::phases::take();
    let t = Instant::now();
    let base = Base::build(&inputs, &build_opt()).expect("the corpus builds");
    ms("build.time", t.elapsed());
    phases("build");
    mb("build.peak_over_corpus", peak().saturating_sub(before));
    let b = base.bytes();
    mb("bytes.total", b.total() as u64);
    mb("bytes.dictionary", b.dictionary as u64);
    mb("bytes.name_helpers", b.name_helpers as u64);
    mb("bytes.folders", b.folders as u64);
    mb("bytes.tree", b.tree as u64);
    mb("bytes.name_ids", b.name_ids as u64);
    mb("bytes.flags", b.flags as u64);
    mb("bytes.size", b.size as u64);
    mb("bytes.modified", b.modified as u64);
    mb("bytes.postings", b.postings as u64);
    out(
        "bytes.per_entry",
        b.total() as f64 / base.rows() as f64,
        "B",
    );
    drop(inputs);
    drop(c);
    trim();
    mb("mem.base_rss", rss());
    mb("mem.base_data", data());
    let base = Arc::new(base);

    // Save and open.
    let dir = work.join("store");
    let _ = std::fs::remove_dir_all(&dir);
    let t = Instant::now();
    let (store, _snap) = Store::create(&dir, b"perf", base.clone(), store_opt()).expect("saves");
    ms("store.save", t.elapsed());
    drop(store);
    drop(_snap);
    let disk: u64 = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    mb("store.disk", disk);

    // Queries, through the engine as the window issues them.
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot(Snapshot::new(base.clone()), WriterOptions::default());
    for q in QUERIES {
        query(&engine, q, Sort::default(), 5);
    }
    for by in [SortBy::Path, SortBy::Size, SortBy::Modified] {
        for q in ["", "lib"] {
            let sort = Sort {
                by,
                descending: by != SortBy::Path,
            };
            query(&engine, q, sort, 3);
        }
    }
    // Typing: each keystroke is a new query; what the window waits for is the first rows.
    let mut keys = Vec::new();
    for i in 1..=TYPING.len() {
        let t = Instant::now();
        let h = engine.search(&TYPING[..i], Sort::default()).unwrap();
        let _ = h.rows(0, 200);
        keys.push(t.elapsed().as_secs_f64() * 1e3);
    }
    out(
        "typing.worst_key",
        keys.iter().cloned().fold(0.0, f64::max),
        "ms",
    );
    out("typing.total", keys.iter().sum(), "ms");
    drop(feed);
    engine.shutdown();
    drop(engine);

    // Changes: 1% of the tree as puts, renames and removes, published, then merged.
    let snap = Snapshot::new(base.clone());
    let parents = folders(&snap, 20_000);
    let mut w = Writer::new(&snap, WriterOptions::default());
    let n = (entries / 100).max(1_000);
    let t = Instant::now();
    for i in 0..n {
        let p = parents[mix(i as u64) as usize % parents.len()];
        let name = format!("perf_{i}.new");
        match i % 10 {
            0 => drop(w.put_folder(p, format!("perfdir_{i}").as_bytes(), i as i64)),
            1..=7 => drop(w.put_file(p, name.as_bytes(), i as u64, i as i64)),
            8 => {
                let old = format!("perf_{}.new", i - 1);
                let q = parents[mix(i as u64 - 1) as usize % parents.len()];
                let _ = w.rename(q, old.as_bytes(), q, format!("perf_{i}.moved").as_bytes());
            }
            _ => {
                let old = format!("perf_{}.new", i - 3);
                let q = parents[mix(i as u64 - 3) as usize % parents.len()];
                w.remove(q, old.as_bytes());
            }
        }
    }
    ms("changes.apply", t.elapsed());
    out("changes.count", n as f64, "changes");
    let t = Instant::now();
    let published = w.publish();
    ms("changes.publish", t.elapsed());
    if let Some(s) = &published {
        let st = s.stats();
        out("changes.runs", st.runs as f64, "runs");
        mb("changes.run_bytes", st.run_bytes as u64);
    }
    // The same query on the snapshot with changes on top, to price reading through runs.
    let engine = Engine::new(vec![PathBuf::from("/")]);
    if let Some(s) = &published {
        let feed = engine.install_snapshot((**s).clone(), WriterOptions::default());
        query(&engine, "con", Sort::default(), 3);
        query(&engine, "", Sort::default(), 3);
        drop(feed);
    }
    engine.shutdown();
    drop(engine);
    reset_peak();
    let r = rss();
    let t = Instant::now();
    index_core::phases::take();
    let merged = w.merge();
    ms("merge.time", t.elapsed());
    phases("merge");
    mb("merge.peak_over_rss", peak().saturating_sub(r));
    out("merge.did", merged.is_some() as u8 as f64, "bool");
    trim();
    mb("mem.merged_data", data());
    reset_peak();
    let r = rss();
    let t = Instant::now();
    let rewritten = w.rewrite_dictionary();
    ms("rewrite_dictionary.time", t.elapsed());
    phases("rewrite");
    mb("rewrite_dictionary.peak_over_rss", peak().saturating_sub(r));
    trim();
    mb("mem.rewritten_data", data());
    out(
        "rewrite_dictionary.ok",
        rewritten.is_ok() as u8 as f64,
        "bool",
    );
    drop(rewritten);
    drop(merged);
    drop(published);
    drop(w);
    drop(snap);
    drop(base);
    trim();

    // Open what was saved, in a process that holds nothing else.
    let floor = rss();
    reset_peak();
    let t = Instant::now();
    let (store, s) = Store::open(&dir, b"perf", store_opt()).expect("opens");
    ms("store.open", t.elapsed());
    mb("store.open_rss", rss().saturating_sub(floor));
    mb("store.open_peak", peak().saturating_sub(floor));
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot((*s).clone(), WriterOptions::default());
    let t = Instant::now();
    let h = engine.search("con", Sort::default()).unwrap();
    let _ = h.rows(0, 200);
    ms("store.first_query_after_open", t.elapsed());
    drop(h);
    drop(feed);
    engine.shutdown();
    drop(engine);
    drop(s);
    drop(store);
    let t = Instant::now();
    let r = Store::open_read(&dir, b"perf").expect("reads");
    ms("store.open_read", t.elapsed());
    drop(r);
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---------- a merge as the app does it ----------

/// What a merge costs in the writer thread, with a store: 1% of the tree added as one batch of
/// files, over the whole tree (`wide`) or in folders that follow on in it (`near`), and then
/// the merge that makes due. `reader` is who reads meanwhile: `none`, a `window`, which goes on
/// with what it read for a second after each change and then reads again, or one that has
/// `held` the index since before the batch.
fn merge(source: &Path, entries: usize, work: &Path, spread: &str, reader: &str) {
    if bench::malloc_as_app() {
        engine::tune_allocator();
    }
    // An engine with nothing to index: its thread gives freed memory back, as in the app.
    let app = Engine::new(Vec::new());
    let dir = work.join("store");
    let _ = std::fs::remove_dir_all(&dir);
    let c = corpus(source, entries, &skips(work));
    let inputs = c.inputs();
    let base = Arc::new(Base::build(&inputs, &build_opt()).expect("the corpus builds"));
    drop(inputs);
    drop(c);
    let (store, snap) = Store::create(&dir, b"perf", base, store_opt()).expect("saves");
    out("merge.segments", snap.base().segments() as f64, "segments");
    let all = folders(&snap, usize::MAX);
    // Enough of them that a merge is due.
    let n = (entries / 100).max(WriterOptions::default().merge_rows);
    let parents: Vec<FolderId> = match spread {
        "wide" => (0..n)
            .map(|i| all[mix(i as u64) as usize % all.len()])
            .collect(),
        "near" => {
            // Depth first, from a folder part-way into the tree.
            let mut stack = vec![all[all.len() / 1000 + 1]];
            let mut near = Vec::new();
            while let Some(f) = stack.pop().filter(|_| near.len() < n) {
                near.push(f);
                let kids = snap.children(f).into_iter().flatten();
                stack.extend(kids.filter_map(|h| snap.entry(h)?.folder));
            }
            (0..n).map(|i| near[i % near.len()]).collect()
        }
        _ => panic!("changes are wide or near"),
    };
    drop(all);
    let mut opt = WriterOptions::default();
    if let Some(n) = std::env::var("PERF_MERGE_SEGMENTS")
        .ok()
        .and_then(|n| n.parse().ok())
    {
        opt.merge_segments = n;
    }
    let w = Writer::new(&snap, opt);
    let (publisher, cell) = Cell::new(snap.clone(), snap.version(), 4, CellKind::LockFree);
    drop(snap);
    let (feed, handle) = spawn_saved(w, publisher, store, ThreadOptions::default());

    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let read = Cell::reader(&cell).expect("a slot");
    let (ended, seen, kind) = (done.clone(), cell.clone(), reader.to_string());
    let reading = std::thread::spawn(move || {
        let ended = || ended.load(std::sync::atomic::Ordering::Relaxed);
        while kind != "none" && !ended() {
            let s = read.pin();
            while !ended() && (kind == "held" || seen.version() == s.version()) {
                std::thread::sleep(Duration::from_millis(5));
            }
            for _ in 0..200 {
                if !ended() {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    });
    trim();
    // The batch is the first version published; what comes after it is the merge.
    type Published = Vec<(Instant, u64, f64)>;
    let published: Arc<std::sync::Mutex<Published>> = Arc::default();
    let log = published.clone();
    cell.on_publish(Arc::new(move || {
        let mut log = log.lock().unwrap();
        if log.is_empty() {
            trim();
            reset_peak();
            index_core::phases::take();
        }
        log.push((Instant::now(), rss(), bench::cpu_secs()));
    }));
    let wrote = written();
    feed.send(Box::new(move |w: &mut Writer| {
        for (i, &p) in parents.iter().enumerate() {
            let _ = w.put_file(p, format!("perf_{i}.new").as_bytes(), i as u64, i as i64);
        }
    }))
    .expect("the writer runs");
    // Over once nothing was published for longer than a part of a merge waits.
    let quiet = Duration::from_secs(4);
    while published
        .lock()
        .unwrap()
        .last()
        .is_none_or(|p| p.0.elapsed() < quiet)
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (most, wrote) = (peak(), written() - wrote);
    let st = Cell::reader(&cell).expect("a slot").pin().stats();
    assert_eq!(st.run_rows, 0, "merged");
    let log = published.lock().unwrap();
    let (first, last) = (log[0], log[log.len() - 1]);
    out("merge.parts", (log.len() - 1) as f64, "versions");
    ms("merge.time", last.0 - first.0);
    out("merge.cpu", (last.2 - first.2) * 1e3, "ms");
    mb("merge.rss_before", first.1);
    mb("merge.peak_over_rss", most.saturating_sub(first.1));
    mb("merge.wrote", wrote);
    phases("merge");
    drop(log);
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    reading.join().unwrap();
    drop(feed);
    drop(handle.join().unwrap());
    app.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The bytes this process had written to a drive (Linux; 0 elsewhere).
fn written() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    let line = io.lines().find_map(|l| l.strip_prefix("write_bytes: "));
    line.and_then(|n| n.parse().ok()).unwrap_or(0)
}

// ---------- memory accounting ----------

/// One phase of `perf memory`: what the index accounts for against what the process holds
/// beyond `floor`, the process before this index existed. `ratio` is accounted over private:
/// the bar is 0.9 to 1.1. `committed_ratio` adds the
/// capacity no value fills (`spare`) and compares with what the allocator handed out, the
/// nearest Linux has to Windows' private bytes (commit).
fn account(phase: &str, (accounted, spare): (u64, u64), floor: &engine::ProcessMemory) {
    let worst = |r: f64| {
        let off = ((r - 1.0).abs() * 1e6) as u64;
        WORST.fetch_max(off, std::sync::atomic::Ordering::Relaxed);
    };
    // The allocator as the phase left it, then what a trim gave back: the freed memory it
    // kept (docs/perf/memory.md). The ratios below are taken after the trim.
    for l in bench::memory_lines(&format!("memory.{phase}.untrimmed")) {
        println!("{l}");
    }
    let untrimmed = rss();
    trim();
    mb(
        &format!("memory.{phase}.trim_returned"),
        untrimmed.saturating_sub(rss()),
    );
    let now = engine::process_memory().expect("process memory is readable here");
    let private = now.private.saturating_sub(floor.private);
    // Windows' private bytes are commit, which holds the spare capacity too.
    let accounted = if cfg!(windows) {
        accounted + spare
    } else {
        accounted
    };
    mb(&format!("memory.{phase}.accounted"), accounted);
    mb(&format!("memory.{phase}.private"), private);
    mb(&format!("memory.{phase}.spare"), spare);
    if let (Some(a), Some(f)) = (now.allocated, floor.allocated) {
        let allocated = a.saturating_sub(f);
        mb(&format!("memory.{phase}.allocated"), allocated);
        let ratio = (accounted + spare) as f64 / allocated.max(1) as f64;
        worst(ratio);
        out(&format!("memory.{phase}.committed_ratio"), ratio, "x");
    }
    let ratio = accounted as f64 / private.max(1) as f64;
    worst(ratio);
    out(&format!("memory.{phase}.ratio"), ratio, "x");
}

/// The farthest any ratio of `perf memory` was from 1, in millionths.
static WORST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A snapshot's accounted and spare bytes.
fn snap_bytes(s: &Snapshot) -> (u64, u64) {
    let b = s.bytes();
    (b.total() as u64, b.base.spare as u64)
}

/// How well the index's own count of its memory matches what the process holds, at each
/// stage of an index's life: built, saved and opened as the app does, queried, changed,
/// merged. Runs with the app's allocator tuning, so the numbers are the app's
/// (`BENCH_MALLOC=default`: glibc's own, and no idle trim).
fn memory(source: &Path, entries: usize, work: &Path) {
    if bench::malloc_as_app() {
        engine::tune_allocator();
    }
    trim();
    let start = engine::process_memory().expect("process memory is readable here");
    let c = corpus(source, entries, &skips(work));
    let inputs = c.inputs();
    let base = Base::build(&inputs, &build_opt()).expect("the corpus builds");
    drop(inputs);
    drop(c);
    let base = Arc::new(base);
    account("built", snap_bytes(&Snapshot::new(base.clone())), &start);
    let dir = work.join("store");
    let _ = std::fs::remove_dir_all(&dir);
    let (store, snap) = Store::create(&dir, b"perf", base.clone(), store_opt()).expect("saves");
    drop((store, snap, base));
    trim();

    // As the app starts: open what is saved into an engine, in a process that holds no other
    // index.
    let floor = engine::process_memory().expect("process memory is readable here");
    mb("memory.floor_private", floor.private);
    let (store, s) = Store::open(&dir, b"perf", store_opt()).expect("opens");
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot((*s).clone(), WriterOptions::default());
    let acc = |e: &Engine| e.index_memory().map_or((0, 0), |m| (m.total(), m.spare));
    account("opened", acc(&engine), &floor);
    // Queries build what is built on first use (the three-byte count table) and leave
    // their scratch behind, if any.
    for q in QUERIES {
        let h = engine.search(q, Sort::default()).unwrap();
        let _ = (h.count(), h.rows(0, 200));
    }
    s.warm();
    account("queried", acc(&engine), &floor);
    drop(feed);
    engine.shutdown();
    drop(engine);
    // The store keeps the base it saved until it saves the next one; in the app the writer
    // hands it every merge. This writer does not, so let it go.
    drop(store);

    // Changes on top, published, then merged: what the writer thread holds in the app.
    let parents = folders(&s, 20_000);
    let mut w = Writer::new(&s, WriterOptions::default());
    let n = (entries / 100).max(1_000);
    for i in 0..n {
        let p = parents[mix(i as u64) as usize % parents.len()];
        match i % 10 {
            0 => drop(w.put_folder(p, format!("memdir_{i}").as_bytes(), i as i64)),
            9 => drop(w.remove(p, format!("mem_{}.new", i - 1).as_bytes())),
            _ => drop(w.put_file(p, format!("mem_{i}.new").as_bytes(), i as u64, i as i64)),
        }
    }
    let published = w.publish().expect("changes publish");
    drop(s);
    let st = published.bytes();
    mb("memory.changed.changes", st.changes() as u64);
    account("changed", (st.total() as u64, st.base.spare as u64), &floor);
    let merged = w.merge();
    drop(published);
    if let Some(m) = merged {
        account("merged", snap_bytes(&m), &floor);
    }
    drop(w);
}

// ---------- live ----------

/// Write the corpus to disk under `root`: folders and empty files. Folders are made a depth at
/// a time and files after them, each on as many threads as the machine has (twice its cores:
/// creating a file waits on the file system more than on a core), so that a tree of 15M
/// entries is made in minutes, not hours, where each create is slow (NTFS with an antivirus).
fn materialize(c: &Corpus, root: &Path) {
    let mut paths: Vec<PathBuf> = Vec::with_capacity(c.recs.len());
    let mut depth: Vec<u32> = Vec::with_capacity(c.recs.len());
    for r in &c.recs {
        let (parent, d) = if r.parent == NO_PARENT {
            (root, 0)
        } else {
            (
                paths[r.parent as usize].as_path(),
                depth[r.parent as usize] + 1,
            )
        };
        let p = parent.join(one_component(c.name(r), paths.len()));
        paths.push(p);
        depth.push(d);
    }
    // Nothing is made until every path is known to be under `root`: a name that is a
    // drive or a root (a source frozen from `C:\` keeps its top folder as `C:`) would make
    // `join` leave `root` and write over real files.
    for p in &paths {
        assert!(
            p.starts_with(root) && p != root,
            "materialize: {} is not under {}",
            p.display(),
            root.display()
        );
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get() * 2);
    let run = |items: &[usize], dir: bool| {
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    let k = next.fetch_add(256, std::sync::atomic::Ordering::Relaxed);
                    if k >= items.len() {
                        break;
                    }
                    for &i in &items[k..(k + 256).min(items.len())] {
                        // Never opens what is there already: an existing file is
                        // left as it is, not emptied.
                        if dir {
                            let _ = std::fs::create_dir(&paths[i]);
                        } else {
                            let _ = std::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&paths[i]);
                        }
                    }
                });
            }
        });
    };
    let deepest = depth.iter().copied().max().unwrap_or(0);
    for d in 0..=deepest {
        let dirs: Vec<usize> = (0..c.recs.len())
            .filter(|&i| c.recs[i].is_dir && depth[i] == d)
            .collect();
        run(&dirs, true);
    }
    let files: Vec<usize> = (0..c.recs.len()).filter(|&i| !c.recs[i].is_dir).collect();
    run(&files, false);
}

/// `name` as one plain path component: separators, and on Windows a drive's or a stream's
/// colon and the other characters a name can't hold, become `_`; a name that is still not one
/// plain component (empty, `.`, `..`) becomes `_<index>`.
fn one_component(name: &[u8], index: usize) -> std::ffi::OsString {
    let s = std::str::from_utf8(name).unwrap_or("_not_utf8");
    let bad: &[char] = if cfg!(windows) {
        &['/', '\\', ':', '<', '>', '"', '|', '?', '*', '\0']
    } else {
        &['/', '\0']
    };
    let s = s.replace(bad, "_");
    let mut parts = Path::new(&s).components();
    match (parts.next(), parts.next()) {
        (Some(std::path::Component::Normal(_)), None) => s.into(),
        _ => format!("_{index}").into(),
    }
}

fn wait_status(engine: &Engine, until: impl Fn(&Status) -> bool, limit: Duration) -> bool {
    let start = Instant::now();
    let mut seen = engine.generation();
    while start.elapsed() < limit {
        if until(&engine.status()) {
            return true;
        }
        seen = engine.wait_change(seen, Duration::from_millis(50));
    }
    false
}

/// `perf materialize <source> <entries> <tree>`: write the synthetic tree as empty files and
/// folders under `<tree>`, once, for `perf first-index` runs to walk.
fn materialize_only(source: &Path, entries: usize, tree: &Path) {
    let _ = std::fs::remove_dir_all(tree);
    std::fs::create_dir_all(tree).unwrap();
    let c = corpus(source, entries, &[]);
    let t = Instant::now();
    materialize(&c, tree);
    ms("materialize", t.elapsed());
}

/// `perf first-index <tree> <store>`: the engine's first index of `<tree>` as the app builds
/// it with no saved index (walk, stages, save, start watching), under the memory settings
/// saved beside `<store>` (Auto when there are none), with the app's allocator settings.
/// Prints the wall time to Ready, the peak resident size, the bound the build ran under
/// (`Engine::last_build_limit`: `limit` 0 for none) and whether it was saved as it was built
/// (`first.saved_as_built`). `ROOM_MB=<n>` takes the room the process has as `n` MiB
/// (`Engine::pretend_room`) instead of what the system says. The store is removed first.
fn first_index(tree: &Path, store: &Path) {
    engine::tune_allocator();
    let _ = std::fs::remove_dir_all(store);
    let t = Instant::now();
    let engine = Engine::saved(vec![tree.to_path_buf()], store.to_path_buf());
    if let Some(mb) = std::env::var("ROOM_MB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        engine.pretend_room(Some(mb << 20));
    }
    let e = engine.clone();
    std::thread::spawn(move || e.index_now());
    let ready = wait_status(
        &engine,
        |s| matches!(s, Status::Ready { .. } | Status::Failed(_)),
        Duration::from_secs(3600),
    );
    out("first.secs", t.elapsed().as_secs_f64(), "s");
    out(
        "first.ok",
        (ready && matches!(engine.status(), Status::Ready { .. })) as u8 as f64,
        "bool",
    );
    out(
        "first.entries",
        match engine.status() {
            Status::Ready { entries, .. } => entries as f64,
            _ => 0.0,
        },
        "entries",
    );
    let b = engine.last_build_limit();
    mb("first.limit", b.map_or(0, |b| b.limit));
    out("first.per_entry", b.map_or(0, |b| b.per_entry) as f64, "B");
    mb("first.grant", b.map_or(0, |b| b.grant));
    out("first.saved_as_built", engine.first_saves() as f64, "count");
    mb("first.peak", peak());
    engine.shutdown();
}

fn live(source: &Path, entries: usize, work: &Path) {
    let tree = work.join("tree");
    let store = work.join("store");
    // Only what this run makes: the work dir may hold other things.
    let _ = std::fs::remove_dir_all(&tree);
    let _ = std::fs::remove_dir_all(&store);
    std::fs::create_dir_all(&tree).unwrap();
    {
        let c = corpus(source, entries, &skips(work));
        let t = Instant::now();
        materialize(&c, &tree);
        ms("live.materialize", t.elapsed());
    }
    trim();
    // Drop the page cache's view of nothing: the walk below runs warm, which is the common
    // case for an index kept up to date; a cold walk needs a reboot to measure honestly.
    let roots = vec![tree.clone()];
    let floor = rss();
    reset_peak();
    let t = Instant::now();
    let engine = Engine::open_saved(roots.clone(), store.clone());
    let ready = wait_status(
        &engine,
        |s| matches!(s, Status::Ready { .. } | Status::Failed(_)),
        Duration::from_secs(1800),
    );
    ms("live.first_index", t.elapsed());
    out("live.first_index_ok", ready as u8 as f64, "bool");
    mb("live.first_index_peak", peak().saturating_sub(floor));
    trim();
    mb("live.steady_rss", rss().saturating_sub(floor));

    // Watcher latency: a change on disk until a search sees it.
    let target = tree.join("copy0");
    let mut lat = Vec::new();
    for i in 0..30 {
        let name = format!("perfwatch_{i}_{}.txt", std::process::id());
        let t = Instant::now();
        std::fs::File::create(target.join(&name)).unwrap();
        let mut seen = engine.generation();
        loop {
            let h = engine.search(&name, Sort::default()).unwrap();
            if h.count() > 0 {
                break;
            }
            if t.elapsed() > Duration::from_secs(10) {
                break;
            }
            seen = engine.wait_change(seen, Duration::from_millis(5));
        }
        lat.push(t.elapsed().as_secs_f64() * 1e3);
        std::thread::sleep(Duration::from_millis(50));
    }
    out("watch.latency_median", median(lat.clone()), "ms");
    out(
        "watch.latency_max",
        lat.iter().cloned().fold(0.0, f64::max),
        "ms",
    );
    // A burst: a folder of 10 000 files appears.
    let burst = target.join("perfburst");
    let t = Instant::now();
    std::fs::create_dir(&burst).unwrap();
    for i in 0..10_000 {
        std::fs::File::create(burst.join(format!("perfburst_{i}.dat"))).unwrap();
    }
    let made = t.elapsed();
    let mut seen = engine.generation();
    let mut visible;
    loop {
        let h = engine
            .search("perfburst_ ext:dat", Sort::default())
            .unwrap();
        visible = h.count();
        if visible >= 10_000 || t.elapsed() > Duration::from_secs(60) {
            break;
        }
        seen = engine.wait_change(seen, Duration::from_millis(20));
    }
    ms("watch.burst_10k_visible", t.elapsed());
    out("watch.burst_10k_seen", visible as f64, "entries");
    if let Some(st) = engine.watch_stats() {
        use std::sync::atomic::Ordering::Relaxed;
        out("watch.events", st.events.load(Relaxed) as f64, "events");
        out("watch.relists", st.relists.load(Relaxed) as f64, "folders");
        out(
            "watch.tree_walks",
            st.tree_walks.load(Relaxed) as f64,
            "folders",
        );
        out("watch.rescans", st.rescans.load(Relaxed) as f64, "rescans");
        out("watch.watches", st.watches.load(Relaxed) as f64, "folders");
        out(
            "watch.unwatched",
            st.unwatched.load(Relaxed) as f64,
            "folders",
        );
        out("watch.polls", st.polls.load(Relaxed) as f64, "folders");
        out(
            "watch.poll_rounds",
            st.rounds.load(Relaxed) as f64,
            "rounds",
        );
        out("watch.poll_round", st.round_ms.load(Relaxed) as f64, "ms");
    }
    ms("watch.burst_10k_create", made);
    engine.shutdown();
    drop(engine);
    trim();

    // A restart: open the saved index, searchable at once, then catch up with the disk.
    let floor = rss();
    reset_peak();
    let t = Instant::now();
    let engine = Engine::open_saved(roots, store);
    let searchable = wait_status(
        &engine,
        |s| {
            matches!(
                s,
                Status::CatchingUp { .. } | Status::Ready { .. } | Status::Failed(_)
            )
        },
        Duration::from_secs(600),
    );
    ms("restart.searchable", t.elapsed());
    out("restart.searchable_ok", searchable as u8 as f64, "bool");
    let h = engine.search("con", Sort::default()).unwrap();
    let _ = h.rows(0, 200);
    ms("restart.first_rows", t.elapsed());
    drop(h);
    wait_status(
        &engine,
        |s| matches!(s, Status::Ready { .. } | Status::Failed(_)),
        Duration::from_secs(1800),
    );
    ms("restart.caught_up", t.elapsed());
    mb("restart.peak", peak().saturating_sub(floor));
    engine.shutdown();
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[repr(C)]
struct MallInfo2 {
    arena: usize,
    ordblks: usize,
    smblks: usize,
    hblks: usize,
    hblkhd: usize,
    usmblks: usize,
    fsmblks: usize,
    uordblks: usize,
    fordblks: usize,
    keepcost: usize,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    fn mallinfo2() -> MallInfo2;
}

/// Bytes malloc has handed out and not had back; 0 where glibc's `mallinfo2` is missing.
fn in_use() -> u64 {
    // SAFETY: mallinfo2 takes no arguments and returns a struct by value.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        let m = mallinfo2();
        return (m.uordblks + m.hblkhd) as u64;
    }
    #[allow(unreachable_code)]
    0
}

/// A path of these bytes: as they are on Unix; elsewhere read as UTF-8, any other byte
/// replaced (the names of a walk are UTF-8 on Windows but for unpaired surrogates, so the
/// paths keep their lengths but for those).
#[cfg(unix)]
fn path_of_bytes(bytes: Vec<u8>) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

#[cfg(not(unix))]
fn path_of_bytes(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())
}

/// What keeping "listed at" times costs when every folder is on a share (`walk::Seen`):
/// `index`, a time per folder ID in the index (`Writer::set_listed`), as kept now; `map`, the
/// path-keyed map the watcher held before 2026-12-05 (`BTreeMap<PathBuf, (i64, bool)>`, keys
/// under a share prefix of `prefix` bytes), rebuilt here to compare on the same machine. For
/// `index`, also the writer's time to answer a rescan's questions about every folder, 64 at a
/// time as a walker batch asks. Prints counts, bytes and times only.
fn shares(source: &Path, entries: usize, prefix: usize, how: &str) {
    let c = corpus(source, entries, &[std::env::temp_dir()]);
    let dirs: Vec<usize> = (0..c.recs.len()).filter(|&i| c.recs[i].is_dir).collect();
    out("shares.folders", dirs.len() as f64, "folders");
    // Each folder's names from the root, under the share prefix.
    let comps = |i: usize| -> Vec<Vec<u8>> {
        let mut parts = Vec::new();
        let mut at = i as u32;
        loop {
            let r = &c.recs[at as usize];
            parts.push(c.name(r).to_vec());
            if r.parent == NO_PARENT {
                break;
            }
            at = r.parent;
        }
        parts.push(vec![b'p'; prefix]);
        parts.reverse();
        parts
    };
    match how {
        "map" => {
            let path = |i: usize| {
                let mut s = Vec::new();
                for p in comps(i) {
                    s.push(b'/');
                    s.extend_from_slice(&p);
                }
                path_of_bytes(s)
            };
            trim();
            let (r0, m0) = (rss(), in_use());
            let t = Instant::now();
            let mut map: std::collections::BTreeMap<PathBuf, (i64, bool)> = Default::default();
            for &i in &dirs {
                // As the watcher did: `dir.to_path_buf()`, an exact-size copy.
                let p = path(i);
                map.insert(p.as_path().to_path_buf(), (c.recs[i].modified, true));
            }
            ms("shares.insert_time", t.elapsed());
            trim();
            let (r1, m1) = (rss(), in_use());
            mb("shares.malloc_in_use", m1.saturating_sub(m0));
            mb("shares.rss_growth", r1.saturating_sub(r0));
            out(
                "shares.bytes_per_folder",
                m1.saturating_sub(m0) as f64 / dirs.len() as f64,
                "B",
            );
            drop(map);
        }
        "index" => {
            // The corpus under one folder named as the prefix: the share's mount point.
            let mut inputs = vec![EntryInput {
                parent: NO_PARENT,
                name: &[b'p'; 64][..prefix.clamp(1, 64)],
                is_dir: true,
                size: 0,
                modified: 1,
            }];
            inputs.extend(c.inputs().into_iter().map(|mut e| {
                e.parent = if e.parent == NO_PARENT {
                    0
                } else {
                    e.parent + 1
                };
                e
            }));
            let base = Base::build(&inputs, &build_opt()).expect("the corpus builds");
            drop(inputs);
            let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
            // Built afresh, the folders' IDs are 0 to the count: each one's time.
            let ids = 1 + dirs.len() as u32;
            trim();
            let (r0, m0) = (rss(), in_use());
            let t = Instant::now();
            for id in 1..ids {
                w.set_listed(id, Some(1_700_000_000 + i64::from(id)));
            }
            ms("shares.insert_time", t.elapsed());
            trim();
            let (r1, m1) = (rss(), in_use());
            mb("shares.malloc_in_use", m1.saturating_sub(m0));
            mb("shares.rss_growth", r1.saturating_sub(r0));
            out(
                "shares.bytes_per_folder",
                m1.saturating_sub(m0) as f64 / dirs.len() as f64,
                "B",
            );
            let s = w.publish();
            assert!(s.is_none(), "listed times publish nothing on their own");
            // A rescan's questions, as `ingest::apply::answer` answers them: the folder's
            // parent found once per batch, then the folder and its kept time.
            let asks: Vec<(Vec<Vec<u8>>, i64)> = dirs.iter().map(|&i| (comps(i), 0)).collect();
            let resolve = |w: &Writer, comps: &[Vec<u8>]| -> Option<FolderId> {
                let mut f = ROOT;
                for c in comps {
                    f = w.find(f, c)?.folder?;
                }
                Some(f)
            };
            let t = Instant::now();
            let mut kept = 0u64;
            for batch in asks.chunks(64) {
                let mut parents: std::collections::HashMap<&[Vec<u8>], Option<FolderId>> =
                    Default::default();
                for (comps, _) in batch {
                    let (name, above) = comps.split_last().unwrap();
                    let p = *parents.entry(above).or_insert_with(|| resolve(&w, above));
                    let f = p.and_then(|p| w.find(p, name)?.folder);
                    kept += u64::from(f.and_then(|f| w.listed(f)).is_some());
                }
            }
            let e = t.elapsed();
            ms("shares.answer_all_time", e);
            out(
                "shares.answer_per_folder",
                e.as_secs_f64() * 1e9 / asks.len() as f64,
                "ns",
            );
            out("shares.answered_kept", kept as f64, "folders");
        }
        _ => panic!("map or index"),
    }
}

// ---------- idle: what an idle process touches, and the first query after a trim ----------

/// The identity `perf idle-save` saves under. `perf save` saves under `bench`, as the benches
/// that open its store expect (`paged_bench`, `tiny_bench`, `hdd_bench`).
const IDLE_IDENTITY: &[u8] = b"perf";
const SAVE_IDENTITY: &[u8] = b"bench";

/// Open a store that `perf idle-save` wrote (`dir`) or `perf save` wrote (`<work>/store`):
/// each saves under its own identity, and opening under the other is refused.
fn open_saved(dir: &Path) -> (Store, Arc<Snapshot>) {
    match Store::open(dir, IDLE_IDENTITY, store_opt()) {
        Err(index_core::OpenError::Incompatible(_)) => {
            Store::open(dir, SAVE_IDENTITY, store_opt()).expect("opens")
        }
        r => r.expect("opens"),
    }
}

/// Save a `entries`-entry index built from `source` to `dir`, for `perf idle`.
fn idle_save(source: &Path, entries: usize, dir: &Path) {
    let c = corpus(source, entries, &[]);
    let base = Arc::new(Base::build(&c.inputs(), &build_opt()).expect("builds"));
    drop(c);
    let _ = std::fs::remove_dir_all(dir);
    let t = Instant::now();
    let (store, _s) = Store::create(dir, IDLE_IDENTITY, base.clone(), store_opt()).expect("saves");
    ms("idle.save", t.elapsed());
    drop(store);
    mb("idle.base_bytes", base.bytes().total() as u64);
}

/// Per thread of this process: (id, name, minor faults, major faults, cpu ticks). Where threads
/// cannot be read (Windows), one line for the whole process, its faults all counted as minor.
fn thread_faults() -> Vec<(u64, String, u64, u64, u64)> {
    let mut v = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        v.push((0, "process".into(), bench::mem().faults, 0, 0));
        return v;
    };
    for e in dir.flatten() {
        let tid: u64 = e.file_name().to_string_lossy().parse().unwrap_or(0);
        let p = e.path();
        let name = std::fs::read_to_string(p.join("comm")).unwrap_or_default();
        let stat = std::fs::read_to_string(p.join("stat")).unwrap_or_default();
        let Some((_, rest)) = stat.rsplit_once(") ") else {
            continue;
        };
        let f: Vec<u64> = rest
            .split_whitespace()
            .map(|x| x.parse().unwrap_or(0))
            .collect();
        if f.len() > 12 {
            v.push((tid, name.trim().to_string(), f[7], f[9], f[11] + f[12]));
        }
    }
    v
}

/// Report what each thread faulted and spent since `before`.
fn faults_since(label: &str, before: &[(u64, String, u64, u64, u64)]) {
    for (tid, name, minf, majf, cpu) in thread_faults() {
        let (m0, j0, c0) = before
            .iter()
            .find(|b| b.0 == tid)
            .map_or((0, 0, 0), |b| (b.2, b.3, b.4));
        let (dm, dj, dc) = (minf - m0, majf - j0, cpu - c0);
        if dm + dj + dc > 0 {
            println!("{label}.thread[{name}:{tid}]\tminor {dm} major {dj} cpu_ticks {dc}");
        }
    }
}

#[cfg(target_os = "linux")]
extern "C" {
    fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
}

/// The stand-in for Windows' EmptyWorkingSet: push every private anonymous page of this
/// process out to swap (MADV_PAGEOUT). Needs swap to do anything. Returns the bytes asked.
#[cfg(target_os = "linux")]
fn page_out() -> u64 {
    const MADV_PAGEOUT: i32 = 21;
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut asked = 0;
    for l in maps.lines() {
        let mut it = l.split_whitespace();
        let (Some(range), Some(perms)) = (it.next(), it.next()) else {
            continue;
        };
        let path = it.nth(3).unwrap_or("");
        if !perms.starts_with("rw") || !perms.ends_with('p') {
            continue;
        }
        if !(path.is_empty() || path == "[heap]") {
            continue;
        }
        let Some((a, b)) = range.split_once('-') else {
            continue;
        };
        let (a, b) = (
            usize::from_str_radix(a, 16).unwrap(),
            usize::from_str_radix(b, 16).unwrap(),
        );
        // SAFETY: MADV_PAGEOUT only asks the kernel to reclaim the pages; their contents stay
        // the same and come back on the next touch.
        unsafe {
            madvise(a as *mut _, b - a, MADV_PAGEOUT);
        }
        asked += (b - a) as u64;
    }
    asked
}

/// Pages of `section` mapped in RAM now, per /proc/self/pagemap (Linux only; 0 elsewhere).
/// Unlike `mincore`, a page sitting in the swap cache but not mapped back counts as out.
fn resident_pages(section: &index_core::Section<'_>) -> usize {
    use std::io::{Read, Seek, SeekFrom};
    let page = 4096;
    let a = section.address() / page;
    let end = (section.address() + section.bytes()).div_ceil(page);
    let Ok(mut f) = std::fs::File::open("/proc/self/pagemap") else {
        return 0;
    };
    let mut buf = vec![0u8; (end - a) * 8];
    if f.seek(SeekFrom::Start(a as u64 * 8)).is_err() || f.read_exact(&mut buf).is_err() {
        return 0;
    }
    buf.as_chunks::<8>()
        .0
        .iter()
        .filter(|c| u64::from_le_bytes(**c) >> 63 == 1)
        .count()
}

/// Windows: `EmptyWorkingSet` on this process. Returns 0 (the bytes it asks
/// for are not known).
#[cfg(windows)]
fn page_out() -> u64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32EmptyWorkingSet(process: isize) -> i32;
    }
    // SAFETY: the pseudo-handle of this process needs no closing; the call only moves this
    // process's pages out of its working set.
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
    0
}

#[cfg(not(any(target_os = "linux", windows)))]
fn page_out() -> u64 {
    0
}

/// The pages of each kind of section mapped now, against its size: after a page-out, what
/// was read since.
fn touched_by_section(label: &str, snap: &Snapshot) {
    let mut by: Vec<(&str, usize, usize)> = Vec::new();
    for x in snap.sections() {
        let r = resident_pages(&x);
        match by.iter_mut().find(|b| b.0 == x.name()) {
            Some(b) => {
                b.1 += r;
                b.2 += x.bytes();
            }
            None => by.push((x.name(), r, x.bytes())),
        }
    }
    for (name, r, bytes) in by {
        println!(
            "{label}[{name}]\t{:.2}\tMB of\t{:.1}\tMB",
            r as f64 * 4096.0 / 1e6,
            bytes as f64 / 1e6
        );
    }
}

/// One case of the first query after an idle trim, in a fresh process. The trim is
/// `MADV_PAGEOUT` of every private anonymous mapping on Linux, which needs swap, and
/// `EmptyWorkingSet` on Windows. Opens `dir`,
/// installs it, warms up as a person would ("e", "lib", "*.dll"), then by case:
/// - `warm`: wait for the warm-up thread, query.
/// - `trim`: page out at once, report each thread's faults for 1 s and 3 s, query.
/// - `settled`: wait for the warm-up thread, then as `trim`.
/// - `publish`: as `settled`, then 20 live changes; report what the writer faulted.
/// - `prefault`, `prefault-first`: as `settled`, then touch the index in (all, or the
///   sections a query's first rows read), waiting for it, then query.
/// - `summon<ms>`: as `settled`, then `Engine::prefault` as the window calls it, query
///   `ms` later.
/// - `sections`: list the index's sections and stop. `touched`, `touched-rows`: as
///   `settled`, then report the pages of each section the query (and its counts) read.
///
/// The query is `query` (default "con"): its first 200 rows, then its type-tab counts.
fn idle(dir: &Path, case: &str, query: Option<&str>) {
    let t = Instant::now();
    let (store, s) = open_saved(dir);
    ms("idle.open", t.elapsed());
    drop(store);
    trim();
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let kept = (*s).clone();
    let feed = engine.install_snapshot(Arc::unwrap_or_clone(s), WriterOptions::default());
    let t = Instant::now();
    for q in ["e", "lib", "*.dll"] {
        let h = engine.search(q, Sort::default()).expect("a valid query");
        let _ = h.rows(0, 200);
        let _ = h.count();
        let _ = h.type_counts();
    }
    ms("idle.warm_up", t.elapsed());
    let warm_running = || bench::thread_names().iter().any(|n| n == "dizzy-warm");
    out(
        "idle.warm_thread_running",
        warm_running() as u8 as f64,
        "bool",
    );
    if case != "trim" {
        // Wait for the engine's warm-up thread: building what it builds waits for the build
        // under way, or does it here. On any platform, not by polling the thread list; on
        // Windows the trim used to land while the thread still read the names layer,
        // which faulted about 285 MB back within 1 s.
        let t = Instant::now();
        kept.warm();
        ms("idle.waited_for_warm", t.elapsed());
        out(
            "idle.warm_thread_running_after_wait",
            warm_running() as u8 as f64,
            "bool",
        );
    }
    let mem = |label: &str| {
        if let Some(p) = engine::process_memory() {
            mb(&format!("{label}.resident"), p.resident);
            mb(&format!("{label}.private"), p.private);
        }
    };
    mem("idle.before");
    if case == "sections" {
        let snap = &kept;
        let mut by: Vec<(&str, bool, usize, usize)> = Vec::new();
        for x in snap.sections() {
            match by.iter_mut().find(|b| b.0 == x.name()) {
                Some(b) => {
                    b.2 += x.bytes();
                    b.3 += 1;
                }
                None => by.push((x.name(), x.first(), x.bytes(), 1)),
            }
        }
        for (name, first, bytes, n) in by {
            println!(
                "section[{name}]\t{:.1}\tMB\tfirst={first}\tpieces={n}",
                bytes as f64 / 1e6
            );
        }
        return;
    }
    if case != "warm" {
        let t = Instant::now();
        let asked = page_out();
        ms("idle.page_out", t.elapsed());
        mb("idle.page_out_asked", asked);
        mem("idle.after_page_out");
        let before = thread_faults();
        std::thread::sleep(Duration::from_secs(1));
        faults_since("idle.1s", &before);
        mem("idle.after_1s");
        let before = thread_faults();
        std::thread::sleep(Duration::from_secs(2));
        faults_since("idle.3s", &before);
    }
    if case == "publish" {
        // A live change while idle: what the writer's publish touches after a trim.
        let before = thread_faults();
        let t = Instant::now();
        for i in 0..20 {
            let name = format!("idle-change-{i}.txt").into_bytes();
            feed.send(Box::new(move |w: &mut Writer| {
                let _ = w.put_file(ROOT, &name, 1, 1_700_000_000);
            }))
            .expect("the writer runs");
        }
        let version_now = || engine.search("", Sort::default()).unwrap().version();
        let mut v = version_now();
        while v == version_now() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        v = version_now();
        ms("idle.publish_seen", t.elapsed());
        std::thread::sleep(Duration::from_millis(500));
        faults_since("idle.publish", &before);
        out("idle.publish_version", v as f64, "version");
        mem("idle.after_publish");
    }
    if let Some(wait) = case.strip_prefix("summon") {
        // As the window does: start the prefault and return, then the first keystroke
        // `wait` ms later.
        let t = Instant::now();
        let started = engine.prefault();
        ms("idle.prefault_call", t.elapsed());
        out("idle.prefault_started", started as u8 as f64, "bool");
        std::thread::sleep(Duration::from_millis(wait.parse().unwrap_or(150)));
    }
    if case == "prefault" || case == "prefault-first" {
        let t = Instant::now();
        let p = engine.prefault_now(case == "prefault-first");
        ms("idle.prefault", t.elapsed());
        mb("idle.prefault_bytes", p);
        mem("idle.after_prefault");
    }
    let before = thread_faults();
    let t = Instant::now();
    let q = query.unwrap_or("con");
    let h = engine.search(q, Sort::default()).expect("a valid query");
    let _ = h.rows(0, 200);
    ms("idle.first_query", t.elapsed());
    faults_since("idle.query", &before);
    if case == "touched-rows" {
        touched_by_section("touched_rows", &kept);
    }
    let t = Instant::now();
    let _ = h.type_counts();
    ms("idle.first_counts", t.elapsed());
    mem("idle.after_query");
    if case == "touched" {
        touched_by_section("touched", &kept);
    }
    drop(feed);
    engine.shutdown();
}

#[path = "support/search_cost.rs"]
mod search_cost;

/// `perf search-cost <source> <entries>`: the passes behind fuzzy path search and patterns
/// (`support/search_cost.rs`), on the base index of the synthetic tree.
fn search_cost(source: &Path, entries: usize, work: &Path) {
    let c = corpus(source, entries, &skips(work));
    let base = Arc::new(Base::build(&c.inputs(), &build_opt()).expect("builds"));
    drop(c);
    let snap = Snapshot::new(base);
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    search_cost::run(
        &snap,
        &s(&["rprt", "cnfg", "sttngs", "config"]),
        &s(&[
            "reprot",
            "confgi",
            "settigns",
            "documnet",
            "screenshto",
            "libraary",
        ]),
        &s(&[
            "-report::\\d{4}-report",
            "test::^test_.*\\.rs$",
            "::^\\d{4}",
            "::^[a-z]{3}\\d+\\.(txt|log)$",
            "src/main::src/main",
            "/lib/::/lib/.*\\.so",
        ]),
    );
}

fn main() {
    let mut a: Vec<String> = std::env::args().skip(1).collect();
    // `--tolerance 0.15`: fail when any accounting ratio of `perf memory` is further than
    // this from 1 (the gate's check that the index counts what it holds).
    let tolerance = a.iter().position(|x| x == "--tolerance").map(|i| {
        let t: f64 = a[i + 1].parse().expect("the tolerance is a number");
        a.drain(i..i + 2);
        t
    });
    if a.first().map(String::as_str) == Some("shares") {
        let n = |i: usize| a.get(i).map(|v| v.parse().expect("a number"));
        shares(
            Path::new(&a[1]),
            n(2).expect("entries"),
            n(3).unwrap_or(16),
            a.get(4).map_or("index", String::as_str),
        );
        mb("mem.run_peak", run_peak());
        return;
    }
    let usage = "usage: perf core <source> <entries> [work dir] | perf save <source> <entries> <dir> | perf live <source> <entries> <work dir> | perf memory <source> <entries> [work dir] [--tolerance 0.15] | perf first <source> <entries> [queries] | perf open <source> <entries> [queries] | perf crawl <source> <entries> [spill <MiB>] | perf freeze <folder> <file> | perf tabs|queries|similar <source> <entries> <query...> | perf sizes <source> <entries> | perf shares <source> <entries> [prefix bytes] [index|map] | perf idle-save <source> <entries> <dir> | perf idle <dir> <case> [query] | perf materialize <source> <entries> <tree> | perf first-index <tree> <store> | perf merge <source> <entries> <work dir> <wide|near> <none|window|held>";
    if a.first().map(String::as_str) == Some("idle-save") && a.len() == 4 {
        idle_save(
            Path::new(&a[1]),
            a[2].parse().expect("entries"),
            Path::new(&a[3]),
        );
        return;
    }
    if a.first().map(String::as_str) == Some("idle") && (3..=4).contains(&a.len()) {
        idle(Path::new(&a[1]), &a[2], a.get(3).map(String::as_str));
        mb("mem.run_peak", run_peak());
        return;
    }
    if a.first().map(String::as_str) == Some("first-index") && a.len() == 3 {
        first_index(Path::new(&a[1]), Path::new(&a[2]));
        return;
    }
    if a.first().map(String::as_str) == Some("merge") && a.len() == 6 {
        let entries = a[2].parse().expect("entries");
        merge(Path::new(&a[1]), entries, Path::new(&a[3]), &a[4], &a[5]);
        return;
    }
    if a.first().map(String::as_str) == Some("materialize") && a.len() == 4 {
        materialize_only(
            Path::new(&a[1]),
            a[2].parse().expect("entries"),
            Path::new(&a[3]),
        );
        return;
    }
    if a.first().map(String::as_str) == Some("freeze") {
        if a.len() != 3 {
            eprintln!("{usage}");
            std::process::exit(2);
        }
        freeze(Path::new(&a[1]), Path::new(&a[2]));
        return;
    }
    if a.len() < 3 {
        eprintln!("{usage}");
        std::process::exit(2);
    }
    let source = PathBuf::from(&a[1]);
    let entries: usize = a[2].parse().expect("entries is a number");
    let tabs_mode = a[0] == "tabs"
        || a[0] == "queries"
        || a[0] == "similar"
        || a[0] == "search-cost"
        || a[0] == "first"
        || a[0] == "open"
        || a[0] == "crawl";
    let made_work = tabs_mode || a.get(3).is_none();
    let work = a
        .get(3)
        .filter(|_| !tabs_mode)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("dizzy-perf-{}", std::process::id())));
    std::fs::create_dir_all(&work).unwrap();
    match a[0].as_str() {
        "core" => core(&source, entries, &work),
        "save" => save(&source, entries, &work),
        "live" => live(&source, entries, &work),
        "memory" => memory(&source, entries, &work),
        "tabs" => tabs(&source, entries, &work, &a[3..]),
        "first" => first(&source, entries, &work, &a[3..]),
        "crawl" => crawl(&source, entries, &work, &a[3..]),
        "open" => open_first(&source, entries, &work, &a[3..]),
        "queries" => queries(&source, entries, &work, &a[3..]),
        "similar" => similar(&source, entries, &work, &a[3..]),
        "search-cost" => search_cost(&source, entries, &work),
        "sizes" => sizes(&source, entries, &work),
        _ => {
            eprintln!("{usage}");
            std::process::exit(2);
        }
    }
    mb("mem.run_peak", run_peak());
    if let Some(t) = tolerance {
        let worst = WORST.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e6;
        out("memory.worst_off", worst, "x");
        if worst > t {
            eprintln!("an accounting ratio is {worst:.3} from 1, more than the {t} allowed");
            std::process::exit(1);
        }
    }
    if made_work {
        let _ = std::fs::remove_dir_all(&work);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_base() -> Arc<Base> {
        let names: [&[u8]; 3] = [b"copy0", b"usr", b"lib"];
        let entries: Vec<EntryInput> = names
            .iter()
            .enumerate()
            .map(|(i, &name)| EntryInput {
                parent: if i == 0 { NO_PARENT } else { i as u32 - 1 },
                name,
                is_dir: true,
                size: 0,
                modified: 1_700_000_000,
            })
            .collect();
        Arc::new(Base::build(&entries, &build_opt()).expect("builds"))
    }

    /// `perf idle` opens what `perf save` saved as well as what `perf idle-save` saved: on
    /// 2026-12-05 it refused the first ("the index was saved for another source").
    #[test]
    fn idle_opens_either_save() {
        let root = std::env::temp_dir().join(format!("perf-open-saved-{}", std::process::id()));
        for (sub, identity) in [("save", SAVE_IDENTITY), ("idle", IDLE_IDENTITY)] {
            let dir = root.join(sub);
            let _ = std::fs::remove_dir_all(&dir);
            drop(Store::create(&dir, identity, tiny_base(), store_opt()).expect("saves"));
            let (store, s) = open_saved(&dir);
            assert_eq!(s.rows(), 3, "{sub}");
            drop(store);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn paths_of_bytes_keep_their_names() {
        let p = path_of_bytes(b"/pppp/copy0/usr/lib".to_vec());
        let names: Vec<_> = p.iter().map(|c| c.to_string_lossy().into_owned()).collect();
        assert_eq!(names.last().map(String::as_str), Some("lib"));
        assert_eq!(p.iter().count(), 5);
    }
}

testkit::global_allocator!();
