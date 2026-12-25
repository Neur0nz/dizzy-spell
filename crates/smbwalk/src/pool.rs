//! Connections to the servers a walk lists, shared by every share on each: what a NAS or a
//! Windows PC sees of us.
//!
//! A server counts each connection and each sign-in. A Windows 10 or 11 PC that shares a
//! folder takes 20 signed-in sessions at once from everyone, and a NAS has a cap of its own
//! (Synology: up to 10,000 across SMB, AFP and FTP, fewer on smaller models), and Samba runs
//! one process for each connection. So a server starts with one connection, which serves
//! every share on it (`Lister::list_in`), and gets another, up to `most`, only while the walk
//! keeps that many folders waiting on each (`GROW_AT`): a walk of many folders lists on more
//! of a Samba server's cores, and a watcher checking a few folders keeps one. A connection
//! left idle is kept with an ECHO every 30 s for `lister::KEEP_IDLE` (10 minutes), so that a
//! rescan soon after a walk does not sign in again, and then closed, so an idle app holds none.
//!
//! A server also counts failed sign-ins. Synology's Auto Block, on by default, blocks an
//! address for good after 10 failures in 5 minutes, across every service, SMB included. So a
//! server that refused our sign-in is left alone, `RETRY_AFTER` at first, twice as long after
//! each failure up to `MOST_WAIT`, whichever share the walk asks for: never two sign-ins in
//! 10 minutes. A server we could not reach at all (no answer, refused connection, no route:
//! `conn::unreached`) saw no sign-in, so it is tried again sooner, `REACH_AFTER` doubling up to
//! `RETRY_AFTER`, and the walk lists with Windows' client meanwhile. A connection added for
//! speed that fails is left out by the same waits, counted apart: 10 minutes and more after a
//! refusal, less when the server was not reached (it was restarting, say), so that one failure
//! does not keep a NAS on one connection until the app starts again.

use crate::conn::Conn;
use crate::lister::{Lister, LOST};
use crate::wire::Entry;
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a server we could not connect to is left alone after its first failure.
pub const RETRY_AFTER: Duration = Duration::from_secs(600);
/// The longest a server is left alone: the wait doubles up to this.
pub const MOST_WAIT: Duration = Duration::from_secs(4 * 3600);
/// How long a server we could not reach is left alone after the first failure.
pub const REACH_AFTER: Duration = Duration::from_secs(30);
/// Folders waiting on the least busy connection that call for another connection.
pub const GROW_AT: usize = 16;
/// The least time between two connections added to one server, so that one burst of folders
/// adds one connection, and the next is added only if they still wait.
const GROW_EVERY: Duration = Duration::from_secs(1);

/// Makes a signed-in connection to a server, connected to no share (`Conn::connect`).
pub type Connect = dyn Fn(&str) -> io::Result<Conn> + Send + Sync;

/// The connections to every server, made on first use.
pub struct Servers {
    connect: Box<Connect>,
    servers: Mutex<HashMap<String, Arc<Server>>>,
}

#[derive(Default)]
struct Server {
    /// Held while connecting, so that threads asking for a server with no connection wait for
    /// the one sign-in rather than each make their own.
    connecting: Mutex<()>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    listers: Vec<Arc<Lister>>,
    waits: Waits<Instant>,
    grown_at: Option<Instant>,
    /// When another connection may be added for speed after one that failed.
    grow_waits: Waits<Instant>,
}

/// When a server may be connected to again after failures, at times `T` (`Instant` here,
/// `Duration` for the proofs): the part of `Servers` that holds no lock and reads no clock.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Waits<T> {
    /// Until when the server is left alone.
    down_until: Option<T>,
    /// How long the next failure of each kind leaves it alone: a refused sign-in, and no
    /// answer at all.
    wait: Option<Duration>,
    reach_wait: Option<Duration>,
}

impl<T> Default for Waits<T> {
    fn default() -> Self {
        Waits {
            down_until: None,
            wait: None,
            reach_wait: None,
        }
    }
}

impl<T: Copy + Ord + std::ops::Add<Duration, Output = T>> Waits<T> {
    /// Whether the server may be tried at `now`.
    pub(crate) fn may_try(&self, now: T) -> bool {
        self.down_until.is_none_or(|until| now >= until)
    }

    /// Connected and signed in: the next failure waits as the first did.
    pub(crate) fn connected(&mut self) {
        *self = Waits::default();
    }

