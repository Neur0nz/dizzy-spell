//! The query field: a text input that moves its caret and selects by what is on screen, for
//! queries that mix Hebrew and English.
//!
//! Forked from iced_widget 0.14.2's `text_input` (MIT, Copyright 2019 Héctor Ramón and the
//! iced contributors), made concrete to `iced::Renderer` and `Theme`, without its icon and
//! secure modes. What changed (see `caret` for the model):
//! - A query whose first strong letter is Hebrew runs right to left (cosmic-text takes the
//!   base direction from the first strong character), still drawn from the left edge.
//! - Left and Right move one place on screen, Ctrl+Left and Ctrl+Right one word on screen,
//!   Home and End to the logical start and end. With Shift, and with a drag of the mouse, the
//!   selection is what is drawn between the anchor and the caret, even when that is two
//!   pieces of the query; copying takes it in logical order, typing replaces it.
//! - In a query with letters of both directions the caret has a tick at its top, pointing the
//!   way the text at the caret runs: left in a right-to-left run, right in a left-to-right one.
//! - Marked stretches of the query (its filter words, `content:"my text"`) sit on a soft fill,
//!   their names in a quieter ink, so a filter reads as one piece apart from the words around
//!   it.
//! - Ctrl+C with nothing selected is left to the window, whose Ctrl+C copies the selected
//!   row's path (iced's input took it whenever it had focus). Ctrl+C, X, V and A are read from
//!   the person's Latin layout (`crate::latin`), so they work on a Hebrew layout too.

mod caret;
mod value;

#[cfg(test)]
mod tests;
// The vendored winit's Android soft-keyboard text (vendor/README.md), whose edits this field
// takes: compiled here so its tests run on the desktop, where winit's Android code does not.
#[cfg(test)]
#[allow(dead_code)] // the static and `opened` are for winit's event loop
#[path = "../../../../vendor/winit/src/platform_impl/android/ime.rs"]
mod soft_keyboard;

use caret::{Caret, Cursor, Editor, GBox, Shape};
use value::Value;

use iced::advanced::clipboard::{self, Clipboard};
use iced::advanced::input_method::{self, InputMethod};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse::{self, click};
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::text::{self, paragraph, Paragraph as _, Renderer as _, Text};
use iced::advanced::widget::{self, operation, tree, Operation, Tree, Widget};
use iced::advanced::Shell;
use iced::keyboard::{self, key};
use iced::widget::text_input::{Status, Style};
use iced::{
    alignment, touch, window, Alignment, Element, Event, Length, Padding, Pixels, Point, Rectangle,
    Size, Theme, Vector,
};

type Renderer = iced::Renderer;
type Paragraph = <Renderer as text::Renderer>::Paragraph;
type Font = <Renderer as text::Renderer>::Font;

/// How the field looks in each status.
type StyleFn<'a> = Box<dyn Fn(&Theme, Status) -> Style + 'a>;

/// The caret's tick in mixed-direction text: how far it reaches and how thick it is.
const TICK: f32 = 4.0;
const TICK_HEIGHT: f32 = 2.0;
/// How far the placeholder sits past the caret at the start of an empty field.
const PLACEHOLDER_INSET: f32 = 3.0;
/// How far a mark's fill reaches past its text on either side.
const MARK_PAD: f32 = 2.0;
/// The least room between the fills of two marks.
const MARK_GAP: f32 = 3.0;
/// How round a mark's fill is.
const MARK_RADIUS: f32 = 4.0;

/// A stretch of the value drawn as one piece: a filter word, say. Byte offsets into the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    /// The whole stretch, drawn on the fill.
    pub word: std::ops::Range<usize>,
    /// Where its names end (`content:`), drawn in the quieter ink before the rest.
    pub names_end: usize,
}

/// How marks look: the fill behind them and the ink of their names.
#[derive(Debug, Clone, Copy)]
pub struct MarkStyle {
    pub fill: iced::Color,
    pub names: iced::Color,
}

