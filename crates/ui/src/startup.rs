//! Startup timings. With `DIZZY_TRACE_STARTUP`
//! set, the first time each event happens prints `ui.<event><TAB><ms><TAB>ms` to stderr,
//! counted from the start of `main`. Without it, each mark is one atomic load.
//!
//! Each summon is timed too, from the ask: `summon.<event><TAB><ms><TAB>ms`, and what the
//! hidden summon window cost since the last one: `count.hidden_frames` and
//! `count.hidden_views`.
//!
//! A start that someone waited for and that was slow ([`SLOW`] until the window showed, or
//! [`SLOW_INDEX`] until the saved index could be searched) also writes when each step was done
//! to `startup.log` beside the index, traced or not: the Windows build has no console, and the
//! computers that start slowly are not the ones it is developed on. `startup_log` in
//! `advanced.conf` makes that every such start, or none.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::{event, window, Event};

use crate::advanced::{self, StartupLog};

static START: OnceLock<Instant> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);
static SEEN: Mutex<Vec<(&'static str, Duration)>> = Mutex::new(Vec::new());
/// Whether marks are still wanted for the slow-start log: until the window shows and the
/// saved index is open.
static LOGGING: AtomicBool = AtomicBool::new(false);

/// How long from the program's start to its window before the start counts as slow.
const SLOW: Duration = Duration::from_secs(2);
/// The same, to the saved index being open for searching.
const SLOW_INDEX: Duration = Duration::from_secs(5);
/// The slow-start log, newest at the end, and the size it is cut back past.
const LOG: &str = "startup.log";
const LOG_MAX: u64 = 64 << 10;

/// Call first thing in `main`.
pub fn start() {
    START.get_or_init(Instant::now);
    ON.store(
        std::env::var_os("DIZZY_TRACE_STARTUP").is_some(),
        Ordering::Relaxed,
    );
}

/// Someone waits for this start's window: log it if it is slow, unless `advanced.conf` has
/// another word on it.
pub fn waited_for() {
    LOGGING.store(
        advanced::get().startup_log != StartupLog::Never,
        Ordering::Relaxed,
    );
}

/// Note that `event` happened, the first time only.
pub fn mark(event: &'static str) {
    let on = ON.load(Ordering::Relaxed);
    if !on && !LOGGING.load(Ordering::Relaxed) {
        return;
    }
    let mut seen = SEEN.lock().unwrap();
    if seen.iter().any(|(e, _)| *e == event) {
        return;
    }
    let at = START.get().map_or(Duration::ZERO, Instant::elapsed);
    seen.push((event, at));
    if on {
        eprintln!("ui.{event}\t{:.3}\tms", at.as_secs_f64() * 1e3);
    }
}

/// The program's first window shows, drawn with the renderer it got.
pub fn shown() {
    static SHOWN: AtomicBool = AtomicBool::new(false);
    if SHOWN.swap(true, Ordering::Relaxed) {
        return;
    }
    mark("window");
    crate::renderer::made();
    log_if_slow("window", SLOW);
}

/// The saved index can be searched.
pub fn index_open() {
    static OPEN: AtomicBool = AtomicBool::new(false);
    if OPEN.swap(true, Ordering::Relaxed) {
        return;
    }
    mark("index_open");
    log_if_slow("index_open", SLOW_INDEX);
    // The last step the log tells of.
    LOGGING.store(false, Ordering::Relaxed);
}

/// Write this start's steps to the log if someone waited for it and `event` came later than
/// `limit` after the program started.
fn log_if_slow(event: &str, limit: Duration) {
    if !LOGGING.load(Ordering::Relaxed) {
        return;
    }
    let mut steps = SEEN.lock().unwrap().clone();
    let loading = before_main();
    let slow = steps
        .iter()
        .any(|(e, at)| *e == event && *at + loading.unwrap_or_default() >= limit);
    if !slow && advanced::get().startup_log != StartupLog::Always {
        return;
    }
    let (began, graphics) = iced_wgpu::window::compositor::steps();
    if let (Some(began), Some(start)) = (began, START.get()) {
        let from = began.saturating_duration_since(*start);
        steps.extend(graphics.into_iter().map(|(e, at)| (e, from + at)));
    }
    steps.sort_by_key(|(_, at)| *at);
    crate::crash::write(LOG, LOG_MAX, &entry(slow, loading, &steps));
}

/// A start's entry: its steps in order, each with when it was done and how long after the one
/// before.
fn entry(slow: bool, loading: Option<Duration>, steps: &[(&'static str, Duration)]) -> String {
    let mut s = crate::crash::header(if slow { "slow start" } else { "start" });
    if let Some(l) = loading {
        s.push_str(&format!("before main: {} ms\n", l.as_millis()));
    }
    let mut last = Duration::ZERO;
    for (e, at) in steps {
        let took = at.saturating_sub(last).as_millis();
        s.push_str(&format!("{:>7} ms  +{took} ms  {e}\n", at.as_millis()));
        last = *at;
    }
    s.push('\n');
    s
}

/// How long the program was loading before `main` began: the disk reading the exe and its
/// DLLs, and an antivirus looking at them.
#[cfg(windows)]
fn before_main() -> Option<Duration> {
    // What the Unix epoch is, counted from 1601.
    let unix = crate::win::process_times()?
        .created
        .checked_sub(116_444_736_000_000_000)?;
    let made = std::time::UNIX_EPOCH + Duration::from_nanos(unix * 100);
    let up = std::time::SystemTime::now().duration_since(made).ok()?;
    up.checked_sub(START.get()?.elapsed())
}

#[cfg(not(windows))]
fn before_main() -> Option<Duration> {
    None
}

/// Whether timings are printed, so that tracing which costs more than a mark can be left out.
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// When the summon window was last asked for, and the summon events seen since.
static ASKED: Mutex<Option<(Instant, Vec<&'static str>)>> = Mutex::new(None);

/// The summon window was asked for: each `summon_mark` after this counts from now. Every
/// summon is timed, not only the first. Prints `summon.ask<TAB><ms since main><TAB>ms`.
pub fn summon_ask() {
    if !on() {
        return;
    }
    let now = Instant::now();
    *ASKED.lock().unwrap() = Some((now, Vec::new()));
    let ms = START.get().map_or(0.0, |t| (now - *t).as_secs_f64() * 1e3);
    let frames = HIDDEN_FRAMES.swap(0, Ordering::Relaxed);
    let views = HIDDEN_VIEWS.swap(0, Ordering::Relaxed);
    // The clock reading too (on Linux, CLOCK_MONOTONIC), to line the ask up with timings
    // taken outside the program.
    eprintln!(
        "summon.ask\t{ms:.3}\tms\ncount.hidden_frames\t{frames}\ncount.hidden_views\t{views}\n\
         clock.ask\t{now:?}"
    );
}

/// Note that `event` happened, the first time since the summon window was last asked for:
/// prints `summon.<event><TAB><ms since the ask><TAB>ms`.
pub fn summon_mark(event: &'static str) {
    if on() {
        summon_mark_at(event, Instant::now());
    }
}

/// [`summon_mark`] for an event that happened at `at`.
pub fn summon_mark_at(event: &'static str, at: Instant) {
    if !on() {
        return;
    }
    let mut asked = ASKED.lock().unwrap();
    let Some((ask, seen)) = asked.as_mut() else {
        return;
    };
    if seen.contains(&event) {
        return;
    }
    seen.push(event);
    let ms = at.saturating_duration_since(*ask).as_secs_f64() * 1e3;
    eprintln!("summon.{event}\t{ms:.3}\tms");
}

/// The summon window whose first frame is timed.
static SHOWN: Mutex<Option<window::Id>> = Mutex::new(None);
/// The hidden summon window, and the frames and views it cost since the last summon.
static HIDDEN: Mutex<Option<window::Id>> = Mutex::new(None);
static HIDDEN_FRAMES: AtomicU64 = AtomicU64::new(0);
static HIDDEN_VIEWS: AtomicU64 = AtomicU64::new(0);

/// The summon window that shows, if one does.
pub fn summon_window(id: Option<window::Id>) {
    if on() {
        *SHOWN.lock().unwrap() = id;
    }
}

/// The hidden summon window, if there is one.
pub fn hidden_window(id: Option<window::Id>) {
    if on() {
        *HIDDEN.lock().unwrap() = id;
    }
}

/// The hidden summon window's view was built.
pub fn hidden_view() {
    if on() {
        HIDDEN_VIEWS.fetch_add(1, Ordering::Relaxed);
    }
}

/// For `event::listen_raw` while tracing: the summon window's first frame after each ask
/// (`summon.frame`), and the hidden window's frames. A frame's `RedrawRequested` carries the
/// time it began, before the view is drawn and presented. Never a message: one would make
/// every window draw again.
pub fn frames<M>(event: Event, _: event::Status, id: window::Id) -> Option<M> {
    if let Event::Window(window::Event::RedrawRequested(at)) = event {
        if *SHOWN.lock().unwrap() == Some(id) {
            summon_mark_at("frame", at);
        } else if *HIDDEN.lock().unwrap() == Some(id) {
            HIDDEN_FRAMES.fetch_add(1, Ordering::Relaxed);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_start_lists_its_steps_and_what_each_took() {
        let ms = Duration::from_millis;
        let e = entry(
            true,
            Some(ms(700)),
            &[("instance", ms(150)), ("window", ms(2400))],
        );
        assert!(e.starts_with("=== slow start "), "{e}");
        assert!(e.contains("before main: 700 ms\n"), "{e}");
        assert!(e.contains("    150 ms  +150 ms  instance\n"), "{e}");
        assert!(e.contains("   2400 ms  +2250 ms  window\n"), "{e}");
    }
}
