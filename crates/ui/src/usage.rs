//! The app's own use of the machine, for the bottom bar: its memory, the saved index on disk,
//! and its share of the processor.
//!
//! Sampled every `EVERY` while the full window shows the readout and something happens in it, and
//! `QUIET` times more: a window left alone then neither wakes nor draws (`reads`). A sample reads two process
//! counters (on Linux `/proc/self/status` and `getrusage`, on Windows two kernel32 calls). The
//! disk figure lists the save folder, whose drive may be asleep: that is done off the window's
//! thread (`App::sample_usage`), when the index changed, at most every `DISK_EVERY`, and once
//! more after `DISK_SETTLED`, by when what changed is saved.

use std::time::{Duration, Instant};

/// How often the readout refreshes.
pub const EVERY: Duration = Duration::from_secs(3);
/// How many readings are taken after the last thing that happened: the last of them are of a
/// time when nothing did.
pub const QUIET: u8 = 4;
/// A share of the processor, in percent, that says the app is at work though its window hears
/// nothing of it: the readings go on.
const BUSY: f32 = 1.0;
/// How often the save folder is listed again.
const DISK_EVERY: Duration = Duration::from_secs(30);
/// How long after it the save folder is listed once more though the index did not change since:
/// what changed last is written to it a minute or so later.
const DISK_SETTLED: Duration = Duration::from_secs(150);
/// The processor's share is over a time from this long, less of which says how busy the app was
/// drawing the figure,
const CPU_LEAST: Duration = Duration::from_secs(1);
/// to this long: over the hour that nobody looked, it would say nothing of now.
const CPU_MOST: Duration = Duration::from_secs(15);

/// One reading. Each part is `None` where the system would not say.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// Bytes of RAM the process holds for itself: index, window, fonts, pictures and the graphics
    /// driver's buffers alike, without shared pages such as system libraries.
    pub ram: Option<u64>,
    /// Bytes the saved index takes on disk.
    pub disk: Option<u64>,
    /// Percent of the whole machine (all cores) used since the reading before, as Task
    /// Manager counts it; `None` on the first reading.
    pub cpu: Option<f32>,
}

#[derive(Debug, Default)]
pub struct Sampler {
    /// When the last reading was taken, the processor time used by then, and the share it gave.
    last_cpu: Option<(Instant, Duration, Option<f32>)>,
    /// When the save folder was last listed, the index's generation then, and whether that was
    /// a while after it changed.
    disk: Option<(Instant, u64, bool)>,
}

impl Sampler {
    /// A reading, with `disk` as last listed.
    pub fn sample(&mut self, disk: Option<u64>) -> Usage {
        let ram = engine::private_resident_memory();
        let cpu = self.cpu(Instant::now(), cpu_time());
        Usage { ram, disk, cpu }
    }

    /// The processor's share, of `used` by `now`. The bottom bar and the status panel both ask,
    /// each in its own time: one right after the other gets the same.
    fn cpu(&mut self, now: Instant, used: Option<Duration>) -> Option<f32> {
        let used = used?;
        let cpu = match self.last_cpu {
            Some((at, _, was)) if now.duration_since(at) < CPU_LEAST => return was,
            Some((at, before, _)) if now.duration_since(at) <= CPU_MOST => {
                share(used.saturating_sub(before), now.duration_since(at), cores())
            }
            _ => None,
        };
        self.last_cpu = Some((now, used, cpu));
        cpu
    }

    /// Whether to list the save folder again: the index, at `generation`, changed since it last
    /// was, and that is a while ago; or what changed last is saved by now.
    pub fn disk_due(&mut self, generation: u64) -> bool {
        let (due, settled) = match self.disk {
            Some((at, then, _)) if then != generation => (at.elapsed() >= DISK_EVERY, false),
            Some((at, _, settled)) => (!settled && at.elapsed() >= DISK_SETTLED, true),
            None => (true, false),
        };
        if due {
            self.disk = Some((Instant::now(), generation, settled));
        }
        due
    }

    /// Forget the readings, so that the next one starts afresh (the readout was hidden).
    pub fn reset(&mut self) {
        *self = Sampler::default();
    }
}

/// Processor time over wall time, as a percent of all `cores`.
fn share(used: Duration, wall: Duration, cores: u32) -> Option<f32> {
    if wall.is_zero() || cores == 0 {
        return None;
    }
    let p = used.as_secs_f64() / wall.as_secs_f64() / f64::from(cores) * 100.0;
    Some(p.clamp(0.0, 100.0) as f32)
}

