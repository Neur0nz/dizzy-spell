//! How many listings to keep in flight on a network share, found while listing.
//!
//! Listing a share waits on round trips, not on this machine: a walk takes about (folders x
//! round trips per folder x round-trip time) / listings in flight. More in flight hide the
//! latency until something fills up: the server's disks or CPU, the link, or this machine.
//! Past that point more in flight only lengthen a queue, which makes every listing slower,
//! everyone else's requests to that server too. The right number depends on the server (a
//! Windows server with SMB credits to spare takes hundreds; a NAS with one spinning disk, a few)
//! and changes with its load, so it is measured, not set.
//!
//! The signal is latency, as in delay-based congestion control (TCP Vegas, LEDBAT in RFC 6817).
//! Each round (as many listings as are allowed in flight, so about one
//! listing's time) is summed up by its lower quartile: listings differ in their own cost (a
//! large folder takes more round trips, a deep path more lookups), but every one waits in a
//! queue, the quickest too. The base is the least quartile of the last ten minutes: the latency
//! with no queue. Each round compares its quartile with the base:
//!
//! - near the base (`GROW_BELOW`): nothing queues, so allow more. At first the limit doubles
//!   each round (as TCP's slow start); after the first rise, it grows by an eighth.
//! - well above it (`SHRINK_ABOVE`): listings queue, so cut the limit in proportion, by at
//!   most half.
//! - in between: hold. A little queue keeps the server busy between a listing's round trips.
//!
//! A server also gets slower on its own: a NAS answers folders its cache holds in a
//! millisecond and seeks its disks for the rest, and a stretch of large folders takes more
//! round trips each. That is not a queue, and cutting the limit for it would list one folder at
//! a time for as long as the stretch lasts. So the round after a cut is a test: if the cut did
//! not shorten the listings (they kept more than halfway to their old quartile), that latency
//! is the new base and the limit goes back to where it was. A cut lowers the limit by at least
//! one, so that there is something to test; a slow round at the least limit has nothing of
//! ours queued, so it is the base.
//!
//! A round counts only the listings that started under its limit, once as many were in flight
//! as it allows. After a change, the listings still in flight from before waited in another
//! queue (after a cut, the longer one the cut was for), and those let in while the queue
//! filled up to a higher limit waited in a shorter one. Counted, they make a cut look as if it
//! had not helped, and a real queue then becomes the base, round after round. While the limit
//! has not filled since it changed (fewer folders at hand than it allows), the listings that
//! started since the change count, so that the rounds go on.
//!
//! A listing that the share broke off (`failed::pushes_back`: the connection dropped, timed
//! out) halves the limit, as a loss does in TCP. One that failed for the folder's own reason
//! (no permission, gone, a name the system cannot open) is not counted: a server with many
//! folders we may not read is not a busy one. Nor is one that breaks off a listing now and then:
//! only a round in which one in `LOSS_SHARE` did halves the limit, since a dropped connection
//! or an overwhelmed server fails many at once, and a few folders on a bad sector or behind a
//! dead link would otherwise keep the whole share at one listing at a time. The latency of
//! those is not counted either: they took what a timeout takes, or nothing. A round in which no listing had to
//! wait for room, and the limit was never reached, says nothing about a higher limit, so it
//! does not raise it (TCP's congestion-window validation): a walk that has few folders left
//! keeps the limit it found.

use crate::outage::{Gate, Outage};
use std::collections::VecDeque;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

// Under `--cfg shuttle` this module's own tests run on shuttle's locks and threads, which
// choose the schedule (`shuttle_tests`).
#[cfg(all(test, shuttle))]
use shuttle::{
    sync::{atomic::AtomicUsize, Condvar, Mutex, MutexGuard},
    thread,
};
#[cfg(not(all(test, shuttle)))]
use std::{
    sync::{atomic::AtomicUsize, Condvar, Mutex, MutexGuard},
    thread,
};

/// A round's quartile below this many times the base raises the limit...
const GROW_BELOW: f64 = 1.5;
/// ...and above this many times lowers it to bring the quartile back to `TARGET` times the base.
const SHRINK_ABOVE: f64 = 2.5;
const TARGET: f64 = 2.0;
/// The base is the least round quartile of the last this many minutes, so it follows a link that
/// got slower for good (Wi-Fi to a VPN), as LEDBAT's base delay history does.
const BASE_MINUTES: usize = 10;
/// Where the limit starts. Low, because the base must be measured before anything queues: a
/// start past what the server takes measures a queue as the base, and then holds it.
pub const START: usize = 2;
/// After this long with nothing in flight, the next listing starts again from `START`, as TCP
/// restarts after idle (RFC 5681, 4.1): the limit found an hour ago says little about the
/// server's load now, and starting there would measure a queue as the base.
const IDLE_RESTART: Duration = Duration::from_secs(60);
/// A listing or stat quicker than this was answered by a cache on this machine (CIFS keeps
/// attributes for a second), not by the server: it says nothing of the share's latency. A
/// round trip on a LAN takes a few hundred microseconds.
const CACHED_BELOW: Duration = Duration::from_micros(100);
/// How often one that waits for room asks whether it is still wanted.
const ASK_STOP: Duration = Duration::from_millis(50);
/// Fewer listings than this in a round decide nothing: the quartile of two is noise.
const MIN_ROUND: usize = 8;

/// A round halves the limit when at least one in this many of its listings broke off.
const LOSS_SHARE: usize = 4;

/// Rounds held at what a busy server took (`Control::refused`) before trying one more: one
/// refused listing in this many rounds.
const PROBE_ROUNDS: u32 = 8;

/// The limit, from the latencies of listings: the part of `Flight` that holds no lock and
/// reads no clock, so that its tests can feed it any server.
#[derive(Clone, Debug)]
pub struct Control {
    min: usize,
    max: usize,
    limit: usize,
    /// Doubling each round, until the first round well above the base.
    slow_start: bool,
    /// Latencies of this round's listings, in microseconds.
    round: Vec<u32>,
    /// Whether the limit held a listing back this round.
    limited: bool,
    /// Listings that broke off this round, and whether they were enough to count
    /// (`LOSS_SHARE`), set as the round ends.
    broke_off: usize,
    failed: bool,
    /// The least round quartile of each recent minute: (minute, microseconds). Each round
    /// offers the greater of its quartile and the last round's, so that one round of
    /// unusually quick listings (folders served from a cache) does not set the base.
    bases: VecDeque<(u64, u32)>,
    /// The last round's quartile.
    last: Option<u32>,
    /// The most the limit has been.
    peak: usize,
    /// The limit and quartile of the round before the last cut, until the round after it ends.
    cut: Option<(usize, u32)>,
    /// What a busy server last took before it refused one more (`refused`), and the rounds
    /// ended at that limit since: growth stops there for `PROBE_ROUNDS` rounds, then tries one
    /// more. A round that ends above it without a refusal shows the server takes more now.
    refused_at: Option<(usize, u32)>,
    /// Whether as many as the limit have been in flight since it last changed.
    full: bool,
    /// Counts changes of the limit, and its filling up after each. A listing is stamped with
    /// it when it starts (`epoch`), and one stamped with an older count is not a sample: it
    /// started under another limit, or while the queue was still filling up to this one.
    epoch: u64,
}

