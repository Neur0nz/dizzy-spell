//! Indexing speed: how hard a walk works, which the person can change while it runs.
//!
//! - `Auto`, the default, is what `polite` describes: a first index walks at full speed,
//!   because nothing can be searched until it is done; every later walk runs behind a
//!   searchable index at low priority, which on an idle PC costs nothing.
//! - `Background` makes every walk low priority, the first one too, and while the PC is in
//!   use lists at most `BUSY_LISTINGS` folders at once. Away from the PC it lists with all its
//!   threads again, still at low priority.
//! - `Fast` drops the low priority for every walk, so that a long catch-up or a walk for new
//!   settings competes with other programs as a first index does.
//!
//! The speed never changes what a walk finds: only how many folders are listed at once and at
//! what priority. More memory would not make a walk faster: in a 50M-entry share-like build
//! (2026-12-06, Linux, 4 cores), saving the first index as it was built took 151 s at a 474 MB
//! peak, while building it whole in RAM took 163 s at 3.4 GB. So no speed changes the memory
//! settings.
//!
//! A walk reads the speed before each batch of folders, so a change applies within a batch.

use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use crate::flight::{FlightNow, Flights};
use std::time::{Duration, Instant};

/// How hard walks work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Speed {
    /// Full speed for a first index; low priority behind a searchable index, as the settings'
    /// `Background::low_priority` says.
    #[default]
    Auto,
    /// Low priority always, and few folders at once while the PC is in use.
    Background,
    /// Normal priority and every thread, for every walk.
    Fast,
}

impl Speed {
    /// Slowest first, as a three-way switch shows them.
    pub const ALL: [Speed; 3] = [Speed::Background, Speed::Auto, Speed::Fast];

    pub fn label(self) -> &'static str {
        match self {
            Speed::Auto => "Auto",
            Speed::Background => "Background",
            Speed::Fast => "Fast",
        }
    }

    /// What it does, in a few words.
    pub fn detail(self) -> &'static str {
        match self {
            Speed::Auto => "full speed first, then gentle",
            Speed::Background => "makes way while you work",
            Speed::Fast => "all threads, normal priority",
        }
    }

    fn code(self) -> u8 {
        match self {
            Speed::Auto => 0,
            Speed::Background => 1,
            Speed::Fast => 2,
        }
    }

    fn of(code: u8) -> Speed {
        match code {
            1 => Speed::Background,
            2 => Speed::Fast,
            _ => Speed::Auto,
        }
    }
}

/// The most folders a `Background` walk lists at once while the PC is in use: two rather than
/// one, so that a slow folder (a share's round trips) does not hold up the rest.
pub const BUSY_LISTINGS: usize = 2;

/// Keyboard or mouse input this recent means the PC is in use (Windows).
#[cfg(windows)]
const INPUT_WITHIN: Duration = Duration::from_secs(60);

/// How often whether the PC is in use is looked at again; between looks, the last answer.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The speed walks follow, shared by every walk of one engine. Cheap to ask: the speed is an
/// atomic, and whether the PC is in use is looked at at most once a `LOOK_EVERY`.
#[derive(Debug, Default)]
pub struct Pace {
    speed: AtomicU8,
    in_use: Mutex<InUse>,
    /// The walks running under this pace, oldest first, for `now`. Usually one, but a
    /// rebuild's walk can run while the old watcher still rescans a share.
    walks: Mutex<Vec<Shown>>,
    /// The most batches a walk under this pace listed at once (tests).
    #[cfg(test)]
    pub(crate) most_seen: std::sync::atomic::AtomicUsize,
}

impl Pace {
    pub fn new() -> Pace {
        Pace::default()
    }

    pub fn speed(&self) -> Speed {
        Speed::of(self.speed.load(Relaxed))
    }

    pub fn set(&self, s: Speed) {
        self.speed.store(s.code(), Relaxed);
    }

