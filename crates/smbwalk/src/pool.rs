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
//!
//! An old or small NAS may take our sign-in and then serve us badly. It is not for the person to
//! find that out and turn our client off, so each such server is left to Windows' client for a
//! while, and tried again later, the waits doubling:
//! - it drops the connection while we list, soon after each sign-in (`Waits::lost`);
//! - it says nothing on a connection for a while (`lister::SILENT_AFTER`), heard again soon or
//!   not: one that answers late each time would hold up the walk each time;
//! - it answers folder after folder on a share with errors that are not about the folder
//!   (`ODD_IN_ROW`): each is listed by Windows' client after ours, so at best at half the
//!   speed;
//! - it says it is too busy though nothing else of ours is in flight: that is not our load.
//!
//! A server that answers us well but slower than it answers Windows' client is not found out:
//! nothing compares the two.
//!
//! Connecting has a thread of its own, and a folder waits for it no longer than for an answer:
//! a NAS with only the older port open, or one that ignores SMB 2, would otherwise hold up the
//! whole walk at each try.

use crate::conn::Conn;
use crate::lister::{Keep, Lister, BUSY, LOST, SILENT};
use crate::wire::Entry;
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a server we could not connect to is left alone after its first failure.
pub const RETRY_AFTER: Duration = Duration::from_secs(600);
/// The longest a server is left alone: the wait doubles up to this.
pub const MOST_WAIT: Duration = Duration::from_secs(4 * 3600);
/// How long a server we could not reach is left alone after the first failure.
pub const REACH_AFTER: Duration = Duration::from_secs(30);
/// Folders waiting on the least busy connection that call for another connection. Few, since a
/// Samba server works through one connection's folders one after another: with a slow disk under
/// it, a walk on one connection queues at a few in flight, which holds the walk's own limit
/// there (`ingest::flight`), and it often had 16 late or never. With 4, 8,000 folders of Samba
/// 3.6 and of 4.2 on simulated hard drives, both walked at once, took 8.8 s on average, with 16
/// 13.1 s; on a processor held to a tenth of a core, 33 s and 27 s, where one connection and four
/// round trips a folder took 32 s (2026-12-27).
pub const GROW_AT: usize = 4;
/// The least time between two connections added to one server, so that one burst of folders
/// adds one connection, and the next is added only if they still wait.
const GROW_EVERY: Duration = Duration::from_secs(1);
/// Folders of a share in a row that the server answered with an error not about the folder,
/// after which the share is left alone for a while.
pub const ODD_IN_ROW: u32 = 16;
/// A connection that lasted this long before it was lost served us well: one made anew is not
/// waited for.
pub const LASTED: Duration = RETRY_AFTER;

/// Makes a signed-in connection to a server, connected to no share (`Conn::connect`).
pub type Connect = dyn Fn(&str) -> io::Result<Conn> + Send + Sync;

/// The connections to every server, made on first use.
pub struct Servers {
    connect: Arc<Connect>,
    keep: Keep,
    servers: Mutex<HashMap<String, Arc<Server>>>,
}

#[derive(Default)]
struct Server {
    state: Mutex<State>,
    /// Told when a try to connect is over.
    tried: Condvar,
}

#[derive(Default)]
struct State {
    /// Each connection, and when it was asked for.
    listers: Vec<(Arc<Lister>, Instant)>,
    /// Since when a thread is connecting (by the clock, not a caller's `now`): one sign-in at a
    /// time, whoever asks.
    connecting: Option<Instant>,
    /// A try to connect failed, or a connection was lost: nobody waits for the next, but the
    /// one who starts it.
    failed: bool,
    waits: Waits<Instant>,
    grown_at: Option<Instant>,
    /// When another connection may be added for speed after one that failed.
    grow_waits: Waits<Instant>,
    /// When the server may be asked again after it went silent, its connections kept.
    silence: Waits<Instant>,
    /// Shares, in lower case, whose last folders failed oddly (`ODD_IN_ROW`): how many in a
    /// row, and when the share may be tried again.
    odd: HashMap<String, (u32, Waits<Instant>)>,
}

