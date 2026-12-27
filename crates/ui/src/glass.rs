//! The search glass that leads the query line: the app icon's mark alone, in one colour. Under
//! the pointer it brightens and grows a little, and its curl winds up tight, holds for a moment
//! and springs open again, once each time the pointer comes.
//!
//! The movement is in the drawing's own line, and every frame is a picture of its own. A picture
//! turned or scaled by the renderer instead has jagged edges at this size on the GPU, which takes
//! the nearest pixel, and the software renderer does not turn one at all.

use std::f32::consts::{PI, TAU};
use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use iced::advanced::svg::{Renderer as _, Svg};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{layout, renderer, Clipboard, Layout, Shell};
use iced::widget::svg;
use iced::{mouse, window, Color, Element, Event, Length, Rectangle, Size};

use crate::tween::{ease_out, part, Mix, Tween};

/// The square the glass has to itself, and how wide the mark in it is at rest and under the
/// pointer.
const ROOM: f32 = crate::tokens::CONTROL;
const REST: f32 = 18.0;
const LIT: f32 = 21.0;

/// Brightening and growing under the pointer, and back.
const WAKE: Duration = Duration::from_millis(180);
/// The curl winding up and springing open again, and how much of that is the winding up.
const WIND: Duration = Duration::from_millis(1000);
const UP: f32 = 0.55;

/// The search glass, `rest` in colour, and `lit` under the pointer.
pub fn glass<'a, Message: 'a>(rest: Color, lit: Color) -> Element<'a, Message> {
    Element::new(Glass { rest, lit })
}

struct Glass {
    rest: Color,
    lit: Color,
}

struct State {
    /// From rest (0) to under the pointer (1).
    lit: Tween<f32>,
    over: bool,
    /// Since when the curl winds up and opens.
    wound: Option<Instant>,
}

impl State {
    fn new() -> State {
        State {
            lit: Tween::new(0.0, ease_out),
            over: false,
            wound: None,
        }
    }

    /// The pointer is over the glass at `now`, or not. Whether the curl starts to wind up: when
    /// the pointer comes, unless it is still winding.
    fn point(&mut self, over: bool, now: Instant) -> bool {
        let came = !std::mem::replace(&mut self.over, over) && over;
        let starts = came && !self.winding(now) && crate::motion::on();
        if starts {
            self.wound = Some(now);
        }
        starts
    }

    fn winding(&self, now: Instant) -> bool {
        self.wound
            .is_some_and(|since| now.saturating_duration_since(since) < WIND)
    }

    /// How far the curl is wound up at `now`.
    fn wind(&self, now: Instant) -> f32 {
        self.wound.map_or(0.0, |since| wind(part(since, WIND, now)))
    }
}

/// How far the curl is wound up, `t` of the way through: 0 is the mark, 1 is tight. It swings
/// past both before it settles there.
fn wind(t: f32) -> f32 {
    if t >= 1.0 {
        0.0
    } else if t < UP {
        spring(t / UP, 4.5)
    } else {
        1.0 - spring((t - UP) / (1.0 - UP), 5.0)
    }
}

/// From 0 to 1 as a spring goes, past it and back, the sooner still the higher `damping` is.
fn spring(t: f32, damping: f32) -> f32 {
    1.0 - (-damping * t).exp() * (2.5 * PI * t).cos()
}

/// The mark's line: a curl about `MIDDLE` that leaves at 45 degrees as the handle.
struct Curl {
    /// How far from the middle the curl's inner end is, and its outer one.
    inner: f32,
    outer: f32,
    turns: f32,
    stroke: f32,
}

/// The small drawing of `assets/icon/make_icon.py`, and its full one, which the curl winds up to.
const SMALL: Curl = Curl {
    inner: 30.0,
    outer: 62.0,
    turns: 0.78,
    stroke: 26.0,
};
const FULL: Curl = Curl {
    inner: 8.0,
    outer: 64.0,
    turns: 1.55,
    stroke: 21.0,
};
const MIDDLE: f32 = 112.0;
/// Where the handle ends, on both axes.
const GRIP: f32 = 206.0;
/// The small drawing's own square, its stroke included: where it starts across and down, and
/// how wide it is.
const SQUARE: (f32, f32, f32) = (54.4, 50.6, 169.8);
/// Straight pieces enough for the curl to look round when it is wound up.
const PIECES: usize = 60;

impl Curl {
    /// The mark with its curl `wound` up so far.
    fn at(wound: f32) -> Curl {
        let mix = |a, b| f32::mix(a, b, wound);
        Curl {
            // Wound past tight, the inner end would come out on the other side of the middle.
            inner: mix(SMALL.inner, FULL.inner).max(3.0),
            outer: mix(SMALL.outer, FULL.outer),
            turns: mix(SMALL.turns, FULL.turns),
            stroke: mix(SMALL.stroke, FULL.stroke),
        }
    }

