//! Where a bottom sheet is: how far it is down from its place on the window's bottom edge, in
//! logical pixels, as it comes in, goes, and follows a finger ([`Slide`]).
//!
//! It moves as a spring does that never swings past its rest, from wherever it is and as fast as
//! it already goes: one caught half-way, let go or sent back turns without a jolt.

use std::time::{Duration, Instant};

use crate::motion::REFRESH;

/// How hard the spring pulls, in radians a second: it is within a hundredth of its rest after 6.6
/// divided by this. Coming in, or back to its place, it takes 0.3 s; going, half that, as nobody
/// waits to see where it went.
const COME: f32 = 22.0;
const GO: f32 = 20.0;
/// One going heads for this many times its height, so that it leaves the window at speed.
const BEYOND: f32 = 1.25;
/// Nearer its rest than this, in logical pixels, and slower than this many a second, it is there.
const NEAR: f32 = 0.3;
const SLOW: f32 = 10.0;
/// The most a frame moves it on: one that took longer to draw (a menu's first has all its text to
/// shape) does not show it skip ahead.
const STEP: Duration = Duration::from_millis(34);
/// Let go moving down faster than this, in logical pixels a second, a sheet goes; moving up
/// faster, it stays. (500 is `BottomSheetBehavior`'s, of Material's Android library.)
const FLUNG: f32 = 500.0;
/// Let go slower than that, it goes when this much of it is out of the window (there: half).
const GONE_FROM: f32 = 0.4;

#[derive(Debug, Clone, Default)]
pub struct Slide {
    /// How far down it is.
    at: f32,
    /// Logical pixels a second, down positive.
    speed: f32,
    /// How high the sheet is.
    height: f32,
    /// Whether it is to be in its place, or out of the window.
    open: bool,
    /// Whether a finger has it.
    held: bool,
    /// When it last moved by itself.
    last: Option<Instant>,
}

impl Slide {
    /// How far down it is; 0 in its place, over it under 0 (`resize`).
    pub fn at(&self) -> f32 {
        self.at
    }

    /// How much of it is in the window, from 0 to 1.
    pub fn shown(&self) -> f32 {
        if self.height <= 0.0 {
            return 0.0;
        }
        (1.0 - self.at / self.height).clamp(0.0, 1.0)
    }

    pub fn held(&self) -> bool {
        self.held
    }

    /// Whether none of it is in the window, nor is to be.
    pub fn gone(&self) -> bool {
        !self.open && self.at >= self.height
    }

    /// Whether it is still on its way.
    pub fn moving(&self) -> bool {
        !self.held
            && match self.open {
                true => self.at != 0.0,
                false => self.at < self.height,
            }
    }

    /// The sheet is `height` high now. A new one is out of the window. The upper edge of one in
    /// it stays where it is, and goes on from there: one with more in it than before grows, and
    /// one with less shrinks.
    pub fn resize(&mut self, height: f32) {
        let more = height - self.height;
        match self.height > 0.0 {
            true => self.at += more,
            false => self.at = height,
        }
        self.height = height;
    }

    /// The sheet is `height` high in a window of another size, where it is in its place at once
    /// if it was before.
    pub fn refit(&mut self, height: f32) {
        self.at *= match self.height > 0.0 {
            true => height / self.height,
            false => 1.0,
        };
        self.height = height;
    }

    /// It is to come in, or to go.
    pub fn head(&mut self, open: bool) {
        if self.open != open {
            self.open = open;
            self.held = false;
        }
    }

    /// Where it heads for, at once: with motion off.
    pub fn arrive(&mut self) {
        if !self.held {
            self.at = if self.open { 0.0 } else { self.height };
            self.speed = 0.0;
            self.last = None;
        }
    }

    /// A finger takes hold of it.
    pub fn hold(&mut self) {
        self.held = true;
        self.speed = 0.0;
        self.last = None;
    }

