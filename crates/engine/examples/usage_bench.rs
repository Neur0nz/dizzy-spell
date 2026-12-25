//! Wall-clock cost of the usage ranking over a synthetic index and history: top hits per
//! keystroke (with items picked for abbreviations such as `rprt`, which make similar names top
//! hits), the similar section beside them, the first view's suggestions, a folder jump,
//! recording a use, and reading a history file at the size compaction keeps it under.
//!
//!   cargo run --release -p engine --example usage_bench -- [entries] [used items] [events]
//!
//! Defaults: 1M entries, 3,000 used items, 50,000 events over 180 days. A tenth of the
//! entries changed in the last week, so the recent-files candidates are exercised. Paths are
//! at most 12 components deep, as in a home folder. Times are
//! the best of 5 runs; compare builds on one machine, not machines.

use engine::{Engine, Sort, SortBy, Use};
use index_core::{Base, BuildOptions, EntryInput, NO_PARENT};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use testkit::Rng;

const STEMS: &[&str] = &[
    "report", "config", "index", "main", "readme", "photo", "invoice", "notes", "backup", "data",
    "test", "build", "draft", "music", "video", "lib", "module", "settings", "cache", "log",
    "holiday", "scan", "summary", "budget", "thesis", "chapter", "assets", "widget", "parser",
    "server",
];
const EXTS: &[&str] = &[
    "txt", "rs", "json", "jpg", "pdf", "md", "log", "dll", "png", "toml", "docx", "py", "js",
    "mp3", "zip", "html",
];

struct E {
    parent: u32,
    name: Vec<u8>,
    is_dir: bool,
    size: u64,
    modified: i64,
}

fn corpus(n: usize, now: i64) -> Vec<E> {
    let mut r = Rng(0x2545_F491_4F6C_DD1D);
    let mut out: Vec<E> = Vec::with_capacity(n);
    let mut folders: Vec<u32> = Vec::new();
    let mut taken: std::collections::HashSet<(u32, Vec<u8>)> = Default::default();
    let mut depth: Vec<u8> = Vec::with_capacity(n);
    while out.len() < n {
        let mut parent = if folders.is_empty() || r.below(200) == 0 {
            NO_PARENT
        } else {
            let back = (r.below(64) * r.below(64) / 64) as usize;
            folders[folders.len() - 1 - back.min(folders.len() - 1)]
        };
        // Paths about as deep as a home folder's: at most 12 components.
        let mut tries = 0;
        while parent != NO_PARENT && depth[parent as usize] >= 11 {
            tries += 1;
            parent = if tries > 8 {
                NO_PARENT
            } else {
                folders[r.below(folders.len() as u64) as usize]
            };
        }
        let is_dir = r.below(12) == 0;
        let mut name = STEMS[r.below(STEMS.len() as u64) as usize]
            .as_bytes()
            .to_vec();
        if r.below(2) == 0 {
            name.push(b'_');
            name.extend_from_slice(STEMS[r.below(STEMS.len() as u64) as usize].as_bytes());
        }
        if r.below(3) != 0 {
            name.extend_from_slice(format!("_{}", r.below(50_000)).as_bytes());
        }
        if !is_dir {
            name.push(b'.');
            name.extend_from_slice(EXTS[r.below(EXTS.len() as u64) as usize].as_bytes());
        }
        if !taken.insert((parent, name.to_ascii_lowercase())) {
            continue;
        }
        if is_dir {
            folders.push(out.len() as u32);
        }
        depth.push(if parent == NO_PARENT {
            1
        } else {
            depth[parent as usize] + 1
        });
        let age = if r.below(10) == 0 {
            r.below(7 * 86_400)
        } else {
            r.below(400 * 86_400)
        };
        out.push(E {
            parent,
            name,
            is_dir,
            size: if is_dir { 0 } else { r.below(1 << 24) },
            modified: now - age as i64,
        });
    }
    out
}

fn best<T>(repeats: usize, mut f: impl FnMut() -> T) -> Duration {
    (0..repeats)
        .map(|_| {
            let t = Instant::now();
            std::hint::black_box(f());
            t.elapsed()
        })
        .min()
        .unwrap()
}

fn ms(d: Duration) -> String {
    format!("{:9.3}", d.as_secs_f64() * 1e3)
}

const QUERIES: &[&str] = &[
    "r",
    "re",
    "rep",
    "report",
    "report b",
    "budget",
    "notes 2",
    "zzqq",
    "report type:doc",
    // Abbreviations picked before: similar names among the top hits.
    "rpr",
    "rprt",
    "cnfg",
    "bdgt type:doc",
];

