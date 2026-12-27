//! A windowing shell for Iced, on top of [`winit`].
//!
//! ![The native path of the Iced ecosystem](https://github.com/iced-rs/iced/blob/0525d76ff94e828b7b21634fa94a747022001c83/docs/graphs/native.png?raw=true)
//!
//! `iced_winit` offers some convenient abstractions on top of [`iced_runtime`]
//! to quickstart development when using [`winit`].
//!
//! It exposes a renderer-agnostic [`Program`] trait that can be implemented
//! and then run with a simple call. The use of this trait is optional.
//!
//! Additionally, a [`conversion`] module is available for users that decide to
//! implement a custom event loop.
//!
//! [`iced_runtime`]: https://github.com/iced-rs/iced/tree/0.14/runtime
//! [`winit`]: https://github.com/rust-windowing/winit
//! [`conversion`]: crate::conversion
#![doc(
    html_logo_url = "https://raw.githubusercontent.com/iced-rs/iced/9ab6923e943f784985e9ef9ca28b10278297225d/docs/logo.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]
// Patched copy (vendor/README.md): newer `futures` deprecates `try_next`, used upstream.
#![allow(deprecated)]
pub use iced_debug as debug;
pub use iced_program as program;
pub use program::core;
pub use program::graphics;
pub use program::runtime;
pub use runtime::futures;
pub use winit;

pub mod a11y;
pub mod clipboard;
pub mod conversion;
pub mod turn;

mod error;
mod proxy;
mod window;

pub use clipboard::Clipboard;
pub use error::Error;
pub use proxy::Proxy;

use crate::core::mouse;
use crate::core::renderer;
use crate::core::theme;
use crate::core::time::{Duration, Instant};
use crate::core::widget::operation;
use crate::core::{Point, Size};
use crate::futures::futures::channel::mpsc;
use crate::futures::futures::channel::oneshot;
use crate::futures::futures::task;
use crate::futures::futures::{Future, StreamExt};
use crate::futures::subscription;
use crate::futures::{Executor, Runtime};
use crate::graphics::{Compositor, Shell, compositor};
use crate::runtime::image;
use crate::runtime::system;
use crate::runtime::user_interface::{self, UserInterface};
use crate::runtime::{Action, Task};

use program::Program;
use window::WindowManager;

use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::mem::ManuallyDrop;
use std::slice;
use std::sync::Arc;

/// The Android activity, set by the app's `android_main` before running.
#[cfg(target_os = "android")]
pub static ANDROID_APP: std::sync::OnceLock<winit::platform::android::activity::AndroidApp> =
    std::sync::OnceLock::new();

/// Called each time a window's new surface has its first frame: at start, and on Android also
/// each time the app comes back to the screen. Set by the app before running; its Android
/// activity shows the window only then (dizzy-spell patch).
pub static FIRST_FRAME: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// What the windows draw with, once the renderer is made: its backend ("Vulkan", "Dx12",
/// "tiny-skia" for the software renderer) and its adapter (the graphics card's name, or "CPU").
/// iced falls back to the software renderer by itself when no graphics adapter works, and
/// tells the program nothing; [`graphics`] is how the app learns which one it got.
static GRAPHICS: std::sync::RwLock<Option<&'static (String, String)>> =
    std::sync::RwLock::new(None);

/// What the windows draw with now, its backend and its adapter; `None` before the renderer is
/// made.
pub fn graphics() -> Option<&'static (String, String)> {
    *GRAPHICS.read().unwrap_or_else(|e| e.into_inner())
}

/// Notes what draws the windows from now on: at the start, and again after a graphics card was
/// lost, so what is leaked here is a few words, a few times at most.
fn note_graphics(compositor: &impl Compositor) {
    let info = compositor.information();

    *GRAPHICS.write().unwrap_or_else(|e| e.into_inner()) =
        Some(Box::leak(Box::new((info.backend, info.adapter))));
}

thread_local! {
    /// What the program's `update` said of the message it is handling (dizzy-spell patch, see
    /// `unchanged`).
    static SAID: std::cell::RefCell<Option<Draws>> =
        const { std::cell::RefCell::new(None) };

    /// The windows `soon` was said of, until they are asked for that frame, and by when.
    static SOON: std::cell::RefCell<Vec<(window::Id, Instant)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Say, from the program's `update`, that the message being handled changes nothing any window
/// shows: when every message of a batch says so, no window's view is built for it, and none is
/// asked to draw. For a message whose visible effect comes with a later one, such as a change
/// that starts a search whose results come together (dizzy-spell patch).
///
/// Of one message, this, [`only`] and [`every`] may be said several times, as where one leads
/// the program to handle others: all that is said counts. One of which nothing is said changes
/// every window.
pub fn unchanged() {
    say(Draws::These(Vec::new()));
}

/// Say, from the program's `update`, that the message being handled changes nothing any window
/// but `id` shows: when every message of a batch says so, or that it changes nothing
/// ([`unchanged`]), only the views of the windows named are built, and only they are asked to
/// draw (dizzy-spell patch).
pub fn only(id: window::Id) {
    say(Draws::These(vec![id]));
}

/// Say, from the program's `update`, that the message being handled changes window `id` alone,
/// and that another is on its way which it is worth drawing with: the window is drawn with the
/// next message that draws it, or by itself once `wait` is over (dizzy-spell patch).
///
/// Drawn at once, the change would take the screen's next refresh for itself, and what comes a
/// moment later would wait for the one after.
pub fn soon(id: window::Id, wait: core::time::Duration) {
    unchanged();
    SOON.with(|soon| soon.borrow_mut().push((id, Instant::now() + wait)));
}

/// By when window `id` is to be drawn, if [`soon`] was said of it, and forgets it. Public for the
/// program's own tests.
pub fn said_soon(id: window::Id) -> Option<Instant> {
    SOON.with(|soon| {
        let mut soon = soon.borrow_mut();
        let by = soon.iter().filter(|(w, _)| *w == id).map(|(_, by)| *by).min();
        soon.retain(|(w, _)| *w != id);
        by
    })
}

/// Say, from the program's `update`, that the message being handled may change every window,
/// whatever else is said of it ([`unchanged`], [`only`]; dizzy-spell patch).
pub fn every() {
    say(Draws::All);
}

fn say(more: Draws) {
    SAID.with(|said| {
        let mut said = said.borrow_mut();
        *said = Some(match said.take() {
            Some(before) => before.and(more),
            None => more,
        });
    });
}

/// Which windows the message just handled changes, as `update` said, and forgets it for the next
/// message. Public for the program's own tests.
pub fn said() -> Draws {
    SAID.with(|said| said.take()).unwrap_or(Draws::All)
}

/// Which windows messages change (dizzy-spell patch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Draws {
    /// Every window, for all that is known.
    All,
    /// These and no others.
    These(Vec<window::Id>),
}

impl Draws {
    fn and(self, more: Draws) -> Draws {
        match (self, more) {
            (Draws::These(mut ids), Draws::These(more)) => {
                ids.extend(more);
                Draws::These(ids)
            }
            _ => Draws::All,
        }
    }

    /// Whether window `id` is among them.
    pub fn holds(&self, id: window::Id) -> bool {
        match self {
            Draws::All => true,
            Draws::These(ids) => ids.contains(&id),
        }
    }

    /// Asks `window` for a frame, or notes that its interface was left for later without one.
    fn ask<P, C>(&self, id: window::Id, window: &mut window::Window<P, C>)
    where
        P: Program,
        C: Compositor<Renderer = P::Renderer>,
        P::Theme: theme::Base,
    {
        let soon = said_soon(id);

        if self.holds(id) {
            window.redraw();
        } else {
            window.undrawn = true;
            // The first of several: a frame that keeps being put off would never come.
            window.soon = window.soon.into_iter().chain(soon).min();
        }
    }
}