    /// Whether a walk's threads should run at low priority now; `auto` is what the walk does
    /// under `Auto`.
    pub fn polite(&self, auto: bool) -> bool {
        match self.speed() {
            Speed::Auto => auto,
            Speed::Background => true,
            Speed::Fast => false,
        }
    }

    /// The most folders a walk lists at once now: no limit, but `BUSY_LISTINGS` under
    /// `Background` while the PC is in use.
    pub fn most_listing(&self) -> usize {
        if self.speed() == Speed::Background && self.in_use() {
            BUSY_LISTINGS
        } else {
            usize::MAX
        }
    }

    /// Whether the person is using the PC: on Windows, keyboard or mouse input within the last
    /// minute; on Linux, which offers no input time to a program without a display server's
    /// help, other programs keeping the CPU busy (`busy_others`). On Android, where /proc/stat
    /// is closed to apps, the phone running warm (`android::busy`). Never elsewhere.
    pub fn in_use(&self) -> bool {
        let mut u = self.in_use.lock().unwrap_or_else(|e| e.into_inner());
        u.look()
    }

    /// A walk under this pace begins: `now` describes it until the guard is dropped, or
    /// while it is the newest walk still running. Its workers report through the guard.
    pub(crate) fn walk_began(
        &self,
        shape: WalkShape,
        flight: Option<Arc<Flights>>,
    ) -> WalkGuard<'_> {
        let counts = Arc::new(Counts::default());
        counts.workers.store(shape.threads, Relaxed);
        self.walks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Shown {
                shape,
                flight,
                began: Instant::now(),
                counts: counts.clone(),
            });
        WalkGuard { pace: self, counts }
    }

    /// The newest walk still running, if one is: how many threads, how busy, and on a share,
    /// how its listings in flight fare.
    pub fn now(&self) -> Option<WalkNow> {
        let w = self.walks.lock().unwrap_or_else(|e| e.into_inner());
        let w = w.last()?;
        let held_back = self.most_listing() != usize::MAX;
        Some(WalkNow {
            took: w.began.elapsed(),
            threads: w.shape.threads,
            most: w.shape.most,
            workers: w.counts.workers.load(Relaxed),
            listing: w.counts.listing.load(Relaxed),
            waiting: w.counts.waiting.load(Relaxed),
            remote: w.shape.remote,
            spinning: w.shape.spinning,
            low_priority: self.polite(w.shape.polite),
            held_back,
            flight: w.flight.as_ref().map(|f| f.now()),
        })
    }

    /// A pace whose PC counts as in use while `flag` is set (tests).
    #[cfg(test)]
    pub(crate) fn fake(flag: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Pace {
        let p = Pace::new();
        p.in_use.lock().unwrap().fake = Some(flag);
        p
    }
}

/// A walk running under a pace, as `Pace::now` describes it.
#[derive(Debug)]
struct Shown {
    shape: WalkShape,
    flight: Option<Arc<Flights>>,
    began: Instant,
    counts: Arc<Counts>,
}

/// One walk's workers, those listing a batch now, and the folders waiting for one.
#[derive(Debug, Default)]
struct Counts {
    workers: AtomicUsize,
    listing: AtomicUsize,
    waiting: AtomicUsize,
}

/// How a walk was set up to run (`walk::Manner`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalkShape {
    pub threads: usize,
    pub most: usize,
    pub remote: bool,
    pub polite: bool,
    pub spinning: bool,
}

/// One walk's place in `Pace::now`: its workers report through it, and dropping it, when the
/// walk ends, takes the walk out.
pub(crate) struct WalkGuard<'a> {
    pace: &'a Pace,
    counts: Arc<Counts>,
}

impl WalkGuard<'_> {
    /// The walk's workers changed: `workers` started, `listing` of them with a batch, and
    /// `waiting` folders not yet taken. Called under the walk's own lock, so cheap stores.
    pub(crate) fn note(&self, workers: usize, listing: usize, waiting: usize) {
        self.counts.workers.store(workers, Relaxed);
        self.counts.listing.store(listing, Relaxed);
        self.counts.waiting.store(waiting, Relaxed);
    }
}

