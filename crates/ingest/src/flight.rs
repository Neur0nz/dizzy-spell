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
//! queue, the quickest too. Each round compares its quartile with the base, what listings took
//! at the last limit known to be worth it:
//!
//! - near the base (`GROW_BELOW`): allow more. At first the limit doubles each round (as TCP's
//!   slow start); after the first rise, it grows by an eighth.
//! - above it: hold, and find out with a probe whether so many in flight are worth it.
//!
//! A probe lists a short round with a quarter as many in flight, and compares how many listings
//! end per second. If four times as many list at least `WORTH` times as fast, they are worth it:
//! the limit goes back to where it was, what listings took there is the new base, and the limit
//! may grow from it, until the next probe. If not, and again in a second pair of rounds, they
//! only queue: a quarter is enough, and the next probe asks the same of that. So a server that
//! got slower on its own (a NAS answers folders its cache holds in a millisecond and seeks its
//! disks for the rest, a stretch of large folders takes more round trips each) keeps its listings
//! in flight, and a queue is cut to size at once. The longer a server stays the same, the
//! further apart probes are, and the more rounds each compares (`MOST_ROUNDS`).
//!
//! The listings that end are counted over the time it took, not worked out from their latency:
//! a round ends with the listings that were quick, so with some folders cached and others not,
//! the mean of their latencies misses the slow ones still waiting, and a long queue looks fast.
//!
//! Probes also keep the limit from drifting in a walk of hours. The base used to be the least
//! quartile of the last ten minutes, as in LEDBAT, and the limit was held at about twice what the
//! server needs, so ten minutes later all it remembered was its own queue: that became the base,
//! and the limit doubled. In simulated walks it was at its ceiling of 256 within about an hour on
//! servers that take 1, 4, 8 or 24 listings at once, with each listing waiting a second and more
//! where 20 to 100 ms would do, and everyone else's requests with it. Judging a cut by the
//! latency of the eight listings after it did the same on servers whose listings vary: by chance
//! it looked as if it had not helped (2026-12-27).
//!
//! No filter over the latencies can stand in for the probe: while the limit stands still, a
//! queue of ours and a slower server look the same. A Kalman filter of the base reached the
//! ceiling sooner than the ten minutes did. One of latency against listings in flight, which can
//! tell the two apart while the limit moves, held for hours, but at 75% to 96% of the speed the
//! server had to give; this gives 95% and more of what the best fixed limit does.
//!
//! Nor is latency alone enough to judge a probe by. A hard drive serves more a second the more
//! wait, since it picks the nearest next: holding its listings at twice the latency of a lone
//! one walked a Samba server with such a disk 40% slower than the drifting limit did.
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
//! those is not counted either: they took what a timeout takes, or nothing. A round in which no
//! listing had to wait for room, and the limit was never reached, says nothing about a higher
//! limit, so it does not raise it (TCP's congestion-window validation): a walk that has few folders left
//! keeps the limit it found.

use crate::outage::{Gate, Outage};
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

/// A round's quartile below this many times the base raises the limit; two rounds in a row above
/// it call for a probe...
const GROW_BELOW: f64 = 1.5;
/// ...and above this many times, for one soon (`SLOW_APART`).
const SLOW_ABOVE: f64 = 2.5;
/// A probe lists with the limit divided by this...
const PROBE_CUT: usize = 4;
/// ...for rounds of at least this many listings.
const PROBE_ROUND: usize = 16;
/// Four times as many in flight are worth it if they list at least this many times as fast.
/// A server that takes `n` at once lists 4 times as fast with `n` in flight as with a quarter,
/// 2 times with `2 n`, and no faster past `4 n`; a hard drive that picks the nearest of those
/// that wait, about 1.3 times with 16.
const WORTH: f64 = 1.25;
/// If they list this many times as fast, one round is enough to say so.
const SURE: f64 = 2.0;
/// Listings between two probes at first. Twice as many after each that found the limit too high,
/// up to `MOST_APART`, so that a server that stays the same is seldom probed.
const PROBE_APART: usize = 256;
const MOST_APART: usize = 4096;
/// The further apart probes are, the more rounds each takes, up to this many with the limit and
/// as many with fewer: where some folders come from the server's cache in stretches, a round or
/// two are chance.
const MOST_ROUNDS: usize = 8;
/// The limit grows no further than this many times what the last probe found, until the next: a
/// stretch of cached folders makes any queue look short.
const CEILING: usize = 2;
/// No more than this between two when listings take `SLOW_ABOVE` times the base: the server changed.
const SLOW_APART: usize = 800;
/// Nor more than this many minutes.
const PROBE_MINUTES: u64 = 10;
/// Rounds are at least this long once there was a probe, so that chance seldom calls for the
/// next; until then short, so that a walk of a few thousand folders finds the limit quickly.
const LONG_ROUND: usize = 32;
/// Two rounds quicker than the base lower it by this share of the difference.
const BASE_FALLS: u32 = 8;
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
const RETRY_ROUNDS: u32 = 8;

