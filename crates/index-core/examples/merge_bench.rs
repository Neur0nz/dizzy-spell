//! Building and merging measured on a synthetic tree: the staged first index against one build, a
//! segment merge after a delta at its limit, and a dictionary rewrite.
//!
//! `cargo run --release -p index-core --example merge_bench -- [entries]`
//!
//! Runs with the app's allocator settings (`testkit::bench::tune_like_app`; `BENCH_MALLOC=default`
//! for glibc's own). After the last build, each merge and the rewrite: `<what>.faults`, the page
//! faults it took, and `<what>.commit`, the most commit sampled every 10 ms while it ran (VmData
//! on Linux, private bytes on Windows), in MB.

use index_core::{BuildOptions, FirstIndex, FolderId, Snapshot, Writer, WriterOptions, ROOT};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use testkit::Rng;

/// The most commit sampled since the last `Span::new`.
static COMMIT_PEAK: AtomicU64 = AtomicU64::new(0);

/// Faults and the most commit over a stretch of the run.
struct Span(u64, f64);

fn epoch() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

impl Span {
    fn new() -> Span {
        let m = testkit::bench::mem();
        COMMIT_PEAK.store(m.commit, Ordering::Relaxed);
        Span(m.faults, epoch())
    }

    fn print(self, what: &str) {
        if std::env::var_os("MEM_TRACE").is_some() {
            eprintln!("span.{what}\t{:.3}\t{:.3}", self.1, epoch());
        }
        let m = testkit::bench::mem();
        let peak = COMMIT_PEAK.load(Ordering::Relaxed).max(m.commit);
        println!("{what}.faults\t{}", m.faults - self.0);
        println!("{what}.commit\t{:.1}\tMB", peak as f64 / 1e6);
    }
}

fn name(r: &mut Rng, pool: u64) -> Vec<u8> {
    // Names drawn from a pool, so that names repeat as on a real disk.
    let k = r.below(pool);
    format!(
        "n{k:x}.{}",
        ["rs", "txt", "png", "js", "md"][(k % 5) as usize]
    )
    .into_bytes()
}

fn main() {
    let app_malloc = testkit::bench::tune_like_app();
    println!("malloc\t{}", if app_malloc { "app" } else { "default" });
    // `MEM_TRACE=<file>`: the epoch time, commit, faults and resident size at each sample,
    // with each span's start and end epoch on stderr.
    let mut trace = std::env::var_os("MEM_TRACE")
        .map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("trace file")));
    std::thread::spawn(move || loop {
        use std::io::Write;
        let m = testkit::bench::mem();
        COMMIT_PEAK.fetch_max(m.commit, Ordering::Relaxed);
        if let Some(f) = trace.as_mut() {
            let _ = writeln!(
                f,
                "{:.3}\t{}\t{}\t{}",
                epoch(),
                m.commit,
                m.faults,
                m.resident
            );
            let _ = f.flush();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    });
    let entries: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(2_000_000);
    let opt = BuildOptions::default();
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut folders: Vec<FolderId> = vec![ROOT];
    let mut first = FirstIndex::new();
    let mut stage_time = 0.0;
    let mut stages = 0;
    let mut used = std::collections::HashSet::new();
    let t = Instant::now();
    let mut snapshot = None;
    for i in 0..entries {
        let parent = folders[r.below(folders.len() as u64) as usize];
        let n = name(&mut r, 400_000);
        if !used.insert((parent, n.clone())) {
            continue;
        }
        if i % 8 == 0 {
            folders.push(first.add_folder(parent, &n, i as i64).unwrap());
        } else {
            first.add_file(parent, &n, i as u64, i as i64).unwrap();
        }
        if first.stage_due() {
            let s = Instant::now();
            snapshot = Some(first.snapshot(&opt).unwrap());
            stage_time += s.elapsed().as_secs_f64();
            stages += 1;
        }
    }
    let crawl = t.elapsed().as_secs_f64() - stage_time;
    let s = Instant::now();
    let span = Span::new();
    let last = first.snapshot(&opt).unwrap();
    let final_build = s.elapsed().as_secs_f64();
    span.print("last_build");
    drop(snapshot);
    println!(
        "first index: {} entries, {} folders; adding {crawl:.2} s; {stages} stages {stage_time:.2} s; last build {final_build:.2} s",
        last.rows(),
        last.folders()
    );

    let mut w = Writer::new(&last, WriterOptions::default());
    for delta in [1_000usize, 30_000, 100_000] {
        let t = Instant::now();
        let mut done = 0;
        while done < delta {
            let parent = folders[r.below(folders.len() as u64) as usize];
            // A third of the changes carry names the dictionary has never seen.
            let n = if done % 3 == 0 {
                format!("fresh{}", r.next()).into_bytes()
            } else {
                name(&mut r, 400_000)
            };
            if w.put_file(parent, &n, done as u64, done as i64).is_ok() {
                done += 1;
            }
        }
        let s = w.publish().unwrap();
        let apply = t.elapsed().as_secs_f64();
        let st = s.stats();
        let segs = s.base().segments();
        let t = Instant::now();
        let span = Span::new();
        let m = w.merge().unwrap();
        let merge = t.elapsed().as_secs_f64();
        span.print(&format!("merge.{delta}"));
        println!(
            "delta {delta}: applied {apply:.2} s; merge {:.0} ms, {} run rows and {} new names consumed, segments {segs} -> {}",
            merge * 1000.0,
            st.run_rows,
            st.new_names,
            m.base().segments()
        );
    }
    let t = Instant::now();
    let span = Span::new();
    let r2 = w.rewrite_dictionary().unwrap();
    span.print("rewrite");
    println!(
        "dictionary rewrite: {:.2} s, {} entries",
        t.elapsed().as_secs_f64(),
        r2.rows()
    );
    let _ = Snapshot::version(&r2);
}

testkit::global_allocator!();