impl Control {
    /// Start at `start` listings in flight, and stay within `min..=max`.
    pub fn new(start: usize, min: usize, max: usize) -> Control {
        let min = min.max(1);
        let max = max.max(min);
        let limit = start.clamp(min, max);
        Control {
            min,
            max,
            limit,
            slow_start: true,
            round: Vec::with_capacity(limit.max(MIN_ROUND)),
            limited: false,
            broke_off: 0,
            failed: false,
            bases: VecDeque::with_capacity(BASE_MINUTES + 1),
            last: None,
            peak: limit,
            cut: None,
            refused_at: None,
            full: true,
            epoch: 0,
        }
    }

    /// How many listings may be in flight now.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// The most the limit has been.
    pub fn peak(&self) -> usize {
        self.peak
    }

    /// What to stamp a listing that starts now with, and give back to `sample` when it ends.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The base latency now, if a round has ended.
    pub fn base(&self) -> Option<Duration> {
        self.bases
            .iter()
            .map(|&(_, b)| b)
            .min()
            .map(|us| Duration::from_micros(us.into()))
    }

    /// The last round's lower quartile of latency: what a listing waits now.
    pub fn last(&self) -> Option<Duration> {
        self.last.map(|us| Duration::from_micros(us.into()))
    }

    /// Start again from `START`, keeping the base while it is recent.
    pub fn restart(&mut self) {
        self.limit = START.clamp(self.min, self.max);
        self.slow_start = true;
        self.round.clear();
        self.limited = false;
        self.broke_off = 0;
        self.failed = false;
        self.last = None;
        self.cut = None;
        self.refused_at = None;
        // Nothing is in flight, so no listing started under another limit.
        self.full = true;
    }

    /// A listing could not start because `limit` were in flight, or it was the one that
    /// reached the limit. The first time since the limit changed, the round starts over: the
    /// listings so far started while fewer were in flight (see `epoch`). Until then they count,
    /// so that a walk with fewer folders at hand than the limit still has rounds.
    pub fn held_back(&mut self) {
        self.limited = true;
        if !self.full {
            self.full = true;
            self.epoch += 1;
            self.round.clear();
        }
    }

    /// The server is back after an outage: what it took before says little of what it takes
    /// now, while it starts up. As `restart`, and listings from before are no samples.
    fn back(&mut self) {
        self.restart();
        self.epoch += 1;
    }

    /// A listing stamped with `epoch` was refused by a server too busy to take it (SMB's
    /// STATUS_INSUFFICIENT_RESOURCES and kin) while `accepted` others were in flight: the
    /// server took those, so the limit is cut to them at once, rather than halved at the end
    /// of the round as for a listing that broke off. A Windows server refuses past 64 waiting
    /// requests (MS-SMB2 note 243); halving from 70 left it at 35, cutting leaves it at 64.
    /// Always at least one less than the limit, so that each refusal is heard; not below the
    /// least. Refusals of listings that started under an older limit are not counted: the
    /// cut already took them in. The round starts over, and slow start ends.
    pub fn refused(&mut self, accepted: usize, epoch: u64) {
        if epoch != self.epoch {
            return;
        }
        let next = accepted
            .min(self.limit.saturating_sub(1))
            .clamp(self.min, self.max);
        self.slow_start = false;
        self.round.clear();
        self.limited = false;
        self.broke_off = 0;
        self.failed = false;
        self.cut = None;
        self.refused_at = Some((next, 0));
        // Changed or not (already at the least), listings in flight now are no samples of it.
        if next == self.limit {
            self.epoch += 1;
        }
        self.set_limit(next);
    }

    /// A listing stamped with `epoch` ended at `minute` (of any clock), after `latency`;
    /// `failed` when the share broke it off. Ends the round when it is full, and may change the
    /// limit. A listing from an older epoch counts only if it failed: its latency is that of
    /// another queue than the limit makes now.
    pub fn sample(&mut self, minute: u64, latency: Duration, failed: bool, epoch: u64) {
        if epoch != self.epoch && !failed {
            return;
        }
        if latency < CACHED_BELOW && !failed {
            return;
        }
        if failed {
            self.broke_off += 1;
        } else {
            let us = u32::try_from(latency.as_micros())
                .unwrap_or(u32::MAX)
                .max(1);
            self.round.push(us);
        }
        if self.round.len() + self.broke_off >= self.limit.max(MIN_ROUND) {
            self.end_round(minute);
        }
    }

    fn end_round(&mut self, minute: u64) {
        let broke_off = std::mem::take(&mut self.broke_off);
        self.failed = broke_off * LOSS_SHARE >= self.round.len() + broke_off;
        if self.round.is_empty() {
            // Nothing measured: only the cut. The base and what `decide` keeps of the last
            // round stand.
            self.limited = false;
            self.failed = false;
            self.slow_start = false;
            self.cut = None;
            self.set_limit((self.limit / 2).max(self.min));
            return;
        }
        // The lower quartile, not the median: listings differ in their own cost (a large folder
        // takes more round trips, a deep path more lookups), and the quickest of a round show
        // the queue, which every listing waits in, without that mix.
        let q = self.round.len() / 4;
        let quartile = *self.round.select_nth_unstable(q).1;
        self.round.clear();
        self.decide(minute, quartile);
    }