/// The limit, from the latencies of listings: the part of `Flight` that holds no lock and
/// reads no clock, so that its tests can feed it any server.
#[derive(Clone, Debug)]
pub struct Control {
    min: usize,
    max: usize,
    limit: usize,
    /// Doubling each round, until the first round above the base.
    slow_start: bool,
    /// Latencies of this round's listings, in microseconds.
    round: Vec<u32>,
    /// Listings of this round that ended, those that broke off too.
    ended: usize,
    /// Whether the limit held a listing back this round.
    limited: bool,
    /// Those of the last `limit` that broke off, and whether they were enough to count
    /// (`LOSS_SHARE`), set as the round ends.
    broke_off: usize,
    failed: bool,
    /// The quartile at the last limit a probe found worth it, or of the first round, in
    /// microseconds, and less since when two rounds in a row were quicker.
    base: Option<u32>,
    /// The time from one listing's end to the next since the limit last changed, on average, in
    /// nanoseconds: one over the listings per second.
    gap: Option<u64>,
    /// When this round's count of ends began, and the ends since.
    counted: Option<(Duration, u32)>,
    /// The minute and the listings since the last probe, and how many to wait for the next.
    probed: u64,
    since_probe: usize,
    apart: usize,
    /// The limit a probe last found too high, until one at least as high is worth it.
    too_many: Option<usize>,
    /// The most the limit may grow to before the next probe.
    ceiling: usize,
    /// Whether a probe has ended since the start (`LONG_ROUND`).
    settled: bool,
    /// The last round's quartile.
    last: Option<u32>,
    /// The most the limit has been.
    peak: usize,
    /// What the probe under way is to judge: this round is it.
    probe: Option<Probe>,
    /// What a busy server last took before it refused one more (`refused`), and the rounds
    /// ended at that limit since: growth stops there for `RETRY_ROUNDS` rounds, then tries one
    /// more. A round that ends above it without a refusal shows the server takes more now.
    refused_at: Option<(usize, u32)>,
    /// Whether as many as the limit have been in flight since it last changed.
    full: bool,
    /// Counts changes of the limit, and its filling up after each. A listing is stamped with
    /// it when it starts (`epoch`), and one stamped with an older count is not a sample: it
    /// started under another limit, or while the queue was still filling up to this one.
    epoch: u64,
}

/// A limit to judge against fewer in flight, and what listings took with each so far.
#[derive(Clone, Copy, Debug)]
struct Probe {
    limit: usize,
    /// The time from one listing's end to the next (`Control::gap`).
    gap: u64,
    quartile: u32,
    /// With fewer in flight, once a round of that has ended.
    fewer: Option<Fewer>,
}

