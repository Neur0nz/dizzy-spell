//! The content reader's helper, and a tool to try it on real files.
//!
//!   dizzy-content extract FILE...
//!       Prints each file's text, read by a helper process.
//!   dizzy-content bench DIR [--helpers N] [--timeout SECONDS] [--store]
//!       Reads every file under DIR that has a reader, through N helpers (default: up to 4),
//!       and reports by kind: files, megabytes, outcomes, time, the slowest file, and the
//!       helpers' peak memory. --store also packs the text into an encrypted store and
//!       reports its size.
//!   dizzy-content fake hang|stuck|leave|crash|solo|alloc|garbage|meet|slow|late|away <helper arguments>
//!       A helper that misbehaves on files whose names do not begin with "good", for the
//!       pool's tests.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use content::pool::{Config, Pool, Unread};
use content::store::Store;
use content::Kind;

fn main() {
    content::worker::serve_if_asked();
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|a| a.to_str()) {
        Some("extract") if args.len() > 1 => extract(&args[1..]),
        Some("bench") if args.len() > 1 => bench(&args[1..]),
        Some("fake") if args.len() > 2 => fake(&args[1..]),
        _ => {
            eprintln!("usage: dizzy-content extract FILE... | bench DIR [--helpers N] [--timeout S] [--store]");
            std::process::exit(2);
        }
    }
}

fn pool(helpers: Option<usize>, timeout: Option<u64>) -> Pool {
    let exe = std::env::current_exe().expect("own path");
    let mut cfg = Config::new(exe);
    if let Some(n) = helpers {
        cfg.helpers = n.max(1);
    }
    if let Some(s) = timeout {
        cfg.timeout = Duration::from_secs(s);
    }
    Pool::new(cfg)
}

fn extract(files: &[OsString]) {
    let pool = pool(Some(1), None);
    let mut out = std::io::stdout().lock();
    for f in files {
        let path = Path::new(f);
        match pool.extract(path) {
            Ok(t) => {
                let _ = out.write_all(t.text.as_bytes());
                if t.cut {
                    eprintln!("{}: cut short", path.display());
                }
            }
            other => eprintln!("{}: {other:?}", path.display()),
        }
    }
}

#[derive(Default)]
struct Tally {
    files: usize,
    bytes: u64,
    text: u64,
    ok: usize,
    refused: usize,
    timed_out: usize,
    crashed: usize,
    cut: usize,
    busy: Duration,
    slowest: (Duration, PathBuf),
}

fn bench(args: &[OsString]) {
    let dir = PathBuf::from(&args[0]);
    let mut helpers = None;
    let mut timeout = None;
    let mut keep = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].to_str() {
            Some("--helpers") => {
                helpers = args.get(i + 1).and_then(|a| a.to_str()?.parse().ok());
                i += 1;
            }
            Some("--timeout") => {
                timeout = args.get(i + 1).and_then(|a| a.to_str()?.parse().ok());
                i += 1;
            }
            Some("--store") => keep = true,
            _ => {
                eprintln!("unknown argument {:?}", args[i]);
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let mut files = Vec::new();
    walk(&dir, &mut files);
    files.retain(|f| Kind::of(f).is_some());
    let pool = pool(helpers, timeout);
    let store = keep.then(|| {
        let path =
            std::env::temp_dir().join(format!("dizzy-content-bench-{}.bin", std::process::id()));
        Store::create(&path).expect("store file")
    });
    let tallies: Mutex<BTreeMap<String, Tally>> = Mutex::default();
    let next = AtomicUsize::new(0);
    let start = Instant::now();
    let threads = pool.config().helpers;
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(f) = files.get(i) else { return };
                let size = std::fs::metadata(f).map_or(0, |m| m.len());
                let t = Instant::now();
                let out = pool.extract(f);
                let took = t.elapsed();
                if let (Some(st), Ok(txt)) = (&store, &out) {
                    st.put(&txt.text).expect("store write");
                }
                let mut all = tallies.lock().unwrap();
                let k = all
                    .entry(format!("{:?}", Kind::of(f).unwrap()))
                    .or_default();
                k.files += 1;
                k.bytes += size;
                k.busy += took;
                if took > k.slowest.0 {
                    k.slowest = (took, f.clone());
                }
                match out {
                    Ok(t) => {
                        k.ok += 1;
                        k.text += t.text.len() as u64;
                        k.cut += t.cut as usize;
                    }
                    Err(Unread::Refused(_)) | Err(Unread::Skipped(_)) => k.refused += 1,
                    Err(Unread::TimedOut) => k.timed_out += 1,
                    Err(Unread::Crashed(_)) => k.crashed += 1,
                    Err(Unread::Stopped) => unreachable!("nothing stops it"),
                    Err(Unread::Unavailable(why)) => panic!("{why}"),
                }
            });
        }
    });
    let wall = start.elapsed();
    let mb = |b: u64| b as f64 / 1e6;
    println!("kind\tfiles\tMB\ttext_MB\tok\trefused\ttimed_out\tcrashed\tcut\tms_per_file\tslowest_ms\tslowest");
    let all = tallies.into_inner().unwrap();
    let (mut files_n, mut bytes) = (0, 0);
    for (kind, t) in &all {
        files_n += t.files;
        bytes += t.bytes;
        println!(
            "{kind}\t{}\t{:.1}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{:.2}\t{:.0}\t{}",
            t.files,
            mb(t.bytes),
            mb(t.text),
            t.ok,
            t.refused,
            t.timed_out,
            t.crashed,
            t.cut,
            t.busy.as_secs_f64() * 1000.0 / t.files.max(1) as f64,
            t.slowest.0.as_secs_f64() * 1000.0,
            t.slowest.1.display()
        );
    }
    println!(
        "total\t{files_n} files\t{:.1} MB\t{:.2} s wall\t{:.0} files/s\t{:.1} MB/s\t{threads} helpers ({} started)\tpeak helper memory {:.0} MiB",
        mb(bytes),
        wall.as_secs_f64(),
        files_n as f64 / wall.as_secs_f64(),
        mb(bytes) / wall.as_secs_f64(),
        pool.helpers_started(),
        pool.peak_memory() as f64 / (1 << 20) as f64
    );
    if let Some(st) = store {
        st.seal().expect("store write");
        let text: u64 = all.values().map(|t| t.text).sum();
        println!(
            "store\t{:.1} MB on disk for {:.1} MB of text ({:.1}%)",
            mb(st.bytes_on_disk()),
            mb(text),
            st.bytes_on_disk() as f64 * 100.0 / text.max(1) as f64
        );
        let _ = std::fs::remove_file(st.path());
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&e.path(), out),
            Ok(t) if t.is_file() => out.push(e.path()),
            _ => {}
        }
    }
}

