//! The events on their way to the watcher's thread.
//!
//! The thread can be busy for long while events go on coming: with a share that answers slowly,
//! or before `attach`, for the whole of a first walk. A plain channel then grows without bound,
//! by some 250 bytes an event: a program that writes one log 10,000 times a second fills a
//! gigabyte in seven minutes. So once many events wait, those that say nothing new are dropped:
//! an event only has its folder looked at when it is taken out, so one that waits stands for
//! every later one like it. Should too many different ones wait even so, all give way to a
//! loss, as when the system's own queue overflows.

use super::handle::is_wake;
use notify::event::{AccessKind, Flag, ModifyKind, RenameMode};
use notify::{Event, EventKind};
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub(crate) type Item = notify::Result<Event>;

/// How many events wait before the first look for repeated ones.
const TIDY_AT: usize = 4096;

/// How many different events may wait: some 60 MB, and up to as much again for repeats.
const MOST: usize = 1 << 18;

struct State {
    queue: VecDeque<Item>,
    /// The length at which repeated events are looked for: twice what the last look left, so
    /// that looking costs little for each event.
    tidy_at: usize,
    most: usize,
    /// The folders whose own events are kept whatever happens: one that says a root went ends
    /// its watch (`Run::watch_lost`).
    roots: Vec<PathBuf>,
    /// The receiver is there.
    open: bool,
    /// How many times repeats were looked for.
    #[cfg(test)]
    looks: usize,
}

struct Shared {
    state: Mutex<State>,
    more: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Where events are sent from, on any thread.
#[derive(Clone)]
pub(crate) struct Outbox(Arc<Shared>);

/// Where the watcher's thread takes them.
pub(crate) struct Inbox(Arc<Shared>);

pub(crate) fn inbox() -> (Outbox, Inbox) {
    with_most(MOST)
}

fn with_most(most: usize) -> (Outbox, Inbox) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            queue: VecDeque::new(),
            tidy_at: TIDY_AT.min(most),
            most,
            roots: Vec::new(),
            open: true,
            #[cfg(test)]
            looks: 0,
        }),
        more: Condvar::new(),
    });
    (Outbox(shared.clone()), Inbox(shared))
}

impl Outbox {
    /// Whether anyone is there to take it.
    pub(crate) fn send(&self, item: Item) -> bool {
        let mut s = self.0.state();
        if !s.open {
            return false;
        }
        // The receiver only sleeps with nothing here.
        let first = s.queue.is_empty();
        s.queue.push_back(item);
        if s.queue.len() >= s.tidy_at {
            s.tidy();
        }
        drop(s);
        if first {
            self.0.more.notify_one();
        }
        true
    }
}

impl Inbox {
    pub(crate) fn try_recv(&self) -> Option<Item> {
        self.0.state().take()
    }