/// Runs a [`Program`] with the provided settings.
pub fn run<P>(program: P) -> Result<(), Error>
where
    P: Program + 'static,
    P::Theme: theme::Base,
{
    use winit::event_loop::EventLoop;

    let boot_span = debug::boot();
    let settings = program.settings();
    let window_settings = program.window();

    let mut builder = EventLoop::with_user_event();
    #[cfg(target_os = "android")]
    {
        use winit::platform::android::EventLoopBuilderExtAndroid;
        let _ = builder.with_android_app(
            ANDROID_APP.get().cloned().expect("set iced_winit::ANDROID_APP in android_main"),
        );
    }
    let event_loop = builder.build().expect("Create event loop");

    let graphics_settings = settings.clone().into();
    let display_handle = event_loop.owned_display_handle();

    let (proxy, worker) = Proxy::new(event_loop.create_proxy());

    // A screen reader's inputs and first read wake the loop (a11y.rs).
    {
        let proxy = proxy.clone();
        a11y::set_waker(move || {
            proxy.send_action(Action::Window(
                runtime::window::Action::RedrawAll,
            ));
        });
    }

    #[cfg(feature = "debug")]
    {
        let proxy = proxy.clone();

        debug::on_hotpatch(move || {
            proxy.send_action(Action::Reload);
        });
    }

    let mut runtime = {
        let executor =
            P::Executor::new().map_err(Error::ExecutorCreationFailed)?;
        executor.spawn(worker);

        Runtime::new(executor, proxy.clone())
    };

    let (program, task) = runtime.enter(|| program::Instance::new(program));
    let is_daemon = window_settings.is_none();

    let task = if let Some(window_settings) = window_settings {
        let mut task = Some(task);

        let (_id, open) = runtime::window::open(window_settings);

        open.then(move |_| task.take().unwrap_or_else(Task::none))
    } else {
        task
    };

    if let Some(stream) = runtime::task::into_stream(task) {
        runtime.run(stream);
    }

    runtime.track(subscription::into_recipes(
        runtime.enter(|| program.subscription().map(Action::Output)),
    ));

    let (event_sender, event_receiver) = mpsc::unbounded();
    let (control_sender, control_receiver) = mpsc::unbounded();
    let (system_theme_sender, system_theme_receiver) = oneshot::channel();

    #[cfg(target_os = "android")]
    let deferred_sender = control_sender.clone();

    let instance = Box::pin(run_instance::<P>(
        program,
        runtime,
        proxy.clone(),
        event_receiver,
        control_sender,
        display_handle,
        is_daemon,
        graphics_settings,
        settings.fonts,
        system_theme_receiver,
    ));

    let context = task::Context::from_waker(task::noop_waker_ref());

    struct Runner<Message: 'static, F> {
        instance: std::pin::Pin<Box<F>>,
        context: task::Context<'static>,
        id: Option<String>,
        sender: mpsc::UnboundedSender<Event<Action<Message>>>,
        receiver: mpsc::UnboundedReceiver<Control>,
        error: Option<Error>,
        system_theme: Option<oneshot::Sender<theme::Mode>>,

        #[cfg(target_arch = "wasm32")]
        canvas: Option<web_sys::HtmlCanvasElement>,

        // Android: a window can be made only once the activity has its surface, which
        // `resumed` says; windows asked for before wait here (dizzy-spell patch).
        #[cfg(target_os = "android")]
        surface_ready: bool,
        #[cfg(target_os = "android")]
        deferred: Vec<Control>,
        #[cfg(target_os = "android")]
        deferred_sender: mpsc::UnboundedSender<Control>,
    }

    let runner = Runner {
        instance,
        context,
        id: settings.id,
        sender: event_sender,
        receiver: control_receiver,
        error: None,
        system_theme: Some(system_theme_sender),

        #[cfg(target_arch = "wasm32")]
        canvas: None,

        #[cfg(target_os = "android")]
        surface_ready: false,
        #[cfg(target_os = "android")]
        deferred: Vec::new(),
        #[cfg(target_os = "android")]
        deferred_sender,
    };

    boot_span.finish();

    impl<Message, F> winit::application::ApplicationHandler<Action<Message>>
        for Runner<Message, F>
    where
        F: Future<Output = ()>,
    {
        fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
            self.tell_theme(event_loop);

            // Android: the surface is there now. Windows that exist (back from the
            // background) get a new one in `run_instance`; windows asked for before it was
            // (at start) are made now.
            #[cfg(target_os = "android")]
            if !self.surface_ready {
                self.surface_ready = true;
                self.process_event(
                    event_loop,
                    Event::EventLoopAwakened(winit::event::Event::Resumed),
                );
                for control in std::mem::take(&mut self.deferred) {
                    let _ = self.deferred_sender.unbounded_send(control);
                }
                self.process_event(
                    event_loop,
                    Event::EventLoopAwakened(winit::event::Event::NewEvents(
                        winit::event::StartCause::Poll,
                    )),
                );
            }
        }

        // Android: the activity is taking its surface away (the app went to the background);
        // nothing may draw until `resumed` hands over the next one (dizzy-spell patch).
        #[cfg(target_os = "android")]
        fn suspended(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
            self.surface_ready = false;
            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::Suspended),
            );
        }

        fn new_events(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            cause: winit::event::StartCause,
        ) {
            // This comes before `resumed`, and `run_instance` looks for the system's theme
            // as it first runs (dizzy-spell patch).
            self.tell_theme(event_loop);
            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::NewEvents(cause)),
            );
        }

        fn window_event(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            window_id: winit::window::WindowId,
            event: winit::event::WindowEvent,
        ) {
            a11y::event(window_id, &event);

            #[cfg(target_os = "windows")]
            let is_move_or_resize = matches!(
                event,
                winit::event::WindowEvent::Resized(_)
                    | winit::event::WindowEvent::Moved(_)
            );

            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::WindowEvent {
                    window_id,
                    event,
                }),
            );

            // TODO: Remove when unnecessary
            // On Windows, we emulate an `AboutToWait` event after every `Resized` event
            // since the event loop does not resume during resize interaction.
            // More details: https://github.com/rust-windowing/winit/issues/3272
            #[cfg(target_os = "windows")]
            {
                if is_move_or_resize {
                    self.process_event(
                        event_loop,
                        Event::EventLoopAwakened(
                            winit::event::Event::AboutToWait,
                        ),
                    );
                }
            }
        }

        fn user_event(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            action: Action<Message>,
        ) {
            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::UserEvent(
                    action,
                )),
            );
        }

        fn about_to_wait(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
        ) {
            self.process_event(
                event_loop,
                Event::EventLoopAwakened(winit::event::Event::AboutToWait),
            );
        }
    }

    impl<Message, F> Runner<Message, F>
    where
        F: Future<Output = ()>,
    {
        /// Hands `run_instance` the system's theme, once.
        fn tell_theme(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
        ) {
            if let Some(sender) = self.system_theme.take() {
                let _ = sender.send(
                    event_loop
                        .system_theme()
                        .map(conversion::theme_mode)
                        .unwrap_or_default(),
                );
            }
        }

        fn process_event(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            event: Event<Action<Message>>,
        ) {
            turn::run(|| self.take_event(event_loop, event));
        }

        fn take_event(
            &mut self,
            event_loop: &winit::event_loop::ActiveEventLoop,
            event: Event<Action<Message>>,
        ) {
            if event_loop.exiting() {
                return;
            }

            self.sender.start_send(event).expect("Send event");

            loop {
                let poll = self.instance.as_mut().poll(&mut self.context);

                match poll {
                    task::Poll::Pending => match self.receiver.try_next() {
                        #[cfg(target_os = "android")]
                        Ok(Some(control @ Control::CreateWindow { .. }))
                            if !self.surface_ready =>
                        {
                            self.deferred.push(control);
                        }
                        Ok(Some(control)) => match control {
                            Control::ChangeFlow(flow) => {
                                use winit::event_loop::ControlFlow;

                                match (event_loop.control_flow(), flow) {
                                    (
                                        ControlFlow::WaitUntil(current),
                                        ControlFlow::WaitUntil(new),
                                    ) if current > Instant::now()
                                        && current < new => {}
                                    (
                                        ControlFlow::WaitUntil(current),
                                        ControlFlow::Wait,
                                    ) if current > Instant::now() => {}
                                    _ => {
                                        event_loop.set_control_flow(flow);
                                    }
                                }
                            }
                            Control::CreateWindow {
                                id,
                                settings,
                                title,
                                scale_factor,
                                monitor,
                                on_open,
                            } => {
                                let exit_on_close_request =
                                    settings.exit_on_close_request;

                                let visible = settings.visible;

                                #[cfg(target_arch = "wasm32")]
                                let target =
                                    settings.platform_specific.target.clone();

                                let window_attributes =
                                    conversion::window_attributes(
                                        settings,
                                        &title,
                                        scale_factor,
                                        monitor
                                            .or(event_loop.primary_monitor()),
                                        self.id.clone(),
                                    )
                                    .with_visible(false);

                                #[cfg(target_arch = "wasm32")]
                                let window_attributes = {
                                    use winit::platform::web::WindowAttributesExtWebSys;
                                    window_attributes
                                        .with_canvas(self.canvas.take())
                                };

                                log::info!(
                                    "Window attributes for id `{id:#?}`: {window_attributes:#?}"
                                );

                                // On macOS, the `position` in `WindowAttributes` represents the "inner"
                                // position of the window; while on other platforms it's the "outer" position.
                                // We fix the inconsistency on macOS by positioning the window after creation.
                                #[cfg(target_os = "macos")]
                                let mut window_attributes = window_attributes;

                                #[cfg(target_os = "macos")]
                                let position =
                                    window_attributes.position.take();

                                let window = event_loop
                                    .create_window(window_attributes)
                                    .expect("Create window");

                                #[cfg(target_os = "macos")]
                                if let Some(position) = position {
                                    window.set_outer_position(position);
                                }

                                #[cfg(target_arch = "wasm32")]
                                {
                                    use winit::platform::web::WindowExtWebSys;

                                    let canvas = window
                                        .canvas()
                                        .expect("Get window canvas");

                                    let _ = canvas.set_attribute(
                                        "style",
                                        "display: block; width: 100%; height: 100%",
                                    );

                                    let window = web_sys::window().unwrap();
                                    let document = window.document().unwrap();
                                    let body = document.body().unwrap();

                                    let target = target.and_then(|target| {
                                        body.query_selector(&format!(
                                            "#{target}"
                                        ))
                                        .ok()
                                        .unwrap_or(None)
                                    });

                                    match target {
                                        Some(node) => {
                                            let _ = node
                                                .replace_with_with_node_1(
                                                    &canvas,
                                                )
                                                .expect(&format!(
                                                    "Could not replace #{}",
                                                    node.id()
                                                ));
                                        }
                                        None => {
                                            let _ = body
                                                .append_child(&canvas)
                                                .expect(
                                                "Append canvas to HTML body",
                                            );
                                        }
                                    };
                                }

                                let window = Arc::new(window);
                                a11y::made(id, &window, event_loop);

                                self.process_event(
                                    event_loop,
                                    Event::WindowCreated {
                                        id,
                                        window,
                                        exit_on_close_request,
                                        make_visible: visible,
                                        system_theme: event_loop
                                            .system_theme()
                                            .map(conversion::theme_mode),
                                        on_open,
                                    },
                                );
                            }
                            Control::Exit => {
                                self.process_event(event_loop, Event::Exit);
                                event_loop.exit();
                                break;
                            }
                            Control::Crash(error) => {
                                self.error = Some(error);
                                event_loop.exit();
                            }
                            Control::SetAutomaticWindowTabbing(_enabled) => {
                                #[cfg(target_os = "macos")]
                                {
                                    use winit::platform::macos::ActiveEventLoopExtMacOS;
                                    event_loop
                                        .set_allows_automatic_window_tabbing(
                                            _enabled,
                                        );
                                }
                            }
                        },
                        _ => {
                            break;
                        }
                    },
                    task::Poll::Ready(_) => {
                        event_loop.exit();
                        break;
                    }
                };
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut runner = runner;
        let _ = event_loop.run_app(&mut runner);

        runner.error.map(Err).unwrap_or(Ok(()))
    }

    #[cfg(target_arch = "wasm32")]
    {
        use winit::platform::web::EventLoopExtWebSys;
        let _ = event_loop.spawn_app(runner);

        Ok(())
    }
}

#[derive(Debug)]
enum Event<Message: 'static> {
    WindowCreated {
        id: window::Id,
        window: Arc<winit::window::Window>,
        exit_on_close_request: bool,
        make_visible: bool,
        /// The system's theme now, if it says one (dizzy-spell patch).
        system_theme: Option<theme::Mode>,
        on_open: oneshot::Sender<window::Id>,
    },
    EventLoopAwakened(winit::event::Event<Message>),
    Exit,
}

