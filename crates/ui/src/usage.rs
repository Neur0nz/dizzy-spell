//! The app's own use of the machine, for the bottom bar: its memory, the saved index on disk,
//! and its share of the processor.
//!
//! Sampled every `EVERY` while the full window shows the readout. A sample reads two process
//! counters (on Linux `/proc/self/status` and `getrusage`, on Windows two kernel32 calls). The
//! disk figure lists the save folder, whose drive may be asleep: that is done off the window's
//! thread (`App::sample_usage`), when the index changed, and at most every `DISK_EVERY`.

use std::time::{Duration, Instant};

/// How often the readout refreshes.
pub const EVERY: Duration = Duration::from_secs(3);
/// How often the save folder is listed again.
const DISK_EVERY: Duration = Duration::from_secs(30);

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
    /// When the last reading was taken and the processor time used by then.
    last_cpu: Option<(Instant, Duration)>,
    /// When the save folder was last listed, and the index's generation then.
    disk: Option<(Instant, u64)>,
}

impl Sampler {
    /// A reading, with `disk` as last listed.
    pub fn sample(&mut self, disk: Option<u64>) -> Usage {
        let now = Instant::now();
        let ram = engine::private_resident_memory();
        let used = cpu_time();
        let cpu = match (self.last_cpu, used) {
            (Some((at, before)), Some(used)) => {
                share(used.saturating_sub(before), now.duration_since(at), cores())
            }
            _ => None,
        };
        self.last_cpu = used.map(|u| (now, u));
        Usage { ram, disk, cpu }
    }

    /// Whether to list the save folder again: the index, at `generation`, changed since it last
    /// was, and that is a while ago.
    pub fn disk_due(&mut self, generation: u64) -> bool {
        let due = match self.disk {
            Some((at, then)) => then != generation && at.elapsed() >= DISK_EVERY,
            None => true,
        };
        if due {
            self.disk = Some((Instant::now(), generation));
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

/// The readout's words: "RAM 142 MB · Disk 88 MB · CPU 0.4%", leaving out what is unknown.
pub fn words(u: &Usage) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(b) = u.ram {
        parts.push(format!("RAM {}", crate::data::size(b)));
    }
    if let Some(b) = u.disk {
        parts.push(format!("Disk {}", crate::data::size(b)));
    }
    if let Some(p) = u.cpu {
        parts.push(format!("CPU {}", percent(p)));
    }
    parts.join("  \u{b7}  ")
}

/// The readout as the full window's bottom bars show it (the list's and the settings
/// screen's), quiet, with what it counts in a tooltip; `None` while it is hidden: switched off,
/// in the summon window, or in a narrow window, where the bar has no room for it.
pub(crate) fn readout(app: &crate::App) -> Option<iced::Element<'_, crate::Message>> {
    let u = app
        .usage
        .filter(|_| app.show_usage && !app.summon && !app.narrow())?;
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
            std::thread::sleep(Duration::from_millis(5));
            assert!(s.sample(None).cpu.is_some());
        }
    }

    #[test]
    fn the_save_folder_is_listed_again_only_after_a_change_and_a_while() {
        let mut s = Sampler::default();
        assert!(s.disk_due(1));
        assert!(!s.disk_due(1) && !s.disk_due(2));
        let long_ago = Instant::now().checked_sub(DISK_EVERY).unwrap();
        s.disk = Some((long_ago, 1));
        assert!(!s.disk_due(1), "nothing changed");
        assert!(s.disk_due(2));
    }
}
