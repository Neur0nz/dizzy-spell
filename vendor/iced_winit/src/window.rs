mod state;

use state::State;

pub use crate::core::window::{Event, Id, RedrawRequest, Settings};

use crate::conversion;
use crate::core::alignment;
use crate::core::input_method;
use crate::core::mouse;
use crate::core::renderer;
use crate::core::text;
use crate::core::theme;
use crate::core::time::{Duration, Instant};
use crate::core::{
    Color, InputMethod, Padding, Point, Rectangle, Size, Text, Vector,
};
use crate::graphics::Compositor;
use crate::program::{self, Program};
use crate::runtime::window::raw_window_handle;

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::monitor::MonitorHandle;

use std::collections::BTreeMap;
use std::sync::Arc;

pub struct WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    aliases: BTreeMap<winit::window::WindowId, Id>,
    entries: BTreeMap<Id, Window<P, C>>,
}

impl<P, C> WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub fn new() -> Self {
        Self {
            aliases: BTreeMap::new(),
            entries: BTreeMap::new(),
        }
    }

    pub fn insert(
        &mut self,
        id: Id,
        window: Arc<winit::window::Window>,
        program: &program::Instance<P>,
        compositor: &mut C,
        exit_on_close_request: bool,
        system_theme: theme::Mode,
    ) -> &mut Window<P, C> {
        let state = State::new(program, id, &window, system_theme);
        let surface_size = state.physical_size();
        let surface_version = state.surface_version();
        let surface = compositor.create_surface(
            window.clone(),
            surface_size.width,
            surface_size.height,
        );
        let renderer = compositor.create_renderer();

        let _ = self.aliases.insert(window.id(), id);

        let _ = self.entries.insert(
            id,
            Window {
                raw: window,
                state,
                exit_on_close_request,
                surface: Made(Some(surface)),
                surface_version,
                renderer: Made(Some(renderer)),
                mouse_interaction: mouse::Interaction::None,
                redraw_at: None,
                soon: None,
                pace: Pace::default(),
                refresh: Refresh::default(),
                undrawn: false,
                drawn_with: mouse::Cursor::Unavailable,
                hidden: false,
                blank: true,
                preedit: None,
                ime_state: None,
            },
        );

        self.entries
            .get_mut(&id)
            .expect("Get window that was just inserted")
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_idle(&self) -> bool {
        self.entries.values().all(|window| {
            window.redraw_at.is_none()
                && window.soon.is_none()
                && window.pace.due().is_none()
        })
    }

    pub fn redraw_at(&self) -> Option<Instant> {
        self.entries
            .values()
            .flat_map(|window| [window.redraw_at, window.soon, window.pace.due()])
            .flatten()
            .min()
    }

    pub fn first(&self) -> Option<&Window<P, C>> {
        self.entries.first_key_value().map(|(_id, window)| window)
    }

    pub fn iter_mut(
        &mut self,
    ) -> impl Iterator<Item = (Id, &mut Window<P, C>)> {
        self.entries.iter_mut().map(|(k, v)| (*k, v))
    }

    pub fn get(&self, id: Id) -> Option<&Window<P, C>> {
        self.entries.get(&id)
    }

    pub fn get_mut(&mut self, id: Id) -> Option<&mut Window<P, C>> {
        self.entries.get_mut(&id)
    }

    pub fn get_mut_alias(
        &mut self,
        id: winit::window::WindowId,
    ) -> Option<(Id, &mut Window<P, C>)> {
        let id = self.aliases.get(&id).copied()?;

        Some((id, self.get_mut(id)?))
    }

    pub fn last_monitor(&self) -> Option<MonitorHandle> {
        self.entries.values().last()?.raw.current_monitor()
    }

    pub fn remove(&mut self, id: Id) -> Option<Window<P, C>> {
        let window = self.entries.remove(&id)?;
        let _ = self.aliases.remove(&window.raw.id());

        Some(window)
    }
}

impl<P, C> Default for WindowManager<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    fn default() -> Self {
        Self::new()
    }
}

