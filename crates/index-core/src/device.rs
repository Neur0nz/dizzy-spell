//! A simulated storage device behind the pager, for benchmarks and tests run on a machine whose
//! disk is not the one to model. See `docs/perf/device-model.md`.
//!
//! One `Device` serves every read of a pager: demand reads, the I/O workers' read-ahead and
//! sweeps. It has a fixed number of command slots (the queue depth), a service time per
//! command, an optional seek (a hard drive's arm, by distance from where the last read ended,
//! plus half a turn), and one link of fixed bandwidth that every transfer passes through. So 32
//! workers do not act as 32 disks, and read-ahead takes slots and link time from demand reads.
//!
//! A read takes the slot that frees first; it starts when it arrives or when that slot frees,
//! whichever is later, waits the service time (and the seek), then its transfer takes the
//! link when the link is free, for `len / bandwidth`. The slot is held until the transfer ends.
//! Reads are served in the order they reach the model (first come, first served): a read that
//! arrives earlier in modeled time but reaches the model later does not go back into an idle
//! gap before reads already placed.
//!
//! Two modes:
//! - **Sleep**: the reading thread sleeps until its read's modeled completion, in real time
//!   since the device was made, so wall times look like the device's.
//! - **Virtual**: nothing sleeps. Each thread keeps a virtual clock; a read arrives at its
//!   thread's clock and a demand read moves the clock to its completion. Read-ahead is placed
//!   on the device when it is started, at the starting thread's clock, and waiting for it
//!   moves the clock to its last completion. CPU time is not modeled: the clock advances only
//!   by waiting on the device. For a fixed sequence of requests from one thread the times are
//!   the same on every run. Threads that read on demand concurrently (a query's parallel
//!   lanes) each keep their own clock, starting at the latest completion any thread had
//!   waited for when they first read (after `settle`); they share the slots and the link, so
//!   the result depends on the order their reads reach the model, which can differ from run
//!   to run.

use std::cell::Cell;
use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A hard drive's positioning time: a seek over `d` bytes takes
/// `min + (max - min) * sqrt(d / span)`, plus `rotation` (half a revolution on average). A
/// read that starts where the last one ended takes neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seek {
    /// The shortest seek (track to track and settling), ns.
    pub min_ns: u64,
    /// A full stroke, ns.
    pub max_ns: u64,
    /// The average rotational delay, ns: half a revolution.
    pub rotation_ns: u64,
    /// The bytes a full stroke crosses: the drive's size.
    pub span: u64,
    /// Where consecutive files are taken to lie apart, bytes: the model does not know where
    /// files are on the platter.
    pub file_gap: u64,
}

impl Seek {
    /// The seek over `d` bytes, without the rotation.
    pub fn seek_ns(&self, d: u64) -> u64 {
        if d == 0 {
            return 0;
        }
        let f = (d.min(self.span) as f64 / self.span.max(1) as f64).sqrt();
        self.min_ns + ((self.max_ns.saturating_sub(self.min_ns)) as f64 * f) as u64
    }
}

/// What a `Device` models. Parse one from a preset name or `key=value` list (`parse`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceSpec {
    /// Command slots, the queue depth: reads served at once. 0 is unlimited.
    pub slots: u32,
    /// The service time of each command before its transfer, ns.
    pub latency_ns: u64,
    /// The service time of a read that starts where one of the last `STREAMS` reads ended in
    /// the same file, ns, when it differs from `latency_ns`: an SSD reads ahead within a
    /// sequential stream on its own. Not used with a seek (a hard drive's head position
    /// decides there).
    pub stream_latency_ns: Option<u64>,
    /// The link's bandwidth, bytes a second. 0 is unlimited.
    pub bytes_per_s: u64,
    /// A hard drive's positioning time, or none.
    pub seek: Option<Seek>,
    /// Virtual time (nothing sleeps) instead of sleeping.
    pub virtual_time: bool,
}

const US: u64 = 1_000;
/// The most command slots a spec may ask for (`qd`).
const MAX_SLOTS: u32 = 4096;
const MB: u64 = 1_000_000;

