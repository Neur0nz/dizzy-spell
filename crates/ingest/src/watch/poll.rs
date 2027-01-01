//! Polling of the folders without a watch.

use super::run::{Run, POLL_TICK};
use super::watches::{add_watches, max_user_watches, same_time};
use crate::apply::{Closed, Sink};
use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant, SystemTime};

/// Where polling is in its round, and when it last ran.
#[derive(Default)]
pub(super) struct Poll {
    /// The last folder checked in this round; `None` at a round's start.
    pub(super) cursor: Option<PathBuf>,
    round: u64,
    round_began: Option<Instant>,
    /// The system said that something changed after this, which the next round is to find.
    asked: Option<Instant>,
    /// The same of the round under way.
    answers: Option<Instant>,
    last_tick: Option<Instant>,
    /// Time spent past the allowance of earlier ticks, taken from the next ones: a chunk of
    /// folders on a share is checked whole, and can run past it.
    owed: Duration,
}

impl Poll {
    /// What the system says changed before this was looked for in every folder; `None` when
    /// all of it was.
    pub(super) fn asked_since(&self) -> Option<Instant> {
        self.answers.or(self.asked)
    }
}

/// How fast folders are polled.
pub(super) struct PollPace {
    /// How often a round under way goes on.
    pub(super) tick: Duration,
    /// The share of one core it may use.
    share: f64,
    /// The shortest time between two rounds.
    pub(super) min_round: Duration,
}

/// How long nobody must have searched before polling slows down.
const CALM_AFTER: Duration = Duration::from_secs(60);

/// How much slower: a share this many times smaller, in ticks and rounds this many times
/// further apart. A large tree with too few watches is polled without a break, so this is what
/// it costs all day with the window hidden: 1% of a core rather than 5%.
const CALM: u32 = 5;

/// The most folders looked at in one tick.
const PAGE: usize = 4096;

type Polled = BTreeMap<PathBuf, Option<SystemTime>>;

/// The next folders of `polled` after `after` in a round, at most `PAGE`, without those of the
/// tree `aside`: passed over whole, since a share may have a million and the walk that reads it
/// waits for the lock on them.
fn page_of(
    polled: &Polled,
    after: Option<&Path>,
    aside: Option<&Path>,
) -> Vec<(PathBuf, Option<SystemTime>)> {
    let from = after.map_or(Bound::Unbounded, Bound::Excluded);
    let mut page: Vec<_> = polled
        .range::<Path, _>((from, Bound::Unbounded))
        .take_while(|(p, _)| aside.is_none_or(|a| !p.starts_with(a)))
        .take(PAGE)
        .map(|(p, t)| (p.clone(), *t))
        .collect();
    let Some(end) = aside.and_then(past) else {
        return page;
    };
    let last = page.last().map(|(p, _)| p.as_path()).or(after);
    if last.is_none_or(|p| p < end.as_path()) {
        let rest = polled.range::<Path, _>((Bound::Included(end.as_path()), Bound::Unbounded));
        let rest = rest.take(PAGE - page.len());
        page.extend(rest.map(|(p, t)| (p.clone(), *t)));
    }
    page
}