/// The query field.
pub struct Field<'a, Message> {
    id: Option<widget::Id>,
    placeholder: String,
    value: Value,
    font: Option<Font>,
    width: Length,
    padding: Padding,
    size: Option<Pixels>,
    line_height: text::LineHeight,
    on_input: Option<Box<dyn Fn(String) -> Message + 'a>>,
    /// Grey text drawn after the value while the caret is at its end, and the message → sends
    /// there to take it.
    ghost: Option<(String, Message)>,
    /// What Backspace sends at the very start of the value, where it has nothing to delete.
    before: Option<Message>,
    after: Option<fn(bool) -> Message>,
    /// Stretches drawn as one piece each, in graphemes: the whole and its names.
    marks: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>,
    mark_style: Option<MarkStyle>,
    style: StyleFn<'a>,
    last_status: Option<Status>,
}

impl<'a, Message: Clone> Field<'a, Message> {
    pub fn new(placeholder: &str, value: &str) -> Self {
        Field {
            id: None,
            placeholder: placeholder.to_string(),
            value: Value::new(value),
            font: None,
            width: Length::Fill,
            padding: Padding::new(5.0),
            size: None,
            line_height: text::LineHeight::default(),
            on_input: None,
            ghost: None,
            before: None,
            after: None,
            marks: Vec::new(),
            mark_style: None,
            style: Box::new(iced::widget::text_input::default),
            last_status: None,
        }
    }

    pub fn id(mut self, id: impl Into<widget::Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    pub fn on_input(mut self, f: impl Fn(String) -> Message + 'a) -> Self {
        self.on_input = Some(Box::new(f));
        self
    }

    /// Grey text after the value, offered while the caret is at the end: → there sends the
    /// message. Not drawn for text that reads right to left, where its end is not the right.
    pub fn ghost(mut self, ghost: Option<(String, Message)>) -> Self {
        self.ghost = ghost.filter(|(g, _)| !g.is_empty());
        self
    }

    /// What Backspace sends with the caret at the very start and nothing selected.
    pub fn before(mut self, msg: Option<Message>) -> Self {
        self.before = msg;
        self
    }

    /// The message sent when Delete is pressed with nothing after the caret to delete, made of
    /// whether Shift is held. Not one of a key held down: that was deleting the text.
    pub fn after(mut self, msg: Option<fn(bool) -> Message>) -> Self {
        self.after = msg;
        self
    }

    /// Stretches of the value to draw as one piece each (see `Mark`), in `style`. Each is
    /// given in bytes of the value passed to `new`.
    pub fn marks(mut self, marks: &[Mark], style: MarkStyle) -> Self {
        let g = |b: usize| self.value.index_of_byte(b);
        self.marks = marks
            .iter()
            .map(|m| {
                let (start, names, end) = (g(m.word.start), g(m.names_end), g(m.word.end));
                (start..end, start..names.min(end))
            })
            .filter(|(w, _)| !w.is_empty())
            .collect();
        self.mark_style = Some(style);
        self
    }

    /// The grey text, while it can be shown: there is a value, and none of it reads right to
    /// left.
    fn shown_ghost(&self) -> Option<&(String, Message)> {
        let v = self.value.to_string();
        self.ghost.as_ref().filter(|_| {
            !v.is_empty()
                && !v
                    .chars()
                    .any(|c| c.is_alphabetic() && crate::data::is_rtl(c))
        })
    }

    pub fn font(mut self, font: Font) -> Self {
        self.font = Some(font);
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self
    }

    pub fn size(mut self, size: impl Into<Pixels>) -> Self {
        self.size = Some(size.into());
        self
    }

    pub fn style(mut self, style: impl Fn(&Theme, Status) -> Style + 'a) -> Self {
        self.style = Box::new(style);
        self
    }

    fn text<'b>(&self, renderer: &Renderer, content: &'b str, height: f32) -> Text<&'b str, Font> {
        Text {
            font: self.font.unwrap_or_else(|| renderer.default_font()),
            line_height: self.line_height,
            content,
            bounds: Size::new(f32::INFINITY, height),
            size: self.size.unwrap_or_else(|| renderer.default_size()),
            align_x: text::Alignment::Default,
            align_y: alignment::Vertical::Center,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::default(),
        }
    }

    /// Lays the value out again after an edit, so the next event sees the new shape.
    fn relayout(&self, state: &mut State, renderer: &Renderer, layout: Layout<'_>) {
        let bounds = layout
            .children()
            .next()
            .map(|l| l.bounds())
            .unwrap_or_default();
        let content = self.value.to_string();
        let _ = state
            .value
            .update(self.text(renderer, &content, bounds.height));
    }

    fn input_method<'b>(&self, state: &'b State, layout: Layout<'_>) -> InputMethod<&'b str> {
        let Some(Focus {
            is_window_focused: true,
            ..
        }) = &state.is_focused
        else {
            return InputMethod::Disabled;
        };
        let bounds = layout.children().next().unwrap().bounds();
        let shape = state.shape(self.value.len());
        let (x, offset) = caret_and_offset(&shape, state.cursor.focus, bounds);
        InputMethod::Enabled {
            cursor: Rectangle::new(
                Point::new((bounds.x + x).floor() - offset, bounds.y),
                Size::new(1.0, bounds.height),
            ),
            purpose: input_method::Purpose::Normal,
            preedit: state.preedit.as_ref().map(input_method::Preedit::as_ref),
        }
    }

    /// Where on the line (from its left end, before scrolling) a mouse x falls.
    fn line_x(&self, state: &State, layout: Layout<'_>, x: f32) -> f32 {
        let bounds = layout.children().next().unwrap().bounds();
        let shape = state.shape(self.value.len());
        let offset = if state.is_focused() {
            caret_and_offset(&shape, state.cursor.focus, bounds).1
        } else {
            0.0
        };
        x - bounds.x + offset
    }

    /// Publishes the value after an edit and lays it out again.
    fn edited(
        &self,
        state: &mut State,
        renderer: &Renderer,
        layout: Layout<'_>,
        shell: &mut Shell<'_, Message>,
    ) {
        if let Some(on_input) = &self.on_input {
            shell.publish(on_input(self.value.to_string()));
        }
        shell.capture_event();
        self.relayout(state, renderer, layout);
    }
}