    /// The limit for the next round, from this round's lower quartile, and the bases kept.
    /// Apart from `end_round` so that a proof can take any quartile without the selection,
    /// which is the standard library's and most of what the solver would spend.
    fn decide(&mut self, minute: u64, quartile: u32) {
        let offer = quartile.max(self.last.replace(quartile).unwrap_or(quartile));
        match self.bases.back_mut() {
            Some((m, b)) if *m == minute => *b = (*b).min(offer),
            _ => self.bases.push_back((minute, offer)),
        }
        while self
            .bases
            .front()
            .is_some_and(|&(m, _)| m + (BASE_MINUTES as u64) <= minute)
        {
            self.bases.pop_front();
        }
        let (limited, failed) = (self.limited, self.failed);
        self.limited = false;
        self.failed = false;
        // A cut that did not shorten the listings shows they were not queueing: the server got
        // slower on its own (its disks seek for folders its cache does not hold, a stretch of
        // larger folders), and fewer in flight would only list fewer at a time. Take the new
        // latency as the base and go back to the limit before the cut. Had the listings
        // queued, the cut would have shortened them in proportion; halfway is the line. This
        // round holds only listings that started after the cut (see `epoch`). Going back is
        // this round's change, so it does not grow as well (`limited` is spent), and `peak`
        // already holds `before`.
        if let Some((before, q)) = self.cut.take() {
            let f = self.limit as f64 / before as f64;
            if !failed && f64::from(quartile) >= f64::from(q) * (1.0 + f) / 2.0 {
                self.rebase(minute, quartile);
                self.set_limit(before);
                return;
            }
        }
        let base = self.bases.iter().map(|&(_, b)| b).min().unwrap_or(quartile);
        let ratio = f64::from(quartile) / f64::from(base);
        let l = self.limit as f64;
        let next = if failed {
            self.slow_start = false;
            l / 2.0
        } else if ratio > SHRINK_ABOVE {
            // In proportion, by at most half and at least one, so the next round can test it.
            self.slow_start = false;
            (l * (TARGET / ratio).max(0.5)).min(l - 1.0)
        } else if ratio >= GROW_BELOW {
            self.slow_start = false;
            l
        } else if !limited {
            l
        } else if self.slow_start {
            l * 2.0
        } else {
            l + (l / 8.0).max(1.0)
        };
        let mut next = (next.round() as usize).clamp(self.min, self.max);
        if let Some((at, rounds)) = self.refused_at {
            if self.limit > at && !failed {
                // A whole round above what the server took, none refused: it takes more now.
                self.refused_at = None;
            } else if next > at {
                // Hold at what the server took, and try one more now and then: each try past
                // its limit costs one refused listing.
                next = if self.limit < at {
                    // Below it (latency cut it since): grow back to it as usual.
                    at
                } else if rounds + 1 >= PROBE_ROUNDS {
                    self.refused_at = Some((at, 0));
                    (at + 1).min(self.max)
                } else {
                    self.refused_at = Some((at, rounds + 1));
                    at
                };
            }
        }
        if !failed && ratio > SHRINK_ABOVE {
            if next < self.limit {
                self.cut = Some((self.limit, quartile));
            } else {
                // At the least in flight already, nothing of ours queues: this is the base.
                self.rebase(minute, quartile);
            }
        }
        self.set_limit(next);
        self.peak = self.peak.max(self.limit);
    }

    /// Change the limit; the listings in flight are no samples of it.
    fn set_limit(&mut self, limit: usize) {
        if limit != self.limit {
            self.limit = limit;
            self.full = false;
            self.epoch += 1;
        }
    }

    /// The latency with nothing queued is `quartile` from now on: the older, quicker rounds
    /// are forgotten.
    fn rebase(&mut self, minute: u64, quartile: u32) {
        self.bases.clear();
        self.bases.push_back((minute, quartile));
    }
}

/// Room for listings in flight on a share, as `Control` decides: `enter` before a listing,
/// `Ticket::end` after it. Shared by every thread listing that share.
#[derive(Debug)]
pub struct Flight {
    s: Mutex<State>,
    /// Whether the server answers at all, apart from how fast.
    outage: Mutex<Outage>,
    room: Condvar,
    began: Instant,
}

#[derive(Debug)]
struct State {
    c: Control,
    in_flight: usize,
    /// When the last listing ended.
    idle_since: Option<Instant>,
}

impl Flight {
    /// Start at `start` in flight, within `min..=max`.
    pub fn new(start: usize, min: usize, max: usize) -> Flight {
        Flight {
            s: Mutex::new(State {
                c: Control::new(start, min, max),
                in_flight: 0,
                idle_since: None,
            }),
            outage: Mutex::new(Outage::default()),
            room: Condvar::new(),
            began: Instant::now(),
        }
    }

    /// Wait for room, then take it for one listing.
    pub fn enter(&self) -> Ticket<'_> {
        self.enter_until(None).expect("nothing stops it")
    }

    /// `enter`, but give up once `stop` says that nobody wants it any more.
    pub fn enter_unless(&self, stop: &dyn Fn() -> bool) -> Option<Ticket<'_>> {
        self.enter_until(Some(stop))
    }

    fn enter_until(&self, stop: Option<&dyn Fn() -> bool>) -> Option<Ticket<'_>> {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        if s.in_flight == 0 && s.idle_since.is_some_and(|t| t.elapsed() >= IDLE_RESTART) {
            s.c.restart();
        }
        if s.in_flight >= s.c.limit() {
            s.c.held_back();
            while s.in_flight >= s.c.limit() {
                let Some(stop) = stop else {
                    s = self.room.wait(s).unwrap_or_else(|e| e.into_inner());
                    continue;
                };
                if stop() {
                    drop(s);
                    // The room this one may have been woken for is another's.
                    self.room.notify_one();
                    return None;
                }
                let waited = self.room.wait_timeout(s, ASK_STOP);
                s = waited.unwrap_or_else(|e| e.into_inner()).0;
            }
        }
        s.in_flight += 1;
        if s.in_flight == s.c.limit() {
            s.c.held_back();
        }
        Some(Ticket {
            f: self,
            at: Instant::now(),
            epoch: s.c.epoch(),
            ended: false,
        })
    }

    fn outage(&self) -> MutexGuard<'_, Outage> {
        self.outage.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether to list a folder on this server now, for a walk that began at `began` and
    /// waits `budget` for a server that is down (`Outage::gate`).
    pub(crate) fn gate(&self, began: Instant, budget: Duration) -> Gate {
        self.outage().gate(Instant::now(), began, budget)
    }

    /// Whether the server is not down, as far as known.
    pub(crate) fn gate_open(&self) -> bool {
        self.outage().open()
    }

    /// What the probe `gate` asked for found. When the next is due, if the server is down.
    pub(crate) fn probed(&self, up: bool) -> Option<Instant> {
        let mut o = self.outage();
        let back = o.probed(Instant::now(), up);
        let next = o.next_probe().filter(|_| !up);
        drop(o);
        if back {
            self.back();
        }
        next
    }

    /// The server answered a listing, whatever it said. True when it was down until now, so
    /// that the folders set aside go on.
    pub fn answered(&self) -> bool {
        let back = self.outage().answered();
        if back {
            self.back();
        }
        back
    }

    /// A listing broke off: the connection dropped or timed out.
    pub(crate) fn dropped(&self) {
        self.outage().dropped(Instant::now());
    }

    /// `dropped`, for a listing made without asking `gate`.
    pub fn dropped_ungated(&self) {
        self.outage().dropped_ungated(Instant::now());
    }

    /// `dropped_ungated`, for what waited for an answer for long (`Outage::timed_out`).
    pub fn timed_out(&self) {
        self.outage().timed_out(Instant::now());
    }

    /// Whether the server is down with no try due yet: listing on it now would only wait for
    /// another timeout.
    pub fn is_down(&self) -> bool {
        self.outage().waiting(Instant::now()).is_some()
    }

    /// Whether the server is known to be down (a probe failed).
    pub fn known_down(&self) -> bool {
        self.outage().since().is_some()
    }

    /// How many times the server was known to be down so far, now included.
    pub fn outages(&self) -> u32 {
        self.outage().outages()
    }

    fn back(&self) {
        self.s.lock().unwrap_or_else(|e| e.into_inner()).c.back();
        self.room.notify_all();
    }

    /// How many listings may be in flight now.
    pub fn limit(&self) -> usize {
        self.s.lock().unwrap_or_else(|e| e.into_inner()).c.limit()
    }

    /// The most the limit has been.
    pub fn peak(&self) -> usize {
        self.s.lock().unwrap_or_else(|e| e.into_inner()).c.peak()
    }

    /// The controller's state now, for a status display.
    pub fn now(&self) -> FlightNow {
        let down = self.outage().since().map(|t| t.elapsed());
        let s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        FlightNow {
            in_flight: s.in_flight,
            limit: s.c.limit(),
            peak: s.c.peak(),
            base: s.c.base(),
            last: s.c.last(),
            down,
        }
    }

    fn leave(&self, sample: Option<(Duration, bool, u64)>) -> bool {
        let mut s = self.s.lock().unwrap_or_else(|e| e.into_inner());
        s.in_flight -= 1;
        if s.in_flight == 0 {
            s.idle_since = Some(Instant::now());
        }
        let before = s.c.limit();
        if let Some((latency, failed, epoch)) = sample {
            let minute = self.began.elapsed().as_secs() / 60;
            s.c.sample(minute, latency, failed, epoch);
        }
        let grew = s.c.limit() > before;
        drop(s);
        if grew {
            self.room.notify_all();
        } else {
            self.room.notify_one();
        }
        grew
    }
}

