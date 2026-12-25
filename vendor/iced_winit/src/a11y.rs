//! A way in for a screen reader (TalkBack, Narrator, Orca), which iced 0.14 does not have.
//!
//! After each frame a window draws, the app's [`Reader`] may run a widget operation over it:
//! what texts, fields and lists the window shows, and where. What the screen reader asks
//! back (activate this, scroll that) comes in as an [`Input`], and reaches the window as a
//! finger or a wheel would, so every widget answers it without knowing a screen reader is
//! there. Nothing runs until the app sets a reader.

use crate::core::widget::Operation;
use crate::core::{Point, Size, window};

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

/// What the app does after each frame: read the window by running an operation over it.
/// All of it runs on the window's thread.
pub trait Reader {
    /// `raw` was made as `window`, and is not shown yet: the desktop's accessibility can only
    /// be hooked to a window before it is.
    fn made(
        &mut self,
        _window: window::Id,
        _raw: &Arc<Window>,
        _event_loop: &ActiveEventLoop,
    ) {
    }

    /// `event` came for a window, and has not reached it yet.
    fn event(&mut self, _window: WindowId, _event: &WindowEvent) {}

    /// `window` was drawn at `size` (logical pixels) with `scale` physical pixels to one;
    /// `operate` runs an operation over its widgets, if the reader wants to.
    fn read(
        &mut self,
        window: window::Id,
        size: Size,
        scale: f32,
        operate: &mut dyn FnMut(&mut dyn Operation),
    );
}

/// What a screen reader asks the window to do, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    /// A finger down and up at this point.
    Tap(Point),
    /// A wheel turned by `lines` over this point, down positive.
    Scroll {
        /// Where the wheel is.
        at: Point,
        /// How far: lines down (positive) or up.
        lines: f32,
    },
}

thread_local! {
    static READER: RefCell<Option<Box<dyn Reader>>> = const { RefCell::new(None) };
}
static INPUTS: Mutex<Vec<(window::Id, Input)>> = Mutex::new(Vec::new());
static WAKE: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

/// Set the reader; it runs after each frame from then on. On the thread that will run the
/// window, before it does.
pub fn set_reader(reader: impl Reader + 'static) {
    READER.with_borrow_mut(|r| *r = Some(Box::new(reader)));
    wake();
}

/// Send an input to `window`, from any thread.
pub fn send(window: window::Id, input: Input) {
    INPUTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((window, input));
    wake();
}

/// Ask every window for a new frame, from any thread, so the reader runs soon (a screen
/// reader that has just started wants the window's contents).
pub fn wake() {
    if let Some(wake) = WAKE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
    {
        wake();
    }
}

pub(crate) fn set_waker(wake: impl Fn() + Send + 'static) {
    *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(wake));
}

pub(crate) fn read(
    window: window::Id,
    size: Size,
    scale: f32,
    operate: &mut dyn FnMut(&mut dyn Operation),
) {
    with(|reader| reader.read(window, size, scale, operate));
}

pub(crate) fn made(
    window: window::Id,
    raw: &Arc<Window>,
    event_loop: &ActiveEventLoop,
) {
    with(|reader| reader.made(window, raw, event_loop));
}

pub(crate) fn event(window: WindowId, event: &WindowEvent) {
    with(|reader| reader.event(window, event));
}

/// Run `f` on the reader, if there is one. Windows may call back into the window's thread
/// while the reader tells a screen reader what changed: what comes then is left out.
fn with(f: impl FnOnce(&mut dyn Reader)) {
    READER.with(|r| {
        if let Ok(mut reader) = r.try_borrow_mut()
            && let Some(reader) = reader.as_mut()
        {
            f(reader.as_mut());
        }
    });
}

pub(crate) fn take() -> Vec<(window::Id, Input)> {
    std::mem::take(&mut *INPUTS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The window events that carry `input`, at `scale` physical pixels to a logical one.
pub(crate) fn window_events(
    input: Input,
    scale: f32,
) -> Vec<winit::event::WindowEvent> {
    use winit::event::{
        DeviceId, MouseScrollDelta, Touch, TouchPhase, WindowEvent,
    };

    // A finger of its own, so it is never taken for one on the screen.
    const FINGER: u64 = u64::MAX - 7;
    let device_id = DeviceId::dummy();
    let at = |p: Point| {
        winit::dpi::PhysicalPosition::new(
            f64::from(p.x * scale),
            f64::from(p.y * scale),
        )
    };
    let touch = |phase, p| {
        WindowEvent::Touch(Touch {
            device_id,
            phase,
            location: at(p),
            force: None,
            id: FINGER,
        })
    };
    match input {
        Input::Tap(p) => {
            vec![touch(TouchPhase::Started, p), touch(TouchPhase::Ended, p)]
        }
        // The cursor stays over what was scrolled, as a finger leaves it on a phone: the
        // window reads every event of a batch with the cursor as the last one left it, and
        // a list or scrollable takes the wheel only with the cursor over it.
        Input::Scroll { at: p, lines } => vec![
            WindowEvent::CursorMoved {
                device_id,
                position: at(p),
            },
            WindowEvent::MouseWheel {
                device_id,
                delta: MouseScrollDelta::LineDelta(0.0, -lines),
                phase: TouchPhase::Moved,
            },
        ],
    }
}