    /// The next event, waited for this long.
    pub(crate) fn recv_timeout(&self, wait: Duration) -> Option<Item> {
        let until = Instant::now() + wait;
        let mut s = self.0.state();
        loop {
            if let Some(item) = s.take() {
                return Some(item);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let woken = self.0.more.wait_timeout(s, left);
            s = woken.unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// The roots followed from now on.
    pub(crate) fn set_roots(&self, roots: &[PathBuf]) {
        self.0.state().roots = roots.to_vec();
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        let mut s = self.0.state();
        s.open = false;
        s.queue = VecDeque::new();
    }
}

/// What the watcher makes of a path's event: whether the path may have left, and whether it may
/// have arrived. `i`: its place among the event's paths.
pub(super) fn moves(kind: &EventKind, i: usize) -> (bool, bool) {
    match kind {
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => (true, false),
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => (false, true),
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => (i == 0, i == 1),
        EventKind::Modify(ModifyKind::Name(_)) => (true, true),
        EventKind::Remove(_) => (true, false),
        EventKind::Create(_) | EventKind::Any | EventKind::Other => (false, true),
        _ => (false, false),
    }
}

/// Whether the event is of something only read, which changes nothing.
pub(super) fn only_read(ev: &Event) -> bool {
    matches!(ev.kind, EventKind::Access(a) if !matches!(a, AccessKind::Close(_)))
}

/// What the watcher makes of an event: two with the same are as good as one.
#[derive(PartialEq, Eq, Hash)]
enum Says {
    Wake,
    Failed,
    Lost,
    Changed([(bool, bool); 2]),
}

fn says(item: &Item) -> (Says, &[PathBuf]) {
    match item {
        Err(e) => (Says::Failed, &e.paths),
        Ok(_) if is_wake(item) => (Says::Wake, &[]),
        Ok(e) if e.need_rescan() => (Says::Lost, &e.paths),
        Ok(e) => {
            let each = [moves(&e.kind, 0), moves(&e.kind, 1)];
            (Says::Changed(each), &e.paths)
        }
    }
}

impl State {
    fn take(&mut self) -> Option<Item> {
        let item = self.queue.pop_front();
        if self.queue.is_empty() && self.queue.capacity() > TIDY_AT {
            // Not the room of a burst for good.
            self.queue = VecDeque::new();
            self.tidy_at = TIDY_AT.min(self.most);
        }
        item
    }

    /// Drop each event that says the same as one before it, and all but the losses and what
    /// concerns the roots themselves when too many are left.
    fn tidy(&mut self) {
        let mut said = HashSet::with_capacity(self.queue.len());
        let new = |item: &Item| matches!(item, Ok(e) if !only_read(e)) || item.is_err();
        let keep: Vec<bool> = self
            .queue
            .iter()
            .map(|item| new(item) && said.insert(says(item)))
            .collect();
        drop(said);
        let mut keep = keep.into_iter();
        self.queue.retain(|_| keep.next().unwrap_or(true));
        if self.queue.len() >= self.most {
            let roots = std::mem::take(&mut self.roots);
            self.queue.retain(|item| match says(item) {
                (Says::Changed(_), paths) => paths.iter().any(|p| roots.contains(p)),
                _ => true,
            });
            self.roots = roots;
            let lost = Event::new(EventKind::Other).set_flag(Flag::Rescan);
            self.queue.push_back(Ok(lost));
        }
        self.queue.shrink_to(2 * self.queue.len());
        // Past `most` too: a look at every few events when nearly that many different ones wait
        // would cost more than the room for the repeats.
        self.tidy_at = (2 * self.queue.len()).max(TIDY_AT.min(self.most));
        #[cfg(test)]
        {
            self.looks += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::handle::wake_event;
    use super::*;
    use notify::event::{CreateKind, DataChange, RemoveKind};

    const WRITTEN: EventKind = EventKind::Modify(ModifyKind::Data(DataChange::Any));
    const MADE: EventKind = EventKind::Create(CreateKind::File);
    const GONE: EventKind = EventKind::Remove(RemoveKind::File);

    fn event(kind: EventKind, p: &str) -> Item {
        Ok(Event::new(kind).add_path(p.into()))
    }

    fn waiting(rx: &Inbox) -> usize {
        rx.0.state().queue.len()
    }

    /// While nobody takes them, a file written again and again waits once, with room for once,
    /// and what else happened is all there, in order.
    #[test]
    fn events_that_wait_do_not_pile_up() {
        let (tx, rx) = inbox();
        assert!(tx.send(event(MADE, "/a")));
        for i in 0..100_000 {
            tx.send(event(WRITTEN, ["/log", "/other"][i % 2]));
            tx.send(wake_event());
        }
        tx.send(event(GONE, "/a"));
        assert!(waiting(&rx) <= TIDY_AT, "{}", waiting(&rx));
        rx.0.state().tidy();
        let mut got = Vec::new();
        while let Some(item) = rx.try_recv() {
            let (says, paths) = says(&item);
            let gone = says == Says::Changed([(true, false); 2]);
            got.push((paths.first().cloned(), gone));
        }
        let at = |p: &str| Some(PathBuf::from(p));
        let all = [(at("/a"), false), (at("/log"), false), (None, false)];
        assert_eq!(got[..3], all);
        assert_eq!(got[3..], [(at("/other"), false), (at("/a"), true)]);
        assert!(rx.0.state().queue.capacity() <= TIDY_AT);
    }

    /// Too many different events become a loss; what was already lost, and what a root's own
    /// event says, stay.
    #[test]
    fn too_many_different_events_are_a_loss() {
        let (tx, rx) = with_most(100);
        rx.set_roots(&["/share".into()]);
        tx.send(event(GONE, "/share"));
        tx.send(Err(notify::Error::generic("x").add_path("/b".into())));
        for i in 0..1000 {
            tx.send(event(MADE, &format!("/{i}")));
            assert!(waiting(&rx) <= 200);
        }
        assert_eq!(
            rx.try_recv().unwrap().unwrap().paths,
            [PathBuf::from("/share")]
        );
        assert!(rx.try_recv().unwrap().is_err());
        assert!(rx.try_recv().unwrap().unwrap().need_rescan());
    }

    /// Just under the most that may wait, a repeated event does not have all of them looked
    /// through every time.
    #[test]
    fn repeats_among_nearly_too_many_events_are_cheap() {
        let (tx, rx) = with_most(100);
        for i in 0..99 {
            tx.send(event(MADE, &format!("/{i}")));
        }
        for _ in 0..10_000 {
            tx.send(event(MADE, "/1"));
        }
        assert!(rx.0.state().looks <= 110, "{}", rx.0.state().looks);
        rx.0.state().tidy();
        assert_eq!(waiting(&rx), 99, "nothing was lost");
    }

    #[test]
    fn a_wait_ends_with_an_event_or_its_time() {
        let (tx, rx) = inbox();
        assert!(rx.recv_timeout(Duration::from_millis(1)).is_none());
        std::thread::scope(|s| {
            s.spawn(|| rx.recv_timeout(Duration::from_secs(60)).unwrap());
            tx.send(event(MADE, "/a"));
        });
        drop(rx);
        assert!(!tx.send(event(MADE, "/a")));
    }
}
