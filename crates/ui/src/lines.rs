//! The preview pane's view of a text file: it draws only the lines in view, so a file of a
//! million lines costs what a screenful does, and its scrollbars are sized to the whole file
//! from the first frame (`textfile` counted its lines), so nothing jumps as more is read.
//!
//! It scrolls on its own: the wheel (Shift for sideways), its two scrollbars (press the thumb
//! to drag it, or the lane to jump there), and the middle button. A middle press and drag
//! scrolls toward the pointer, faster the further it goes, until the button comes up; a
//! middle click without a drag keeps scrolling that way until the next click, as browsers do.
//!
//! Its text can be selected with the mouse (`select`), past its edges too: it scrolls on then.
//!
//! The lines it holds are a window of the file (`preview::Lines`). When the view nears either
//! end of the window it asks for the window around it (`Sends::need`), and draws lines not read
//! yet as blank until it comes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Instant;

use iced::advanced::graphics::text::{current_version, Version};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::text::{self, Paragraph as _, Renderer as _};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{
    keyboard, mouse, window, Element, Event, Length, Pixels, Point, Rectangle, Size, Vector,
};

use crate::found::{scrolled, At, Goal, Marking};
use crate::preview::{text_of as text_in, Lines, Run};
use crate::select::{self, Pos, Selected, Selecting, Unit};
use crate::tokens::{self as tk, Tokens};
use crate::wrap::forward;

type P = crate::select::Para;

/// Height of a line of text at `MEASURED_AT`.
const LINE_H: f32 = 17.0;

/// Height of a line: as the text, larger on a touch screen and with the person's text size.
pub fn line_h() -> f32 {
    (LINE_H * tk::sizes().caption / tk::MEASURED_AT).round()
}
/// Room around the text (the other previews keep it too).
pub(crate) const PAD_X: f32 = tk::SPACE_LG;
pub(crate) const PAD_Y: f32 = tk::SPACE_MD;
/// A scrollbar's thickness, and the shortest a thumb gets.
const BAR: f32 = crate::styles::THUMB;
const THUMB_MIN: f32 = 24.0;
/// The middle button's scroll mark: its ring's radius, and the dot's in it.
const MARK_R: f32 = 11.0;
const MARK_DOT: f32 = 2.5;
/// Lines a wheel notch scrolls.
const NOTCH: f32 = 3.0;
/// Lines short of a window's end at which the next window is asked for.
const MARGIN: usize = 150;
/// The middle button's autoscroll: no motion within this many pixels of where it was
/// pressed; beyond, `distance ^ SPEED_POW` pixels a second (as iced's scrollable does).
const DEADZONE: f32 = 12.0;
const SPEED_POW: f32 = 1.5;
/// A middle press that moves less than this is a click (scrolling stays on until the next).
const CLICK_SLOP: f32 = 6.0;
/// Paragraphs kept laid out beyond those in view, and the characters they may have in all:
/// each takes about 260 bytes laid out, so 600 lines as long as they are drawn took 265 MB.
const KEEP: usize = 300;
const KEEP_CHARS: usize = 100_000;

pub struct View<'a, Message> {
    lines: &'a Lines,
    /// Which file: the view goes back to its top when this changes.
    file: u64,
    t: Tokens,
    sends: Sends<Message>,
    /// What is marked, where the match to show is, and a number for this match of these words in
    /// this file: the view scrolls there once for each.
    marking: Marking<'a>,
    at: Option<At>,
    goal: u64,
}

/// What the view says: that it nears the end of the window of lines it has, with the first and
/// the last in view, and that what is selected is to be copied.
pub struct Sends<Message> {
    pub need: fn(usize, usize) -> Message,
    pub copy: fn(Selected) -> Message,
}

