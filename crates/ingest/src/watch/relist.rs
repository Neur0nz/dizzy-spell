//! Listing changed folders again and walking new ones, many at a time.

use super::catch_up::{send_found, Found};
use super::pace::Paces;
use super::run::Run;
use super::watches::{modified, PER_FOLDER};
use super::{WatchOptions, WatchStats, Watcher};
use crate::apply::{Closed, Listing, Sink};
use crate::flight::{side_by_side, Flight, Flights};
use crate::list::{list, meta_of, Rules};
use crate::path::{components, seconds};
use index_core::Attrs;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

impl Watcher {
    /// Of `trees`, the ones to walk: each not inside another, and not left out. Nothing left
    /// out is walked or listed: either would put it, and the folders above it, in the index.
    /// This and `gather` are the one gate for both, whatever asked for them.
    pub(super) fn outer_trees(
        &self,
        trees: BTreeSet<PathBuf>,
        seen: &mut HashMap<PathBuf, bool>,
    ) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for t in trees {
            // In order, so what lies inside a tree follows it directly.
            if !out.last().is_some_and(|o| t.starts_with(o)) && !self.left_out(&t, seen) {
                out.push(t);
            }
        }
        out
    }

    /// Walk `trees` (from `outer_trees`), then list again each folder of `lists` not inside
    /// one of them and not left out, handing each result to `emit` in that order.
    pub(super) fn gather(
        &self,
        trees: &[PathBuf],
        lists: &mut BTreeSet<PathBuf>,
        seen: &mut HashMap<PathBuf, bool>,
        emit: &mut dyn FnMut(Found) -> Result<(), Closed>,
    ) -> Result<(), Closed> {
        self.walk_trees(trees, emit)?;
        let walked: HashSet<&Path> = trees.iter().map(PathBuf::as_path).collect();
        lists.retain(|d| !d.ancestors().any(|a| walked.contains(a)) && !self.left_out(d, seen));
        // On a share each listing waits on round trips, so a burst of changed folders there
        // is listed side by side, a chunk at a time; the listings are handed on one at a time,
        // in order, parents first. Elsewhere listing is quick: one at a time, on this thread,
        // as each is handed on. Decided once: a folder found gone queues only its parent,
        // which is local when it is.
        if !lists.iter().any(|d| self.rules.net.is_remote(d)) {
            while let Some(d) = lists.pop_first() {
                self.relist(&d, lists, emit)?;
            }
            return Ok(());
        }
        while !lists.is_empty() {
            let mut chunk = Vec::new();
            while chunk.len() < RELIST_CHUNK {
                let Some(d) = lists.pop_first() else {
                    break;
                };
                chunk.push(d);
            }
            // A folder listed while its parent is still being listed is handed on after it.
            // Should it go in between, its listing puts it back until the event for its going
            // lists the parent again.
            for (d, got) in self.list_many(chunk) {
                self.handle(&d, got, lists, emit)?;
            }
        }
        Ok(())
    }

    /// List `dirs`, on a share, side by side: as many at once as the watcher's controller
    /// finds the share takes (`WalkOptions::flight`; a burst of 200 changed folders otherwise
    /// waits 200 listings' worth of round trips). Results come back in `dirs`' order.
    /// Folders on different servers are listed at the same time, each server's as many at
    /// once as its own controller allows.
    fn list_many(&self, dirs: Vec<PathBuf>) -> Vec<(PathBuf, Relisted)> {
        let (rules, stats, opt) = (&self.rules, &*self.stats, &self.opt);
        let paces = &self.paces;
        let flights = self.listings_in_flight();
        // Each server's folders, by their place in `dirs`.
        let mut servers: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, d) in dirs.iter().enumerate() {
            let s = rules.net.server_of(d);
            match servers.iter_mut().find(|(k, _)| *k == s) {
                Some((_, v)) => v.push(i),
                None => servers.push((s, vec![i])),
            }
        }
        let mut got: Vec<Option<Relisted>> = Vec::new();
        got.resize_with(dirs.len(), || None);
        let each = |(server, idx): &(String, Vec<usize>)| {
            // Folders not on a share (`gather` sends them along with a share's) are listed
            // side by side too, but tell nothing of a share's latency: a fixed controller of
            // their own, not one kept in the watcher's.
            let most = opt.walk.remote_threads.max(1);
            let flight = if server.is_empty() {
                Arc::new(Flight::new(most, most, most))
            } else {
                flights.get(server)
            };
            side_by_side(idx.len(), &flight, opt.walk.remote_threads, |j| {
                let d = &dirs[idx[j]];
                if !server.is_empty() && flight.is_down() {
                    // Its server stopped answering: not another timeout for each folder.
                    rules.learnt.failures.not_tried(d, &crate::net::no_answer());
                    return (Relisted::Unreadable(Answer::None), None);
                }
                let r = paced(d, rules, stats, opt, paces);
                match r {
                    Relisted::Unreadable(Answer::None) => flight.dropped_ungated(),
                    Relisted::Unreadable(Answer::Unclear) => {}
                    _ => {
                        flight.answered();
                    }
                }
                // Only a listing that read to the end tells the share's latency; one that
                // failed may have failed at once.
                let measured = matches!(r, Relisted::Listed(..)).then_some(false);
                (r, measured)
            })
        };
        let lists: Vec<Vec<Relisted>> = if servers.len() == 1 {
            vec![each(&servers[0])]
        } else {
            std::thread::scope(|sc| {
                let hs: Vec<_> = servers.iter().map(|g| sc.spawn(move || each(g))).collect();
                hs.into_iter()
                    .map(|h| h.join().expect("a listing thread"))
                    .collect()
            })
        };
        for ((_, idx), list) in servers.iter().zip(lists) {
            for (i, r) in idx.iter().zip(list) {
                got[*i] = Some(r);
            }
        }
        dirs.into_iter()
            .zip(got.into_iter().map(|r| r.expect("every folder listed")))
            .collect()
    }

    /// The modified time of each folder of `chunk`, as `modified` reads it: side by side
    /// when they are on a share. `None` for one that its share did not answer for: listing it
    /// would not be answered either, and once the share is back its time tells whether it
    /// changed meanwhile.
    pub(super) fn times_of(
        &self,
        chunk: &[(PathBuf, Option<SystemTime>)],
    ) -> Vec<Option<Option<SystemTime>>> {
        match chunk {
            [(p, _)] if !self.rules.net.is_remote(p) => vec![Some(modified(p))],
            // A chunk is of one server (`poll`).
            _ => {
                let flight = self
                    .polls_in_flight
                    .get(&self.rules.net.server_of(&chunk[0].0));
                side_by_side(chunk.len(), &flight, self.opt.walk.remote_threads, |i| {
                    let (p, _) = &chunk[i];
                    if flight.is_down() {
                        return (None, None);
                    }
                    match poll_metadata(p) {
                        Ok(m) => {
                            flight.answered();
                            (Some(m.modified().ok()), Some(false))
                        }
                        Err(e) if crate::net::unanswered(&e) => {
                            flight.dropped_ungated();
                            (None, None)
                        }
                        Err(_) => (Some(None), None),
                    }
                })
            }
        }
    }

    /// The controllers of listings on shares, set by `new`.
    fn listings_in_flight(&self) -> &Flights {
        self.opt
            .walk
            .flight
            .as_deref()
            .expect("set by Watcher::new")
    }

    /// Walk each of `trees` whole, none inside another, handing the walks to `emit`. Trees
    /// that appeared together, as when an archive is unpacked, are walked together,
    /// `WALK_CHUNK` at a time: starting a walk's threads costs more than reading a small
    /// folder. Each root's trees are apart, and those on a share from the others, since how a
    /// walk runs is decided for all of its trees. A walk puts the folders above its trees too,
    /// so no tree may be left out (`outer_trees` checks).
    pub(super) fn walk_trees(
        &self,
        trees: &[PathBuf],
        emit: &mut dyn FnMut(Found) -> Result<(), Closed>,
    ) -> Result<(), Closed> {
        let mut alike: BTreeMap<(Option<&Path>, bool), Vec<PathBuf>> = BTreeMap::new();
        for t in trees {
            let how = (self.root_of(t), self.rules.net.any_under(t));
            alike.entry(how).or_default().push(t.clone());
        }
        for chunk in alike.values().flat_map(|ts| ts.chunks(WALK_CHUNK)) {
            self.stats.tree_walks.fetch_add(chunk.len() as u64, Relaxed);
            emit(Found::Walk(Arc::new(self.walk_paths(chunk.to_vec()))))?;
        }
        Ok(())
    }

    /// List `d` again and hand the listing to `emit`. Returns the folders in it the walk would
    /// go into. A folder gone is dropped by its parent's listing: the parent joins `lists`. A
    /// root gone is walked, which removes it.
    pub(super) fn relist(
        &self,
        d: &Path,
        lists: &mut BTreeSet<PathBuf>,
        emit: &mut dyn FnMut(Found) -> Result<(), Closed>,
    ) -> Result<Vec<PathBuf>, Closed> {
        let got = paced(d, &self.rules, &self.stats, &self.opt, &self.paces);
        self.handle(d, got, lists, emit)
    }

    /// Hand on what listing `d` again gave (`relisted`), as `relist` describes.
    fn handle(
        &self,
        d: &Path,
        got: Relisted,
        lists: &mut BTreeSet<PathBuf>,
        emit: &mut dyn FnMut(Found) -> Result<(), Closed>,
    ) -> Result<Vec<PathBuf>, Closed> {
        match got {
            Relisted::Listed(listing, found) => {
                emit(Found::List(listing))?;
                Ok(found)
            }
            Relisted::Gone => {
                self.forget(d);
                if self.roots.iter().any(|r| r == d) {
                    self.walk_trees(&[d.to_path_buf()], emit)?;
                } else if let Some(p) = d.parent() {
                    if self.under_roots(p) {
                        lists.insert(p.to_path_buf());
                    }
                }
                Ok(Vec::new())
            }
            Relisted::Unreadable(_) => {
                // What the index keeps as listed for it is forgotten.
                emit(Found::Unlisted(components(d)))?;
                Ok(Vec::new())
            }
        }
    }

    /// `p` went: forget the watches at and beneath it (Linux), and what was learnt of it.
    pub(super) fn forget(&self, p: &Path) {
        self.rules.went(p);
        if PER_FOLDER {
            self.watches.lock().unwrap().forget(p, &self.stats);
        }
    }
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    #[cfg(test)]
    pub(super) fn relist(&mut self, d: &Path) -> Result<(), Closed> {
        self.relist_found(d).map(|_| ())
    }

    /// List `d` again and send the listing (`Watcher::relist`). Returns the folders in it the
    /// walk would go into.
    pub(super) fn relist_found(&mut self, d: &Path) -> Result<Vec<PathBuf>, Closed> {
        let sink = &self.sink;
        self.w
            .relist(d, &mut self.lists, &mut |f| send_found(sink, &f))
    }

    /// List a polled folder again; folders new in it are walked at the next flush.
    fn relist_polled(&mut self, d: &Path) -> Result<(), Closed> {
        let found = self.relist_found(d)?;
        self.walk_new(found);
        Ok(())
    }

    /// List polled folders again, as `relist_polled` does; those on a share side by side
    /// (`Watcher::list_many`), a chunk at a time, handed on in order.
    pub(super) fn relist_polled_many(&mut self, ds: Vec<PathBuf>) -> Result<(), Closed> {
        let (remote, local): (Vec<PathBuf>, Vec<PathBuf>) =
            ds.into_iter().partition(|d| self.w.rules.net.is_remote(d));
        for d in local {
            self.relist_polled(&d)?;
        }
        for chunk in remote.chunks(RELIST_CHUNK) {
            for (d, got) in self.w.list_many(chunk.to_vec()) {
                let sink = &self.sink;
                let found = self
                    .w
                    .handle(&d, got, &mut self.lists, &mut |f| send_found(sink, &f))?;
                self.walk_new(found);
            }
        }
        Ok(())
    }

    /// Folders found in a polled folder that are neither watched nor polled are new: walked
    /// at the next flush.
    fn walk_new(&mut self, found: Vec<PathBuf>) {
        for f in found {
            let known = {
                let w = self.w.watches.lock().unwrap();
                w.is_watched(f.as_path()) || w.polled.contains_key(&f)
            };
            if !known {
                self.trees.insert(f);
            }
        }
    }
}

