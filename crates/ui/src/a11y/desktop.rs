//! The desktop's screen readers: each window's tree handed to UI Automation on Windows
//! (Narrator, NVDA, JAWS) and to AT-SPI on Linux (Orca), through accesskit_winit.
//!
//! An adapter must be hooked to its window before the window is first shown, so each gets one
//! as it is made (vendor/iced_winit `a11y.rs`). Until a screen reader asks, that is all: the
//! window is not read.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use accesskit_winit::Adapter;
use iced::advanced::widget::Operation;
use iced::{window, Size};
use iced_winit::a11y::Reader;
use iced_winit::winit::event::WindowEvent;
use iced_winit::winit::event_loop::ActiveEventLoop;
use iced_winit::winit::window::{Window, WindowId};

use super::feed::Feed;

struct Hooked {
    raw_id: WindowId,
    /// Not kept open by this.
    raw: Weak<Window>,
    feed: Feed,
    adapter: Adapter,
}

#[derive(Default)]
struct Windows(HashMap<window::Id, Hooked>);

/// Serve the windows made from now on; on the thread that will run them.
pub fn start() {
    iced_winit::a11y::set_reader(Windows::default());
}

impl Reader for Windows {
    fn made(&mut self, window: window::Id, raw: &Arc<Window>, event_loop: &ActiveEventLoop) {
        // On Windows, those of closed windows go now (see `event`).
        self.0.retain(|_, w| w.raw.strong_count() > 0);
        let feed = Feed::default();
        let adapter = Adapter::with_direct_handlers(
            event_loop,
            raw,
            feed.clone(),
            feed.clone(),
            feed.clone(),
        );
        self.0.insert(
            window,
            Hooked {
                raw_id: raw.id(),
                raw: Arc::downgrade(raw),
                feed,
                adapter,
            },
        );
    }

    fn event(&mut self, window: WindowId, event: &WindowEvent) {
        let Some((&id, w)) = self.0.iter_mut().find(|(_, w)| w.raw_id == window) else {
            return;
        };
        if let Some(raw) = w.raw.upgrade() {
            w.adapter.process_event(&raw, event);
        }
        // AT-SPI lists a window until its adapter goes. On Windows the system forgets it with
        // the window, whose own message handling the adapter is part of until just after this.
        if matches!(event, WindowEvent::Destroyed) && !cfg!(windows) {
            self.0.remove(&id);
        }
    }

    fn read(
        &mut self,
        window: window::Id,
        size: Size,
        scale: f32,
        operate: &mut dyn FnMut(&mut dyn Operation),
    ) {
        let Some(w) = self.0.get_mut(&window) else {
            return;
        };
        if let Some(now) = w.feed.changed(window, size, scale, operate) {
            w.adapter.update_if_active(|| now.tree());
        }
    }
}
