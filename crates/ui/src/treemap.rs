//! The disk space window's treemap (`appcore::treemap`) as a widget: its picture, the names
//! over it, and frames around the box under the pointer and the selected one.
//!
//! The pointer moves over thousands of boxes, and a message for each would build the window
//! again each time. The frame under the pointer is the widget's own state, drawn at once; the
//! window hears of a box only once the pointer rests on it.

use iced::advanced::image::{self, Renderer as _};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::text::{self, Renderer as _};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{mouse, Clipboard, Shell};
use iced::alignment::Vertical;
use iced::time::{Duration, Instant};
use iced::{touch, window, Color, Element, Event, Font, Length, Pixels, Point, Rectangle, Size};

use appcore::disk::Boxes;
use appcore::treemap::{Area, Frame, TITLE};

use crate::styles;
use crate::tokens::{self as tk, Tokens};
use crate::view::{cut_text, sans_width, Cut};
use crate::{data, SANS_SEMIBOLD};

/// How long the pointer rests on a box before the window says what it is.
const REST: Duration = Duration::from_millis(80);
/// The names' text size, and the margin before them. The window is not offered on a touch
/// screen, so the desktop's captions.
const TEXT: f32 = tk::CAPTION;
const PAD: f32 = 5.0;
/// A frame is at least this wide and tall, around a box however small.
const FRAMED: f32 = 6.0;

/// What a person does with a box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Deed {
    /// The pointer rests on it, or on none.
    Over(Option<u32>),
    Click(u32),
    DoubleClick(u32),
    RightClick(u32),
    /// The widget is this large, and the picture is to be.
    Sized(Area),
}

/// A name as it is drawn: its lines, cut to their box.
#[derive(Debug, Clone)]
pub struct Name {
    at: Rectangle,
    /// The kind it is drawn on; none for a folder's, which has a strip of its own.
    kind: Option<u8>,
    lines: Vec<String>,
}

/// The names of `map`'s boxes that have room for one, each with its size where that fits.
/// Measuring them takes a moment: once for each map, not for each view.
pub fn names(map: &Boxes) -> Vec<Name> {
    let width = |s: &str| sans_width(s, TEXT);
    let cut = |s: &str, room: f32| cut_text(s, room, Cut::Middle, width);
    let name = |l: &appcore::treemap::Label| {
        let tile = &map.tiles[l.tile as usize];
        let at = logical(tile.edges, map.area.scale);
        let room = at.width - 2.0 * PAD;
        let size = data::size(tile.size);
        let title = tile.frame == Frame::Title;
        let lines = if title {
            let both = format!("{}  {size}", l.name);
            let lines = if width(&both) <= room {
                both
            } else {
                cut(&l.name, room)
            };
            vec![lines]
        } else {
            let mut lines = vec![cut(&l.name, room)];
            if width(&size) <= room && at.height >= 2.0 * tk::line(TEXT) + PAD {
                lines.push(size);
            }
            lines
        };
        Name {
            at,
            kind: (!title).then_some(tile.kind),
            lines,
        }
    };
    map.labels.iter().map(name).collect()
}

fn logical(edges: [u16; 4], scale: f32) -> Rectangle {
    let [l, t, r, b] = edges.map(|e| f32::from(e) / scale);
    Rectangle::new(Point::new(l, t), Size::new(r - l, b - t))
}

/// The treemap, over all the room it is given.
pub struct Treemap<'a, Message> {
    pub t: Tokens,
    /// The display's scale; the map is not laid out until it is known.
    pub scale: Option<f32>,
    pub map: Option<&'a Boxes>,
    pub names: &'a [Name],
    /// The map's picture, and the one before it: drawn beneath, since the graphics card takes
    /// a new one a few frames after it is given.
    pub picture: Option<&'a image::Handle>,
    pub before: Option<&'a image::Handle>,
    pub selected: Option<u32>,
    /// The size last said (`Deed::Sized`).
    pub known: Option<Area>,
    pub on: fn(Deed) -> Message,
}

#[derive(Default)]
struct State {
    over: Option<u32>,
    since: Option<Instant>,
    said: Option<u32>,
    last: Option<(mouse::Click, u32)>,
}