impl Drop for WalkGuard<'_> {
    fn drop(&mut self) {
        let mut w = self.pace.walks.lock().unwrap_or_else(|e| e.into_inner());
        w.retain(|s| !Arc::ptr_eq(&s.counts, &self.counts));
    }
}

/// A walk as it runs, for the status panel (`Pace::now`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalkNow {
    /// Since it began.
    pub took: Duration,
    /// Threads it started with, and the most it may start (more on a share, as more listings
    /// are let in flight; more on a local disk while CPUs sit idle, `walk::grow`).
    pub threads: usize,
    pub most: usize,
    /// Threads started, those listing now, and folders found but not yet listed.
    pub workers: usize,
    pub listing: usize,
    pub waiting: usize,
    /// A root is on a share; the roots are all on hard drives.
    pub remote: bool,
    pub spinning: bool,
    /// Its threads run at low priority now.
    pub low_priority: bool,
    /// `Background` holds it to `BUSY_LISTINGS` folders at once while the PC is in use.
    pub held_back: bool,
    /// Listings in flight on a share, when a root is on one.
    pub flight: Option<FlightNow>,
}

/// What holds a walk back most, as far as can be told from inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// The share stopped answering: its folders wait while it is tried now and then.
    ShareDown,
    /// `Background` while the PC is in use: a few folders at once.
    Pace,
    /// One thread, one folder after another, so a hard drive's head does not seek between
    /// them.
    HardDrive,
    /// The share answers slower than it can: listings queue at the server or on the link.
    ShareQueue,
    /// Round trips to the share: listings take their base latency and more in flight are
    /// being tried.
    RoundTrips,
    /// Threads wait for folders: the tree is found a folder at a time (a deep, narrow tree).
    FewFolders,
    /// Every thread is listing: the drive, or the processor, sets the pace.
    Drive,
}

impl WalkNow {
    /// What holds it back most now.
    pub fn limit(&self) -> Limit {
        if self.flight.is_some_and(|f| f.down.is_some()) {
            return Limit::ShareDown;
        }
        if self.held_back {
            return Limit::Pace;
        }
        if self.spinning && self.threads == 1 {
            return Limit::HardDrive;
        }
        if let Some(f) = self.flight {
            if f.queueing() {
                return Limit::ShareQueue;
            }
            if self.waiting == 0 && f.in_flight < f.limit {
                return Limit::FewFolders;
            }
            return Limit::RoundTrips;
        }
        if self.waiting == 0 && self.listing < self.workers {
            return Limit::FewFolders;
        }
        Limit::Drive
    }
}

#[derive(Debug, Default)]
struct InUse {
    /// When it was last looked at, and the answer.
    at: Option<Instant>,
    answer: bool,
    /// CPU ticks at the last look (Linux): all CPUs' busy and total, and this process's.
    #[cfg(target_os = "linux")]
    ticks: Option<linux::Ticks>,
    #[cfg(test)]
    fake: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl InUse {
    fn look(&mut self) -> bool {
        #[cfg(test)]
        if let Some(f) = &self.fake {
            return f.load(Relaxed);
        }
        let now = Instant::now();
        if self
            .at
            .is_some_and(|at| now.duration_since(at) < LOOK_EVERY)
        {
            return self.answer;
        }
        self.at = Some(now);
        #[cfg(windows)]
        {
            self.answer = crate::polite::windows::since_input().is_some_and(|d| d < INPUT_WITHIN);
        }
        #[cfg(target_os = "linux")]
        {
            let t = linux::Ticks::now();
            self.answer = match (self.ticks, t) {
                (Some(was), Some(t)) => linux::busy_others(was, t),
                _ => false,
            };
            self.ticks = t.or(self.ticks);
        }
        #[cfg(target_os = "android")]
        {
            self.answer = android::now();
        }
        self.answer
    }
}

/// Whether an Android phone should count as in use: it runs warm. The reading comes from the
/// NDK, looked up at run time so that the app still starts on Android versions without it.
/// Not the CPU headroom of Android 16 (`ASystemHealth_getCpuHeadroom`): it may count this
/// app's own threads, so during a walk it could mostly say that the walk is running, where
/// Linux's `busy_others` leaves the app's own work out.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) mod android {
    /// Thermal headroom at or above this is busy: 1.0 is where the phone starts to throttle
    /// (`AThermal_getThermalHeadroom`), so a background walk steps back before it does.
    pub const WARM: f32 = 0.75;