impl State {
    /// Let go of the connections that were lost, and make none for a while if they did not
    /// last: no first one, if none is left, and no more for speed. One closed for being idle
    /// served to the end.
    fn drop_lost(&mut self, now: Instant) {
        let mut lived = None;
        self.listers.retain(|(l, since)| {
            if l.lost() {
                let to_the_end = l.idled().then_some(LASTED);
                let age = now.saturating_duration_since(*since);
                lived = lived.max(to_the_end.or(Some(age)));
                self.failed |= to_the_end.is_none();
            }
            !l.lost()
        });
        if let Some(lived) = lived {
            self.grow_waits.lost(now, lived);
            if self.listers.is_empty() {
                self.waits.lost(now, lived);
            }
        }
    }
}

impl Server {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Make a connection on a thread of its own, asked for at `now`; `State::connecting` is
    /// set, and `more` says it is one added for speed.
    fn connect(
        self: &Arc<Self>,
        make: &Arc<Connect>,
        keep: Keep,
        name: &str,
        now: Instant,
        more: bool,
    ) {
        let (s, make, name) = (self.clone(), make.clone(), name.to_string());
        let run = move || {
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(&name)))
                .unwrap_or_else(|_| Err(io::Error::other("connecting panicked")))
                .and_then(|c| Lister::keeping(c, keep));
            s.connected(made, now, more);
        };
        let thread = std::thread::Builder::new().name("dizzy-smb-connect".into());
        if let Err(e) = thread.spawn(run) {
            // The server saw nothing of it.
            self.connected(Err(io::Error::other(crate::conn::Unreached(e))), now, more);
        }
    }

    fn connected(&self, made: io::Result<Lister>, now: Instant, more: bool) {
        let mut st = self.state();
        let st = &mut *st;
        st.connecting = None;
        let waits = if more {
            &mut st.grow_waits
        } else {
            &mut st.waits
        };
        match made {
            Ok(new) => {
                waits.connected();
                st.failed = false;
                st.listers.push((Arc::new(new), now));
            }
            Err(e) => {
                waits.failed(now, crate::conn::unreached(&e));
                st.failed |= !more;
            }
        }
        self.tried.notify_all();
    }

    /// Whether folders of `share` are to be asked for at `now` (`ODD_IN_ROW`).
    fn takes(&self, share: &str, now: Instant) -> bool {
        let st = self.state();
        st.odd.get(share).is_none_or(|(_, w)| w.may_try(now))
    }

    /// The server listed a folder of `share`, or failed it oddly.
    fn listed(&self, share: &str, odd: bool, now: Instant) {
        let mut st = self.state();
        if !odd {
            st.odd.remove(share);
            return;
        }
        let (in_row, waits) = st.odd.entry(share.to_string()).or_default();
        *in_row = in_row.saturating_add(1);
        // Others in flight fail with it: one wait for all of them.
        if *in_row >= ODD_IN_ROW && waits.may_try(now) {
            waits.failed(now, true);
        }
    }

    /// The server said nothing to a folder asked for at `now`.
    fn silent(&self, now: Instant) {
        self.state().silence.silent(now);
    }

    /// Whether no folder is asked for on any connection.
    fn idle(&self) -> bool {
        self.state().listers.iter().all(|(l, _)| l.in_flight() == 0)
    }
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
    /// The same for a connection lost soon after it was made. Signing in does not reset it.
    lost_wait: Option<Duration>,
}

impl<T> Default for Waits<T> {
    fn default() -> Self {
        Waits {
            down_until: None,
            wait: None,
            reach_wait: None,
            lost_wait: None,
        }
    }
}

impl<T: Copy + Ord + std::ops::Add<Duration, Output = T>> Waits<T> {
    /// Whether the server may be tried at `now`.
    pub(crate) fn may_try(&self, now: T) -> bool {
        self.down_until.is_none_or(|until| now >= until)
    }

    /// Connected and signed in: the next failure to connect waits as the first did.
    pub(crate) fn connected(&mut self) {
        *self = Waits {
            lost_wait: self.lost_wait,
            ..Waits::default()
        };
    }

    /// A connection was lost at `now` with folders asked for, `lived` after it was made. One
    /// that lasted is made again at once: a session expires, a NAS restarts. A server that
    /// drops each soon is left alone, `REACH_AFTER` at first, then doubling up to
    /// `RETRY_AFTER`. Others lost in that wait are the same failure.
    pub(crate) fn lost(&mut self, now: T, lived: Duration) {
        if lived >= LASTED {
            self.lost_wait = None;
        } else if self.may_try(now) {
            let wait = self.lost_wait.unwrap_or(REACH_AFTER);
            self.lost_wait = Some((wait * 2).min(RETRY_AFTER));
            self.down_until = Some(now + wait);
        }
    }