fn cores() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

/// The readout's words: "RAM 142 MB · Disk 88 MB · CPU 0.4%", leaving out what is unknown and
/// an index that is not saved.
pub fn words(u: &Usage) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(b) = u.ram.filter(|&b| b > 0) {
        parts.push(format!("RAM {}", crate::data::size(b)));
    }
    if let Some(b) = u.disk.filter(|&b| b > 0) {
        parts.push(format!("Disk {}", crate::data::size(b)));
    }
    if let Some(p) = u.cpu {
        parts.push(format!("CPU {}", percent(p)));
    }
    parts.join("  \u{b7}  ")
}

/// Whether the readout has a place in the window: not switched off, nor in the summon window or
/// a narrow one (a phone's too), whose bar has no room for it.
pub fn shows(app: &crate::App) -> bool {
    app.show_usage && !app.summon && !app.narrow()
}

/// Whether to go on taking readings for the readout.
pub fn reads(app: &crate::App) -> bool {
    let busy = |u: Usage| u.cpu.is_some_and(|share| share >= BUSY);
    shows(app) && (app.usage_left > 0 || app.usage.is_some_and(busy))
}

/// How wide the readout is in the bar; `None` while it is hidden.
pub(crate) fn width(app: &crate::App) -> Option<f32> {
    let words = words(&app.usage.filter(|_| shows(app))?);
    (!words.is_empty()).then(|| crate::view::sans_width(&words, crate::tokens::CAPTION))
}

/// The readout as the full window's bottom bars show it (the list's and the settings
/// screen's), quiet, with what it counts in a tooltip; `None` while it is hidden (`shows`).
pub(crate) fn readout(app: &crate::App) -> Option<iced::Element<'_, crate::Message>> {
    let u = app.usage.filter(|_| shows(app))?;
    let words = words(&u);
    if words.is_empty() {
        return None;
    }
    let t = app.tokens;
    Some(crate::view::tip(
        t,
        crate::view::label(words, crate::tokens::CAPTION, t.ink_faint),
        "Dizzy Spell's own memory (working set), its index on disk, and its share of all \
         processor cores over the last few seconds. Hide it in Settings.",
        iced::widget::tooltip::Position::Top,
    ))
}

/// A share as the readout says it: tenths below 10%, whole above; a busy-but-tiny share never
/// reads as nothing.
fn percent(p: f32) -> String {
    if p <= 0.0 {
        "0%".to_string()
    } else if p < 0.1 {
        "<0.1%".to_string()
    } else if p < 10.0 {
        format!("{p:.1}%")
    } else {
        format!("{p:.0}%")
    }
}

/// Processor time the whole process has used, user and kernel, all threads.
#[cfg(unix)]
fn cpu_time() -> Option<Duration> {
    // SAFETY: an all-zero rusage is a valid value of the plain C struct.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: getrusage writes one rusage into `r`, which lives across the call.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) } != 0 {
        return None;
    }
    let tv = |t: libc::timeval| {
        Duration::from_secs(t.tv_sec.max(0) as u64) + Duration::from_micros(t.tv_usec.max(0) as u64)
    };
    Some(tv(r.ru_utime) + tv(r.ru_stime))
}

#[cfg(windows)]
fn cpu_time() -> Option<Duration> {
    let t = crate::win::process_times()?;
    Some(Duration::from_nanos(t.used.saturating_mul(100)))
}

