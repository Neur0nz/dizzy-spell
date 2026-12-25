//! Whether a server has stopped answering, and when to try it again.
//!
//! A NAS that restarts, Wi-Fi that drops or a VPN that reconnects fails every listing to that
//! server at once. Retried folder by folder, each waits out its own tries and is then missing
//! from the walk, thousands of them in a minute's outage. So once `DOWN_AFTER` listings in a
//! row broke off, with no answer in between, the server counts as down: its folders are set
//! aside, one folder at a time tries it (`Gate::Probe`), at once and then less and less
//! often, and all go on when it answers. The other drives and servers of the walk go on
//! meanwhile. A server that stays down past the walk's budget is given up: its folders fail
//! at once, for the watcher to walk later.
//!
//! The first probe comes at once because a few bad folders in a row look the same from here:
//! it finds the server answering, and costs one listing.

use std::time::{Duration, Instant};

/// Listings broken off in a row, with no answer from the server in between, that make it
/// count as down. More than the tries one folder gets, so that one bad folder does not.
pub(crate) const DOWN_AFTER: u32 = 4;
/// The wait after the first probe that found the server still down; it doubles up to
/// `PROBE_MOST`.
pub(crate) const PROBE_FIRST: Duration = Duration::from_secs(1);
pub(crate) const PROBE_MOST: Duration = Duration::from_secs(15);

/// What to do with a folder on the server now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// List it.
    Go,
    /// The server is down and due a try, by this caller: it must tell `probed` what it found.
    Probe,
    /// The server is down: ask again then, or as soon as it is known to answer.
    Wait(Instant),
    /// It has been down longer than the caller waits for.
    GaveUp,
}

/// One server's state. Holds no lock and reads no clock, so that its tests can feed it any
/// server.
#[derive(Clone, Debug, Default)]
pub(crate) struct Outage {
    /// Listings broken off since the last answer.
    in_row: u32,
    down: Option<Down>,
    /// How many outages were confirmed so far, one going on included.
    outages: u32,
}

#[derive(Clone, Debug)]
struct Down {
    since: Instant,
    /// When the next probe is due, and the wait after it if it fails.
    next: Instant,
    wait: Duration,
    probing: bool,
    /// A probe failed: it is the server, not a few bad folders in a row.
    confirmed: bool,
}

impl Outage {
    /// What to do with a folder at `now`, for a walk that began at `began` and waits `budget`
    /// for a server that is down.
    pub fn gate(&mut self, now: Instant, began: Instant, budget: Duration) -> Gate {
        let Some(d) = &mut self.down else {
            return Gate::Go;
        };
        if !d.probing && now >= d.next {
            d.probing = true;
            return Gate::Probe;
        }
        if d.confirmed && now >= d.since.max(began) + budget {
            return Gate::GaveUp;
        }
        // Later than the next probe, for which the folder that made the last one wakes
        // (`next_probe`), so that not every folder asks again each time; an answer wakes them
        // all sooner. But no later than the budget's end.
        let end = (d.since.max(began) + budget).max(now + PROBE_FIRST);
        Gate::Wait((d.next.max(now) + PROBE_MOST).min(end))
    }

    /// When the next probe is due, while the server is down.
    pub fn next_probe(&self) -> Option<Instant> {
        self.down.as_ref().map(|d| d.next)
    }

    /// Whether folders on the server are to be listed (`Gate::Go`).
    pub fn open(&self) -> bool {
        self.down.is_none()
    }

    /// What the probe `gate` asked for found. True when the server is up after an outage that
    /// a probe had confirmed.
    pub fn probed(&mut self, now: Instant, up: bool) -> bool {
        if up {
            return self.answered();
        }
        if let Some(d) = &mut self.down {
            d.probing = false;
            self.outages += u32::from(!std::mem::replace(&mut d.confirmed, true));
            d.next = now + d.wait;
            d.wait = (d.wait * 2).min(PROBE_MOST);
        }
        false
    }

    /// The server answered (a listing, a refusal, "not found", "busy"): it is up. True when
    /// that ends an outage a probe had confirmed.
    pub fn answered(&mut self) -> bool {
        self.in_row = 0;
        self.down.take().is_some_and(|d| d.confirmed)
    }

    /// A listing broke off at `now`: the connection dropped or timed out.
    pub fn dropped(&mut self, now: Instant) {
        self.in_row = self.in_row.saturating_add(1);
        if self.down.is_none() && self.in_row >= DOWN_AFTER {
            self.down = Some(Down {
                since: now,
                next: now,
                wait: PROBE_FIRST,
                probing: false,
                confirmed: false,
            });
        }
    }

    /// `dropped`, for a caller that lists without asking the gate (the watcher): once the
    /// server counts as down and is due a try, that listing was the try.
    pub fn dropped_ungated(&mut self, now: Instant) {
        self.tried(now);
        self.dropped(now);
    }

    /// `dropped_ungated`, for one that waited for its answer for long. A few bad folders in a
    /// row do not look like that, so the one that makes the server count as down is the try too.
    pub fn timed_out(&mut self, now: Instant) {
        self.dropped(now);
        self.tried(now);
    }

    /// A listing broke off: the probe, if the server is due one.
    fn tried(&mut self, now: Instant) {
        let due = |d: &Down| !d.probing && now >= d.next;
        if self.down.as_ref().is_some_and(due) {
            self.probed(now, false);
        }
    }