/// What `Flight::now` reads: listings in flight on a share and how long they wait.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FlightNow {
    /// Listings in flight now.
    pub in_flight: usize,
    /// How many may be in flight now, and the most that has been.
    pub limit: usize,
    pub peak: usize,
    /// The latency with no queue (`Control::base`), and the last round's (`Control::last`).
    pub base: Option<Duration>,
    pub last: Option<Duration>,
    /// How long the server has not answered, when it has stopped to: its folders wait.
    pub down: Option<Duration>,
}

impl FlightNow {
    /// Whether listings queue at the server: the last round waited well over the base.
    pub fn queueing(&self) -> bool {
        match (self.base, self.last) {
            (Some(b), Some(l)) if !b.is_zero() => l.as_secs_f64() / b.as_secs_f64() >= GROW_BELOW,
            _ => false,
        }
    }
}

/// One `Flight` for each server a walk or watcher reaches. A controller judges listings'
/// latency against the least it has seen; shared by a fast server and a slow NAS listed in
/// turns, it learns the NAS's limit and keeps it on the fast server too (in the model of
/// `a_slow_server_does_not_hold_a_fast_one_back`, 24 in flight instead of 256 there), and the
/// rate swings as the walk moves between them.
#[derive(Debug)]
pub struct Flights {
    start: usize,
    min: usize,
    max: usize,
    by: Mutex<Vec<(String, Arc<Flight>)>>,
}

impl Flights {
    /// Each server's controller starts at `start` in flight, within `min..=max`.
    pub fn new(start: usize, min: usize, max: usize) -> Flights {
        Flights {
            start,
            min,
            max,
            by: Mutex::new(Vec::new()),
        }
    }

    /// The controller of `server` (`NetMounts::server_of`), made on first use.
    pub fn get(&self, server: &str) -> Arc<Flight> {
        let mut by = self.by.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, f)) = by.iter().find(|(s, _)| s == server) {
            return f.clone();
        }
        let f = Arc::new(Flight::new(self.start, self.min, self.max));
        by.push((server.to_string(), f.clone()));
        f
    }

    fn each(&self) -> Vec<Arc<Flight>> {
        let by = self.by.lock().unwrap_or_else(|e| e.into_inner());
        by.iter().map(|(_, f)| f.clone()).collect()
    }

    /// The servers being listed now (a listing in flight), or else the one with the highest
    /// limit (one that is down before the others): what a walk is waiting on. A server listed long ago keeps its controller, but not
    /// a say in how many threads a walk of another starts.
    fn current(&self) -> Vec<FlightNow> {
        let each: Vec<FlightNow> = self.each().iter().map(|f| f.now()).collect();
        let busy: Vec<FlightNow> = each.iter().copied().filter(|n| n.in_flight > 0).collect();
        if !busy.is_empty() {
            return busy;
        }
        each.into_iter()
            .max_by_key(|n| (n.down.is_some(), n.limit))
            .into_iter()
            .collect()
    }

    /// How many listings may be in flight now on the servers being listed, together (`start`
    /// before any).
    pub fn limit(&self) -> usize {
        self.now().limit
    }

    /// For a status display: listings in flight and limits summed over the servers being
    /// listed, the highest peak, and the latencies of the busiest (most in flight, then the
    /// highest limit).
    pub fn now(&self) -> FlightNow {
        let now = self.current();
        let Some(busiest) = now.iter().max_by_key(|n| (n.in_flight, n.limit)) else {
            let start = self.start.clamp(self.min, self.max);
            return FlightNow {
                in_flight: 0,
                limit: start,
                peak: start,
                base: None,
                last: None,
                down: None,
            };
        };
        FlightNow {
            in_flight: now.iter().map(|n| n.in_flight).sum(),
            limit: now.iter().map(|n| n.limit).sum(),
            peak: now.iter().map(|n| n.peak).max().unwrap_or(0),
            base: busiest.base,
            last: busiest.last,
            down: busiest.down,
        }
    }
}

/// Room for one listing in flight. Dropped without `end` (a panic), it frees the room and
/// tells the controller nothing.
#[must_use]
pub struct Ticket<'a> {
    f: &'a Flight,
    at: Instant,
    /// `Control::epoch` when it entered.
    epoch: u64,
    ended: bool,
}

impl Ticket<'_> {
    /// The listing is over; `failed` when the share broke it off. Returns whether the limit
    /// grew.
    pub fn end(mut self, failed: bool) -> bool {
        self.ended = true;
        self.f.leave(Some((self.at.elapsed(), failed, self.epoch)))
    }

    /// It is over, and the server took `latency` to answer: for work whose length says more of
    /// what it reads than of the server.
    pub fn answered_in(mut self, latency: Duration) {
        self.ended = true;
        let _ = self.f.leave(Some((latency, false, self.epoch)));
    }

    /// The server refused the listing as too busy (`Control::refused`): the limit is cut to
    /// the listings in flight beside it.
    pub fn refused(mut self) {
        self.ended = true;
        let mut s = self.f.s.lock().unwrap_or_else(|e| e.into_inner());
        let accepted = s.in_flight - 1;
        s.c.refused(accepted, self.epoch);
        drop(s);
        let _ = self.f.leave(None);
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if !self.ended {
            let _ = self.f.leave(None);
        }
    }
}

/// `each(i)` for every `i` in `0..n`, side by side on up to `most` threads, as many in flight
/// at once as `flight` allows; the results in order. `each` returns its result, and whether
/// it tells of the share's latency: `Some(failed)` to measure it (`failed` when the share broke
/// it off), `None` for one that ended at once (no permission, or gone). Starts as many threads
/// as the limit, and another each time the limit grows past them.
pub(crate) fn side_by_side<T: Send>(
    n: usize,
    flight: &Flight,
    most: usize,
    each: impl Fn(usize) -> (T, Option<bool>) + Sync,
) -> Vec<T> {
    let mut got: Vec<Option<T>> = Vec::new();
    got.resize_with(n, || None);
    let most = most.clamp(1, n.max(1));
    let start = flight.limit().clamp(1, most);
    let job = Job {
        n,
        most,
        flight,
        next: AtomicUsize::new(0),
        threads: AtomicUsize::new(start),
        got: Mutex::new(got),
        each: &each,
    };
    thread::scope(|sc| {
        for _ in 0..start {
            job.work(sc);
        }
    });
    job.got
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("every item done"))
        .collect()
}

