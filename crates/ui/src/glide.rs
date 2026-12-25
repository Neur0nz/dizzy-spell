//! What the wheel or a touchpad does to the list: a notch glides instead of jumping, and a
//! touchpad's scroll follows the fingers.
//!
//! Which of the two it is, the system does not say. Windows and X11 give a touchpad's scroll in
//! notches as they do a wheel's (only Wayland gives pixels), but in parts of one, many a second:
//! what comes in parts follows at once. So do the parts of a notch that a finer wheel sends, which
//! are steps small enough to look smooth.

use crate::*;
use iced::mouse::ScrollDelta;

/// A wheel notch's scroll gliding from `from` to `to` over `GLIDE`, eased out; `last` is
/// where it put the list, so that a scroll from elsewhere is noticed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Glide {
    from: f64,
    to: f64,
    since: Instant,
    last: f64,
}

/// How long a wheel notch's scroll takes.
const GLIDE: Duration = Duration::from_millis(130);

/// For so long after a part of a notch, what adds up to whole ones is a touchpad's too: one in a
/// hundred of its steps does.
const PARTS_FOR: Duration = Duration::from_millis(200);

impl Glide {
    fn at(&self, now: Instant) -> f64 {
        let t = (now.saturating_duration_since(self.since).as_secs_f64() / GLIDE.as_secs_f64())
            .clamp(0.0, 1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        self.from + (self.to - self.from) * e
    }

    fn moving(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) < GLIDE
    }
}

impl App {
    /// The wheel or a touchpad over the list.
    pub(crate) fn wheel(&mut self, delta: ScrollDelta, now: Instant) -> Task<Message> {
        let was = self.list.scroll;
        match delta {
            // To a side alone, where the list does not go.
            ScrollDelta::Lines { y: 0.0, .. } => return self.same(),
            ScrollDelta::Lines { y, .. } => {
                let dy = -f64::from(y) * list::LINE;
                if self.is_notches(y, now) && motion::on() {
                    self.glide_by(dy, now);
                } else {
                    self.follow_by(dy, now);
                }
            }
            ScrollDelta::Pixels { y, .. } => {
                self.glide = None;
                self.list.scroll_by(-f64::from(y));
            }
        }
        // At an end of the list, say.
        self.same = self.list.scroll == was && self.glide.is_none();
        self.note_scroll();
        self.fetch()
    }

    /// Whether `lines` are a wheel's notches.
    fn is_notches(&mut self, lines: f32, now: Instant) -> bool {
        // X11 counts them up in floating point.
        if (lines - lines.round()).abs() > 1e-3 {
            self.part_line = Some(now);
        }
        self.part_line
            .is_none_or(|at| now.saturating_duration_since(at) >= PARTS_FOR)
    }

    /// Glide on by `dy`. Notches in a row add up from where the last was heading, and each goes on
    /// from where the list is by then, so that a wheel spinning freely never gets far ahead of it.
    fn glide_by(&mut self, dy: f64, now: Instant) {
        let start = self.tick_at(now);
        self.glide_on(now);
        let (to, since) = match self.glide {
            Some(g) => (g.to, now),
            None => (self.list.scroll, start),
        };
        self.glide_to(to + dy, since);
        self.glide_on(now);
    }

    /// Scroll by `dy` at once. What a notch before it has still to go, it goes.
    fn follow_by(&mut self, dy: f64, now: Instant) {
        self.glide_on(now);
        let left = self.glide.map_or(0.0, |g| g.to - self.list.scroll);
        self.list.scroll_by(dy);
        self.glide_to(self.list.scroll + left, now);
    }

    fn glide_to(&mut self, to: f64, since: Instant) {
        let from = self.list.scroll;
        let to = to.clamp(0.0, self.list.max_scroll());
        self.glide = (to != from).then_some(Glide {
            from,
            to,
            since,
            last: from,
        });
    }