/// The first path that could come after everything in `tree`; `None` when nothing does.
fn past(tree: &Path) -> Option<PathBuf> {
    let mut name = tree.file_name()?.to_os_string();
    name.push("\0");
    Some(tree.with_file_name(name))
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// The pace of polling now: gentler while nobody searches (`WatchOptions::searched`).
    pub(super) fn poll_pace(&self) -> PollPace {
        let opt = &self.w.opt;
        let calm = opt.searched.as_ref().is_some_and(|s| s.ago() >= CALM_AFTER);
        let slower = if calm { CALM } else { 1 };
        PollPace {
            tick: POLL_TICK * slower,
            share: opt.poll_share / f64::from(slower),
            min_round: opt.min_round * slower,
        }
    }

    /// Look at the folders without a watch: on a timer, or when the system says its record of
    /// changes moved on.
    pub(super) fn polled_tick(&mut self) -> Result<(), Closed> {
        let Some((flag, _)) = &self.woke else {
            return self.poll_tick();
        };
        if flag.load(Relaxed) {
            self.poll.asked.get_or_insert(self.heard);
            if self.aside.is_none() {
                flag.store(false, Relaxed);
                self.woken()?;
            }
        }
        // A round begun goes on at its pace until it is done.
        if self.poll.cursor.is_some() || self.round_wanted() {
            return self.poll_tick();
        }
        Ok(())
    }

    /// Whether another round is to begin once it may (`round_from`): always on a timer, else
    /// when the system said that something changed since the last began. The record names no
    /// deletion, only a look at every folder finds one: that waits for a long walk, whose
    /// folders are not looked at.
    pub(super) fn round_wanted(&self) -> bool {
        match &self.woke {
            None => !self.w.watches.lock().unwrap().polled.is_empty(),
            Some(_) => self.poll.asked.is_some() && self.aside.is_none(),
        }
    }

    /// When the next round may begin: no sooner than `min_round` after the last one began.
    /// `None` before the first.
    pub(super) fn round_from(&self) -> Option<Instant> {
        self.poll
            .round_began
            .map(|t| t + self.poll_pace().min_round)
    }

    /// The system said its record moved on (`Changes::observe`): list again the polled
    /// folders it names (a file changed in place does not move its folder's time). A round
    /// then looks at every polled folder's time.
    fn woken(&mut self) -> Result<(), Closed> {
        self.w.stats.woken.fetch_add(1, Relaxed);
        if let Some(j) = &self.w.journal {
            let named = j.since_last();
            let w = self.w.watches.lock().unwrap();
            match named {
                Some(named) => {
                    for p in named {
                        if w.is_watched(p.as_path()) {
                            // Its watch reports the change.
                        } else if w.polled.contains_key(&p) {
                            self.lists.insert(p);
                        } else {
                            // Neither watched nor polled: a folder with no row when the
                            // watches were set up (made since, by another app). Walking it
                            // watches it.
                            let root = self.w.root_of(&p);
                            if root.is_some() && !self.w.rules.skipped(root, &p) {
                                self.trees.insert(p);
                            }
                        }
                    }
                }
                // It could not tell: any polled folder may hold a file changed in place.
                None => self.lists.extend(w.polled.keys().cloned()),
            }
        }
        if !self.lists.is_empty() || !self.trees.is_empty() {
            self.flush()?;
        }
        Ok(())
    }

    /// Check polled folders for as long as `poll_share` of the time since the last tick
    /// allows, listing again those whose modified time moved (every one, in a full round) and
    /// walking folders that appeared in them. Listing counts against the same allowance, so a
    /// full round is as gentle as any other.
    pub(super) fn poll_tick(&mut self) -> Result<(), Closed> {
        let now = Instant::now();
        let pace = self.poll_pace();
        let since = self
            .poll
            .last_tick
            .map_or(Duration::from_millis(100), |t| now - t);
        self.poll.last_tick = Some(now);
        if self.poll.cursor.is_none() {
            if self.round_from().is_some_and(|t| t > now) {
                return Ok(());
            }
            self.poll.round_began = Some(now);
            self.poll.answers = self.poll.asked.take();
            // Free watches are offered to the polled folders once a round.
            let mut w = self.w.watches.lock().unwrap();
            w.set_limit(max_user_watches());
            w.offered = Some(PathBuf::new());
        }
        let n = u64::from(self.w.opt.full_every);
        // Woken by the system instead, changes in place come from its record (`woken`).
        let full = self.woke.is_none() && n > 0 && self.poll.round % n == n - 1;
        // A tick still paying for an earlier chunk on a share checks nothing; otherwise it
        // checks at least one folder, or one chunk.
        let earned = since.mul_f64(pace.share);
        let owing = self.poll.owed > earned;
        let allowed = earned.saturating_sub(self.poll.owed);
        self.poll.owed = self.poll.owed.saturating_sub(earned);
        while now.elapsed() < allowed / 2 && self.offer_watches()? {}
        let mut remote = false;
        let page: Vec<(PathBuf, Option<SystemTime>)> = if owing {
            Vec::new()
        } else {
            let w = self.w.watches.lock().unwrap();
            let after = self.poll.cursor.as_deref();
            let aside = self.aside.as_ref().map(|a| a.tree.as_path());
            page_of(&w.polled, after, aside)
        };
        let page_len = page.len();
        let mut changed: Vec<PathBuf> = Vec::new();
        let mut checked = 0usize;
        let mut page = page.into_iter().peekable();
        while let Some((first, _)) = page.peek() {
            // A folder elsewhere is checked alone. Folders on a share are checked a chunk at a
            // time, side by side, as many at once as the share takes (`polls_in_flight`): one
            // after another, each stat waits a round trip, and 9.5k folders at 5 ms took 16
            // minutes a round.
            let chunk: Vec<(PathBuf, Option<SystemTime>)> = if self.w.rules.net.is_remote(first) {
                remote = true;
                // One server's folders, checked under its own controller.
                let net = &self.w.rules.net;
                let server = net.server_of(first);
                let most = (4 * self.w.polls_in_flight.get(&server).limit()).clamp(16, 1024);
                let mut c = Vec::new();
                while c.len() < most {
                    match page.next_if(|(p, _)| net.is_remote(p) && net.server_of(p) == server) {
                        Some(x) => c.push(x),
                        None => break,
                    }
                }
                c
            } else {
                page.next().into_iter().collect()
            };
            let times = self.w.times_of(&chunk);
            for ((p, was), now_time) in chunk.into_iter().zip(times) {
                checked += 1;
                let Some(now_time) = now_time else {
                    self.poll.cursor = Some(p);
                    continue;
                };
                let moved = !same_time(was, now_time);
                if moved {
                    self.w.stats.poll_changes.fetch_add(1, Relaxed);
                    self.share_used(&p, now);
                }
                if moved || full || now_time != was {
                    if let Some(t) = self.w.watches.lock().unwrap().polled.get_mut(&p) {
                        *t = now_time;
                    }
                }
                if moved || full {
                    changed.push(p.clone());
                }
                self.poll.cursor = Some(p);
            }
            // Listing what changed so far is part of this tick's cost.
            self.relist_polled_many(std::mem::take(&mut changed))?;
            if now.elapsed() >= allowed {
                break;
            }
        }
        self.relist_polled_many(std::mem::take(&mut changed))?;
        if remote {
            self.poll.owed += now.elapsed().saturating_sub(allowed);
        }
        self.w.stats.polls.fetch_add(checked as u64, Relaxed);
        if !owing && checked == page_len && page_len < PAGE {
            // Reached the end: the round is over.
            self.poll.cursor = None;
            self.poll.answers = None;
            self.poll.round += 1;
            self.w.stats.rounds.fetch_add(1, Relaxed);
            if let Some(t) = self.poll.round_began {
                self.w
                    .stats
                    .round_ms
                    .store(t.elapsed().as_millis() as u64, Relaxed);
            }
        }
        if !self.trees.is_empty() || !self.lists.is_empty() {
            self.flush()?;
        }
        Ok(())
    }

    /// Offer watches that are free to the next polled folders: that of a folder removed, or many
    /// at once when the user's limit was raised. Whether there may be more to do. One that gets
    /// a watch is listed once more after: a file changed in place since its last listing would
    /// never be found otherwise. One that cannot be watched stays polled.
    fn offer_watches(&mut self) -> Result<bool, Closed> {
        let mut w = self.w.watches.lock().unwrap();
        let free = w.free().min(64);
        let Some(after) = w.offered.take().filter(|_| free > 0) else {
            return Ok(false);
        };
        let mut some: Vec<PathBuf> = Vec::new();
        let mut last = None;
        let after = (Bound::Excluded(after), Bound::Unbounded);
        // Those on shares are none to watch: no more of them at once than of others.
        for p in w
            .polled
            .range::<PathBuf, _>(after)
            .map(|(p, _)| p)
            .take(4096)
        {
            if some.len() == free {
                break;
            }
            last = Some(p);
            if !w.net.is_remote(p) && !self.walked_aside(p) {
                some.push(p.clone());
            }
        }
        let last = last.cloned();
        let more = last.is_some();
        w.offered = last;
        drop(w);
        let refs: Vec<_> = some.iter().map(|p| (p.as_path(), None)).collect();
        add_watches(&self.w.watches, &refs, &self.w.stats);
        let w = self.w.watches.lock().unwrap();
        some.retain(|p| w.is_watched(p));
        drop(w);
        self.relist_polled_many(some)?;
        Ok(more)
    }
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Snapshot, Writer, WriterOptions};
    use std::sync::{Arc, Mutex};

    /// A round goes on around the tree of a long walk, wherever it stood.
    #[test]
    fn a_round_passes_over_the_tree_walked_meanwhile() {
        let all = ["/a", "/n", "/n/x", "/n/x/y", "/n!", "/n!/z", "/o"];
        let polled: Polled = all.iter().map(|p| (p.into(), None)).collect();
        let page = |after: Option<&str>, aside: &str| -> Vec<String> {
            let page = page_of(&polled, after.map(Path::new), Some(Path::new(aside)));
            let names = page.into_iter().map(|(p, _)| p);
            names.map(|p| p.to_str().unwrap().to_string()).collect()
        };
        assert_eq!(page(None, "/n"), ["/a", "/n!", "/n!/z", "/o"]);
        assert_eq!(page(Some("/a"), "/n"), ["/n!", "/n!/z", "/o"]);
        assert_eq!(page(Some("/n/x"), "/n"), ["/n!", "/n!/z", "/o"]);
        assert_eq!(page(Some("/n!"), "/n"), ["/n!/z", "/o"]);
        assert_eq!(page(Some("/a"), "/elsewhere"), all[1..]);
        assert!(page(None, "/").is_empty());
    }

    /// Polling slows down once nobody searches, and is as fast as ever when someone does.
    #[test]
    fn polling_is_gentler_while_nobody_searches() {
        use std::sync::atomic::AtomicU64;
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let ago = Arc::new(AtomicU64::new(u64::MAX));
        let a = ago.clone();
        let opt = WatchOptions {
            searched: Some(crate::Searched::new(move || {
                Duration::from_secs(a.load(Relaxed))
            })),
            ..WatchOptions::default()
        };
        let watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        let run = run_for(watcher, &Arc::new(Mutex::new(Vec::new())));
        let calm = run.poll_pace();
        assert!((calm.share - opt.poll_share / 5.0).abs() < 1e-9);
        assert_eq!(calm.min_round, opt.min_round * 5);
        assert_eq!(calm.tick, POLL_TICK * 5);
        ago.store(3, Relaxed);
        let now = run.poll_pace();
        assert_eq!((now.share, now.tick), (opt.poll_share, POLL_TICK));
        assert_eq!(now.min_round, opt.min_round);
    }

    /// With MediaStore's observer, folders without a watch are looked at when it says
    /// something changed, and a file changed in place there is found from its row.
    #[cfg(target_os = "linux")]
    #[test]
    fn mediastore_wakes_the_polled_folders() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/f"), b"1").unwrap();
        let fake = media_of(&root);
        let opt = WatchOptions {
            max_watches: Some(0),
            ..WatchOptions::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        with_media(&mut watcher, &fake, 5);
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        assert!(watcher
            .watches
            .lock()
            .unwrap()
            .polled
            .contains_key(&root.join("a")));
        let items = Arc::new(Mutex::new(Vec::new()));
        let handle = watcher.attach(Collect(items.clone()));
        // The watcher asks to be woken once it runs.
        let t = Instant::now();
        while fake.wake.lock().unwrap().is_none() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Written in place: the folder's time stays, only the row says so.
        std::fs::write(root.join("a/f"), b"4444").unwrap();
        fake.put(&root.join("a/f"), false);
        (fake.wake.lock().unwrap().as_ref().unwrap())();
        let t = Instant::now();
        loop {
            apply(&items, &mut w);
            if find(&w, &root.join("a/f")).map(|f| f.size) == Some(4) {
                break;
            }
            assert!(
                t.elapsed() < Duration::from_secs(5),
                "the change was not found"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(handle.stats().woken.load(Relaxed) >= 1);
    }

    /// Woken by the system less than a round's time after the last round began, the watcher looks
    /// as soon as it may: the record names no deletion. Until it has, no mark claims it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_wake_soon_after_a_round_is_answered_by_the_next() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("a")).unwrap();
        let old = root.join("a/old");
        std::fs::write(&old, b"1").unwrap();
        age(&root.join("a"), 100);
        let opt = WatchOptions {
            max_watches: Some(0),
            min_round: Duration::from_secs(600),
            ..WatchOptions::default()
        };
        let watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        run.woke = Some((flag.clone(), Arc::new(|| {})));
        let look = |run: &mut Run<Live>| {
            run.polled_tick().unwrap();
            while run.poll.cursor.is_some() {
                run.polled_tick().unwrap();
            }
            run.w.stats.rounds.load(Relaxed)
        };
        assert_eq!(look(&mut run), 1);
        assert_eq!(run.poll.asked_since(), None);
        assert!(!run.round_wanted());

        std::fs::remove_file(&old).unwrap();
        flag.store(true, Relaxed);
        assert_eq!(look(&mut run), 1, "too soon");
        assert_eq!(run.poll.asked_since(), Some(run.heard));
        assert!(run.round_wanted());
        assert!(ix.find(&old).is_some());

        run.w.opt.min_round = Duration::ZERO;
        assert_eq!(look(&mut run), 2);
        assert!(ix.find(&old).is_none());
        assert_eq!(run.poll.asked_since(), None);
    }

    /// Once the user's limit is raised, the folders polled for want of a watch get one, whatever
    /// comes before them that cannot have any, and nothing that changed meanwhile is missed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_raised_limit_gives_polled_folders_their_watches() {
        const FOLDERS: usize = 300;
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for i in 0..FOLDERS {
            std::fs::create_dir_all(root.join(format!("d{i}"))).unwrap();
            std::fs::write(root.join(format!("d{i}/f")), b"1").unwrap();
            std::fs::create_dir_all(root.join(format!("a-share/d{i}"))).unwrap();
        }
        let opt = WatchOptions {
            min_round: Duration::ZERO,
            poll_share: 1.0,
            full_every: 0,
            ..WatchOptions::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &root.join("a-share"));
        // As if the limit were 20.
        {
            let mut w = watcher.watches.lock().unwrap();
            w.limit = Some((20, 0.5));
            w.budget = 10;
        }
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let own = FOLDERS as u64 + 1;
        let short = {
            let w = run.w.watches.lock().unwrap();
            assert_eq!(w.watched(), 10);
            w.room(1 << 40).unwrap()
        };
        assert_eq!((short.limit, short.polled), (20, own - 10));
        assert!(short.is_short());
        // In place, which moves no folder's time.
        for i in 0..FOLDERS {
            std::fs::write(root.join(format!("d{i}/f")), b"4444").unwrap();
        }
        // A round reads the limit as it really is.
        let began = Instant::now();
        loop {
            run.poll_tick().unwrap();
            let w = run.w.watches.lock().unwrap();
            if w.watched() as u64 == own && w.offered.is_none() {
                assert_eq!(w.polled.len(), FOLDERS + 1, "only those of the share");
                let room = w.room(1 << 40).unwrap();
                assert_eq!((room.watched, room.polled), (own, 0));
                break;
            }
            drop(w);
            assert!(began.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
        // Those that were polled: the others' events wait in the queue, which nothing reads here.
        let found = |i| ix.find(&root.join(format!("d{i}/f"))).unwrap().size == 4;
        assert!((0..FOLDERS).filter(|&i| found(i)).count() >= FOLDERS - 10);
    }

    /// Folders on a network mount are polled, never watched: inotify would not report
    /// changes that other machines make to the share.
    #[cfg(target_os = "linux")]
    #[test]
    fn folders_on_a_network_mount_are_polled() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("local/x")).unwrap();
        std::fs::create_dir_all(root.join("nas/a/b")).unwrap();
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let nas = root.join("nas");
        mount_nas(&mut watcher, &nas);
        watcher.walk();
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        let w = watcher.watches.lock().unwrap();
        assert!(w.is_watched(root.join("local/x").as_path()));
        for p in ["nas", "nas/a", "nas/a/b"] {
            assert!(w.polled.contains_key(&root.join(p)), "{p} is polled");
            assert!(!w.is_watched(root.join(p).as_path()), "{p} is not watched");
        }
    }

    /// Folders on a share are polled side by side, a chunk at a time: a round checks each
    /// once, and every change lands, including a folder that appeared, which is walked.
    #[cfg(target_os = "linux")]
    #[test]
    fn share_folders_are_polled_side_by_side() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        let n = 300;
        for i in 0..n {
            std::fs::create_dir_all(nas.join(format!("f{i}"))).unwrap();
            std::fs::write(nas.join(format!("f{i}/x")), b"1").unwrap();
        }
        let opt = WatchOptions {
            min_round: Duration::ZERO,
            poll_share: 1.0,
            ..WatchOptions::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        let first = Snapshot::new(Arc::new(
            watcher.walk().build(&BuildOptions::default()).unwrap(),
        ));
        let mut w = Writer::new(&first, WriterOptions::default());
        let polled = watcher.watches.lock().unwrap().polled.len();
        assert_eq!(polled, n + 1, "the share's folders, and the share");
        // Folder times are whole seconds here and there: wait for the next one.
        std::thread::sleep(Duration::from_millis(1100));
        for i in (0..n).step_by(7) {
            std::fs::write(nas.join(format!("f{i}/y")), b"22").unwrap();
        }
        std::fs::create_dir_all(nas.join("f1/new/deeper")).unwrap();
        std::fs::write(nas.join("f1/new/deeper/z"), b"333").unwrap();
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        for _ in 0..1000 {
            run.poll_tick().unwrap();
            if run.w.stats.rounds.load(Relaxed) > 0 {
                break;
            }
        }
        assert_eq!(run.w.stats.rounds.load(Relaxed), 1);
        assert_eq!(run.w.stats.polls.load(Relaxed), polled as u64);
        run.flush().unwrap();
        apply(&items, &mut w);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        for i in (0..n).step_by(7) {
            let y = nas.join(format!("f{i}/y"));
            assert_eq!(find(&w, &y).map(|f| f.size), Some(2), "{}", y.display());
        }
        assert_eq!(
            find(&w, &nas.join("f1/new/deeper/z")).map(|f| f.size),
            Some(3)
        );
    }
}