/// What the threads of one `side_by_side` share.
struct Job<'a, T> {
    n: usize,
    most: usize,
    flight: &'a Flight,
    /// The next item to take, and the threads started.
    next: AtomicUsize,
    threads: AtomicUsize,
    got: Mutex<Vec<Option<T>>>,
    each: &'a (dyn Fn(usize) -> (T, Option<bool>) + Sync),
}

impl<'a, T: Send> Job<'a, T> {
    fn work<'s>(&'s self, sc: &'s thread::Scope<'s, '_>) {
        sc.spawn(move || loop {
            let i = self.next.fetch_add(1, Relaxed);
            if i >= self.n {
                break;
            }
            let t = self.flight.enter();
            let (r, measured) = (self.each)(i);
            let grew = match measured {
                Some(failed) => t.end(failed),
                None => {
                    drop(t);
                    false
                }
            };
            self.got.lock().unwrap()[i] = Some(r);
            if grew
                && self.next.load(Relaxed) < self.n
                && self
                    .threads
                    .try_update(Relaxed, Relaxed, |k| (k < self.most).then_some(k + 1))
                    .is_ok()
            {
                self.work(sc);
            }
        });
    }
}

/// Bounded proofs, run with `cargo kani -p ingest` (the deep tier).
#[cfg(kani)]
mod proofs {
    use super::*;

    /// From any state the controller can be in (bounds and limit up to 4,096 in flight, past
    /// any ceiling the walk sets; slow start or not; held back or not; a cut pending or
    /// not; any base and last quartile), one round of listings with any latencies, failed or
    /// not: the limit stays within its bounds and the peak never below it; a round in which a
    /// listing failed leaves at most half the limit (rounded up, or the least); and no round
    /// more than doubles the limit, but for going back to the limit before a cut.
    ///
    /// One round's decision from any state and any quartile, rather than rounds of listings
    /// from the start: selecting the quartile of symbolic latencies ran CBMC out of 15 GB.
    /// Any state covers every round the start could lead to, and more.
    #[kani::proof]
    #[kani::unwind(4)]
    fn any_round_keeps_the_limit_in_bounds_and_a_failed_one_halves_it() {
        let (min, max, limit): (usize, usize, usize) = (kani::any(), kani::any(), kani::any());
        kani::assume(1 <= min && min <= limit && limit <= max && max <= 4096);
        let mut c = Control::new(limit, min, max);
        c.slow_start = kani::any();
        c.limited = kani::any();
        c.last = kani::any();
        let peak: usize = kani::any();
        kani::assume(limit <= peak && peak <= max);
        c.peak = peak;
        // A cut leaves the limit below the one before it, which the peak holds.
        let before_cut: usize = kani::any();
        kani::assume(limit <= before_cut && before_cut <= peak);
        if kani::any() {
            c.cut = Some((before_cut, kani::any()));
        }
        // A refusal's limit is one the limit has been, within the bounds.
        let (refused_at, rounds): (usize, u32) = (kani::any(), kani::any());
        kani::assume(min <= refused_at && refused_at <= peak && rounds < PROBE_ROUNDS);
        if kani::any() {
            c.refused_at = Some((refused_at, rounds));
        }
        // Minutes as a clock gives them: rising, and far from overflowing.
        let (base_minute, minute): (u64, u64) = (kani::any(), kani::any());
        kani::assume(base_minute <= minute && minute <= 1 << 40);
        if kani::any() {
            c.bases.push_back((base_minute, kani::any::<u32>().max(1)));
        }
        let before = c.limit;
        let had_cut = c.cut.is_some();
        let failed: bool = kani::any();
        c.failed = failed;
        // A round's lower quartile, as `end_round` selects it: at least 1 us, as `sample`
        // keeps latencies.
        c.decide(minute, kani::any::<u32>().max(1));
        assert!(min <= c.limit && c.limit <= max);
        assert!(c.peak >= c.limit);
        if failed {
            assert!(c.limit <= before.div_ceil(2).max(min));
        }
        let back = if had_cut { before_cut } else { 0 };
        assert!(c.limit <= (2 * before).max(min).max(back));
    }

    /// Any refusal, from any limit within any bounds: the limit is within its bounds, no more
    /// than what the server took (or the least), below what it was unless already the least,
    /// and a refusal of a listing from before is not counted.
    #[kani::proof]
    fn a_refusal_cuts_to_what_the_server_took() {
        let (min, max, limit, accepted): (usize, usize, usize, usize) =
            (kani::any(), kani::any(), kani::any(), kani::any());
        kani::assume(1 <= min && min <= limit && limit <= max && max <= 4096);
        let mut c = Control::new(limit, min, max);
        let stale: bool = kani::any();
        let epoch = c.epoch() + u64::from(stale);
        c.refused(accepted, epoch);
        if stale {
            assert_eq!(c.limit, limit);
            return;
        }
        assert!(min <= c.limit && c.limit <= max);
        assert!(c.limit <= accepted.max(min));
        assert!(c.limit < limit || limit == min);
        assert!(c.epoch() != epoch, "listings in flight are no samples now");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that answers `capacity` listings at once in `base`, and queues the rest: with
    /// `n` in flight each takes `base * max(1, n / capacity)`. Drives `c` for `rounds` rounds
    /// with as many in flight as it allows (always limited), each listing's latency scaled by
    /// a jitter from `jitter` (1.0 for none). Returns the limit after each round.
    fn drive(
        c: &mut Control,
        base: f64,
        capacity: f64,
        rounds: usize,
        mut jitter: impl FnMut() -> f64,
    ) -> Vec<usize> {
        let mut out = Vec::new();
        for _ in 0..rounds {
            let n = c.limit();
            c.held_back();
            for _ in 0..n.max(MIN_ROUND) {
                let us = base * (n as f64 / capacity).max(1.0) * jitter();
                c.sample(0, Duration::from_micros(us as u64), false, c.epoch());
            }
            out.push(c.limit());
        }
        out
    }

    /// A tiny xorshift, so that the tests need no crate for noise.
    fn noise(seed: u64, spread: f64) -> impl FnMut() -> f64 {
        let mut x = seed.max(1);
        move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let u = (x % 10_000) as f64 / 10_000.0;
            1.0 + spread * (2.0 * u - 1.0)
        }
    }

    /// On a server with room for 100 at once, the limit doubles from 8, then settles where
    /// listings queue a little: at or above the capacity, below what doubles the latency much.
    #[test]
    fn settles_near_what_the_server_can_take() {
        let mut c = Control::new(8, 1, 1024);
        let limits = drive(&mut c, 5000.0, 100.0, 60, || 1.0);
        assert_eq!(&limits[..4], &[16, 32, 64, 128]);
        let last = *limits.last().unwrap();
        assert!((100..=250).contains(&last), "{limits:?}");
    }