pub struct Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub raw: Arc<winit::window::Window>,
    pub state: State<P>,
    pub exit_on_close_request: bool,
    pub mouse_interaction: mouse::Interaction,
    pub surface: Made<C::Surface>,
    pub surface_version: u64,
    pub renderer: Made<P::Renderer>,
    pub redraw_at: Option<Instant>,
    /// When it is drawn if nothing draws it before (`crate::soon`; dizzy-spell patch).
    pub soon: Option<Instant>,
    /// Keeps the software renderer to a screen's pace (dizzy-spell patch).
    pub pace: Pace,
    /// Whether messages were handled since the last frame that did not ask for one here
    /// (`crate::only`): the interface was built again since, or will be before it is used.
    pub undrawn: bool,
    /// Where the pointer was in the last frame.
    pub drawn_with: mouse::Cursor,
    /// What `pace` goes by.
    refresh: Refresh,
    /// Whether the program hid the window (`window::set_mode` with `Mode::Hidden`) and has
    /// not shown it since. A hidden window is neither drawn nor has its view built: its user
    /// interface waits as a cache, and is built and drawn again as the window shows
    /// (dizzy-spell patch). Kept here rather than asked of the window system each time, which
    /// on X11 is a round trip to the server.
    pub hidden: bool,
    /// Whether its surface has shown no frame yet (dizzy-spell patch).
    blank: bool,
    preedit: Option<Preedit<P::Renderer>>,
    ime_state: Option<(Rectangle, input_method::Purpose)>,
}

/// What a compositor made for a window: its surface or its renderer. The window has both but
/// while the graphics card is started again (`crate::restart_graphics`; dizzy-spell patch).
pub struct Made<T>(Option<T>);

impl<T> std::ops::Deref for Made<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0
            .as_ref()
            .expect("windows are not used while the graphics card is started")
    }
}

impl<T> std::ops::DerefMut for Made<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0
            .as_mut()
            .expect("windows are not used while the graphics card is started")
    }
}

/// When the next frame may be drawn (dizzy-spell patch).
///
/// A graphics card makes a program that draws without pause wait for the screen. The software
/// renderer copies its picture to the window and returns, so upstream drew an animation as
/// fast as the processor could: over 200 frames a second for a list in motion, most of which no
/// screen ever showed.
#[derive(Debug, Default)]
pub struct Pace {
    /// The earliest the next frame may start, on the software renderer.
    next: Option<Instant>,
    /// Whether a frame waits for that.
    waiting: bool,
}

impl Pace {
    /// Asks for a frame; whether it may be drawn right away. If not, it is [`Self::due`].
    fn ask(&mut self, now: Instant) -> bool {
        self.waiting = self.next.is_some_and(|next| now < next);
        !self.waiting
    }

    /// When the frame that waits may be drawn.
    pub fn due(&self) -> Option<Instant> {
        self.next.filter(|_| self.waiting)
    }

    /// A frame starts. `frame` is the time from one to the next ([`Refresh`]); `None` where
    /// the graphics card keeps the pace.
    pub fn begin(&mut self, now: Instant, frame: Option<Duration>) {
        self.waiting = false;
        self.next = frame.map(|frame| {
            // Counted from when the frame was due, if it is hardly late, so that waking a
            // little late each time does not slow the pace.
            let from = match self.next {
                Some(due) if now >= due && now - due < frame / 4 => due,
                _ => now,
            };
            from + frame
        });
    }
}

/// The time between two frames of the display a window is on.
#[derive(Debug, Default)]
pub struct Refresh {
    /// When the display was asked, and what it said.
    read: Option<(Instant, Duration)>,
}

impl Refresh {
    /// How long an answer holds. The window may move to another display, and a display may
    /// change its rate (which X11 tells only once the window moves); asking takes the system a
    /// while, so not every frame does.
    const HOLDS: Duration = Duration::from_secs(1);

    /// The time between two frames; `ask` says the display's rate in thousandths of a hertz.
    /// None is not kept: on Wayland a window is on no display until its first frame shows.
    fn frame(
        &mut self,
        now: Instant,
        ask: impl FnOnce() -> Option<u32>,
    ) -> Duration {
        match self.read {
            Some((at, frame)) if now.duration_since(at) < Self::HOLDS => frame,
            _ => {
                let rate = ask();
                let frame = Self::between(rate);
                self.read = rate.map(|_| (now, frame));
                frame
            }
        }
    }

