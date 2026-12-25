//! The room Android's soft keyboard takes at the bottom of the window.
//!
//! The window's surface keeps its size as the keyboard comes and goes: `MainActivity` keeps
//! its content clear of the system's bars and the screen's cutout, but not of the keyboard,
//! and hands the keyboard's height here instead (`from_activity`, through the app library's
//! JNI export). The window lays its page out above it (`App::keyboard`), in the same frame
//! as any other change.
//!
//! When the surface itself shrank with the keyboard, each time the keyboard opened or closed
//! the screen jumped for a fraction of a second: Android moves and resizes the surface view
//! at once, but the window draws at the new size only a frame or two later, so meanwhile the
//! system showed the last frame stretched or squeezed into the new shape, and the window
//! then made a new swap chain for the new size.

use std::time::Duration;

use crate::signal::Signal;

/// Kept, as a height may come before the window listens.
static HEIGHT: Signal<f32> = Signal::keeping_the_last();

/// The keyboard's height over the window, in dp (iced's logical pixels), as `MainActivity`
/// reports it: 0 once it is gone. From any thread.
pub fn from_activity(height: f32) {
    HEIGHT.send(if height.is_finite() {
        height.max(0.0)
    } else {
        0.0
    });
}

/// The keyboard's heights, for the window: the last one reported before it listened, then
/// each change.
pub fn heights() -> impl iced::futures::Stream<Item = f32> {
    HEIGHT.newest(Duration::ZERO)
}