/// How many folders are listed again side by side (`Watcher::list_many`) before their
/// listings are handed on, which bounds what is held at once.
const RELIST_CHUNK: usize = 256;

/// The most trees one walk takes (`Watcher::walk_trees`), which bounds what is held at once.
const WALK_CHUNK: usize = 1024;

/// What listing a folder again gave.
enum Relisted {
    /// Its listing, and the folders in it the walk would go into.
    Listed(Arc<Listing>, Vec<PathBuf>),
    /// It is not there.
    Gone,
    /// It cannot be read now: what the index has is left. And what that says of its server.
    Unreadable(Answer),
}

/// What a listing that failed says of the server it was asked of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// It answered: no permission, or it is too busy.
    Given,
    /// It did not: the connection dropped or timed out.
    None,
    /// Neither.
    Unclear,
}

/// List `d` again: the part of `Watcher::relist` that touches only the file system and
/// counters, so that several can run at once.
fn relisted(d: &Path, rules: &Rules, stats: &WatchStats, opt: &WatchOptions) -> Relisted {
    let began = oskit::now();
    let stamp = std::fs::symlink_metadata(d);
    match list(d, rules) {
        Ok(children) => {
            stats.relists.fetch_add(1, Relaxed);
            // A folder whose listing failed is walked whole soon: this listing does not go
            // into its folders.
            rules.learnt.failures.relisted(d);
            rules.learnt.failures.keep_in(d, &children);
            let own = match &stamp {
                Ok(m) if rules.net.is_remote(d) => Some(seconds(m.modified())),
                _ => None,
            };
            let kept = crate::walk::to_keep(own, began, &children);
            if let Some(p) = &opt.walk.progress {
                p.fetch_add(children.len() as u64, Relaxed);
            }
            let found = children
                .iter()
                .filter(|c| c.descend)
                .map(|c| d.join(&c.name))
                .collect();
            let comps = components(d);
            // The folder's own values, read as a walk reads them from its parent.
            let (modified, extra) = match (&stamp, comps.last()) {
                (Ok(m), Some(name)) => {
                    let own = meta_of(m, name, rules.wanted);
                    (own.modified, own.extra)
                }
                _ => (seconds(stamp.and_then(|m| m.modified())), Attrs::default()),
            };
            Relisted::Listed(
                Arc::new(Listing {
                    comps,
                    modified,
                    extra,
                    children,
                    kept,
                }),
                found,
            )
        }
        // Not a server that cannot be found, which Windows calls `NotFound` too.
        Err(e) if crate::net::not_found(&e) => Relisted::Gone,
        // Its kept time is forgotten (`Watcher::handle`), which is always safe.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            Relisted::Unreadable(Answer::Given)
        }
        // The change this listing was for is not in the index: it is listed again later.
        Err(e) => {
            rules.learnt.failures.record_alone(d, &e);
            Relisted::Unreadable(if crate::failed::too_busy(&e) {
                Answer::Given
            } else if crate::net::unanswered(&e) {
                Answer::None
            } else {
                Answer::Unclear
            })
        }
    }
}

