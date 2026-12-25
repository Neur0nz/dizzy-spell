//! What a `content:` search costs, end to end: the engine's scan over a real folder, read as
//! the window reads it. See `docs/perf/content.md`.
//!
//!   search DIR QUERY... [--index] [--share] [--show]
//!
//! Indexes DIR, then runs each query on one session, in order, so that the queries after the
//! first show what the session keeps. A query is what follows `content:`; put it in quotes to
//! search a phrase. `--share` counts DIR as a network share whatever it is mounted as, and waits
//! two seconds between indexing and searching: a share's client keeps what it was just told of
//! the files for about one, which no search finds in real use. `--index` first has an index
//! keep every file's words, says what that took, and searches with it; the queries then end
//! with the lines of the first 20 rows read. `--show` prints the rows. One
//! line of tab-separated numbers a query: time to the first row, to 30 rows and to the end;
//! CPU of this process and of its helpers; allocations, bytes allocated and peak heap here;
//! peak resident memory here and of the helpers together; bytes read and written by system
//! calls here and in the helpers; and voluntary context switches here.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use content::index::Index;
use content::pool::{Config, Pool};
use content::session::Session;
use content::skip::SkipList;
use engine::{ContentGuard, Engine, Shares, Sort};
use reader::Reader;

#[path = "../tests/reader/mod.rs"]
mod reader;

#[global_allocator]
static ALLOC: testkit::alloc::Counting = testkit::alloc::Counting::new();

/// This process's numbers and its live children's, from /proc.
#[derive(Clone, Copy, Default)]
struct Sys {
    cpu: f64,
    helpers_cpu: f64,
    helpers_peak: u64,
    read: u64,
    written: u64,
    helpers_read: u64,
    helpers_written: u64,
    switches: u64,
}

fn field(s: &str, name: &str) -> u64 {
    s.lines()
        .find_map(|l| l.strip_prefix(name))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

fn sys() -> Sys {
    let mut s = Sys::default();
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let cpu = |stat: &str| -> (u64, f64) {
        let rest: Vec<&str> = stat
            .rsplit_once(')')
            .map_or("", |r| r.1)
            .split_whitespace()
            .collect();
        let n = |i: usize| rest.get(i).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
        (n(1), (n(11) + n(12)) as f64 / 100.0)
    };
    s.cpu = testkit::bench::cpu_secs();
    let io = read("/proc/self/io");
    s.read = field(&io, "rchar:");
    s.written = field(&io, "wchar:");
    let tasks = std::fs::read_dir("/proc/self/task");
    for t in tasks.into_iter().flatten().flatten() {
        let st = read(&format!("{}/status", t.path().display()));
        s.switches += field(&st, "voluntary_ctxt_switches:");
    }
    let me = std::process::id() as u64;
    for p in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let dir = p.path();
        let (parent, used) = cpu(&read(&format!("{}/stat", dir.display())));
        if parent == me {
            s.helpers_cpu += used;
            let status = read(&format!("{}/status", dir.display()));
            s.helpers_peak += field(&status, "VmHWM:") << 10;
            let io = read(&format!("{}/io", dir.display()));
            s.helpers_read += field(&io, "rchar:");
            s.helpers_written += field(&io, "wchar:");
        }
    }
    s
}

/// Have the index keep every file's words, and say what it took.
fn learn(engine: &Engine, reader: &Reader, index: &Index) {
    let all = engine.search("file:", Sort::default()).expect("a query");
    let mut files = all.rows(0, usize::MAX >> 1);
    files.retain(|r| content::extensions().contains(&r.ext.as_bytes()));
    testkit::bench::reset_peak();
    ALLOC.reset();
    let heap = ALLOC.counts().current;
    let (before, start) = (sys(), Instant::now());
    let known = reader.learn(&files);
    let (took, after) = (start.elapsed(), sys());
    println!(
        "indexed {known} of {} files in {:.2} s: CPU {:.2} s here and {:.2} s in helpers, peak heap {:.0} MB, {:.2} MB on disk, {:.0} MB written",
        files.len(),
        took.as_secs_f64(),
        after.cpu - before.cpu,
        after.helpers_cpu - before.helpers_cpu,
        ALLOC.counts().peak.saturating_sub(heap) as f64 / 1e6,
        index.bytes() as f64 / 1e6,
        (after.written - before.written) as f64 / 1e6,
    );
}