    /// The same with latencies that vary by a fifth either way, as on Wi-Fi.
    #[test]
    fn settles_through_jitter() {
        for seed in 1..20 {
            let mut c = Control::new(8, 1, 1024);
            let limits = drive(&mut c, 5000.0, 100.0, 200, noise(seed, 0.2));
            let tail = &limits[150..];
            assert!(
                tail.iter().all(|l| (70..=260).contains(l)),
                "seed {seed}: {tail:?}"
            );
        }
    }

    /// A server that refuses listings past a number in flight rather than queue them, as a
    /// Windows 10 or 11 PC answers STATUS_INSUFFICIENT_RESOURCES past 64 blocking requests
    /// (MS-SMB2 note 243), its latency flat below that. Each round's first refusal cuts the
    /// limit to the 64 the server took (`Control::refused`), and the limit holds there,
    /// trying 65 once in `PROBE_ROUNDS` rounds: 64 on average, under 0.2% refused. Halving
    /// instead (as for a listing that broke off) kept it at 50 of 64 with 1.4% refused, and
    /// cutting without holding at 68 with 5.9% (2026-12-19).
    #[test]
    fn a_server_that_refuses_past_a_threshold_is_kept_at_it() {
        for seed in 1..10 {
            let mut c = Control::new(START, 1, 256);
            let mut jitter = noise(seed, 0.1);
            let (mut asked, mut refused, mut limits) = (0usize, 0usize, Vec::new());
            for round in 0..300 {
                let n = c.limit();
                c.held_back();
                let epoch = c.epoch();
                for i in 0..n.max(MIN_ROUND) {
                    let busy = i >= 64;
                    if busy {
                        c.refused(64, epoch);
                    } else {
                        let us = 5000.0 * jitter();
                        c.sample(0, Duration::from_micros(us as u64), false, epoch);
                    }
                    if round >= 100 {
                        asked += 1;
                        refused += usize::from(busy);
                    }
                }
                if round >= 100 {
                    limits.push(n);
                }
            }
            let mean = limits.iter().sum::<usize>() as f64 / limits.len() as f64;
            let share = refused as f64 / asked as f64;
            assert!(share < 0.002, "seed {seed}: {share:.4} refused, {limits:?}");
            assert!(
                mean >= 63.9,
                "seed {seed}: mean limit {mean:.1}, {limits:?}"
            );
        }
    }

    /// A refusal cuts the limit to what the server took, by at least one, never below the
    /// least; refusals of listings from before the cut are not counted again.
    #[test]
    fn a_refusal_cuts_to_what_the_server_took() {
        let mut c = Control::new(100, 4, 256);
        let e = c.epoch();
        c.refused(70, e);
        assert_eq!(c.limit(), 70);
        c.refused(10, e);
        assert_eq!(c.limit(), 70, "an older listing's refusal");
        c.refused(80, c.epoch());
        assert_eq!(c.limit(), 69, "at least one less");
        c.refused(0, c.epoch());
        assert_eq!(c.limit(), 4, "not below the least");
        c.refused(0, c.epoch());
        assert_eq!(c.limit(), 4);
    }

    /// A NAS that serves four at a time: the limit stays low, not at the maximum.
    #[test]
    fn a_server_that_takes_few_keeps_the_limit_low() {
        let mut c = Control::new(START, 1, 256);
        let limits = drive(&mut c, 8000.0, 4.0, 60, noise(7, 0.1));
        let last = *limits.last().unwrap();
        assert!((2..=12).contains(&last), "{limits:?}");
    }

    /// With no queue anywhere the limit reaches the maximum and stays.
    #[test]
    fn an_unlimited_server_gets_the_maximum() {
        let mut c = Control::new(4, 1, 256);
        let limits = drive(&mut c, 5000.0, 1e9, 20, || 1.0);
        assert_eq!(*limits.last().unwrap(), 256);
        assert_eq!(c.peak(), 256);
    }

    /// One round of listings far quicker than the rest (folders a cache answered) does not
    /// become the base: the limit stays where the server put it.
    #[test]
    fn one_quick_round_is_not_the_base() {
        let mut c = Control::new(START, 1, 256);
        drive(&mut c, 5000.0, 100.0, 30, || 1.0);
        let settled = c.limit();
        c.held_back();
        for _ in 0..c.limit() {
            c.sample(0, Duration::from_micros(150), false, c.epoch());
        }
        assert_eq!(c.base(), Some(Duration::from_millis(5)));
        let limits = drive(&mut c, 5000.0, 100.0, 10, || 1.0);
        assert!(
            limits.iter().all(|&l| l * 2 >= settled),
            "{settled} then {limits:?}"
        );
    }

    /// Answers from a cache on this machine are not samples.
    #[test]
    fn cached_answers_are_not_counted() {
        let mut c = Control::new(16, 1, 256);
        c.held_back();
        for _ in 0..100 {
            c.sample(0, Duration::from_micros(20), false, c.epoch());
        }
        assert_eq!((c.limit(), c.base()), (16, None));
    }

    /// A round in which a quarter of the listings broke off halves the limit and ends the
    /// doubling.
    #[test]
    fn a_failure_halves() {
        let mut c = Control::new(64, 1, 256);
        c.held_back();
        for i in 0..64 {
            c.sample(0, Duration::from_millis(5), i % 4 == 3, c.epoch());
        }
        assert_eq!(c.limit(), 32);
        drive(&mut c, 5000.0, 1e9, 1, || 1.0);
        assert_eq!(c.limit(), 36, "grows by an eighth after a loss, not double");
    }

    /// A few folders that always break off, one in ten, however long each takes, leave the
    /// limit where the server puts it: 256 here.
    #[test]
    fn a_few_bad_folders_do_not_hold_a_share_back() {
        for ms in [0, 5, 60_000] {
            let mut c = Control::new(START, 1, 256);
            for i in 0..5000 {
                c.held_back();
                let bad = i % 10 == 0;
                let took = Duration::from_millis(if bad { ms } else { 5 });
                c.sample(0, took, bad, c.epoch());
            }
            assert_eq!(c.limit(), 256, "{ms} ms");
            assert_eq!(c.base(), Some(Duration::from_millis(5)));
        }
    }

    /// Every listing broke off: halved each round down to the least, and the base stands.
    #[test]
    fn a_round_of_failures_alone_halves() {
        let mut c = Control::new(64, 3, 256);
        drive(&mut c, 5000.0, 1e9, 1, || 1.0);
        assert_eq!(c.limit(), 128);
        for want in [64, 32, 16, 8, 4, 3, 3] {
            for _ in 0..c.limit().max(MIN_ROUND) {
                c.sample(0, Duration::ZERO, true, c.epoch());
            }
            assert_eq!(c.limit(), want);
        }
        assert_eq!(c.base(), Some(Duration::from_millis(5)));
    }

    /// Rounds in which the limit held nothing back do not raise it.
    #[test]
    fn a_limit_never_reached_does_not_grow() {
        let mut c = Control::new(16, 1, 256);
        for _ in 0..10 * 16 {
            c.sample(0, Duration::from_millis(5), false, c.epoch());
        }
        assert_eq!(c.limit(), 16);
    }

