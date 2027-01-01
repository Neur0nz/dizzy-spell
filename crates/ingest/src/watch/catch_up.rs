//! Catching up at the start from what the system kept of the changes while nothing ran.

use super::checks::publish_listed;
use super::watches::{add_watches, PER_FOLDER};
use super::Watcher;
use crate::apply::{send_retry, send_walk, Closed, Listing, Sink};
use crate::journal;
use crate::path::components;
use crate::walk::Walked;
use index_core::{FullListing, Target};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl Watcher {
    /// Find what changed since an index was saved with `mark` (`Snapshot::mark`): from the
    /// change journal for the roots it can answer for (Windows), by walking the others whole.
    /// Does all the reading here: walks the roots, lists again each changed folder and walks
    /// each new folder, through the same gates as following changes (`gather`). Sends nothing;
    /// `send_catch_up` does, so the writer is never held while the disk is read. Without a
    /// journal this is `walk`.
    pub fn catch_up(&mut self, mark: Option<&[u8]>) -> CatchUp {
        self.catch_up_skipping(mark, None)
    }

    /// `catch_up`, skipping the share folders that did not change since they were last listed,
    /// as the index behind `index` keeps it (`walk::Seen`), while its last full listing is
    /// recent (`set_full_listing`): the catch-up after a restart, from a saved index that kept
    /// its listed times. `index` must hold what this watcher's roots held when it was saved,
    /// and answers only lookups meanwhile (the writer is not held). With an older full listing,
    /// or none, the index starts a new one (`what_to_read`), and every folder is listed. So it is
    /// without an `index`, or with one that keeps none: that listing is then the new full
    /// listing, which `send_catch_up` sends, if nothing failed.
    pub fn catch_up_skipping(
        &mut self,
        mark: Option<&[u8]>,
        index: Option<&(dyn Sink + Sync)>,
    ) -> CatchUp {
        self.rules.reset_counts();
        // An index answers searches already, and local changes wait for this to end.
        let wait = &mut self.opt.walk.outage_wait;
        *wait = (*wait).min(crate::walk::WATCHER_OUTAGE_WAIT);
        self.caught_up = true;
        let left = self.checks.left_off.take();
        if let (Some((left, _)), Some(ix)) = (&left, index) {
            // A writer that ended ends the start as well.
            let _ = self.forget_unlisted(left, ix);
        }
        // Good for this catch-up only: what it sends changes the index.
        let baseline = self.baseline.take();
        if mark.is_some() {
            self.watch_known_folders();
        }
        let mut plan = match &self.journal {
            Some(j) => j.plan(mark),
            None => journal::Plan::walk_all(&self.roots, journal::WhyWalked::NoJournal),
        };
        // The journal is cheap to read: a root it answered for need not wait to be idle.
        // One it did not, set aside by `walk_when_idle`, is walked by the watcher later.
        self.undefer(&plan.answered);
        if let Some(d) = &self.deferred {
            plan.retain_walk(|r| !d.roots.iter().any(|d| d == r));
        }
        if self.no_walks && !plan.walk.is_empty() {
            return CatchUp {
                put_off: Vec::new(),
                refused: plan.walk.into_iter().zip(plan.why).collect(),
                walked_roots: Vec::new(),
                walked_why: Vec::new(),
                answered_roots: Vec::new(),
                records: 0,
                lists: BTreeSet::new(),
                trees: BTreeSet::new(),
                skipped_unchanged: 0,
                same_as_baseline: 0,
                full_listing: None,
                found: Vec::new(),
            };
        }
        let put_off = self.put_off_shares(&plan.walk, left.as_ref());
        plan.retain_walk(|r| !put_off.iter().any(|p| p == r));
        let reads_shares =
            self.checks_wait() || plan.walk.iter().any(|r| self.rules.net.any_under(r));
        let index = match index {
            Some(ix) if reads_shares => self.what_to_read(Some(ix)),
            _ if reads_shares => self.what_to_read(None),
            _ => None,
        };
        if self.checks_wait() {
            self.checks.baseline = baseline.clone();
        }
        // What failed under the roots not walked now fails still, as far as anyone knows.
        let mut kept = plan.answered.clone();
        kept.extend(put_off.iter().cloned());
        kept.extend(self.deferred.iter().flat_map(|d| d.roots.iter().cloned()));
        self.rules.learnt.failures.keep_under(&kept);
        let mut found = Vec::new();
        let mut full_listing = None;
        let (mut skipped_unchanged, mut same_as_baseline) = (0, 0);
        if !plan.walk.is_empty() {
            let began = oskit::now();
            let (paths, baseline) = (plan.walk.clone(), baseline.as_deref());
            let walked = Arc::new(self.walk_paths_skipping(paths, index, baseline, &put_off));
            skipped_unchanged = walked.skipped_unchanged();
            same_as_baseline = walked.same_as_baseline();
            if index.is_none() && put_off.is_empty() {
                full_listing = self.full_listing_of(&plan.walk, &[&walked], began);
            }
            found.push(Found::Walk(walked));
        }
        let mut seen = HashMap::new();
        let mut lists = plan.lists.clone();
        let trees = self.outer_trees(plan.trees.clone(), &mut seen);
        let kept = self.gather(&trees, &mut lists, &mut seen, &mut |f| {
            found.push(f);
            Ok(())
        });
        debug_assert!(kept.is_ok(), "keeping never fails");
        CatchUp {
            refused: Vec::new(),
            walked_why: plan.walk.iter().cloned().zip(plan.why).collect(),
            walked_roots: plan.walk,
            answered_roots: plan.answered,
            records: plan.records,
            lists: plan.lists,
            trees: plan.trees,
            skipped_unchanged,
            same_as_baseline,
            full_listing,
            put_off,
            found,
        }
    }

    /// Before a catch-up that may walk nothing (inotify watches one folder at a time, and a
    /// walk is what sets the watches up): watch every folder the system's record knows of,
    /// then take the first mark afresh, since the one `new` took came before these watches.
    /// Catch-up then reads the record up to after this, and the watches see what follows.
    fn watch_known_folders(&mut self) {
        if !PER_FOLDER {
            return;
        }
        let Some(j) = &self.journal else {
            return;
        };
        let Some(folders) = j.folders() else {
            return;
        };
        let wanted: Vec<_> = folders
            .iter()
            .filter(|p| {
                let root = self.root_of(p);
                root.is_some() && !self.rules.skipped(root, p)
            })
            .map(|p| (p.as_path(), None))
            .collect();
        for batch in wanted.chunks(1024) {
            add_watches(&self.watches, batch, &self.stats);
        }
        self.start_mark = j.sample_now().map(|(_, m)| m);
    }

    /// Send what `catch_up` found to the writer behind `sink`, in the order it was found: the
    /// roots walked, then each new folder walked and each changed folder listed again. Then
    /// `attach` the watcher.
    pub fn send_catch_up(mut self, c: CatchUp, sink: &dyn Sink) -> (Watcher, Result<(), Closed>) {
        for f in &c.found {
            if let Err(e) = send_found(sink, f) {
                return (self, Err(e));
            }
        }
        // After everything it listed: the index keeps the full listing with what it found.
        if let Some(full) = c.full_listing {
            if let Err(e) = self.send_full_listing(sink, full) {
                return (self, Err(e));
            }
        }
        if c.walked_roots.iter().any(|r| self.rules.net.any_under(r)) {
            if let Err(e) = publish_listed(sink) {
                return (self, Err(e));
            }
        }
        (self, Ok(()))
    }
}

