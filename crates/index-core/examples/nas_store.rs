//! A synthetic NAS-like index at hundreds of millions of entries, built the way a first crawl
//! builds it (chunked and spilling to disk) and saved as a store, to measure at
//! that scale: the aim is 200M files in 1 GB.
//!
//! ```text
//! cargo run --profile gate -p index-core --example nas_store -- <entries> <work> <vocab.src>... \
//!     [limit <MiB>] [spill <MiB>] [packed] [raw-build] [tiny]
//! ```
//!
//! With `tiny`, no stage is built and no store is saved: the first index is written straight
//! into `<work>/tiny` (`FirstIndex::write_tiny`) with a quarter of `limit` as its grant, and
//! the peak is printed after the crawl and after the write.
//!
//! Names come from a NAS-like generator (photos 20%, documents 14%,
//! music 7%, video 4%, source trees 20%, hash-like 15%, logs and sequences 20%), its words
//! drawn by frequency from the letters runs of the vocabulary files (the perf corpora's .src
//! files). The tree is generated as a crawl lists it, folder by folder: 1 to 32 children, an
//! eighth of them folders, and most files in a folder of one category. Sizes are log-uniform
//! up to 16 GiB, times random over 2005-2026.
//!
//! Runs with the app's allocator settings (`testkit::bench::tune_like_app`); `BENCH_MALLOC=default`
//! keeps glibc's own.
//! `RSS_TRACE=<file>` writes resident memory, the heap and the memory cgroup's anonymous and file
//! bytes every 100 ms; `DIZZY_PHASES=trace` prints when each step of the write started and ended on
//! stderr, and what each step cost at the end (`index_core::phases`).
//! `MEM_TRACE=<file>` writes commit, page faults and resident size every 10 ms, which
//! `scripts/save_steps.py <file> <stderr>` turns into each save step's lines. `end.faults` and
//! `end.commit` close the output: the faults and the most commit of the whole run.
//!
//! After the crawl: `crawl.faults`, the page faults so far (minor and major on Linux, where
//! nearly all are minor; `PageFaultCount` on Windows); `crawl.commit`, the most memory asked
//! for so far (the peak commit charge on Windows; on Linux the highest `VmData` sampled every
//! 10 ms, since Linux keeps no peak of it); and on Linux `crawl.vmdata`, `VmData` as the crawl
//! ends. With `keep-stages`, `shown.commit`: the commit (`VmData` on Linux, private bytes on
//! Windows) just after the last stage replaced the one before, the most after any stage, and
//! resident memory then.
//!
//! The first index spills past `spill` MiB (default 256) into `<work>/spill` (`SPILL_DIR`); stages are dropped
//! before the next is built, as `perf crawl` does. The base is saved in `<work>/store` under the
//! identity `bench` with `limit` (default 1024 MiB) as the memory limit and rows and names
//! placed by `Auto`, so `Store::create` compresses the names when they would not fit. Open it
//! with `paged_bench <work>/store auto <limit>`.