impl<Message> Treemap<'_, Message> {
    /// Where the picture is drawn: from the display's first whole pixel.
    fn drawn(&self, bounds: Rectangle) -> Rectangle {
        let Some(s) = self.scale else {
            return bounds;
        };
        let snap = |v: f32| (v * s).round() / s;
        let (x, y) = (snap(bounds.x), snap(bounds.y));
        // Its own size where it is right, or stretched while the next is made.
        match self.map.map(|m| m.area) {
            Some(a) if Some(a) == self.area(bounds) => Rectangle::new(
                Point::new(x, y),
                Size::new(f32::from(a.width) / s, f32::from(a.height) / s),
            ),
            _ => Rectangle::new(
                Point::new(x, y),
                Size::new(
                    snap(bounds.x + bounds.width) - x,
                    snap(bounds.y + bounds.height) - y,
                ),
            ),
        }
    }

    fn area(&self, bounds: Rectangle) -> Option<Area> {
        let scale = self.scale?;
        let whole = |v: f32| (v * scale).round().clamp(0.0, f32::from(u16::MAX)) as u16;
        Some(Area {
            width: whole(bounds.width),
            height: whole(bounds.height),
            scale,
        })
    }

    /// How much larger the map is drawn than it was laid out.
    fn stretch(&self, drawn: Rectangle) -> Option<(f32, f32)> {
        let a = self.map?.area;
        (a.width > 0 && a.height > 0).then(|| {
            (
                drawn.width / f32::from(a.width),
                drawn.height / f32::from(a.height),
            )
        })
    }

    fn at(&self, bounds: Rectangle, cursor: mouse::Cursor) -> Option<u32> {
        let p = cursor.position_over(bounds)?;
        let drawn = self.drawn(bounds);
        let (w, h) = self.stretch(drawn)?;
        let (x, y) = ((p.x - drawn.x) / w, (p.y - drawn.y) / h);
        // The first is the folder shown, which is no box in it.
        self.map?.at(x as u16, y as u16).filter(|&i| i > 0)
    }

    fn frame(&self, r: &mut iced::Renderer, drawn: Rectangle, tile: u32, width: f32, ink: Color) {
        let (Some(map), Some((w, h))) = (self.map, self.stretch(drawn)) else {
            return;
        };
        let Some(tile) = map.tiles.get(tile as usize) else {
            return;
        };
        let [l, t, right, b] = tile.edges.map(f32::from);
        let mut at = Rectangle::new(
            Point::new(drawn.x + l * w, drawn.y + t * h),
            Size::new((right - l) * w, (b - t) * h),
        );
        let (dx, dy) = ((FRAMED - at.width).max(0.0), (FRAMED - at.height).max(0.0));
        at.x -= dx / 2.0;
        at.y -= dy / 2.0;
        at.width += dx;
        at.height += dy;
        r.fill_quad(
            Quad {
                bounds: at,
                border: styles::border(ink, width, 0.0),
                ..Quad::default()
            },
            Color::TRANSPARENT,
        );
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Treemap<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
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
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        match event {
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some(area) = self.area(bounds).filter(|a| Some(*a) != self.known) {
                    shell.publish((self.on)(Deed::Sized(area)));
                }
                // The boxes may have changed under a pointer that did not move.
                let over = self.at(bounds, cursor);
                if over != state.over {
                    state.over = over;
                    state.since = Some(*now);
                }
                if state.over != state.said {
                    let due = state.since.map_or(*now, |s| s + REST);
                    if *now >= due {
                        state.said = state.over;
                        shell.publish((self.on)(Deed::Over(state.over)));
                    } else {
                        shell.request_redraw_at(due);
                    }
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. } | mouse::Event::CursorLeft) => {
                let over = self.at(bounds, cursor);
                if over != state.over {
                    state.over = over;
                    state.since = Some(Instant::now());
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(button)) => {
                let (Some(tile), Some(p)) = (self.at(bounds, cursor), cursor.position()) else {
                    return;
                };
                let deed = match button {
                    mouse::Button::Left => {
                        let last = state.last.filter(|(_, t)| *t == tile).map(|(c, _)| c);
                        let click = mouse::Click::new(p, *button, last);
                        state.last = Some((click, tile));
                        match click.kind() {
                            mouse::click::Kind::Double => Deed::DoubleClick(tile),
                            _ => Deed::Click(tile),
                        }
                    }
                    mouse::Button::Right => Deed::RightClick(tile),
                    _ => return,
                };
                shell.publish((self.on)(deed));
                shell.capture_event();
            }
            Event::Touch(touch::Event::FingerPressed { .. }) => {
                if let Some(tile) = self.at(bounds, cursor) {
                    shell.publish((self.on)(Deed::Click(tile)));
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        match self.at(layout.bounds(), cursor) {
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::None,
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let t = self.t;
        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        renderer.fill_quad(
            Quad {
                bounds,
                ..Quad::default()
            },
            t.surface_sunken,
        );
        let drawn = self.drawn(bounds);
        for handle in self.before.iter().chain(&self.picture) {
            let picture = image::Image::new((*handle).clone())
                .filter_method(image::FilterMethod::Nearest)
                .snap(true);
            renderer.draw_image(picture, drawn, clip);
        }
        let (Some(map), Some((w, h))) = (self.map, self.stretch(drawn)) else {
            return;
        };
        // The names were placed at the map's own scale.
        let (w, h) = (w * map.area.scale, h * map.area.scale);
        let line = tk::line(TEXT);
        // Over the picture: a layer draws its pictures after its shapes.
        renderer.with_layer(clip, |renderer| {
            for n in self.names {
                let room = (n.at.width * w - PAD).max(0.0);
                let title = n.kind.is_none();
                let ink = n.kind.map_or(t.ink, |k| ink_on(t.kinds[usize::from(k)]));
                let top = if title {
                    (TITLE - line) / 2.0 + 1.0
                } else {
                    PAD - 1.0
                };
                for (i, words) in n.lines.iter().enumerate() {
                    let at = Point::new(
                        drawn.x + n.at.x * w + PAD,
                        drawn.y + n.at.y * h + top + i as f32 * line,
                    );
                    renderer.fill_text(
                        words_of(words.clone(), Size::new(room, line), title),
                        at,
                        ink,
                        Rectangle::new(at, Size::new(room, line)),
                    );
                }
            }
        });
        renderer.with_layer(clip, |renderer| {
            if let Some(over) = state.over.filter(|&o| Some(o) != self.selected) {
                self.frame(renderer, drawn, over, 1.5, t.ink);
            }
            if let Some(selected) = self.selected {
                self.frame(renderer, drawn, selected, 4.0, t.surface);
                self.frame(renderer, drawn, selected, 2.5, t.spell);
            }
        });
    }
}

/// The ink of whichever theme reads better on `fill`: the kinds differ in how light they are.
fn ink_on(fill: Color) -> Color {
    let light = |c: Color| {
        let [r, g, b, _] = c.into_linear();
        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
    };
    let contrast = |ink: Color| {
        let (a, b) = (light(ink), light(fill));
        a.max(b) / a.min(b)
    };
    let (dark, bright) = (tk::LIGHT.ink, tk::DARK.ink);
    if contrast(dark) > contrast(bright) {
        dark
    } else {
        bright
    }
}

fn words_of(content: String, bounds: Size, title: bool) -> text::Text<String, Font> {
    text::Text {
        content,
        bounds,
        size: Pixels(TEXT),
        line_height: text::LineHeight::Absolute(Pixels(tk::line(TEXT))),
        font: if title { SANS_SEMIBOLD } else { crate::sans() },
        align_x: text::Alignment::Left,
        align_y: Vertical::Top,
        shaping: text::Shaping::Advanced,
        wrapping: text::Wrapping::None,
    }
}

impl<'a, Message: 'a> From<Treemap<'a, Message>> for Element<'a, Message> {
    fn from(map: Treemap<'a, Message>) -> Self {
        Element::new(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_reads_on_every_kind_in_both_themes() {
        for t in [tk::LIGHT, tk::DARK] {
            for fill in t.kinds {
                let light = |c: Color| {
                    let [r, g, b, _] = c.into_linear();
                    0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
                };
                let (a, b) = (light(ink_on(fill)), light(fill));
                assert!(a.max(b) / a.min(b) >= 4.5, "{fill:?}");
            }
        }
    }
}