    /// Trying at `now` failed: before the server was reached (`unreached`: no sign-in seen),
    /// or after. Returns how long the server is left alone.
    pub(crate) fn failed(&mut self, now: T, unreached: bool) -> Duration {
        let (next, first, most) = if unreached {
            (&mut self.reach_wait, REACH_AFTER, RETRY_AFTER)
        } else {
            (&mut self.wait, RETRY_AFTER, MOST_WAIT)
        };
        let wait = next.unwrap_or(first);
        *next = Some((wait * 2).min(most));
        self.down_until = Some(now + wait);
        wait
    }
}

/// Whether to add a connection to a server that has `connections`, the least busy of them
/// with `in_flight` folders waiting, the last added `since_grown` ago (`None`: none added).
pub(crate) fn grow(
    in_flight: usize,
    connections: usize,
    most: usize,
    full: bool,
    since_grown: Option<Duration>,
) -> bool {
    in_flight >= GROW_AT
        && connections < most.max(1)
        && !full
        && since_grown.is_none_or(|d| d >= GROW_EVERY)
}

/// What `Servers::list` found.
pub enum Listed {
    /// The folder's entries, or why the server refused it (`status_error`'s kinds).
    Done(io::Result<Vec<Entry>>),
    /// No connection to list it on: the server is left alone after a failure, or the
    /// connection was lost while listing it. The caller lists it another way.
    Unavailable,
}

impl Servers {
    pub fn new(connect: Box<Connect>) -> Servers {
        Servers {
            connect,
            servers: Mutex::new(HashMap::new()),
        }
    }

    /// The entries of `path` (`a\b`, or "" for its top) on `share` of `server`, on one of at
    /// most `most` connections to the server.
    pub fn list(&self, server: &str, share: &str, path: &str, most: usize) -> Listed {
        let Some(l) = self.lister(server, most, Instant::now()) else {
            return Listed::Unavailable;
        };
        match l.list_in(share, path) {
            Err(e) if e.kind() == LOST => Listed::Unavailable,
            got => Listed::Done(got),
        }
    }

    /// Connections open now to `server`, for tests and reports.
    pub fn connections(&self, server: &str) -> usize {
        let s = self.server(server);
        let st = s.state.lock().unwrap_or_else(|e| e.into_inner());
        st.listers.iter().filter(|l| !l.lost()).count()
    }

    fn server(&self, server: &str) -> Arc<Server> {
        let mut all = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        all.entry(server.to_lowercase()).or_default().clone()
    }