use index_core::{
    Budget, BuildOptions, FirstIndex, FolderId, NamePlace, Pager, RowPlace, Store, StoreOptions,
    ROOT,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// `VmRSS:` or `VmHWM:` in bytes, from `testkit::bench::mem` (Linux and Windows).
fn status_kb(field: &str) -> u64 {
    let m = testkit::bench::mem();
    if field == "VmHWM:" {
        m.peak
    } else {
        m.resident
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
extern "C" {
    fn malloc_trim(pad: usize) -> i32;
}

/// Give freed memory back to the system, so that resident size shows what is still held.
fn trim() {
    // SAFETY: glibc's malloc_trim takes no pointers and only releases free memory.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        malloc_trim(0);
    }
}

/// The most the memory cgroup held, sampled every 100 ms: anonymous, file (the page cache of
/// the spill, scratch and store files the run writes), and both at once.
static CG_ANON_PEAK: AtomicU64 = AtomicU64::new(0);
static CG_FILE_PEAK: AtomicU64 = AtomicU64::new(0);
static CG_PEAK: AtomicU64 = AtomicU64::new(0);
/// The highest `VmData` sampled so far (Linux, which keeps no peak of it).
static COMMIT_PEAK: AtomicU64 = AtomicU64::new(0);

/// `crawl.faults`, `crawl.commit` and, on Linux, `crawl.vmdata`: see the module comment.
fn crawl_lines() {
    let m = testkit::bench::mem();
    println!("crawl.faults\t{}", m.faults);
    let commit = m
        .commit_peak
        .max(COMMIT_PEAK.load(Ordering::Relaxed))
        .max(m.commit);
    println!("crawl.commit\t{:.1}\tMB", commit as f64 / 1e6);
    if cfg!(target_os = "linux") {
        println!("crawl.vmdata\t{:.1}\tMB", m.commit as f64 / 1e6);
    }
}

/// `end.faults` and `end.commit`: as `crawl_lines`, over the whole run so far.
fn end_lines() {
    let m = testkit::bench::mem();
    println!("end.faults\t{}", m.faults);
    let commit = m
        .commit_peak
        .max(COMMIT_PEAK.load(Ordering::Relaxed))
        .max(m.commit);
    println!("end.commit\t{:.1}\tMB", commit as f64 / 1e6);
}

/// `cgroup.anon_peak`, `cgroup.file_peak` and `cgroup.peak`, when the run is in a memory cgroup
/// (`scripts/memlimit.py`). The file pages are the build's real footprint beside its resident
/// size: the kernel can drop them, but a cap on the cgroup counts them.
fn cgroup_lines() {
    let peak = CG_PEAK.load(Ordering::Relaxed);
    if peak == 0 {
        return;
    }
    for (name, v) in [
        ("anon_peak", CG_ANON_PEAK.load(Ordering::Relaxed)),
        ("file_peak", CG_FILE_PEAK.load(Ordering::Relaxed)),
        ("peak", peak),
    ] {
        println!("cgroup.{name}\t{:.1}\tMB", v as f64 / 1e6);
    }
}

/// The anonymous and file bytes charged to this process's memory cgroup (v1 `rss` and
/// `cache`, v2 `anon` and `file`); zeros where there is none to read.
fn cgroup_stat() -> (u64, u64) {
    let Ok(groups) = std::fs::read_to_string("/proc/self/cgroup") else {
        return (0, 0);
    };
    for line in groups.lines() {
        let mut it = line.splitn(3, ':');
        let (_, ctrl, path) = (it.next(), it.next().unwrap_or(""), it.next().unwrap_or(""));
        let file = if ctrl.split(',').any(|c| c == "memory") {
            format!("/sys/fs/cgroup/memory{path}/memory.stat")
        } else if ctrl.is_empty() {
            format!("/sys/fs/cgroup{path}/memory.stat")
        } else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(&file) else {
            continue;
        };
        let get = |k: &str| {
            stat.lines()
                .find_map(|l| l.strip_prefix(k).and_then(|v| v.trim().parse::<u64>().ok()))
                .unwrap_or(0)
        };
        return if ctrl.is_empty() {
            (get("anon "), get("file "))
        } else {
            (get("rss "), get("cache "))
        };
    }
    (0, 0)
}

struct Rng(pub u64);
impl Rng {
    #[inline]
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    #[inline]
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len() as u64) as usize]
    }
}

struct Vocab {
    buf: Vec<u8>,
    occ: Vec<(u32, u8)>,
}

fn vocab(paths: &[String]) -> Vocab {
    let mut buf = Vec::new();
    let mut occ = Vec::new();
    let mut index: std::collections::HashMap<Vec<u8>, (u32, u8)> = Default::default();
    for p in paths {
        let raw = std::fs::read(p).unwrap();
        for name in raw.split(|&b| b == 0) {
            for tok in name.split(|b| !b.is_ascii_alphabetic()) {
                if tok.len() < 2 || tok.len() > 16 {
                    continue;
                }
                let e = index.entry(tok.to_vec()).or_insert_with(|| {
                    let s = buf.len() as u32;
                    buf.extend_from_slice(tok);
                    (s, tok.len() as u8)
                });
                occ.push(*e);
            }
        }
    }
    eprintln!(
        "vocab: {} distinct tokens, {} occurrences",
        index.len(),
        occ.len()
    );
    Vocab { buf, occ }
}

struct G<'a> {
    cat: Option<u64>,
    r: Rng,
    v: &'a Vocab,
    n: Vec<u8>,
}

const HEX: &[u8] = b"0123456789abcdef";
const B62: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

