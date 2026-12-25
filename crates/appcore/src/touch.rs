//! A finger on the screen. Held still, it is the touch screen's right-click ([`LongPress`]):
//! it opens the same menu a right-click does, where the finger is, as phones open an item's
//! menu on a long press. Moved, it drags the list it is on, and let go while moving, the
//! list goes on gliding and slows to a stop ([`Drag`]).

use std::time::{Duration, Instant};

use crate::menu::Anchor;

/// How long a finger stays down, still, before it counts as a long press (Android's own
/// `ViewConfiguration.getLongPressTimeout` is 400 to 500 ms).
pub const HOLD: Duration = Duration::from_millis(500);
/// How far a finger may wander, in logical pixels, and still be held still: past it, it is
/// scrolling (Android's touch slop is 8 dp).
pub const SLOP: f32 = 10.0;

/// The finger being watched for a long press, from the moment it goes down.
#[derive(Debug, Clone, Default)]
pub struct LongPress {
    finger: Option<Finger>,
}

#[derive(Debug, Clone)]
struct Finger {
    id: u64,
    at: Anchor,
    since: Instant,
    /// Whether it already counted as a long press: what it does until it lifts is the
    /// menu's, not what it was over.
    fired: bool,
    /// Whether it moved or another finger came, so it is not a long press.
    off: bool,
}

impl LongPress {
    /// A finger went down at `at`. A second finger at once (a pinch) is no long press.
    /// Returns when to look again (`due`).
    pub fn down(&mut self, id: u64, at: Anchor, now: Instant) -> Instant {
        match &mut self.finger {
            Some(f) if f.id != id && !f.fired => f.off = true,
            Some(_) => {}
            None => {
                self.finger = Some(Finger {
                    id,
                    at,
                    since: now,
                    fired: false,
                    off: false,
                })
            }
        }
        now + HOLD
    }

    /// A finger moved to `to`. Returns whether the move is the long press's own (it
    /// already fired), which the window then keeps from what is under it.
    pub fn moved(&mut self, id: u64, to: Anchor) -> bool {
        let Some(f) = self.finger.as_mut().filter(|f| f.id == id) else {
            return false;
        };
        if !f.fired && (to.x - f.at.x).hypot(to.y - f.at.y) > SLOP {
            f.off = true;
        }
        f.fired
    }

    /// A finger lifted (or the system took it). Returns whether it had made a long press:
    /// then its lift is no tap.
    pub fn up(&mut self, id: u64) -> bool {
        match &self.finger {
            Some(f) if f.id == id => {
                let fired = f.fired;
                self.finger = None;
                fired
            }
            _ => false,
        }
    }

    /// When the finger still being watched will have been held long enough, so that the
    /// window draws a frame then (`due`); none once it fired or stopped counting.
    pub fn pending(&self) -> Option<Instant> {
        let f = self.finger.as_ref()?;
        (!f.fired && !f.off).then_some(f.since + HOLD)
    }

    /// The long press that just fired found nothing to open a menu for: its finger goes back
    /// to being an ordinary touch, whose lift is a tap.
    pub fn nothing_under(&mut self) {
        if let Some(f) = self.finger.as_mut() {
            f.fired = false;
            f.off = true;
        }
    }

    /// Where the long press is, once, when the finger has been held still for `HOLD`.
    pub fn due(&mut self, now: Instant) -> Option<Anchor> {
        let f = self.finger.as_mut()?;
        if f.fired || f.off || now.duration_since(f.since) < HOLD {
            return None;
        }
        f.fired = true;
        Some(f.at)
    }
}

/// How fast a lifted finger must be moving, in logical pixels a second, for the list to go on
/// gliding (Android's minimum fling velocity is 50 dp/s).
pub const FLING_MIN: f32 = 50.0;
/// How fast a glide must still be going to go on; slower, it stops.
pub const FLING_STOP: f32 = 20.0;
/// How quickly a glide slows: its speed falls by e every this many seconds, near the feel of
/// Android's lists.
pub const FLING_TAU: f32 = 0.33;
/// A finger held still this long before it lifts lets the list stop where it is.
pub const FLING_STALE: Duration = Duration::from_millis(80);
/// The fastest a flick throws the list, in logical pixels a second (Android's maximum fling
/// velocity is 8000 dp/s).
pub const FLING_MAX: f32 = 8000.0;
/// A lifted finger's speed is how far it went over its last moves in this long, as Android
/// measures it. The moves carry no time of their own: they are timed as the window takes them
/// in, a frame's worth at once, so one frame's moves can arrive microseconds apart however far
/// apart the finger made them. Over this many frames that error averages out.
pub const SPEED_WINDOW: Duration = Duration::from_millis(100);
/// The shortest stretch of moves a speed is measured over; shorter (the finger's moves came in
/// one batch), the finger is taken to have let go of the list without throwing it.
pub const SPEED_MIN_SPAN: Duration = Duration::from_millis(16);
/// How many recent moves are kept to measure a speed over.
const TRACK: usize = 32;