    /// The finger went down by `by`. The sheet goes with it, but not up from its place.
    pub fn drag(&mut self, by: f32) {
        if self.held {
            self.at = (self.at + by).max(0.0);
        }
    }

    /// The finger let go of it at `speed`, down positive. Returns whether the sheet is to go: it
    /// does once it is told to (`head`), and goes back to its place until then.
    pub fn drop(&mut self, speed: f32) -> bool {
        self.held = false;
        // Up from its place there is nowhere to go.
        self.speed = if self.at > 0.0 { speed } else { 0.0 };
        speed > FLUNG || speed > -FLUNG && self.shown() < 1.0 - GONE_FROM
    }

    /// The system's back gesture is `progress` of its way (0 to 1): the sheet goes down a little,
    /// to show what letting go does. The gesture holds it, until `drop` or it is told to go. One
    /// still on its way in gets there first.
    pub fn back(&mut self, progress: f32) {
        if !self.moving() {
            self.hold();
            self.at = (self.height * BACK).min(BACK_MOST) * progress.clamp(0.0, 1.0);
        }
    }

    /// Move on to the frame drawn at `now`. Returns whether that got it to where it was going.
    pub fn frame(&mut self, now: Instant) -> bool {
        if !self.moving() {
            return false;
        }
        // The first frame shows it moving already.
        let last = self.last.replace(now).unwrap_or(now - REFRESH);
        let t = now.saturating_duration_since(last).min(STEP).as_secs_f32();
        let (rest, pull) = match self.open {
            true => (0.0, COME),
            false => (self.height * BEYOND, GO),
        };
        // A spring damped just enough not to swing: x'' = -2wx' - w²x, solved from where it is.
        let from = self.at;
        let off = from - rest;
        let push = self.speed + pull * off;
        let decay = (-pull * t).exp();
        self.at = rest + (off + push * t) * decay;
        self.speed = (self.speed - pull * push * t) * decay;
        let near = self.at.abs() < NEAR && self.speed.abs() < SLOW;
        // Flicked to its place faster than the spring brakes, it would still swing past.
        let past = (self.at > 0.0) != (from > 0.0);
        if self.open && (near || past) || self.gone() {
            self.arrive();
        }
        !self.moving()
    }
}