#[derive(Debug)]
enum Control {
    ChangeFlow(winit::event_loop::ControlFlow),
    Exit,
    Crash(Error),
    CreateWindow {
        id: window::Id,
        settings: window::Settings,
        title: String,
        monitor: Option<winit::monitor::MonitorHandle>,
        on_open: oneshot::Sender<window::Id>,
        scale_factor: f32,
    },
    SetAutomaticWindowTabbing(bool),
}

async fn run_instance<P>(
    mut program: program::Instance<P>,
    mut runtime: Runtime<P::Executor, Proxy<P::Message>, Action<P::Message>>,
    mut proxy: Proxy<P::Message>,
    mut event_receiver: mpsc::UnboundedReceiver<Event<Action<P::Message>>>,
    mut control_sender: mpsc::UnboundedSender<Control>,
    display_handle: winit::event_loop::OwnedDisplayHandle,
    is_daemon: bool,
    graphics_settings: graphics::Settings,
    default_fonts: Vec<Cow<'static, [u8]>>,
    mut _system_theme: oneshot::Receiver<theme::Mode>,
) where
    P: Program + 'static,
    P::Theme: theme::Base,
{
    use winit::event;
    use winit::event_loop::ControlFlow;

    let mut window_manager = WindowManager::new();
    let mut is_window_opening = !is_daemon;

    let mut compositor = None;
    let mut events = Vec::new();
    let mut messages = Vec::new();
    let mut actions = 0;

    // Android: whether the activity's surface is gone (between `suspended` and `resumed`).
    // Drawing then fails, and making a new surface to recover panics (dizzy-spell patch).
    #[cfg(target_os = "android")]
    let mut surface_gone = false;

    // The user interfaces that are not built, as caches (dizzy-spell patch): a hidden window's,
    // until it shows again (`park`), and those of the windows that the last messages did not
    // change, until something needs them (`wake`).
    let mut parked = FxHashMap::default();
    let mut user_interfaces = ManuallyDrop::new(FxHashMap::default());
    let mut clipboard = Clipboard::unconnected();

    #[cfg(all(feature = "linux-theme-detection", target_os = "linux"))]
    let mut system_theme = {
        let to_mode = |color_scheme| match color_scheme {
            mundy::ColorScheme::NoPreference => theme::Mode::None,
            mundy::ColorScheme::Light => theme::Mode::Light,
            mundy::ColorScheme::Dark => theme::Mode::Dark,
        };

        runtime.run(
            mundy::Preferences::stream(mundy::Interest::ColorScheme)
                .map(move |preferences| {
                    Action::System(system::Action::NotifyTheme(to_mode(
                        preferences.color_scheme,
                    )))
                })
                .boxed(),
        );

        runtime
            .enter(|| {
                mundy::Preferences::once_blocking(
                    mundy::Interest::ColorScheme,
                    core::time::Duration::from_millis(200),
                )
            })
            .map(|preferences| to_mode(preferences.color_scheme))
            .unwrap_or_default()
    };

    #[cfg(not(all(feature = "linux-theme-detection", target_os = "linux")))]
    let mut system_theme =
        _system_theme.try_recv().ok().flatten().unwrap_or_default();

    log::info!("System theme: {system_theme:?}");

    'next_event: loop {
        // Empty the queue if possible
        let event = if let Ok(event) = event_receiver.try_next() {
            event
        } else {
            event_receiver.next().await
        };

        let Some(event) = event else {
            break;
        };

        match event {
            Event::WindowCreated {
                id,
                window,
                exit_on_close_request,
                make_visible,
                system_theme: theme_now,
                on_open,
            } => {
                if compositor.is_none() {
                    turn::starting();
                    let (compositor_sender, compositor_receiver) =
                        oneshot::channel();

                    let create_compositor = {
                        let window = window.clone();
                        let display_handle = display_handle.clone();
                        let proxy = proxy.clone();
                        let default_fonts = default_fonts.clone();

                        async move {
                            let shell = Shell::new(proxy.clone());

                            let mut compositor =
                                <P::Renderer as compositor::Default>::Compositor::new(
                                    graphics_settings,
                                    display_handle,
                                    window,
                                    shell,
                                ).await;

                            if let Ok(compositor) = &mut compositor {
                                for font in default_fonts {
                                    compositor.load_font(font.clone());
                                }
                            }

                            compositor_sender
                                .send(compositor)
                                .ok()
                                .expect("Send compositor");

                            // HACK! Send a proxy event on completion to trigger
                            // a runtime re-poll
                            // TODO: Send compositor through proxy (?)
                            {
                                let (sender, _receiver) = oneshot::channel();

                                proxy.send_action(Action::Window(
                                    runtime::window::Action::GetLatest(sender),
                                ));
                            }
                        }
                    };

                    #[cfg(target_arch = "wasm32")]
                    wasm_bindgen_futures::spawn_local(create_compositor);

                    #[cfg(not(target_arch = "wasm32"))]
                    runtime.block_on(create_compositor);

                    match compositor_receiver
                        .await
                        .expect("Wait for compositor")
                    {
                        Ok(new_compositor) => {
                            note_graphics(&new_compositor);
                            compositor = Some(new_compositor);
                        }
                        Err(error) => {
                            let _ = control_sender
                                .start_send(Control::Crash(error.into()));
                            continue;
                        }
                    }
                }

                // It may have changed while there was no window to be told. Upstream asked
                // the window, which on X11 and Wayland knows none and took back what the
                // desktop's portal had said (dizzy-spell patch).
                if let Some(now) = theme_now.filter(|now| *now != system_theme) {
                    system_theme = now;
                    runtime.broadcast(subscription::Event::SystemThemeChanged(now));
                }

                let is_first = window_manager.is_empty();
                let window = window_manager.insert(
                    id,
                    window,
                    &program,
                    compositor
                        .as_mut()
                        .expect("Compositor must be initialized"),
                    exit_on_close_request,
                    system_theme,
                );

                window.raw.set_theme(conversion::window_theme(
                    window.state.theme_mode(),
                ));

                debug::theme_changed(|| {
                    if is_first {
                        theme::Base::palette(window.state.theme())
                    } else {
                        None
                    }
                });

                let logical_size = window.state.logical_size();

                let _ = user_interfaces.insert(
                    id,
                    build_user_interface(
                        &program,
                        user_interface::Cache::default(),
                        &mut window.renderer,
                        logical_size,
                        id,
                    ),
                );

                // A window made with `visible: false` is still drawn, like upstream, until
                // the program hides it with `window::set_mode` (dizzy-spell patch, see
                // `park`): its first frames make its surface and renderer ready while
                // nobody waits, and the program says when that is done.
                if make_visible {
                    window.show();
                }

                events.push((
                    id,
                    core::Event::Window(window::Event::Opened {
                        position: window.position(),
                        size: window.logical_size(),
                    }),
                ));

                if clipboard.window_id().is_none() {
                    clipboard = Clipboard::connect(window.raw.clone());
                }

                let _ = on_open.send(id);
                is_window_opening = false;
            }
            Event::EventLoopAwakened(event) => {
                match event {
                    event::Event::NewEvents(event::StartCause::Init) => {
                        for (_id, window) in window_manager.iter_mut() {
                            window.redraw();
                        }
                    }
                    event::Event::NewEvents(
                        event::StartCause::ResumeTimeReached { .. },
                    ) => {
                        let now = Instant::now();

                        for (_id, window) in window_manager.iter_mut() {
                            if window.pace.due().is_some_and(|due| due <= now)
                            {
                                window.redraw();
                            }

                            if window.soon.is_some_and(|by| by <= now) {
                                window.soon = None;
                                window.redraw();
                            }

                            if let Some(redraw_at) = window.redraw_at
                                && redraw_at <= now
                            {
                                window.redraw();
                                window.redraw_at = None;
                            }
                        }

                        if let Some(redraw_at) = window_manager.redraw_at() {
                            let _ =
                                control_sender.start_send(Control::ChangeFlow(
                                    ControlFlow::WaitUntil(redraw_at),
                                ));
                        } else {
                            let _ = control_sender.start_send(
                                Control::ChangeFlow(ControlFlow::Wait),
                            );
                        }
                    }
                    event::Event::UserEvent(action) => {
                        run_action(
                            action,
                            &program,
                            &mut runtime,
                            &mut compositor,
                            &mut events,
                            &mut messages,
                            &mut clipboard,
                            &mut control_sender,
                            &mut user_interfaces,
                            &mut window_manager,
                            &mut parked,
                            &mut is_window_opening,
                            &mut system_theme,
                        );
                        actions += 1;
                    }
                    #[cfg(target_os = "android")]
                    event::Event::Suspended => {
                        surface_gone = true;
                        if let Some(compositor) = compositor.as_mut() {
                            for (_id, window) in window_manager.iter_mut() {
                                window.rest(compositor);
                            }
                        }
                    }
                    // The activity's new surface: each window draws on a new wgpu surface made
                    // on it, since the old one belonged to the window Android took away.
                    #[cfg(target_os = "android")]
                    event::Event::Resumed => {
                        surface_gone = false;
                        if let Some(compositor) = compositor.as_mut() {
                            for (_id, window) in window_manager.iter_mut() {
                                window.renew_surface(compositor);
                                window.redraw();
                            }
                        }
                    }
                    event::Event::WindowEvent {
                        window_id: id,
                        event: event::WindowEvent::RedrawRequested,
                        ..
                    } => {
                        #[cfg(target_os = "android")]
                        if surface_gone {
                            continue;
                        }

                        let Some(mut current_compositor) = compositor.as_mut()
                        else {
                            continue;
                        };

                        let Some((id, mut window)) =
                            window_manager.get_mut_alias(id)
                        else {
                            continue;
                        };

                        // A hidden window has no user interface to draw; it is drawn as it
                        // shows (dizzy-spell patch).
                        if window.hidden {
                            continue;
                        }

                        let physical_size = window.state.physical_size();
                        let mut logical_size = window.state.logical_size();

                        if physical_size.width == 0 || physical_size.height == 0
                        {
                            continue;
                        }

                        wake(
                            &program,
                            id,
                            window,
                            &mut user_interfaces,
                            &mut parked,
                        );

                        // Window was resized between redraws
                        if window.surface_version
                            != window.state.surface_version()
                        {
                            let ui = user_interfaces
                                .remove(&id)
                                .expect("Remove user interface");

                            let layout_span = debug::layout(id);
                            let layout_part = turn::part(turn::Part::Layout);
                            let _ = user_interfaces.insert(
                                id,
                                graphics::layout::pass(|| {
                                    ui.relayout(
                                        logical_size,
                                        &mut window.renderer,
                                    )
                                }),
                            );
                            layout_span.finish();
                            drop(layout_part);

                            current_compositor.configure_surface(
                                &mut window.surface,
                                physical_size.width,
                                physical_size.height,
                            );

                            window.surface_version =
                                window.state.surface_version();
                        }

                        let now = Instant::now();
                        window.begin_frame(
                            now,
                            graphics().is_some_and(|(backend, _)| {
                                backend == "tiny-skia"
                            }),
                        );

                        let redraw_event = core::Event::Window(
                            window::Event::RedrawRequested(now),
                        );

                        let cursor = window.state.cursor();

                        let mut interface = user_interfaces
                            .get_mut(&id)
                            .expect("Get user interface");

                        let interact_span = debug::interact(id);
                        let interact_part = turn::part(turn::Part::Input);
                        let mut redraw_count = 0;

                        let state = loop {
                            let message_count = messages.len();
                            let (state, _) = interface.update(
                                slice::from_ref(&redraw_event),
                                cursor,
                                &mut window.renderer,
                                &mut clipboard,
                                &mut messages,
                            );

                            if message_count == messages.len()
                                && !state.has_layout_changed()
                            {
                                break state;
                            }

                            if redraw_count >= 2 {
                                log::warn!(
                                    "More than 3 consecutive RedrawRequested events \
                                    produced layout invalidation"
                                );

                                break state;
                            }

                            redraw_count += 1;

                            if !messages.is_empty() {
                                let caches: FxHashMap<_, _> =
                                    ManuallyDrop::into_inner(user_interfaces)
                                        .into_iter()
                                        .map(|(id, interface)| {
                                            (id, interface.into_cache())
                                        })
                                        .collect();

                                let (actions, draws) = update(
                                    &mut program,
                                    &mut runtime,
                                    &mut messages,
                                );
                                // We are already redrawing this window
                                let draws = draws.and(Draws::These(vec![id]));

                                user_interfaces =
                                    ManuallyDrop::new(build_user_interfaces(
                                        &program,
                                        &mut window_manager,
                                        caches,
                                        &draws,
                                        &mut parked,
                                    ));

                                for action in actions {
                                    // Defer all window actions to avoid compositor
                                    // race conditions while redrawing
                                    if let Action::Window(_) = action {
                                        proxy.send_action(action);
                                        continue;
                                    }

                                    run_action(
                                        action,
                                        &program,
                                        &mut runtime,
                                        &mut compositor,
                                        &mut events,
                                        &mut messages,
                                        &mut clipboard,
                                        &mut control_sender,
                                        &mut user_interfaces,
                                        &mut window_manager,
                                        &mut parked,
                                        &mut is_window_opening,
                                        &mut system_theme,
                                    );
                                }

                                for (window_id, window) in
                                    window_manager.iter_mut()
                                {
                                    // We are already redrawing this window
                                    if window_id == id {
                                        let _ = said_soon(id);
                                        continue;
                                    }

                                    draws.ask(window_id, window);
                                }

                                let Some(next_compositor) = compositor.as_mut()
                                else {
                                    continue 'next_event;
                                };

                                current_compositor = next_compositor;
                                window = window_manager.get_mut(id).unwrap();

                                // Window scale factor changed during a redraw request
                                if logical_size != window.state.logical_size() {
                                    logical_size = window.state.logical_size();

                                    log::debug!(
                                        "Window scale factor changed during a redraw request"
                                    );

                                    let ui = user_interfaces
                                        .remove(&id)
                                        .expect("Remove user interface");

                                    let layout_span = debug::layout(id);
                                    let layout_part = turn::part(turn::Part::Layout);
                                    let _ = user_interfaces.insert(
                                        id,
                                        graphics::layout::pass(|| {
                                            ui.relayout(
                                                logical_size,
                                                &mut window.renderer,
                                            )
                                        }),
                                    );
                                    layout_span.finish();
                                    drop(layout_part);
                                }

                                interface =
                                    user_interfaces.get_mut(&id).unwrap();
                            }
                        };
                        interact_span.finish();
                        drop(interact_part);

                        let draw_span = debug::draw(id);
                        let draw_part = turn::part(turn::Part::Draw);
                        interface.draw(
                            &mut window.renderer,
                            window.state.theme(),
                            &renderer::Style {
                                text_color: window.state.text_color(),
                            },
                            cursor,
                        );
                        draw_span.finish();
                        drop(draw_part);

                        // The screen reader's view of what was drawn (a11y.rs).
                        {
                            let scale = window.state.scale_factor();
                            let renderer = &window.renderer;
                            a11y::read(id, logical_size, scale, &mut |operation| {
                                interface.operate(renderer, operation);
                            });
                        }

                        if let user_interface::State::Updated {
                            redraw_request,
                            input_method,
                            mouse_interaction,
                            ..
                        } = state
                        {
                            window.request_redraw(redraw_request);
                            window.request_input_method(input_method);
                            window.update_mouse(mouse_interaction);
                        }

                        runtime.broadcast(subscription::Event::Interaction {
                            window: id,
                            event: redraw_event,
                            status: core::event::Status::Ignored,
                        });

                        window.draw_preedit();

                        let present_span = debug::present(id);
                        let present_part = turn::part(turn::Part::Present);
                        let presented = current_compositor.present(
                            &mut window.renderer,
                            &mut window.surface,
                            window.state.viewport(),
                            window.state.background_color(),
                            || window.raw.pre_present_notify(),
                        );
                        window.presented(presented.is_ok());

                        match presented {
                            Ok(()) => {
                                present_span.finish();
                                drop(present_part);
                            }
                            Err(error) => match error {
                                // Upstream ended the program with both (dizzy-spell patch).
                                compositor::SurfaceError::DeviceLost
                                | compositor::SurfaceError::OutOfMemory => {
                                    present_span.finish();
                                    drop(present_part);

                                    log::warn!(
                                        "{error}; starting it again"
                                    );

                                    let restarted =
                                        runtime.block_on(restart_graphics(
                                            &mut compositor,
                                            &mut window_manager,
                                            graphics_settings,
                                            display_handle.clone(),
                                            Shell::new(proxy.clone()),
                                        ));

                                    if let Err(error) = restarted {
                                        let _ = control_sender.start_send(
                                            Control::Crash(error.into()),
                                        );
                                    }
                                }
                                compositor::SurfaceError::Outdated
                                | compositor::SurfaceError::Lost => {
                                    present_span.finish();
                                    drop(present_part);

                                    // Reconfigure surface and try redrawing
                                    if error == compositor::SurfaceError::Lost {
                                        window
                                            .renew_surface(current_compositor);
                                    } else {
                                        let physical_size =
                                            window.state.physical_size();

                                        current_compositor.configure_surface(
                                            &mut window.surface,
                                            physical_size.width,
                                            physical_size.height,
                                        );
                                    }

                                    window.raw.request_redraw();
                                }
                                _ => {
                                    present_span.finish();
                                    drop(present_part);

                                    log::error!(
                                        "Error {error:?} when \
                                        presenting surface."
                                    );

                                    // Try rendering all windows again, in a while: at once,
                                    // as upstream did, an error that stays keeps a processor
                                    // busy for as long (dizzy-spell patch).
                                    let retry = window::RedrawRequest::At(
                                        Instant::now()
                                            + Duration::from_millis(100),
                                    );

                                    for (_id, window) in
                                        window_manager.iter_mut()
                                    {
                                        window.request_redraw(retry);
                                    }
                                }
                            },
                        }
                    }
                    event::Event::WindowEvent {
                        event: window_event,
                        window_id,
                    } => {
                        if !is_daemon
                            && matches!(
                                window_event,
                                winit::event::WindowEvent::Destroyed
                            )
                            && !is_window_opening
                            && window_manager.is_empty()
                        {
                            control_sender
                                .start_send(Control::Exit)
                                .expect("Send control action");

                            continue;
                        }

                        let Some((id, window)) =
                            window_manager.get_mut_alias(window_id)
                        else {
                            continue;
                        };

                        match window_event {
                            winit::event::WindowEvent::Resized(_) => {
                                window.uncloak_minimized();
                                window.redraw();
                            }
                            winit::event::WindowEvent::ThemeChanged(theme) => {
                                let mode = conversion::theme_mode(theme);

                                if mode != system_theme {
                                    system_theme = mode;

                                    runtime.broadcast(
                                        subscription::Event::SystemThemeChanged(
                                            mode,
                                        ),
                                    );
                                }
                            }
                            _ => {}
                        }

                        if matches!(
                            window_event,
                            winit::event::WindowEvent::CloseRequested
                        ) && window.exit_on_close_request
                        {
                            run_action(
                                Action::Window(runtime::window::Action::Close(
                                    id,
                                )),
                                &program,
                                &mut runtime,
                                &mut compositor,
                                &mut events,
                                &mut messages,
                                &mut clipboard,
                                &mut control_sender,
                                &mut user_interfaces,
                                &mut window_manager,
                                &mut parked,
                                &mut is_window_opening,
                                &mut system_theme,
                            );
                        } else {
                            window.state.update(
                                &program,
                                &window.raw,
                                &window_event,
                            );

                            if let Some(event) = conversion::window_event(
                                window_event,
                                window.state.scale_factor(),
                                window.state.modifiers(),
                            ) {
                                events.push((id, event));
                            }
                        }
                    }
                    event::Event::AboutToWait => {
                        if actions > 0 {
                            proxy.free_slots(actions);
                            actions = 0;
                        }

                        // What a screen reader asked for, as the window's own finger
                        // and wheel events (a11y.rs).
                        for (id, input) in a11y::take() {
                            let Some(window) = window_manager.get_mut(id)
                            else {
                                continue;
                            };
                            let scale = window.state.scale_factor();
                            for event in a11y::window_events(input, scale) {
                                window.state.update(
                                    &program,
                                    &window.raw,
                                    &event,
                                );
                                if let Some(event) = conversion::window_event(
                                    event,
                                    window.state.scale_factor(),
                                    window.state.modifiers(),
                                ) {
                                    events.push((id, event));
                                }
                            }
                        }

                        if events.is_empty()
                            && messages.is_empty()
                            && window_manager.is_idle()
                        {
                            continue;
                        }

                        // The windows whose interface must be built again.
                        let mut uis_stale = vec![];

                        for (id, window) in window_manager.iter_mut() {
                            // A hidden window's events (moves, resizes) still reach the
                            // subscriptions below, but not its widgets: it has none built.
                            if window.hidden {
                                continue;
                            }

                            let interact_span = debug::interact(id);
                            let interact_part = turn::part(turn::Part::Input);
                            let mut window_events = vec![];

                            events.retain(|(window_id, event)| {
                                if *window_id == id {
                                    window_events.push(event.clone());
                                    false
                                } else {
                                    true
                                }
                            });

                            if window_events.is_empty()
                                && (messages.is_empty()
                                    || !user_interfaces.contains_key(&id))
                            {
                                continue;
                            }

                            wake(
                                &program,
                                id,
                                window,
                                &mut user_interfaces,
                                &mut parked,
                            );

                            // Its interface was built again since its last frame. Widgets
                            // learn in a frame what they last showed (a button, whether the
                            // pointer was over it), and until then ask for none as it changes.
                            // They are told of one here, with the pointer where it was then;
                            // nothing changed, so none is drawn unless one of them asks.
                            if window.undrawn
                                && window_events.iter().any(|e| {
                                    !matches!(e, core::Event::Keyboard(_))
                                })
                            {
                                window.undrawn = false;
                                let (state, _) = user_interfaces
                                    .get_mut(&id)
                                    .expect("Get user interface")
                                    .update(
                                        &[core::Event::Window(
                                            window::Event::RedrawRequested(
                                                Instant::now(),
                                            ),
                                        )],
                                        window.drawn_with,
                                        &mut window.renderer,
                                        &mut clipboard,
                                        &mut messages,
                                    );

                                if state.has_layout_changed() {
                                    window.redraw();
                                }

                                match state {
                                    user_interface::State::Updated {
                                        redraw_request,
                                        ..
                                    } => window.request_redraw(redraw_request),
                                    user_interface::State::Outdated => {
                                        uis_stale.push(id);
                                    }
                                }
                            }

                            let (ui_state, statuses) = user_interfaces
                                .get_mut(&id)
                                .expect("Get user interface")
                                .update(
                                    &window_events,
                                    window.state.cursor(),
                                    &mut window.renderer,
                                    &mut clipboard,
                                    &mut messages,
                                );

                            #[cfg(feature = "unconditional-rendering")]
                            window.request_redraw(
                                window::RedrawRequest::NextFrame,
                            );

                            match ui_state {
                                user_interface::State::Updated {
                                    redraw_request: _redraw_request,
                                    mouse_interaction,
                                    ..
                                } => {
                                    window.update_mouse(mouse_interaction);

                                    #[cfg(not(
                                        feature = "unconditional-rendering"
                                    ))]
                                    window.request_redraw(_redraw_request);
                                }
                                user_interface::State::Outdated => {
                                    uis_stale.push(id);
                                }
                            }

                            for (event, status) in window_events
                                .into_iter()
                                .zip(statuses.into_iter())
                            {
                                runtime.broadcast(
                                    subscription::Event::Interaction {
                                        window: id,
                                        event,
                                        status,
                                    },
                                );
                            }

                            interact_span.finish();
                            drop(interact_part);
                        }

                        for (id, event) in events.drain(..) {
                            runtime.broadcast(
                                subscription::Event::Interaction {
                                    window: id,
                                    event,
                                    status: core::event::Status::Ignored,
                                },
                            );
                        }

                        if !messages.is_empty() || !uis_stale.is_empty() {
                            let cached_interfaces: FxHashMap<_, _> =
                                ManuallyDrop::into_inner(user_interfaces)
                                    .into_iter()
                                    .map(|(id, ui)| (id, ui.into_cache()))
                                    .collect();

                            // Every shown window: one hidden is drawn as it shows. Or only
                            // those named by messages that all said what they change (`only`,
                            // `unchanged`), with those whose interface was stale.
                            let (actions, draws) = update(
                                &mut program,
                                &mut runtime,
                                &mut messages,
                            );
                            let draws = draws.and(Draws::These(uis_stale));

                            user_interfaces =
                                ManuallyDrop::new(build_user_interfaces(
                                    &program,
                                    &mut window_manager,
                                    cached_interfaces,
                                    &draws,
                                    &mut parked,
                                ));

                            for action in actions {
                                run_action(
                                    action,
                                    &program,
                                    &mut runtime,
                                    &mut compositor,
                                    &mut events,
                                    &mut messages,
                                    &mut clipboard,
                                    &mut control_sender,
                                    &mut user_interfaces,
                                    &mut window_manager,
                                    &mut parked,
                                    &mut is_window_opening,
                                    &mut system_theme,
                                );
                            }

                            for (id, window) in window_manager.iter_mut() {
                                draws.ask(id, window);
                            }
                        }

                        if let Some(redraw_at) = window_manager.redraw_at() {
                            let _ =
                                control_sender.start_send(Control::ChangeFlow(
                                    ControlFlow::WaitUntil(redraw_at),
                                ));
                        } else {
                            let _ = control_sender.start_send(
                                Control::ChangeFlow(ControlFlow::Wait),
                            );
                        }
                    }
                    _ => {}
                }
            }
            Event::Exit => break,
        }
    }

    let _ = ManuallyDrop::into_inner(user_interfaces);
}