    /// Move the list along its glide, if one runs; whether it moved. Anything else that
    /// scrolled the list meanwhile (keys, the scrollbar) ends the glide where the list is.
    pub(crate) fn glide_on(&mut self, at: Instant) -> bool {
        let Some(g) = self.glide else {
            return false;
        };
        if self.list.scroll != g.last {
            self.glide = None;
            return false;
        }
        let y = g.at(at);
        self.list.scroll_by(y - self.list.scroll);
        self.glide = g.moving(at).then_some(Glide {
            last: self.list.scroll,
            ..g
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    const FRAME: Duration = motion::REFRESH;

    /// A window at the top of 5,000 rows, and the moment it is at.
    fn window() -> (App, Instant) {
        let mut app = app();
        app.list.height = 200.0;
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(page(&app, 0, rows(200), false));
        app.list.set_total(5_000);
        assert_eq!(app.list.scroll, 0.0);
        (app, Instant::now())
    }

    fn turn(app: &mut App, lines: f32, at: Instant) {
        let _ = app.wheel(ScrollDelta::Lines { x: 0.0, y: -lines }, at);
    }

    #[test]
    fn a_wheel_notch_glides_from_its_first_frame_and_notches_add_up() {
        let (mut app, t) = window();
        turn(&mut app, 1.0, t);
        if !motion::on() {
            assert_eq!(app.list.scroll, list::LINE);
            return;
        }
        let first = app.list.scroll;
        assert!(first > 0.0, "the frame drawn for it moves");
        assert!(first < list::LINE, "it does not jump");
        assert!(app.animating());
        // Each frame goes on from the last, slower and slower.
        let mut steps = vec![first];
        for i in 1..=3 {
            let was = app.list.scroll;
            let _ = app.frame(t + i * FRAME);
            steps.push(app.list.scroll - was);
        }
        assert!(steps.is_sorted_by(|a, b| a > b), "{steps:?}");
        // A second notch heads on from where the first was going.
        turn(&mut app, 1.0, t + 4 * FRAME);
        let _ = app.frame(t + 4 * FRAME + GLIDE);
        assert_eq!(app.list.scroll, 2.0 * list::LINE);
        assert!(app.glide.is_none(), "no frames once it is there");
        // To a side, the list goes nowhere, and a glide goes on.
        turn(&mut app, 1.0, t + 2 * GLIDE);
        let on = app.list.scroll;
        let _ = app.wheel(ScrollDelta::Lines { x: 0.3, y: 0.0 }, t + 2 * GLIDE);
        assert!(app.list.scroll == on && app.glide.is_some());
    }

    /// Windows and X11 say a touchpad's scroll in parts of a notch, Wayland in pixels.
    #[test]
    fn a_touchpad_s_scroll_follows_the_fingers_at_once() {
        let (mut app, t) = window();
        let mut sum = 0.0;
        // One step is a whole notch by chance.
        for (i, lines) in [0.1, 0.4, 0.85, 1.0, 2.3, 0.025, -0.2]
            .into_iter()
            .enumerate()
        {
            turn(&mut app, lines, t + i as u32 * FRAME);
            sum += f64::from(lines) * list::LINE;
            assert!((app.list.scroll - sum).abs() < 1e-3, "{lines}");
            assert!(app.glide.is_none());
        }
        let before = app.list.scroll;
        turn(&mut app, 1.0, t + 7 * FRAME + PARTS_FOR);
        if motion::on() {
            assert!(app.glide.is_some(), "a wheel again");
        }
        let was = app.list.scroll;
        let pixels = ScrollDelta::Pixels { x: 0.0, y: -10.0 };
        let _ = app.wheel(pixels, t + 7 * FRAME + PARTS_FOR);
        assert_eq!(app.list.scroll, was + 10.0);
        assert!(was > before && app.glide.is_none(), "pixels end a glide");
    }

    /// A finer wheel's parts of a notch come on top of what the notch before has to go.
    #[test]
    fn a_part_of_a_notch_takes_nothing_from_a_glide() {
        let (mut app, t) = window();
        turn(&mut app, 1.0, t);
        let was = app.list.scroll;
        turn(&mut app, 0.125, t);
        assert!((app.list.scroll - was - list::LINE / 8.0).abs() < 1e-3);
        let _ = app.frame(t + GLIDE);
        assert!((app.list.scroll - list::LINE * 1.125).abs() < 1e-3);
    }

    /// How far, in time, the list is behind a wheel that spins freely.
    #[test]
    fn a_wheel_that_spins_freely_stays_close_and_smooth() {
        if !motion::on() {
            return;
        }
        for every in [4, 8, 16, 30].map(Duration::from_millis) {
            let (mut app, t) = window();
            let (mut turned, mut next) = (0, t);
            let (mut most, mut steps) = (0.0_f64, Vec::new());
            for i in 0..60 {
                let frame = t + i * FRAME;
                while next <= frame {
                    turn(&mut app, 1.0, next);
                    turned += 1;
                    next += every;
                }
                let was = app.list.scroll;
                let _ = app.frame(frame);
                steps.push(app.list.scroll - was);
                let behind = f64::from(turned) * list::LINE - app.list.scroll;
                most = most.max(behind / list::LINE * every.as_secs_f64());
            }
            assert!(most < 0.075, "{every:?}: {most} s behind");
            assert!(
                steps.iter().skip(1).all(|&by| by > 0.0),
                "{every:?}: {steps:?}"
            );
        }
    }
}