/// How far down the back gesture takes a sheet: this part of its height, and at most this many
/// logical pixels.
const BACK: f32 = 0.2;
const BACK_MOST: f32 = 56.0;

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(16);

    fn open(height: f32) -> Slide {
        let mut s = Slide::default();
        s.head(true);
        s.resize(height);
        s
    }

    /// Where `s` is at each frame until it is where it goes.
    fn run(s: &mut Slide, mut now: Instant) -> Vec<f32> {
        let mut at = vec![s.at()];
        while s.moving() {
            s.frame(now);
            now += FRAME;
            at.push(s.at());
            assert!(at.len() < 200, "{at:?}");
        }
        at
    }

    #[test]
    fn a_sheet_comes_in_from_under_the_window_and_goes_out_under_it() {
        let now = Instant::now();
        let mut s = open(400.0);
        assert_eq!((s.at(), s.shown()), (400.0, 0.0));
        let came = run(&mut s, now);
        assert!(came.windows(2).all(|w| w[1] < w[0]), "{came:?}");
        assert_eq!((s.at(), s.shown()), (0.0, 1.0));
        // Most of the way within a fifth of a second, and there within half of one.
        assert!(came[200 / 16] < 40.0 && came.len() < 500 / 16, "{came:?}");

        s.head(false);
        let went = run(&mut s, now);
        assert!(went.windows(2).all(|w| w[1] > w[0]), "{went:?}");
        assert!(s.gone() && went.len() < 250 / 16, "{went:?}");
    }

    /// The first frame shows it on its way in, however long it took, and one in the middle that
    /// the window was busy for shows it only a little further.
    #[test]
    fn a_slow_frame_does_not_skip_ahead() {
        let now = Instant::now();
        let mut s = open(400.0);
        s.frame(now + Duration::from_secs(1));
        let first = s.at();
        assert!(first < 400.0 && first > 370.0, "{first}");
        s.frame(now + Duration::from_secs(3));
        assert!(s.at() > 270.0, "{}", s.at());
    }

    #[test]
    fn a_finger_holds_it_and_lets_it_go_or_stay() {
        let now = Instant::now();
        let let_go = |by: f32, speed: f32| {
            let mut s = open(400.0);
            run(&mut s, now);
            s.hold();
            s.drag(by);
            let goes = s.drop(speed);
            s.head(!goes);
            let way = run(&mut s, now);
            (goes, way, s)
        };
        let (goes, way, _) = let_go(100.0, 0.0);
        assert!(!goes && way[0] == 100.0, "a little: it goes back");
        assert!(way.windows(2).all(|w| w[1] < w[0]), "{way:?}");
        assert!(let_go(200.0, 0.0).0, "half of it");
        assert!(let_go(30.0, 900.0).0, "flung down");
        assert!(!let_go(300.0, -900.0).0, "flung back up");
        // It goes on as fast as the finger went.
        let (_, way, s) = let_go(30.0, 2_000.0);
        assert!(way[1] - way[0] > 25.0 && s.gone(), "{way:?}");
        // Not up from its place.
        let mut s = open(400.0);
        run(&mut s, now);
        s.hold();
        s.drag(-50.0);
        assert_eq!(s.at(), 0.0);
        s.drag(10.0);
        assert_eq!(s.at(), 10.0, "and down again at once");
    }

    #[test]
    fn one_flicked_back_up_stops_in_its_place() {
        let now = Instant::now();
        for (down, speed) in [(25.0, -1_800.0), (60.0, -5_000.0), (100.0, -8_000.0)] {
            let mut s = open(400.0);
            run(&mut s, now);
            s.hold();
            s.drag(down);
            assert!(!s.drop(speed));
            let way = run(&mut s, now);
            assert!(
                way.iter().all(|&at| at >= 0.0),
                "{down} at {speed}: {way:?}"
            );
            assert_eq!(s.at(), 0.0);
        }
    }

    /// With more or fewer lines the upper edge stays where it is on screen at first.
    #[test]
    fn a_sheet_with_other_lines_grows_or_shrinks_from_where_it_was() {
        let now = Instant::now();
        let mut s = open(400.0);
        run(&mut s, now);
        for (height, at) in [(600.0, 200.0), (300.0, -300.0)] {
            s.resize(height);
            assert_eq!(s.at(), at);
            assert!(s.moving());
            run(&mut s, now);
            assert_eq!((s.at(), s.shown()), (0.0, 1.0));
        }
        // In a window of another size it is in its place.
        s.refit(200.0);
        assert!(!s.moving() && s.at() == 0.0);
    }

    #[test]
    fn one_sent_back_half_way_turns_without_a_jolt() {
        let now = Instant::now();
        let mut s = open(400.0);
        run(&mut s, now);
        s.head(false);
        let mut at = now;
        for _ in 0..6 {
            s.frame(at);
            at += FRAME;
        }
        let (down, was) = (s.at(), s.speed);
        assert!(down > 20.0 && was > 0.0);
        s.head(true);
        s.frame(at);
        assert!(
            (s.at() - down).abs() < was * 0.02 + 1.0,
            "{} {down}",
            s.at()
        );
        run(&mut s, at);
        assert_eq!(s.at(), 0.0);
    }

    #[test]
    fn the_back_gesture_takes_it_down_a_little() {
        let mut s = open(200.0);
        s.arrive();
        s.back(0.5);
        assert_eq!((s.at(), s.moving()), (20.0, false));
        assert!(!s.drop(0.0), "taken back");
        assert!(s.moving());
        run(&mut s, Instant::now());
        assert_eq!(s.at(), 0.0);
        let mut s = open(800.0);
        s.arrive();
        s.back(2.0);
        assert_eq!(s.at(), BACK_MOST);
    }
}
