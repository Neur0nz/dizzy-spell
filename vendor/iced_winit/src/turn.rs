//! How long the window's thread takes for each turn of its loop, and on what (dizzy-spell
//! patch).
//!
//! A turn is all the thread does from one event until it waits for the next; while it runs, no
//! window answers. `Part`s nest (a frame's widgets may bring messages, whose update and view
//! happen inside it), and each is charged only for its own time, so they add up to the turn.
//! The program is told of turns over a limit it sets with `watch`. Unwatched, a part costs one
//! atomic load, and watched, two readings of the clock.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// What the thread is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// What no other part covers: window actions, subscriptions, the loop itself.
    Rest,
    /// The program's `update`, and its subscriptions after it.
    Update,
    /// Building the windows' widgets.
    View,
    /// Placing them, and measuring their text.
    Layout,
    /// Widgets taking events.
    Input,
    /// Widgets saying what to draw.
    Draw,
    /// Drawing it and handing it to the screen.
    Present,
}

const PARTS: usize = 7;

/// One turn that took long.
#[derive(Debug, Clone)]
pub struct Turn {
    /// How long, from its event to waiting for the next.
    pub took: Duration,
    /// How much of it each part took, in `Part`'s order.
    pub parts: [(Part, Duration); PARTS],
    /// The slowest message (`message`) and how long the program took over it.
    pub slowest: Option<(String, Duration)>,
    /// How many messages the turn handled.
    pub messages: u32,
}

static WATCH: OnceLock<(Duration, fn(Turn))> = OnceLock::new();

thread_local! {
    static SPENT: Cell<[Duration; PARTS]> = const { Cell::new([Duration::ZERO; PARTS]) };
    /// The part the thread is in, and since when, while a turn runs.
    static IN: Cell<Option<(Part, Instant)>> = const { Cell::new(None) };
    static SLOWEST: RefCell<Option<(String, Duration)>> = const { RefCell::new(None) };
    static MESSAGES: Cell<u32> = const { Cell::new(0) };
    /// Whether this turn does what only a start does (`starting`).
    static STARTING: Cell<bool> = const { Cell::new(false) };
}

/// Call `told`, on the window's thread, after each turn that took `limit` or longer, but for
/// the one that makes the renderer. The first call counts.
pub fn watch(limit: Duration, told: fn(Turn)) {
    let _ = WATCH.set((limit, told));
}

/// The program handled a message called `name` in `took`. For the program's `update` to say:
/// only it knows its messages.
pub fn message(name: &str, took: Duration) {
    if IN.get().is_none() {
        return;
    }
    MESSAGES.set(MESSAGES.get() + 1);
    SLOWEST.with_borrow_mut(|s| {
        if s.as_ref().is_none_or(|(_, most)| took > *most) {
            let (kept, most) = s.get_or_insert_default();
            kept.clear();
            kept.push_str(name);
            *most = took;
        }
    });
}

/// Charge the time since the last switch to the part it was spent in, and go on in `next`.
fn switch(next: Option<Part>) -> Option<Part> {
    let now = Instant::now();
    let last = IN.replace(next.map(|p| (p, now)));
    let (part, since) = last?;
    let mut spent = SPENT.get();
    spent[part as usize] += now - since;
    SPENT.set(spent);
    Some(part)
}

/// Until dropped, the thread is in a part; then in the one it was in before.
pub(crate) struct In(Option<Part>);

pub(crate) fn part(part: Part) -> In {
    if WATCH.get().is_none() || IN.get().is_none() {
        return In(None);
    }
    In(switch(Some(part)))
}

impl Drop for In {
    fn drop(&mut self) {
        if let (Some(before), true) = (self.0, IN.get().is_some()) {
            let _ = switch(Some(before));
        }
    }
}

/// The renderer is being made: how long a start takes is told elsewhere.
pub(crate) fn starting() {
    STARTING.set(true);
}

/// Run one turn.
pub(crate) fn run<T>(turn: impl FnOnce() -> T) -> T {
    let Some((limit, told)) = WATCH.get() else {
        return turn();
    };
    // One inside another (a window made during it) is part of it.
    if IN.get().is_some() {
        return turn();
    }
    timed(*limit, *told, turn)
}

fn timed<T>(limit: Duration, told: impl FnOnce(Turn), turn: impl FnOnce() -> T) -> T {
    SPENT.set([Duration::ZERO; PARTS]);
    MESSAGES.set(0);
    STARTING.set(false);
    let _ = switch(Some(Part::Rest));
    let out = turn();
    let _ = switch(None);
    let spent = SPENT.get();
    let took = spent.iter().sum();
    let slowest = SLOWEST.with_borrow_mut(|s| {
        // The name's buffer is kept from turn to turn.
        let told_of = (took >= limit && MESSAGES.get() > 0).then(|| s.clone()).flatten();
        if let Some((_, most)) = s {
            *most = Duration::ZERO;
        }
        told_of
    });
    if took >= limit && !STARTING.get() {
        use Part::*;
        let all = [Rest, Update, View, Layout, Input, Draw, Present];
        told(Turn {
            took,
            parts: all.map(|p| (p, spent[p as usize])),
            slowest,
            messages: MESSAGES.get(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spend(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn of(turn: &Turn, part: Part) -> u128 {
        turn.parts.iter().find(|(p, _)| *p == part).unwrap().1.as_millis()
    }

    /// As `part`, whether or not a test set `WATCH`, which is one for the whole process.
    fn enter(part: Part) -> In {
        In(switch(Some(part)))
    }

    #[test]
    fn nested_parts_are_charged_once_and_add_up() {
        let mut told = None;
        timed(
            Duration::from_millis(50),
            |t| told = Some(t),
            || {
                let _input = enter(Part::Input);
                spend(10);
                {
                    let _update = enter(Part::Update);
                    message("Small", Duration::from_millis(1));
                    message("Big", Duration::from_millis(30));
                    message("Small", Duration::from_millis(2));
                    spend(30);
                }
                spend(20);
            },
        );
        let t = told.expect("a slow turn");
        assert!(of(&t, Part::Update) >= 30, "{t:?}");
        assert!(of(&t, Part::Input) >= 30, "{t:?}");
        assert_eq!(t.parts.iter().map(|(_, d)| *d).sum::<Duration>(), t.took);
        assert_eq!(t.slowest, Some(("Big".into(), Duration::from_millis(30))));
        assert_eq!(t.messages, 3);
        assert!(IN.get().is_none());
    }

    #[test]
    fn a_quick_turn_and_the_one_that_makes_the_renderer_are_not_told_of() {
        let limit = Duration::from_millis(20);
        timed(limit, |t| panic!("{t:?}"), || message("Old", Duration::from_secs(9)));
        let mut told = None;
        timed(limit, |t| told = Some(t), || spend(25));
        let t = told.expect("a slow turn");
        assert_eq!(t.slowest, None, "a message of an earlier turn");
        timed(limit, |t| panic!("{t:?}"), || {
            starting();
            spend(25);
        });
        // A message outside any turn (the program's tests call its `update`) counts nowhere.
        message("Alone", Duration::from_secs(1));
        assert_eq!(MESSAGES.get(), 0);
    }
}