/// The caret's x on the line and how far the line scrolls left to keep it in view.
fn caret_and_offset(shape: &Shape, focus: Caret, bounds: Rectangle) -> (f32, f32) {
    let x = shape.x(focus);
    (x, ((x + 5.0) - bounds.width).max(0.0))
}

/// Whether `s` holds letters of both directions.
fn mixed(s: &str) -> bool {
    let rtl = s
        .chars()
        .any(|c| c.is_alphabetic() && crate::data::is_rtl(c));
    rtl && s
        .chars()
        .any(|c| c.is_alphabetic() && !crate::data::is_rtl(c))
}

#[derive(Debug, Clone)]
struct Focus {
    is_window_focused: bool,
}

#[derive(Debug, Clone, Copy)]
enum Drag {
    Select,
    SelectWords { anchor: usize },
}

/// The field's state in the widget tree.
#[derive(Debug, Default)]
pub struct State {
    value: paragraph::Plain<Paragraph>,
    placeholder: paragraph::Plain<Paragraph>,
    ghost: paragraph::Plain<Paragraph>,
    is_focused: Option<Focus>,
    is_dragging: Option<Drag>,
    is_pasting: Option<String>,
    preedit: Option<input_method::Preedit>,
    last_click: Option<mouse::Click>,
    cursor: Cursor,
    modifiers: keyboard::Modifiers,
}

impl State {
    pub fn is_focused(&self) -> bool {
        self.is_focused.is_some()
    }

    /// The line as laid out, for a value of `n` graphemes.
    fn shape(&self, n: usize) -> Shape {
        shape_of(self.value.raw(), n)
    }

    /// The shape of whatever was laid out last, for operations, which see no value.
    fn laid_shape(&self) -> Shape {
        let boxes = boxes_of(self.value.raw());
        let n = boxes.len();
        Shape::new(boxes, n)
    }
}

fn boxes_of(p: &Paragraph) -> Vec<GBox> {
    p.grapheme_boxes()
        .into_iter()
        .map(|(left, right, rtl)| GBox { left, right, rtl })
        .collect()
}

fn shape_of(p: &Paragraph, n: usize) -> Shape {
    Shape::new(boxes_of(p), n)
}

impl operation::Focusable for State {
    fn is_focused(&self) -> bool {
        State::is_focused(self)
    }

    fn focus(&mut self) {
        self.is_focused = Some(Focus {
            is_window_focused: true,
        });
        operation::TextInput::move_cursor_to_end(self);
    }

    fn unfocus(&mut self) {
        self.is_focused = None;
    }
}