impl<'a> G<'a> {
    fn word(&mut self) -> &'a [u8] {
        let (s, l) = *self.r.pick(&self.v.occ);
        &self.v.buf[s as usize..s as usize + l as usize]
    }
    fn push_word(&mut self, case: u8) {
        let w = self.word();
        for (i, &b) in w.iter().enumerate() {
            let b = match case {
                0 => b.to_ascii_lowercase(),
                1 if i == 0 => b.to_ascii_uppercase(),
                1 => b.to_ascii_lowercase(),
                2 => b.to_ascii_uppercase(),
                _ => b,
            };
            self.n.push(b);
        }
    }
    fn s(&mut self, x: &str) {
        self.n.extend_from_slice(x.as_bytes());
    }
    fn num(&mut self, v: u64, width: usize) {
        let s = format!("{v:0width$}");
        self.n.extend_from_slice(s.as_bytes());
    }
    fn hex(&mut self, k: usize) {
        for _ in 0..k {
            let c = HEX[self.r.below(16) as usize];
            self.n.push(c);
        }
    }
    fn b62(&mut self, k: usize) {
        for _ in 0..k {
            let c = B62[self.r.below(62) as usize];
            self.n.push(c);
        }
    }
    fn uuid(&mut self) {
        self.hex(8);
        self.s("-");
        self.hex(4);
        self.s("-");
        self.hex(4);
        self.s("-");
        self.hex(4);
        self.s("-");
        self.hex(12);
    }
    fn date(&mut self, sep: &str) -> (u64, u64, u64) {
        let y = 2005 + self.r.below(22);
        let m = 1 + self.r.below(12);
        let d = 1 + self.r.below(28);
        self.num(y, 4);
        self.s(sep);
        self.num(m, 2);
        self.s(sep);
        self.num(d, 2);
        (y, m, d)
    }
    fn time(&mut self, sep: &str) {
        let h = self.r.below(24);
        let m = self.r.below(60);
        let s = self.r.below(60);
        self.num(h, 2);
        self.s(sep);
        self.num(m, 2);
        self.s(sep);
        self.num(s, 2);
    }
    fn ext(&mut self, list: &[&str]) {
        let e = *self.r.pick(list);
        self.s(e);
    }
    fn words(&mut self, k: usize, sep: &str, case: u8) {
        for i in 0..k {
            if i > 0 {
                self.s(sep);
            }
            self.push_word(case);
        }
    }

    fn photo(&mut self) {
        match self.r.below(8) {
            0 | 1 => {
                let p = *self
                    .r
                    .pick(&["IMG_", "DSC_", "DSC0", "P", "DSCN", "_MG_", "GOPR", "MVI_"]);
                self.s(p);
                let v = self.r.below(10000);
                self.num(v, 4);
                if self.r.below(4) == 0 {
                    let t = *self
                        .r
                        .pick(&[" (1)", " (2)", "-edited", "_1", " copy", "-2", "~2"]);
                    self.s(t);
                }
                self.ext(&[
                    ".JPG", ".JPG", ".jpg", ".CR2", ".NEF", ".MOV", ".HEIC", ".ARW", ".xmp",
                    ".AAE", ".PNG", ".MP4",
                ]);
            }
            2 | 3 => {
                let p = *self.r.pick(&[
                    "IMG_",
                    "VID_",
                    "",
                    "PXL_",
                    "Screenshot_",
                    "IMG-",
                    "signal-",
                    "WhatsApp Image ",
                ]);
                self.s(p);
                self.date("");
                self.s("_");
                self.time("");
                if p == "PXL_" {
                    let v = self.r.below(1000);
                    self.num(v, 3);
                }
                if p == "IMG-" {
                    self.s("-WA");
                    let v = self.r.below(10000);
                    self.num(v, 4);
                }
                self.ext(&[".jpg", ".jpg", ".mp4", ".png", ".heic", ".dng", ".jpeg"]);
            }
            4 => {
                self.s("Screenshot ");
                self.date("-");
                self.s(" at ");
                self.time(".");
                self.ext(&[".png", ".png", ".jpg"]);
            }
            5 => {
                self.date("-");
                self.s(" ");
                self.time(".");
                self.ext(&[".jpg", ".mov", ".heic"]);
            }
            _ => {
                // event folders' renamed photos: "Word Word 2019 123.jpg"
                let k = 1 + self.r.below(3) as usize;
                self.words(k, " ", 1);
                self.s(" ");
                let y = 2005 + self.r.below(22);
                self.num(y, 4);
                self.s(" ");
                let v = self.r.below(1000);
                self.num(v, 3);
                self.ext(&[".jpg", ".JPG", ".jpeg"]);
            }
        }
    }

    fn document(&mut self) {
        let k = 1 + self.r.below(5) as usize;
        let sep = *self.r.pick(&[" ", " ", "_", "-", "", "."]);
        let case = self.r.below(4) as u8;
        self.words(k, sep, if sep.is_empty() { 1 } else { case });
        match self.r.below(10) {
            0 => {
                let t = *self.r.pick(&[
                    " v2", " v3", "_final", "_FINAL", " (1)", " - Copy", "_old", "_draft", " rev",
                    "_signed", " (2)",
                ]);
                self.s(t);
            }
            1 | 2 => {
                self.s(sep);
                let a0 = *self.r.pick(&["-", "", "_", "."]);
                self.date(a0);
            }
            3 => {
                self.s(" ");
                let y = 1995 + self.r.below(32);
                self.num(y, 4);
            }
            4 => {
                self.s(sep);
                let v = self.r.below(1000);
                let a0 = self.r.below(3);
                self.num(v, 1 + a0 as usize);
            }
            _ => {}
        }
        self.ext(&[
            ".pdf", ".pdf", ".pdf", ".docx", ".docx", ".xlsx", ".txt", ".pptx", ".doc", ".xls",
            ".odt", ".md", ".csv", ".html", ".eml", ".msg", ".rtf", ".zip", ".pages", ".key",
            ".numbers", ".psd", ".ai", ".indd", ".dwg", ".svg",
        ]);
    }

    fn music(&mut self) {
        if self.r.below(2) == 0 {
            let v = 1 + self.r.below(24);
            self.num(v, 2);
            let a0 = *self.r.pick(&[" - ", " ", ". ", "-", "_"]);
            self.s(a0);
        } else {
            let k = 1 + self.r.below(3) as usize;
            self.words(k, " ", 1);
            self.s(" - ");
        }
        let k = 1 + self.r.below(5) as usize;
        self.words(k, " ", 1);
        if self.r.below(8) == 0 {
            let a0 = *self.r.pick(&[
                " (Live)",
                " (Remastered)",
                " (Acoustic)",
                " [Remix]",
                " (Demo)",
            ]);
            self.s(a0);
        }
        self.ext(&[
            ".mp3", ".mp3", ".flac", ".m4a", ".ogg", ".wav", ".lrc", ".cue", ".log",
        ]);
    }

    fn video(&mut self) {
        let k = 1 + self.r.below(4) as usize;
        if self.r.below(2) == 0 {
            self.words(k, ".", 1);
            self.s(".S");
            let s = 1 + self.r.below(15);
            self.num(s, 2);
            self.s("E");
            let e = 1 + self.r.below(24);
            self.num(e, 2);
            let a0 = *self.r.pick(&[
                ".1080p.WEB-DL.x264",
                ".720p.HDTV.x264",
                ".2160p.WEB.h265",
                ".1080p.BluRay.x264",
                "",
            ]);
            self.s(a0);
            if self.r.below(2) == 0 {
                self.s("-");
                self.push_word(2);
            }
        } else {
            self.words(k, " ", 1);
            self.s(" (");
            let y = 1950 + self.r.below(77);
            self.num(y, 4);
            self.s(")");
        }
        self.ext(&[
            ".mkv",
            ".mkv",
            ".mp4",
            ".avi",
            ".srt",
            ".nfo",
            ".en.srt",
            "-thumb.jpg",
            ".m4v",
        ]);
    }

    fn dev(&mut self) {
        match self.r.below(6) {
            0 | 1 => {
                let k = 1 + self.r.below(3) as usize;
                if self.r.below(4) == 0 {
                    self.s("test_");
                }
                self.words(k, "_", 0);
                self.ext(&[
                    ".py",
                    ".c",
                    ".h",
                    ".o",
                    ".go",
                    ".rs",
                    ".rb",
                    ".pyc",
                    ".cpython-311.pyc",
                    ".d",
                    ".so",
                    ".cc",
                    ".hpp",
                    ".sh",
                    ".yaml",
                ]);
            }
            2 | 3 => {
                let k = 1 + self.r.below(4) as usize;
                self.words(k, "", 1);
                if self.r.below(5) == 0 {
                    self.s("$");
                    self.push_word(1);
                }
                self.ext(&[
                    ".java",
                    ".class",
                    ".cs",
                    ".ts",
                    ".tsx",
                    ".swift",
                    ".kt",
                    ".dll",
                    ".xaml",
                    ".resx",
                    ".Designer.cs",
                    ".test.ts",
                    ".spec.js",
                ]);
            }
            4 => {
                let k = 1 + self.r.below(3) as usize;
                self.words(k, "-", 0);
                self.ext(&[
                    ".js", ".min.js", ".js.map", ".d.ts", ".json", ".css", ".scss", ".mjs", ".cjs",
                    ".vue", ".svelte", ".md",
                ]);
            }
            _ => {
                let k = 1 + self.r.below(2) as usize;
                let a0 = *self.r.pick(&["_", "-", ""]);
                self.words(k, a0, 0);
                let v = self.r.below(100);
                self.num(v, 1);
                self.ext(&[
                    ".png", ".svg", ".o", ".js", ".txt", ".json", ".xml", ".html",
                ]);
            }
        }
    }

    fn hashy(&mut self) {
        match self.r.below(6) {
            0 => self.hex(38),
            1 => {
                self.hex(64);
                self.ext(&["", "", ".blob", ".jpg", ".chunk"]);
            }
            2 | 3 => {
                self.uuid();
                self.ext(&["", ".jpg", ".json", ".tmp", ".dat", ".lock", ".png"]);
            }
            4 => {
                self.hex(32);
                self.ext(&["", ".jpg", ".thumb", ".cache", ".0", ".png"]);
            }
            _ => {
                let k = 16 + self.r.below(12) as usize;
                self.b62(k);
                self.ext(&["", ".tmp", ".partial", ".jpg"]);
            }
        }
    }

    fn sequence(&mut self) {
        match self.r.below(7) {
            0 => {
                let a0 = self.r.below(2);
                let a1 = *self.r.pick(&["-", "_", "."]);
                self.words(1 + a0 as usize, a1, 0);
                let a0 = *self.r.pick(&["-", "_", "."]);
                self.s(a0);
                let a0 = *self.r.pick(&["-", ""]);
                self.date(a0);
                self.ext(&[
                    ".log", ".log.gz", ".txt", ".csv", ".json", ".bak", ".sql.gz", ".tar.gz",
                    ".zip",
                ]);
            }
            1 => {
                self.words(1, "", 0);
                self.s(".log.");
                let v = 1 + self.r.below(60);
                self.num(v, 1);
                self.ext(&["", ".gz", ".bz2"]);
            }
            2 => {
                let a0 = self.r.below(2);
                self.words(1 + a0 as usize, "_", 0);
                self.s("_");
                self.date("");
                self.s("_");
                let h = self.r.below(24);
                self.num(h, 2);
                let m = self.r.below(60);
                self.num(m, 2);
                self.ext(&[
                    ".tar", ".tar.gz", ".bak", ".vbk", ".vib", ".sql", ".7z", ".zip", ".img",
                ]);
            }
            3 => {
                let a0 = *self.r.pick(&[
                    "frame_", "frame", "img", "tile_", "shot", "render_", "scan", "page_",
                ]);
                self.s(a0);
                let v = self.r.below(1_000_000);
                self.num(v, 6);
                self.ext(&[".png", ".exr", ".jpg", ".tif", ".dpx", ".tga"]);
            }
            4 => {
                self.s("part-");
                let v = self.r.below(100_000);
                self.num(v, 5);
                self.s("-");
                self.uuid();
                self.ext(&[
                    "-c000.snappy.parquet",
                    ".c000.snappy.parquet",
                    ".parquet",
                    ".avro",
                    ".orc",
                ]);
            }
            5 => {
                self.words(1, "", 0);
                let a0 = *self.r.pick(&["_", "-", ""]);
                self.s(a0);
                let v = self.r.below(100_000);
                let a0 = self.r.below(6);
                self.num(v, 1 + a0 as usize);
                self.ext(&[
                    ".dat", ".bin", ".idx", ".chunk", ".pack", ".ts", ".m4s", ".mp3", ".wav",
                ]);
            }
            _ => {
                let a0 = *self.r.pick(&["chunk_", "seg", "blk_", "data", "vol"]);
                self.s(a0);
                self.hex(8);
                self.ext(&[".bin", ".dat", "", ".ts"]);
            }
        }
    }

    fn one(&mut self) {
        self.n.clear();
        // shares of generated names (percent)
        let c = self.r.below(100);
        let c = match self.cat {
            Some(0) => 0,
            Some(1) => 20,
            Some(2) => 34,
            Some(3) => 41,
            Some(4) => 45,
            Some(5) => 65,
            Some(6) => 80,
            _ => c,
        };
        match c {
            0..=19 => self.photo(),
            20..=33 => self.document(),
            34..=40 => self.music(),
            41..=44 => self.video(),
            45..=64 => self.dev(),
            65..=79 => self.hashy(),
            _ => self.sequence(),
        }
        // never empty, never SEP
        if self.n.is_empty() {
            self.n.push(b'x');
        }
    }
}

