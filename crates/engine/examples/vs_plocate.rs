//! The tiny profile end to end, as the app runs it, for a comparison with plocate.
//! `vs_plocate build <tree> <store>` (`PROFILE=auto|full|packed|rows_on_disk|tiny`, default
//! tiny; `LIMIT_MB=<n>`), then `vs_plocate query <tree> <store> <query>...`.
//! `SPEED=fast|background` (either command): the walk's speed (`engine::Speed`; Auto when not
//! set: a walk behind a searchable index then runs at low priority, as the settings' default
//! says). `WAIT_REWRITE=<secs>`: after the queries, wait up to that long for the tiny file to
//! be written again (a file without a journal mark is, once caught up), and say how long it
//! took.
use engine::{
    memory_settings_path, Engine, MemorySettings, Profile, Progress, Sort, Speed, Status,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use testkit::bench;

fn cpu() -> f64 {
    bench::cpu_secs()
}
fn mb(b: u64) -> f64 {
    b as f64 / 1048576.0
}
fn du(p: &Path) -> u64 {
    let mut t = 0;
    for e in std::fs::read_dir(p).unwrap().flatten() {
        let m = e.metadata().unwrap();
        t += if m.is_dir() { du(&e.path()) } else { m.len() };
    }
    t
}
fn wait_ready(e: &Engine) -> bool {
    let mut seen = e.generation();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(7200) {
        match e.status() {
            Status::Ready { .. } => return true,
            Status::Failed(f) => {
                eprintln!("failed: {f}");
                return false;
            }
            _ => {}
        }
        seen = e.wait_change(seen, Duration::from_millis(20));
    }
    false
}
fn memline(tag: &str) {
    let m = bench::mem();
    println!(
        "{tag}\trss {:.1} MiB\tpeak {:.1} MiB\tanon {:.1} MiB",
        mb(m.resident),
        mb(m.peak),
        mb(m.anon)
    );
}

/// `SPEED`, set on the engine before it walks.
fn speed(e: &Engine) {
    match std::env::var("SPEED").as_deref() {
        Ok("fast") => e.set_speed(Speed::Fast),
        Ok("background") => e.set_speed(Speed::Background),
        _ => {}
    }
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let tree = PathBuf::from(&a[1]);
    let store = PathBuf::from(&a[2]);
    engine::tune_allocator();
    if a[0] == "build" {
        let _ = std::fs::remove_dir_all(&store);
        std::fs::create_dir_all(&store).unwrap();
        let mut m = MemorySettings::default();
        if let Ok(l) = std::env::var("LIMIT_MB") {
            m.limit = engine::MemoryLimit::Bytes(l.parse::<u64>().unwrap() << 20);
        }
        m.profile = std::env::var("PROFILE")
            .ok()
            .and_then(|k| Profile::from_key(&k))
            .unwrap_or(Profile::Tiny);
        m.save(&memory_settings_path(&store)).unwrap();
        let (t, c) = (Instant::now(), cpu());
        let e = Engine::saved(vec![tree.clone()], store.clone());
        speed(&e);
        let e2 = e.clone();
        std::thread::spawn(move || e2.index_now());
        // When the walk's count of entries last moved: the walk's end, about, after which the
        // build only writes.
        let walked = {
            let e3 = e.clone();
            std::thread::spawn(move || {
                let (mut last, mut at) = (0, 0.0);
                loop {
                    match e3.status() {
                        Status::Indexing(p) | Status::CatchingUp(p) => {
                            let entries = match p {
                                Progress::Listing(l) => l.entries(),
                                _ => last,
                            };
                            if entries != last {
                                (last, at) = (entries, t.elapsed().as_secs_f64());
                            }
                        }
                        Status::Idle => {}
                        _ => return (last, at),
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
        };
        let ok = wait_ready(&e);
        let secs = t.elapsed().as_secs_f64();
        if let Ok((n, at)) = walked.join() {
            println!(
                "phases\twalk counted {n} entries by {at:.2} s\tthen {:.2} s to ready",
                secs - at
            );
        }
        let st = e.status();
        println!(
            "build\tok {ok}\twall {secs:.2} s\tcpu {:.2} s\t{st:?}",
            cpu() - c
        );
        println!(
            "tiny_problem\t{:?}\ttiny_path {:?}",
            e.tiny_problem(),
            e.tiny_path()
        );
        memline("after_build");
        std::thread::sleep(Duration::from_secs(3));
        engine::trim_allocator();
        memline("idle");
        e.shutdown();
        println!("store\t{:.1} MiB", mb(du(&store)));
        for f in std::fs::read_dir(&store).unwrap().flatten() {
            println!(
                "  {}\t{:.1} MiB",
                f.file_name().to_string_lossy(),
                mb(f.metadata().unwrap().len())
            );
        }
        return;
    }
    // query
    let t = Instant::now();
    let e = Engine::saved(vec![tree.clone()], store.clone());
    speed(&e);
    let e2 = e.clone();
    std::thread::spawn(move || e2.index_now());
    let mut seen = e.generation();
    while !e.searchable() {
        seen = e.wait_change(seen, Duration::from_millis(5));
    }
    memline("searchable");
    {
        let e3 = e.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(3));
            let m = bench::mem();
            let mut w = 0;
            // Counting watches reads every watch's line from the kernel: costly, so asked for.
            let count = std::env::var_os("WATCHES").is_some();
            if let Ok(d) = std::fs::read_dir("/proc/self/fdinfo")
                .map_err(drop)
                .and_then(|d| if count { Ok(d) } else { Err(()) })
            {
                for f in d.flatten() {
                    if let Ok(t) = std::fs::read_to_string(f.path()) {
                        w += t.matches("inotify wd:").count();
                    }
                }
            }
            eprintln!(
                "sample\trss {:.0} MiB\tanon {:.0} MiB\twatches {w}\t{:?}",
                mb(m.resident),
                mb(m.anon),
                e3.status()
            );
        });
    }
    println!("open_searchable\t{:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    println!(
        "tiny_problem\t{:?}\tuses_tiny {}",
        e.tiny_problem(),
        e.uses_tiny()
    );
    let c = cpu();
    let ok = wait_ready(&e);
    println!(
        "catch_up_to_ready\tok {ok}\t{:.2} s\tcpu {:.2} s",
        t.elapsed().as_secs_f64(),
        cpu() - c
    );
    // Whether the change journal answered (Windows) or the roots were walked, and why.
    if let Some(r) = e.catch_up_report() {
        println!(
            "catch_up\ttook {:.2} s\tjournal {}\twalked {:?}\trecords {}\trelisted {}\tnew_folders {}\tsame_as_file {}",
            r.took.as_secs_f64(),
            r.journal_roots.len(),
            r.walked_why.iter().map(|(_, w)| *w).collect::<Vec<_>>(),
            r.records,
            r.relisted,
            r.new_folders,
            r.same_as_file
        );
    }
    memline("ready");
    // What the process read from and wrote to the disk so far (the page cache's misses).
    if let Ok(io) = std::fs::read_to_string("/proc/self/io") {
        let get = |k: &str| {
            io.lines()
                .find_map(|l| l.strip_prefix(k))
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        println!(
            "io\tread {:.1} MiB\twritten {:.1} MiB\tread calls {}",
            mb(get("read_bytes:")),
            mb(get("write_bytes:")),
            get("syscr:")
        );
    }
    std::thread::sleep(Duration::from_secs(2));
    engine::trim_allocator();
    memline("idle");
    // For a heap profile of what the catch-up leaves: what is allocated now shows as leaked.
    if std::env::var_os("EXIT_AT_IDLE").is_some() {
        std::process::exit(0);
    }
    let pager = e.pager();
    for q in &a[3..] {
        for cold in [true, false] {
            if cold {
                if let Some(p) = &pager {
                    p.clear();
                }
                bench::drop_file_cache(&store).unwrap();
            }
            let t = Instant::now();
            let h = e.search(q, Sort::default()).unwrap();
            let rows = h.rows(0, 30);
            let first = t.elapsed();
            let qc = h.quick_count();
            let tq = t.elapsed();
            let n = h.count();
            let all = t.elapsed();
            println!(
                "q\t{q}\t{}\tfirst30 {:.2} ms\tquick {:.2} ms {:?}\tcount {:.2} ms = {n}\trows {}",
                if cold { "cold" } else { "warm" },
                first.as_secs_f64() * 1e3,
                tq.as_secs_f64() * 1e3,
                qc,
                all.as_secs_f64() * 1e3,
                rows.len()
            );
        }
    }
    memline("after_queries");
    if let Some(p) = &pager {
        println!("pager\t{:?}", p.stats());
    }
    if let Some(secs) = std::env::var("WAIT_REWRITE")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
    {
        let w = Instant::now();
        while e.tiny_rewrites() == 0 && w.elapsed().as_secs_f64() < secs {
            std::thread::sleep(Duration::from_millis(100));
        }
        println!(
            "rewrite\tdone {}\tafter {:.2} s (from start {:.2} s)",
            e.tiny_rewrites(),
            w.elapsed().as_secs_f64(),
            t.elapsed().as_secs_f64()
        );
    }
    e.shutdown();
}

testkit::global_allocator!();