    /// The line from the curl's inner end to the end of the handle.
    fn path(&self) -> String {
        let mut d = String::with_capacity(16 * (PIECES + 2));
        for i in 0..=PIECES {
            let part = i as f32 / PIECES as f32;
            let angle = TAU * (0.125 - self.turns * (1.0 - part));
            let from = f32::mix(self.inner, self.outer, part);
            let (x, y) = (MIDDLE + from * angle.cos(), MIDDLE + from * angle.sin());
            let _ = write!(d, "{}{x:.2},{y:.2}", if i == 0 { 'M' } else { 'L' });
        }
        let _ = write!(d, "L{GRIP},{GRIP}");
        d
    }
}

/// The mark in the middle of its room, `size` wide, with its curl `wound` up so far. Black, for
/// the renderer to colour.
fn picture(wound: f32, size: f32) -> svg::Handle {
    let draw = || {
        let (x, y, wide) = SQUARE;
        let room = wide * ROOM / size;
        let clear = (room - wide) / 2.0;
        let curl = Curl::at(wound);
        let drawing = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{} {} {room} {room}"><path d="{}" fill="none" stroke="black" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round"/></svg>"#,
            x - clear,
            y - clear,
            curl.path(),
            curl.stroke,
        );
        svg::Handle::from_memory(drawing.into_bytes())
    };
    if (wound, size) == (0.0, REST) {
        static STILL: OnceLock<svg::Handle> = OnceLock::new();
        return STILL.get_or_init(draw).clone();
    }
    draw()
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Glass {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::new())
    }

    fn size(&self) -> Size<Length> {
        Size::new(ROOM.into(), ROOM.into())
    }

    fn layout(
        &mut self,
        _: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, ROOM, ROOM)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let over = cursor.is_over(layout.bounds()) && !crate::system::touch();
        state
            .lit
            .follow(f32::from(u8::from(over)), WAKE, event, shell);

        let frame = match event {
            Event::Window(window::Event::RedrawRequested(at)) => Some(*at),
            _ => None,
        };
        let now = frame.unwrap_or_else(Instant::now);
        if state.point(over, now) || frame.is_some() && state.winding(now) {
            shell.request_redraw();
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _: &iced::Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State>();
        let now = Instant::now();
        let lit = state.lit.at(now);
        let picture = picture(state.wind(now), f32::mix(REST, LIT, lit));
        let colour = crate::motion::mix(self.rest, self.lit, lit);
        renderer.draw_svg(Svg::new(picture).color(colour), layout.bounds(), *viewport);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The points of a drawing's line.
    fn points(d: &str) -> Vec<(f32, f32)> {
        d.split(['M', 'L', ' '])
            .filter_map(|p| p.split_once(','))
            .map(|(x, y)| (x.parse().unwrap(), y.parse().unwrap()))
            .collect()
    }

    #[test]
    fn at_rest_it_is_the_icons_small_drawing() {
        let icon = include_str!("../assets/icon/tray/dizzy-spell-tray-black.svg");
        let (_, d) = icon.split_once(" d=\"").unwrap();
        let icon = points(d.split_once('"').unwrap().0);
        let ours = points(&Curl::at(0.0).path());
        assert_eq!((icon.len(), ours.len()), (242, PIECES + 2));
        let every = icon[..241].iter().step_by(240 / PIECES).chain(icon.last());
        for (a, b) in every.zip(&ours) {
            assert!(
                (a.0 - b.0).abs() < 0.02 && (a.1 - b.1).abs() < 0.02,
                "{a:?} {b:?}"
            );
        }
        assert!(
            include_str!("../assets/icon/tray/dizzy-spell-tray-black.svg")
                .contains(&format!("stroke-width=\"{}\"", SMALL.stroke))
        );
    }

    #[test]
    fn the_curl_winds_up_and_ends_as_it_began_without_a_jump() {
        assert!(wind(0.0).abs() < 1e-6);
        assert_eq!(wind(1.0), 0.0);
        let steps: Vec<f32> = (0..=1000).map(|i| wind(i as f32 / 1000.0)).collect();
        for pair in steps.windows(2) {
            assert!((pair[0] - pair[1]).abs() < 0.03, "{pair:?}");
        }
        let tight = steps[400..550].iter().all(|w| (w - 1.0).abs() < 0.05);
        assert!(tight, "it holds, wound up");
    }

    #[test]
    fn it_winds_up_once_each_time_the_pointer_comes() {
        let start = Instant::now();
        let mut state = State::new();
        let mut at = |ms, over| state.point(over, start + Duration::from_millis(ms));
        assert!(!at(0, false));
        assert!(at(10, true));
        assert!(!at(20, true), "it is there already");
        assert!(!at(30, false));
        assert!(!at(40, true), "still winding");
        assert!(!at(2_000, true), "it never left");
        assert!(!at(2_010, false));
        assert!(at(2_020, true), "it came again");
    }

    #[test]
    fn the_wound_up_curl_never_leaves_its_room() {
        let (x, y, wide) = SQUARE;
        let clear = (wide * ROOM / LIT - wide) / 2.0;
        for i in 0..=100 {
            let curl = Curl::at(wind(i as f32 / 100.0));
            let reach = curl.stroke / 2.0;
            for (px, py) in points(&curl.path()) {
                assert!(px - reach > x - clear && px + reach < x + wide + clear);
                assert!(py - reach > y - clear && py + reach < y + wide + clear);
            }
        }
    }
}