const FOLDER_WORDS: [&str; 16] = [
    "Photos",
    "Documents",
    "Music",
    "Videos",
    "src",
    "backup",
    "Camera",
    "Downloads",
    "projects",
    "archive",
    "logs",
    "Scans",
    "Work",
    "shared",
    "old",
    "misc",
];

fn main() {
    // The app's allocator settings, so that the peaks are the app's (`BENCH_MALLOC=default`
    // for glibc's own).
    let app_malloc = testkit::bench::tune_like_app();
    let a: Vec<String> = std::env::args().skip(1).collect();
    let usage =
        "usage: nas_store <entries> <work> <vocab.src>... [limit <MiB>] [spill <MiB>] [packed] [raw-build] [tiny] [save] [nostages] [keep-stages]";
    let entries: usize = a.first().and_then(|v| v.parse().ok()).expect(usage);
    let work = PathBuf::from(a.get(1).expect(usage));
    let arg = |k: &str| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1));
    let keys = ["limit", "spill"];
    let vocab_paths: Vec<String> = a[2..]
        .iter()
        .enumerate()
        .filter(|(i, x)| {
            !keys.contains(&x.as_str())
                && *x != "packed"
                && *x != "tiny"
                && *x != "raw-build"
                && *x != "save"
                && *x != "nostages"
                && *x != "keep-stages"
                && !(*i > 0 && keys.contains(&a[2 + i - 1].as_str()))
        })
        .map(|(_, x)| x.clone())
        .collect();
    let limit: u64 = arg("limit").map_or(1024, |v| v.parse().expect("MiB")) << 20;
    let spill: usize = arg("spill").map_or(256, |v| v.parse().expect("MiB")) << 20;
    let packed = a.iter().any(|x| x == "packed");
    let tiny = a.iter().any(|x| x == "tiny");
    // `save`: the first index saved as it is built (`FirstIndex::save`), with no stages, as
    // under a limit it does not fit. `nostages`: the usual path without stages, to compare.
    let save = a.iter().any(|x| x == "save");
    let stages_on = !tiny && !save && !a.iter().any(|x| x == "nostages");
    // `keep-stages`: each stage is kept until the next is built, and the last until the end
    // of the build, as the engine keeps the stage it shows (`Engine::show_stage`), instead of
    // dropping each before the next is built.
    let keep_stages = a.iter().any(|x| x == "keep-stages");
    let mut shown = None;
    // `VmData` (Linux; private bytes on Windows) just after each kept stage replaced the one
    // before: as the last one was shown, the most over the stages, and resident memory then.
    let mut shown_mem = (0u64, 0u64, 0u64);

    // RSS_TRACE=<file>: RSS every 100 ms, to see where in the build and save the peaks fall
    // (the phases' start times are printed as `at.<phase>`).
    // The memory cgroup's anonymous and file bytes are sampled as often whether or not a
    // trace is written, for the `cgroup.*_peak` lines.
    let t0 = Instant::now();
    let trace = std::env::var("RSS_TRACE").ok();
    {
        std::thread::spawn(move || {
            use std::io::Write;
            let mut f = trace.map(|path| std::fs::File::create(path).expect("trace file"));
            loop {
                let (anon, file) = cgroup_stat();
                CG_ANON_PEAK.fetch_max(anon, Ordering::Relaxed);
                CG_FILE_PEAK.fetch_max(file, Ordering::Relaxed);
                CG_PEAK.fetch_max(anon + file, Ordering::Relaxed);
                let Some(f) = f.as_mut() else {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                };
                // Time, resident, anonymous resident, and the heap's bytes in use and free
                // (MB): what is resident beyond the heap's use is what the allocator keeps.
                // Then the memory cgroup's anonymous and file (page cache) bytes, when the
                // process runs in one (`scripts/memlimit.py`), so that the page cache the build
                // makes shows beside what it holds.
                let m = testkit::bench::mem();
                let h = testkit::bench::heap();
                let _ = writeln!(
                    f,
                    "{:.1}\t{:.0}\t{:.0}\t{:.0}\t{:.0}\t{:.0}\t{:.0}",
                    t0.elapsed().as_secs_f64(),
                    m.resident as f64 / 1e6,
                    m.anon as f64 / 1e6,
                    h.in_use as f64 / 1e6,
                    h.free as f64 / 1e6,
                    anon as f64 / 1e6,
                    file as f64 / 1e6
                );
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
    }
    // Linux keeps no peak of VmData: sample it often enough to catch a seal's.
    // `MEM_TRACE=<file>` also writes, at each sample, the time since the Unix epoch, the
    // commit (VmData on Linux, private bytes on Windows), the page faults so far and the
    // resident size, to read each step of `save` from (`scripts/save_steps.py`, with the
    // `DIZZY_PHASES=trace` lines).
    let mem_trace = std::env::var_os("MEM_TRACE");
    if cfg!(target_os = "linux") || mem_trace.is_some() {
        std::thread::spawn(move || {
            use std::io::Write;
            let mut f = mem_trace.map(|path| {
                std::io::BufWriter::new(std::fs::File::create(path).expect("trace file"))
            });
            loop {
                let m = testkit::bench::mem();
                COMMIT_PEAK.fetch_max(m.commit, Ordering::Relaxed);
                if let Some(f) = f.as_mut() {
                    let epoch = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0.0, |d| d.as_secs_f64());
                    let _ = writeln!(f, "{epoch:.3}\t{}\t{}\t{}", m.commit, m.faults, m.resident);
                    let _ = f.flush();
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
    }
    // TRIM_EVERY_MS=<ms>: give the allocator's free memory back every so often while the
    // build runs, to see what of the peak is memory the allocator keeps.
    if let Some(ms) = std::env::var("TRIM_EVERY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(ms));
            trim();
        });
    }
    let at = |phase: &str| println!("at.{phase}\t{:.1}", t0.elapsed().as_secs_f64());
    println!("malloc\t{}", if app_malloc { "app" } else { "default" });
    let v = vocab(&vocab_paths);
    // `SPILL_DIR=<dir>`: the spill file and the save's scratch files there instead of in
    // `<work>/spill` (a tmpfs, say, to see what spilling to memory costs).
    let spill_dir = std::env::var_os("SPILL_DIR").map_or_else(|| work.join("spill"), PathBuf::from);
    std::fs::create_dir_all(&spill_dir).expect("work folder");
    let t = Instant::now();
    let mut first = FirstIndex::spilling(spill_dir, spill);
    // As the engine builds under a limit: names compressed before the base is built, and rows
    // put on disk as each segment is finished, once the names alone pass it. `raw-build`
    // builds everything in RAM, for Store::create to compress and page (as before).
    if !a.iter().any(|x| x == "raw-build") {
        first.compress_names_over(NamePlace::Auto.first_build_over(Some(limit)));
        first.page_rows_over(
            RowPlace::Auto.first_build_over(Some(limit)),
            &Pager::new(Budget::new(Some(limit))),
        );
    }
    let mut opt = BuildOptions::default();
    opt.packed = packed;
    let mut g = G {
        cat: None,
        r: Rng(0xC0FFEE),
        v: &v,
        n: Vec::new(),
    };
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut listing: FolderId = ROOT;
    let mut folders: FolderId = 1;
    let mut added = 0usize;
    let mut stages = 0;
    // Seconds spent building stages (`snapshot`), apart from adding entries.
    let mut stage_secs = 0.0f64;
    let mut name = Vec::new();
    while added < entries && listing < folders {
        let kids = 1 + r.below(32) as usize;
        // Most of a folder is one kind of file, as on a share.
        let home = r.below(7);
        for k in 0..kids.min(entries - added) {
            let is_dir = r.below(8) == 0 || (folders - listing == 1 && k == 0);
            let modified = 1_104_537_600 + r.below(22 * 365 * 86_400) as i64;
            if is_dir {
                name.clear();
                if r.below(2) == 0 {
                    name.extend_from_slice(FOLDER_WORDS[r.below(16) as usize].as_bytes());
                    name.extend_from_slice(format!(" {}", 2005 + r.below(22)).as_bytes());
                } else {
                    g.n.clear();
                    let w = 1 + r.below(2) as usize;
                    g.words(w, " ", 1);
                    name.extend_from_slice(&g.n);
                }
                name.extend_from_slice(format!(" {k}").as_bytes());
                let id = first.add_folder(listing, &name, modified).expect("adds");
                debug_assert_eq!(id, folders);
                folders += 1;
            } else {
                g.cat = Some(if r.below(10) < 7 { home } else { r.below(7) });
                g.one();
                // Distinct within the folder.
                g.n.extend_from_slice(format!("~{k}").as_bytes());
                let size = r.next() >> (30 + r.below(34));
                first.add_file(listing, &g.n, size, modified).expect("adds");
            }
            added += 1;
        }
        listing += 1;
        if stages_on && first.stage_due() {
            let ts = Instant::now();
            if keep_stages {
                // As the engine: the stage shown stays until the next replaces it.
                let next = first.snapshot(&opt).expect("a stage builds");
                shown = Some(next);
                let m = testkit::bench::mem();
                shown_mem.0 = m.commit;
                shown_mem.1 = shown_mem.1.max(m.commit);
                shown_mem.2 = m.resident;
            } else {
                drop(first.snapshot(&opt).expect("a stage builds"));
            }
            stages += 1;
            stage_secs += ts.elapsed().as_secs_f64();
        }
    }
    println!(
        "crawl.secs\t{:.1}\tstages {stages}\tbuilding them {stage_secs:.1}",
        t.elapsed().as_secs_f64()
    );
    println!(
        "crawl.names\t{:.1}\tMB",
        first.totals().name_bytes as f64 / 1e6
    );
    println!(
        "crawl.spilled\t{:.1}\tMB",
        first.spilled_bytes() as f64 / 1e6
    );
    crawl_lines();
    if keep_stages && stages > 0 {
        println!(
            "shown.commit\t{:.1}\tMB\tmax {:.1}\trss {:.1}",
            shown_mem.0 as f64 / 1e6,
            shown_mem.1 as f64 / 1e6,
            shown_mem.2 as f64 / 1e6
        );
    }
    if tiny {
        println!("crawl.peak\t{:.1}\tMB", status_kb("VmHWM:") as f64 / 1e6);
        let t2 = Instant::now();
        let grant = (limit / 4).max(64 << 20) as usize;
        let w = first
            .write_tiny(
                index_core::AttrSet::EMPTY,
                1,
                b"bench",
                &work,
                "tiny",
                grant,
            )
            .expect("writes the tiny file");
        println!("tiny.secs\t{:.1}", t2.elapsed().as_secs_f64());
        println!(
            "tiny.file\t{:.1}\tMB\trows {}\tfolders {}\tnames {}",
            w.bytes as f64 / 1e6,
            w.rows,
            w.folders,
            w.names
        );
        println!("peak\t{:.1}\tMB", status_kb("VmHWM:") as f64 / 1e6);
        println!("total.secs\t{:.1}", t.elapsed().as_secs_f64());
        cgroup_lines();
        print_phases();
        return;
    }
    if save {
        println!("crawl.peak\t{:.1}\tMB", status_kb("VmHWM:") as f64 / 1e6);
        let dir = work.join("store");
        let _ = std::fs::remove_dir_all(&dir);
        let mut so = StoreOptions::default();
        so.memory_limit = Some(limit);
        so.packed = packed;
        let grant = (limit / 4).max(64 << 20) as usize;
        let t2 = Instant::now();
        at("save");
        first
            .save(&dir, b"bench", &opt, so, grant)
            .expect("saves the first index");
        drop(first);
        println!("save.secs\t{:.1}", t2.elapsed().as_secs_f64());
        let disk: u64 = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        println!("store.disk\t{:.1}\tMB", disk as f64 / 1e6);
        println!("peak\t{:.1}\tMB", status_kb("VmHWM:") as f64 / 1e6);
        println!("total.secs\t{:.1}", t.elapsed().as_secs_f64());
        end_lines();
        cgroup_lines();
        print_phases();
        return;
    }
    let t2 = Instant::now();
    at("last_stage");
    let s = first.snapshot(&opt).expect("the last stage builds");
    drop(shown);
    drop(first);
    println!("last.secs\t{:.1}", t2.elapsed().as_secs_f64());
    println!("peak\t{:.1}\tMB", status_kb("VmHWM:") as f64 / 1e6);
    end_lines();
    let base = s.base().clone();
    drop(s);
    let b = base.bytes();
    println!("rows\t{}", base.rows());
    println!("base.bytes\t{:.1}\tMB", b.total() as f64 / 1e6);
    println!(
        "base.parts\tdict {:.0} helpers {:.0} folders {:.0} tree {:.0} name_ids {:.0} flags {:.0} size {:.0} modified {:.0} postings {:.0}\tMB",
        b.dictionary as f64 / 1e6,
        b.name_helpers as f64 / 1e6,
        b.folders as f64 / 1e6,
        b.tree as f64 / 1e6,
        b.name_ids as f64 / 1e6,
        b.flags as f64 / 1e6,
        b.size as f64 / 1e6,
        b.modified as f64 / 1e6,
        b.postings as f64 / 1e6
    );
    let dir = work.join("store");
    let _ = std::fs::remove_dir_all(&dir);
    let mut so = StoreOptions::default();
    so.memory_limit = Some(limit);
    so.packed = packed;
    // Peak of the save alone: the build's peak is printed above. What the build freed is given
    // back first, so that the save starts from what the base holds.
    trim();
    println!(
        "save.rss_before\t{:.1}\tMB",
        status_kb("VmRSS:") as f64 / 1e6
    );
    testkit::bench::reset_peak();
    let t3 = Instant::now();
    at("save");
    let (store, _snap) = Store::create(&dir, b"bench", base, so).expect("saves");
    println!("store.secs\t{:.1}", t3.elapsed().as_secs_f64());
    drop(store);
    let disk: u64 = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    println!("store.disk\t{:.1}\tMB", disk as f64 / 1e6);
    println!("store.peak\t{:.1}\tMB", status_kb("VmHWM:") as f64 / 1e6);
    println!("total.secs\t{:.1}", t.elapsed().as_secs_f64());
    cgroup_lines();
    print_phases();
}

/// With `DIZZY_PHASES` set, each build step's costs (`index_core::phases`).
fn print_phases() {
    for t in index_core::phases::take() {
        println!(
            "phase.{}\t{:.0} ms\tcpu {:.0} ms\trise {:.0} MB\tpeak {:.0} MB\tread {:.0} MB\twritten {:.0} MB\tdisk {:.0} MB\tx{}",
            t.name,
            t.wall.as_secs_f64() * 1e3,
            t.cpu.as_secs_f64() * 1e3,
            t.peak_rise as f64 / 1e6,
            t.peak_rss as f64 / 1e6,
            t.read as f64 / 1e6,
            t.written as f64 / 1e6,
            t.to_disk as f64 / 1e6,
            t.count
        );
    }
}

testkit::global_allocator!();
