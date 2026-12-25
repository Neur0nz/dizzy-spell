//! Tests on random thread schedules (`--cfg shuttle`, `scripts/check.py`'s `shuttle` step).
//!
//! Shuttle runs a test's threads one at a time and chooses at every lock, wait and atomic
//! which goes next, thousands of schedules a second. It is not exhaustive as loom is, and it
//! takes atomics as sequentially consistent, so the publishing cell keeps its loom models; but
//! it reaches code far too large for loom. A module under test takes its locks and threads
//! from shuttle under `cfg(all(test, shuttle))`; such a build runs only the `shuttle_tests`.

use shuttle::scheduler::{PctScheduler, RandomScheduler};
use shuttle::{Config, Runner};

/// Schedules of each kind at `PROPTEST_SCALE` 1.
const SCHEDULES: usize = 5_000;

/// Run `body` on many schedules: half choose at random at every step; half (PCT) run threads
/// by priority with three changes of it, which finds the orders that need one thread to stall
/// for long. A schedule that fails (a panic, or every thread waiting) is printed, and
/// `shuttle::replay` runs it again.
pub fn check(body: impl Fn() + Send + Sync + 'static) {
    let body = std::sync::Arc::new(body);
    let n = crate::scaled(SCHEDULES);
    let mut config = Config::new();
    // Threads are coroutines here, by default with 32 KiB, too little for a search.
    config.stack_size = 512 << 10;
    config.silence_warnings = true;
    let run = body.clone();
    Runner::new(RandomScheduler::new(n), config.clone()).run(move || run());
    Runner::new(PctScheduler::new(3, n), config).run(move || body());
}