    /// 60 a second where the display does not say. Windows says 0 or 1 Hz for "the
    /// hardware's own rate".
    fn between(millihertz: Option<u32>) -> Duration {
        let rate = millihertz.filter(|&rate| rate > 1_000).unwrap_or(60_000);
        Duration::from_nanos(1_000_000_000_000 / u64::from(rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_frames_keep_to_the_display() {
        for hertz in [30, 60, 144, 240] {
            let frame = Refresh::between(Some(hertz * 1_000));
            let start = Instant::now();
            let mut pace = Pace::default();

            // The first frame is drawn at once, one asked for soon after waits.
            assert!(pace.ask(start));
            pace.begin(start, Some(frame));
            assert!(!pace.ask(start + frame / 4));
            assert_eq!(pace.due(), Some(start + frame));

            // Drawn a little late, the one after is still due on time.
            let late = start + frame + frame / 10;
            assert!(pace.ask(late));
            assert_eq!(pace.due(), None);
            pace.begin(late, Some(frame));
            assert!(!pace.ask(late + frame / 10));
            assert_eq!(pace.due(), Some(start + 2 * frame));

            // After a rest the next frame is drawn at once.
            let rested = start + 30 * frame;
            assert!(pace.ask(rested));
            pace.begin(rested, Some(frame));
            assert!(!pace.ask(rested + frame / 10));
            assert_eq!(pace.due(), Some(rested + frame));
        }
    }

    #[test]
    fn a_graphics_card_sets_its_own_pace() {
        let now = Instant::now();
        let mut pace = Pace::default();
        pace.begin(now, None);
        assert!(pace.ask(now));
        assert_eq!(pace.due(), None);
    }

    #[test]
    fn the_display_says_the_rate_and_is_asked_again_after_a_while() {
        let sixty = Duration::from_nanos(16_666_666);
        for unsaid in [None, Some(0), Some(1_000)] {
            assert_eq!(Refresh::between(unsaid), sixty);
        }

        let start = Instant::now();
        let mut refresh = Refresh::default();
        // Not on a display yet: the next frame asks again.
        assert_eq!(refresh.frame(start, || None), sixty);
        let fast = refresh.frame(start, || Some(144_000));
        assert_eq!(fast, Duration::from_nanos(6_944_444));
        let soon = start + Refresh::HOLDS / 2;
        assert_eq!(refresh.frame(soon, || panic!("asked again")), fast);
        // Moved to a slower display.
        let later = start + Refresh::HOLDS;
        assert_eq!(refresh.frame(later, || Some(60_000)), sixty);
    }
}

impl<P, C> Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    pub fn position(&self) -> Option<Point> {
        self.raw
            .outer_position()
            .ok()
            .map(|position| position.to_logical(self.raw.scale_factor()))
            .map(|position| Point {
                x: position.x,
                y: position.y,
            })
    }

    pub fn logical_size(&self) -> Size {
        self.state.logical_size()
    }

    /// Shows the window, just made or hidden until now. On Windows it stays cloaked, on screen
    /// for all but the eye, until its next frame ([`Self::presented`]): the system would show
    /// it blank until then, a flash of white, or with what it last drew. It is not drawn before
    /// it shows instead, as a hidden window gets no `RedrawRequested` there and loses what the
    /// software renderer draws (dizzy-spell patch).
    pub fn show(&mut self) {
        if cfg!(target_os = "windows") && self.raw.is_visible() != Some(true) {
            self.blank = true;
            self.cloak(true);
            self.raw.set_visible(true);
            self.raw.request_redraw();
            self.uncloak_minimized();
        } else {
            self.raw.set_visible(true);
        }
    }

    /// Minimized before its first frame, a window draws none, and while it is cloaked it has no
    /// button in the taskbar to bring it back with (dizzy-spell patch).
    pub fn uncloak_minimized(&self) {
        if cfg!(target_os = "windows")
            && self.blank
            && self.raw.is_minimized() == Some(true)
        {
            self.cloak(false);
        }
    }

    /// A frame was handed to the screen, or failed (dizzy-spell patch).
    pub fn presented(&mut self, ok: bool) {
        if !self.blank {
            return;
        }
        // Better seen blank than not at all, should no frame work.
        self.cloak(false);

        if ok {
            self.blank = false;
            if let Some(first_frame) = crate::FIRST_FRAME.get() {
                first_frame();
            }
        }
    }

    fn cloak(&self, _cloaked: bool) {
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::WindowExtWindows;
            self.raw.set_cloaked(_cloaked);
        }
    }

    /// Drops the surface and the renderer, and with them their hold on the graphics card.
    /// Until [`Self::renew`] gives it others, the window cannot be laid out or drawn
    /// (dizzy-spell patch).
    pub fn release(&mut self) {
        self.surface.0 = None;
        self.renderer.0 = None;
    }

    /// Gives the window a renderer and a surface of `compositor`'s (dizzy-spell patch).
    pub fn renew(&mut self, compositor: &mut C) {
        self.renderer.0 = Some(compositor.create_renderer());
        self.renew_surface(compositor);
    }

    /// Gives the window another surface. The old one goes first: a window has one swapchain at
    /// a time, and on Android one surface (dizzy-spell patch).
    pub fn renew_surface(&mut self, compositor: &mut C) {
        self.surface.0 = None;
        self.blank = true;

        let size = self.state.physical_size();
        self.surface.0 = Some(compositor.create_surface(
            self.raw.clone(),
            size.width,
            size.height,
        ));
    }

    /// Lets go of what the window has on the graphics card: its surface, which the system takes
    /// away, and with the renderer its pictures and letters. Until [`Self::renew_surface`] it
    /// cannot be drawn, but its interface can be built (dizzy-spell patch).
    pub fn rest(&mut self, compositor: &mut C) {
        self.release();
        self.renderer.0 = Some(compositor.create_renderer());
    }

    /// Ask for a frame, unless the window is hidden: upstream redrew every window after
    /// every message, and X11 draws a hidden window's frames like any other's (dizzy-spell
    /// patch).
    ///
    /// On the software renderer a frame asked for too soon after the last waits its turn
    /// ([`Pace`]).
    pub fn redraw(&mut self) {
        if !self.hidden && self.pace.ask(Instant::now()) {
            self.raw.request_redraw();
        }
    }

    /// A frame starts now; on the software renderer the next waits for the display's.
    pub fn begin_frame(&mut self, now: Instant, software: bool) {
        let frame = software.then(|| {
            self.refresh.frame(now, || {
                self.raw.current_monitor()?.refresh_rate_millihertz()
            })
        });
        self.undrawn = false;
        self.soon = None;
        self.drawn_with = self.state.cursor();
        self.pace.begin(now, frame);
    }

    pub fn request_redraw(&mut self, redraw_request: RedrawRequest) {
        if self.hidden {
            return;
        }
        match redraw_request {
            RedrawRequest::NextFrame => {
                self.redraw();
                self.redraw_at = None;
            }
            RedrawRequest::At(at) => {
                self.redraw_at = Some(at);
            }
            RedrawRequest::Wait => {}
        }
    }

    pub fn request_input_method(&mut self, input_method: InputMethod) {
        match input_method {
            InputMethod::Disabled => {
                self.disable_ime();
            }
            InputMethod::Enabled {
                cursor,
                purpose,
                preedit,
            } => {
                self.enable_ime(cursor, purpose);

                if let Some(preedit) = preedit {
                    if preedit.content.is_empty() {
                        self.preedit = None;
                    } else {
                        let mut overlay =
                            self.preedit.take().unwrap_or_else(Preedit::new);

                        overlay.update(
                            cursor,
                            &preedit,
                            self.state.background_color(),
                            &self.renderer,
                        );

                        self.preedit = Some(overlay);
                    }
                } else {
                    self.preedit = None;
                }
            }
        }
    }

    pub fn update_mouse(&mut self, interaction: mouse::Interaction) {
        if interaction != self.mouse_interaction {
            if let Some(icon) = conversion::mouse_interaction(interaction) {
                self.raw.set_cursor(icon);

                if self.mouse_interaction == mouse::Interaction::Hidden {
                    self.raw.set_cursor_visible(true);
                }
            } else {
                self.raw.set_cursor_visible(false);
            }

            self.mouse_interaction = interaction;
        }
    }

    pub fn draw_preedit(&mut self) {
        if let Some(preedit) = &self.preedit {
            preedit.draw(
                &mut self.renderer,
                self.state.text_color(),
                self.state.background_color(),
                &Rectangle::new(
                    Point::ORIGIN,
                    self.state.viewport().logical_size(),
                ),
            );
        }
    }

    fn enable_ime(
        &mut self,
        cursor: Rectangle,
        purpose: input_method::Purpose,
    ) {
        if self.ime_state.is_none() {
            self.raw.set_ime_allowed(true);
        }

        if self.ime_state != Some((cursor, purpose)) {
            self.raw.set_ime_cursor_area(
                LogicalPosition::new(cursor.x, cursor.y),
                LogicalSize::new(cursor.width, cursor.height),
            );
            self.raw.set_ime_purpose(conversion::ime_purpose(purpose));

            self.ime_state = Some((cursor, purpose));
        }
    }

    fn disable_ime(&mut self) {
        if self.ime_state.is_some() {
            self.raw.set_ime_allowed(false);
            self.ime_state = None;
        }

        self.preedit = None;
    }
}

impl<P, C> raw_window_handle::HasWindowHandle for Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
{
    fn window_handle(
        &self,
    ) -> Result<
        raw_window_handle::WindowHandle<'_>,
        raw_window_handle::HandleError,
    > {
        self.raw.window_handle()
    }
}

impl<P, C> raw_window_handle::HasDisplayHandle for Window<P, C>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
{
    fn display_handle(
        &self,
    ) -> Result<
        raw_window_handle::DisplayHandle<'_>,
        raw_window_handle::HandleError,
    > {
        self.raw.display_handle()
    }
}

struct Preedit<Renderer>
where
    Renderer: text::Renderer,
{
    position: Point,
    content: Renderer::Paragraph,
    spans: Vec<text::Span<'static, (), Renderer::Font>>,
}

impl<Renderer> Preedit<Renderer>
where
    Renderer: text::Renderer,
{
    fn new() -> Self {
        Self {
            position: Point::ORIGIN,
            spans: Vec::new(),
            content: Renderer::Paragraph::default(),
        }
    }

    fn update(
        &mut self,
        cursor: Rectangle,
        preedit: &input_method::Preedit,
        background: Color,
        renderer: &Renderer,
    ) {
        self.position = cursor.position() + Vector::new(0.0, cursor.height);

        let background = Color {
            a: 1.0,
            ..background
        };

        let spans = match &preedit.selection {
            Some(selection) => {
                vec![
                    text::Span::new(&preedit.content[..selection.start]),
                    text::Span::new(if selection.start == selection.end {
                        "\u{200A}"
                    } else {
                        &preedit.content[selection.start..selection.end]
                    })
                    .color(background),
                    text::Span::new(&preedit.content[selection.end..]),
                ]
            }
            _ => vec![text::Span::new(&preedit.content)],
        };

        if spans != self.spans.as_slice() {
            use text::Paragraph as _;

            self.content = Renderer::Paragraph::with_spans(Text {
                content: &spans,
                bounds: Size::INFINITE,
                size: preedit
                    .text_size
                    .unwrap_or_else(|| renderer.default_size()),
                line_height: text::LineHeight::default(),
                font: renderer.default_font(),
                align_x: text::Alignment::Default,
                align_y: alignment::Vertical::Top,
                shaping: text::Shaping::Advanced,
                wrapping: text::Wrapping::None,
            });

            self.spans.clear();
            self.spans
                .extend(spans.into_iter().map(text::Span::to_static));
        }
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        color: Color,
        background: Color,
        viewport: &Rectangle,
    ) {
        use text::Paragraph as _;

        if self.content.min_width() < 1.0 {
            return;
        }

        let mut bounds = Rectangle::new(
            self.position - Vector::new(0.0, self.content.min_height()),
            self.content.min_bounds(),
        );

        bounds.x = bounds
            .x
            .max(viewport.x)
            .min(viewport.x + viewport.width - bounds.width);

        bounds.y = bounds
            .y
            .max(viewport.y)
            .min(viewport.y + viewport.height - bounds.height);

        renderer.with_layer(bounds, |renderer| {
            let background = Color {
                a: 1.0,
                ..background
            };

            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    ..Default::default()
                },
                background,
            );

            renderer.fill_paragraph(
                &self.content,
                bounds.position(),
                color,
                bounds,
            );

            const UNDERLINE: f32 = 2.0;

            renderer.fill_quad(
                renderer::Quad {
                    bounds: bounds.shrink(Padding {
                        top: bounds.height - UNDERLINE,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                color,
            );

            for span_bounds in self.content.span_bounds(1) {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: span_bounds
                            + (bounds.position() - Point::ORIGIN),
                        ..Default::default()
                    },
                    color,
                );
            }
        });
    }
}