/// A finger dragging a list, and the glide it leaves when it lets go.
#[derive(Debug, Clone, Default)]
pub struct Drag {
    finger: Option<Dragging>,
    glide: Option<Glide>,
}

#[derive(Debug, Clone)]
struct Dragging {
    id: u64,
    start: f32,
    last: f32,
    /// When it last moved.
    at: Instant,
    /// Whether it went past the slop: from then on it drags the list.
    dragging: bool,
    /// Whether it went down on a gliding list and stopped it: its lift is no tap.
    stopper: bool,
    /// Its latest heights and when they were taken in, oldest first once full (a ring).
    track: [(Instant, f32); TRACK],
    /// How many of `track` are filled, and where the next goes.
    filled: usize,
    next: usize,
}

impl Dragging {
    fn note(&mut self, at: Instant, y: f32) {
        self.track[self.next] = (at, y);
        self.next = (self.next + 1) % TRACK;
        self.filled = (self.filled + 1).min(TRACK);
    }

    /// Logical pixels a second, down positive, over the moves of the last [`SPEED_WINDOW`].
    fn speed(&self) -> f32 {
        let newest = (self.next + TRACK - 1) % TRACK;
        let (t1, y1) = self.track[newest];
        let mut first = (t1, y1);
        for k in 1..self.filled {
            let p = self.track[(newest + TRACK - k) % TRACK];
            if t1.duration_since(p.0) > SPEED_WINDOW {
                break;
            }
            first = p;
        }
        let span = t1.duration_since(first.0);
        if span < SPEED_MIN_SPAN {
            return 0.0;
        }
        ((y1 - first.1) / span.as_secs_f32()).clamp(-FLING_MAX, FLING_MAX)
    }

    /// The same as it lifts at `now`: 0 where it was held still before.
    fn speed_at(&self, now: Instant) -> f32 {
        let still = now.duration_since(self.at) >= FLING_STALE;
        if still {
            0.0
        } else {
            self.speed()
        }
    }
}

#[derive(Debug, Clone)]
struct Glide {
    speed: f32,
    at: Instant,
}

/// What a finger's move means for the list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Moved {
    /// Not a drag (yet): what is under the finger has it.
    Pass,
    /// It just became a drag of `dy` logical pixels (down positive): what is under the finger
    /// loses it (a pressed row is not tapped).
    Began(f32),
    /// The drag went on by `dy`.
    By(f32),
}

impl Drag {
    /// A finger went down at height `y`. It stops a glide, as a finger on a moving list does,
    /// and returns whether it did: then the touch is the list's, and what is under the finger
    /// must not see it (a row is not tapped by the touch that stops the list). A second finger
    /// is not followed.
    pub fn down(&mut self, id: u64, y: f32, now: Instant) -> bool {
        let stopper = self.glide.take().is_some();
        if self.finger.is_none() {
            let mut f = Dragging {
                id,
                start: y,
                last: y,
                at: now,
                dragging: false,
                stopper,
                track: [(now, y); TRACK],
                filled: 0,
                next: 0,
            };
            f.note(now, y);
            self.finger = Some(f);
        }
        stopper
    }

    /// A finger moved to height `y`.
    pub fn moved(&mut self, id: u64, y: f32, now: Instant) -> Moved {
        let Some(f) = self.finger.as_mut().filter(|f| f.id == id) else {
            return Moved::Pass;
        };
        let began = !f.dragging;
        if began {
            if (y - f.start).abs() <= SLOP {
                return Moved::Pass;
            }
            f.dragging = true;
        }
        let dy = y - f.last;
        f.note(now, y);
        f.at = now;
        f.last = y;
        if began {
            Moved::Began(dy)
        } else {
            Moved::By(dy)
        }
    }

