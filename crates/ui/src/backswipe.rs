//! Android's predictive back gesture, for the preview page, or an open sheet, to follow the finger.
//!
//! From Android 14, and by default for apps that target SDK 36, a swipe in from the screen's
//! edge reports how far it has gone before the person lets go, so that the screen can show
//! where Back leads: the page shrinks and slides aside, the list shows around it, and letting
//! go short of the end puts it back; a sheet goes down a little. `MainActivity`'s back callback
//! hands each step here (`from_activity`, through the app library's JNI export); [`gestures`]
//! turns them into messages for the window. Back itself still arrives as a key when the swipe
//! completes, as it does from a button bar, so a phone without the gesture loses nothing.

use std::time::Duration;

use crate::signal::Signal;

/// A step of the back gesture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Back {
    /// The finger is on its way: `progress` from 0 (just started) to 1 (far enough that
    /// letting go goes back), coming in from the left edge or the right.
    Moving { progress: f32, from_left: bool },
    /// Let go short of going back, or the system took the gesture: the page stands again.
    Cancelled,
    /// Let go far enough: the Back key follows and closes the page.
    Committed,
}

impl Back {
    /// The page's scale and its shift sideways, in logical pixels, at this step, in a window
    /// `width` wide: as Material's predictive back has a full-screen surface go, down to 90 %
    /// and over until it is `EDGE_GAP` from the side opposite the finger's edge.
    pub fn shape(progress: f32, from_left: bool, width: f32) -> (f32, f32) {
        let p = progress.clamp(0.0, 1.0);
        let scale = 1.0 - (1.0 - MIN_SCALE) * p;
        let room = (width * (1.0 - MIN_SCALE) / 2.0 - EDGE_GAP).max(0.0);
        let shift = room * p;
        (scale, if from_left { shift } else { -shift })
    }
}

/// How small the page gets at the end of the swipe.
const MIN_SCALE: f32 = 0.9;
/// How far the page stays from the screen's side at the end of the swipe.
const EDGE_GAP: f32 = 8.0;

static STEPS: Signal<Back> = Signal::new();

/// A step of the gesture, as `MainActivity` reports it: `phase` 0 started, 1 moved, 2
/// cancelled, 3 completed; `edge` is `BackEventCompat`'s (0 left, 1 right).
pub fn from_activity(phase: i32, progress: f32, edge: i32) {
    if let Some(step) = step(phase, progress, edge) {
        STEPS.send(step);
    }
}

fn step(phase: i32, progress: f32, edge: i32) -> Option<Back> {
    Some(match phase {
        0 | 1 => Back::Moving {
            progress: if phase == 0 { 0.0 } else { progress },
            from_left: edge == 0,
        },
        2 => Back::Cancelled,
        3 => Back::Committed,
        _ => return None,
    })
}

/// The gesture's steps, for the window. Steps that came while the window was busy drawing
/// are one, the newest: a move, or the end that followed the moves.
pub fn gestures() -> impl iced::futures::Stream<Item = Back> {
    STEPS.newest(Duration::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_shrinks_and_moves_away_from_the_edge() {
        assert_eq!(Back::shape(0.0, true, 400.0), (1.0, 0.0));
        let (s, x) = Back::shape(1.0, true, 400.0);
        assert!((s - 0.9).abs() < 1e-6);
        // 5 % of 400 on each side, less the gap: its left side ends 8 px from the screen's.
        assert!((x - 12.0).abs() < 1e-4);
        assert!((Back::shape(1.0, false, 400.0).1 + 12.0).abs() < 1e-4);
        // Past the end it stays at the end.
        assert_eq!(Back::shape(3.0, true, 400.0), Back::shape(1.0, true, 400.0));
    }

    #[test]
    fn steps_from_the_activity() {
        let moving = |progress, from_left| {
            Some(Back::Moving {
                progress,
                from_left,
            })
        };
        // A start is at zero whatever the event says.
        assert_eq!(step(0, 0.3, 0), moving(0.0, true));
        assert_eq!(step(1, 0.5, 1), moving(0.5, false));
        assert_eq!(step(2, 0.0, 0), Some(Back::Cancelled));
        assert_eq!(step(3, 1.0, 0), Some(Back::Committed));
        assert_eq!(step(7, 0.0, 0), None);
    }
}