/// Builds a window's [`UserInterface`] for the [`Program`].
fn build_user_interface<'a, P: Program>(
    program: &'a program::Instance<P>,
    cache: user_interface::Cache,
    renderer: &mut P::Renderer,
    size: Size,
    id: window::Id,
) -> UserInterface<'a, P::Message, P::Theme, P::Renderer>
where
    P::Theme: theme::Base,
{
    let view_span = debug::view(id);
    let view_part = turn::part(turn::Part::View);
    let view = program.view(id);
    view_span.finish();
    drop(view_part);

    let layout_span = debug::layout(id);
    let layout_part = turn::part(turn::Part::Layout);
    // The renderer lets go of the pictures the window no longer has (dizzy-spell patch).
    let user_interface = graphics::layout::pass(|| {
        UserInterface::build(view, size, cache, renderer)
    });
    layout_span.finish();
    drop(layout_part);

    user_interface
}

fn update<P: Program, E: Executor>(
    program: &mut program::Instance<P>,
    runtime: &mut Runtime<E, Proxy<P::Message>, Action<P::Message>>,
    messages: &mut Vec<P::Message>,
) -> (Vec<Action<P::Message>>, Draws)
where
    P::Theme: theme::Base,
{
    use futures::futures;

    let _part = turn::part(turn::Part::Update);
    let mut actions = Vec::new();
    // With no message (an interface was stale) nothing changes.
    let mut draws = Draws::These(Vec::new());

    for message in messages.drain(..) {
        let _ = said();
        let task = runtime.enter(|| program.update(message));
        draws = draws.and(said());

        if let Some(mut stream) = runtime::task::into_stream(task) {
            let waker = futures::task::noop_waker_ref();
            let mut context = futures::task::Context::from_waker(waker);

            // Run immediately available actions synchronously (e.g. widget operations)
            loop {
                match runtime.enter(|| stream.poll_next_unpin(&mut context)) {
                    futures::task::Poll::Ready(Some(action)) => {
                        actions.push(action);
                    }
                    futures::task::Poll::Ready(None) => {
                        break;
                    }
                    futures::task::Poll::Pending => {
                        runtime.run(stream);
                        break;
                    }
                }
            }
        }
    }

    let subscription = runtime.enter(|| program.subscription());
    let recipes = subscription::into_recipes(subscription.map(Action::Output));

    runtime.track(recipes);

    (actions, draws)
}

