//! How far back the drives' change journals reach, and how large one must be for a week.
//!
//! A start reads from the journal what changed while the app was closed (`journal`), as long as
//! the journal still has it. Windows makes one of 32 MB as a rule, which a busy drive fills in
//! some hours, and a drive that Windows is not on may have none at all: the start then looks at
//! every folder. A larger journal costs the space it takes and nothing else, but only an
//! administrator may make it so: `admin::lengthen_journals` does, once the person asks.

use std::path::PathBuf;
use std::time::Duration;

const DAY: u64 = 24 * 60 * 60;
const WEEK: Duration = Duration::from_secs(7 * DAY);

/// What a journal is made to hold at least: how fast it fills may not be known yet.
const LEAST: u64 = 512 << 20;
/// And at most, together with a hundredth of the drive.
const MOST: u64 = 4 << 30;

/// The change journal of a drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalReach {
    /// The drive's root folder.
    pub drive: PathBuf,
    /// The volume's own number, as in `\\?\Volume{...}`.
    pub volume: [u8; 16],
    /// How large the journal may grow, in bytes: 0 when the drive keeps none.
    pub size: u64,
    /// The bytes written to it a day, over its whole life; `None` when it is too young to tell.
    pub per_day: Option<u64>,
    /// The size that holds a week, as far as the drive has room for it.
    pub wanted: u64,
}

impl JournalReach {
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    fn new(
        drive: PathBuf,
        volume: [u8; 16],
        size: u64,
        per_day: Option<u64>,
        room: u64,
    ) -> JournalReach {
        let week = per_day.unwrap_or(0).saturating_mul(7);
        let wanted = week.max(LEAST).min(most(room));
        JournalReach {
            drive,
            volume,
            size,
            per_day,
            // In whole mebibytes, which every cluster size divides.
            wanted: wanted.next_multiple_of(1 << 20).min(most(room)),
        }
    }

    /// How long the changes in it reach back once it is full.
    pub fn holds(&self) -> Option<Duration> {
        self.lasts(self.size)
    }

    /// The same, were it as large as `wanted`.
    pub fn would_hold(&self) -> Option<Duration> {
        self.lasts(self.wanted)
    }

    fn lasts(&self, size: u64) -> Option<Duration> {
        let day = self.per_day?;
        let seconds = u128::from(size) * u128::from(DAY) / u128::from(day.max(1));
        Some(Duration::from_secs(seconds.try_into().unwrap_or(u64::MAX)))
    }

    /// Whether it falls short of a week, and being made larger would help enough to bother the
    /// person with it: by a quarter, so that a drive a little busier than when its journal was
    /// made larger is not brought up again.
    pub fn is_short(&self) -> bool {
        let gains = self.wanted > self.size.saturating_add(self.size / 4);
        gains && self.holds().is_none_or(|h| h < WEEK)
    }
}

/// The largest that the journal of a drive of `room` bytes is made, whoever asks.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn most(room: u64) -> u64 {
    (room / 100).min(MOST) >> 20 << 20
}

/// The bytes a day written to a journal that has `written` in all. Windows numbers a journal by
/// the time it was made, in units of 100 ns since 1601: `id`. `now` is in Unix seconds.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn per_day(id: u64, written: u64, now: i64) -> Option<u64> {
    const YEAR_2000: i64 = 946_684_800;
    let made = i64::try_from(id / 10_000_000).ok()? - 11_644_473_600;
    // Not a time after all.
    if made < YEAR_2000 {
        return None;
    }
    let age = u64::try_from(now - made).ok().filter(|&a| a >= DAY)?;
    u64::try_from(u128::from(written) * u128::from(DAY) / u128::from(age)).ok()
}

/// The journals of the NTFS drives of this computer that `roots` are on, by drive. Empty on
/// other systems. Asks the drives: a sleeping disk can take seconds.
pub fn journal_reach(roots: &[PathBuf]) -> Vec<JournalReach> {
    #[cfg(windows)]
    {
        use std::collections::BTreeMap;
        use std::os::windows::ffi::OsStringExt;
        let mut all = BTreeMap::new();
        for r in roots {
            let Some((volume, _)) = crate::admin::place(r) else {
                continue;
            };
            let drive = crate::space::drive_of(r).map(|d| std::ffi::OsString::from_wide(&d));
            let Some(drive) = drive.map(PathBuf::from) else {
                continue;
            };
            let room = crate::Drive::at(&drive).map(|d| d.total);
            let (Some(room), Ok(now)) = (room, crate::journal::state_of(&drive)) else {
                continue;
            };
            let (size, per_day) = now.map_or((0, None), |j| {
                let written = u64::try_from(j.next - j.lowest).unwrap_or(0);
                (j.size, per_day(j.id, written, oskit::now()))
            });
            let j = JournalReach::new(drive.clone(), volume, size, per_day, room);
            all.entry(drive).or_insert(j);
        }
        all.into_values().collect()
    }
    #[cfg(not(windows))]
    {
        let _ = roots;
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn of(size: u64, per_day: Option<u64>, room: u64) -> JournalReach {
        JournalReach::new("C:\\".into(), [0; 16], size, per_day, room)
    }

    #[test]
    fn a_week_is_wanted_within_what_the_drive_has_room_for() {
        // A busy system drive: some hours now.
        let j = of(32 * MB, Some(220 * MB), 1000 * GB);
        assert_eq!(j.wanted, 7 * 220 * MB);
        assert!(j.is_short());
        assert_eq!(j.holds().unwrap().as_secs() / 60, 209);
        assert_eq!(j.would_hold(), Some(WEEK));
        // Very busy: no more than 4 GB. A small drive: no more than a hundredth of it.
        assert_eq!(of(32 * MB, Some(GB), 1000 * GB).wanted, 4 * GB);
        assert_eq!(of(32 * MB, Some(GB), 100 * GB).wanted, GB);
        // None, or too young a one to say how fast it fills.
        for size in [0, 32 * MB] {
            let j = of(size, None, 1000 * GB);
            assert_eq!((j.wanted, j.holds()), (512 * MB, None));
            assert!(j.is_short());
        }
    }

    #[test]
    fn one_that_reaches_far_enough_is_left_as_it_is() {
        let week = of(7 * 220 * MB, Some(220 * MB), 1000 * GB);
        assert!(!week.is_short());
        // A quiet drive, whose small journal holds a year.
        assert!(!of(32 * MB, Some(MB / 10), 1000 * GB).is_short());
        assert!(!of(32 * MB, Some(0), 1000 * GB).is_short());
        // Little more is no use.
        assert!(!of(3500 * MB, Some(GB), 1000 * GB).is_short());
        assert!(of(3 * GB, Some(GB), 1000 * GB).is_short());
        // No room for a larger one.
        assert!(!of(0, None, 50 * MB).is_short());
    }

    #[test]
    fn a_journal_s_number_says_when_it_was_made() {
        let now = 1_790_000_000;
        let id = |made: i64| (made + 11_644_473_600) as u64 * 10_000_000;
        let ten_days = id(now - 10 * DAY as i64);
        assert_eq!(per_day(ten_days, 2200 * MB, now), Some(220 * MB));
        // Made today, in the future, or numbered some other way.
        for id in [id(now - 3600), id(now + 3600), 77, u64::MAX] {
            assert_eq!(per_day(id, GB, now), None);
        }
    }
}
