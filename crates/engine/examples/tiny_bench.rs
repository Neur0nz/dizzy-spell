//! The tiny profile at scale: write the tiny file of a saved index, then
//! time first screens, sorts and counts read cold through an 8 MiB page cache.
//!
//! ```text
//! cargo run --profile gate -p engine --example perf -- save <source> 20000000 <work>
//! cargo run --profile gate -p engine --example tiny_bench -- <work>/store <word>...
//! ```
//!
//! For each word and each of its first six characters (pasted: every prefix alone, cold) the
//! first screen is timed in name and path order, by size and date, newest or largest first, by
//! type and extension, and by marks when the store keeps the flags (`PERF_FLAGS=1 perf save`): a
//! query and its first 30 rows with their paths. The word `""` is no word: every entry. Then the
//! quick count (exact, or "at most") and the exact count. Cold: the pager's cache is cleared and
//! the file dropped from the operating system's cache (`testkit::bench::drop_file_cache`; on
//! Windows the pager reads unbuffered, so clearing it is what makes a read cold). Warm: the same
//! query again at once.
//!
//! Output: `word<TAB>len<TAB>what<TAB>cold ms<TAB>pages<TAB>warm ms<TAB>result`, then the
//! file and memory lines. Memory is `testkit::bench::mem`: `VmRSS`, `VmHWM` and `RssAnon` on
//! Linux; on Windows the working set, its peak and the private working set, under the same
//! line names. On Windows the file stays open during the queries, so dropping it from the
//! file cache purges nothing there (see `testkit::bench::drop_file_cache`): the pager's reads
//! are cold all the same (unbuffered handles, index-core's `source.rs`), any other read may not be.
//!
//! `CACHE_MB=<n>`: the page cache (default 8). `DISK_MODEL=<preset or spec>`: read through a
//! simulated device (docs/perf/device-model.md); with `,virtual` the first-screen lines end
//! with its modeled ms and the reads issued. `SIM_US=<n>`, the old form: every read waits n us.
//! `SCOPE=/a/b`: also time each whole word scoped to that folder, named by its path in the
//! index: `copy3/usr/lib`, or for an index built from `C:\Windows`,
//! `copy3/C:/Windows/System32` (`\` separates too; a leading separator is optional). Under
//! Git Bash on Windows give it without the leading `/`, or set `MSYS_NO_PATHCONV=1`: MSYS
//! rewrites a value that starts with `/` into a Windows path before the bench sees it.
//! `FILTERS_ONLY=1`: skip the prefixes; time only the whole words' tabs, filters and scope.
//! `RECENT_DAYS=<n>`: the date filter's span, modified in the last n days of the newest
//! entry's time (default 30).
//! `GRANT_MB=<n>`: what the write may hold besides the index (default `WRITE_GRANT`).
//! `OPEN_LIMIT_MB=<n>`: open the index for the write as the app does under that limit, rows
//! on disk and names compressed when they do not fit, instead of all of it in memory.
//! `REWRITE=<n>`: then put a new file beside the first `n` hits of the first word (each in its
//! folder, through the live layer) and write the file again from the file and those changes,
//! with the grant; prints its time, the peak growth over the open file, and checks that the
//! new file has the new entries. Use with `TINY_REUSE=1` so that the peak is the rewrite's.