fn run_action<'a, P, C>(
    action: Action<P::Message>,
    program: &'a program::Instance<P>,
    runtime: &mut Runtime<P::Executor, Proxy<P::Message>, Action<P::Message>>,
    compositor: &mut Option<C>,
    events: &mut Vec<(window::Id, core::Event)>,
    messages: &mut Vec<P::Message>,
    clipboard: &mut Clipboard,
    control_sender: &mut mpsc::UnboundedSender<Control>,
    interfaces: &mut FxHashMap<
        window::Id,
        UserInterface<'a, P::Message, P::Theme, P::Renderer>,
    >,
    window_manager: &mut WindowManager<P, C>,
    parked: &mut FxHashMap<window::Id, user_interface::Cache>,
    is_window_opening: &mut bool,
    system_theme: &mut theme::Mode,
) where
    P: Program,
    C: Compositor<Renderer = P::Renderer> + 'static,
    P::Theme: theme::Base,
{
    use crate::runtime::clipboard;
    use crate::runtime::window;

    match action {
        Action::Output(message) => {
            messages.push(message);
        }
        Action::Clipboard(action) => match action {
            clipboard::Action::Read { target, channel } => {
                let _ = channel.send(clipboard.read(target));
            }
            clipboard::Action::Write { target, contents } => {
                clipboard.write(target, contents);
            }
        },
        Action::Window(action) => match action {
            window::Action::Open(id, settings, channel) => {
                let monitor = window_manager.last_monitor();

                control_sender
                    .start_send(Control::CreateWindow {
                        id,
                        settings,
                        title: program.title(id),
                        scale_factor: program.scale_factor(id),
                        monitor,
                        on_open: channel,
                    })
                    .expect("Send control action");

                *is_window_opening = true;
            }
            window::Action::Close(id) => {
                let _ = parked.remove(&id);
                let _ = interfaces.remove(&id);

                if let Some(window) = window_manager.remove(id) {
                    // The system's window goes with its last handle, and a graphics driver that
                    // hung may hold one for good (dizzy-spell patch, see iced_wgpu's `Rules`):
                    // closed must not mean still on screen.
                    window.raw.set_visible(false);

                    if clipboard.window_id() == Some(window.raw.id()) {
                        *clipboard = window_manager
                            .first()
                            .map(|window| window.raw.clone())
                            .map(Clipboard::connect)
                            .unwrap_or_else(Clipboard::unconnected);
                    }

                    events.push((
                        id,
                        core::Event::Window(core::window::Event::Closed),
                    ));
                }

                if window_manager.is_empty() {
                    *compositor = None;
                }
            }
            window::Action::GetOldest(channel) => {
                let id =
                    window_manager.iter_mut().next().map(|(id, _window)| id);

                let _ = channel.send(id);
            }
            window::Action::GetLatest(channel) => {
                let id =
                    window_manager.iter_mut().last().map(|(id, _window)| id);

                let _ = channel.send(id);
            }
            window::Action::Drag(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.drag_window();
                }
            }
            window::Action::DragResize(id, direction) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.drag_resize_window(
                        conversion::resize_direction(direction),
                    );
                }
            }
            window::Action::Resize(id, size) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.request_inner_size(
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(
                            window.state.scale_factor(),
                        )),
                    );
                }
            }
            window::Action::SetMinSize(id, size) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_min_inner_size(size.map(|size| {
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(
                            window.state.scale_factor(),
                        ))
                    }));
                }
            }
            window::Action::SetMaxSize(id, size) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_max_inner_size(size.map(|size| {
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(
                            window.state.scale_factor(),
                        ))
                    }));
                }
            }
            window::Action::SetResizeIncrements(id, increments) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_resize_increments(increments.map(|size| {
                        winit::dpi::LogicalSize {
                            width: size.width,
                            height: size.height,
                        }
                        .to_physical::<f32>(f64::from(
                            window.state.scale_factor(),
                        ))
                    }));
                }
            }
            window::Action::SetResizable(id, resizable) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_resizable(resizable);
                }
            }
            window::Action::GetSize(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let size = window.logical_size();
                    let _ = channel.send(Size::new(size.width, size.height));
                }
            }
            window::Action::GetMaximized(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = channel.send(window.raw.is_maximized());
                }
            }
            window::Action::Maximize(id, maximized) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_maximized(maximized);
                }
            }
            window::Action::GetMinimized(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = channel.send(window.raw.is_minimized());
                }
            }
            window::Action::Minimize(id, minimized) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_minimized(minimized);
                }
            }
            window::Action::GetPosition(id, channel) => {
                if let Some(window) = window_manager.get(id) {
                    let position = window
                        .raw
                        .outer_position()
                        .map(|position| {
                            let position = position
                                .to_logical::<f32>(window.raw.scale_factor());

                            Point::new(position.x, position.y)
                        })
                        .ok();

                    let _ = channel.send(position);
                }
            }
            window::Action::GetScaleFactor(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let scale_factor = window.raw.scale_factor();

                    let _ = channel.send(scale_factor as f32);
                }
            }
            window::Action::Move(id, position) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_outer_position(
                        winit::dpi::LogicalPosition {
                            x: position.x,
                            y: position.y,
                        },
                    );
                }
            }
            window::Action::SetMode(id, mode) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let visible = conversion::visible(mode);

                    // Built before it maps, so that its first frame can follow at once.
                    if visible && window.hidden {
                        unpark(program, id, window, interfaces, parked);
                    }

                    if visible {
                        window.show();
                    } else {
                        window.raw.set_visible(false);
                    }
                    window.raw.set_fullscreen(conversion::fullscreen(
                        window.raw.current_monitor(),
                        mode,
                    ));

                    if !visible && !window.hidden {
                        park(id, window, interfaces, parked);
                    }
                }
            }
            window::Action::SetIcon(id, icon) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_window_icon(conversion::icon(icon));
                }
            }
            window::Action::GetMode(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let mode = if window.raw.is_visible().unwrap_or(true) {
                        conversion::mode(window.raw.fullscreen())
                    } else {
                        core::window::Mode::Hidden
                    };

                    let _ = channel.send(mode);
                }
            }
            window::Action::ToggleMaximize(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_maximized(!window.raw.is_maximized());
                }
            }
            window::Action::ToggleDecorations(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.set_decorations(!window.raw.is_decorated());
                }
            }
            window::Action::RequestUserAttention(id, attention_type) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.request_user_attention(
                        attention_type.map(conversion::user_attention),
                    );
                }
            }
            window::Action::GainFocus(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window.raw.focus_window();
                }
            }
            window::Action::SetLevel(id, level) => {
                if let Some(window) = window_manager.get_mut(id) {
                    window
                        .raw
                        .set_window_level(conversion::window_level(level));
                }
            }
            window::Action::ShowSystemMenu(id) => {
                if let Some(window) = window_manager.get_mut(id)
                    && let mouse::Cursor::Available(point) =
                        window.state.cursor()
                {
                    window.raw.show_window_menu(winit::dpi::LogicalPosition {
                        x: point.x,
                        y: point.y,
                    });
                }
            }
            window::Action::GetRawId(id, channel) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = channel.send(window.raw.id().into());
                }
            }
            window::Action::Run(id, f) => {
                if let Some(window) = window_manager.get_mut(id) {
                    f(window);
                }
            }
            window::Action::Screenshot(id, channel) => {
                if let Some(window) = window_manager.get_mut(id)
                    && let Some(compositor) = compositor
                {
                    let bytes = compositor.screenshot(
                        &mut window.renderer,
                        window.state.viewport(),
                        window.state.background_color(),
                    );

                    let _ = channel.send(core::window::Screenshot::new(
                        bytes,
                        window.state.physical_size(),
                        window.state.scale_factor(),
                    ));
                }
            }
            window::Action::EnableMousePassthrough(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.set_cursor_hittest(false);
                }
            }
            window::Action::DisableMousePassthrough(id) => {
                if let Some(window) = window_manager.get_mut(id) {
                    let _ = window.raw.set_cursor_hittest(true);
                }
            }
            window::Action::GetMonitorSize(id, channel) => {
                if let Some(window) = window_manager.get(id) {
                    let size = window.raw.current_monitor().map(|monitor| {
                        let scale = window.state.scale_factor();
                        let size = monitor.size().to_logical(f64::from(scale));

                        Size::new(size.width, size.height)
                    });

                    let _ = channel.send(size);
                }
            }
            window::Action::SetAllowAutomaticTabbing(enabled) => {
                control_sender
                    .start_send(Control::SetAutomaticWindowTabbing(enabled))
                    .expect("Send control action");
            }
            window::Action::RedrawAll => {
                for (_id, window) in window_manager.iter_mut() {
                    window.redraw();
                }
            }
            window::Action::RelayoutAll => {
                for (id, window) in window_manager.iter_mut() {
                    if let Some(ui) = interfaces.remove(&id) {
                        let _ = interfaces.insert(
                            id,
                            graphics::layout::pass(|| {
                                ui.relayout(
                                    window.state.logical_size(),
                                    &mut window.renderer,
                                )
                            }),
                        );
                    }

                    window.redraw();
                }
            }
        },
        Action::System(action) => match action {
            system::Action::GetInformation(_channel) => {
                #[cfg(feature = "sysinfo")]
                {
                    if let Some(compositor) = compositor {
                        let graphics_info = compositor.information();

                        let _ = std::thread::spawn(move || {
                            let information = system_information(graphics_info);

                            let _ = _channel.send(information);
                        });
                    }
                }
            }
            system::Action::GetTheme(channel) => {
                let _ = channel.send(*system_theme);
            }
            system::Action::NotifyTheme(mode) => {
                if mode != *system_theme {
                    *system_theme = mode;

                    runtime.broadcast(subscription::Event::SystemThemeChanged(
                        mode,
                    ));
                }

                let Some(theme) = conversion::window_theme(mode) else {
                    return;
                };

                for (_id, window) in window_manager.iter_mut() {
                    window.state.update(
                        program,
                        &window.raw,
                        &winit::event::WindowEvent::ThemeChanged(theme),
                    );
                }
            }
        },
        Action::Widget(operation) => {
            // It reaches the widgets of every window: one that focuses a field takes the focus
            // from another window's (dizzy-spell patch).
            for (id, window) in window_manager.iter_mut() {
                wake(program, id, window, interfaces, parked);
                window.redraw();
            }

            let mut current_operation = Some(operation);

            while let Some(mut operation) = current_operation.take() {
                for (id, ui) in interfaces.iter_mut() {
                    if let Some(window) = window_manager.get_mut(*id) {
                        ui.operate(&window.renderer, operation.as_mut());
                    }
                }

                match operation.finish() {
                    operation::Outcome::None => {}
                    operation::Outcome::Some(()) => {}
                    operation::Outcome::Chain(next) => {
                        current_operation = Some(next);
                    }
                }
            }
        }
        Action::Image(action) => match action {
            image::Action::Allocate(handle, sender) => {
                use core::Renderer as _;

                // TODO: Shared image cache in compositor
                if let Some((_id, window)) = window_manager.iter_mut().next() {
                    window.renderer.allocate_image(
                        &handle,
                        move |allocation| {
                            let _ = sender.send(allocation);
                        },
                    );
                }
            }
        },
        Action::LoadFont { bytes, channel } => {
            if let Some(compositor) = compositor {
                // TODO: Error handling (?)
                compositor.load_font(bytes.clone());

                let _ = channel.send(Ok(()));
            }
        }
        Action::Reload => {
            for (id, window) in window_manager.iter_mut() {
                let Some(ui) = interfaces.remove(&id) else {
                    continue;
                };

                let cache = ui.into_cache();
                let size = window.logical_size();

                let _ = interfaces.insert(
                    id,
                    build_user_interface(
                        program,
                        cache,
                        &mut window.renderer,
                        size,
                        id,
                    ),
                );

                window.redraw();
            }
        }
        Action::Exit => {
            control_sender
                .start_send(Control::Exit)
                .expect("Send control action");
        }
    }
}

