//! What both systems' readings do the same.

use std::sync::Arc;

/// Fewer ticks of the clock than this between two readings say little of what each process
/// took. All processors tick, so on four this is 50 ms on Linux and 80 ms on Windows.
const LEAST_TICKS: u64 = 20;

/// The share of the computer's processor time that something takes, from what it had taken as
/// of one reading and of a later one.
#[derive(Clone, Copy, Default)]
pub struct Meter {
    /// What it had taken, and how much there had been, when the share was last worked out.
    since: Option<(u64, u64)>,
    share: Option<u32>,
}

impl Meter {
    /// The share in thousandths, now that it has taken `used` of `total`, both since they were
    /// first counted. The one before for a reading too soon after another, which then counts
    /// towards the next.
    pub fn read(&mut self, used: u64, total: u64, tick: u64) -> Option<u32> {
        let (used_then, total_then) = *self.since.get_or_insert((used, total));
        // A clock that went back (a processor taken out) starts anew.
        let passed = total.checked_sub(total_then);
        if passed.is_none_or(|t| t >= LEAST_TICKS * tick) {
            self.since = Some((used, total));
        }
        if let Some(passed) = passed.filter(|&t| t >= LEAST_TICKS * tick) {
            let taken = used.saturating_sub(used_then).min(passed);
            self.share = Some((u128::from(taken) * 1000 / u128::from(passed)) as u32);
        }
        self.share
    }
}

/// The most of a command line that is kept, in bytes: some hold whole scripts or class paths.
pub const COMMAND: usize = 512;

/// `text` as a process's command: on one line, and no longer than `COMMAND`.
pub fn command(text: &str) -> Option<Arc<str>> {
    let blank = |c: char| c.is_whitespace() || c.is_control();
    let text = text.trim_start_matches(blank);
    // Cut first: what was within it may then be at its end.
    let text = text[..text.floor_char_boundary(COMMAND)].trim_end_matches(blank);
    if !text.contains(char::is_control) {
        return (!text.is_empty()).then(|| text.into());
    }
    let line = text.replace(char::is_control, " ");
    Some(line.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_is_of_the_time_between_readings() {
        let mut m = Meter::default();
        assert_eq!(m.read(500, 10_000, 1), None);
        assert_eq!(m.read(600, 10_400, 1), Some(250));
        assert_eq!(m.read(600, 10_800, 1), Some(0));
        // More than there was, as two clocks may disagree.
        assert_eq!(m.read(1100, 11_000, 1), Some(1000));
        // Less than before, as Linux's idle time may be.
        assert_eq!(m.read(1000, 12_000, 1), Some(0));
        assert_eq!(m.read(u64::MAX, u64::MAX, 1), Some(1000));
    }

    #[test]
    fn a_reading_too_soon_repeats_the_one_before() {
        let mut m = Meter::default();
        assert_eq!(m.read(0, 0, 10), None);
        assert_eq!(m.read(150, 150, 10), None);
        assert_eq!(m.read(150, 300, 10), Some(500));
        assert_eq!(m.read(150, 300, 10), Some(500));
        // What the early one saw is not lost.
        assert_eq!(m.read(250, 400, 10), Some(500));
        assert_eq!(m.read(250, 700, 10), Some(250));
    }

    #[test]
    fn a_clock_that_went_back_starts_anew() {
        let mut m = Meter::default();
        m.read(0, 1000, 1);
        assert_eq!(m.read(100, 1200, 1), Some(500));
        assert_eq!(m.read(100, 600, 1), Some(500));
        assert_eq!(m.read(200, 1000, 1), Some(250));
    }

    #[test]
    fn a_command_is_one_line_of_bounded_length() {
        assert_eq!(command(""), None);
        assert_eq!(command(" \n\0"), None);
        assert_eq!(command(" sh -c a\nb\tc ").as_deref(), Some("sh -c a b c"));
        let long = command(&"é".repeat(COMMAND)).unwrap();
        assert_eq!(long.len(), COMMAND);
        let odd = command(&format!("x{}", "é".repeat(COMMAND))).unwrap();
        assert_eq!(odd.len(), COMMAND - 1);
        // What is at the end only once the rest is cut off is no more of it than what was before.
        let cut = command(&format!("{}\nmore", "x".repeat(COMMAND - 1))).unwrap();
        assert_eq!(cut.len(), COMMAND - 1);
    }
}