    /// When the server is known to be down and no try is due at `now`: since when.
    pub fn waiting(&self, now: Instant) -> Option<Instant> {
        self.down
            .as_ref()
            .filter(|d| d.confirmed && (d.probing || now < d.next))
            .map(|d| d.since)
    }

    /// Since when the server is down, once a probe confirmed it.
    pub fn since(&self) -> Option<Instant> {
        self.down.as_ref().filter(|d| d.confirmed).map(|d| d.since)
    }

    /// How many outages were confirmed so far, one going on included.
    pub fn outages(&self) -> u32 {
        self.outages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn down(t0: Instant) -> Outage {
        let mut o = Outage::default();
        for _ in 0..DOWN_AFTER {
            o.dropped(t0);
        }
        o
    }

    /// Fewer listings broken off than `DOWN_AFTER` in a row, however many in all, are no
    /// outage.
    #[test]
    fn an_answer_between_drops_is_no_outage() {
        let t0 = Instant::now();
        let mut o = Outage::default();
        for i in 1..100 {
            o.dropped(t0);
            if i % (DOWN_AFTER - 1) == 0 {
                assert!(!o.answered());
            }
            assert_eq!(o.gate(t0, t0, S), Gate::Go);
        }
    }

    /// Down, one caller probes at once and the others wait; probes then come 1, 2, 4, 8, 15
    /// and 15 s apart, and an answer opens the gate.
    #[test]
    fn one_caller_probes_less_and_less_often() {
        let t0 = Instant::now();
        let long = 9999 * S;
        let mut o = down(t0);
        let mut now = t0;
        for wait in [1, 2, 4, 8, 15, 15, 15] {
            assert_eq!(o.gate(now, t0, long), Gate::Probe);
            assert!(matches!(o.gate(now, t0, long), Gate::Wait(t) if t > now));
            assert!(!o.probed(now, false));
            assert_eq!(o.since(), Some(t0));
            let next = now + wait * S;
            assert_eq!(o.next_probe(), Some(next));
            assert!(matches!(o.gate(next - S / 100, t0, long), Gate::Wait(t) if t > next));
            now = next;
        }
        assert_eq!(o.gate(now, t0, long), Gate::Probe);
        assert!(o.probed(now, true), "a confirmed outage ended");
        assert_eq!(o.gate(now, t0, long), Gate::Go);
    }

    /// A few bad folders in a row: the first probe finds the server up, and it never counts
    /// as an outage.
    #[test]
    fn bad_folders_in_a_row_are_not_an_outage() {
        let t0 = Instant::now();
        let mut o = down(t0);
        assert_eq!(o.gate(t0, t0, S), Gate::Probe);
        assert_eq!(o.since(), None);
        assert!(!o.probed(t0, true));
        assert_eq!(o.gate(t0, t0, S), Gate::Go);
    }

    /// Past the budget folders fail at once, while probes go on; a walk that begins later
    /// waits its own budget.
    #[test]
    fn a_server_down_past_the_budget_is_given_up_but_still_tried() {
        let t0 = Instant::now();
        let mut o = down(t0);
        let budget = 30 * S;
        let mut now = t0;
        while now < t0 + 40 * S {
            if o.gate(now, t0, budget) == Gate::Probe {
                o.probed(now, false);
            }
            now += S;
        }
        assert_eq!(o.gate(now, t0, budget), Gate::GaveUp);
        assert!(matches!(o.gate(now, now, budget), Gate::Wait(t) if t <= now + budget));
        assert_eq!(o.gate(now + PROBE_MOST, t0, budget), Gate::Probe);
        assert!(o.probed(now + PROBE_MOST, true));
        assert_eq!(o.gate(now + PROBE_MOST, t0, budget), Gate::Go);
    }

    /// The watcher lists without the gate: its failures move the next try on as a probe's do,
    /// and its answers end the outage.
    #[test]
    fn a_listing_past_the_gate_counts_as_a_probe() {
        let t0 = Instant::now();
        let mut o = down(t0);
        o.dropped(t0);
        assert_eq!(o.waiting(t0), None, "due a try");
        o.dropped_ungated(t0);
        assert_eq!(o.waiting(t0), Some(t0));
        assert_eq!(o.waiting(t0 + S), None);
        o.dropped_ungated(t0 + S);
        assert_eq!(o.waiting(t0 + 2 * S), Some(t0));
        assert!(o.answered());
        assert_eq!(o.waiting(t0 + 2 * S), None);
    }

    /// Those that waited for long are the try as well, and each outage counts once.
    #[test]
    fn timeouts_in_a_row_confirm_an_outage() {
        let t0 = Instant::now();
        let mut o = Outage::default();
        for outage in 1..=2 {
            for _ in 1..DOWN_AFTER {
                o.timed_out(t0);
                assert_eq!((o.since(), o.outages()), (None, outage - 1));
            }
            for _ in 0..3 {
                o.timed_out(t0);
                assert_eq!((o.waiting(t0), o.outages()), (Some(t0), outage));
            }
            // Not each of those was a try.
            assert_eq!(o.next_probe(), Some(t0 + PROBE_FIRST));
            assert!(o.answered());
        }
    }
}