/// The consonant skeleton of a word, as people abbreviate: `report` to `rprt`.
fn skeleton(w: &str) -> String {
    let mut out = String::new();
    for (i, c) in w.chars().enumerate() {
        if i == 0 || !"aeiou".contains(c) && !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

fn main() {
    let mut args = std::env::args().skip(1);
    let n: usize = args
        .next()
        .map_or(1_000_000, |a| a.parse().expect("entries"));
    let used: usize = args
        .next()
        .map_or(3_000, |a| a.parse().expect("used items"));
    let events: usize = args.next().map_or(50_000, |a| a.parse().expect("events"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let t = Instant::now();
    let es = corpus(n, now);
    let inputs: Vec<EntryInput<'_>> = es
        .iter()
        .map(|e| EntryInput {
            parent: e.parent,
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    let base = Base::build(&inputs, &BuildOptions::default()).expect("the corpus builds");
    drop(inputs);
    drop(es);
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let _feed = engine.install(base);
    eprintln!("built {n} entries in {:.2} s", t.elapsed().as_secs_f64());

    // Used items: rows spread over the stems, files and folders.
    let sort = Sort {
        by: SortBy::Name,
        descending: false,
    };
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut pool: Vec<(PathBuf, String)> = Vec::new();
    for stem in STEMS {
        let h = engine.search(stem, sort).unwrap();
        let total = h.count();
        for _ in 0..(used / STEMS.len()).max(1) {
            let at = r.below(total.max(1) as u64) as usize;
            if let Some(row) = h.rows(at, 1).pop() {
                pool.push((row.path, stem[..3].to_string()));
            }
        }
    }
    let mean_len = pool.iter().map(|p| p.0.as_os_str().len()).sum::<usize>() / pool.len().max(1);
    let mean_depth =
        pool.iter().map(|p| p.0.components().count()).sum::<usize>() / pool.len().max(1);
    eprintln!("used paths: mean {mean_len} bytes, {mean_depth} components");
    // Uses with a Zipf-like skew, over 180 days, half with typed text.
    let dir = std::env::temp_dir().join(format!("dizzy-usage-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("usage.tsv");
    engine.attach_history(file.clone());
    let t = Instant::now();
    let mut seeds = Vec::with_capacity(events);
    for i in 0..events {
        let k = ((pool.len() as f64) * (r.below(1_000_000) as f64 / 1e6).powi(3)) as usize;
        let at = now - 180 * 86_400 + (i as i64 * 180 * 86_400) / events as i64;
        seeds.push((pool[k.min(pool.len() - 1)].0.clone(), at, 1.0f32));
    }
    engine.import_uses(&seeds);
    // And typed picks, recorded one at a time as the window does.
    let record = best(1, || {
        for (p, text) in pool.iter().take(200) {
            engine.record_use(p, Use::Open, text);
        }
    }) / 200;
    // Picks from the similar section, typed as abbreviations.
    for (p, _) in pool.iter().skip(200).take(200) {
        let name = p.file_name().unwrap().to_string_lossy();
        let stem = STEMS.iter().find(|s| name.starts_with(*s)).unwrap();
        engine.record_use(p, Use::Open, &skeleton(stem));
    }
    eprintln!(
        "history: {} items, {events} events, written in {:.2} s",
        pool.len(),
        t.elapsed().as_secs_f64()
    );

    println!(
        "{:<18} {:>10} {:>10} {:>10} {:>8} {:>10} {:>8}   (ms, best of 5)",
        "query", "matches", "page", "top hits", "similar", "similar", "rows"
    );
    for q in QUERIES {
        let h = engine.search(q, sort).unwrap();
        let total = h.count();
        let page = best(5, || engine.search(q, sort).unwrap().rows(0, 100));
        let top = best(5, || engine.top_hits(&h, 5));
        let similar_top = engine
            .top_hits(&h, 5)
            .iter()
            .filter(|t| t.why.similar.is_some())
            .count();
        let similar = best(5, || engine.similar(&h, engine::SIMILAR_ROWS));
        let similar_rows = engine.similar(&h, engine::SIMILAR_ROWS).len();
        println!(
            "{:<18} {:>10} {} {} {:>8} {} {:>8}",
            format!("{q:?}"),
            total,
            ms(page),
            ms(top),
            similar_top,
            ms(similar),
            similar_rows
        );
    }
    let suggest = best(5, || engine.suggestions(12));
    let jump = best(5, || engine.jump_candidates(&["rep".into()], None));
    let replay = best(1, || engine.replay_history());
    println!("suggestions(12)     {}", ms(suggest));
    println!("jump \"rep\"          {}", ms(jump));
    println!("record one use      {}", ms(record));
    println!("replay whole log    {}", ms(replay));
    let read = best(5, || {
        let e = Engine::new(Vec::new());
        e.attach_history(file.clone());
        e.used_items().len()
    });
    println!(
        "read the log ({:.1} MB) {}",
        std::fs::metadata(&file).unwrap().len() as f64 / 1e6,
        ms(read)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

testkit::global_allocator!();