/// What `catch_up` found: the roots walked, and the folders the change journal says changed.
#[non_exhaustive]
pub struct CatchUp {
    /// Roots walked whole: the journal could not answer for them (or there is none).
    pub walked_roots: Vec<PathBuf>,
    /// Each root in `walked_roots`, with why the journal could not answer for it.
    pub walked_why: Vec<(PathBuf, crate::WhyWalked)>,
    /// Roots the journal answered for.
    pub answered_roots: Vec<PathBuf>,
    /// Journal records read.
    pub records: u64,
    /// Folders to list again, and new folders to walk, as the journal named them.
    pub lists: BTreeSet<PathBuf>,
    pub trees: BTreeSet<PathBuf>,
    /// Share folders the walk of the roots did not list because they had not changed since
    /// they were last listed (`Watcher::catch_up_skipping`).
    pub skipped_unchanged: u64,
    /// Folders the walk of the roots listed as its baseline holds them (`set_baseline`): not
    /// sent.
    pub same_as_baseline: u64,
    /// Roots that would have been walked whole, with why, when walks were refused
    /// (`Watcher::refuse_walks`): then nothing else was read.
    pub refused: Vec<(PathBuf, crate::WhyWalked)>,
    /// Shares left to the attached watcher (`Watcher::check_shares_later`).
    pub put_off: Vec<PathBuf>,
    /// The full listing the walk of the roots made, to send after what it found.
    full_listing: Option<FullListing>,
    /// What was read, in the order to send it.
    found: Vec<Found>,
}