/// Makes a compositor anew, after the graphics card was lost, and each window's surface and
/// renderer on it (dizzy-spell patch). It is the software renderer if the card does not start
/// again, as at the program's start. If that fails too, the windows are gone, and the program
/// is to end.
///
/// First goes all that was made on the lost device: the compositor, and every window's
/// surface and renderer with its upload thread. Direct3D 12 has one device for a card in a
/// process, and makes no other until the last hold on it is gone: wgpu would pass over the
/// card, for another or for none. Android has one surface for a window. And they may hold what
/// little memory there is.
///
/// The windows' interfaces stay as they are: what they keep is laid-out text and pictures'
/// pixels, which every renderer takes, and nothing of the old one's.
async fn restart_graphics<P, C>(
    compositor: &mut Option<C>,
    window_manager: &mut WindowManager<P, C>,
    settings: graphics::Settings,
    display: winit::event_loop::OwnedDisplayHandle,
    shell: Shell,
) -> Result<(), graphics::Error>
where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    for (_id, window) in window_manager.iter_mut() {
        window.release();
    }
    *compositor = None;

    let Some(raw) = window_manager.first().map(|window| window.raw.clone())
    else {
        // The next window makes it.
        return Ok(());
    };

    let mut new = match C::new(settings, display, raw, shell).await {
        Ok(new) => new,
        Err(error) => {
            *window_manager = WindowManager::new();
            return Err(error);
        }
    };
    note_graphics(&new);

    for (_id, window) in window_manager.iter_mut() {
        window.renew(&mut new);
        window.redraw();
    }

    *compositor = Some(new);
    Ok(())
}

