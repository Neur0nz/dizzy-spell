//! The indexing speed chip: while a walk runs, the bottom bar's status opens a small menu with
//! how fast it goes, about how long is left when that can be told, and the three speeds
//! (`engine::Speed`). The speed chosen lasts until the walk ends, then goes back to Auto.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use engine::{Listed, Progress};

/// How far back the rate looks: long enough to smooth the bursts of a walk (a folder of 100k
/// files, then a share's round trips), short enough to follow a change of speed.
const WINDOW: Duration = Duration::from_secs(10);

/// The entries a walk has found over time, for its rate.
#[derive(Debug, Clone, Default)]
pub struct Clock {
    /// When, and how many entries by then; the first is where the window starts.
    seen: VecDeque<(Instant, u64)>,
}

impl Clock {
    /// How far the walk is at `now`. Only while it lists does it have a rate: the time before
    /// the first folder is listed would make it look slow, and what follows the last is not
    /// counted in entries.
    pub fn see(&mut self, now: Instant, progress: Progress) {
        let Progress::Listing(listed) = progress else {
            self.seen.clear();
            return;
        };
        let entries = listed.entries();
        // A walk's count only grows; a lower one is a new walk.
        if self.seen.back().is_some_and(|&(_, n)| entries < n) {
            self.seen.clear();
        }
        self.seen.push_back((now, entries));
        // Keep one sample at or before the window's start, so the rate spans all of it.
        while self.seen.len() > 2 && now.duration_since(self.seen[1].0) >= WINDOW {
            self.seen.pop_front();
        }
    }

    /// Entries a second over the last `WINDOW`, once a second of the walk has been seen; `None`
    /// too while nothing is found (a share that does not answer, a folder that takes long).
    pub fn rate(&self) -> Option<f64> {
        let (&(t0, n0), &(t1, n1)) = (self.seen.front()?, self.seen.back()?);
        let secs = t1.duration_since(t0).as_secs_f64();
        let rate = (n1 - n0) as f64 / secs.max(1.0);
        (secs >= 1.0 && rate >= 1.0).then_some(rate)
    }
}

/// How far a walk is, from 0 to 1, where that can be told.
pub fn share(p: Progress) -> Option<f32> {
    match p {
        Progress::Listing(l) => Some((l.entries() as f32 / l.of()? as f32).min(0.99)),
        Progress::Starting | Progress::Finishing => None,
    }
}

/// How far a walk is, in percent, from the first percent on and where that can be told. It ends
/// when it ends, not at the count of the one before: no more than 99.
pub fn percent(p: Progress) -> Option<u64> {
    match p {
        Progress::Listing(l) => {
            Some((l.entries().saturating_mul(100) / l.of()?).min(99)).filter(|&percent| percent > 0)
        }
        Progress::Starting | Progress::Finishing => None,
    }
}

/// "Indexing, 45%".
pub fn indexing(percent: Option<u64>) -> String {
    match percent {
        Some(p) => format!("Indexing, {p}%"),
        None => "Indexing".into(),
    }
}

/// About how long is left at `rate`. `None` where nobody knows how many there will be, as once
/// there are more than were expected.
pub fn left(l: Listed, rate: Option<f64>) -> Option<Duration> {
    let to_go = l.of()?.checked_sub(l.entries())?;
    let rate = rate.filter(|&r| r >= 1.0)?;
    Duration::try_from_secs_f64(to_go as f64 / rate).ok()
}

/// "about 4 min left", "under a minute left", "almost done".
pub fn left_words(left: Duration) -> String {
    let s = left.as_secs();
    match s {
        0..=4 => "almost done".into(),
        5..=59 => "under a minute left".into(),
        60..=5399 => format!("about {} min left", (s + 30) / 60),
        _ => format!("about {} h left", (s + 1800) / 3600),
    }
}

/// "45,000 a second".
pub fn rate_words(rate: f64) -> String {
    format!("{} a second", crate::group(round(rate)))
}

/// Two significant figures: a rate that moves every frame should not jitter in its last
/// digits.
fn round(rate: f64) -> u64 {
    let r = rate.max(0.0) as u64;
    if r < 100 {
        return r;
    }
    let mut unit = 1;
    while r / unit >= 100 {
        unit *= 10;
    }
    (r + unit / 2) / unit * unit
}

/// "1,204,551 found", or "1,204,551 of about 1,961,697" while there are fewer than expected.
pub fn found_words(l: Listed) -> String {
    let n = crate::group(l.entries());
    match l.of() {
        Some(of) if of > l.entries() => format!("{n} of about {}", crate::group(of)),
        _ => format!("{n} found"),
    }
}