/// A walk or a listing read, to be sent.
pub(super) enum Found {
    Walk(Arc<Walked>),
    List(Arc<Listing>),
    /// The folder at these names could not be listed, or is to be: the time kept for it says
    /// nothing.
    Unlisted(Vec<Vec<u8>>),
    /// As `Unlisted`, for the folder and all beneath it.
    AllUnlisted(Vec<Vec<u8>>),
}

/// Remove the entry at `p` from the index behind `sink`, with everything below it.
pub fn remove_entries(sink: &dyn Sink, p: &Path) -> Result<(), Closed> {
    let comps = components(p);
    send_retry(sink, || {
        let comps = comps.clone();
        Box::new(move |w: &mut dyn Target| crate::apply::remove_at(w, &comps))
    })
}

pub(super) fn send_found(sink: &dyn Sink, f: &Found) -> Result<(), Closed> {
    match f {
        Found::Walk(w) => send_walk(sink, w),
        Found::List(l) => send_retry(sink, || {
            let l = l.clone();
            Box::new(move |w: &mut dyn Target| l.apply(w))
        }),
        Found::Unlisted(c) => send_retry(sink, || {
            let c = c.clone();
            Box::new(move |w: &mut dyn Target| crate::apply::forget_listed(w, &c))
        }),
        Found::AllUnlisted(c) => send_retry(sink, || {
            let c = c.clone();
            Box::new(move |w: &mut dyn Target| crate::apply::forget_listed_under(w, &c))
        }),
    }
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::changes::Changes as _;
    use crate::journal::Journal;
    use crate::walk::WalkOptions;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Snapshot, Writer, WriterOptions};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Catch-up from a (simulated) change journal lists again only the folders it names and
    /// walks the folders that appeared, and ends with the same entries as a fresh walk. The
    /// watcher then sends its first journal position as the mark.
    #[test]
    fn a_journal_catch_up_lists_only_what_changed() {
        use crate::journal::tests::Fake;
        use crate::journal::{Mark, Record, RootPos};
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for f in ["a/x", "b/y", "quiet/z"] {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), b"1").unwrap();
        }
        let first = Snapshot::new(Arc::new(
            crate::walk::walk(std::slice::from_ref(&root), &WalkOptions::default())
                .unwrap()
                .build(&BuildOptions::default())
                .unwrap(),
        ));
        let mut w = Writer::new(&first, WriterOptions::default());

        // While closed: a file added in a, b's file removed, a new folder with a file in it,
        // and a change in `quiet` the journal does not name (it lists only what it names).
        std::fs::write(root.join("a/new"), b"22").unwrap();
        std::fs::remove_file(root.join("b/y")).unwrap();
        std::fs::create_dir_all(root.join("c/d")).unwrap();
        std::fs::write(root.join("c/d/e"), b"333").unwrap();
        std::fs::write(root.join("quiet/unseen"), b"1").unwrap();

        let fake = Arc::new(Fake::default());
        let pos = |next| RootPos {
            volume: 1,
            root_id: 2,
            journal: 3,
            first: 0,
            next,
            size: 0,
        };
        fake.pos.lock().unwrap().insert(root.clone(), pos(100));
        let ids = [
            (10, root.clone()),
            (11, root.join("a")),
            (12, root.join("b")),
            (13, root.join("c")),
        ];
        fake.paths.lock().unwrap().extend(ids.iter().cloned());
        let rec = |id, parent, reason, dir| Record {
            id,
            parent,
            reason,
            dir,
        };
        fake.records.lock().unwrap().extend([
            (60, rec(90, 11, 0x100, false)),
            (61, rec(91, 12, 0x200, false)),
            (62, rec(13, 10, 0x100, true)),
            (63, rec(92, 13, 0x100, true)), // c/d, whose id is not known: c is walked whole
        ]);
        let progress = Arc::new(AtomicU64::new(0));
        let mut opt = WatchOptions::default();
        opt.walk.progress = Some(progress.clone());
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        let settings = 77;
        watcher.journal = Some(Box::new(Journal::new(
            fake.clone(),
            settings,
            std::slice::from_ref(&root),
        )));
        watcher.start_mark = watcher.journal.as_ref().unwrap().sample().map(|(_, m)| m);
        let saved = Mark {
            settings,
            roots: vec![(root.clone(), pos(50))],
        }
        .encode();
        // Known from the run before: one in a place the journal says nothing of, and one in a
        // folder that is walked now, which lists it.
        let failures = watcher.rules.learnt.failures.clone();
        for p in [root.join("quiet"), root.join("c/d")] {
            failures.record(&p, crate::FailureKind::NoPermission, &"denied", false);
        }

        let c = watcher.catch_up(Some(&saved));
        assert!(c.walked_roots.is_empty());
        assert_eq!(c.answered_roots, vec![root.clone()]);
        let failed = failures.snapshot().folders;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].path, root.join("quiet"));
        assert_eq!(c.trees, BTreeSet::from([root.join("c")]));
        assert_eq!(
            c.lists,
            BTreeSet::from([root.clone(), root.join("a"), root.join("b"), root.join("c")])
        );
        // All the reading is done by now, so sending never holds the writer while the disk is
        // read: c walked, the root, a and b listed again (c's listing is inside its walk).
        let read = |w: &Watcher| {
            (
                w.stats.tree_walks.load(Relaxed),
                w.stats.relists.load(Relaxed),
            )
        };
        assert_eq!(read(&watcher), (1, 3));
        // root: a, b, c, quiet; a: x, new; b: nothing; c: d; c/d: e.
        assert_eq!(progress.load(Relaxed), 4 + 2 + 1 + 1);
        let items = Arc::new(Mutex::new(Vec::new()));
        let (watcher, r) = watcher.send_catch_up(c, &Collect(items.clone()));
        r.unwrap();
        assert_eq!(read(&watcher), (1, 3));
        apply(&items, &mut w);
        assert_eq!(find(&w, &root.join("a/new")).map(|f| f.size), Some(2));
        assert!(find(&w, &root.join("b/y")).is_none());
        assert_eq!(find(&w, &root.join("c/d/e")).map(|f| f.size), Some(3));
        assert!(
            find(&w, &root.join("quiet/unseen")).is_none(),
            "not named, not listed"
        );
        assert_eq!(watcher.stats.tree_walks.load(Relaxed), 1);

        // Attached, the watcher first sends where the journal stood when it started.
        let handle = watcher.attach(Collect(items.clone()));
        let t = Instant::now();
        while items.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(handle);
        apply(&items, &mut w);
        let s = w.publish().unwrap();
        let mark = Mark::decode(s.mark().unwrap()).unwrap();
        assert_eq!(
            mark.roots,
            vec![(
                root.clone(),
                RootPos {
                    first: 0,
                    ..pos(100)
                }
            )]
        );

        // A mark from other settings, or none, walks the root whole: `quiet` is found then.
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        watcher.journal = Some(Box::new(Journal::new(
            fake.clone(),
            settings + 1,
            std::slice::from_ref(&root),
        )));
        let c = watcher.catch_up(Some(&saved));
        assert_eq!(c.walked_roots, vec![root.clone()]);
        let (_, r) = watcher.send_catch_up(c, &Collect(items.clone()));
        r.unwrap();
        apply(&items, &mut w);
        assert!(find(&w, &root.join("quiet/unseen")).is_some());
    }

    /// Catch-up from MediaStore: a file added, a file deleted (no row says so; its folder's
    /// count does) and a new folder are found; a change MediaStore does not hold is not looked
    /// for, so nothing was walked whole.
    #[cfg(unix)]
    #[test]
    fn a_mediastore_catch_up_lists_only_what_changed() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for f in ["a/x", "b/y", "quiet/z"] {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), b"1").unwrap();
        }
        let first = Snapshot::new(Arc::new(
            crate::walk::walk(std::slice::from_ref(&root), &WalkOptions::default())
                .unwrap()
                .build(&BuildOptions::default())
                .unwrap(),
        ));
        let mut w = Writer::new(&first, WriterOptions::default());
        let fake = media_of(&root);
        // The mark the last run saved.
        let saved = crate::media::Media::new(fake.clone(), 77, std::slice::from_ref(&root))
            .sample()
            .unwrap()
            .1;

        // While closed.
        std::fs::write(root.join("a/new"), b"22").unwrap();
        fake.put(&root.join("a/new"), false);
        std::fs::remove_file(root.join("b/y")).unwrap();
        fake.delete(&root.join("b/y"));
        std::fs::create_dir_all(root.join("c/d")).unwrap();
        std::fs::write(root.join("c/d/e"), b"333").unwrap();
        for p in ["c", "c/d"] {
            fake.put(&root.join(p), true);
        }
        fake.put(&root.join("c/d/e"), false);
        std::fs::write(root.join("quiet/unseen"), b"1").unwrap();

        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        with_media(&mut watcher, &fake, 77);
        let censuses = fake.censuses.load(Relaxed);
        let c = watcher.catch_up(Some(&saved));
        // The first mark is taken again once every known folder is watched, and its census
        // serves the comparison.
        assert_eq!(fake.censuses.load(Relaxed), censuses + 1);
        #[cfg(target_os = "linux")]
        {
            let w = watcher.watches.lock().unwrap();
            for f in ["", "a", "b", "quiet"] {
                assert!(w.is_watched(root.join(f).as_path()), "{f} is watched");
            }
        }
        assert!(c.walked_roots.is_empty(), "{:?}", c.walked_why);
        assert_eq!(c.answered_roots, vec![root.clone()]);
        assert_eq!(c.trees, BTreeSet::from([root.join("c"), root.join("c/d")]));
        assert_eq!(
            c.lists,
            BTreeSet::from([
                root.clone(),
                root.join("a"),
                root.join("b"),
                root.join("c"),
                root.join("c/d")
            ])
        );
        let items = Arc::new(Mutex::new(Vec::new()));
        let (watcher, r) = watcher.send_catch_up(c, &Collect(items.clone()));
        r.unwrap();
        apply(&items, &mut w);
        assert_eq!(find(&w, &root.join("a/new")).map(|f| f.size), Some(2));
        assert!(find(&w, &root.join("b/y")).is_none());
        assert_eq!(find(&w, &root.join("c/d/e")).map(|f| f.size), Some(3));
        assert!(
            find(&w, &root.join("quiet/unseen")).is_none(),
            "not named, not listed"
        );
        assert_eq!(
            watcher.stats.tree_walks.load(Relaxed),
            1,
            "c, with c/d in it"
        );

        // Attached, the watcher first sends the mark it took at the start.
        let handle = watcher.attach(Collect(items.clone()));
        let t = Instant::now();
        while items.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(handle);
        apply(&items, &mut w);
        let s = w.publish().unwrap();
        let m = s.mark().unwrap();
        assert!(m.starts_with(b"DZM1"));
        // And from that mark nothing is left to do.
        let mut again =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        with_media(&mut again, &fake, 77);
        let c = again.catch_up(Some(m));
        assert!(c.lists.is_empty() && c.trees.is_empty() && c.walked_roots.is_empty());
    }
}