/// Put a window that hides away: its user interface becomes a cache, which keeps its
/// widgets' state (focus, scroll offsets) without building its view after every message, and
/// it asks for no frames (dizzy-spell patch). Upstream built and drew hidden windows like
/// shown ones, and on X11 a hidden window's frames were half of all frames drawn.
///
/// While hidden, widget operations do not reach it; a program that wants one to apply (focus,
/// scroll) runs it after showing the window.
fn park<'a, P, C>(
    id: window::Id,
    window: &mut crate::window::Window<P, C>,
    interfaces: &mut FxHashMap<
        window::Id,
        UserInterface<'a, P::Message, P::Theme, P::Renderer>,
    >,
    parked: &mut FxHashMap<window::Id, user_interface::Cache>,
) where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    window.hidden = true;
    window.redraw_at = None;
    window.soon = None;
    window.pace = Default::default();

    if let Some(ui) = interfaces.remove(&id) {
        let _ = parked.insert(id, ui.into_cache());
    }

    // It lets go of the pictures it showed: a document's pages are 5 MB each, and a hidden
    // window may stay so for days.
    core::Renderer::reset(&mut *window.renderer, core::Rectangle::default());
}

/// Bring back a window that shows again: its view is built from what the program holds now
/// and a frame is asked for, so its first frame shown is current (dizzy-spell patch). Until
/// that frame, the window system shows what the window last drew while it was shown.
fn unpark<'a, P, C>(
    program: &'a program::Instance<P>,
    id: window::Id,
    window: &mut crate::window::Window<P, C>,
    interfaces: &mut FxHashMap<
        window::Id,
        UserInterface<'a, P::Message, P::Theme, P::Renderer>,
    >,
    parked: &mut FxHashMap<window::Id, user_interface::Cache>,
) where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    window.hidden = false;
    window.state.synchronize(program, id, &window.raw);

    let cache = parked.remove(&id).unwrap_or_default();
    let _ = interfaces.insert(
        id,
        build_user_interface(
            program,
            cache,
            &mut window.renderer,
            window.state.logical_size(),
            id,
        ),
    );

    window.redraw();
}