impl operation::TextInput for State {
    fn text(&self) -> &str {
        if self.value.content().is_empty() {
            self.placeholder.content()
        } else {
            self.value.content()
        }
    }

    fn move_cursor_to_front(&mut self) {
        self.cursor = Cursor::at(Caret::at(0));
    }

    fn move_cursor_to_end(&mut self) {
        // Made valid against the value when used.
        self.cursor = Cursor::at(Caret {
            index: usize::MAX,
            lean: caret::Lean::Before,
        });
    }

    fn move_cursor_to(&mut self, position: usize) {
        self.cursor = Cursor::at(Caret::at(position));
    }

    fn select_all(&mut self) {
        let shape = self.laid_shape();
        self.cursor.select_all(&shape);
    }

    fn select_range(&mut self, start: usize, end: usize) {
        let shape = self.laid_shape();
        self.cursor.select_logical(&shape, start, end);
    }
}

impl<Message: Clone> Widget<Message, Theme, Renderer> for Field<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn diff(&self, tree: &mut Tree) {
        if self.on_input.is_none() {
            tree.state.downcast_mut::<State>().is_pasting = None;
        }
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: self.width,
            height: Length::Shrink,
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let state = tree.state.downcast_mut::<State>();
        let text_size = self.size.unwrap_or_else(|| renderer.default_size());
        let padding = self.padding.fit(Size::ZERO, limits.max());
        let height = self.line_height.to_absolute(text_size);
        let limits = limits.width(self.width).shrink(padding);
        let text_bounds = limits.resolve(self.width, height, Size::ZERO);

        let _ =
            state
                .placeholder
                .update(self.text(renderer, &self.placeholder, text_bounds.height));
        let content = self.value.to_string();
        let _ = state
            .value
            .update(self.text(renderer, &content, text_bounds.height));
        let ghost = self.shown_ghost().map_or("", |(g, _)| g.as_str());
        let _ = state
            .ghost
            .update(self.text(renderer, ghost, text_bounds.height));