    /// Busy from the thermal headroom; one the phone does not give (None, or NaN while it warms
    /// up) says nothing.
    pub fn busy(thermal: Option<f32>) -> bool {
        thermal.is_some_and(|t| t >= WARM)
    }

    #[cfg(target_os = "android")]
    pub fn now() -> bool {
        busy(thermal::headroom())
    }

    #[cfg(target_os = "android")]
    mod thermal {
        use std::ffi::{c_int, c_void};
        use std::sync::{Mutex, OnceLock};
        use std::time::{Duration, Instant};

        type AcquireManager = unsafe extern "C" fn() -> *mut c_void;
        type GetHeadroom = unsafe extern "C" fn(*mut c_void, c_int) -> f32;

        /// Asked no more often than this: the call is meant to be polled at most about once a
        /// second, and a phone's temperature moves slowly.
        const EVERY: Duration = Duration::from_secs(10);

        /// The thermal manager (API 30) and its headroom call (API 31), when this Android has
        /// them; the manager as an address, so that the pair is `Sync`.
        fn calls() -> Option<(usize, GetHeadroom)> {
            static CALLS: OnceLock<Option<(usize, GetHeadroom)>> = OnceLock::new();
            *CALLS.get_or_init(|| {
                // SAFETY: dlopen and dlsym take NUL-terminated names; each symbol found is cast
                // to the signature thermal.h gives it, and called (the manager) once. The
                // library stays loaded for the process's life (never dlclosed), and the manager
                // is never released.
                unsafe {
                    let lib = libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW);
                    if lib.is_null() {
                        return None;
                    }
                    let acquire = libc::dlsym(lib, c"AThermal_acquireManager".as_ptr());
                    let headroom = libc::dlsym(lib, c"AThermal_getThermalHeadroom".as_ptr());
                    if acquire.is_null() || headroom.is_null() {
                        return None;
                    }
                    let acquire = std::mem::transmute::<*mut c_void, AcquireManager>(acquire);
                    let manager = acquire();
                    (!manager.is_null()).then(|| {
                        (
                            manager as usize,
                            std::mem::transmute::<*mut c_void, GetHeadroom>(headroom),
                        )
                    })
                }
            })
        }