/// Build a shown window's user interface, if messages that did not change the window left it a
/// cache ([`build_user_interfaces`]): before it is drawn, and before it takes an event or an
/// operation (dizzy-spell patch).
fn wake<'a, P, C>(
    program: &'a program::Instance<P>,
    id: window::Id,
    window: &mut crate::window::Window<P, C>,
    interfaces: &mut FxHashMap<
        window::Id,
        UserInterface<'a, P::Message, P::Theme, P::Renderer>,
    >,
    parked: &mut FxHashMap<window::Id, user_interface::Cache>,
) where
    P: Program,
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    if window.hidden {
        return;
    }

    if let Some(cache) = parked.remove(&id) {
        window.state.synchronize(program, id, &window.raw);

        let _ = interfaces.insert(
            id,
            build_user_interface(
                program,
                cache,
                &mut window.renderer,
                window.state.logical_size(),
                id,
            ),
        );
    }
}

/// Build the user interface for every window that `draws` holds. The others' stay caches, in
/// `parked`, until something needs them ([`wake`]; dizzy-spell patch): upstream built every
/// window's after every message, so that typing in one also built what the others show.
pub fn build_user_interfaces<'a, P: Program, C>(
    program: &'a program::Instance<P>,
    window_manager: &mut WindowManager<P, C>,
    mut cached_user_interfaces: FxHashMap<window::Id, user_interface::Cache>,
    draws: &Draws,
    parked: &mut FxHashMap<window::Id, user_interface::Cache>,
) -> FxHashMap<window::Id, UserInterface<'a, P::Message, P::Theme, P::Renderer>>
where
    C: Compositor<Renderer = P::Renderer>,
    P::Theme: theme::Base,
{
    for (id, window) in window_manager.iter_mut() {
        if draws.holds(id) {
            window.state.synchronize(program, id, &window.raw);
        }
    }

    debug::theme_changed(|| {
        window_manager
            .first()
            .and_then(|window| theme::Base::palette(window.state.theme()))
    });

    cached_user_interfaces
        .drain()
        .filter_map(|(id, cache)| {
            let window = window_manager.get_mut(id)?;

            if !draws.holds(id) {
                let _ = parked.insert(id, cache);
                return None;
            }

            Some((
                id,
                build_user_interface(
                    program,
                    cache,
                    &mut window.renderer,
                    window.state.logical_size(),
                    id,
                ),
            ))
        })
        .collect()
}

/// Returns true if the provided event should cause a [`Program`] to
/// exit.
pub fn user_force_quit(
    event: &winit::event::WindowEvent,
    _modifiers: winit::keyboard::ModifiersState,
) -> bool {
    match event {
        #[cfg(target_os = "macos")]
        winit::event::WindowEvent::KeyboardInput {
            event:
                winit::event::KeyEvent {
                    logical_key: winit::keyboard::Key::Character(c),
                    state: winit::event::ElementState::Pressed,
                    ..
                },
            ..
        } if c == "q" && _modifiers.super_key() => true,
        _ => false,
    }
}

#[cfg(feature = "sysinfo")]
fn system_information(
    graphics: compositor::Information,
) -> system::Information {
    use sysinfo::{Process, System};

    let mut system = System::new_all();
    system.refresh_all();

    let cpu_brand = system
        .cpus()
        .first()
        .map(|cpu| cpu.brand().to_string())
        .unwrap_or_default();

    let memory_used = sysinfo::get_current_pid()
        .and_then(|pid| system.process(pid).ok_or("Process not found"))
        .map(Process::memory)
        .ok();

    system::Information {
        system_name: System::name(),
        system_kernel: System::kernel_version(),
        system_version: System::long_os_version(),
        system_short_version: System::os_version(),
        cpu_brand,
        cpu_cores: system.physical_core_count(),
        memory_total: system.total_memory(),
        memory_used,
        graphics_adapter: graphics.adapter,
        graphics_backend: graphics.backend,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_changes_every_window_unless_it_says_otherwise() {
        let (a, b) = (window::Id::unique(), window::Id::unique());
        assert_eq!(said(), Draws::All);
        unchanged();
        assert_eq!(said(), Draws::These(vec![]));
        assert_eq!(said(), Draws::All, "said of the message before");
        only(a);
        unchanged();
        only(b);
        assert_eq!(said(), Draws::These(vec![a, b]));
        only(a);
        every();
        unchanged();
        assert_eq!(said(), Draws::All);
    }

    /// One that says twice that it changes nothing does not speak for another of its batch.
    #[test]
    fn what_a_batch_changes_is_what_each_message_changes() {
        let a = window::Id::unique();
        let batch = |messages: &[fn()]| {
            let none = Draws::These(Vec::new());
            messages.iter().fold(none, |draws, message| {
                message();
                draws.and(said())
            })
        };
        let same: fn() = || {
            unchanged();
            unchanged();
        };
        let quiet: fn() = || {};
        assert_eq!(batch(&[same, quiet]), Draws::All);
        assert_eq!(batch(&[quiet, same]), Draws::All);
        let none = batch(&[same, same]);
        assert!(none == batch(&[]) && !none.holds(a));
        assert!(none.and(Draws::These(vec![a])).holds(a));
    }

    /// The window is drawn by the first time said of it, and no other window is.
    #[test]
    fn a_change_that_waits_is_said_of_one_window_until_it_is_asked_for() {
        let (a, b) = (window::Id::unique(), window::Id::unique());
        let _ = said();
        soon(a, Duration::from_secs(9));
        soon(a, Duration::from_secs(1));

        assert_eq!(said(), Draws::These(Vec::new()));
        assert_eq!(said_soon(b), None);
        assert!(
            said_soon(a).is_some_and(|by| by < Instant::now() + Duration::from_secs(2))
        );
        assert_eq!(said_soon(a), None);
    }
}