/// The presets and what each was set from (`docs/perf/device-model.md`).
pub const PRESETS: &[(&str, DeviceSpec)] = &[
    // A Kingston SUV500 SATA SSD on Windows (unbuffered 4 KiB random reads, one handle per
    // thread): 4.7k IOPS at QD1, 18.2k at QD4, 55.7k at QD16, 52.8k at QD64 (IoRing 61-69k);
    // 1 MiB sequential at QD1 412 MB/s. 13 slots of 205 us + 4 KiB at 420 MB/s give 4.66k,
    // 18.6k, 60.5k and 60.5k; 1 MiB reads one after another, 416 MB/s. A page that continues a stream: 25 us + 10 us, from
    // a Windows run without read-ahead (5,384 pages of `size:>10mb` in 165-179 ms,
    // 55.1k pages of a count in 2.1-2.3 s: 31-42 us a page with the CPU's share).
    (
        "sata-ssd",
        DeviceSpec {
            slots: 13,
            latency_ns: 205 * US,
            stream_latency_ns: Some(25 * US),
            bytes_per_s: 420 * MB,
            seek: None,
            virtual_time: false,
        },
    ),
    // A consumer NVMe drive from datasheet-typical numbers, not measured here: about 80 us at
    // QD1 (12k IOPS), 800k IOPS at depth, 3 GB/s.
    (
        "nvme",
        DeviceSpec {
            slots: 64,
            latency_ns: 80 * US,
            stream_latency_ns: None,
            bytes_per_s: 3_000 * MB,
            seek: None,
            virtual_time: false,
        },
    ),
    // A 7200 rpm hard drive, one command at a time (no NCQ reordering is modeled): 0.1 ms of
    // command overhead, a seek of 1-15 ms by the square root of the distance over 1 TB, 4.17
    // ms of rotation (half a turn at 7200 rpm), 150 MB/s. A random 4 KiB read over the whole
    // drive averages 12.7 ms (79 IOPS); within a 1 GB index, about 5.5 ms.
    (
        "hdd",
        DeviceSpec {
            slots: 1,
            latency_ns: 100 * US,
            stream_latency_ns: None,
            bytes_per_s: 150 * MB,
            seek: Some(Seek {
                min_ns: 1_000 * US,
                max_ns: 15_000 * US,
                rotation_ns: 4_170 * US,
                span: 1_000_000 * MB,
                file_gap: 256 << 20,
            }),
            virtual_time: false,
        },
    ),
    // A share over 1 GbE whose server answers from its own cache, not measured here: a
    // 0.5 ms round trip per request, 16 requests outstanding, 110 MB/s.
    (
        "nas",
        DeviceSpec {
            slots: 16,
            latency_ns: 500 * US,
            stream_latency_ns: None,
            bytes_per_s: 110 * MB,
            seek: None,
            virtual_time: false,
        },
    ),
];

impl DeviceSpec {
    /// A preset by name: `sata-ssd`, `nvme`, `hdd` or `nas`.
    pub fn preset(name: &str) -> Option<DeviceSpec> {
        PRESETS.iter().find(|(n, _)| *n == name).map(|&(_, s)| s)
    }

    /// The old `SIM_US=<n>`: every read waits `n` us, nothing else limits it (no queue
    /// limit, no link).
    pub fn latency_only(us: u64) -> DeviceSpec {
        DeviceSpec {
            slots: 0,
            latency_ns: us * US,
            stream_latency_ns: None,
            bytes_per_s: 0,
            seek: None,
            virtual_time: false,
        }
    }

