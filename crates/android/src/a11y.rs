//! TalkBack: the window as a screen reader reads it (`dizzy_ui::a11y`), handed to Android
//! through accesskit_android.
//!
//! The app draws into one SurfaceView, which Android's accessibility saw as a single blank
//! node. accesskit_android puts an accessibility delegate on that view (GameActivity's
//! `mSurfaceView`), which answers for virtual nodes built from AccessKit's tree. Its Java
//! side comes compiled into the library (`embedded-dex`), so the Gradle app is unchanged.
//!
//! Threads: the window's thread reads the window after each frame (vendor/iced_winit
//! `a11y.rs`) and sends the tree on when it changed; Android's UI thread asks for the first
//! tree and sends the actions TalkBack takes, which go back to the window as taps and wheel
//! turns. Nothing is read until TalkBack (or another service) first asks.

use accesskit_android::InjectingAdapter;
use dizzy_ui::a11y::feed::Feed;
use iced_winit::core::{widget::Operation, window, Size};
use jni::{jni_sig, jni_str};

use crate::activity::with_activity;

struct Reader {
    feed: Feed,
    adapter: InjectingAdapter,
}

impl iced_winit::a11y::Reader for Reader {
    fn read(
        &mut self,
        window: window::Id,
        size: Size,
        scale: f32,
        operate: &mut dyn FnMut(&mut dyn Operation),
    ) {
        if let Some(now) = self.feed.changed(window, size, scale, operate) {
            self.adapter.update_if_active(|| now.tree());
        }
    }
}

/// Put the accessibility delegate on the activity's view and read the window for it.
pub fn start() {
    let feed = Feed::default();
    let made = with_activity(|env, activity| {
        let view = env
            .get_field(
                activity,
                jni_str!("mSurfaceView"),
                jni_sig!("Lcom/google/androidgamesdk/GameActivity$InputEnabledSurfaceView;"),
            )?
            .l()?;
        Ok(InjectingAdapter::new(
            env,
            &view,
            feed.clone(),
            feed.clone(),
        ))
    });
    match made {
        Ok(adapter) => iced_winit::a11y::set_reader(Reader { feed, adapter }),
        // NativeActivity (the `native` feature) has no such view: no screen reader there.
        Err(e) => log::warn!("no screen reader support: {e}"),
    }
}