use index_core::{
    Attr, AttrSet, Attrs, Budget, Fold, Labels, Order, Pager, RowQuery, SortKey, Store, Target,
    Tiny, TinyCount, TinyLive, ROOT,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use testkit::bench;

/// Labels as the app has for the types of files, and the extensions alone.
static TYPES: Labels = Labels {
    known: &[("rs", "Rust"), ("h", "C"), ("c", "C"), ("txt", "Text")],
    folder: "Folder",
    none: "File",
};
static EXTENSIONS: Labels = Labels {
    known: &[],
    folder: "",
    none: "",
};

fn mb(b: u64) -> String {
    format!("{:.1}", b as f64 / 1e6)
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.is_empty() {
        eprintln!("usage: tiny_bench <store dir> <word>...");
        std::process::exit(2);
    }
    engine::tune_allocator();
    let dir = PathBuf::from(&a[0]);
    let words: Vec<String> = a[1..].to_vec();
    let file = dir.parent().unwrap().join("tiny");
    let grant = std::env::var("GRANT_MB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(index_core::WRITE_GRANT, |m| m << 20);

    if std::env::var_os("TINY_REUSE").is_none() || !file.exists() {
        let rss0 = bench::mem().resident;
        // `OPEN_LIMIT_MB=<n>`: open the index as the app does before it writes the tiny file
        // under that limit (rows on disk, names compressed when they do not fit:
        // `limit::placement` of the tiny profile), instead of reading all of it into memory.
        let open_limit = std::env::var("OPEN_LIMIT_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|m| m << 20);
        let (_store, snap) = match open_limit {
            Some(limit) => {
                let mut o = index_core::StoreOptions::default();
                o.memory_limit = Some(limit);
                o.rows = index_core::RowPlace::Disk;
                o.names = index_core::NamePlace::Auto;
                let (store, snap) = Store::open(&dir, b"bench", o).expect("opens");
                (Some(store), snap)
            }
            None => (None, Store::open_read(&dir, b"bench").expect("opens")),
        };
        let rss1 = bench::mem().resident;
        let t = Instant::now();
        let w = Tiny::write_within(&snap, 1, b"bench", file.parent().unwrap(), "tiny", grant)
            .expect("writes");
        println!("write_s\t{:.1}", t.elapsed().as_secs_f64());
        println!("write_peak_hwm_mb\t{}", mb(bench::mem().peak));
        println!("open_full_rss_mb\t{}", mb(rss1.saturating_sub(rss0)));
        println!(
            "file_mb\t{}\trows\t{}\tfolders\t{}\tnames\t{}\tgrams\t{}",
            mb(w.bytes),
            w.rows,
            w.folders,
            w.names,
            w.grams
        );
        drop(snap);
    }

    let rss0 = bench::mem().anon;
    let cache_mb: u64 = std::env::var("CACHE_MB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let pager = Pager::new(Budget::new(Some(cache_mb << 20)));
    let t = Instant::now();
    if let Some(spec) = index_core::DeviceSpec::from_env().expect("DISK_MODEL or SIM_US") {
        pager.set_device(Some(spec));
        println!("device\t{spec}");
    }
    // The simulated device's time and the reads issued since the last call, for the `.io`
    // lines: 0 ms without a device.
    let io_mark = std::cell::Cell::new((0u64, 0u64));
    let io = || {
        let s = pager.stats();
        let (d0, r0) = io_mark.replace((s.device_ns, s.reads));
        format!("{:.2}\t{}", (s.device_ns - d0) as f64 / 1e6, s.reads - r0)
    };
    let tiny = Tiny::open(&file, &pager).expect("opens");
    println!("open_ms\t{:.2}", t.elapsed().as_secs_f64() * 1e3);
    println!("resident_kb\t{:.0}", tiny.resident_bytes() as f64 / 1e3);

    let cold = || {
        pager.clear();
        bench::drop_file_cache(&file).expect("drops the files from the file cache");
    };
    let orders = [
        // The app's default order.
        (
            "name",
            Order {
                key: SortKey::Name,
                descending: false,
            },
        ),
        ("path", Order::default()),
        (
            "size",
            Order {
                key: SortKey::Attr(Attr::Size),
                descending: true,
            },
        ),
        (
            "date",
            Order {
                key: SortKey::Attr(Attr::Modified),
                descending: true,
            },
        ),
        (
            "type",
            Order {
                key: SortKey::Label(&TYPES),
                descending: false,
            },
        ),
        (
            "ext",
            Order {
                key: SortKey::Label(&EXTENSIONS),
                descending: false,
            },
        ),
        (
            "marks",
            Order {
                key: SortKey::Flags,
                descending: true,
            },
        ),
    ];
    let orders = &orders[..orders.len() - usize::from(!tiny.attrs().contains(AttrSet::FLAGS))];
    println!("word\tlen\twhat\tcold_ms\tpages\twarm_ms\tresult\tmodel_cold_ms\treads");
    let prefixes = std::env::var_os("FILTERS_ONLY").is_none();
    for w in words.iter().filter(|_| prefixes) {
        let chars: Vec<char> = w.chars().collect();
        for len in chars.len().min(1)..=chars.len().min(6) {
            let text: String = chars[..len].iter().collect();
            let mut q = RowQuery::default();
            q.text = (len > 0).then_some(text.as_bytes());
            q.fold = Fold::Bare;
            q.limit = 30;
            // The first screen, as the engine asks for it: the count comes on its own.
            q.want_total = false;
            for &(what, order) in orders {
                q.order = order;
                let run = || {
                    let t = Instant::now();
                    let h = tiny.query(&q).expect("valid");
                    let e = tiny.entries(&h.rows);
                    (t.elapsed().as_secs_f64() * 1e3, e.len())
                };
                cold();
                let m0 = {
                    let s = pager.stats();
                    s.misses + s.swept
                };
                io();
                let (c, n) = run();
                let modeled = io();
                let pages = {
                    let s = pager.stats();
                    s.misses + s.swept
                } - m0;
                let (warm, _) = run();
                println!("{w}\t{len}\t{what}\t{c:.2}\t{pages}\t{warm:.2}\t{n}\t{modeled}");
            }
            let mut cq = q;
            cq.order = Order::default();
            cq.limit = 0;
            cq.want_total = true;
            cold();
            let m0 = {
                let s = pager.stats();
                s.misses + s.swept
            };
            let t = Instant::now();
            let quick = tiny.quick_count(&cq).expect("valid");
            let qc = t.elapsed().as_secs_f64() * 1e3;
            let qp = {
                let s = pager.stats();
                s.misses + s.swept
            } - m0;
            let quick = match quick {
                TinyCount::Exact(n) => format!("={n}"),
                TinyCount::AtMost(n) => format!("<={n}"),
            };
            println!("{w}\t{len}\tquick_count\t{qc:.2}\t{qp}\t-\t{quick}");
            cold();
            let m0 = {
                let s = pager.stats();
                s.misses + s.swept
            };
            let t = Instant::now();
            let n = tiny.query(&cq).expect("valid").total.unwrap();
            let ec = t.elapsed().as_secs_f64() * 1e3;
            let ep = {
                let s = pager.stats();
                s.misses + s.swept
            } - m0;
            let t = Instant::now();
            let _ = tiny.query(&cq).expect("valid");
            let ew = t.elapsed().as_secs_f64() * 1e3;
            println!("{w}\t{len}\tcount\t{ec:.2}\t{ep}\t{ew:.2}\t{n}");
        }
    }
    // Tabs, a size filter and a folder scope on each whole word, cold then warm.
    // `SCOPE=auto<n>`: the first `n` folders of the path of the first word's first hit.
    let scope: Option<u32> = std::env::var("SCOPE").ok().map(|p| {
        if let Some(n) = p.strip_prefix("auto") {
            let n: usize = n.parse().unwrap_or(2);
            let mut q = RowQuery::default();
            q.text = Some(words[0].as_bytes());
            q.limit = 1;
            let h = tiny.query(&q).expect("valid");
            let e = tiny.entries(&h.rows);
            let path = &e.first().expect("the first word has a hit").path;
            let parts: Vec<&[u8]> = path
                .iter()
                .take(n.min(path.len() - 1))
                .map(Vec::as_slice)
                .collect();
            println!("scope\t{}", String::from_utf8_lossy(&parts.join(&b'/')));
            return tiny.folder_by_path(&parts).expect("a folder");
        }
        scope_folder(&tiny, &p)
    });
    let docs: &[&[u8]] = &[b"pdf", b"doc", b"docx", b"txt"];
    let pics: &[&[u8]] = &[b"jpg", b"jpeg", b"png", b"gif"];
    let code: &[&[u8]] = &[b"rs", b"c", b"h", b"py", b"js"];
    let sets: [&[&[u8]]; 3] = [docs, pics, code];
    // The date filter: the last `RECENT_DAYS` before the newest entry's time.
    let newest = {
        let mut q = RowQuery::default();
        q.order = Order {
            key: SortKey::Attr(Attr::Modified),
            descending: true,
        };
        q.limit = 1;
        let h = tiny.query(&q).expect("valid");
        tiny.entries(&h.rows).first().map_or(0, |e| e.modified)
    };
    let days: i64 = std::env::var("RECENT_DAYS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let recent = (newest - days * 86_400, i64::MAX);
    for w in &words {
        let mut base = RowQuery::default();
        base.text = (!w.is_empty()).then_some(w.as_bytes());
        base.fold = Fold::Bare;
        base.limit = 30;
        // First screens: the count comes on its own (the `_count` cases).
        base.want_total = false;
        let mut cases: Vec<(&str, RowQuery)> = Vec::new();
        cases.push(("tabs", base));
        let mut q = base;
        q.size = Some((10 << 20, u64::MAX));
        // In tree order (`Order::default()`), as the first screens of the tabs.
        cases.push(("size>10mb", q));
        let name = Order {
            key: SortKey::Name,
            descending: false,
        };
        q.order = name;
        cases.push(("size>10mb_name", q));
        let mut d = base;
        d.modified = Some(recent);
        cases.push(("recent", d));
        d.order = name;
        cases.push(("recent_name", d));
        d.order = Order {
            key: SortKey::Label(&EXTENSIONS),
            descending: false,
        };
        cases.push(("recent_by_ext", d));
        q.order = Order {
            key: SortKey::Attr(Attr::Size),
            descending: true,
        };
        cases.push(("size>10mb_by_size", q));
        if let Some(f) = scope {
            let mut q = base;
            q.scope = Some(f);
            cases.push(("scoped", q));
            q.order = Order {
                key: SortKey::Attr(Attr::Size),
                descending: true,
            };
            cases.push(("scoped_by_size", q));
            let mut q = base;
            q.scope = Some(f);
            q.limit = 0;
            q.want_total = true;
            cases.push(("scoped_count", q));
        }
        let mut q = base;
        q.size = Some((10 << 20, u64::MAX));
        q.limit = 0;
        q.want_total = true;
        cases.push(("size>10mb_count", q));
        for (what, q) in cases {
            let run = || {
                let t = Instant::now();
                let r = if what == "tabs" {
                    match tiny.query_tabs(&q, &sets).expect("valid") {
                        Some(t) => format!("all={} dirs={} {:?}", t.all, t.folders, t.files),
                        None => "per tab".into(),
                    }
                } else {
                    let h = tiny.query(&q).expect("valid");
                    let e = tiny.entries(&h.rows);
                    format!("{} rows total={:?}", e.len(), h.total)
                };
                (t.elapsed().as_secs_f64() * 1e3, r)
            };
            cold();
            let m0 = {
                let s = pager.stats();
                s.misses + s.swept
            };
            let (c, r) = run();
            let pages = {
                let s = pager.stats();
                s.misses + s.swept
            } - m0;
            let (warm, _) = run();
            println!("{w}\t-\t{what}\t{c:.2}\t{pages}\t{warm:.2}\t{r}");
        }
    }
    println!(
        "rss_anon_mb_after_queries\t{}",
        mb(bench::mem().anon.saturating_sub(rss0))
    );
    println!("rss_anon_mb_total\t{}", mb(bench::mem().anon));
    println!("cache_pages\t{}", pager.stats().pages);
    let st = pager.stats();
    println!(
        "pager.reads\t{}\t{:.1} MB\tmax in flight {}\twasted {}\tdevice.model_ms {:.1}",
        st.reads,
        st.bytes as f64 / 1e6,
        st.max_in_flight,
        st.wasted,
        st.device_ns as f64 / 1e6
    );
    println!("damaged\t{}", tiny.damaged());

    let n: usize = std::env::var("REWRITE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if n > 0 && !words.is_empty() {
        let tiny = Arc::new(tiny);
        let mut q = RowQuery::default();
        q.text = Some(words[0].as_bytes());
        q.fold = Fold::Bare;
        q.limit = n;
        let hits = tiny.query(&q).expect("valid");
        let entries = tiny.entries(&hits.rows);
        let mut live = TinyLive::new(tiny.clone());
        let t = Instant::now();
        for (i, e) in entries.iter().enumerate() {
            let mut f = ROOT;
            let parent = &e.path[..e.path.len() - 1];
            if parent
                .iter()
                .all(|c| match live.find(f, c).and_then(|x| x.folder) {
                    Some(g) => {
                        f = g;
                        true
                    }
                    None => false,
                })
            {
                let name = format!("zz-bench-new-{i}.txt");
                let _ = live.put_folder_with(f, name.as_bytes(), 1, &Attrs::default());
            }
        }
        println!("rewrite_changes_ms\t{:.1}", t.elapsed().as_secs_f64() * 1e3);
        println!("rewrite_delta_kb\t{:.0}", live.held_bytes() as f64 / 1e3);
        let frozen = live.freeze();
        let hwm0 = bench::mem().peak;
        let rss0 = bench::mem().resident;
        let t = Instant::now();
        let w = frozen
            .write(2, file.parent().unwrap(), "tiny.re", grant)
            .expect("writes again");
        println!("rewrite_s\t{:.1}", t.elapsed().as_secs_f64());
        println!(
            "rewrite_peak_growth_mb\t{}",
            mb(bench::mem().peak.max(hwm0).saturating_sub(rss0))
        );
        println!("rewrite_rows\t{}\tfrom\t{}", w.rows, tiny.rows());
        let again = Tiny::open(&file.with_file_name("tiny.re"), &pager).expect("opens");
        let mut q = RowQuery::default();
        q.text = Some(b"zz-bench-new-");
        q.want_total = true;
        let found = again.query(&q).expect("valid").total.unwrap_or(0);
        println!("rewrite_found_new\t{found}");
    }
}

/// The components of a `SCOPE` path: separated by `/` or `\`, empty ones (a leading or doubled
/// separator) left out. `C:` stays a component, as the walker names a drive.
fn scope_components(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|c| !c.is_empty()).collect()
}

/// The folder of `tiny` at `path` (`scope_components`). Exits with what was found and what
/// was not when it is not a folder of the index.
fn scope_folder(tiny: &Tiny, path: &str) -> u32 {
    let parts: Vec<&[u8]> = scope_components(path)
        .into_iter()
        .map(str::as_bytes)
        .collect();
    if let Some(f) = tiny.folder_by_path(&parts) {
        println!("scope\t{}", String::from_utf8_lossy(&parts.join(&b'/')));
        return f;
    }
    let found = (0..parts.len())
        .take_while(|&n| tiny.folder_by_path(&parts[..=n]).is_some())
        .count();
    let above = match found {
        0 => "the index's root".to_string(),
        _ => format!("{:?}", String::from_utf8_lossy(&parts[..found].join(&b'/'))),
    };
    eprintln!(
        "SCOPE {path:?} is not a folder of the index: {above} holds no folder {:?}.",
        String::from_utf8_lossy(parts[found]),
    );
    // A drive where the index has `copy<k>` folders, or a list: MSYS's rewrite of `/a/b`.
    let drive = found == 0 && parts[0].len() == 2 && parts[0][1] == b':';
    if drive || path.contains(';') {
        eprintln!(
            "It looks rewritten into a Windows path by Git Bash (MSYS): give it without the \
             leading /, or set MSYS_NO_PATHCONV=1."
        );
    }
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;
    use index_core::{Base, BuildOptions, EntryInput, Snapshot, NO_PARENT};

    #[test]
    fn scope_components_take_either_separator() {
        assert_eq!(
            scope_components("/copy7/C:/Windows/System32"),
            ["copy7", "C:", "Windows", "System32"]
        );
        assert_eq!(
            scope_components("copy7\\C:\\Windows\\System32\\"),
            ["copy7", "C:", "Windows", "System32"]
        );
        assert_eq!(scope_components("//a//b"), ["a", "b"]);
    }

    /// The tree `perf save` makes from a walk of `C:\Windows`: `copy<k>/C:/Windows/...`, with
    /// the same names in other cases elsewhere. Every folder is found from its scope path.
    #[test]
    fn a_windows_shaped_scope_is_found() {
        let names: &[(&str, u32)] = &[
            ("copy0", NO_PARENT),
            ("C:", 0),
            ("Windows", 1),
            ("System32", 2),
            ("DriverStore", 3),
            ("FileRepository", 4),
            ("WinSxS", 2),
            ("system32", 6),
            ("driverstore", 7),
            ("copy1", NO_PARENT),
            ("C:", 9),
            ("Windows", 10),
            ("System32", 11),
            ("DriverStore", 12),
            ("FileRepository", 13),
            // C:\Windows holds lowercase folders as well, which come before `System32` in
            // name order: the Windows run found `copy0/C:/Windows/assembly/GAC_32`.
            ("addins", 2),
            ("assembly", 2),
            ("GAC_32", 16),
            ("servicing", 2),
            ("SysWOW64", 2),
            ("tracing", 2),
        ];
        let entries: Vec<EntryInput> = names
            .iter()
            .map(|&(name, parent)| EntryInput {
                parent,
                name: name.as_bytes(),
                is_dir: true,
                size: 0,
                modified: 1_700_000_000,
            })
            .collect();
        let base = Base::build(&entries, &BuildOptions::default()).expect("builds");
        let snap = Snapshot::new(std::sync::Arc::new(base));
        let bytes = Tiny::write_to_vec(&snap, 1).expect("writes");
        let pager = Pager::new(Budget::new(Some(1 << 20)));
        let tiny = Tiny::from_bytes(bytes, &pager).expect("opens");
        for path in [
            "/copy1/C:/Windows/System32/DriverStore/FileRepository",
            "copy0\\C:\\Windows\\WinSxS\\system32\\driverstore",
            "copy0/C:/Windows",
            "/copy0/C:/Windows/System32/DriverStore/FileRepository",
            "copy0/C:/Windows/assembly/GAC_32",
            "copy0/C:/Windows/SysWOW64",
        ] {
            let parts: Vec<&[u8]> = scope_components(path)
                .into_iter()
                .map(str::as_bytes)
                .collect();
            assert!(tiny.folder_by_path(&parts).is_some(), "{path}");
        }
        let parts: Vec<&[u8]> = scope_components("/copy1/System32")
            .into_iter()
            .map(str::as_bytes)
            .collect();
        assert!(tiny.folder_by_path(&parts).is_none());
    }
}

testkit::global_allocator!();