        let text = layout::Node::new(text_bounds).move_to(Point::new(padding.left, padding.top));
        layout::Node::with_children(text_bounds.expand(padding), vec![text])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        let state = tree.state.downcast_mut::<State>();
        operation.text_input(self.id.as_ref(), layout.bounds(), state);
        operation.focusable(self.id.as_ref(), layout.bounds(), state);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. }) => {
                let before = state.cursor;
                let click_position = cursor.position_over(layout.bounds());
                state.is_focused = click_position.map(|_| Focus {
                    is_window_focused: true,
                });
                if let Some(position) = click_position {
                    let x = self.line_x(state, layout, position.x);
                    let shape = state.shape(self.value.len());
                    let hit = shape.hit(x);
                    let click = mouse::Click::new(position, mouse::Button::Left, state.last_click);
                    match click.kind() {
                        click::Kind::Single => {
                            let shift = state.modifiers.shift();
                            state.cursor.go(hit, shift);
                            state.is_dragging = Some(Drag::Select);
                        }
                        click::Kind::Double => {
                            let at = hit.index;
                            state.cursor.select_logical(
                                &shape,
                                self.value.previous_start_of_word(at),
                                self.value.next_end_of_word(at),
                            );
                            state.is_dragging = Some(Drag::SelectWords { anchor: at });
                        }
                        click::Kind::Triple => {
                            state.cursor.select_all(&shape);
                            state.is_dragging = None;
                        }
                    }
                    state.last_click = Some(click);
                    if matches!(event, Event::Touch(_)) {
                        crate::system::show_keyboard();
                    }
                    if before != state.cursor {
                        shell.request_redraw();
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. })
            | Event::Touch(touch::Event::FingerLost { .. }) => {
                state.is_dragging = None;
            }
            Event::Mouse(mouse::Event::CursorMoved { position })
            | Event::Touch(touch::Event::FingerMoved { position, .. }) => {
                if let Some(drag) = state.is_dragging {
                    let x = self.line_x(state, layout, position.x);
                    let shape = state.shape(self.value.len());
                    let hit = shape.hit(x);
                    let before = state.cursor;
                    match drag {
                        Drag::Select => state.cursor.go(hit, true),
                        Drag::SelectWords { anchor } => {
                            let (a, b) = if hit.index < anchor {
                                (
                                    self.value.previous_start_of_word(hit.index),
                                    self.value.next_end_of_word(anchor),
                                )
                            } else {
                                (
                                    self.value.previous_start_of_word(anchor),
                                    self.value.next_end_of_word(hit.index),
                                )
                            };
                            state.cursor.select_logical(&shape, a, b);
                        }
                    }
                    if before != state.cursor {
                        shell.request_redraw();
                    }
                    shell.capture_event();
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                text,
                modified_key,
                physical_key,
                modifiers,
                repeat,
                ..
            }) => {
                if state.is_focused.is_none() {
                    return;
                }
                let modifiers = *modifiers;
                let shape = state.shape(self.value.len());
                let command = modifiers.command();

                match crate::latin(key, *physical_key) {
                    Some('c') if command => {
                        // Nothing selected: the window copies the selected row's path.
                        if let Some(set) = state.cursor.selection(&shape) {
                            clipboard.write(clipboard::Kind::Standard, self.value.pick(&set));
                            shell.capture_event();
                        }
                        return;
                    }
                    Some('x') if command => {
                        if self.on_input.is_none() {
                            return;
                        }
                        // Nothing selected, nothing to cut.
                        let Some(set) = state.cursor.selection(&shape) else {
                            return;
                        };
                        clipboard.write(clipboard::Kind::Standard, self.value.pick(&set));
                        Editor {
                            value: &mut self.value,
                            cursor: &mut state.cursor,
                            shape: &shape,
                        }
                        .delete();
                        self.edited(state, renderer, layout, shell);
                        return;
                    }
                    Some('v') if command && !modifiers.alt() => {
                        if self.on_input.is_none() {
                            return;
                        }
                        let content = match state.is_pasting.take() {
                            Some(content) => content,
                            None => clipboard
                                .read(clipboard::Kind::Standard)
                                .unwrap_or_default()
                                .chars()
                                .filter(|c| !c.is_control())
                                .collect(),
                        };
                        Editor {
                            value: &mut self.value,
                            cursor: &mut state.cursor,
                            shape: &shape,
                        }
                        .insert(&content);
                        state.is_pasting = Some(content);
                        self.edited(state, renderer, layout, shell);
                        return;
                    }
                    Some('a') if command => {
                        let before = state.cursor;
                        state.cursor.select_all(&shape);
                        if before != state.cursor {
                            shell.request_redraw();
                        }
                        shell.capture_event();
                        return;
                    }
                    _ => {}
                }

                // One press may type two characters: an accent key, then a letter it does not
                // go on ("´b").
                let typed = text.iter().flat_map(|t| t.chars());
                let typed: String = typed.filter(|c| !c.is_control()).collect();
                if !typed.is_empty() && crate::types(modifiers) {
                    if self.on_input.is_none() {
                        return;
                    }
                    state.is_pasting = None;
                    Editor {
                        value: &mut self.value,
                        cursor: &mut state.cursor,
                        shape: &shape,
                    }
                    .insert(&typed);
                    self.edited(state, renderer, layout, shell);
                    return;
                }

                let select = modifiers.shift();
                let before = state.cursor;
                match modified_key.as_ref() {
                    keyboard::Key::Named(key::Named::Backspace | key::Named::Delete) => {
                        if self.on_input.is_none() {
                            return;
                        }
                        let back = matches!(
                            modified_key.as_ref(),
                            keyboard::Key::Named(key::Named::Backspace)
                        );
                        let at = state.cursor.index(&shape);
                        if back && at == 0 && state.cursor.selection(&shape).is_none() {
                            if let Some(msg) = &self.before {
                                shell.publish(msg.clone());
                                shell.capture_event();
                                return;
                            }
                        }
                        let nothing_after = at == self.value.len()
                            && state.cursor.selection(&shape).is_none()
                            && !modifiers.command()
                            && !modifiers.alt();
                        if let Some(msg) = self.after.filter(|_| !back && nothing_after) {
                            if !repeat {
                                shell.publish(msg(modifiers.shift()));
                            }
                            shell.capture_event();
                            return;
                        }
                        let mut editor = Editor {
                            value: &mut self.value,
                            cursor: &mut state.cursor,
                            shape: &shape,
                        };
                        let n = editor.value.len();
                        if modifiers.macos_command() {
                            if back {
                                editor.remove_range(0, at);
                            } else {
                                editor.remove_range(at, n);
                            }
                        } else if modifiers.jump() {
                            if back {
                                let start = editor.value.previous_start_of_word(at);
                                editor.remove_range(start, at);
                            } else {
                                let end = editor.value.next_end_of_word(at);
                                editor.remove_range(at, end);
                            }
                        } else if back {
                            editor.backspace();
                        } else {
                            editor.delete();
                        }
                        self.edited(state, renderer, layout, shell);
                        return;
                    }
                    keyboard::Key::Named(key::Named::Home) => {
                        state.cursor.home_end(&shape, false, select);
                    }
                    keyboard::Key::Named(key::Named::End) => {
                        state.cursor.home_end(&shape, true, select);
                    }
                    keyboard::Key::Named(key::Named::ArrowRight)
                        if !select
                            && !modifiers.jump()
                            && !modifiers.macos_command()
                            && state.cursor.selection(&shape).is_none()
                            && state.cursor.index(&shape) == self.value.len()
                            && self.shown_ghost().is_some() =>
                    {
                        if let Some((_, msg)) = self.shown_ghost() {
                            shell.publish(msg.clone());
                        }
                        shell.capture_event();
                        return;
                    }
                    keyboard::Key::Named(
                        named @ (key::Named::ArrowLeft | key::Named::ArrowRight),
                    ) => {
                        let right = named == key::Named::ArrowRight;
                        if modifiers.macos_command() {
                            state.cursor.home_end(&shape, right, select);
                        } else if modifiers.jump() {
                            state.cursor.word(&shape, &self.value, right, select);
                        } else {
                            state.cursor.step(&shape, right, select);
                        }
                    }
                    keyboard::Key::Named(key::Named::Escape) => {
                        state.is_focused = None;
                        state.is_dragging = None;
                        state.is_pasting = None;
                        shell.capture_event();
                        return;
                    }
                    _ => return,
                }
                if before != state.cursor {
                    shell.request_redraw();
                }
                shell.capture_event();
            }
            Event::Keyboard(keyboard::Event::KeyReleased { key, .. }) => {
                if state.is_focused.is_some()
                    && matches!(key.as_ref(), keyboard::Key::Character("v"))
                {
                    shell.capture_event();
                }
                state.is_pasting = None;
            }
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
                state.modifiers = *modifiers;
            }
            Event::InputMethod(event) => match event {
                input_method::Event::Opened | input_method::Event::Closed => {
                    state.preedit = matches!(event, input_method::Event::Opened)
                        .then(input_method::Preedit::new);
                    shell.request_redraw();
                }
                input_method::Event::Preedit(content, selection) => {
                    if state.is_focused.is_some() {
                        state.preedit = Some(input_method::Preedit {
                            content: content.to_owned(),
                            selection: selection.clone(),
                            text_size: self.size,
                        });
                        shell.request_redraw();
                    }
                }
                input_method::Event::Commit(text) => {
                    if state.is_focused.is_none() || self.on_input.is_none() {
                        return;
                    }
                    let shape = state.shape(self.value.len());
                    Editor {
                        value: &mut self.value,
                        cursor: &mut state.cursor,
                        shape: &shape,
                    }
                    .insert(text);
                    state.is_pasting = None;
                    self.edited(state, renderer, layout, shell);
                }
            },
            Event::Window(window::Event::Unfocused) => {
                if let Some(focus) = &mut state.is_focused {
                    focus.is_window_focused = false;
                }
            }
            Event::Window(window::Event::Focused) => {
                if let Some(focus) = &mut state.is_focused {
                    focus.is_window_focused = true;
                    shell.request_redraw();
                }
            }
            // The caret does not blink: a blink would redraw the whole window twice a second
            // for as long as the field has the focus.
            Event::Window(window::Event::RedrawRequested(_)) => {
                if let Some(focus) = &state.is_focused {
                    if focus.is_window_focused {
                        shell.request_input_method(&self.input_method(state, layout));
                    }
                }
            }
            _ => {}
        }

        let state = tree.state.downcast_ref::<State>();
        let status = if self.on_input.is_none() {
            Status::Disabled
        } else if state.is_focused() {
            Status::Focused {
                is_hovered: cursor.is_over(layout.bounds()),
            }
        } else if cursor.is_over(layout.bounds()) {
            Status::Hovered
        } else {
            Status::Active
        };
        if let Event::Window(window::Event::RedrawRequested(_)) = event {
            self.last_status = Some(status);
        } else if self.last_status.is_some_and(|last| last != status) {
            shell.request_redraw();
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        let text_bounds = layout.children().next().unwrap().bounds();
        let style = (self.style)(theme, self.last_status.unwrap_or(Status::Disabled));

        renderer.fill_quad(
            renderer::Quad {
                bounds,
                border: style.border,
                ..renderer::Quad::default()
            },
            style.background,
        );

        let shape = state.shape(self.value.len());
        let focused = state.is_focused.as_ref().filter(|f| f.is_window_focused);
        let offset = if focused.is_some() {
            caret_and_offset(&shape, state.cursor.focus, text_bounds).1
        } else {
            0.0
        };
        let at = |x: f32| text_bounds.x + x - offset;

        // The marks' fills, under everything else; then the selection stretches, or the caret
        // and its tick, in screen space.
        let empty =
            self.value.is_empty() && state.preedit.as_ref().is_none_or(|p| p.content.is_empty());
        let mark_style = self.mark_style.filter(|_| !empty && !self.marks.is_empty());
        let mut fills = Vec::new();
        let mut names = Vec::new();
        if mark_style.is_some() {
            let mut pieces = Vec::new();
            for (m, (word, name)) in self.marks.iter().enumerate() {
                for (l, r) in stretches(&shape, &word.clone().collect::<Vec<_>>()) {
                    pieces.push((m, l, r));
                }
                names.extend(
                    stretches(&shape, &name.clone().collect::<Vec<_>>())
                        .into_iter()
                        .map(|(l, r)| (at(l), at(r))),
                );
            }
            // Cut to the text's own bounds: the layer below is wider, for the caret's tick.
            fills = padded(&pieces)
                .into_iter()
                .filter_map(|(l, r)| {
                    Rectangle::new(
                        Point::new(at(l), text_bounds.y),
                        Size::new(r - l, text_bounds.height),
                    )
                    .intersection(&text_bounds)
                })
                .collect();
        }
        let mut quads = Vec::new();
        if focused.is_some() {
            if let Some(set) = state.cursor.selection(&shape) {
                for (l, r) in stretches(&shape, &set) {
                    quads.push((
                        Rectangle::new(
                            Point::new(at(l), text_bounds.y),
                            Size::new(r - l, text_bounds.height),
                        ),
                        style.selection,
                    ));
                }
            } else if self.on_input.is_some() {
                let x = at(shape.x(state.cursor.focus)).floor();
                quads.push((
                    Rectangle::new(
                        Point::new(x, text_bounds.y),
                        Size::new(1.0, text_bounds.height),
                    ),
                    style.value,
                ));
                if mixed(&self.value.to_string()) {
                    let left = if shape.rtl(state.cursor.focus) {
                        x + 1.0 - TICK
                    } else {
                        x
                    };
                    quads.push((
                        Rectangle::new(
                            Point::new(left, text_bounds.y),
                            Size::new(TICK, TICK_HEIGHT),
                        ),
                        style.value,
                    ));
                }
            }
        }

        let paragraph = if empty {
            state.placeholder.raw()
        } else {
            state.value.raw()
        };
        let color = if self.value.is_empty() {
            style.placeholder
        } else {
            style.value
        };
        // Room for the tick past either end of the line.
        let room = Rectangle {
            x: text_bounds.x - TICK,
            width: text_bounds.width + 2.0 * TICK,
            ..text_bounds
        };
        let clip = text_bounds.intersection(viewport).unwrap_or(text_bounds);
        renderer.with_layer(room, |renderer| {
            if let Some(ms) = mark_style {
                for rect in &fills {
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds: *rect,
                            border: iced::Border::default().rounded(MARK_RADIUS),
                            ..renderer::Quad::default()
                        },
                        ms.fill,
                    );
                }
            }
            for (rect, color) in &quads {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: *rect,
                        ..renderer::Quad::default()
                    },
                    *color,
                );
            }
            // The placeholder starts just past the caret, so the caret never cuts its first
            // letter.
            let past_caret = if empty { PLACEHOLDER_INSET } else { 0.0 };
            let place =
                text_bounds.anchor(paragraph.min_bounds(), Alignment::Start, Alignment::Center)
                    + Vector::new(past_caret - offset, 0.0);
            // The line in strips across it: the marks' names in their ink, the rest in the
            // value's. Each glyph is drawn once, in the strip its box is in.
            let names_ink = mark_style.map_or(color, |m| m.names);
            for (l, r, ink) in strips(&names, clip.x, clip.x + clip.width, color, names_ink) {
                let strip = Rectangle {
                    x: l,
                    width: r - l,
                    ..clip
                };
                renderer.fill_paragraph(paragraph, place, ink, strip);
            }
            // The grey text, right after the value, while the caret is at its end.
            let at_end = state.cursor.selection(&shape).is_none()
                && state.cursor.index(&shape) == self.value.len();
            if !empty && at_end && self.shown_ghost().is_some() {
                let ghost = state.ghost.raw();
                let after = state.value.raw().min_bounds().width;
                renderer.fill_paragraph(
                    ghost,
                    text_bounds.anchor(ghost.min_bounds(), Alignment::Start, Alignment::Center)
                        + Vector::new(after - offset, 0.0),
                    style.placeholder,
                    clip,
                );
            }
        });
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            if self.on_input.is_none() {
                mouse::Interaction::Idle
            } else {
                mouse::Interaction::Text
            }
        } else {
            mouse::Interaction::default()
        }
    }
}

