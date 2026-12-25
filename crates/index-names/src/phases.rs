//! Cost of each step of a build, for measuring where builds spend time, memory, CPU and disk.
//! Off unless the environment variable `DIZZY_PHASES` is set when the first phase starts; off,
//! a phase costs one relaxed load.
//!
//! A phase is a guard: `let _p = phase("build.names.sort");` records from there to the end of
//! the scope. Per name, it adds up the wall time, the process's CPU time (every thread), and
//! the bytes the process read and wrote (`rchar`/`wchar`, so cached reads count, and
//! `write_bytes`, what went to storage); and it keeps the highest resident size seen while the
//! phase ran, sampled every 2 ms by a thread of its own, and the most it rose above the
//! resident size at the phase's start. CPU, bytes and memory come from `/proc/self` and are
//! zero on other systems. A phase run on several threads at once adds each thread's wall time,
//! so its total can exceed the wall time around it; such names end in `.cpu` by convention.
//!
//! `DIZZY_PHASES=trace` also prints a line on stderr as each phase ends, `phase.<name>`, its
//! start and its end in seconds since the Unix epoch: to line up with a trace of memory
//! (`nas_store`'s `MEM_TRACE`, `scripts/save_steps.py`).

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// 0 unknown, 1 off, 2 on, 3 on and printing each phase as it ends.
static STATE: AtomicU8 = AtomicU8::new(0);
static TOTALS: Mutex<Vec<Totals>> = Mutex::new(Vec::new());
/// Phases running now: (id, highest resident bytes seen).
static ACTIVE: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// What one name has added up to.
#[derive(Clone, Debug)]
pub struct Totals {
    pub name: &'static str,
    pub wall: Duration,
    pub count: u64,
    /// CPU time of the whole process while the phase ran.
    pub cpu: Duration,
    /// Bytes read and written through system calls (`rchar`, `wchar`).
    pub read: u64,
    pub written: u64,
    /// Bytes sent to storage (`write_bytes`).
    pub to_disk: u64,
    /// The highest resident size seen while it ran.
    pub peak_rss: u64,
    /// The most that resident size rose above the size at the phase's start.
    pub peak_rise: u64,
}

#[inline]
fn on() -> bool {
    match STATE.load(Relaxed) {
        1 => false,
        2 | 3 => true,
        _ => {
            let state = match std::env::var_os("DIZZY_PHASES") {
                None => 1,
                Some(v) if v == "trace" => 3,
                Some(_) => 2,
            };
            let first = STATE.compare_exchange(0, state, Relaxed, Relaxed).is_ok();
            if first && state != 1 {
                start_sampler();
            }
            state != 1
        }
    }
}

fn start_sampler() {
    let _ = std::thread::Builder::new()
        .name("phase-sampler".into())
        .spawn(|| loop {
            let r = rss();
            for a in ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
                a.1 = a.1.max(r);
            }
            std::thread::sleep(Duration::from_millis(2));
        });
}

fn proc_field(file: &str, field: &str) -> u64 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
        })
        .unwrap_or(0)
}

fn rss() -> u64 {
    proc_field("/proc/self/status", "VmRSS:") * 1024
}

/// CPU time of the process, every thread, from `/proc/self/stat` (in 1/100 s).
fn cpu() -> Duration {
    let ticks = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            // Fields after the command name, which is in parentheses and may hold spaces.
            let rest = s.get(s.rfind(')')? + 2..)?;
            let f: Vec<&str> = rest.split_whitespace().collect();
            // utime and stime are fields 14 and 15 of the whole line: 11 and 12 here.
            Some(f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?)
        })
        .unwrap_or(0);
    Duration::from_millis(ticks * 10)
}

struct Io {
    read: u64,
    written: u64,
    to_disk: u64,
}

fn io() -> Io {
    let s = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    let f = |field: &str| {
        s.lines()
            .find(|l| l.starts_with(field))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
    };
    Io {
        read: f("rchar:"),
        written: f("wchar:"),
        to_disk: f("write_bytes:"),
    }
}

/// Records its costs under its name when dropped.
pub struct Phase {
    name: &'static str,
    id: u64,
    start: Instant,
    rss: u64,
    cpu: Duration,
    io: Io,
}

impl Drop for Phase {
    fn drop(&mut self) {
        let wall = self.start.elapsed();
        if STATE.load(Relaxed) == 3 {
            let end = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default();
            let start = end.saturating_sub(wall).as_secs_f64();
            eprintln!("phase.{}\t{start:.3}\t{:.3}", self.name, end.as_secs_f64());
        }
        let now = rss();
        let peak = {
            let mut a = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            let at = a.iter().position(|x| x.0 == self.id);
            at.map_or(0, |i| a.swap_remove(i).1).max(now)
        };
        let io = io();
        add(Totals {
            name: self.name,
            wall,
            count: 1,
            cpu: cpu().saturating_sub(self.cpu),
            read: io.read.saturating_sub(self.io.read),
            written: io.written.saturating_sub(self.io.written),
            to_disk: io.to_disk.saturating_sub(self.io.to_disk),
            peak_rss: peak,
            peak_rise: peak.saturating_sub(self.rss),
        });
    }
}

/// Start timing `name`, when phases are on.
#[inline]
pub fn phase(name: &'static str) -> Option<Phase> {
    if !on() {
        return None;
    }
    let id = NEXT_ID.fetch_add(1, Relaxed);
    let rss = rss();
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((id, rss));
    Some(Phase {
        name,
        id,
        start: Instant::now(),
        rss,
        cpu: cpu(),
        io: io(),
    })
}

/// Whether phases are being recorded: for counters that cost something to keep.
#[inline]
pub fn enabled() -> bool {
    on()
}

/// Add `n` to the count of `name`, with no costs.
pub fn count(name: &'static str, n: u64) {
    if on() {
        add(Totals {
            name,
            wall: Duration::ZERO,
            count: n,
            cpu: Duration::ZERO,
            read: 0,
            written: 0,
            to_disk: 0,
            peak_rss: 0,
            peak_rise: 0,
        });
    }
}

fn add(x: Totals) {
    let mut t = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
    match t.iter_mut().find(|y| y.name == x.name) {
        Some(y) => {
            y.wall += x.wall;
            y.count += x.count;
            y.cpu += x.cpu;
            y.read += x.read;
            y.written += x.written;
            y.to_disk += x.to_disk;
            y.peak_rss = y.peak_rss.max(x.peak_rss);
            y.peak_rise = y.peak_rise.max(x.peak_rise);
        }
        None => t.push(x),
    }
}

/// Every phase recorded since the last call, in the order each name first ended, and clears
/// them.
pub fn take() -> Vec<Totals> {
    std::mem::take(&mut *TOTALS.lock().unwrap_or_else(|e| e.into_inner()))
}
