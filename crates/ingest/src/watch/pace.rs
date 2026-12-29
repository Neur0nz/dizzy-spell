//! How soon a folder that keeps changing is listed again.
//!
//! An event only says that something changed, so its folder is listed again, each time whole. A
//! folder where a file is written all the time (a log, a database, a browser's cache) would then
//! be listed as often as the events let up: in a folder of 20,000 files, one file appended to
//! ten times a second kept most of a core busy for as long as it went on.
//!
//! So the first change is listed at once, as ever, and each one after it waits until the folder
//! was left alone for a while since its last listing: at least `LEAST`, and longer the longer
//! that listing took, so that a folder costs at most a small share of one core however large
//! it is and however often it changes. Names that came or went wait less than a file changed in
//! place, of which only the size and the time are late. Changes that wait together are listed
//! together: they come due on whole seconds, so ten busy folders wake the watcher once a second,
//! not ten times.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The least time between two listings of a folder for changes seen in it.
pub(super) const LEAST: Duration = Duration::from_secs(1);

/// Names that came or went: a folder is listed for at most a tenth of the time, and at least
/// this often.
const NAMES: Share = Share {
    times: 10,
    most: Duration::from_secs(10),
};

/// Files changed in place: a fiftieth of the time.
const IN_PLACE: Share = Share {
    times: 50,
    most: Duration::from_secs(60),
};

struct Share {
    /// The wait, as a multiple of the time the last listing took...
    times: u32,
    /// ...and the longest it gets.
    most: Duration,
}

impl Share {
    fn wait(&self, took: Duration) -> Duration {
        took.saturating_mul(self.times).clamp(LEAST, self.most)
    }
}

/// The folders listed lately, and those that wait to be listed again.
#[derive(Default)]
pub(super) struct Paces {
    /// When each folder listed lately was last listed, and how long that took.
    listed: HashMap<PathBuf, (Instant, Duration)>,
    /// How many of `listed` there may be before the old ones are dropped.
    room: usize,
    /// When the old ones were last dropped.
    trimmed: Option<Instant>,
    /// The folders that wait.
    waiting: BTreeMap<PathBuf, Wait>,
    /// When their waits are over, and since when they wait: how many each, so that the first is
    /// known without asking them all, which is done for each event.
    ends: BTreeMap<Instant, usize>,
    starts: BTreeMap<Instant, usize>,
    /// The first listing, which the seconds they come due on count from.
    from: Option<Instant>,
}

/// A folder that waits to be listed again.
struct Wait {
    until: Instant,
    /// The first change that waits came after this.
    since: Instant,
}

fn count(at: &mut BTreeMap<Instant, usize>, t: Instant) {
    *at.entry(t).or_default() += 1;
}

fn uncount(at: &mut BTreeMap<Instant, usize>, t: Instant) {
    if let Some(n) = at.get_mut(&t) {
        *n -= 1;
        if *n == 0 {
            at.remove(&t);
        }
    }
}

impl Paces {
    /// `dir` waits no more.
    fn done(&mut self, dir: &Path) {
        if let Some(w) = self.waiting.remove(dir) {
            uncount(&mut self.ends, w.until);
            uncount(&mut self.starts, w.since);
        }
    }

    /// Drop the folders listed too long ago to have a change wait, now and then: not only as
    /// more are listed, or those of a burst would stay until the next.
    pub(super) fn trim(&mut self, now: Instant) {
        let last = *self.trimmed.get_or_insert(now);
        if now.saturating_duration_since(last) >= IN_PLACE.most {
            self.drop_old(now);
        }
    }

    fn drop_old(&mut self, now: Instant) {
        self.trimmed = Some(now);
        self.listed
            .retain(|_, (at, took)| now < *at + IN_PLACE.wait(*took));
        self.room = self.listed.len() * 2;
        self.listed.shrink_to(self.room);
    }

    /// `dir` was listed, which ended at `now` after `took`: what waited for it is done.
    pub(super) fn listed(&mut self, dir: &Path, took: Duration, now: Instant) {
        self.done(dir);
        self.from.get_or_insert(now);
        if self.listed.len() >= self.room.max(256) {
            self.drop_old(now);
        }
        self.listed.insert(dir.to_path_buf(), (now, took));
    }

    /// Whether `dir`, in which something changed after `since`, was listed too lately at `now`
    /// to be listed again: it then waits. `names`: names came or went in it.
    pub(super) fn hold(&mut self, dir: &Path, names: bool, since: Instant, now: Instant) -> bool {
        let Some(&(at, took)) = self.listed.get(dir) else {
            return false;
        };
        let share = if names { NAMES } else { IN_PLACE };
        let due = at + share.wait(took);
        if due <= now {
            return false;
        }
        let until = Self::whole_second(self.from.unwrap_or(now), due);
        if let Some(w) = self.waiting.get_mut(dir) {
            if until < w.until {
                uncount(&mut self.ends, w.until);
                count(&mut self.ends, until);
                w.until = until;
            }
        } else {
            count(&mut self.ends, until);
            count(&mut self.starts, since);
            let wait = Wait { until, since };
            self.waiting.insert(dir.to_path_buf(), wait);
        }
        true
    }

    /// The first whole second from `from` on at or after `t`.
    fn whole_second(from: Instant, t: Instant) -> Instant {
        let since = t.saturating_duration_since(from);
        let up = u64::from(since.subsec_nanos() > 0);
        from + Duration::from_secs(since.as_secs() + up)
    }

