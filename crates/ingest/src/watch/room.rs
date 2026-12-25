//! How far the user's limit on watched folders falls short of the folders indexed (Linux), and
//! what limit would do.
//!
//! The kernel sets the limit by the memory there is, a hundredth of it, and it holds for all
//! programs of the user together: with 16 GB about 128,000 folders, of which the watcher takes
//! its share (`WatchOptions::watch_share`). A larger limit costs nothing until folders are
//! watched, but only an administrator may set it: `admin::raise_watch_limit` does, once the
//! person asks.

use super::watches::Watches;
use std::path::PathBuf;

/// The bytes that the kernel holds for each folder watched: its inode, which cannot be dropped
/// then, and the watch. Its own reckoning where it sets the limit: 128,399 with 16 GB.
const EACH: u64 = 1314;

/// The limit is raised in steps of this many.
const STEP: u64 = 1 << 16;

/// The user's limit on watched folders, beside the folders there are to watch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WatchRoom {
    /// The folders that all programs of the user may watch together.
    pub limit: u64,
    /// Those that the watcher watches.
    pub watched: u64,
    /// Those it looks at in turn, for want of a watch.
    pub polled: u64,
    /// The limit that lets it watch them all with a quarter more, as far as the memory allows:
    /// all watches there may be take a tenth of it at most.
    pub wanted: u64,
    /// The watcher's share of the limit.
    pub share: f64,
}

impl WatchRoom {
    pub(super) fn new(limit: u64, share: f64, watched: u64, polled: u64, memory: u64) -> WatchRoom {
        let more = |n: u64| n + n / 4;
        let all = (more(watched + polled) as f64 / share) as u64;
        // Other programs may hold so many that the limit is reached before the watcher's share.
        let wanted = all.max(limit + (more(polled) as f64 / share) as u64);
        let most = memory / 10 / EACH / STEP * STEP;
        WatchRoom {
            limit,
            watched,
            polled,
            wanted: wanted.next_multiple_of(STEP).min(most),
            share,
        }
    }

    /// Whether folders go without a watch, and a higher limit would help enough of them to
    /// bother the person with it: a quarter.
    pub fn is_short(&self) -> bool {
        self.polled > 0 && self.gains() >= self.polled.div_ceil(4)
    }

    /// How many of the folders without a watch have one under the limit wanted.
    pub fn gains(&self) -> u64 {
        let more = self.wanted.saturating_sub(self.limit);
        ((more as f64 * self.share) as u64).min(self.polled)
    }

    /// The bytes of memory that their watches take.
    pub fn takes(&self) -> u64 {
        self.gains() * EACH
    }
}

impl Watches {
    /// Take `limit` for the user's limit on watched folders, where the budget is a share of it.
    pub(super) fn set_limit(&mut self, limit: usize) {
        if let Some((now, share)) = &mut self.limit {
            // Unchanged, the budget may be smaller by now, for what other programs watch.
            if *now != limit {
                *now = limit;
                self.budget = (limit as f64 * *share) as usize;
                self.offered = Some(PathBuf::new());
            }
        }
    }

    /// The watches that may still be added.
    pub(super) fn free(&self) -> usize {
        self.budget.saturating_sub(self.watched() + self.pending)
    }

    /// The room there is now, on a computer with `memory` bytes; `None` with a number of
    /// watches of its own.
    pub(super) fn room(&self, memory: u64) -> Option<WatchRoom> {
        let (limit, share) = self.limit?;
        let free = self.free();
        // Free watches are on their way to polled folders, or to ones that cannot be watched.
        let polled = if self.polled.len() > free {
            let own = self.polled.keys().filter(|p| !self.net.is_remote(p));
            own.count().saturating_sub(free)
        } else {
            0
        };
        Some(WatchRoom::new(
            limit as u64,
            share,
            self.watched() as u64,
            polled as u64,
            memory,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn a_limit_is_wanted_that_covers_all_folders_within_the_memory() {
        let room =
            |limit, watched, polled, gb| WatchRoom::new(limit, 0.5, watched, polled, gb * GB);
        assert!(!room(134_000, 60_000, 0, 16).is_short());

        // All of them, and a quarter more: 2 * 1.25 * 187,000, in whole steps.
        let r = room(134_000, 67_000, 120_000, 16);
        assert_eq!((r.wanted, r.gains()), (8 * STEP, 120_000));
        assert!(r.is_short());
        assert_eq!(r.takes(), 120_000 * EACH);
        // With that limit none goes without for a while.
        let then = room(r.wanted, 187_000 * 5 / 4, 0, 16);
        assert!(!then.is_short());

        // As far as the memory goes, which here is not for all.
        let r = room(67_000, 33_500, 900_000, 8);
        assert_eq!(r.wanted, 9 * STEP);
        assert!(r.is_short() && r.gains() < r.polled);
        assert!(r.wanted * EACH <= 8 * GB / 10);
        // With it set, there is no more to ask for.
        assert!(!room(r.wanted, r.wanted / 2, 600_000, 8).is_short());

        // Others hold most of a limit that is large enough for this one.
        let r = room(1 << 20, 4_000, 50_000, 64);
        assert_eq!(r.wanted, (1 << 20) + 2 * STEP);
        assert!(r.is_short());
        assert_eq!(r.gains(), 50_000);
        // No memory known is no reason to ask.
        assert!(!room(134_000, 67_000, 120_000, 0).is_short());
    }
}