    /// After the link gets slower for good, the limit is cut once; the cut does not shorten
    /// the listings, so the new latency becomes the base and the limit comes back.
    #[test]
    fn the_base_follows_a_slower_link() {
        let mut c = Control::new(8, 1, 64);
        drive(&mut c, 5000.0, 1e9, 10, || 1.0);
        assert_eq!(c.limit(), 64);
        let round = |c: &mut Control, minute: u64| {
            c.held_back();
            for _ in 0..c.limit().max(MIN_ROUND) {
                c.sample(minute, Duration::from_millis(20), false, c.epoch());
            }
        };
        round(&mut c, 1);
        assert!(c.limit() < 64, "four times the base: {}", c.limit());
        assert_eq!(c.base(), Some(Duration::from_millis(5)));
        round(&mut c, 1);
        assert_eq!(c.limit(), 64);
        assert_eq!(c.base(), Some(Duration::from_millis(20)));
    }

    /// Folders the NAS must read from its disks take three times as long as the cached ones
    /// before, whatever is in flight: the limit stays near what the server takes, instead of
    /// falling to one listing at a time for as long as the slow stretch lasts.
    #[test]
    fn a_slower_server_is_not_a_queue() {
        for seed in 1..20 {
            let mut c = Control::new(START, 1, 256);
            let mut j = noise(seed, 0.2);
            drive(&mut c, 2000.0, 100.0, 60, &mut j);
            let limits = drive(&mut c, 6000.0, 100.0, 60, &mut j);
            let low = limits[10..].iter().min().unwrap();
            assert!(*low >= 50, "seed {seed}: {limits:?}");
        }
    }

    /// Two servers listed in turns, 300 listings at a time: a fast one (10 ms, never
    /// queueing) and a slow NAS that answers four at once (200 ms, longer the more wait past
    /// four). One controller for both learns the slow NAS's limit and keeps it on the fast
    /// one; each with its own, the fast one's limit stays high.
    #[test]
    fn a_slow_server_does_not_hold_a_fast_one_back() {
        let ms = |v: f64| Duration::from_secs_f64(v / 1000.0);
        let latency = |fast: bool, limit: usize| {
            if fast {
                ms(10.0)
            } else {
                ms(200.0 * (limit as f64 / 4.0).max(1.0))
            }
        };
        let feed = |c: &mut Control, i: u64, fast: bool| {
            c.held_back();
            let e = c.epoch();
            let l = latency(fast, c.limit());
            c.sample(i / 400, l, false, e);
        };
        let mut shared = Control::new(START, 1, 256);
        let (mut fast, mut slow) = (Control::new(START, 1, 256), Control::new(START, 1, 256));
        let (mut on_shared, mut on_own) = (Vec::new(), Vec::new());
        for i in 0..6000u64 {
            let is_fast = (i / 300) % 2 == 0;
            feed(&mut shared, i, is_fast);
            if is_fast {
                feed(&mut fast, i, true);
                on_shared.push(shared.limit());
                on_own.push(fast.limit());
            } else {
                feed(&mut slow, i, false);
            }
        }
        let mean =
            |v: &[usize]| v[v.len() / 2..].iter().sum::<usize>() as f64 / (v.len() / 2) as f64;
        assert!(mean(&on_own) >= 200.0, "own: {}", mean(&on_own));
        assert!(
            mean(&on_shared) < mean(&on_own) / 2.0,
            "shared: {}",
            mean(&on_shared)
        );
    }

    #[test]
    fn each_server_has_its_own_controller() {
        let f = Flights::new(4, 1, 64);
        assert_eq!(f.limit(), 4, "before any server");
        let a = f.get("nas-a");
        assert!(Arc::ptr_eq(&a, &f.get("nas-a")));
        let b = f.get("nas-b");
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(f.limit(), 4, "none listing: the highest limit");
        let (ta, tb) = (a.enter(), b.enter());
        let now = f.now();
        assert_eq!(
            (now.in_flight, now.limit),
            (2, 8),
            "both listing: they add up"
        );
        drop(tb);
        assert_eq!(f.now().limit, 4, "only the one listing counts");
        drop(ta);
    }

    /// A NAS that serves four at a time, with listings that vary by a third: cuts that do not
    /// help now and then must not let the limit creep up into a long queue.
    #[test]
    fn noise_does_not_ratchet_a_queue_up() {
        for seed in 1..20 {
            let mut c = Control::new(START, 1, 256);
            let limits = drive(&mut c, 8000.0, 4.0, 400, noise(seed, 0.33));
            let tail = &limits[100..];
            let mean = tail.iter().sum::<usize>() as f64 / tail.len() as f64;
            assert!(mean <= 16.0, "seed {seed}: mean {mean}, {tail:?}");
        }
    }