    /// A spec from a comma-separated list: an optional preset name first, then `key=value`
    /// overrides, and `virtual` or `sleep` (or `mode=virtual|sleep`). Keys: `qd` (slots; 0 is
    /// unlimited), `lat_us`, `seq_lat_us` (`stream_latency_ns`), `mbps` (MB/s, 0 is
    /// unlimited), `seek_min_us`, `seek_max_us`,
    /// `rot_us`, `span_gb`, `gap_mb` (any seek key adds a seek to a spec without one).
    /// Without a preset, unset keys are unlimited or zero.
    ///
    /// `sata-ssd`, `hdd,virtual`, `qd=32,lat_us=200,mbps=500`, `sata-ssd,qd=4`.
    pub fn parse(s: &str) -> Result<DeviceSpec, String> {
        let mut spec = DeviceSpec {
            slots: 0,
            latency_ns: 0,
            stream_latency_ns: None,
            bytes_per_s: 0,
            seek: None,
            virtual_time: false,
        };
        for (i, part) in s.split(',').map(str::trim).enumerate() {
            if part.is_empty() {
                continue;
            }
            let Some((k, v)) = part.split_once('=') else {
                match part {
                    "virtual" => spec.virtual_time = true,
                    "sleep" => spec.virtual_time = false,
                    name if i == 0 => {
                        spec = DeviceSpec::preset(name).ok_or_else(|| {
                            format!(
                                "no device preset {name:?}: one of {}",
                                PRESETS.iter().map(|p| p.0).collect::<Vec<_>>().join(", ")
                            )
                        })?
                    }
                    other => return Err(format!("{other:?}: expected key=value")),
                }
                continue;
            };
            if k == "mode" {
                spec.virtual_time = match v {
                    "virtual" => true,
                    "sleep" => false,
                    _ => return Err(format!("mode={v}: expected virtual or sleep")),
                };
                continue;
            }
            let n: f64 = v
                .parse()
                .ok()
                .filter(|x: &f64| x.is_finite() && *x >= 0.0)
                .ok_or_else(|| format!("{k}={v}: expected a number, 0 or more"))?;
            let ns = (n * US as f64) as u64;
            let seek = || {
                spec.seek.unwrap_or(Seek {
                    min_ns: 0,
                    max_ns: 0,
                    rotation_ns: 0,
                    span: 1_000_000 * MB,
                    file_gap: 256 << 20,
                })
            };
            match k {
                // Each slot is a word the model scans per read: a mistyped huge depth would
                // allocate gigabytes. Unlimited is 0.
                "qd" if n > MAX_SLOTS as f64 => {
                    return Err(format!("qd={v}: at most {MAX_SLOTS}, or 0 for unlimited"))
                }
                "qd" => spec.slots = n as u32,
                "lat_us" => spec.latency_ns = ns,
                "seq_lat_us" => spec.stream_latency_ns = Some(ns),
                "mbps" => spec.bytes_per_s = (n * MB as f64) as u64,
                "seek_min_us" => {
                    spec.seek = Some(Seek {
                        min_ns: ns,
                        ..seek()
                    })
                }
                "seek_max_us" => {
                    spec.seek = Some(Seek {
                        max_ns: ns,
                        ..seek()
                    })
                }
                "rot_us" => {
                    spec.seek = Some(Seek {
                        rotation_ns: ns,
                        ..seek()
                    })
                }
                "span_gb" => {
                    spec.seek = Some(Seek {
                        span: (n * 1e9) as u64,
                        ..seek()
                    })
                }
                "gap_mb" => {
                    spec.seek = Some(Seek {
                        file_gap: (n * MB as f64) as u64,
                        ..seek()
                    })
                }
                _ => return Err(format!("unknown device key {k:?}")),
            }
        }
        Ok(spec)
    }

    /// The device the environment asks for: `DISK_MODEL=<spec>` (`parse`), or the old
    /// `SIM_US=<n>` (`latency_only`); `None` when neither is set.
    pub fn from_env() -> Result<Option<DeviceSpec>, String> {
        if let Ok(s) = std::env::var("DISK_MODEL") {
            return DeviceSpec::parse(&s).map(Some);
        }
        match std::env::var("SIM_US") {
            Ok(v) => v
                .parse()
                .map(|us| Some(DeviceSpec::latency_only(us)))
                .map_err(|_| format!("SIM_US={v}: expected whole microseconds")),
            Err(_) => Ok(None),
        }
    }
}

impl fmt::Display for DeviceSpec {
    /// The spec as `parse` reads it back, with every key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let us = |ns: u64| ns as f64 / US as f64;
        write!(
            f,
            "qd={},lat_us={},mbps={}",
            self.slots,
            us(self.latency_ns),
            self.bytes_per_s as f64 / MB as f64
        )?;
        if let Some(ns) = self.stream_latency_ns {
            write!(f, ",seq_lat_us={}", us(ns))?;
        }
        if let Some(s) = self.seek {
            write!(
                f,
                ",seek_min_us={},seek_max_us={},rot_us={},span_gb={},gap_mb={}",
                us(s.min_ns),
                us(s.max_ns),
                us(s.rotation_ns),
                s.span as f64 / 1e9,
                s.file_gap as f64 / MB as f64
            )?;
        }
        write!(
            f,
            ",mode={}",
            if self.virtual_time {
                "virtual"
            } else {
                "sleep"
            }
        )
    }
}

