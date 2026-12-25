//! Between a window and the system's side of a screen reader.
//!
//! The window's thread reads the window after each frame ([`Feed::changed`]); the system asks
//! for the first tree and sends what the person does, on a thread of its own on Linux and
//! Android, and on the window's thread, at times while it hands a tree over, on Windows. So
//! nothing here holds the lock while it calls out.

use std::sync::{Arc, Mutex, MutexGuard};

use accesskit::{ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, TreeUpdate};
use iced::advanced::widget::Operation;
use iced::{window, Size};
use iced_winit::a11y;

use super::Snapshot;

#[derive(Default)]
struct Shared {
    /// A screen reader has asked for the tree: read the window from now on.
    on: bool,
    /// What the window last showed, and which it is.
    last: Option<(window::Id, Snapshot)>,
}

/// One window's side of it; every copy is of the same window. The three handlers AccessKit
/// asks for are copies of it.
#[derive(Clone, Default)]
pub struct Feed(Arc<Mutex<Shared>>);

impl Feed {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the window shows now, if a screen reader wants to know and it is not what it
    /// showed last.
    pub fn changed(
        &self,
        window: window::Id,
        size: Size,
        scale: f32,
        operate: &mut dyn FnMut(&mut dyn Operation),
    ) -> Option<Snapshot> {
        if !self.lock().on {
            return None;
        }
        let now = Snapshot::read(size, scale, operate);
        let now = (window, now);
        let mut shared = self.lock();
        // The reader may have gone while the window was read.
        if !shared.on || shared.last.as_ref() == Some(&now) {
            return None;
        }
        shared.last = Some(now.clone());
        Some(now.1)
    }
}

impl ActivationHandler for Feed {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let tree = {
            let mut shared = self.lock();
            shared.on = true;
            shared.last.as_ref().map(|(_, s)| s.tree())
        };
        if tree.is_none() {
            // The window has not been read yet: a frame reads it, and its tree follows.
            a11y::wake();
        }
        tree
    }
}

impl DeactivationHandler for Feed {
    fn deactivate_accessibility(&mut self) {
        // With `last` gone, the next reader's first tree is of what shows by then.
        *self.lock() = Shared::default();
    }
}

impl ActionHandler for Feed {
    fn do_action(&mut self, request: ActionRequest) {
        let asked = self
            .lock()
            .last
            .as_ref()
            .and_then(|(window, s)| Some((*window, s.input(&request)?)));
        let Some((window, input)) = asked else {
            return;
        };
        a11y::send(window, input);
    }
}
