//! The window's few animations: rare events only, at most 200 ms, easing out, and none
//! when the system asks for reduced motion (or `DIZZY_MOTION=off`). Typing, results,
//! moving the selection, hover and the summon window appearing stay instant. A touch screen's
//! sheets are an exception: they come a long way and follow a finger, so they move as a spring
//! does and take up to 0.3 s (`sheet`). So is the search glass, the app's mark, whose curl winds
//! up under the pointer for a second (the window's `glass`).
//!
//! Each animation is a `lilt` animation (what iced's `Animation` wraps) on the window's frame
//! clock: a window asks for frames only while one is running (`Motion::running`), so an idle
//! window draws nothing. Asking the system whether it wants reduced motion is the desktop's
//! (`set_system_off`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use lilt::{Animated, Easing};

pub const MENU: Duration = Duration::from_millis(120);
pub const PANE: Duration = Duration::from_millis(160);
pub const NOTICE: Duration = Duration::from_millis(150);
pub const TOKEN: Duration = Duration::from_millis(120);
pub const CHEVRON: Duration = Duration::from_millis(120);
pub const THEME: Duration = Duration::from_millis(200);
/// The summon window's content coming in as it shows.
pub const APPEAR: Duration = Duration::from_millis(110);
/// One refresh of a 60 Hz screen: how long before now an animation starts, for its first frame
/// to show it moving.
pub const REFRESH: Duration = Duration::from_micros(16_667);
/// How far a menu rises as it comes in.
pub const RISE: f32 = 4.0;

/// An animated on/off state, eased out, with its span. With motion off it jumps to the new
/// state.
#[derive(Debug, Clone)]
pub struct Anim {
    a: Animated<bool, Instant>,
    span: Duration,
}

impl Anim {
    pub fn new(state: bool, span: Duration) -> Anim {
        Anim {
            a: Animated::new(state)
                .duration(span.as_secs_f32() * 1_000.0)
                .easing(Easing::EaseOutCubic),
            span,
        }
    }

    /// Head for `state` from wherever it is now (a reversal mid-way turns smoothly).
    pub fn go(&mut self, state: bool, now: Instant) {
        if on() {
            self.a.transition(state, now);
        } else {
            *self = Anim::new(state, self.span);
        }
    }

    /// Start again from `from` towards `!from`.
    pub fn restart(&mut self, from: bool, now: Instant) {
        *self = Anim::new(from, self.span);
        self.go(!from, now);
    }

    pub fn moving(&self, now: Instant) -> bool {
        self.a.in_progress(now)
    }

    /// Where it is between off (0) and on (1).
    pub fn at(&self, now: Instant) -> f32 {
        self.a.animate_bool(0.0, 1.0, now)
    }

    /// The state it is heading for.
    pub fn state(&self) -> bool {
        self.a.value
    }
}

/// The animations of one window; `P` is the toolkit's palette, for the theme's blend.
#[derive(Debug, Clone)]
pub struct Motion<P> {
    /// The open menu coming in.
    pub menu: Anim,
    /// The preview pane beside the list, open or shut.
    pub pane: Anim,
    /// The notice in the status line, coming or going (once gone, it is cleared).
    pub notice: Anim,
    /// A filter token just added settling in, and which kind it is.
    pub token: (Option<crate::filters::Kind>, Anim),
    /// The similar section's arrow: off points right, on points down.
    pub chevron: Anim,
    /// The colours blending from one theme to the other.
    pub theme: Anim,
    /// The summon window's content fading in as it shows.
    pub appear: Anim,
    /// The theme blend's two ends, while it runs.
    pub themes: Option<(P, P)>,
}

impl<P> Default for Motion<P> {
    fn default() -> Motion<P> {
        Motion {
            menu: Anim::new(true, MENU),
            pane: Anim::new(false, PANE),
            notice: Anim::new(true, NOTICE),
            token: (None, Anim::new(true, TOKEN)),
            chevron: Anim::new(false, CHEVRON),
            theme: Anim::new(false, THEME),
            appear: Anim::new(true, APPEAR),
            themes: None,
        }
    }
}

impl<P> Motion<P> {
    pub fn running(&self, now: Instant) -> bool {
        self.menu.moving(now)
            || self.pane.moving(now)
            || self.notice.moving(now)
            || self.token.1.moving(now)
            || self.chevron.moving(now)
            || self.theme.moving(now)
            || self.appear.moving(now)
            || self.themes.is_some()
    }
}

static OFF: AtomicBool = AtomicBool::new(false);
/// The "Animations" setting turned off.
static USER_OFF: AtomicBool = AtomicBool::new(false);

/// Follow the "Animations" setting.
pub fn set_wanted(on: bool) {
    USER_OFF.store(!on, Ordering::Relaxed);
}

/// Whether the "Animations" setting is on (the system may still turn them off).
pub fn wanted() -> bool {
    !USER_OFF.load(Ordering::Relaxed)
}

/// Whether the system asks for reduced motion (or `DIZZY_MOTION=off`), whatever the setting.
pub fn system_off() -> bool {
    on();
    OFF.load(Ordering::Relaxed)
}

/// The system asks for reduced motion (Windows' "Animation effects", GNOME's
/// "enable-animations"): the desktop reads it once at start and says so here, which turns
/// animations off whatever the setting.
pub fn set_system_off() {
    OFF.store(true, Ordering::Relaxed);
}

/// Whether animations run: not when `DIZZY_MOTION=off`, nor when the system asks for reduced
/// motion (`set_system_off`), nor with the "Animations" setting off.
pub fn on() -> bool {
    static ASKED: OnceLock<()> = OnceLock::new();
    ASKED.get_or_init(|| {
        if std::env::var("DIZZY_MOTION").is_ok_and(|v| v == "off" || v == "0") {
            OFF.store(true, Ordering::Relaxed);
        }
    });
    !OFF.load(Ordering::Relaxed) && !USER_OFF.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_anim_eases_out_and_ends_on_its_state() {
        let now = Instant::now();
        let mut a = Anim::new(false, MENU);
        assert!(!a.moving(now));
        a.go(true, now);
        assert!(a.moving(now + MENU / 2));
        let half = a.at(now + MENU / 2);
        // Ease out: past halfway at half the time.
        assert!(half > 0.8 && half < 1.0, "{half}");
        assert!(!a.moving(now + MENU * 2));
        assert_eq!(a.at(now + MENU * 2), 1.0);
        assert!(a.state());
    }
}
