//! Whether a whole window is being laid out (dizzy-spell patch).
//!
//! A renderer that caches pictures wants to know which of them a window still has. Its layout
//! says: it measures every one, those scrolled out of view too. But iced's widgets measure with
//! the same call as they draw, only what is in view, and a menu or a tooltip is measured by
//! itself at every event. So `iced_winit` runs each layout of a window in a [`pass`], and the
//! renderer asks which one it is in ([`current`]).
use std::cell::Cell;

thread_local! {
    /// How many passes this thread began.
    static BEGUN: Cell<u64> = const { Cell::new(0) };
    /// The pass it is in.
    static CURRENT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Runs `lay_out`, which lays out all of a window but its overlays.
pub fn pass<T>(lay_out: impl FnOnce() -> T) -> T {
    BEGUN.set(BEGUN.get() + 1);
    CURRENT.set(Some(BEGUN.get()));

    let laid_out = lay_out();

    CURRENT.set(None);
    laid_out
}

/// The pass this thread is in, if it is in one. Each has a number of its own.
pub fn current() -> Option<u64> {
    CURRENT.get()
}
