//! The indexing speed chip: while a walk runs, the bottom bar's status opens a small menu with
//! how fast it goes, about how long is left when that can be told, and the three speeds
//! (`engine::Speed`). The speed chosen lasts until the walk ends, then goes back to Auto.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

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
    /// `entries` found by `now`.
    pub fn see(&mut self, now: Instant, entries: u64) {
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

    /// Entries a second over the last `WINDOW`, once a second of the walk has been seen.
    pub fn rate(&self) -> Option<f64> {
        let (&(t0, n0), &(t1, n1)) = (self.seen.front()?, self.seen.back()?);
        let secs = t1.duration_since(t0).as_secs_f64();
        (secs >= 1.0).then(|| (n1 - n0) as f64 / secs)
    }
}

/// How far a walk that will find about `expected` entries is, in percent. It ends when it ends,
/// not at the count of the one before: no more than 99.
pub fn percent(entries: u64, expected: Option<u64>) -> Option<u64> {
    let expected = expected.filter(|&n| n > 0)?;
    Some((entries.saturating_mul(100) / expected).min(99))
}

/// "Indexing, 45%".
pub fn indexing(percent: Option<u64>) -> String {
    match percent {
        Some(p) => format!("Indexing, {p}%"),
        None => "Indexing".into(),
    }
}

/// About how long is left for `expected` entries at `rate`, when `entries` are found.
pub fn left(entries: u64, expected: Option<u64>, rate: Option<f64>) -> Option<Duration> {
    let (expected, rate) = (expected?, rate?);
    if rate < 1.0 {
        return None;
    }
    let to_go = expected.saturating_sub(entries) as f64;
    Some(Duration::from_secs_f64(to_go / rate))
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

/// The line at the top of the speed menu: what is found, how fast, and how long is left.
pub fn head(entries: u64, expected: Option<u64>, rate: Option<f64>) -> String {
    let mut parts = vec![format!("{} found", crate::group(entries))];
    if let Some(r) = rate {
        parts.push(rate_words(r));
    }
    if let Some(l) = left(entries, expected, rate) {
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
        c.see(at(0), 0);
        assert_eq!(c.rate(), None, "one sample");
        c.see(at(1), 1000);
        assert_eq!(c.rate(), Some(1000.0));
        for s in 2..=30 {
            c.see(at(s), 1000 * s + if s > 20 { 9000 * (s - 20) } else { 0 });
        }
        // The last ten seconds ran at 10,000 a second.
        assert_eq!(c.rate(), Some(10_000.0));
        c.see(at(31), 5);
        c.see(at(33), 205);
        assert_eq!(c.rate(), Some(100.0));
    }

    #[test]
    fn left_and_its_words() {
        assert_eq!(
            left(500, Some(1000), Some(100.0)),
            Some(Duration::from_secs(5))
        );
        assert_eq!(left(1500, Some(1000), Some(100.0)), Some(Duration::ZERO));
        assert_eq!(left(500, None, Some(100.0)), None);
        assert_eq!(left(500, Some(1000), Some(0.0)), None);
        assert_eq!(left_words(Duration::ZERO), "almost done");
        assert_eq!(left_words(Duration::from_secs(40)), "under a minute left");
        assert_eq!(left_words(Duration::from_secs(250)), "about 4 min left");
        assert_eq!(left_words(Duration::from_secs(9000)), "about 3 h left");
    }

    #[test]
    fn a_walk_says_how_far_it_is_when_it_can_tell() {
        let words = |entries, expected| indexing(percent(entries, expected));
        assert_eq!(words(0, Some(1000)), "Indexing, 0%");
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
            head(1_200_000, Some(2_000_000), Some(40_000.0)),
            format!(
                "{} found \u{b7} {} a second \u{b7} under a minute left",
                crate::group(1_200_000),
                crate::group(40_000)
            )
        );
        assert_eq!(head(10, None, None), "10 found");
    }
}