    /// The server said nothing to a folder asked for at `now`: as for a connection lost, but
    /// that it did well since the last wait ended, for `LASTED`, only starts the waits over.
    pub(crate) fn silent(&mut self, now: T) {
        if self.down_until.is_some_and(|until| now >= until + LASTED) {
            self.lost_wait = None;
        }
        self.lost(now, Duration::ZERO);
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
/// `starved`: they wait for credits, which each connection is granted its own of, and which
/// keep a walk from ever having `GROW_AT` in flight.
pub(crate) fn grow(
    in_flight: usize,
    starved: bool,
    connections: usize,
    most: usize,
    full: bool,
    since_grown: Option<Duration>,
) -> bool {
    (in_flight >= GROW_AT || starved)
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
        Servers::keeping(connect, Keep::default())
    }

    /// `new`, with each connection kept as `keep` says.
    pub fn keeping(connect: Box<Connect>, keep: Keep) -> Servers {
        Servers {
            connect: connect.into(),
            keep,
            servers: Mutex::new(HashMap::new()),
        }
    }

    /// The entries of `path` (`a\b`, or "" for its top) on `share` of `server`, on one of at
    /// most `most` connections to the server.
    pub fn list(&self, server: &str, share: &str, path: &str, most: usize) -> Listed {
        self.list_at(server, share, path, most, Instant::now())
    }

    /// `list`, at a time of the caller's (`now`), for tests of the waits.
    #[doc(hidden)]
    pub fn list_at(
        &self,
        server: &str,
        share: &str,
        path: &str,
        most: usize,
        now: Instant,
    ) -> Listed {
        let s = self.server(server);
        let key = share.to_lowercase();
        if !s.takes(&key, now) {
            return Listed::Unavailable;
        }
        let Some(l) = self.lister(server, most, now) else {
            return Listed::Unavailable;
        };
        let alone = s.idle();
        let got = l.list_in(share, path);
        match got.as_ref().map_err(io::Error::kind) {
            Err(LOST) => return Listed::Unavailable,
            Err(SILENT) => {
                s.silent(now);
                return Listed::Unavailable;
            }
            // Too busy for this one folder: not for what we ask of it.
            Err(BUSY) if alone && s.idle() => {
                s.listed(&key, true, now);
                return Listed::Unavailable;
            }
            // `status_error`'s kind for a status that is not about the folder.
            Err(io::ErrorKind::Other) => s.listed(&key, true, now),
            Ok(_) => s.listed(&key, false, now),
            Err(_) => {}
        }
        Listed::Done(got)
    }

    /// Connections open now to `server`, for tests and reports.
    pub fn connections(&self, server: &str) -> usize {
        let s = self.server(server);
        let st = s.state();
        st.listers.iter().filter(|(l, _)| !l.lost()).count()
    }

    fn server(&self, server: &str) -> Arc<Server> {
        let mut all = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        all.entry(server.to_lowercase()).or_default().clone()
    }

    /// The connection to list on: the least busy one that is not silent, after asking for
    /// another if the walk keeps enough folders waiting on each. `None` while the server is
    /// left alone, or silent, or takes long to connect to.
    fn lister(&self, server: &str, most: usize, now: Instant) -> Option<Arc<Lister>> {
        let s = self.server(server);
        let mut mine = false;
        let mut st = s.state();
        if !st.silence.may_try(now) {
            return None;
        }
        loop {
            st.drop_lost(now);
            let heard = st.listers.iter().map(|(l, _)| l).filter(|l| !l.silent());
            if let Some(l) = heard.min_by_key(|l| l.in_flight()).cloned() {
                let since = st.grown_at.map(|at| now.saturating_duration_since(at));
                let full = !st.grow_waits.may_try(now);
                let n = st.listers.len();
                if st.connecting.is_none() && grow(l.in_flight(), l.starved(), n, most, full, since)
                {
                    // The folders list on the connections there are meanwhile.
                    st.connecting = Some(Instant::now());
                    st.grown_at = Some(now);
                    drop(st);
                    s.connect(&self.connect, self.keep, server, now, true);
                }
                return Some(l);
            }
            if !st.listers.is_empty() {
                return None;
            }
            if st.connecting.is_none() {
                if !st.waits.may_try(now) {
                    return None;
                }
                st.connecting = Some(Instant::now());
                mine = true;
                drop(st);
                s.connect(&self.connect, self.keep, server, now, false);
                st = s.state();
            } else if st.failed && !mine {
                return None;
            }
            // The first connection, or one after all were lost: wait for the one sign-in, then
            // look again. Not `silent_after` for each folder, but for all of them.
            while let Some(began) = st.connecting {
                let left = self.keep.silent_after.saturating_sub(began.elapsed());
                if left.is_zero() {
                    return None;
                }
                let waited = s.tried.wait_timeout(st, left);
                st = waited.unwrap_or_else(|e| e.into_inner()).0;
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

    /// A server whose connections do not last is left alone longer each time, though it takes
    /// every sign-in; one lost after it lasted is made again at once.
    #[test]
    fn connections_that_do_not_last_are_waited_for_longer_each_time() {
        let t0 = Instant::now();
        let mut w: Waits<Instant> = Waits::default();
        let mut now = t0;
        for wait in [30, 60, 120, 240, 480, 600, 600] {
            let wait = Duration::from_secs(wait);
            w.connected();
            assert!(w.may_try(now));
            w.lost(now, Duration::from_secs(9));
            w.lost(now, Duration::from_secs(9));
            assert!(!w.may_try(now + wait - Duration::from_secs(1)));
            now += wait;
            assert!(w.may_try(now));
        }
        w.connected();
        w.lost(now, LASTED);
        assert!(w.may_try(now));
        w.lost(now, Duration::ZERO);
        assert!(w.may_try(now + REACH_AFTER), "from the start again");
    }

    /// Silences double the wait too, whoever else met the same one; ten good minutes start over.
    #[test]
    fn a_server_that_goes_silent_again_is_left_alone_longer() {
        let mut w: Waits<Instant> = Waits::default();
        let mut now = Instant::now();
        for wait in [30, 60, 120, 240, 480, 600, 600] {
            let wait = Duration::from_secs(wait);
            w.silent(now);
            w.silent(now);
            assert!(!w.may_try(now + wait - Duration::from_secs(1)));
            now += wait;
            assert!(w.may_try(now));
        }
        now += LASTED;
        w.silent(now);
        assert!(!w.may_try(now + REACH_AFTER - Duration::from_secs(1)));
        assert!(w.may_try(now + REACH_AFTER));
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

    /// Whatever connections are lost, and whenever: a server whose connection did not last is
    /// left alone for a while, never past `RETRY_AFTER`, longer each time until one lasts,
    /// however often the sign-in works in between.
    #[kani::proof]
    #[kani::unwind(7)]
    fn connections_that_do_not_last_are_made_less_and_less_often() {
        let mut w: Waits<Duration> = Waits::default();
        let mut now = Duration::ZERO;
        let mut expect = REACH_AFTER;
        for _ in 0..STEPS {
            w.connected();
            assert!(w.may_try(now));
            if kani::any() {
                w.lost(now, LASTED);
                assert!(w.may_try(now));
                expect = REACH_AFTER;
                continue;
            }
            w.lost(now, Duration::ZERO);
            // Another, lost with it.
            w.lost(now, Duration::ZERO);
            assert!(!w.may_try(now + expect - Duration::from_secs(1)));
            now += expect;
            assert!(w.may_try(now));
            expect = (expect * 2).min(RETRY_AFTER);
        }
    }

    /// A server never gets more connections than the most it may have, nor one while the last
    /// added is under a second old, nor any once one failed, nor any with fewer than
    /// `GROW_AT` folders waiting on the least busy unless they wait for credits.
    #[kani::proof]
    fn growing_stays_within_the_most() {
        let (in_flight, connections, most): (usize, usize, usize) =
            (kani::any(), kani::any(), kani::any());
        let (full, starved): (bool, bool) = (kani::any(), kani::any());
        let since: Option<Duration> = if kani::any() {
            Some(Duration::from_millis(kani::any::<u16>().into()))
        } else {
            None
        };
        if grow(in_flight, starved, connections, most, full, since) {
            assert!(connections < most.max(1));
            assert!(!full);
            assert!(in_flight >= GROW_AT || starved);
            assert!(since.is_none_or(|d| d >= GROW_EVERY));
        }
    }
}