/// Its first request, and then nothing for good.
struct First<R>(Option<R>);

impl<R: Read> Read for First<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(mut input) = self.0.take() else {
            hang()
        };
        input.read_exact(&mut buf[..8])?;
        // A number, the path's length and the path, a flag and a version.
        let path = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
        let len = 8 + path + 25;
        input.read_exact(&mut buf[8..len])?;
        Ok(len)
    }
}

/// Says of every file that nothing answered when it was opened.
fn away(mut input: impl Read, mut output: impl Write) -> std::io::Result<()> {
    loop {
        let mut head = [0; 8];
        input.read_exact(&mut head)?;
        let path = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
        input.read_exact(&mut vec![0; path + 25])?;
        let why = b"host is down";
        let mut answer = head[..4].to_vec();
        answer.push(10);
        answer.extend(0u64.to_le_bytes());
        answer.extend((why.len() as u32).to_le_bytes());
        answer.extend(why);
        output.write_all(&answer)?;
    }
}

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// A helper that hangs, crashes or runs out of memory on some files; that waits for others to
/// be read beside each (`meet`), or takes a second for it (`slow`, or `late` if it does not say
/// that it gets on); that hangs or writes
/// garbage before it opens its first, or hangs before its second (`leave`); that cannot open any
/// as their server does not answer (`away`); or that ends at once if it is to read several at a
/// time (`solo`).
fn fake(args: &[OsString]) {
    let mode = args[0].to_str().unwrap_or("").to_string();
    let setup = content::worker::start(&args[1..]);
    let (mut input, mut output) = content::worker::pipes().expect("a helper's pipes");
    if mode == "solo" && setup.at_once > 1 {
        std::process::exit(1);
    }
    if matches!(&*mode, "stuck" | "garbage") {
        let asked = content::worker::read_request(&mut input);
        if mode == "garbage" && matches!(asked, Ok(Some(_))) {
            let _ = output.write_all(&[9; 64]);
        }
        // As on a share that is gone, whose files take for ever to open.
        hang()
    }
    let together = std::sync::Barrier::new(setup.at_once);
    let before = |path: &Path, piece: &dyn Fn()| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("good") {
            return;
        }
        match mode.as_str() {
            "hang" | "leave" => hang(),
            "crash" => std::process::abort(),
            "alloc" => {
                let mut hoard: Vec<Vec<u8>> = Vec::new();
                loop {
                    hoard.push(vec![1; 64 << 20]);
                }
            }
            "meet" => drop(together.wait()),
            "late" => std::thread::sleep(Duration::from_secs(1)),
            "slow" => {
                for _ in 0..10 {
                    std::thread::sleep(Duration::from_millis(100));
                    piece();
                }
            }
            _ => std::process::exit(2),
        }
    };
    let served = match &*mode {
        "away" => away(input, output),
        "leave" => content::worker::serve(First(Some(input)), output, &setup, &before, None),
        _ => content::worker::serve(input, output, &setup, &before, None),
    };
    std::process::exit(served.is_err() as i32);
}