/// Where the device stands: each slot's free time, the link's, the head.
struct State {
    /// When each command slot frees, ns; empty when slots are unlimited.
    slots: Vec<u64>,
    /// When the link frees, ns.
    link: u64,
    /// Where the last read placed ended, for the seek.
    head: Option<u64>,
    /// Where the last `STREAMS` reads ended, (file, byte), the latest first: for
    /// `stream_latency_ns`.
    streams: [(u64, u64); STREAMS],
    /// The latest completion placed.
    end: u64,
    /// The latest completion a reader waited for: where a thread's clock starts.
    floor: u64,
    /// Bumped by `settle`: every thread's clock restarts at the floor.
    generation: u64,
}

impl State {
    fn new(spec: &DeviceSpec) -> State {
        State {
            slots: vec![0; spec.slots as usize],
            link: 0,
            head: None,
            streams: [(u64::MAX, u64::MAX); STREAMS],
            end: 0,
            floor: 0,
            generation: 0,
        }
    }

    /// Place a read of `len` bytes at byte `at` of file `file`, arriving at `arrive`; returns
    /// its completion.
    fn place(&mut self, spec: &DeviceSpec, arrive: u64, file: u64, at: u64, len: u64) -> u64 {
        let slot = self
            .slots
            .iter()
            .enumerate()
            .min_by_key(|&(i, &t)| (t, i))
            .map(|(i, _)| i);
        let start = arrive.max(slot.map_or(0, |i| self.slots[i]));
        let stream = self.streams.iter().position(|&e| e == (file, at));
        let end = (file, at.saturating_add(len));
        // The stream moves to the front; a new one pushes out the oldest.
        let k = stream.unwrap_or(STREAMS - 1);
        self.streams.copy_within(0..k, 1);
        self.streams[0] = end;
        let latency = match (stream, spec.stream_latency_ns) {
            (Some(_), Some(ns)) if spec.seek.is_none() => ns,
            _ => spec.latency_ns,
        };
        let mut ready = start + latency;
        if let Some(s) = spec.seek {
            let pos = file.saturating_mul(s.file_gap).saturating_add(at);
            if self.head != Some(pos) {
                let d = self.head.map_or(pos, |h| h.abs_diff(pos));
                ready += s.seek_ns(d) + s.rotation_ns;
            }
            self.head = Some(pos.saturating_add(len));
        }
        let done = if spec.bytes_per_s == 0 {
            ready
        } else {
            let xfer = (len as u128 * 1_000_000_000 / spec.bytes_per_s as u128) as u64;
            let begin = ready.max(self.link);
            self.link = begin + xfer;
            begin + xfer
        };
        if let Some(i) = slot {
            self.slots[i] = done;
        }
        self.end = self.end.max(done);
        done
    }
}

/// The sequential streams a device follows (`DeviceSpec::stream_latency_ns`).
pub const STREAMS: usize = 8;

static NEXT_DEVICE: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// This thread's virtual clock: (device id, its generation, ns).
    static CLOCK: Cell<(u64, u64, u64)> = const { Cell::new((0, 0, 0)) };
}

/// A simulated device, shared by every reader of a pager.
pub struct Device {
    spec: DeviceSpec,
    id: u64,
    origin: Instant,
    state: Mutex<State>,
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Device({})", self.spec)
    }
}

impl Device {
    pub fn new(spec: DeviceSpec) -> Device {
        Device {
            spec,
            id: NEXT_DEVICE.fetch_add(1, Ordering::Relaxed),
            origin: Instant::now(),
            state: Mutex::new(State::new(&spec)),
        }
    }