        /// The thermal headroom now (no forecast), as last read within `EVERY`; `None` where
        /// the phone does not give one.
        pub fn headroom() -> Option<f32> {
            static LAST: Mutex<Option<(Instant, Option<f32>)>> = Mutex::new(None);
            let (manager, get) = calls()?;
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, h)) = *last {
                if at.elapsed() < EVERY {
                    return h;
                }
            }
            // SAFETY: the manager came from AThermal_acquireManager and is never released.
            let h = Some(unsafe { get(manager as *mut c_void, 0) }).filter(|v| !v.is_nan());
            *last = Some((Instant::now(), h));
            h
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    /// Clock ticks from /proc: all CPUs' busy and total, this process's own, and the CPUs.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Ticks {
        pub busy: u64,
        pub total: u64,
        pub own: u64,
        pub cpus: u64,
    }

    impl Ticks {
        pub fn now() -> Option<Ticks> {
            let stat = std::fs::read_to_string("/proc/stat").ok()?;
            let own = std::fs::read_to_string("/proc/self/stat").ok()?;
            parse(&stat, &own)
        }
    }

    /// Ticks from the text of /proc/stat and /proc/self/stat.
    pub fn parse(stat: &str, own: &str) -> Option<Ticks> {
        let mut lines = stat.lines();
        let all = lines.next()?.strip_prefix("cpu ")?;
        let f: Vec<u64> = all
            .split_whitespace()
            .filter_map(|x| x.parse().ok())
            .collect();
        // user nice system idle iowait irq softirq steal [guest guest_nice]: guest time is
        // already counted in user and nice.
        let total: u64 = f.iter().take(8).sum();
        let idle = f.get(3).copied().unwrap_or(0) + f.get(4).copied().unwrap_or(0);
        let cpus = lines
            .filter(|l| {
                l.strip_prefix("cpu")
                    .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
            })
            .count() as u64;
        // The command name may hold spaces and parentheses: the fields start after the last
        // ')'. utime and stime are the 14th and 15th fields, the 12th and 13th after it.
        let rest = &own[own.rfind(')')? + 1..];
        let mut g = rest.split_whitespace().skip(11);
        let utime: u64 = g.next()?.parse().ok()?;
        let stime: u64 = g.next()?.parse().ok()?;
        Some(Ticks {
            busy: total.saturating_sub(idle),
            total,
            own: utime + stime,
            cpus: cpus.max(1),
        })
    }

    /// Whether programs other than this one kept the CPUs busy between two looks: more than
    /// half of one CPU on average. An idle desktop, the watcher and the system's housekeeping
    /// stay well under it; a video, a build or a game does not.
    pub fn busy_others(was: Ticks, now: Ticks) -> bool {
        let total = now.total.saturating_sub(was.total);
        if total == 0 {
            return false;
        }
        let others = now
            .busy
            .saturating_sub(was.busy)
            .saturating_sub(now.own.saturating_sub(was.own));
        // others / total > 0.5 / cpus
        others * 2 * now.cpus > total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(threads: usize, remote: bool, spinning: bool) -> WalkShape {
        WalkShape {
            threads,
            most: threads,
            remote,
            polite: false,
            spinning,
        }
    }

    #[test]
    fn a_walk_shows_while_it_runs_and_only_its_own_end_clears_it() {
        let p = Pace::new();
        assert!(p.now().is_none());
        let first = p.walk_began(shape(4, false, false), None);
        first.note(4, 4, 100);
        let n = p.now().unwrap();
        assert_eq!((n.workers, n.listing, n.waiting), (4, 4, 100));
        assert_eq!(n.limit(), Limit::Drive);
        let second = p.walk_began(shape(2, false, false), None);
        drop(first);
        assert_eq!(p.now().unwrap().threads, 2);
        drop(second);
        assert!(p.now().is_none());
    }

    /// A rebuild's walk can run while the old watcher rescans a share under the same pace:
    /// each keeps its own figures, and the end of the newer one shows the older again.
    #[test]
    fn two_walks_at_once_keep_their_own_figures() {
        let p = Pace::new();
        let older = p.walk_began(shape(4, false, false), None);
        let newer = p.walk_began(shape(2, true, false), None);
        older.note(4, 3, 50);
        newer.note(2, 1, 7);
        let n = p.now().unwrap();
        assert_eq!(n.threads, 2, "the newest walk shows");
        assert_eq!((n.workers, n.listing, n.waiting), (2, 1, 7));
        drop(newer);
        let n = p.now().expect("the older walk still runs");
        assert_eq!(n.threads, 4);
        assert_eq!((n.workers, n.listing, n.waiting), (4, 3, 50));
        drop(older);
        assert!(p.now().is_none());
    }

    #[test]
    fn what_holds_a_walk_back() {
        let base = WalkNow {
            took: Duration::ZERO,
            threads: 4,
            most: 4,
            workers: 4,
            listing: 4,
            waiting: 10,
            remote: false,
            spinning: false,
            low_priority: false,
            held_back: false,
            flight: None,
        };
        assert_eq!(base.limit(), Limit::Drive);
        let starved = WalkNow {
            waiting: 0,
            listing: 1,
            ..base
        };
        assert_eq!(starved.limit(), Limit::FewFolders);
        let hd = WalkNow {
            threads: 1,
            spinning: true,
            ..base
        };
        assert_eq!(hd.limit(), Limit::HardDrive);
        assert_eq!(
            WalkNow {
                held_back: true,
                ..hd
            }
            .limit(),
            Limit::Pace
        );
        let ms = Duration::from_millis;
        let f = FlightNow {
            in_flight: 16,
            limit: 16,
            peak: 16,
            base: Some(ms(10)),
            last: Some(ms(12)),
            down: None,
        };
        let share = WalkNow {
            remote: true,
            flight: Some(f),
            ..base
        };
        assert_eq!(share.limit(), Limit::RoundTrips);
        let queued = WalkNow {
            flight: Some(FlightNow {
                last: Some(ms(40)),
                ..f
            }),
            ..share
        };
        assert_eq!(queued.limit(), Limit::ShareQueue);
        let down = WalkNow {
            flight: Some(FlightNow {
                down: Some(ms(9000)),
                ..f
            }),
            ..share
        };
        assert_eq!(down.limit(), Limit::ShareDown);
    }

    #[test]
    fn speeds_keep_their_code() {
        let p = Pace::new();
        assert_eq!(p.speed(), Speed::Auto);
        for s in Speed::ALL {
            p.set(s);
            assert_eq!(p.speed(), s);
        }
    }

    #[test]
    fn polite_and_most_listing_follow_the_speed() {
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let p = Pace::fake(busy.clone());
        assert!(p.polite(true) && !p.polite(false));
        assert_eq!(p.most_listing(), usize::MAX, "Auto never holds back");
        p.set(Speed::Background);
        assert!(p.polite(false));
        assert_eq!(p.most_listing(), BUSY_LISTINGS);
        busy.store(false, Relaxed);
        assert_eq!(
            p.most_listing(),
            usize::MAX,
            "away from the PC, all threads"
        );
        busy.store(true, Relaxed);
        p.set(Speed::Fast);
        assert!(!p.polite(true));
        assert_eq!(p.most_listing(), usize::MAX);
    }

    #[test]
    fn android_busy_when_warm() {
        use super::android::busy;
        assert!(!busy(None), "no reading: not busy");
        assert!(!busy(Some(0.4)));
        assert!(!busy(Some(0.74)), "just under the edge");
        assert!(busy(Some(0.75)), "warm");
        assert!(busy(Some(1.2)), "throttling");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_ticks_and_busy_others() {
        let stat = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 50 0 25 400 25 0 0 0 0 0\n\
                    cpu1 50 0 25 400 25 0 0 0 0 0\nintr 1 2 3\n";
        let own = "1234 (dizzy (x) spell) S 1 1 1 0 -1 0 0 0 0 0 30 10 0 0 20 0 4 0";
        let t = linux::parse(stat, own).unwrap();
        assert_eq!(
            t,
            linux::Ticks {
                busy: 150,
                total: 1000,
                own: 40,
                cpus: 2
            }
        );
        let later = |busy, own| linux::Ticks {
            busy: t.busy + busy,
            total: t.total + 400,
            own: t.own + own,
            cpus: 2,
        };
        // 400 ticks over 2 CPUs: half of one CPU is 100 ticks.
        assert!(!linux::busy_others(t, later(300, 250)), "our own work");
        assert!(!linux::busy_others(t, later(90, 0)));
        assert!(linux::busy_others(t, later(150, 40)));
        assert!(linux::Ticks::now().is_some(), "this machine's /proc");
    }
}