/// The lines of `lines` in a view that scrolls. What `marking` says is marked, and for each new
/// `goal` it scrolls to the match given with it.
pub fn view<'a, Message: 'a>(
    lines: &'a Lines,
    file: u64,
    t: Tokens,
    marking: Marking<'a>,
    (goal, at): (u64, Option<At>),
    sends: Sends<Message>,
) -> Element<'a, Message> {
    Element::new(View {
        lines,
        file,
        t,
        sends,
        marking,
        at,
        goal,
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Bar {
    Y,
    X,
}

#[derive(Debug, Clone, Copy)]
struct Auto {
    origin: Point,
    at: Point,
    /// The button is still down (a drag); else a click left it on.
    held: bool,
    moved: bool,
    last: Option<Instant>,
}

#[derive(Default)]
struct State {
    file: u64,
    /// Scrolled this far down and right, in pixels.
    y: f64,
    x: f32,
    /// A thumb being dragged, and where on it it was grabbed.
    drag: Option<(Bar, f32)>,
    auto: Option<Auto>,
    /// Shift is down: the wheel scrolls sideways, and a click selects as far as there.
    shift: bool,
    selecting: Selecting,
    /// The body the window last checked it covers (`Lines` by address).
    checked: usize,
    /// The last goal scrolled to, and the last whose lines were asked for, with
    /// the body that lacked them.
    reached: Option<u64>,
    sought: Option<(u64, usize)>,
    /// Lines laid out so far.
    paras: RefCell<Paras>,
    /// Width of a character of the mono face, measured once.
    advance: Cell<f32>,
    /// The widest line laid out so far, in pixels.
    measured: Cell<f32>,
}

/// Lines laid out, by line number, from one body with the fonts loaded at one time.
#[derive(Default)]
struct Paras {
    /// The body they are from (`Lines` by address).
    body: usize,
    /// What is marked in them (`View::goal`).
    goal: u64,
    /// The font system's version they were shaped with. A font loaded since, for characters
    /// no loaded font had (`crate::fonts`), draws what these show as boxes.
    fonts: Version,
    laid: HashMap<usize, Laid>,
    /// About how many characters `laid` has.
    chars: usize,
}

struct Laid {
    para: P,
    /// Where in it the marked words are, and which are of the current match.
    marks: Vec<(Rectangle, bool)>,
}

impl Paras {
    /// Forget every line unless they are from `body`, marked for `goal` and shaped with the fonts of `fonts`.
    /// Another body may hold other text or colours under a line number (the same window
    /// coloured once the grammar caught up, say).
    fn keep_for(&mut self, body: usize, goal: u64, fonts: Version) {
        if (self.body, self.goal, self.fonts) != (body, goal, fonts) {
            (self.body, self.goal) = (body, goal);
            self.fonts = fonts;
            self.laid.clear();
            self.chars = 0;
        }
    }

    /// Line `i` of `lines`, which has it, laid out unless it is already.
    fn line(&mut self, i: usize, lines: &Lines, marking: Marking<'_>, t: Tokens) -> &Laid {
        self.laid.entry(i).or_insert_with(|| {
            let runs = &lines.lines[i - lines.start];
            self.chars += chars(runs);
            let spans: Vec<text::Span<'_, (), iced::Font>> = runs
                .iter()
                .map(|r| text::Span::new(r.text.as_str()).color_maybe(r.color))
                .collect();
            let (hits, on) = hits(i, lines, marking);
            let (spans, marked) = crate::found::mark_at(t, spans, &hits, on);
            let para = P::with_spans(text_of(spans.as_slice()));
            let marks = marked.iter().flat_map(|&(k, on)| {
                let bounds = para.span_bounds(k).into_iter();
                bounds.map(move |b| (b, on))
            });
            Laid {
                marks: marks.collect(),
                para,
            }
        })
    }

    /// Forget lines far from `first..=last`, which are in view, once there are too many: all
    /// others when it is their length that is too much, so that the next time is a long way off.
    fn tidy(&mut self, first: usize, last: usize, lines: &Lines) {
        let beyond = if self.chars > KEEP_CHARS {
            0
        } else if self.laid.len() > 2 * KEEP {
            KEEP
        } else {
            return;
        };
        self.laid
            .retain(|&i, _| i + beyond >= first && i <= last + beyond);
        self.chars = self
            .laid
            .keys()
            .filter_map(|i| lines.lines.get(i.checked_sub(lines.start)?))
            .map(|line| chars(line))
            .sum();
    }
}

/// Characters in a line, or a few more: counted in bytes.
fn chars(runs: &[Run]) -> usize {
    runs.iter().map(|r| r.text.len()).sum()
}

/// Where in line `i` the matches are, of one that goes on over lines what is in this one, and
/// which of them is the current one.
fn hits(i: usize, lines: &Lines, marking: Marking<'_>) -> (Vec<(usize, usize)>, Option<usize>) {
    let find = marking.find;
    if find.is_empty() {
        return (Vec::new(), None);
    }
    let on = find.lines_on();
    let mut text = String::new();
    let (mut own, mut current) = (0..0, 0..0);
    for k in (i.saturating_sub(on)..=i + on).filter(|&k| lines.has(k)) {
        let from = text.len();
        let runs = &lines.lines[k - lines.start];
        text.extend(runs.iter().map(|r| r.text.as_str()));
        if k == i {
            own = from..text.len();
        }
        if marking.on.is_some_and(|at| at.row == k) {
            current = from..text.len() + 1;
        }
        text.push('\n');
    }
    let all = find.all(&text);
    let mut starts = all.iter().filter(|(a, _)| current.contains(a));
    let current = marking.on.and_then(|at| starts.nth(at.nth)).copied();
    let mut on = None;
    let mut found = Vec::new();
    for hit in all {
        let (a, b) = (hit.0.max(own.start), hit.1.min(own.end));
        if a < b {
            on = on.or((Some(hit) == current).then_some(found.len()));
            found.push((a - own.start, b - own.start));
        }
    }
    (found, on)
}

/// Where the parts of the view are, for a state and bounds.
struct Geo {
    max_y: f64,
    max_x: f32,
    /// Lane and thumb of each bar, when it scrolls that way.
    y_bar: Option<(Rectangle, Rectangle)>,
    x_bar: Option<(Rectangle, Rectangle)>,
}

impl<Message> View<'_, Message> {
    /// Rows drawn: the lines and, for a file cut short, a note under them.
    fn rows(&self) -> usize {
        self.lines.total + usize::from(self.lines.capped)
    }

    fn geo(&self, s: &State, b: Rectangle) -> Geo {
        let adv = advance(s);
        let wide = (self.lines.widest as f32 * adv).max(s.measured.get());
        let content = Size::new(
            wide + 2.0 * PAD_X,
            self.rows() as f32 * line_h() + 2.0 * PAD_Y,
        );
        let scroll_x = content.width > b.width;
        let scroll_y = content.height > b.height;
        let max_y = (f64::from(content.height) - f64::from(b.height)).max(0.0);
        let max_x = (content.width - b.width).max(0.0);
        let y_bar = scroll_y.then(|| {
            let lane = Rectangle::new(
                Point::new(b.x + b.width - BAR, b.y),
                Size::new(BAR, b.height - if scroll_x { BAR } else { 0.0 }),
            );
            let len = (lane.height * b.height / content.height)
                .max(THUMB_MIN)
                .min(lane.height);
            let top = ((lane.height - len) as f64 * (s.y / max_y).clamp(0.0, 1.0)) as f32;
            (
                lane,
                Rectangle::new(Point::new(lane.x, lane.y + top), Size::new(BAR, len)),
            )
        });
        let x_bar = scroll_x.then(|| {
            let lane = Rectangle::new(
                Point::new(b.x, b.y + b.height - BAR),
                Size::new(b.width - if scroll_y { BAR } else { 0.0 }, BAR),
            );
            let len = (lane.width * b.width / content.width)
                .max(THUMB_MIN)
                .min(lane.width);
            let left = (lane.width - len) * (s.x / max_x).clamp(0.0, 1.0);
            (
                lane,
                Rectangle::new(Point::new(lane.x + left, lane.y), Size::new(len, BAR)),
            )
        });
        Geo {
            max_y,
            max_x,
            y_bar,
            x_bar,
        }
    }

    /// The first and last line in view.
    fn in_view(&self, s: &State, b: Rectangle) -> (usize, usize) {
        let top = (s.y - f64::from(PAD_Y)).max(0.0);
        let first = (top / f64::from(line_h())) as usize;
        let last = ((top + f64::from(b.height)) / f64::from(line_h())) as usize;
        let end = self.lines.total.saturating_sub(1);
        (first.min(end), last.min(end))
    }

    /// Ask for the window around the view when it nears the end of the one held.
    fn check(&self, s: &State, b: Rectangle, shell: &mut Shell<'_, Message>) {
        let l = self.lines;
        let (first, last) = self.in_view(s, b);
        let end = l.start + l.lines.len();
        let short_above = l.start > 0 && first < l.start + MARGIN;
        let short_below = end < l.total && last + MARGIN > end;
        if short_above || short_below || l.grey {
            shell.publish((self.sends.need)(first, last));
        }
    }

    /// Scroll to the match to show, once for each goal. Whether it waits for the lines there: a
    /// pane opened again may hold those of another place.
    fn reach(&self, s: &mut State, b: Rectangle, shell: &mut Shell<'_, Message>) -> bool {
        let line = self.at.map(|at| at.row).filter(|&i| i < self.lines.total);
        let Some(line) = line.filter(|_| s.reached != Some(self.goal) && b.height > 0.0) else {
            return false;
        };
        if !self.lines.has(line) {
            let now = Some((self.goal, std::ptr::from_ref(self.lines) as usize));
            if s.sought != now {
                s.sought = now;
                shell.publish((self.sends.need)(line, line));
            }
            return true;
        }
        s.reached = Some(self.goal);
        let mark = {
            let mut paras = s.paras.borrow_mut();
            paras.keep_for(
                std::ptr::from_ref(self.lines) as usize,
                self.goal,
                current_version(),
            );
            let laid = paras.line(line, self.lines, self.marking, self.t);
            s.measured
                .set(s.measured.get().max(laid.para.min_bounds().width));
            let on = laid.marks.iter().find(|(_, on)| *on);
            on.or(laid.marks.first()).map(|(mark, _)| *mark)
        };
        let g = self.geo(s, b);
        // In f64, as the lines are drawn; near the view, what is left fits an f32.
        let top = f64::from(PAD_Y) + line as f64 * f64::from(line_h());
        let from = (top - s.y) as f32;
        let seen = scrolled(0.0, b.height, from, from + line_h()).is_none() && from >= 0.0;
        if !seen {
            self.set_y(s, &g, top - f64::from(b.height / 3.0));
        }
        if let Some(m) = mark {
            let x = PAD_X + m.x;
            if let Some(x) = scrolled(s.x, b.width, x, x + m.width) {
                self.set_x(s, &g, x);
            }
        }
        false
    }

    /// What `unit` takes at `p`: of the line there, or the nearest to it, if that is held.
    fn at(&self, s: &State, b: Rectangle, p: Point, unit: Unit) -> Option<(Pos, Pos)> {
        let p = select::into(p, b);
        let y = f64::from(p.y - b.y - PAD_Y) + s.y;
        let row = (y / f64::from(line_h())).max(0.0) as usize;
        let row = row.min(self.lines.total.checked_sub(1)?);
        if !self.lines.has(row) {
            return None;
        }
        let mut paras = s.paras.borrow_mut();
        let body = std::ptr::from_ref(self.lines) as usize;
        paras.keep_for(body, self.goal, current_version());
        let laid = paras.line(row, self.lines, self.marking, self.t);
        let at = select::hit(&laid.para, Point::new(p.x - b.x - PAD_X + s.x, 0.0));
        let text = text_in(&self.lines.lines[row - self.lines.start]);
        Some(unit.at(row, 0, &text, at))
    }

    /// Where line `i`, laid out as `para`, is selected; where that goes on to the next line, a
    /// little past its end.
    fn selected(&self, s: &State, i: usize, para: &P) -> Vec<Rectangle> {
        let Some(all) = s.selecting.selected().filter(|all| all.touches(i, 0)) else {
            return Vec::new();
        };
        let len = chars(&self.lines.lines[i - self.lines.start]);
        let part = all.within(i, 0, len).unwrap_or_default();
        let mut boxes = select::boxes(para, part);
        if all.to.row > i {
            let end = Point::new(para.min_bounds().width, 0.0);
            boxes.push(Rectangle::new(end, Size::new(advance(s) / 2.0, line_h())));
        }
        boxes
    }

    fn set_y(&self, s: &mut State, g: &Geo, y: f64) -> bool {
        let y = y.clamp(0.0, g.max_y);
        let changed = y != s.y;
        s.y = y;
        changed
    }

    fn set_x(&self, s: &mut State, g: &Geo, x: f32) -> bool {
        let x = x.clamp(0.0, g.max_x);
        let changed = x != s.x;
        s.x = x;
        changed
    }

    /// The thumb of `bar` grabbed `grab` pixels from its start, with the pointer at `p`.
    fn drag_to(&self, s: &mut State, g: &Geo, bar: Bar, grab: f32, p: Point) -> bool {
        match (bar, g.y_bar, g.x_bar) {
            (Bar::Y, Some((lane, thumb)), _) => {
                let room = (lane.height - thumb.height).max(1.0);
                let f = ((p.y - lane.y - grab) / room).clamp(0.0, 1.0);
                self.set_y(s, g, f64::from(f) * g.max_y)
            }
            (Bar::X, _, Some((lane, thumb))) => {
                let room = (lane.width - thumb.width).max(1.0);
                let f = ((p.x - lane.x - grab) / room).clamp(0.0, 1.0);
                self.set_x(s, g, f * g.max_x)
            }
            _ => false,
        }
    }
}

/// The mono face's advance at the pane's size.
fn advance(s: &State) -> f32 {
    if s.advance.get() == 0.0 {
        let p = P::with_text(text_of("0000000000"));
        s.advance.set((p.min_bounds().width / 10.0).max(1.0));
    }
    s.advance.get()
}

fn text_of<C>(content: C) -> text::Text<C, iced::Font> {
    text::Text {
        content,
        bounds: Size::new(f32::INFINITY, line_h()),
        size: Pixels(tk::sizes().caption),
        line_height: text::LineHeight::Absolute(Pixels(line_h())),
        font: crate::MONO,
        align_x: text::Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: text::Shaping::Advanced,
        wrapping: text::Wrapping::None,
    }
}

fn grows(r: Rectangle, by: f32) -> Rectangle {
    Rectangle::new(
        Point::new(r.x - by, r.y - by),
        Size::new(r.width + 2.0 * by, r.height + 2.0 * by),
    )
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for View<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            file: self.file,
            ..State::default()
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let s = tree.state.downcast_mut::<State>();
        if s.file != self.file {
            *s = State {
                file: self.file,
                advance: Cell::new(s.advance.get()),
                shift: s.shift,
                ..State::default()
            };
        }
        layout::Node::new(limits.max())
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let s = tree.state.downcast_mut::<State>();
        let b = layout.bounds();
        let waits = self.reach(s, b, shell);
        let g = self.geo(s, b);
        // The body changed: keep the view where it was, in bounds, and see that it is covered.
        let body = std::ptr::from_ref(self.lines) as usize;
        if s.checked != body && !waits {
            s.checked = body;
            self.set_y(s, &g, s.y);
            self.set_x(s, &g, s.x);
            self.check(s, b, shell);
        }

        // While the middle button scrolls, any other press, the wheel or a key ends it.
        if let Some(auto) = s.auto {
            let ends = match event {
                Event::Mouse(mouse::Event::ButtonPressed(_))
                | Event::Mouse(mouse::Event::WheelScrolled { .. })
                | Event::Keyboard(keyboard::Event::KeyPressed { .. }) => true,
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Middle)) => {
                    if auto.moved {
                        true
                    } else {
                        s.auto = Some(Auto {
                            held: false,
                            ..auto
                        });
                        false
                    }
                }
                _ => false,
            };
            if ends {
                s.auto = None;
                shell.capture_event();
                shell.request_redraw();
                return;
            }
        }

        let mut scrolled = false;
        match event {
            _ if select::copies(event, shell) => {
                if let Some(selected) = s.selecting.selected() {
                    shell.publish((self.sends.copy)(selected));
                    shell.capture_event();
                }
            }
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => s.shift = m.shift(),
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if !cursor.is_over(b) {
                    return;
                }
                let (dx, dy) = match *delta {
                    mouse::ScrollDelta::Lines { x, y } => {
                        (-x * NOTCH * line_h(), -y * NOTCH * line_h())
                    }
                    mouse::ScrollDelta::Pixels { x, y } => (-x, -y),
                };
                // Shift turns the wheel sideways.
                let (dx, dy) = if dx == 0.0 && s.shift {
                    (dy, 0.0)
                } else {
                    (dx, dy)
                };
                let y = self.set_y(s, &g, s.y + f64::from(dy));
                let x = self.set_x(s, &g, s.x + dx);
                scrolled = y || x;
                if scrolled {
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(p) = cursor.position_over(b) else {
                    if s.selecting.clear() {
                        shell.request_redraw();
                    }
                    return;
                };
                for (bar, lane) in [(Bar::Y, g.y_bar), (Bar::X, g.x_bar)] {
                    let Some((lane, thumb)) = lane else { continue };
                    // A little wider than drawn: a 6 px bar is a small target.
                    if !grows(lane, 3.0).contains(p) {
                        continue;
                    }
                    let grab = if grows(thumb, 3.0).contains(p) {
                        match bar {
                            Bar::Y => p.y - thumb.y,
                            Bar::X => p.x - thumb.x,
                        }
                    } else {
                        // The lane: the thumb's middle jumps to the pointer.
                        match bar {
                            Bar::Y => thumb.height / 2.0,
                            Bar::X => thumb.width / 2.0,
                        }
                    };
                    s.drag = Some((bar, grab));
                    scrolled = self.drag_to(s, &g, bar, grab, p);
                    shell.capture_event();
                    break;
                }
                if s.drag.is_none() {
                    let unit = s.selecting.press(p);
                    match self.at(s, b, p, unit) {
                        Some(what) => s.selecting.take(what, s.shift),
                        None => _ = s.selecting.clear(),
                    }
                }
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if s.drag.take().is_some() {
                    shell.capture_event();
                    shell.request_redraw();
                } else if let Some((p, unit)) = s.selecting.release() {
                    let what = self.at(s, b, p, unit);
                    s.selecting.to(what);
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Middle)) => {
                let Some(p) = cursor.position_over(b) else {
                    return;
                };
                if g.y_bar.is_none() && g.x_bar.is_none() {
                    return;
                }
                s.auto = Some(Auto {
                    origin: p,
                    at: p,
                    held: true,
                    moved: false,
                    last: None,
                });
                shell.capture_event();
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some((bar, grab)) = s.drag {
                    scrolled = self.drag_to(s, &g, bar, grab, *position);
                    shell.capture_event();
                } else if let Some(auto) = &mut s.auto {
                    auto.at = *position;
                    if auto.held && auto.origin.distance(*position) > CLICK_SLOP {
                        auto.moved = true;
                    }
                    shell.request_redraw();
                } else if s.selecting.drag(*position) {
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some((p, unit)) = s.selecting.held() {
                    let what = self.at(s, b, p, unit);
                    s.selecting.to(what);
                    if let Some(by) = s.selecting.scroll(*now, b) {
                        let y = self.set_y(s, &g, s.y + f64::from(by.y));
                        let x = self.set_x(s, &g, s.x + by.x);
                        scrolled = y || x;
                        // The first frame past the edge only starts the clock.
                        if by == Vector::ZERO {
                            shell.request_redraw();
                        }
                    }
                }
                if let Some(auto) = s.auto {
                    let dt = auto
                        .last
                        .map_or(0.0, |l| now.saturating_duration_since(l).as_secs_f32())
                        .min(0.1);
                    let speed = |d: f32| {
                        let over = d.abs() - DEADZONE;
                        if over > 0.0 {
                            d.signum() * over.powf(SPEED_POW)
                        } else {
                            0.0
                        }
                    };
                    let d = auto.at - auto.origin;
                    let y = self.set_y(s, &g, s.y + f64::from(speed(d.y) * dt));
                    let x = self.set_x(s, &g, s.x + speed(d.x) * dt);
                    scrolled |= y || x;
                    s.auto = Some(Auto {
                        last: Some(*now),
                        ..auto
                    });
                    shell.request_redraw();
                }
            }
            _ => {}
        }
        if scrolled {
            shell.request_redraw();
            self.check(s, b, shell);
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let s = tree.state.downcast_ref::<State>();
        if s.auto.is_some() {
            mouse::Interaction::AllScroll
        } else if s.drag.is_some() {
            mouse::Interaction::Grabbing
        } else if let Some(p) = cursor.position_over(layout.bounds()) {
            let g = self.geo(s, layout.bounds());
            let over = |bar: Option<(Rectangle, Rectangle)>| {
                bar.is_some_and(|(lane, _)| grows(lane, 3.0).contains(p))
            };
            match over(g.y_bar) || over(g.x_bar) {
                true => mouse::Interaction::default(),
                false => mouse::Interaction::Text,
            }
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let s = tree.state.downcast_ref::<State>();
        let t = self.t;
        let b = layout.bounds();
        let Some(clip) = b.intersection(viewport) else {
            return;
        };
        let g = self.geo(s, b);
        let (first, last) = self.in_view(s, b);
        let l = self.lines;
        let body = std::ptr::from_ref(l) as usize;
        let mut paras = s.paras.borrow_mut();
        paras.keep_for(body, self.goal, current_version());
        let left = b.x + PAD_X - s.x;
        // Line `i`'s top, worked out in f64: a million lines down is 17 million pixels, where
        // an f32 is only good to 2 px and the lines would wobble.
        let line_y = |i: usize| b.y + PAD_Y + (i as f64 * f64::from(line_h()) - s.y) as f32;
        let mut widest = s.measured.get();
        renderer.with_layer(clip, |renderer| {
            for i in first..=last {
                if !l.has(i) {
                    continue;
                }
                let empty = l.lines[i - l.start].is_empty();
                if empty && !s.selecting.selected().is_some_and(|all| all.touches(i, 0)) {
                    continue;
                }
                let laid = paras.line(i, l, self.marking, t);
                widest = widest.max(laid.para.min_bounds().width);
                let at = Point::new(left, line_y(i));
                for &(mark, on) in &laid.marks {
                    let mark = Quad {
                        bounds: mark + (at - Point::ORIGIN),
                        border: crate::styles::hit_edge(t, on),
                        ..Quad::default()
                    };
                    renderer.fill_quad(mark, t.match_bg);
                }
                select::show(renderer, t, at, &self.selected(s, i, &laid.para));
                if !empty {
                    renderer.fill_paragraph(&laid.para, at, t.ink, clip);
                }
            }
            if l.capped && last + 1 >= l.total {
                let y = line_y(l.total);
                renderer.fill_text(
                    text::Text {
                        content: format!(
                            "Only the first {} MB of this file is shown.",
                            crate::textfile::MAX_BYTES >> 20
                        ),
                        font: crate::sans(),
                        ..text_of(String::new())
                    },
                    Point::new(b.x + PAD_X, y),
                    t.ink_muted,
                    clip,
                );
            }
        });
        paras.tidy(first, last, l);
        s.measured.set(widest);

        // The scrollbars over the text, like the scrollable's around the other previews.
        let hover = |r: Rectangle| cursor.position().is_some_and(|p| grows(r, 3.0).contains(p));
        renderer.with_layer(clip, |renderer| {
            for (bar, lanes) in [(Bar::Y, g.y_bar), (Bar::X, g.x_bar)] {
                let Some((lane, thumb)) = lanes else { continue };
                let on = s.drag.is_some_and(|(d, _)| d == bar) || hover(lane);
                renderer.fill_quad(
                    Quad {
                        bounds: thumb,
                        border: crate::styles::thumb_edge(),
                        ..Quad::default()
                    },
                    if on { t.border_strong } else { t.hairline },
                );
            }
            // Where the middle button was pressed: a ring with a dot, as browsers mark it.
            if let Some(auto) = s.auto {
                let (r, d) = (MARK_R, MARK_DOT);
                let ((ring_edge, ring_fill), (dot_edge, dot_fill)) =
                    crate::styles::scroll_mark(t, r, d);
                let ring =
                    Rectangle::new(auto.origin - Vector::new(r, r), Size::new(2.0 * r, 2.0 * r));
                renderer.fill_quad(
                    Quad {
                        bounds: ring,
                        border: ring_edge,
                        ..Quad::default()
                    },
                    ring_fill,
                );
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle::new(
                            auto.origin - Vector::new(d, d),
                            Size::new(2.0 * d, 2.0 * d),
                        ),
                        border: dot_edge,
                        ..Quad::default()
                    },
                    dot_fill,
                );
            }
        });
    }
}