    pub fn spec(&self) -> &DeviceSpec {
        &self.spec
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The latest completion placed, ns from the device's start: in virtual mode, the time
    /// the device would have taken for everything read so far, readers waiting on it.
    pub fn end_ns(&self) -> u64 {
        self.state().end
    }

    /// Let every read placed so far finish: each thread's clock restarts at the latest
    /// completion, as when the readers have waited for all of them. For a benchmark between
    /// queries, so that a query starts on an idle device.
    pub fn settle(&self) {
        let mut st = self.state();
        st.floor = st.end;
        st.generation += 1;
    }

    /// Place one read arriving at `arrive` ns, without anyone's clock: for replays and tests.
    pub fn place(&self, arrive: u64, file: u64, at: u64, len: u64) -> u64 {
        self.state().place(&self.spec, arrive, file, at, len)
    }

    /// The calling thread's clock in virtual mode.
    fn clock(&self, st: &State) -> u64 {
        let (id, generation, t) = CLOCK.with(Cell::get);
        if id == self.id && generation == st.generation {
            t
        } else {
            st.floor
        }
    }

    fn set_clock(&self, st: &mut State, t: u64) {
        st.floor = st.floor.max(t);
        CLOCK.with(|c| c.set((self.id, st.generation, t)));
    }

    /// A read the calling thread waits for: a demand read, a sweep, or in sleep mode a
    /// worker's read-ahead. Virtual: arrives at the thread's clock and moves it to the
    /// completion. Sleep: arrives now and sleeps until the completion.
    pub fn read(&self, file: u64, at: u64, len: u64) {
        if self.spec.virtual_time {
            let mut st = self.state();
            let arrive = self.clock(&st);
            let done = st.place(&self.spec, arrive, file, at, len);
            self.set_clock(&mut st, done);
            return;
        }
        let now = self.origin.elapsed().as_nanos() as u64;
        let done = self.state().place(&self.spec, now, file, at, len);
        let now = self.origin.elapsed().as_nanos() as u64;
        if done > now {
            std::thread::sleep(Duration::from_nanos(done - now));
        }
    }

    /// Virtual mode: place reads started together by the calling thread (a read-ahead), at
    /// its clock, without moving it; returns the last completion, for `waited`.
    pub(crate) fn start(&self, reads: impl Iterator<Item = (u64, u64, u64)>) -> u64 {
        let mut st = self.state();
        let arrive = self.clock(&st);
        let mut last = arrive;
        for (file, at, len) in reads {
            last = last.max(st.place(&self.spec, arrive, file, at, len));
        }
        last
    }

    /// Virtual mode: the calling thread waited for reads that complete at `done`.
    pub(crate) fn waited(&self, done: u64) {
        let mut st = self.state();
        let t = self.clock(&st).max(done);
        self.set_clock(&mut st, t);
    }
}

/// Why a traced read was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadKind {
    /// Not through the pager: opening a store, Tiny's direct reads.
    Other,
    /// A page a reader asked for and waits on.
    Demand,
    /// Pages read ahead by the pager's I/O workers.
    Ahead,
    /// A whole section read past the cache (`PagedFile::read_all`).
    Sweep,
}

impl ReadKind {
    pub fn name(self) -> &'static str {
        match self {
            ReadKind::Other => "other",
            ReadKind::Demand => "demand",
            ReadKind::Ahead => "ahead",
            ReadKind::Sweep => "sweep",
        }
    }

    fn parse(s: &str) -> Option<ReadKind> {
        [
            ReadKind::Other,
            ReadKind::Demand,
            ReadKind::Ahead,
            ReadKind::Sweep,
        ]
        .into_iter()
        .find(|k| k.name() == s)
    }
}

/// One read of a saved file, as `trace_reads_timed` records it: real times on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TracedRead {
    /// When the read was issued and when it returned, ns from the start of the trace.
    pub issued_ns: u64,
    pub done_ns: u64,
    /// The reading thread, numbered in the order threads first read while tracing.
    pub worker: u32,
    pub kind: ReadKind,
    /// The file (empty for a scratch file), byte offset and length. The page is `at / 4096`.
    pub file: PathBuf,
    pub at: u64,
    pub len: u64,
}

const TRACE_HEADER: &str = "issued_us\tdone_us\tworker\tkind\tpage\tat\tlen\tfile";

/// Write a trace as tab-separated lines with a header, times in microseconds.
pub fn write_trace(out: &mut impl Write, reads: &[TracedRead]) -> io::Result<()> {
    writeln!(out, "{TRACE_HEADER}")?;
    for r in reads {
        writeln!(
            out,
            "{:.3}\t{:.3}\t{}\t{}\t{}\t{}\t{}\t{}",
            r.issued_ns as f64 / 1e3,
            r.done_ns as f64 / 1e3,
            r.worker,
            r.kind.name(),
            r.at / crate::pages::PAGE as u64,
            r.at,
            r.len,
            r.file.display()
        )?;
    }
    Ok(())
}

/// Read a trace `write_trace` wrote (from this or another machine).
pub fn parse_trace(text: &str) -> Result<Vec<TracedRead>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if n == 0 && line.starts_with("issued_us") || line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.splitn(8, '\t').collect();
        let bad = || format!("line {}: {line:?}", n + 1);
        if f.len() < 8 {
            return Err(bad());
        }
        let us = |s: &str| {
            s.parse::<f64>()
                .map(|x| (x * 1e3) as u64)
                .map_err(|_| bad())
        };
        out.push(TracedRead {
            issued_ns: us(f[0])?,
            done_ns: us(f[1])?,
            worker: f[2].parse().map_err(|_| bad())?,
            kind: ReadKind::parse(f[3]).ok_or_else(bad)?,
            at: f[5].parse().map_err(|_| bad())?,
            len: f[6].parse().map_err(|_| bad())?,
            file: PathBuf::from(f[7]),
        });
    }
    Ok(out)
}