#[cfg(not(any(unix, windows)))]
fn cpu_time() -> Option<Duration> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_is_of_all_cores() {
        let s = |used_ms, wall_ms, cores| {
            share(
                Duration::from_millis(used_ms),
                Duration::from_millis(wall_ms),
                cores,
            )
        };
        assert_eq!(s(3000, 3000, 1), Some(100.0));
        assert_eq!(s(3000, 3000, 4), Some(25.0));
        assert_eq!(s(0, 3000, 4), Some(0.0));
        // Counters that run ahead of the clock never read above the whole machine.
        assert_eq!(s(9000, 3000, 2), Some(100.0));
        assert_eq!(s(10, 0, 4), None);
    }

    #[test]
    fn nothing_is_read_where_no_readout_shows() {
        let mut app = crate::App::blank(engine::Engine::new(Vec::new()));
        app.width = crate::tokens::NARROW - 1.0;
        let _ = app.update(crate::Message::SampleUsage);
        assert_eq!(app.usage, None);
        app.width = crate::tokens::NARROW;
        let _ = app.update(crate::Message::SampleUsage);
        assert!(app.usage.is_some());
    }

    #[test]
    fn a_window_left_alone_is_read_a_few_times_more() {
        let mut app = crate::App::blank(engine::Engine::new(Vec::new()));
        app.width = crate::tokens::NARROW;
        let read = |app: &mut crate::App, cpu| {
            let _ = app.update(crate::Message::SampleUsage);
            app.usage.as_mut().unwrap().cpu = Some(cpu);
        };
        for _ in 0..QUIET {
            assert!(reads(&app));
            read(&mut app, 0.2);
        }
        assert!(!reads(&app));
        // The first after a pause has no share of its own and keeps that one's.
        app.sampler.reset();
        let _ = app.update(crate::Message::SampleUsage);
        assert_eq!(app.usage.unwrap().cpu, Some(0.2));
        // At work with nothing said to the window.
        read(&mut app, 30.0);
        assert!(reads(&app));
        read(&mut app, 0.0);
        assert!(!reads(&app));
        let _ = app.update(crate::Message::CloseMenu);
        assert!(reads(&app));
    }

    #[test]
    fn words_leave_out_what_is_unknown() {
        let u = Usage {
            ram: Some(150 << 20),
            disk: None,
            cpu: Some(0.04),
        };
        assert_eq!(words(&u), "RAM 150 MB  \u{b7}  CPU <0.1%");
        assert_eq!(words(&Usage::default()), "");
        let u = Usage {
            ram: None,
            disk: Some(88 << 20),
            cpu: Some(12.4),
        };
        assert_eq!(words(&u), "Disk 88 MB  \u{b7}  CPU 12%");
        assert_eq!(percent(1.24), "1.2%");
    }

    #[test]
    fn a_sample_reads_this_process() {
        let mut s = Sampler::default();
        let first = s.sample(Some(7));
        assert_eq!(first.cpu, None, "no reading before the first");
        assert_eq!(first.disk, Some(7));
        if cfg!(any(target_os = "linux", windows)) {
            assert!(first.ram.is_some_and(|b| b > 0));
            // Burn a little processor time so the second reading has something to count.
            let mut x = 0u64;
            for i in 0..2_000_000u64 {
                x = x.wrapping_mul(31).wrapping_add(i);
            }
            std::hint::black_box(x);
            assert_eq!(s.sample(None).cpu, None, "too soon to tell");
            s.last_cpu.as_mut().unwrap().0 -= CPU_LEAST;
            assert!(s.sample(None).cpu.is_some());
        }
    }

    #[test]
    fn the_processor_s_share_is_of_the_last_seconds() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let all = |n: u64| Some(ms(n * u64::from(cores())));
        let mut s = Sampler::default();
        assert_eq!(s.cpu(t, all(0)), None);
        assert_eq!(s.cpu(t + ms(2000), all(1000)), Some(50.0));
        // The other reader, 5 ms later, all of them busy.
        assert_eq!(s.cpu(t + ms(2005), all(1005)), Some(50.0));
        assert_eq!(s.cpu(t + ms(4000), all(1000)), Some(0.0));
        // Nobody looked for a minute: not that minute's share.
        assert_eq!(s.cpu(t + ms(64_000), all(40_000)), None);
        assert_eq!(s.cpu(t + ms(66_000), all(41_000)), Some(50.0));
    }

    #[test]
    fn the_save_folder_is_listed_again_only_after_a_change_and_a_while() {
        let mut s = Sampler::default();
        assert!(s.disk_due(1));
        assert!(!s.disk_due(1) && !s.disk_due(2));
        let wait = |s: &mut Sampler, d| s.disk.as_mut().unwrap().0 -= d;
        wait(&mut s, DISK_EVERY);
        assert!(!s.disk_due(1), "nothing changed");
        assert!(s.disk_due(2));
        // The change is saved by then: once more, and no more than that.
        wait(&mut s, DISK_SETTLED);
        assert!(s.disk_due(2));
        wait(&mut s, DISK_SETTLED);
        assert!(!s.disk_due(2));
        assert!(s.disk_due(3));
    }
}