/// Around iced's scrollable (the other previews): its middle-button scrolling stays on until
/// the next click; this ends it when the button comes up after a drag too, as `View` does. It
/// also scrolls to `goal`, once for each.
pub fn release_ends<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    file: u64,
    goal: Option<Goal>,
) -> Element<'a, Message> {
    Element::new(ReleaseEnds {
        content: content.into(),
        file,
        goal,
    })
}

struct ReleaseEnds<'a, Message> {
    content: Element<'a, Message>,
    file: u64,
    goal: Option<Goal>,
}

struct Ends {
    file: u64,
    /// The last goal scrolled to.
    reached: Option<u64>,
    pressed: Pressed,
}

#[derive(Default)]
struct Pressed(Option<Point>, bool);

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for ReleaseEnds<'_, Message> {
    crate::wrap::passes!(size, layout, operate, mouse_interaction, draw, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Ends>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Ends {
            file: self.file,
            reached: None,
            pressed: Pressed::default(),
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        let ends = tree.state.downcast_mut::<Ends>();
        if ends.file != self.file {
            ends.file = self.file;
            ends.reached = None;
            tree.children = self.children();
        } else {
            tree.diff_children(std::slice::from_ref(&self.content));
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let pressed = &mut tree.state.downcast_mut::<Ends>().pressed;
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Middle)) => {
                *pressed = Pressed(cursor.position_over(layout.bounds()), false);
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Pressed(Some(at), moved) = pressed {
                    *moved |= at.distance(*position) > CLICK_SLOP;
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Middle)) => {
                let Pressed(at, moved) = std::mem::take(pressed);
                if at.is_some() && moved {
                    // A wheel event of no distance ends the scrollable's autoscroll and moves
                    // nothing.
                    let stop = Event::Mouse(mouse::Event::WheelScrolled {
                        delta: mouse::ScrollDelta::Pixels { x: 0.0, y: 0.0 },
                    });
                    forward!(
                        self, tree, &stop, layout, cursor, renderer, clipboard, shell, viewport
                    );
                    return;
                }
            }
            _ => {}
        }
        // Before the first frame draws, and before what is in it learns what is in view.
        let frame = matches!(event, Event::Window(window::Event::RedrawRequested(_)));
        let ends = tree.state.downcast_mut::<Ends>();
        if let Some(goal) = self.goal.filter(|g| frame && ends.reached != Some(g.id)) {
            ends.reached = Some(goal.id);
            let inner = &mut tree.children[0];
            if crate::found::reveal(&mut self.content, inner, layout, renderer, goal.to) {
                shell.invalidate_layout();
                shell.request_redraw();
            }
        }
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::found::Find;
    use iced::advanced::text::Difference;

    /// A font loaded after lines were laid out (one with characters they show as boxes) lays
    /// them out again: the body alone does not change.
    #[test]
    fn a_font_loaded_since_lays_the_lines_out_again() {
        let mut r = crate::view::testing::renderer();
        let lines = Lines {
            total: 3,
            start: 0,
            lines: ["fn main() {", "    println!(\"hi\");", "}"]
                .map(|line| {
                    vec![crate::preview::Run {
                        text: line.to_string(),
                        color: None,
                    }]
                })
                .to_vec(),
            widest: 20,
            capped: false,
            grey: false,
            hex: false,
        };
        let none = Find::default();
        let mut v = View {
            lines: &lines,
            file: 1,
            t: tk::LIGHT,
            sends: Sends {
                need: |_, _| (),
                copy: |_| (),
            },
            marking: Marking::of(&none),
            at: None,
            goal: 0,
        };
        let mut tree = Tree::new(&v as &dyn Widget<(), iced::Theme, iced::Renderer>);
        let size = Size::new(400.0, 300.0);
        let node = v.layout(&mut tree, &r, &layout::Limits::new(Size::ZERO, size));
        let draw = |r: &mut iced::Renderer| {
            v.draw(
                &tree,
                r,
                &iced::Theme::Light,
                &renderer::Style::default(),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &Rectangle::new(Point::ORIGIN, size),
            );
        };
        // Whether a line laid out is from before the last font load.
        let stale = |tree: &Tree| {
            let s = tree.state.downcast_ref::<State>();
            let paras = s.paras.borrow();
            paras
                .laid
                .values()
                .any(|l| l.para.compare(text_of(())) == Difference::Shape)
        };
        draw(&mut r);
        let laid = tree.state.downcast_ref::<State>().paras.borrow().laid.len();
        assert_eq!(laid, 3, "every line laid out");
        // A font loaded: a copy of a bundled one, so no text draws differently.
        iced::advanced::graphics::text::font_system()
            .write()
            .unwrap()
            .load_font(std::borrow::Cow::Owned(crate::fonts::FILES[4].to_vec()));
        // Another test's font may load between a draw and the look; one draw with none
        // between is enough.
        assert!(
            (0..5).any(|_| {
                draw(&mut r);
                !stale(&tree)
            }),
            "lines laid out with the fonts before stay"
        );
    }

    /// A pane opened again may hold other lines than those of the match: it asks for them, once,
    /// and goes there when they come.
    #[test]
    fn a_match_out_of_the_window_is_asked_for() {
        let r = crate::view::testing::renderer();
        let held = |start: usize| Lines {
            total: 10_000,
            start,
            lines: vec![crate::textfile::plain_line("text"); 1_000],
            widest: 4,
            capped: false,
            grey: false,
            hex: false,
        };
        let (top, other, there) = (held(0), held(64), held(6_976));
        let find = Find::new(&["text".into()]);
        let view = |lines| View {
            lines,
            file: 1,
            t: tk::LIGHT,
            sends: Sends {
                need: |first, last| (first, last),
                copy: |_| (0, 0),
            },
            marking: Marking::of(&find),
            at: Some(At {
                row: 7_500,
                part: 0.0,
                nth: 0,
            }),
            goal: 1,
        };
        type Seen<'a> = dyn Widget<(usize, usize), iced::Theme, iced::Renderer> + 'a;
        let mut tree = Tree::new(&view(&top) as &Seen<'_>);
        let size = Size::new(400.0, 300.0);
        let mut frame = |lines| {
            let mut v = view(lines);
            let node = v.layout(&mut tree, &r, &layout::Limits::new(Size::ZERO, size));
            let mut asked = Vec::new();
            v.update(
                &mut tree,
                &Event::Window(window::Event::RedrawRequested(std::time::Instant::now())),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut asked),
                &Rectangle::with_size(size),
            );
            (asked, tree.state.downcast_ref::<State>().y)
        };
        assert_eq!(frame(&top), (vec![(7_500, 7_500)], 0.0));
        assert_eq!(frame(&top), (vec![], 0.0));
        // Others came instead: once more.
        assert_eq!(frame(&other).0, [(7_500, 7_500)]);
        let (asked, y) = frame(&there);
        assert_eq!(asked, []);
        let line = 7_500.0 * f64::from(line_h());
        assert!(y < line && line < y + 300.0, "{y}");
    }

    /// Scrolling through long lines keeps those in view laid out, and not hundreds of others.
    #[test]
    fn long_lines_are_not_all_kept_laid_out() {
        let kept = |len: usize, view: usize| {
            let lines = Lines {
                total: 1_000,
                start: 0,
                lines: vec![crate::textfile::plain_line(&"x".repeat(len)); 1_000],
                widest: len,
                capped: false,
                grey: false,
                hex: false,
            };
            let mut paras = Paras::default();
            (0..400)
                .map(|first| {
                    let last = first + view - 1;
                    for i in first..=last {
                        paras.line(i, &lines, Marking::of(&Find::default()), tk::LIGHT);
                    }
                    paras.tidy(first, last, &lines);
                    assert!((first..=last).all(|i| paras.laid.contains_key(&i)));
                    assert_eq!(paras.chars, paras.laid.len() * len);
                    paras.laid.len()
                })
                .max()
                .unwrap()
        };
        // Short lines: by their number, as before.
        assert_eq!(kept(10, 40), 439);
        assert_eq!(kept(2_000, 40), KEEP_CHARS / 2_000);
        // A view that takes more than that keeps itself, and nothing else.
        assert_eq!(kept(2_000, 100), 100);
    }
}