/// `relisted`, noting when `d` was listed and how long it took, for its next time.
fn paced(
    d: &Path,
    rules: &Rules,
    stats: &WatchStats,
    opt: &WatchOptions,
    paces: &Mutex<Paces>,
) -> Relisted {
    let began = Instant::now();
    let got = relisted(d, rules, stats, opt);
    let now = Instant::now();
    paces.lock().unwrap().listed(d, now - began, now);
    got
}

/// A polled folder's metadata.
fn poll_metadata(p: &Path) -> io::Result<std::fs::Metadata> {
    #[cfg(test)]
    crate::net::down_fault(p)?;
    std::fs::symlink_metadata(p)
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::watch::catch_up::{send_found, Found};
    use crate::watch::run::Run;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Snapshot, Writer, WriterOptions};
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::time::Instant;

    /// A folder that could not be read, deleted or renamed since, is not said to be unreadable
    /// for good: its parent's listing takes it out, and what failed below it, and nothing else.
    #[test]
    fn a_failed_folder_that_is_gone_leaves_the_log() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for f in ["old/in", "old.x", "stays", "other/old"] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        watcher.walk();
        let failures = watcher.rules.learnt.failures.clone();
        let mut run = Run::new(watcher, Collect(Arc::default()));
        let fail = |p: &str| {
            let denied = crate::FailureKind::NoPermission;
            failures.record(&root.join(p), denied, &"denied", false);
        };
        for p in ["old", "old/in", "old.x", "stays", "other/old"] {
            fail(p);
        }
        let failed = || {
            let all = failures.snapshot().folders.into_iter();
            let short = all.map(|f| f.path.strip_prefix(&root).unwrap().to_path_buf());
            short.collect::<Vec<_>>()
        };
        run.relist(&root).unwrap();
        assert_eq!(failed().len(), 5, "all are there");
        std::fs::remove_dir_all(root.join("old")).unwrap();
        // A file by that name has nothing to read.
        std::fs::write(root.join("old"), b"1").unwrap();
        run.relist(&root).unwrap();
        assert_eq!(failed(), ["old.x", "other/old", "stays"].map(PathBuf::from));
        // A walk's listing says it too.
        std::fs::remove_dir(root.join("stays")).unwrap();
        run.w
            .walk_trees(std::slice::from_ref(&root), &mut |_| Ok(()))
            .unwrap();
        assert!(!failed().contains(&PathBuf::from("stays")));
    }

    /// A folder that was left out by its attributes (Windows: hidden, system) is walked
    /// whole when it changes, not only put as an entry by its parent's listing.
    #[test]
    fn a_folder_left_out_by_attributes_is_walked_when_it_changes() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("x/inner")).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        run.touched(&root.join("x"), false, false);
        assert!(
            run.trees.is_empty(),
            "an ordinary change lists the parent only"
        );
        run.lists.clear();
        // As `list` records a folder `by_meta` left out.
        run.w.rules.learnt.skipped_dirs.insert(root.join("x"));
        assert!(run.w.rules.was_skipped_dir(&root.join("x")));
        run.touched(&root.join("x"), false, false);
        assert_eq!(run.trees, BTreeSet::from([root.join("x")]));
        run.flush().unwrap();
        assert!(
            !run.w.rules.was_skipped_dir(&root.join("x")),
            "walked, so forgotten"
        );
    }

    /// Folders that appear together are walked together, a share's apart from the others.
    #[cfg(target_os = "linux")]
    #[test]
    fn folders_that_appear_together_are_walked_together() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let first = Snapshot::new(Arc::new(
            watcher.walk().build(&BuildOptions::default()).unwrap(),
        ));
        let mut w = Writer::new(&first, WriterOptions::default());
        mount_nas(&mut watcher, &nas);
        let mut trees = BTreeSet::new();
        for dir in [&root, &nas] {
            for i in 0..2000 {
                let t = dir.join(format!("t{i}"));
                std::fs::create_dir_all(t.join("in")).unwrap();
                std::fs::write(t.join("in/f"), b"1").unwrap();
                trees.insert(t);
            }
        }
        let items = Arc::new(Mutex::new(Vec::new()));
        let run = run_for(watcher, &items);
        let trees = run.w.outer_trees(trees, &mut HashMap::new());
        let mut walks = 0;
        run.w
            .gather(
                &trees,
                &mut BTreeSet::new(),
                &mut HashMap::new(),
                &mut |f| {
                    walks += 1;
                    send_found(&run.sink, &f)
                },
            )
            .unwrap();
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        apply(&items, &mut w);
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 4000);
        for t in &trees {
            let f = t.join("in/f");
            assert_eq!(find(&w, &f).map(|f| f.size), Some(1), "{}", f.display());
        }
        assert_eq!(walks, 4, "two chunks for each");
    }

    /// A burst of changed folders on a share is listed side by side and applied as if one at a
    /// time: every listing lands, a folder gone is dropped by its parent's listing, and a
    /// folder that cannot be read keeps what the index has.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_burst_of_share_folders_is_listed_side_by_side() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        let n = RELIST_CHUNK + 40;
        for i in 0..n {
            std::fs::create_dir_all(nas.join(format!("f{i}"))).unwrap();
            std::fs::write(nas.join(format!("f{i}/x")), b"1").unwrap();
        }
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &nas);
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        for i in 0..n {
            std::fs::write(nas.join(format!("f{i}/y")), b"22").unwrap();
        }
        std::fs::remove_dir_all(nas.join("f3")).unwrap();
        let cut = nas.join("f5");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((cut.join("y"), io::ErrorKind::NotConnected));
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        let before = run.w.stats.relists.load(Relaxed);
        run.lists.extend((0..n).map(|i| nas.join(format!("f{i}"))));
        run.flush().unwrap();
        apply(&items, &mut w);
        crate::net::FAULTS
            .lock()
            .unwrap()
            .retain(|(p, _)| !p.starts_with(&cut));
        for i in (0..n).filter(|&i| i != 3 && i != 5) {
            let y = nas.join(format!("f{i}/y"));
            assert_eq!(find(&w, &y).map(|f| f.size), Some(2), "{}", y.display());
        }
        assert!(find(&w, &nas.join("f3")).is_none());
        assert!(find(&w, &nas.join("f5/x")).is_some());
        assert!(find(&w, &nas.join("f5/y")).is_none());
        // Each listed once, and `nas` once for the folder that went.
        assert_eq!(run.w.stats.relists.load(Relaxed) - before, n as u64 - 2 + 1);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// Times relisting 200 folders of the share at `$RELIST_SHARE` (a latency simulator),
    /// one at a time and side by side.
    #[test]
    #[ignore]
    fn relist_burst_bench() {
        let Ok(share) = std::env::var("RELIST_SHARE") else {
            return;
        };
        let share = PathBuf::from(share);
        let watcher = Watcher::new(std::slice::from_ref(&share), &WatchOptions::default()).unwrap();
        assert!(watcher.rules.net.is_remote(&share), "not a network mount");
        let mut dirs = Vec::new();
        let mut q = VecDeque::from([share.clone()]);
        while let Some(d) = q.pop_front() {
            if dirs.len() >= 200 {
                break;
            }
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                if e.file_type().unwrap().is_dir() {
                    q.push_back(e.path());
                }
            }
            dirs.push(d);
        }
        let mut sink = |_: Found| Ok(());
        let t = Instant::now();
        for d in &dirs {
            watcher.relist(d, &mut BTreeSet::new(), &mut sink).unwrap();
        }
        let one = t.elapsed();
        let mut lists: BTreeSet<PathBuf> = dirs.iter().cloned().collect();
        let t = Instant::now();
        watcher
            .gather(&[], &mut lists, &mut HashMap::new(), &mut sink)
            .unwrap();
        println!(
            "relist {} folders: one at a time {:.2} s, side by side {:.2} s",
            dirs.len(),
            one.as_secs_f64(),
            t.elapsed().as_secs_f64()
        );
    }

    /// A folder whose listing fails partway (the network dropped) keeps its entries, whether
    /// it is listed again or walked: a listing cut short is no listing.
    #[test]
    fn a_listing_cut_short_keeps_the_folder() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let a = root.join("a");
        std::fs::create_dir_all(&a).unwrap();
        for n in ["f", "g", "h"] {
            std::fs::write(a.join(n), b"1").unwrap();
        }
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let first = Snapshot::new(Arc::new(
            watcher.walk().build(&BuildOptions::default()).unwrap(),
        ));
        let mut w = Writer::new(&first, WriterOptions::default());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);

        std::fs::write(a.join("new"), b"22").unwrap();
        let g = a.join("g");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((g.clone(), io::ErrorKind::NotConnected));
        run.relist(&a).unwrap();
        run.note(Err(notify::Error::generic("lost").add_path(a.clone())));
        run.flush().unwrap();
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &g);
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 1);
        apply(&items, &mut w);
        for n in ["f", "g", "h"] {
            assert!(find(&w, &a.join(n)).is_some(), "{n} is kept");
        }
        assert!(find(&w, &a.join("new")).is_none());
    }
}