    /// A server that answers `capacity` listings at once and queues the rest, listing by
    /// listing: each one takes `base(t) * max(1, n / capacity)`, where `n` is how many were in
    /// flight when it started (itself included), times a jitter. Listings start whenever the
    /// limit has room, as `Flight::enter` lets them, so after a cut the ones that started at
    /// the old limit still end, with their old latency. Runs `listings` of them and returns
    /// the limit after each.
    fn simulate(
        c: &mut Control,
        base: impl Fn(u64) -> f64,
        capacity: f64,
        listings: usize,
        mut jitter: impl FnMut() -> f64,
    ) -> Vec<usize> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        let mut now = 0u64;
        let mut flying = BinaryHeap::new();
        let mut out = Vec::with_capacity(listings);
        for _ in 0..listings {
            while flying.len() < c.limit() {
                let n = flying.len() + 1;
                if n == c.limit() {
                    c.held_back();
                }
                let us = base(now) * (n as f64 / capacity).max(1.0) * jitter();
                flying.push(Reverse((now + us as u64, us as u64, c.epoch())));
            }
            let Reverse((end, us, epoch)) = flying.pop().unwrap();
            now = end;
            c.sample(now / 60_000_000, Duration::from_micros(us), false, epoch);
            out.push(c.limit());
        }
        out
    }

    /// Listings that queue on the server, judged one by one: a cut is judged by the listings
    /// that started after it, so the ones still ending from the fuller queue before it do not
    /// make a real queue look like a slower server, and the limit does not ratchet up.
    #[test]
    fn a_queue_judged_by_listing_is_not_ratcheted_up() {
        for capacity in [4.0, 100.0] {
            for seed in 1..20 {
                let mut c = Control::new(START, 1, 4096);
                let limits = simulate(&mut c, |_| 5000.0, capacity, 40_000, noise(seed, 0.33));
                let most = *limits[20_000..].iter().max().unwrap();
                assert!(
                    most as f64 <= 4.0 * capacity,
                    "capacity {capacity}, seed {seed}: up to {most}"
                );
            }
        }
    }

    /// The same model, with a server that gets three times slower on its own halfway through,
    /// whatever is in flight: the limit stays near its capacity, not at one listing at a time.
    #[test]
    fn a_slower_server_judged_by_listing_keeps_the_limit() {
        for seed in 1..20 {
            let mut c = Control::new(START, 1, 4096);
            let slow = |t: u64| if t < 2_000_000 { 2000.0 } else { 6000.0 };
            let limits = simulate(&mut c, slow, 100.0, 200_000, noise(seed, 0.2));
            let tail = &limits[150_000..];
            let low = *tail.iter().min().unwrap();
            assert!(low >= 50, "seed {seed}: down to {low}");
        }
    }

    /// Listings that started under another limit are no samples of this one, failures
    /// aside; listings that started since, while the limit has not filled, are.
    #[test]
    fn samples_are_of_the_limit_they_started_under() {
        let mut c = Control::new(16, 1, 256);
        drive(&mut c, 5000.0, 1e9, 1, || 1.0);
        assert_eq!(c.limit(), 32);
        let ms = Duration::from_millis;
        let before = c.epoch() - 1;
        for _ in 0..100 {
            c.sample(0, ms(50), false, before);
        }
        assert_eq!(c.limit(), 32, "started at 16");
        // Fewer folders at hand than the limit: it never fills, and the rounds go on.
        for _ in 0..32 {
            c.sample(0, ms(20), false, c.epoch());
        }
        assert!(c.limit() < 32, "four times the base: {}", c.limit());
        let after_cut = c.limit();
        let round = after_cut.max(MIN_ROUND);
        for _ in 0..round.div_ceil(LOSS_SHARE) {
            c.sample(0, ms(5), true, before);
        }
        for _ in round.div_ceil(LOSS_SHARE)..round {
            c.sample(0, ms(5), false, c.epoch());
        }
        assert_eq!(
            c.limit(),
            after_cut / 2,
            "a failure counts whenever it started"
        );
    }

    /// A cut that rounds to the limit it was still lowers it by one, and keeps the base; only
    /// at the least limit does a slow round become the base.
    #[test]
    fn a_cut_is_at_least_one() {
        let slow = |c: &mut Control| {
            c.held_back();
            for _ in 0..MIN_ROUND {
                c.sample(0, Duration::from_millis(13), false, c.epoch());
            }
        };
        let mut c = Control::new(2, 1, 2);
        drive(&mut c, 5000.0, 1e9, 3, || 1.0);
        slow(&mut c);
        assert_eq!(c.limit(), 1, "2.6 times the base");
        assert_eq!(c.base(), Some(Duration::from_millis(5)));
        let mut c = Control::new(1, 1, 1);
        drive(&mut c, 5000.0, 1e9, 3, || 1.0);
        slow(&mut c);
        assert_eq!(c.limit(), 1);
        assert_eq!(c.base(), Some(Duration::from_millis(13)));
    }

    /// After a minute with nothing in flight, the limit starts again from `START`.
    #[test]
    fn idle_restarts_from_the_start() {
        let mut c = Control::new(START, 1, 256);
        drive(&mut c, 5000.0, 1e9, 10, || 1.0);
        assert_eq!(c.limit(), 256);
        c.restart();
        assert_eq!(c.limit(), START);
        assert_eq!(c.base(), Some(Duration::from_millis(5)));
        drive(&mut c, 5000.0, 1e9, 1, || 1.0);
        assert_eq!(c.limit(), 2 * START, "doubles again");
    }

    /// `side_by_side` does every item once and returns them in order, with no more in flight
    /// than the limit, and more threads as the limit grows.
    #[test]
    fn side_by_side_does_each_once_in_order() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let f = Flight::new(START, 1, 64);
        let now = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        let out = side_by_side(500, &f, 64, |i| {
            let n = now.fetch_add(1, SeqCst) + 1;
            most.fetch_max(n, SeqCst);
            std::thread::sleep(Duration::from_micros(300));
            now.fetch_sub(1, SeqCst);
            (i * 2, (i % 7 != 0).then_some(false))
        });
        assert_eq!(out, (0..500).map(|i| i * 2).collect::<Vec<_>>());
        assert!(most.load(SeqCst) <= f.peak());
        assert!(f.peak() > START, "the limit grew: {}", f.peak());
        assert!(side_by_side(0, &f, 64, |i| (i, None)).is_empty());
    }

    /// The gate never lets more than the limit in at once, across threads.
    #[test]
    fn the_gate_keeps_to_the_limit() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let f = Flight::new(3, 3, 3);
        let now = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..20 {
                        let t = f.enter();
                        let n = now.fetch_add(1, SeqCst) + 1;
                        most.fetch_max(n, SeqCst);
                        std::thread::sleep(Duration::from_micros(200));
                        now.fetch_sub(1, SeqCst);
                        let _ = t.end(false);
                    }
                });
            }
        });
        assert_eq!(most.load(SeqCst), 3);
        // A ticket dropped without `end` frees its room.
        drop(f.enter());
        let _ = (f.enter(), f.enter(), f.enter());
    }
}

/// The gate on random thread schedules (`scripts/check.py`, step `shuttle`): a thread left
/// waiting for room that is there would leave every thread waiting, which shuttle reports.
#[cfg(all(test, shuttle))]
mod shuttle_tests {
    use super::*;

    #[test]
    fn everyone_gets_in_and_never_more_than_the_limit() {
        testkit::shuttle::check(|| {
            let f = Arc::new(Flight::new(2, 2, 2));
            let now = Arc::new(Mutex::new(0));
            let threads: Vec<_> = (0..4)
                .map(|k| {
                    let (f, now) = (f.clone(), now.clone());
                    thread::spawn(move || {
                        for i in 0..2 {
                            let t = f.enter();
                            {
                                let mut n = now.lock().unwrap();
                                *n += 1;
                                assert!(*n <= 2, "{n} in flight");
                            }
                            *now.lock().unwrap() -= 1;
                            // Ended, broken off, or dropped with no word.
                            match (k + i) % 3 {
                                0 => drop(t),
                                n => {
                                    let _ = t.end(n == 1);
                                }
                            }
                        }
                    })
                })
                .collect();
            threads.into_iter().for_each(|t| t.join().unwrap());
            assert_eq!(f.now().in_flight, 0);
        });
    }

    #[test]
    fn a_limit_cut_by_a_busy_server_still_lets_the_rest_in() {
        testkit::shuttle::check(|| {
            let f = Arc::new(Flight::new(4, 1, 4));
            let threads: Vec<_> = (0..5)
                .map(|k| {
                    let f = f.clone();
                    thread::spawn(move || {
                        let t = f.enter();
                        thread::yield_now();
                        if k < 2 {
                            t.refused();
                        } else {
                            let _ = t.end(false);
                        }
                    })
                })
                .collect();
            threads.into_iter().for_each(|t| t.join().unwrap());
            assert_eq!(f.now().in_flight, 0);
        });
    }

    #[test]
    fn side_by_side_does_every_item() {
        testkit::shuttle::check(|| {
            // Two threads from the start, and a third if the limit grows.
            let f = Flight::new(2, 1, 3);
            let out = side_by_side(9, &f, 3, |i| (i, Some(false)));
            assert_eq!(out, (0..9).collect::<Vec<_>>());
        });
    }
}