/// The marks' pieces on screen, `(mark, left x, right x)`, each widened by `MARK_PAD` on
/// either side, but never so far that it comes within `MARK_GAP` of another mark's piece:
/// two filters a space apart (or less, in text of both directions) stay two.
fn padded(pieces: &[(usize, f32, f32)]) -> Vec<(f32, f32)> {
    pieces
        .iter()
        .map(|&(m, l, r)| {
            let others = pieces.iter().filter(|p| p.0 != m);
            let before = others
                .clone()
                .map(|p| p.2)
                .filter(|&x| x <= l + 0.5)
                .fold(f32::NEG_INFINITY, f32::max);
            let after = others
                .map(|p| p.1)
                .filter(|&x| x >= r - 0.5)
                .fold(f32::INFINITY, f32::min);
            let pad_left = ((l - before - MARK_GAP) / 2.0).min(MARK_PAD);
            let pad_right = ((after - r - MARK_GAP) / 2.0).min(MARK_PAD);
            (l - pad_left, (r + pad_right).max(l - pad_left))
        })
        .collect()
}

/// The line from `left` to `right` cut into strips, each with its ink: `names` (stretches on
/// screen, in any order, perhaps overlapping) in `names_ink`, the rest in `ink`. Strips of no
/// width are left out.
fn strips<C: Copy>(
    names: &[(f32, f32)],
    left: f32,
    right: f32,
    ink: C,
    names_ink: C,
) -> Vec<(f32, f32, C)> {
    let mut sorted: Vec<(f32, f32)> = names
        .iter()
        .map(|&(l, r)| (l.max(left), r.min(right)))
        .filter(|(l, r)| l < r)
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = Vec::new();
    let mut x = left;
    for (l, r) in sorted {
        if l > x {
            out.push((x, l, ink));
        }
        let l = l.max(x);
        if r > l {
            out.push((l, r, names_ink));
            x = r;
        }
    }
    if right > x {
        out.push((x, right, ink));
    }
    out
}

/// The graphemes in `set` (selected, or a mark's) as stretches on screen, `(left x, right x)`
/// on the line: one per run of them that are drawn side by side.
fn stretches(shape: &Shape, set: &[usize]) -> Vec<(f32, f32)> {
    let mut chosen = vec![false; shape.len()];
    for &g in set {
        if let Some(c) = chosen.get_mut(g) {
            *c = true;
        }
    }
    let mut out: Vec<(f32, f32)> = Vec::new();
    let mut open = false;
    for &g in shape.order() {
        if !chosen[g] {
            open = false;
            continue;
        }
        let b = shape.boxes()[g];
        match out.last_mut() {
            Some(last) if open => last.1 = last.1.max(b.right),
            _ => out.push((b.left, b.right)),
        }
        open = true;
    }
    out
}

impl<'a, Message: Clone + 'a> From<Field<'a, Message>> for Element<'a, Message> {
    fn from(field: Field<'a, Message>) -> Self {
        Element::new(field)
    }
}