    /// A finger lifted (or the system took it). Returns whether it was dragging or stopped a
    /// glide: then its lift is no tap. Let go while moving, the list glides on.
    pub fn up(&mut self, id: u64, now: Instant) -> bool {
        let Some(f) = self.finger.take_if(|f| f.id == id) else {
            return false;
        };
        let speed = f.speed_at(now);
        if f.dragging && speed.abs() >= FLING_MIN {
            self.glide = Some(Glide { speed, at: now });
        }
        f.dragging || f.stopper
    }

    /// How fast the finger goes as it lifts at `now` (`up`), in logical pixels a second, down
    /// positive; 0 where none is down.
    pub fn speed(&self, now: Instant) -> f32 {
        self.finger.as_ref().map_or(0.0, |f| f.speed_at(now))
    }

    /// How far the glide moved the list since the last frame, or none when there is no glide
    /// (any more).
    pub fn frame(&mut self, now: Instant) -> Option<f32> {
        let g = self.glide.as_mut()?;
        let dt = now.duration_since(g.at).as_secs_f32();
        g.at = now;
        // The distance the slowing glide covers in `dt`, exactly: ∫ v·e^(-t/τ) dt.
        let decay = (-dt / FLING_TAU).exp();
        let dy = g.speed * FLING_TAU * (1.0 - decay);
        g.speed *= decay;
        if g.speed.abs() < FLING_STOP {
            self.glide = None;
        }
        Some(dy)
    }

    /// End the glide where it is.
    pub fn stop(&mut self) {
        self.glide = None;
    }

    /// Whether a finger is on the list.
    pub fn held(&self) -> bool {
        self.finger.is_some()
    }

    /// Whether finger `id` is the one on the list.
    pub fn follows(&self, id: u64) -> bool {
        self.finger.as_ref().is_some_and(|f| f.id == id)
    }

