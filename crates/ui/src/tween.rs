//! A value on its way from one place to another, as a widget keeps it in its own state
//! (the window's few animations are `motion`'s).

use std::time::{Duration, Instant};

/// Something that can be part of the way between two of itself.
pub trait Mix: Copy + PartialEq {
    fn mix(from: Self, to: Self, part: f32) -> Self;
}

impl Mix for f32 {
    fn mix(from: f32, to: f32, part: f32) -> f32 {
        from + (to - from) * part
    }
}

impl Mix for (f32, f32) {
    fn mix(from: (f32, f32), to: (f32, f32), part: f32) -> (f32, f32) {
        (f32::mix(from.0, to.0, part), f32::mix(from.1, to.1, part))
    }
}

/// Fast first, then settling.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// Starting and stopping softly.
pub fn ease_in_out(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// How much of `span` has gone by at `now`, counted from `since`: 0 before it, 1 after.
pub fn part(since: Instant, span: Duration, now: Instant) -> f32 {
    (now.saturating_duration_since(since).as_secs_f32() / span.as_secs_f32()).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Copy)]
pub struct Tween<T> {
    from: T,
    to: T,
    /// Since when it moves, and for how long.
    run: Option<(Instant, Duration)>,
    curve: fn(f32) -> f32,
}

impl<T: Mix> Tween<T> {
    /// At rest at `at`; `curve` shapes every move it makes.
    pub fn new(at: T, curve: fn(f32) -> f32) -> Tween<T> {
        Tween {
            from: at,
            to: at,
            run: None,
            curve,
        }
    }

    pub fn at(&self, now: Instant) -> T {
        match self.run {
            Some((since, span)) => T::mix(self.from, self.to, (self.curve)(part(since, span, now))),
            None => self.to,
        }
    }

    pub fn moving(&self, now: Instant) -> bool {
        self.run
            .is_some_and(|(since, span)| now.saturating_duration_since(since) < span)
    }

    /// Head for `to` from wherever it is, to be there after `span`; with motion off, or no
    /// span, it is there at once. Whether that is a change.
    pub fn head(&mut self, to: T, span: Duration, now: Instant) -> bool {
        if to == self.to {
            return false;
        }
        self.from = self.at(now);
        self.to = to;
        self.run = (!span.is_zero() && crate::motion::on()).then_some((now, span));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPAN: Duration = Duration::from_millis(100);

    #[test]
    fn a_turn_starts_where_the_value_is() {
        let t0 = Instant::now();
        let mut x = Tween::new(0.0, ease_in_out);
        assert!(!x.head(0.0, SPAN, t0), "already there");
        assert!(x.head(1.0, SPAN, t0));
        if !crate::motion::on() {
            assert_eq!(
                (x.at(t0), x.moving(t0)),
                (1.0, false),
                "motion off: no move"
            );
            return;
        }
        assert_eq!(x.at(t0), 0.0);
        assert!(x.moving(t0 + SPAN / 2) && !x.moving(t0 + SPAN));
        let mid = t0 + SPAN / 2;
        let half = x.at(mid);
        assert!((half - 0.5).abs() < 1e-3, "half way at half time: {half}");
        assert!(x.head(0.0, 2 * SPAN, mid));
        assert_eq!(x.at(mid), half);
        assert!(x.moving(mid + SPAN) && !x.moving(mid + 2 * SPAN));
        assert_eq!(x.at(mid + 2 * SPAN), 0.0);
    }

    #[test]
    fn with_no_span_it_is_there_at_once() {
        let t0 = Instant::now();
        let mut x = Tween::new((0.0, 1.0), ease_out);
        assert!(x.head((5.0, 2.0), Duration::ZERO, t0));
        assert_eq!((x.at(t0), x.moving(t0)), ((5.0, 2.0), false));
    }
}