/// What listings took with fewer in flight.
#[derive(Clone, Copy, Debug)]
struct Fewer {
    limit: usize,
    gap: u64,
    quartile: u32,
    /// How many rounds the time between ends is the mean of, here and in the `Probe`.
    rounds: u32,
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
            ended: 0,
            limited: false,
            broke_off: 0,
            failed: false,
            base: None,
            gap: None,
            counted: None,
            probed: 0,
            since_probe: PROBE_APART,
            apart: PROBE_APART,
            too_many: None,
            ceiling: max,
            settled: false,
            last: None,
            peak: limit,
            probe: None,
            refused_at: None,
            full: true,
            epoch: 0,
        }
    }

    /// How many listings may be in flight now.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// The limit, or during a probe the one it judges and may go back to.
    fn limit_soon(&self) -> usize {
        self.probe.map_or(self.limit, |p| p.limit.max(self.limit))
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
        self.base.map(|us| Duration::from_micros(us.into()))
    }

    /// The last round's lower quartile of latency: what a listing waits now.
    pub fn last(&self) -> Option<Duration> {
        self.last.map(|us| Duration::from_micros(us.into()))
    }

    /// Start again from `START`. Few in flight measure the base anew, as at first.
    pub fn restart(&mut self) {
        self.limit = START.clamp(self.min, self.max);
        self.slow_start = true;
        self.settled = false;
        self.since_probe = PROBE_APART;
        self.apart = PROBE_APART;
        self.too_many = None;
        self.ceiling = self.max;
        self.base = None;
        self.gap = None;
        self.last = None;
        self.refused_at = None;
        self.start_round();
        // Nothing is in flight, so no listing started under another limit.
        self.full = true;
    }

    /// The next listing starts after `idle` with none in flight. That time is left out of the
    /// round: it says nothing of how fast the server lists, and a watcher's rests between its
    /// polls would look like a server for which any limit is too high. The round itself goes
    /// on, since with one or two in flight there are none at almost every end.
    fn resume(&mut self, idle: Duration) {
        if let Some((began, _)) = &mut self.counted {
            *began += idle;
        }
    }

    /// Nothing of the round so far counts, nor of a probe under way.
    fn start_round(&mut self) {
        self.counted = None;
        self.round.clear();
        self.ended = 0;
        self.limited = false;
        self.broke_off = 0;
        self.failed = false;
        self.probe = None;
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
            self.counted = None;
            self.ended = self.broke_off;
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
        self.start_round();
        self.refused_at = Some((next, 0));
        // Changed or not (already at the least), listings in flight now are no samples of it.
        if next == self.limit {
            self.epoch += 1;
        }
        self.set_limit(next);
    }

    /// A listing stamped with `epoch` ended at `now` (of any clock), after `latency`;
    /// `failed` when the share broke it off. Ends the round when it is full, and may change the
    /// limit. A listing from an older epoch counts only if it failed: its latency is that of
    /// another queue than the limit makes now.
    pub fn sample(&mut self, now: Duration, latency: Duration, failed: bool, epoch: u64) {
        if latency >= CACHED_BELOW && !failed {
            // The first to end of those that started under this limit begins the count, and
            // each end after it counts, whenever it started.
            match &mut self.counted {
                Some((_, ends)) => *ends += 1,
                none if epoch == self.epoch => *none = Some((now, 0)),
                _ => {}
            }
        }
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
            self.since_probe = self.since_probe.saturating_add(1);
        }
        self.ended += 1;
        // Listings that broke off are counted over as many as are in flight, whatever the
        // length of the round: a lost connection fails those, not a share of a long round.
        let some = self.limit.max(MIN_ROUND);
        if !self.ended.is_multiple_of(some) {
            return;
        }
        self.failed = std::mem::take(&mut self.broke_off) * LOSS_SHARE >= some;
        let enough = if self.probe.is_some() {
            PROBE_ROUND
        } else if self.settled {
            LONG_ROUND
        } else {
            MIN_ROUND
        };
        if self.failed || self.ended >= enough {
            self.end_round(now);
        }
    }

    fn end_round(&mut self, now: Duration) {
        self.ended = 0;
        if self.round.is_empty() {
            // Nothing measured: only the cut. The base and what `decide` keeps of the last
            // round stand.
            let limit = self.limit_soon();
            self.start_round();
            self.slow_start = false;
            self.set_limit((limit / 2).max(self.min));
            return;
        }
        // The lower quartile, not the median: listings differ in their own cost (a large folder
        // takes more round trips, a deep path more lookups), and the quickest of a round show
        // the queue, which every listing waits in, without that mix.
        let q = self.round.len() / 4;
        let quartile = *self.round.select_nth_unstable(q).1;
        // Counted from the last end of this round for the next.
        let gap = match self.counted.replace((now, 0)) {
            Some((began, ends)) if ends > 0 => {
                (now.saturating_sub(began).as_nanos() / u128::from(ends)) as u64
            }
            _ => 0,
        };
        self.round.clear();
        self.decide(now.as_secs() / 60, quartile, gap.max(1));
    }

    /// The limit for the next round, from this round's lower quartile, the time
    /// between its listings' ends, and the base.
    /// Apart from `end_round` so that a proof can take any quartile without the selection,
    /// which is the standard library's and most of what the solver would spend.
    fn decide(&mut self, minute: u64, quartile: u32, gap: u64) {
        let last = self.last.replace(quartile).unwrap_or(quartile);
        let limited = std::mem::take(&mut self.limited);
        let failed = std::mem::take(&mut self.failed);
        let probe = self.probe.take();
        if let Some(p) = probe {
            if !failed {
                if limited {
                    self.judge(minute, quartile, gap, p);
                } else {
                    // Too few folders at hand to tell.
                    self.last = None;
                    self.set_limit(p.limit);
                }
                return;
            }
        }
        // One round of unusually quick listings (folders served from a cache) does not set it.
        let quicker = quartile.max(last);
        let base = match self.base {
            None => {
                self.probed = minute;
                quartile
            }
            Some(b) => b - b.saturating_sub(quicker) / BASE_FALLS,
        };
        self.base = Some(base);
        let ratio = f64::from(quartile) / f64::from(base);
        let l = self.limit as f64;
        let this_round = gap;
        let gap = self.gap.map_or(gap, |g| g - g / 4 + gap / 4);
        // With fewer folders at hand than the limit, they set the pace, not the server.
        if limited {
            self.gap = Some(gap);
        }
        if !failed {
            let slower = quartile.min(last);
            let both = f64::from(slower) / f64::from(base);
            let slow = both > SLOW_ABOVE && self.since_probe >= self.apart.min(SLOW_APART);
            let full = (both >= GROW_BELOW || self.limit >= self.ceiling)
                && (self.limit < self.max || both >= GROW_BELOW)
                && self.since_probe >= self.apart;
            let long_ago = minute >= self.probed.saturating_add(PROBE_MINUTES);
            if limited && (slow || full || long_ago) {
                self.slow_start = false;
                self.probe(
                    minute,
                    Probe {
                        limit: self.limit,
                        // Slow all at once, what listings took before says nothing.
                        gap: if slow { this_round } else { gap },
                        quartile: slower,
                        fewer: None,
                    },
                );
                return;
            }
        }
        let next = if failed {
            // A probe has fewer in flight for a moment: half of what it judges.
            self.slow_start = false;
            probe.map_or(l, |p| p.limit as f64) / 2.0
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
        let next = next.min(self.ceiling.max(self.limit) as f64);
        let mut next = (next.round() as usize).clamp(self.min, self.max);
        if let Some((at, rounds)) = self.refused_at {
            if self.limit > at && !failed {
                // A whole round above what the server took, none refused: it takes more now.
                self.refused_at = None;
            } else if next > at {
                // Hold at what the server took, and try one more now and then: each try past
                // its limit costs one refused listing.
                next = if self.limit < at {
                    // Below it (a probe cut it since): grow back to it as usual.
                    at
                } else if rounds + 1 >= RETRY_ROUNDS {
                    self.refused_at = Some((at, 0));
                    (at + 1).min(self.max)
                } else {
                    self.refused_at = Some((at, rounds + 1));
                    at
                };
            }
        }
        self.set_limit(next);
        self.peak = self.peak.max(self.limit);
    }

    /// See whether `p` is worth it, with fewer in flight in the next round.
    fn probe(&mut self, minute: u64, p: Probe) {
        self.probed = minute;
        self.since_probe = 0;
        self.settled = true;
        if self.limit > self.min {
            self.probe = Some(p);
            self.set_limit((self.limit / PROBE_CUT).max(self.min));
        } else {
            // At the least there is nothing to cut: grow from here.
            self.base = Some(p.quartile);
        }
    }

    /// A round of the probe `p` ended, with this quartile and this time between listings' ends.
    fn judge(&mut self, minute: u64, quartile: u32, gap: u64, p: Probe) {
        self.last = None;
        let average = |gap: u64, rounds: u32, with: u64| {
            gap / u64::from(rounds + 1) * u64::from(rounds) + with / u64::from(rounds + 1)
        };
        let fewer = match p.fewer {
            None => Fewer {
                limit: self.limit,
                gap,
                quartile,
                rounds: 1,
            },
            // Back at the limit: once more with fewer.
            Some(f) if self.limit > f.limit => {
                self.probe = Some(Probe {
                    gap: average(p.gap, f.rounds, gap),
                    ..p
                });
                self.set_limit(f.limit);
                return;
            }
            Some(f) => Fewer {
                gap: average(f.gap, f.rounds, gap),
                rounds: f.rounds + 1,
                ..f
            },
        };
        let more = p.limit as f64 / fewer.limit as f64;
        let faster = fewer.gap as f64 / p.gap as f64;
        // `times` as fast is for `PROBE_CUT` times as many; for less than that, less.
        let at_least =
            |times: f64| faster >= 1.0 + (times - 1.0) * (more - 1.0) / (PROBE_CUT as f64 - 1.0);
        let worth = at_least(WORTH);
        let sure = at_least(SURE);
        let rounds = (self.apart / PROBE_APART).clamp(1, MOST_ROUNDS);
        let enough = fewer.rounds as usize >= if worth { rounds } else { rounds.max(2) };
        if worth && (sure || enough) {
            if self.too_many.is_none_or(|n| p.limit >= n) {
                self.apart = (self.apart / 2).max(PROBE_APART);
                self.too_many = None;
            }
            self.probed = minute;
            self.since_probe = 0;
            self.base = Some(p.quartile);
            self.ceiling = p.limit * CEILING;
            self.set_limit(p.limit);
            self.gap = Some(p.gap);
        } else if !enough {
            self.probe = Some(Probe {
                fewer: Some(fewer),
                ..p
            });
            self.set_limit(p.limit);
        } else {
            self.apart = (self.apart * 2).min(MOST_APART);
            self.too_many = Some(p.limit);
            self.ceiling = fewer.limit * CEILING;
            self.set_limit(fewer.limit);
            self.probe(
                minute,
                Probe {
                    limit: fewer.limit,
                    gap: fewer.gap,
                    quartile: fewer.quartile,
                    fewer: None,
                },
            );
        }
    }

    /// Change the limit; the listings in flight are no samples of it.
    fn set_limit(&mut self, limit: usize) {
        if limit != self.limit {
            self.limit = limit;
            self.gap = None;
            self.full = false;
            self.epoch += 1;
        }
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
        if s.in_flight == 0 {
            match s.idle_since.map(|t| t.elapsed()) {
                Some(idle) if idle >= IDLE_RESTART => s.c.restart(),
                Some(idle) => s.c.resume(idle),
                None => {}
            }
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
            s.c.sample(self.began.elapsed(), latency, failed, epoch);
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
    /// What listings took at the last limit found worth it (`Control::base`), and the last round's (`Control::last`).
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

/// One `Flight` for each server a walk or watcher reaches. A controller judges a server
/// by what its listings took before; shared by a fast server and a slow NAS listed in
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
    let limit = flight.s.lock().unwrap_or_else(|e| e.into_inner());
    let start = limit.c.limit_soon().clamp(1, most);
    drop(limit);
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
    /// any ceiling the walk sets; slow start or not; held back or not; a probe under way
    /// or not; any base and last quartile), one round of listings with any latencies, failed or
    /// not: the limit stays within its bounds and the peak never below it; a round in which a
    /// listing failed leaves at most half the limit, or of the one a probe judges (rounded up,
    /// or the least); and no round
    /// more than doubles the limit, but for going back to the limit before a probe.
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
        // A probe has fewer in flight than the limit it judges, which the peak holds.
        let probed: usize = kani::any();
        kani::assume(limit <= probed && probed <= peak);
        let fewer: usize = kani::any();
        kani::assume(min <= fewer && fewer <= probed);
        if kani::any() {
            c.probe = Some(Probe {
                limit: probed,
                gap: kani::any::<u64>().max(1),
                quartile: kani::any::<u32>().max(1),
                fewer: kani::any::<bool>().then(|| Fewer {
                    limit: fewer,
                    gap: kani::any::<u64>().max(1),
                    quartile: kani::any::<u32>().max(1),
                    rounds: kani::any::<u32>().clamp(1, MOST_ROUNDS as u32),
                }),
            });
        }
        c.settled = kani::any();
        c.since_probe = kani::any();
        c.apart = kani::any();
        kani::assume(c.apart <= MOST_APART);
        c.too_many = kani::any();
        c.gap = kani::any();
        c.ceiling = kani::any();
        // A refusal's limit is one the limit has been, within the bounds.
        let (refused_at, rounds): (usize, u32) = (kani::any(), kani::any());
        kani::assume(min <= refused_at && refused_at <= peak && rounds < RETRY_ROUNDS);
        if kani::any() {
            c.refused_at = Some((refused_at, rounds));
        }
        let minute: u64 = kani::any();
        c.probed = kani::any();
        if kani::any() {
            c.base = Some(kani::any::<u32>().max(1));
        }
        let before = c.limit;
        let probing = c.probe.is_some();
        let failed: bool = kani::any();
        c.failed = failed;
        // A round's lower quartile and time between ends, as `end_round` finds them: at least
        // 1 us and 1 ns.
        c.decide(minute, kani::any::<u32>().max(1), kani::any::<u64>().max(1));
        assert!(min <= c.limit && c.limit <= max);
        assert!(c.peak >= c.limit);
        if failed {
            let of = if probing { probed } else { before };
            assert!(c.limit <= of.div_ceil(2).max(min));
        }
        let back = if probing { probed } else { 0 };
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

    impl Control {
        /// A listing ends, as `sample`, on a clock that moves as it does with as many in flight
        /// as the limit allows.
        fn end(&mut self, latency: Duration, failed: bool, epoch: u64) {
            let last = self.counted.map_or(Duration::ZERO, |(began, _)| began);
            let ends = self.counted.map_or(0, |(_, ends)| ends);
            // `counted` holds when this round began, not its last end.
            let now = last + latency / self.limit as u32 * (ends + 1);
            self.sample(now, latency, failed, epoch);
        }
    }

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
                c.end(Duration::from_micros(us as u64), false, c.epoch());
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

    fn mean(limits: &[usize]) -> f64 {
        limits.iter().sum::<usize>() as f64 / limits.len() as f64
    }

    /// On a server with room for 100 at once, the limit doubles from 8, then settles where
    /// listings queue a little: above the capacity, and never far past the four times where a
    /// probe finds that a quarter would do.
    #[test]
    fn settles_near_what_the_server_can_take() {
        let mut c = Control::new(8, 1, 1024);
        let limits = drive(&mut c, 5000.0, 100.0, 60, || 1.0);
        assert_eq!(&limits[..4], &[16, 32, 64, 128]);
        let tail = &limits[20..];
        assert!((100.0..=400.0).contains(&mean(tail)), "{limits:?}");
        assert!(tail.iter().all(|&l| l <= 600), "{limits:?}");
    }

    /// The same with latencies that vary by a fifth either way, as on Wi-Fi.
    #[test]
    fn settles_through_jitter() {
        for seed in 1..20 {
            let mut c = Control::new(8, 1, 1024);
            let limits = drive(&mut c, 5000.0, 100.0, 200, noise(seed, 0.2));
            let tail = &limits[150..];
            assert!(
                (100.0..=400.0).contains(&mean(tail)) && tail.iter().all(|&l| l <= 600),
                "seed {seed}: {tail:?}"
            );
        }
    }

    /// A server that refuses listings past a number in flight rather than queue them, as a
    /// Windows 10 or 11 PC answers STATUS_INSUFFICIENT_RESOURCES past 64 blocking requests
    /// (MS-SMB2 note 243), its latency flat below that. Each round's first refusal cuts the
    /// limit to the 64 the server took (`Control::refused`), and the limit holds there,
    /// trying 65 once in `RETRY_ROUNDS` rounds: 64 on average, under 0.2% refused. Halving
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
                        c.end(Duration::from_micros(us as u64), false, epoch);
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
        let (settled, base) = (c.limit(), c.base());
        c.held_back();
        for _ in 0..c.limit() {
            c.end(Duration::from_micros(150), false, c.epoch());
        }
        assert_eq!(c.base(), base);
        let limits = drive(&mut c, 5000.0, 100.0, 10, || 1.0);
        assert!(
            mean(&limits) * 2.0 >= settled as f64,
            "{settled} then {limits:?}"
        );
    }

    /// Answers from a cache on this machine are not samples.
    #[test]
    fn cached_answers_are_not_counted() {
        let mut c = Control::new(16, 1, 256);
        c.held_back();
        for _ in 0..100 {
            c.end(Duration::from_micros(20), false, c.epoch());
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
            c.end(Duration::from_millis(5), i % 4 == 3, c.epoch());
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
                c.end(took, bad, c.epoch());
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
                c.end(Duration::ZERO, true, c.epoch());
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
            c.end(Duration::from_millis(5), false, c.epoch());
        }
        assert_eq!(c.limit(), 16);
    }

    /// After the link gets slower for good, two slow rounds call for a probe; fewer in flight
    /// do not shorten the listings, so the new latency becomes the base and the limit comes
    /// back.
    #[test]
    fn the_base_follows_a_slower_link() {
        let mut c = Control::new(8, 1, 64);
        drive(&mut c, 5000.0, 1e9, 10, || 1.0);
        assert_eq!(c.limit(), 64);
        let round = |c: &mut Control| {
            c.held_back();
            for _ in 0..c.limit().max(PROBE_ROUND) {
                c.end(Duration::from_millis(20), false, c.epoch());
            }
        };
        round(&mut c);
        assert_eq!(c.limit(), 64, "one slow round is chance");
        round(&mut c);
        assert_eq!(c.limit(), 16, "a probe");
        assert_eq!(c.base(), Some(Duration::from_millis(5)));
        round(&mut c);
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

    /// A server that takes any number suddenly takes four, while 256 are in flight: the first
    /// probe cuts them, though the listings from before were quick.
    #[test]
    fn a_sudden_queue_is_cut_at_once() {
        let mut c = Control::new(START, 1, 256);
        drive(&mut c, 10_000.0, 1e9, 60, || 1.0);
        assert_eq!(c.limit(), 256);
        let limits = drive(&mut c, 10_000.0, 4.0, 20, || 1.0);
        assert!(limits[10..].iter().all(|&l| l <= 24), "{limits:?}");
    }

    /// Two servers listed in turns, 3,000 listings at a time: a fast one (10 ms, never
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
        let feed = |c: &mut Control, fast: bool| {
            c.held_back();
            let e = c.epoch();
            let l = latency(fast, c.limit());
            c.end(l, false, e);
        };
        let mut shared = Control::new(START, 1, 256);
        let (mut fast, mut slow) = (Control::new(START, 1, 256), Control::new(START, 1, 256));
        let (mut on_shared, mut on_own) = (Vec::new(), Vec::new());
        for i in 0..60_000u64 {
            let is_fast = (i / 3000) % 2 == 0;
            feed(&mut shared, is_fast);
            if is_fast {
                feed(&mut fast, true);
                on_shared.push(shared.limit());
                on_own.push(fast.limit());
            } else {
                feed(&mut slow, false);
            }
        }
        let mean =
            |v: &[usize]| v[v.len() / 2..].iter().sum::<usize>() as f64 / (v.len() / 2) as f64;
        assert!(mean(&on_own) >= 200.0, "own: {}", mean(&on_own));
        assert!(
            mean(&on_shared) < mean(&on_own) * 0.7,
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
            c.sample(
                Duration::from_micros(now),
                Duration::from_micros(us),
                false,
                epoch,
            );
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
                    most as f64 <= 8.0 * capacity && mean(&limits[20_000..]) <= 4.5 * capacity,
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
            let mean = mean(tail);
            assert!(mean >= 90.0, "seed {seed}: {mean:.0} on average");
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
            c.end(ms(50), false, before);
        }
        assert_eq!(c.limit(), 32, "started at 16");
        // Fewer folders at hand than the limit: it never fills, and the rounds go on.
        for _ in 0..2 * 32 {
            c.held_back();
            c.end(ms(20), false, c.epoch());
        }
        assert_eq!(c.limit(), 8, "a probe, at four times the base");
        let round = c.limit().max(MIN_ROUND);
        for _ in 0..round.div_ceil(LOSS_SHARE) {
            c.end(ms(5), true, before);
        }
        for _ in round.div_ceil(LOSS_SHARE)..round {
            c.end(ms(5), false, c.epoch());
        }
        assert_eq!(
            c.limit(),
            32 / 2,
            "a failure counts whenever it started, against what the probe judges"
        );
    }

    /// With two in flight a probe lists one at a time, and with one, the least, there is nothing
    /// to probe: two slow rounds are the base.
    #[test]
    fn the_least_limit_is_its_own_probe() {
        let slow = |c: &mut Control, listings: usize| {
            for _ in 0..listings {
                c.held_back();
                c.end(Duration::from_millis(13), false, c.epoch());
            }
        };
        let mut c = Control::new(2, 1, 2);
        drive(&mut c, 5000.0, 1e9, 3, || 1.0);
        slow(&mut c, 2 * MIN_ROUND);
        assert_eq!(c.limit(), 1, "2.6 times the base");
        assert_eq!(c.base(), Some(Duration::from_millis(5)));
        slow(&mut c, PROBE_ROUND);
        assert_eq!(c.limit(), 2, "no queue: as slow with one");
        assert_eq!(c.base(), Some(Duration::from_millis(13)));
        let mut c = Control::new(1, 1, 1);
        drive(&mut c, 5000.0, 1e9, 3, || 1.0);
        slow(&mut c, 2 * MIN_ROUND);
        assert_eq!(c.limit(), 1);
        assert_eq!(c.base(), Some(Duration::from_millis(13)));
    }

    /// After a minute with nothing in flight, the limit starts again from `START`, and its first
    /// round measures the base anew.
    #[test]
    fn idle_restarts_from_the_start() {
        let mut c = Control::new(START, 1, 256);
        drive(&mut c, 5000.0, 1e9, 10, || 1.0);
        assert_eq!(c.limit(), 256);
        c.restart();
        assert_eq!((c.limit(), c.base()), (START, None));
        drive(&mut c, 9000.0, 1e9, 1, || 1.0);
        assert_eq!(c.base(), Some(Duration::from_millis(9)));
        assert_eq!(c.limit(), 2 * START, "doubles again");
    }

    /// What `hours_on` saw in each hour.
    struct Hour {
        /// The mean limit, over time.
        limit: f64,
        /// Listings the server's disks did, of those they could have.
        speed: f64,
    }

    /// Hours of listing on a server with a queue: at hour `h` it works on `server(h).0`
    /// listings at once, each for `server(h).1` ms on average (varying by a log-normal of
    /// `spread`) and 1 ms on the wire, and the rest wait their turn, first come, first served.
    /// With `cached` above 0, three in ten of the stretches of that many folders come from the
    /// server's cache, with no wait but the wire's.
    fn hours_on(
        server: fn(u64) -> (usize, f64),
        spread: f64,
        cached: u64,
        hours: usize,
    ) -> Vec<Hour> {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;
        const HOUR: u64 = 3_600_000_000;
        let mut c = Control::new(START, 1, 256);
        let mut u = noise(17, 1.0);
        let mut vary = move || {
            let (a, b) = (u() / 2.0, u() / 2.0);
            let normal = (-2.0 * a.max(1e-4).ln()).sqrt() * (std::f64::consts::TAU * b).cos();
            (spread * normal - spread * spread / 2.0).exp()
        };
        let (mut now, mut flying, mut free) = (0u64, BinaryHeap::new(), [0u64; 32]);
        let (mut out, mut asked) = (Vec::new(), 0u64);
        for h in 0..hours as u64 {
            let (at_once, ms) = server(h);
            let (mut limit, mut ended) = (0.0, 0);
            while now < (h + 1) * HOUR {
                while flying.len() < c.limit() {
                    if flying.len() + 1 == c.limit() {
                        c.held_back();
                    }
                    asked += 1;
                    let stretch = asked.checked_div(cached).unwrap_or(0);
                    if stretch.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32 & 1023 < 307 && cached > 0
                    {
                        flying.push(Reverse((now + 1000, now, c.epoch(), 0)));
                        continue;
                    }
                    let worker = free[..at_once].iter_mut().min().unwrap();
                    *worker = (*worker).max(now + 500) + (ms * 1000.0 * vary()) as u64;
                    flying.push(Reverse((*worker + 500, now, c.epoch(), 1)));
                }
                let Reverse((end, began, epoch, worked)) = flying.pop().unwrap();
                limit += c.limit() as f64 * (end - now) as f64;
                ended += worked;
                now = end;
                c.sample(
                    Duration::from_micros(now),
                    Duration::from_micros(now - began),
                    false,
                    epoch,
                );
            }
            out.push(Hour {
                limit: limit / HOUR as f64,
                speed: f64::from(ended) * ms / 3_600_000.0 / at_once as f64,
            });
        }
        out
    }

    /// Every hour of a long walk is as good as the first: the limit neither creeps up into a
    /// queue of our own making nor sinks, on servers whose listings all take about as long and
    /// on those where they vary a lot. With the base the least of the last ten minutes, all
    /// were past these limits within the first hour.
    fn holds_for_hours(at_once: usize, server: fn(u64) -> (usize, f64), spread: f64) {
        for (h, hour) in hours_on(server, spread, 0, 6).iter().enumerate() {
            let (most, limit, speed) = (5 * at_once, hour.limit, hour.speed);
            assert!(limit <= most as f64, "hour {h}: {limit:.0} in flight");
            assert!(
                speed >= 0.93,
                "hour {h}: {:.0}% of the speed",
                speed * 100.0
            );
        }
    }

    #[test]
    fn a_nas_that_takes_one_is_not_flooded_after_hours() {
        holds_for_hours(1, |_| (1, 40.0), 0.6);
    }

    #[test]
    fn a_nas_that_takes_four_is_not_flooded_after_hours() {
        holds_for_hours(4, |_| (4, 100.0), 0.6);
    }

    #[test]
    fn an_even_nas_is_not_flooded_after_hours() {
        holds_for_hours(4, |_| (4, 100.0), 0.05);
    }

    #[test]
    fn a_wide_server_is_not_flooded_after_hours() {
        holds_for_hours(24, |_| (24, 400.0), 0.4);
    }

    /// With three in ten folders cached, in long or short stretches, rounds are quick or slow
    /// by chance. More in flight than the server takes do keep its disks busy through a cached
    /// stretch, but not hundreds: judged by the latency of one round, the limit stood at 200.
    #[test]
    fn a_nas_with_some_folders_cached_is_not_flooded_after_hours() {
        for stretch in [30, 100] {
            for (h, hour) in hours_on(|_| (4, 40.0), 0.5, stretch, 6).iter().enumerate() {
                let (limit, speed) = (hour.limit, hour.speed * 100.0);
                assert!(limit <= 60.0, "{stretch}, hour {h}: {limit:.0} in flight");
                assert!(
                    speed >= 80.0,
                    "{stretch}, hour {h}: {speed:.0}% of the speed"
                );
            }
        }
    }

    /// Folders that come 500 at a time, with 5 s of rest between: the limit is as high as if
    /// they never stopped, and the time the server is busy as short.
    #[test]
    fn rests_between_bursts_do_not_lower_the_limit() {
        // The mean limit over the last bursts, on a server that takes `at_once`.
        let bursts = |at_once: usize| {
            let mut c = Control::new(START, 1, 256);
            let (mut now, mut ended, mut limits) = (0u64, 0u64, Vec::new());
            for burst in 0..400 {
                let (mut flying, mut free, mut left) = (
                    std::collections::BinaryHeap::new(),
                    vec![0u64; at_once],
                    500,
                );
                while left > 0 || !flying.is_empty() {
                    while left > 0 && flying.len() < c.limit() {
                        if flying.is_empty() {
                            c.resume(Duration::from_micros(now - ended));
                        }
                        if flying.len() + 1 == c.limit() {
                            c.held_back();
                        }
                        left -= 1;
                        let worker = free.iter_mut().min().unwrap();
                        *worker = (*worker).max(now) + 5000;
                        flying.push(std::cmp::Reverse((*worker, now, c.epoch())));
                    }
                    let std::cmp::Reverse((end, began, epoch)) = flying.pop().unwrap();
                    (now, ended) = (end, end);
                    let took = Duration::from_micros(end - began);
                    c.sample(Duration::from_micros(now), took, false, epoch);
                }
                if burst >= 200 {
                    limits.push(c.limit());
                }
                now += 5_000_000;
            }
            mean(&limits)
        };
        let (many, some) = (bursts(256), bursts(24));
        assert!(many >= 200.0, "{many:.0} in flight of 256");
        assert!((24.0..=120.0).contains(&some), "{some:.0} in flight of 24");
    }

    /// With one folder at a time there are none in flight after each: the round still goes on,
    /// and listings that broke off still halve the limit.
    #[test]
    fn listings_one_at_a_time_make_rounds() {
        let f = Flight::new(64, 1, 64);
        for _ in 0..64 {
            f.enter().end(true);
        }
        assert_eq!(f.limit(), 32);
    }

    /// What ends a probe early: a loss halves the limit it judges, not the few in flight for the
    /// moment; a refusal cuts to what the server took; and after an idle minute it is forgotten.
    #[test]
    fn a_probe_that_is_cut_short() {
        let probing = || {
            let mut c = Control::new(START, 1, 256);
            drive(&mut c, 5000.0, 1e9, 10, || 1.0);
            while c.probe.is_none() {
                drive(&mut c, 20_000.0, 1e9, 1, || 1.0);
            }
            assert_eq!(c.limit(), 64);
            c
        };
        let mut c = probing();
        for _ in 0..64 {
            c.end(Duration::from_millis(20), true, c.epoch());
        }
        assert_eq!((c.limit(), c.probe.is_none()), (128, true));
        let mut c = probing();
        c.refused(40, c.epoch());
        assert_eq!((c.limit(), c.probe.is_none()), (40, true));
        let mut c = probing();
        c.restart();
        assert_eq!((c.limit(), c.probe.is_none()), (START, true));
        // Too few folders at hand to fill it: nothing is judged, and the limit is back.
        let mut c = probing();
        for _ in 0..64 {
            c.end(Duration::from_millis(20), false, c.epoch());
        }
        assert_eq!((c.limit(), c.probe.is_none()), (256, true));
    }

    /// Hour by hour the server takes 24 at once, then only 3, then each listing five times as
    /// long, then 24 again: the limit follows each way, within the hour.
    #[test]
    fn the_limit_follows_a_server_that_changes_for_hours() {
        let server = |h| [(24, 200.0), (3, 200.0), (3, 1000.0), (24, 200.0)][h as usize % 4];
        for (h, hour) in hours_on(server, 0.4, 0, 8).iter().enumerate() {
            let (limit, speed) = (hour.limit, hour.speed);
            let most = 6.0 * server(h as u64).0 as f64;
            assert!(limit <= most, "hour {h}: {limit:.0} in flight");
            assert!(
                speed >= 0.85,
                "hour {h}: {:.0}% of the speed",
                speed * 100.0
            );
        }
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