    /// The connection to list on: the least busy one, after adding one if the walk keeps
    /// enough folders waiting on each; `None` while the server is left alone.
    fn lister(&self, server: &str, most: usize, now: Instant) -> Option<Arc<Lister>> {
        let s = self.server(server);
        loop {
            let next = {
                let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
                st.listers.retain(|l| !l.lost());
                match st.listers.iter().min_by_key(|l| l.in_flight()).cloned() {
                    Some(l) => {
                        let since = st.grown_at.map(|at| now.saturating_duration_since(at));
                        let full = !st.grow_waits.may_try(now);
                        if !grow(l.in_flight(), st.listers.len(), most, full, since) {
                            return Some(l);
                        }
                        Some(l)
                    }
                    None if !st.waits.may_try(now) => return None,
                    None => None,
                }
            };
            match next {
                // Another connection, made by this thread alone: the others list on the
                // ones there are meanwhile.
                Some(l) => {
                    let Ok(_held) = s.connecting.try_lock() else {
                        return Some(l);
                    };
                    let made = (self.connect)(server).and_then(Lister::new);
                    let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.grown_at = Some(now);
                    match made {
                        Ok(new) => {
                            let new = Arc::new(new);
                            st.listers.push(new.clone());
                            st.grow_waits.connected();
                            return Some(new);
                        }
                        Err(e) => {
                            st.grow_waits.failed(now, crate::conn::unreached(&e));
                            return Some(l);
                        }
                    }
                }
                // The first connection, or one after all were lost: every thread waits for
                // this one sign-in, then looks again.
                None => {
                    let _held = s.connecting.lock().unwrap_or_else(|e| e.into_inner());
                    {
                        let st = s.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.listers.iter().any(|l| !l.lost()) {
                            continue;
                        }
                        if !st.waits.may_try(now) {
                            return None;
                        }
                    }
                    let made = (self.connect)(server).and_then(Lister::new);
                    let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
                    match made {
                        Ok(new) => {
                            let new = Arc::new(new);
                            st.listers.push(new.clone());
                            st.waits.connected();
                            return Some(new);
                        }
                        Err(e) => {
                            st.waits.failed(now, crate::conn::unreached(&e));
                            return None;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    fn refusing(tries: Arc<AtomicUsize>) -> Servers {
        Servers::new(Box::new(move |_| {
            tries.fetch_add(1, Relaxed);
            Err(io::Error::other("refused"))
        }))
    }

    /// A server that refused us is left alone, ten minutes and then twice as long after each
    /// refusal, and its shares share that wait: one sign-in tried per wait, not one a share.
    #[test]
    fn a_refusing_server_is_tried_once_per_doubling_wait() {
        let tries = Arc::new(AtomicUsize::new(0));
        let s = refusing(tries.clone());
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        assert!(s.lister("nas", 4, at(0)).is_none());
        assert_eq!(tries.load(Relaxed), 1);
        // Another share, and the same name in other letters, within the wait: not tried.
        assert!(s.lister("NAS", 4, at(1)).is_none());
        assert!(s.lister("nas", 4, at(599)).is_none());
        assert_eq!(tries.load(Relaxed), 1);
        assert!(s.lister("nas", 4, at(600)).is_none());
        assert_eq!(tries.load(Relaxed), 2);
        // Twenty minutes after the second refusal.
        assert!(s.lister("nas", 4, at(600 + 1199)).is_none());
        assert_eq!(tries.load(Relaxed), 2);
        assert!(s.lister("nas", 4, at(600 + 1200)).is_none());
        assert_eq!(tries.load(Relaxed), 3);
        // Another server has a wait of its own.
        assert!(s.lister("other", 4, at(600 + 1201)).is_none());
        assert_eq!(tries.load(Relaxed), 4);
    }

    /// However many failures, the wait stops doubling at four hours: a server that comes back
    /// is found within that.
    #[test]
    fn the_wait_stops_at_four_hours() {
        let tries = Arc::new(AtomicUsize::new(0));
        let s = refusing(tries.clone());
        let mut now = Instant::now();
        let mut last = Duration::ZERO;
        for _ in 0..12 {
            assert!(s.lister("nas", 4, now).is_none());
            let srv = s.server("nas");
            let st = srv.state.lock().unwrap();
            let until = st.waits.down_until.unwrap();
            last = until - now;
            now = until;
        }
        assert_eq!(last, MOST_WAIT);
        assert_eq!(tries.load(Relaxed), 12);
    }

    /// A server we could not reach saw no sign-in: tried again after 30 s, doubling up to
    /// ten minutes, not after the ten minutes and more of a refused sign-in.
    #[test]
    fn an_unreachable_server_is_tried_sooner() {
        let tries = Arc::new(AtomicUsize::new(0));
        let t = tries.clone();
        let s = Servers::new(Box::new(move |_| {
            t.fetch_add(1, Relaxed);
            let e = io::Error::from(io::ErrorKind::ConnectionRefused);
            Err(io::Error::new(e.kind(), crate::conn::Unreached(e)))
        }));
        let t0 = Instant::now();
        let mut at = 0;
        for wait in [30, 60, 120, 240, 480, 600, 600] {
            assert!(s.lister("nas", 4, t0 + Duration::from_secs(at)).is_none());
            assert!(s
                .lister("nas", 4, t0 + Duration::from_secs(at + wait - 1))
                .is_none());
            at += wait;
        }
        assert_eq!(tries.load(Relaxed), 7);
    }

    /// Whatever the order of unreachable and refusing answers, and whenever the walk asks,
    /// two refused sign-ins are never less than ten minutes apart, so a NAS that blocks after
    /// a few failures in minutes (Synology: 10 in 5) never sees more than one in them; and
    /// nothing is tried while the server is left alone.
    #[test]
    fn refused_sign_ins_are_ten_minutes_apart_whatever_happens() {
        for seed in 1..200u64 {
            let mut x = seed;
            let mut rand = move || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            };
            let unreachable = Arc::new(Mutex::new(false));
            let tries = Arc::new(AtomicUsize::new(0));
            let (u, t) = (unreachable.clone(), tries.clone());
            let s = Servers::new(Box::new(move |_| {
                t.fetch_add(1, Relaxed);
                let e = io::Error::from(io::ErrorKind::ConnectionRefused);
                Err(if *u.lock().unwrap() {
                    io::Error::new(e.kind(), crate::conn::Unreached(e))
                } else {
                    io::Error::other("the sign-in was refused")
                })
            }));
            let t0 = Instant::now();
            let mut now = 0u64;
            let mut refused_at: Vec<u64> = Vec::new();
            let mut until = 0u64;
            for _ in 0..500 {
                now += rand() % 120;
                let reach = rand() % 3 == 0;
                *unreachable.lock().unwrap() = reach;
                let before = tries.load(Relaxed);
                assert!(s.lister("nas", 4, t0 + Duration::from_secs(now)).is_none());
                let tried = tries.load(Relaxed) > before;
                assert_eq!(tried, now >= until, "seed {seed} at {now}");
                if tried {
                    let srv = s.server("nas");
                    let st = srv.state.lock().unwrap();
                    until = (st.waits.down_until.unwrap() - t0).as_secs();
                    if !reach {
                        refused_at.push(now);
                    }
                }
            }
            for w in refused_at.windows(2) {
                assert!(w[1] - w[0] >= 600, "seed {seed}: {refused_at:?}");
            }
        }
    }

    /// From many threads at once, a server with no connection is signed in to once.
    #[test]
    fn threads_asking_at_once_sign_in_once() {
        let tries = Arc::new(AtomicUsize::new(0));
        let t = tries.clone();
        let s = Servers::new(Box::new(move |_| {
            t.fetch_add(1, Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            Err(io::Error::other("refused"))
        }));
        std::thread::scope(|sc| {
            for _ in 0..8 {
                sc.spawn(|| {
                    assert!(matches!(s.list("nas", "a", "", 4), Listed::Unavailable));
                });
            }
        });
        assert_eq!(tries.load(Relaxed), 1);
    }
}

/// Bounded proofs, run with `cargo kani -p smbwalk` (the deep tier). Times are whole seconds
/// from an origin, as `Duration`s.
#[cfg(kani)]
mod proofs {
    use super::*;

    /// Steps in the sequences the proofs try: enough for every wait to have doubled from
    /// its first to its most and to cross a success, kept small for the solver.
    const STEPS: usize = 6;

    fn secs(s: u32) -> Duration {
        Duration::from_secs(u64::from(s))
    }

    /// Whatever the order of refused sign-ins, unreachable tries and successes, and whenever
    /// the walk asks: nothing is tried while the server is left alone, a refused sign-in is
    /// followed by no try for at least `RETRY_AFTER` (so a NAS sees at most one refused sign-in
    /// from us in any ten minutes: Synology blocks at 10 in 5), every wait is between
    /// `REACH_AFTER` and `MOST_WAIT`, and one after an unreachable try at most `RETRY_AFTER`.
    #[kani::proof]
    #[kani::unwind(7)]
    fn refused_sign_ins_are_never_closer_than_the_first_wait() {
        let mut w: Waits<Duration> = Waits::default();
        let mut now = Duration::ZERO;
        let mut last_refused: Option<Duration> = None;
        for _ in 0..STEPS {
            // Up to five hours between asks: past every wait.
            let gap: u32 = kani::any();
            kani::assume(gap <= 5 * 3600);
            now += secs(gap);
            if !w.may_try(now) {
                continue;
            }
            if let Some(r) = last_refused {
                assert!(now - r >= RETRY_AFTER);
            }
            match kani::any::<u8>() % 3 {
                0 => w.connected(),
                1 => {
                    let wait = w.failed(now, true);
                    assert!(REACH_AFTER <= wait && wait <= RETRY_AFTER);
                    assert!(!w.may_try(now + wait - Duration::from_secs(1)));
                }
                _ => {
                    let wait = w.failed(now, false);
                    assert!(RETRY_AFTER <= wait && wait <= MOST_WAIT);
                    assert!(!w.may_try(now + wait - Duration::from_secs(1)));
                    last_refused = Some(now);
                }
            }
            assert!(w.may_try(now + MOST_WAIT));
        }
    }

    /// Refused sign-ins in a row wait 10 minutes, then twice as long each time, up to four
    /// hours; a success starts over from 10 minutes.
    #[kani::proof]
    #[kani::unwind(7)]
    fn waits_double_to_the_most_and_start_over_after_a_success() {
        let mut w: Waits<Duration> = Waits::default();
        let mut expect = RETRY_AFTER;
        let mut now = Duration::ZERO;
        for _ in 0..STEPS {
            if kani::any() {
                w.connected();
                expect = RETRY_AFTER;
                continue;
            }
            let wait = w.failed(now, false);
            assert_eq!(wait, expect);
            expect = (expect * 2).min(MOST_WAIT);
            now += wait;
        }
    }

    /// A server never gets more connections than the most it may have, nor one while the last
    /// added is under a second old, nor any once one failed, nor any with fewer than
    /// `GROW_AT` folders waiting on the least busy.
    #[kani::proof]
    fn growing_stays_within_the_most() {
        let (in_flight, connections, most): (usize, usize, usize) =
            (kani::any(), kani::any(), kani::any());
        let full: bool = kani::any();
        let since: Option<Duration> = if kani::any() {
            Some(Duration::from_millis(kani::any::<u16>().into()))
        } else {
            None
        };
        if grow(in_flight, connections, most, full, since) {
            assert!(connections < most.max(1));
            assert!(!full);
            assert!(in_flight >= GROW_AT);
            assert!(since.is_none_or(|d| d >= GROW_EVERY));
        }
    }
}