/// What is found, how fast, and how long is left, as far as each is known.
pub fn head(l: Listed, rate: Option<f64>) -> String {
    let mut parts = vec![found_words(l)];
    if let Some(r) = rate {
        parts.push(rate_words(r));
    }
    if let Some(l) = left(l, rate) {
        parts.push(left_words(l));
    }
    parts.join(" \u{b7} ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_spans_the_window_and_restarts_with_a_new_walk() {
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        let mut c = Clock::default();
        let n = |n| Progress::listing(n, None);
        // A minute before anything was listed is no part of the rate.
        c.see(t - Duration::from_secs(60), Progress::Starting);
        c.see(at(0), n(500));
        assert_eq!(c.rate(), None, "one sample");
        c.see(at(1), n(1500));
        assert_eq!(c.rate(), Some(1000.0));
        for s in 2..=30 {
            let more = if s > 20 { 9000 * (s - 20) } else { 0 };
            c.see(at(s), n(500 + 1000 * s + more));
        }
        // The last ten seconds ran at 10,000 a second.
        assert_eq!(c.rate(), Some(10_000.0));
        c.see(at(31), n(5));
        c.see(at(33), n(205));
        assert_eq!(c.rate(), Some(100.0));
        // Nothing found for as long as the rate looks back: none, not 0.
        c.see(at(43), n(205));
        c.see(at(53), n(205));
        assert_eq!(c.rate(), None);
        c.see(at(54), n(10_205));
        assert!(c.rate().is_some());
        c.see(at(55), Progress::Finishing);
        assert_eq!(c.rate(), None);
    }

    /// Whatever a clock is told, in every order of seven steps, it gives a rate only for a walk
    /// that lists, and none that a reader would see as a 0.
    #[test]
    fn no_order_of_what_a_clock_sees_makes_an_empty_rate() {
        #[derive(Clone, Copy)]
        enum Step {
            Wait(u64),
            See(Progress),
            /// So many more than before.
            More(u64),
        }
        let steps = [
            Step::Wait(100),
            Step::Wait(20_000),
            Step::See(Progress::Starting),
            Step::See(Progress::listing(1, None)),
            Step::More(0),
            Step::More(1_000_000),
            Step::See(Progress::Finishing),
        ];
        fn go(clock: &Clock, now: Instant, n: u64, steps: &[Step], left: usize) {
            for step in steps {
                let (mut clock, mut now, mut n) = (clock.clone(), now, n);
                let told = match *step {
                    Step::Wait(ms) => {
                        now += Duration::from_millis(ms);
                        None
                    }
                    Step::See(p) => Some(p),
                    Step::More(more) => Some(Progress::listing(n + more, None)),
                };
                if let Some(p) = told {
                    clock.see(now, p);
                    if let Progress::Listing(l) = p {
                        n = l.entries();
                    }
                    let rate = clock.rate();
                    assert!(rate.is_none_or(|r| r.is_finite() && r >= 1.0), "{rate:?}");
                    let lists = matches!(p, Progress::Listing(_));
                    assert!(lists || rate.is_none(), "{rate:?} while {p:?}");
                }
                if left > 1 {
                    go(&clock, now, n, steps, left - 1);
                }
            }
        }
        go(&Clock::default(), Instant::now(), 1, &steps, 7);
    }

    /// The numbers of a walk at every edge they have, with every rate: words that say something.
    #[test]
    fn a_walk_has_no_empty_number_at_any_edge() {
        let edges = [
            1,
            2,
            9,
            99,
            100,
            101,
            999,
            1000,
            1_234_567,
            u64::MAX - 1,
            u64::MAX,
        ];
        let rates = [
            None,
            Some(1.0),
            Some(1.5),
            Some(99.9),
            Some(1e6),
            Some(1e19),
        ];
        for n in edges {
            for of in edges.map(Some).into_iter().chain([None]) {
                let p = Progress::listing(n, of);
                let share = share(p);
                assert!(share.is_none_or(|s| s > 0.0 && s <= 0.99), "{p:?}");
                let percent = percent(p);
                assert!(percent.is_none_or(|p| (1..=99).contains(&p)), "{p:?}");
                assert_eq!(share.is_some(), of.is_some());
                for rate in rates {
                    let words = head(listed(n, of), rate);
                    let mut each = words.split([' ', '\u{b7}']).filter(|w| !w.is_empty());
                    assert!(
                        each.all(|w| w != "0" && w != "NaN" && w != "inf"),
                        "{words}"
                    );
                }
            }
        }
    }

    fn listed(entries: u64, of: Option<u64>) -> Listed {
        match Progress::listing(entries, of) {
            Progress::Listing(l) => l,
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn left_and_its_words() {
        let at = |n, of, rate| left(listed(n, of), rate);
        assert_eq!(
            at(500, Some(1000), Some(100.0)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(at(1500, Some(1000), Some(100.0)), None, "who knows");
        assert_eq!(at(500, None, Some(100.0)), None);
        assert_eq!(at(500, Some(1000), Some(0.0)), None);
        assert_eq!(left_words(Duration::ZERO), "almost done");
        assert_eq!(left_words(Duration::from_secs(40)), "under a minute left");
        assert_eq!(left_words(Duration::from_secs(250)), "about 4 min left");
        assert_eq!(left_words(Duration::from_secs(9000)), "about 3 h left");
    }

    #[test]
    fn a_walk_says_how_far_it_is_when_it_can_tell() {
        let words = |entries, of| indexing(percent(Progress::listing(entries, of)));
        assert_eq!(words(0, Some(1000)), "Indexing");
        assert_eq!(words(9, Some(1000)), "Indexing");
        assert_eq!(indexing(percent(Progress::Finishing)), "Indexing");
        assert_eq!(words(459, Some(1000)), "Indexing, 45%");
        // More files than the last time, and not done.
        assert_eq!(words(1200, Some(1000)), "Indexing, 99%");
        assert_eq!(words(1200, None), "Indexing");
        assert_eq!(words(5, Some(0)), "Indexing");
    }

    #[test]
    fn rates_keep_two_figures() {
        assert_eq!(round(87.4), 87);
        assert_eq!(round(45_321.0), 45_000);
        assert_eq!(round(1_049_999.0), 1_000_000);
        assert_eq!(round(1_050_000.0), 1_100_000);
        assert_eq!(
            head(listed(1_200_000, Some(2_000_000)), Some(40_000.0)),
            "1,200,000 of about 2,000,000 \u{b7} 40,000 a second \u{b7} under a minute left"
        );
        assert_eq!(head(listed(10, None), None), "10 found");
        assert_eq!(
            head(listed(2_100_000, Some(2_000_000)), Some(40_000.0)),
            "2,100,000 found \u{b7} 40,000 a second"
        );
    }
}