fn main() {
    content::worker::serve_if_asked();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut flag = |name: &str| {
        let at = args.iter().position(|a| a == name);
        at.map(|i| args.remove(i)).is_some()
    };
    let all_shared = flag("--share");
    let show = flag("--show");
    let indexed = flag("--index");
    if args.len() < 2 {
        eprintln!("usage: search DIR QUERY... [--index] [--share] [--show]");
        std::process::exit(2);
    }
    let dir = PathBuf::from(args.remove(0))
        .canonicalize()
        .expect("the folder");
    let engine = Engine::new(vec![dir]);
    engine.index_now();
    if all_shared {
        std::thread::sleep(Duration::from_secs(2));
    }
    let store = std::env::temp_dir().join(format!("dizzy-search-{}", std::process::id()));
    let pool = Pool::new(Config::new(std::env::current_exe().expect("own path")));
    let words = testkit::TempDir::new();
    let index = indexed.then(|| Arc::new(Index::open(&words).expect("an index")));
    let reader = Arc::new(Reader {
        session: Session::new(pool, SkipList::in_memory(), Some(&store)),
        index: index.clone(),
        shares: Shares::now(),
        all_shared,
    });
    if let Some(index) = index {
        learn(&engine, &reader, &index);
    }
    // The guard only asks; every search here is consented to.
    engine.set_text_source(Some(reader), ContentGuard::default());
    println!("query\tfiles\tMB\tfound\tunread\tfirst_ms\tfirst30_ms\tdone_ms\tcpu_s\thelpers_cpu_s\tallocs\talloc_MB\tpeak_heap_MB\trss_peak_MB\thelpers_rss_MB\tread_MB\twritten_MB\thelpers_read_MB\thelpers_written_MB\tswitches");
    for q in &args {
        testkit::bench::reset_peak();
        ALLOC.reset();
        let heap = ALLOC.counts().current;
        let before = sys();
        let start = Instant::now();
        let h = engine
            .search(&format!("content:{q}"), Sort::default())
            .expect("a query");
        let ms = |t: Option<Duration>| t.map_or(-1.0, |t| t.as_secs_f64() * 1000.0);
        let (mut first, mut thirty) = (None, None);
        let done = loop {
            let p = h.content_progress().expect("a content search");
            if p.held {
                h.consent();
            }
            let want = if first.is_none() { 1 } else { 30 };
            if thirty.is_none() {
                let n = h.rows(0, want).len();
                if n > 0 && first.is_none() {
                    first = Some(start.elapsed());
                }
                if n >= 30 {
                    thirty = Some(start.elapsed());
                }
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
            if p.done {
                h.read_hit_lines(0, 20, &|| false);
                break start.elapsed();
            }
        };
        let p = h.content_progress().unwrap();
        let after = sys();
        let heap_now = ALLOC.counts();
        let mb = |n: u64| n as f64 / 1e6;
        println!(
            "{q}\t{}\t{:.0}\t{}\t{}\t{:.1}\t{:.1}\t{:.1}\t{:.2}\t{:.2}\t{}\t{:.0}\t{:.1}\t{:.0}\t{:.0}\t{:.0}\t{:.0}\t{:.0}\t{:.0}\t{}",
            p.candidates,
            mb(p.bytes),
            p.found,
            p.unread,
            ms(first),
            ms(thirty),
            ms(Some(done)),
            after.cpu - before.cpu,
            after.helpers_cpu - before.helpers_cpu,
            heap_now.allocations,
            mb(heap_now.allocated),
            mb(heap_now.peak.saturating_sub(heap) as u64),
            mb(testkit::bench::mem().peak),
            mb(after.helpers_peak),
            mb(after.read - before.read),
            mb(after.written - before.written),
            mb(after.helpers_read - before.helpers_read),
            mb(after.helpers_written - before.helpers_written),
            after.switches.saturating_sub(before.switches),
        );
        if show {
            let rows = h.rows(0, 1_000_000);
            for (r, l) in rows.iter().zip(h.hit_lines(0, rows.len())) {
                println!("  {}\t{}", r.path.display(), l.unwrap_or_default());
            }
        }
    }
}