    /// The folders whose wait is over at `now`; they wait no more.
    pub(super) fn due(&mut self, now: Instant) -> Vec<PathBuf> {
        if self.next().is_none_or(|at| at > now) {
            return Vec::new();
        }
        let due = self.waiting.iter().filter(|(_, w)| w.until <= now);
        let ready: Vec<PathBuf> = due.map(|(d, _)| d.clone()).collect();
        for d in &ready {
            self.done(d);
        }
        ready
    }

    /// The folders that wait.
    pub(super) fn waits(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.waiting.keys().cloned()
    }

    /// Only the folders that `keep` holds for still wait, and are still known as listed.
    pub(super) fn keep(&mut self, keep: impl Fn(&Path) -> bool) {
        let out = self.waiting.keys().filter(|d| !keep(d));
        for d in out.cloned().collect::<Vec<_>>() {
            self.done(&d);
        }
        self.listed.retain(|d, _| keep(d));
    }

    /// When the next wait is over.
    pub(super) fn next(&self) -> Option<Instant> {
        self.ends.keys().next().copied()
    }

    /// Every change that waits came after this; `None` when none does.
    pub(super) fn waits_since(&self) -> Option<Instant> {
        self.starts.keys().next().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// Whether a change in `/d` waits `after` a listing that took `took`.
    fn waits(took: Duration, after: Duration, names: bool) -> bool {
        let (mut p, t) = (Paces::default(), Instant::now());
        p.listed(Path::new("/d"), took, t);
        let now = t + after;
        assert!(
            !p.hold(Path::new("/other"), names, now, now),
            "never listed before"
        );
        let held = p.hold(Path::new("/d"), names, now, now);
        assert_eq!(p.next().is_some(), held);
        held
    }

    #[test]
    fn a_folder_waits_by_what_its_listing_took() {
        assert!(waits(MS, 900 * MS, true));
        assert!(!waits(MS, 1000 * MS, true));
        // 200 ms: names after 2 s, a file changed in place after 10 s.
        assert!(waits(200 * MS, 1900 * MS, true));
        assert!(!waits(200 * MS, 2000 * MS, true));
        assert!(waits(200 * MS, 9900 * MS, false));
        assert!(!waits(200 * MS, 10_000 * MS, false));
        // However long it took, no change waits for ever.
        assert!(!waits(60_000 * MS, 10_000 * MS, true));
        assert!(!waits(60_000 * MS, 60_000 * MS, false));
    }

    #[test]
    fn what_waits_comes_due_together_and_once() {
        let (mut p, t) = (Paces::default(), Instant::now());
        p.listed(Path::new("/a"), MS, t);
        p.listed(Path::new("/b"), MS, t + 300 * MS);
        assert!(p.hold(Path::new("/a"), false, t + 400 * MS, t + 400 * MS));
        assert!(p.hold(Path::new("/b"), false, t + 500 * MS, t + 500 * MS));
        assert_eq!(p.waits_since(), Some(t + 400 * MS));
        // `/a` at 1 s, which the seconds count from; `/b` is due at 1.3 s, so at 2 s.
        assert_eq!(p.next(), Some(t + 1000 * MS));
        assert!(p.due(t + 999 * MS).is_empty());
        assert_eq!(p.due(t + 1000 * MS), [PathBuf::from("/a")]);
        assert_eq!(p.waits_since(), Some(t + 500 * MS));
        assert!(p.due(t + 1999 * MS).is_empty());
        assert_eq!(p.due(t + 2000 * MS), [PathBuf::from("/b")]);
        assert!(p.waits_since().is_none() && p.next().is_none());
    }

    /// A name that came while a change in place waited brings the listing forward, and a later
    /// change in place does not put it back.
    #[test]
    fn a_new_name_shortens_the_wait() {
        let (mut p, t) = (Paces::default(), Instant::now());
        let d = Path::new("/d");
        p.listed(d, 200 * MS, t);
        assert!(p.hold(d, false, t + 10 * MS, t + 10 * MS));
        assert_eq!(p.next(), Some(t + 10_000 * MS));
        assert!(p.hold(d, true, t + 20 * MS, t + 20 * MS));
        assert_eq!(p.next(), Some(t + 2000 * MS));
        assert!(p.hold(d, false, t + 30 * MS, t + 30 * MS));
        assert_eq!(p.next(), Some(t + 2000 * MS));
        assert_eq!(p.waits_since(), Some(t + 10 * MS), "the first still waits");
        // Listed meanwhile for another reason: nothing is left to wait for.
        p.listed(d, MS, t + 40 * MS);
        assert!(p.next().is_none());
    }

    #[test]
    fn folders_listed_long_ago_are_forgotten() {
        let (mut p, t) = (Paces::default(), Instant::now());
        for i in 0..10_000u32 {
            p.listed(&PathBuf::from(format!("/{i}")), MS, t + i * 10 * MS);
        }
        assert!(p.listed.len() < 1000, "{}", p.listed.len());
        // Nor do those of the last burst stay, though nothing is listed after it.
        for i in 0..10_000u32 {
            p.listed(&PathBuf::from(format!("/{i}")), MS, t);
        }
        p.trim(t + Duration::from_secs(300));
        assert_eq!((p.listed.len(), p.listed.capacity()), (0, 0));
    }
}