/// What `replay` found: the trace as recorded against the trace through the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Replay {
    pub reads: usize,
    pub bytes: u64,
    /// From the first issue to the last completion, ns.
    pub recorded_ns: u64,
    pub modeled_ns: u64,
    /// Each read's latency (issue to completion), ns: p50, p99, and the sum.
    pub recorded_latency: [u64; 3],
    pub modeled_latency: [u64; 3],
}

/// Run a recorded trace through a model of `spec` in virtual time. Closed loop (`open`
/// false): each worker issues its reads in their recorded order, each after the one before it
/// completed plus the gap it left on the recording (its think time), so a slower device
/// stretches the trace; dependencies between workers (a reader waiting on a read-ahead) are
/// not known and not kept. Open loop: each read is issued at its recorded time. Files are
/// numbered in order of first appearance. Deterministic.
pub fn replay(spec: &DeviceSpec, trace: &[TracedRead], open: bool) -> Replay {
    let dev = Device::new(DeviceSpec {
        virtual_time: true,
        ..*spec
    });
    let mut files: Vec<&PathBuf> = Vec::new();
    let mut ids: Vec<u64> = Vec::with_capacity(trace.len());
    for r in trace {
        let id = match files.iter().position(|f| **f == r.file) {
            Some(i) => i,
            None => {
                files.push(&r.file);
                files.len() - 1
            }
        };
        ids.push(id as u64);
    }
    let t0 = trace.iter().map(|r| r.issued_ns).min().unwrap_or(0);
    // Per worker, its reads in issue order.
    let mut workers: Vec<(u32, Vec<usize>)> = Vec::new();
    let mut order: Vec<usize> = (0..trace.len()).collect();
    order.sort_by_key(|&i| (trace[i].issued_ns, i));
    for i in order {
        match workers.iter_mut().find(|w| w.0 == trace[i].worker) {
            Some(w) => w.1.push(i),
            None => workers.push((trace[i].worker, vec![i])),
        }
    }
    workers.sort_by_key(|w| w.0);
    // Each worker: next read's index into its list and when it issues.
    let mut next: Vec<(usize, u64)> = workers
        .iter()
        .map(|w| (0, trace[w.1[0]].issued_ns - t0))
        .collect();
    let mut modeled = Vec::with_capacity(trace.len());
    let mut end = 0u64;
    while let Some(w) = (0..workers.len())
        .filter(|&w| next[w].0 < workers[w].1.len())
        .min_by_key(|&w| (next[w].1, w))
    {
        let (k, issue) = next[w];
        let i = workers[w].1[k];
        let r = &trace[i];
        let done = dev.place(issue, ids[i], r.at, r.len);
        modeled.push(done - issue);
        end = end.max(done);
        next[w] = (k + 1, 0);
        if let Some(&j) = workers[w].1.get(k + 1) {
            next[w].1 = if open {
                trace[j].issued_ns - t0
            } else {
                done + trace[j].issued_ns.saturating_sub(r.done_ns)
            };
        }
    }
    let mut recorded: Vec<u64> = trace
        .iter()
        .map(|r| r.done_ns.saturating_sub(r.issued_ns))
        .collect();
    let pct = |v: &mut Vec<u64>| -> [u64; 3] {
        if v.is_empty() {
            return [0; 3];
        }
        v.sort_unstable();
        let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
        [at(0.5), at(0.99), v.iter().sum()]
    };
    Replay {
        reads: trace.len(),
        bytes: trace.iter().map(|r| r.len).sum(),
        recorded_ns: trace.iter().map(|r| r.done_ns).max().unwrap_or(t0) - t0,
        modeled_ns: end,
        recorded_latency: pct(&mut recorded),
        modeled_latency: pct(&mut modeled),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Closed-loop random 4 KiB reads at queue depth `qd` in virtual time: reads a second.
    fn iops(spec: &DeviceSpec, qd: usize, len: u64, contiguous: bool) -> f64 {
        let dev = Device::new(*spec);
        let mut free = vec![0u64; qd];
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let n: u64 = 20_000;
        for k in 0..n {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let (i, &t) = free
                .iter()
                .enumerate()
                .min_by_key(|&(i, &t)| (t, i))
                .unwrap();
            // A 4 GiB file, as the disk was measured: offsets aligned to the read.
            let at = if contiguous {
                k * len
            } else {
                (x % (4 << 30)) / len * len
            };
            free[i] = dev.place(t, 0, at, len);
        }
        n as f64 / (*free.iter().max().unwrap() as f64 / 1e9)
    }

    #[test]
    fn the_sata_preset_matches_the_measured_ssd() {
        // Measured unbuffered, one handle per thread: 4,675 / 18,180 / 55,720 / 52,847 IOPS
        // at QD 1/4/16/64 (IoRing 61-69k at 16-64); sequential 1 MiB QD1 412 MB/s.
        let s = DeviceSpec::preset("sata-ssd").unwrap();
        for (qd, measured, tol) in [
            (1, 4_675.0, 0.05),
            (4, 18_180.0, 0.05),
            (16, 55_720.0, 0.10),
            (64, 61_000.0, 0.10),
        ] {
            let got = iops(&s, qd, 4096, false);
            assert!(
                (got / measured - 1.0).abs() <= tol,
                "QD{qd}: {got:.0} IOPS against {measured}"
            );
        }
        let seq = iops(&s, 1, 1 << 20, true) * (1 << 20) as f64 / 1e6;
        assert!((seq / 412.0 - 1.0).abs() <= 0.05, "{seq:.0} MB/s");
        // Pages one after another at QD1: 35 us each, as the planner run read without
        // read-ahead (31-42 us a page, its CPU work included).
        let page = 1e6 / iops(&s, 1, 4096, true);
        assert!((30.0..40.0).contains(&page), "{page:.1} us a page");
    }

    #[test]
    fn a_hard_drive_seeks_by_distance_and_reads_on_in_place() {
        let s = DeviceSpec::preset("hdd").unwrap();
        let seek = s.seek.unwrap();
        // Over the whole drive: 79 IOPS give or take.
        let full = Seek {
            file_gap: 0,
            ..seek
        };
        let s_full = DeviceSpec {
            seek: Some(full),
            ..s
        };
        let dev = Device::new(s_full);
        let mut x = 1u64;
        let mut t = 0;
        for _ in 0..5_000 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            t = dev.place(t, 0, (x >> 1) % full.span / 4096 * 4096, 4096);
        }
        let per = t as f64 / 5_000.0 / 1e6;
        assert!((10.0..15.0).contains(&per), "{per:.2} ms a random read");
        // In place: the next page costs only its transfer and the command.
        let dev = Device::new(s);
        let a = dev.place(0, 1, 0, 4096);
        let b = dev.place(a, 1, 4096, 4096);
        assert_eq!(b - a, 100_000 + 4096 * 1_000_000_000 / 150_000_000);
        // One slot: two reads issued together take turns.
        let c = dev.place(b, 1, 1 << 30, 4096);
        let d = dev.place(b, 1, 0, 4096);
        assert!(d >= c + seek.rotation_ns, "{c} {d}");
    }

    #[test]
    fn the_link_and_the_slots_are_shared() {
        // 4 slots, a 4 KiB transfer of 4 us, 100 us a command: 8 reads at once finish in two
        // rounds, and the transfers queue on the link.
        let s = DeviceSpec::parse("qd=4,lat_us=100,mbps=1024").unwrap();
        let dev = Device::new(s);
        let done: Vec<u64> = (0..8).map(|i| dev.place(0, 0, i * 4096, 4096)).collect();
        assert_eq!(done[0], 104_000);
        assert_eq!(done[1], 108_000, "the second transfer waits for the first");
        assert_eq!((done[4], done[7]), (208_000, 220_000), "{done:?}");
    }

    #[test]
    fn an_ssd_reads_a_stream_faster_than_scattered_pages() {
        let s = DeviceSpec::preset("sata-ssd").unwrap();
        let page = 4096 * 1_000_000_000 / s.bytes_per_s;
        let dev = Device::new(s);
        let a = dev.place(0, 7, 0, 4096);
        assert_eq!(a, s.latency_ns + page, "the first read starts no stream");
        let b = dev.place(a, 7, 4096, 4096);
        assert_eq!(b - a, 25_000 + page, "the next page continues it");
        // A page skipped: no longer a stream. Another file's page in between does not break
        // one, nor do up to STREAMS - 1 other streams.
        let c = dev.place(b, 7, 3 * 4096, 4096);
        assert_eq!(c - b, s.latency_ns + page);
        let mut t = c;
        for f in 0..STREAMS as u64 - 1 {
            t = dev.place(t, 100 + f, 0, 4096);
        }
        let d = dev.place(t, 7, 4 * 4096, 4096);
        assert_eq!(d - t, 25_000 + page);
    }

    #[test]
    fn virtual_clocks_follow_waits() {
        let dev = Device::new(DeviceSpec::parse("sata-ssd,virtual").unwrap());
        dev.read(1, 0, 4096);
        let one = dev.end_ns();
        assert_eq!(one, 205_000 + 4096 * 1000 / 420);
        // A read-ahead of 13 runs placed at once, then a demand read that queues behind it.
        let last = dev.start((0..13).map(|i| (1, (i + 1) * 65536, 65536)));
        dev.read(1, 1 << 30, 4096);
        assert!(dev.end_ns() > last, "the demand read waited for a slot");
        dev.waited(last);
        // Another thread starts at the latest completion waited for.
        let floor = dev.state().floor;
        std::thread::scope(|s| {
            s.spawn(|| {
                dev.read(1, 0, 4096);
            });
        });
        assert!(dev.end_ns() >= floor + 205_000);
        dev.settle();
        let floor = dev.state().floor;
        assert_eq!(floor, dev.end_ns());
    }

    #[test]
    fn specs_parse_and_print_back() {
        for s in [
            "sata-ssd",
            "nvme,virtual",
            "hdd,mode=virtual",
            "nas",
            "qd=32,lat_us=200,mbps=500",
            "hdd,mbps=120,seek_max_us=20000",
        ] {
            let spec = DeviceSpec::parse(s).unwrap();
            assert_eq!(DeviceSpec::parse(&spec.to_string()).unwrap(), spec, "{s}");
        }
        assert_eq!(
            DeviceSpec::parse("sata-ssd,qd=4").unwrap().slots,
            4,
            "overrides after a preset"
        );
        assert!(DeviceSpec::parse("floppy").is_err());
        assert!(DeviceSpec::parse("qd=x").is_err());
        assert!(
            DeviceSpec::parse("qd=1e10").is_err(),
            "no gigabytes of slots"
        );
        assert!(DeviceSpec::parse("sata-ssd,warp=9").is_err());
        assert_eq!(
            DeviceSpec::latency_only(200),
            DeviceSpec::parse("lat_us=200").unwrap()
        );
    }

    #[test]
    fn a_trace_replays_the_same_every_time_and_reads_back() {
        let mut trace = Vec::new();
        for w in 0..3u32 {
            for k in 0..50u64 {
                let issued = k * 300_000 + w as u64 * 1_000;
                trace.push(TracedRead {
                    issued_ns: issued,
                    done_ns: issued + 220_000,
                    worker: w,
                    kind: if w == 0 {
                        ReadKind::Demand
                    } else {
                        ReadKind::Ahead
                    },
                    file: PathBuf::from(format!("/x/seg{}", k % 2)),
                    at: (k * 7 + w as u64) * 4096,
                    len: 4096,
                });
            }
        }
        let mut text = Vec::new();
        write_trace(&mut text, &trace).unwrap();
        let back = parse_trace(std::str::from_utf8(&text).unwrap()).unwrap();
        assert_eq!(back, trace);
        let ssd = DeviceSpec::preset("sata-ssd").unwrap();
        let a = replay(&ssd, &trace, false);
        assert_eq!(a, replay(&ssd, &trace, false));
        assert_eq!(a.reads, 150);
        // Three workers on a 13-slot SSD: each read takes the device's QD1 time.
        assert_eq!(a.modeled_latency[0], 205_000 + 4096 * 1000 / 420);
        // On a one-slot hard drive the workers queue and seek: the trace stretches.
        let hdd = replay(&DeviceSpec::preset("hdd").unwrap(), &trace, false);
        assert!(hdd.modeled_ns > 10 * a.modeled_ns, "{hdd:?} {a:?}");
        // Open loop: the last three reads issue at their recorded times, 14.700-14.702 ms, and
        // their transfers of 9.1 us each take the link in turn after 205 us.
        let open = replay(&ssd, &trace, true);
        assert_eq!(
            open.modeled_ns,
            14_700_000 + 205_000 + 3 * (4096 * 1000 / 420)
        );
    }
}