    /// Whether the list is gliding, so the window keeps drawing frames.
    pub fn gliding(&self) -> bool {
        self.glide.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Anchor {
        Anchor { x, y }
    }

    #[test]
    fn a_finger_held_still_is_a_long_press_once_and_its_lift_is_no_tap() {
        let t0 = Instant::now();
        let mut lp = LongPress::default();
        assert_eq!(lp.down(1, at(50.0, 80.0), t0), t0 + HOLD);
        assert_eq!(lp.pending(), Some(t0 + HOLD));
        assert_eq!(lp.due(t0 + HOLD / 2), None, "too soon");
        // A small tremble is still holding still.
        assert!(!lp.moved(1, at(53.0, 84.0)));
        assert_eq!(lp.due(t0 + HOLD), Some(at(50.0, 80.0)));
        assert_eq!(lp.due(t0 + HOLD * 2), None, "once");
        assert_eq!(lp.pending(), None, "fired");
        assert!(
            lp.moved(1, at(70.0, 80.0)),
            "after it fired, moves are its own"
        );
        assert!(lp.up(1), "the lift is swallowed");
        assert_eq!(lp.due(t0 + HOLD * 3), None);
    }

    #[test]
    fn a_quick_tap_a_scroll_or_a_pinch_is_not() {
        let t0 = Instant::now();
        let mut lp = LongPress::default();
        // A tap: up before the hold.
        lp.down(1, at(0.0, 0.0), t0);
        assert!(!lp.up(1));
        assert_eq!(lp.due(t0 + HOLD), None);
        // A scroll: past the slop.
        lp.down(2, at(0.0, 0.0), t0);
        assert!(!lp.moved(2, at(0.0, SLOP + 1.0)));
        assert_eq!(lp.due(t0 + HOLD), None);
        assert!(!lp.up(2));
        // A pinch: a second finger.
        lp.down(3, at(0.0, 0.0), t0);
        lp.down(4, at(100.0, 0.0), t0);
        assert_eq!(lp.due(t0 + HOLD), None);
        assert!(!lp.up(4) && !lp.up(3));
        // A fresh finger after all that still works.
        lp.down(5, at(9.0, 9.0), t0);
        assert_eq!(lp.due(t0 + HOLD), Some(at(9.0, 9.0)));
        // Over nothing with a menu: back to a plain touch, whose lift is a tap.
        lp.nothing_under();
        assert_eq!((lp.pending(), lp.due(t0 + HOLD * 2)), (None, None));
        assert!(!lp.moved(5, at(9.0, 9.0)) && !lp.up(5));
    }

    fn ms(t0: Instant, n: u64) -> Instant {
        t0 + Duration::from_millis(n)
    }

    #[test]
    fn a_finger_past_the_slop_drags_the_list_and_a_tap_does_not() {
        let t0 = Instant::now();
        let mut d = Drag::default();
        d.down(1, 300.0, t0);
        assert_eq!(
            d.moved(1, 300.0 + SLOP, ms(t0, 10)),
            Moved::Pass,
            "a tremble"
        );
        assert_eq!(d.moved(1, 285.0, ms(t0, 20)), Moved::Began(-15.0));
        assert_eq!(d.moved(1, 270.0, ms(t0, 30)), Moved::By(-15.0));
        assert_eq!(d.moved(2, 0.0, ms(t0, 30)), Moved::Pass, "not its finger");
        // Held still before lifting: no glide.
        assert!(d.up(1, ms(t0, 200)));
        assert!(!d.gliding() && d.frame(ms(t0, 216)).is_none());
        // A tap is no drag.
        d.down(3, 50.0, t0);
        assert!(!d.up(3, ms(t0, 50)));
    }

    #[test]
    fn a_flick_glides_on_slows_and_stops_and_a_touch_stops_it() {
        let t0 = Instant::now();
        let mut d = Drag::default();
        d.down(1, 600.0, t0);
        for (n, y) in [(16, 560.0), (32, 500.0), (48, 420.0)] {
            d.moved(1, y, ms(t0, n));
        }
        assert!(d.up(1, ms(t0, 50)));
        assert!(d.gliding());
        let first = d.frame(ms(t0, 66)).unwrap();
        assert!(first < 0.0, "goes on the way the finger went: {first}");
        let mut total = first;
        let mut last = first.abs();
        let mut t = 66;
        while let Some(dy) = d.frame(ms(t0, t + 16)) {
            assert!(dy.abs() <= last + 1e-3, "slows down");
            last = dy.abs();
            total += dy;
            t += 16;
        }
        assert!(t < 5_000, "stops within seconds");
        // About speed × τ in all: a few hundred pixels for a quick flick.
        assert!((-3000.0..-200.0).contains(&total), "{total}");
        // A finger on a gliding list stops it.
        d.down(2, 400.0, t0);
        d.moved(2, 300.0, ms(t0, 16));
        d.up(2, ms(t0, 20));
        assert!(d.gliding());
        assert!(d.down(3, 300.0, ms(t0, 40)), "it stopped a glide");
        assert!(!d.gliding());
        assert!(
            d.up(3, ms(t0, 120)),
            "the touch that stopped the list taps nothing"
        );
        // A touch on a still list is a plain one again.
        assert!(!d.down(4, 300.0, ms(t0, 200)));
        assert!(!d.up(4, ms(t0, 260)));
    }

    #[test]
    fn a_slow_drag_whose_moves_arrive_in_batches_barely_glides() {
        // 345 px over 2 s, its moves taken in two at a time, microseconds apart, every 32 ms.
        let t0 = Instant::now();
        let mut d = Drag::default();
        d.down(1, 800.0, t0);
        let mut y = 800.0;
        let mut last = t0;
        for frame in 1..=62u64 {
            for k in 0..2u64 {
                y -= 345.0 / 124.0;
                last = t0 + Duration::from_micros(frame * 32_000 + k * 30);
                d.moved(1, y, last);
            }
        }
        assert!(d.up(1, last + Duration::from_millis(1)));
        let mut total = 0.0;
        let mut t = last;
        while let Some(dy) = d.frame(t + Duration::from_millis(16)) {
            total += dy;
            t += Duration::from_millis(16);
        }
        // The finger went at about 170 px/s: about 170 × τ ≈ 57 px more, not to the list's end.
        assert!((-120.0..=0.0).contains(&total), "{total}");
    }

    #[test]
    fn moves_that_arrive_together_do_not_throw_the_list() {
        // The window takes in a frame's events at once: two moves can be handled microseconds
        // apart. Their speed is measured over the time between samples, and capped.
        let t0 = Instant::now();
        let mut d = Drag::default();
        d.down(1, 600.0, t0);
        let close = |n: u64| t0 + Duration::from_micros(16_000 + n * 20);
        for (n, y) in [(0, 580.0), (1, 560.0), (2, 540.0), (3, 520.0)] {
            d.moved(1, y, close(n));
        }
        assert!(d.up(1, close(4)));
        let mut total = 0.0;
        let mut t = 32;
        while let Some(dy) = d.frame(ms(t0, t)) {
            total += dy;
            t += 16;
        }
        // At most the capped speed × τ.
        assert!(
            (-FLING_MAX * FLING_TAU - 1.0..0.0).contains(&total),
            "{total}"
        );
    }
}
