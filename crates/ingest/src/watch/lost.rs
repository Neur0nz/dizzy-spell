//! Folders whose listing failed and roots out of reach: when to try them again.

use super::aside::arrived;
use super::checks::Check;
use super::gone::Gone;
use super::run::Run;
use super::watches::{unwatch_root, watch_root, PER_FOLDER};
use crate::apply::{Closed, Sink};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the watcher thread asks the failure log for folders due another try.
pub(super) const RETRY_CHECK: Duration = Duration::from_secs(5);

/// The most failed folders one `retry_tick` walks again.
const RETRIES_PER_TICK: usize = 32;

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// A watcher error naming a root on a share, or the root reported removed (Windows): the
    /// share may have gone offline, which ends its watch for good. Watch it again later; the
    /// walk after that finds what changed meanwhile. Watching a root that is still watched
    /// only replaces the watch, and one that was really removed is tried until it is back.
    pub(super) fn watch_lost(&mut self, paths: &[PathBuf]) {
        if PER_FOLDER {
            return;
        }
        for p in paths {
            if self.w.roots.contains(p) && self.w.rules.net.is_remote(p) {
                self.rewatch
                    .entry(p.clone())
                    .or_insert((Instant::now() + REWATCH_FIRST, REWATCH_FIRST));
            }
        }
    }

    /// Try again to watch the roots whose watch was lost or never set up, each when its wait
    /// is over. A root watched again is walked, which brings its part of the index up to date
    /// (and, where folders are watched one at a time, watches them). Whether they are there is
    /// asked on a thread of its own: a server that is away can take a long time to say
    /// nothing. That thread is not waited for when the watcher stops.
    pub(super) fn rewatch_tick(&mut self) -> Result<(), Closed> {
        let now = Instant::now();
        let Some(probe) = &self.probe else {
            let due: Vec<PathBuf> = self
                .rewatch
                .iter()
                .filter(|(_, (at, _))| *at <= now)
                .map(|(p, _)| p.clone())
                .collect();
            if !due.is_empty() {
                self.probe = Some(self.on_the_side(move || {
                    due.into_iter()
                        .map(|p| {
                            let real = crate::path::normalise(&p).ok();
                            (p, real)
                        })
                        .collect()
                }));
            }
            return Ok(());
        };
        // Roots are renamed below, which a long walk must not see halfway.
        if self.aside.is_some() {
            return Ok(());
        }
        let Some(probed) = arrived(probe) else {
            return Ok(());
        };
        self.probe = None;
        // `shares_now` is to say which are back: with only shares, whose next look may be far,
        // nothing else would soon.
        self.share_checked = None;
        for (p, real) in probed {
            if !self.rewatch.contains_key(&p) {
                // Taken out of the places meanwhile.
                continue;
            }
            // A root out of reach from the start was kept under the name it would normalise
            // to (`path::unreachable_root`); once it resolves, it takes its real name, the one
            // the index has it under from earlier runs.
            let Some(q) = real else {
                self.retry_later(&p, now);
                continue;
            };
            // Its real name may lie inside another root, or be one: that root covers it.
            let covered = self
                .w
                .roots
                .iter()
                .any(|r| *r != p && !self.w.rules.unresolved.contains(r) && q.starts_with(r));
            if covered {
                self.rewatch.remove(&p);
                self.w.roots.retain(|r| *r != p);
                self.w.rules.unresolved.retain(|r| *r != p);
                continue;
            }
            // Roots are watched whole (not Linux).
            let backend = Arc::clone(&self.w.watches.lock().unwrap().backend);
            if !PER_FOLDER && !watch_root(&backend, &q) {
                self.retry_later(&p, now);
                continue;
            }
            self.rewatch.remove(&p);
            self.w.rules.unresolved.retain(|r| *r != p);
            let owed = self.w.checks.owes(&p);
            if q != p {
                // Another root kept under the name it has now is this one.
                self.rewatch.remove(&q);
                self.w.rules.unresolved.retain(|r| *r != q);
                // And it may hold other roots, which its walk and watch now cover.
                let was = std::mem::take(&mut self.w.roots);
                let named = was
                    .iter()
                    .map(|r| if *r == p { q.clone() } else { r.clone() });
                self.w.roots = crate::path::outermost(named, &self.w.rules.unresolved);
                for r in was.iter().filter(|r| **r != p && !self.w.roots.contains(r)) {
                    self.rewatch.remove(r);
                    if !PER_FOLDER {
                        unwatch_root(&backend, r);
                    }
                }
                self.w.rx.set_roots(&self.w.roots);
            }
            if owed && self.w.checks.skips && self.w.rules.net.is_remote(&q) {
                let gone = Gone::default();
                self.w.checks.wait(Check { tree: q, gone }, false);
            } else {
                self.trees.insert(q);
            }
        }
        if !self.trees.is_empty() {
            self.flush()?;
        }
        Ok(())
    }

    /// Walk again the folders whose listing failed (`Failures::due`): a share that dropped or
    /// timed out mid-walk, a read error on a disk, whose folders are in the index without what
    /// is in them (after a first index or a rebuild) or with what an older walk found. A walk
    /// that lists one takes it out of the log; one that fails again records its next try,
    /// later each time. A root waiting to be watched again is walked then instead. At most
    /// `RETRIES_PER_TICK` a tick, each a stat and a walk on this thread, so that a share
    /// where a thousand folders failed does not keep events waiting for all of them; the rest
    /// stay due for the next ticks.
    pub(super) fn retry_tick(&mut self, now: Instant) -> Result<(), Closed> {
        let due = self.w.rules.learnt.failures.due(now, RETRIES_PER_TICK);
        for top in self.w.rules.learnt.failures.rest_due(now) {
            // More folders failed than the log names: what holds them is walked, or each root
            // when they are of several.
            let roots = self.w.roots.iter().filter(|r| r.starts_with(&top));
            let mut trees: Vec<PathBuf> = roots.cloned().collect();
            if trees.is_empty() && self.w.root_of(&top).is_some() {
                trees.push(top.clone());
            }
            trees.retain(|t| {
                !self
                    .w
                    .root_of(t)
                    .is_some_and(|r| self.rewatch.contains_key(r))
            });
            let away = |t: &PathBuf| {
                crate::net::root_metadata(t).is_err_and(|e| !crate::net::not_found(&e))
            };
            if trees.iter().any(away) {
                self.w.rules.learnt.failures.rest_waits(&top, now);
                continue;
            }
            self.w.rules.learnt.failures.rest_taken(&top, now);
            self.w.stats.retries.fetch_add(1, Relaxed);
            self.trees.extend(trees);
        }
        // Servers that did not answer for a folder of this tick: the rest of theirs wait too.
        let mut silent: Vec<String> = Vec::new();
        let mut alone: Vec<PathBuf> = Vec::new();
        let mut seen = HashMap::new();
        for p in due {
            let Some(root) = self.w.root_of(&p).map(Path::to_path_buf) else {
                // No longer indexed.
                self.w.rules.learnt.failures.listed(&p);
                continue;
            };
            // One in a long walk is being tried now.
            let aside = self.walked_aside(&p) || self.w.checks.waits(&p);
            if self.rewatch.contains_key(&root) || aside {
                continue;
            }
            let server = self.w.rules.net.server_of(&p);
            if silent.contains(&server) {
                continue;
            }
            let there = match crate::net::root_metadata(&p) {
                Ok(m) => m.is_dir(),
                Err(e) if crate::net::not_found(&e) => false,
                // Not known now: it stays in the log, with its next try set already.
                Err(e) => {
                    if !server.is_empty() && crate::failed::transient(&e) {
                        silent.push(server);
                    }
                    continue;
                }
            };
            if self.w.left_out(&p, &mut seen) {
                self.w.rules.learnt.failures.listed(&p);
                continue;
            }
            self.w.stats.retries.fetch_add(1, Relaxed);
            if there && PER_FOLDER && self.w.rules.learnt.failures.is_alone(&p) {
                // Its new folders are walked, as a polled folder's are.
                alone.push(p);
            } else if there && self.w.rules.learnt.failures.is_alone(&p) {
                self.lists.insert(p);
            } else if there || p == root {
                self.trees.insert(p);
            } else if let Some(parent) = p.parent() {
                // Gone or no longer a folder: its parent's listing says which.
                self.w.rules.learnt.failures.listed(&p);
                self.lists.insert(parent.to_path_buf());
            }
        }
        self.relist_polled_many(alone)?;
        if !self.trees.is_empty() || !self.lists.is_empty() {
            self.flush()?;
        }
        Ok(())
    }

    /// Watch a root again later, after twice the wait before.
    fn retry_later(&mut self, p: &Path, now: Instant) {
        if let Some((at, wait)) = self.rewatch.get_mut(p) {
            *wait = (*wait * 2).min(REWATCH_MAX);
            *at = now + *wait;
        }
    }
}

/// The first wait before watching a lost share root again, and the longest.
pub(super) const REWATCH_FIRST: Duration = Duration::from_secs(2);

const REWATCH_MAX: Duration = Duration::from_secs(60);

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::failed::FailureKind;
    use crate::watch::run::Run;
    use crate::watch::testing::*;
    use crate::watch::watches::modified;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Change as Item, Snapshot, Writer, WriterOptions};
    use notify::event::Flag;
    use notify::{Event, EventKind};
    use std::io;
    use std::sync::Mutex;

    /// A root out of reach from the start leaves the other roots indexed and followed, and is
    /// walked once it can be reached. This one is reached through a link, as a share mounted
    /// elsewhere may be: the link itself can be read, but not what it leads to (here a link
    /// that leads to itself, which fails as an offline share does, with an error other than
    /// "not found"). It is kept under the link's name while out of reach, then under its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_root_out_of_reach_at_the_start_is_walked_once_reachable() {
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let (here, nas) = (base.join("here"), base.join("nas"));
        for r in [&here, &nas] {
            std::fs::create_dir_all(r).unwrap();
            std::fs::write(r.join("x"), b"1").unwrap();
        }
        let (via, hop) = (base.join("via"), base.join("hop"));
        std::os::unix::fs::symlink(&hop, &hop).unwrap();
        std::os::unix::fs::symlink(&hop, &via).unwrap();
        assert!(std::fs::symlink_metadata(&via).is_ok());
        let e = std::fs::metadata(&via).unwrap_err();
        assert_ne!(e.kind(), io::ErrorKind::NotFound);

        let watcher = Watcher::new(&[here.clone(), via.clone()], &WatchOptions::default())
            .expect("a root out of reach does not fail the others");
        let walked = watcher.walk();
        assert_eq!(walked.unreachable_roots, vec![via.clone()]);
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        assert!(find(&w, &here.join("x")).is_some());
        assert!(find(&w, &nas.join("x")).is_none());

        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        for r in std::mem::take(&mut run.w.rewatch) {
            run.rewatch.insert(r, (Instant::now(), REWATCH_FIRST));
        }
        assert_eq!(run.rewatch.keys().collect::<Vec<_>>(), vec![&via]);
        // Still out of reach: tried again later.
        run.rewatch_tick().unwrap();
        run.settle().unwrap();
        assert!(run.rewatch.contains_key(&via));
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 0);

        std::fs::remove_file(&hop).unwrap();
        std::os::unix::fs::symlink(&nas, &hop).unwrap();
        run.rewatch
            .insert(via.clone(), (Instant::now(), REWATCH_FIRST));
        run.rewatch_tick().unwrap();
        run.settle().unwrap();
        apply(&items, &mut w);
        assert!(run.rewatch.is_empty());
        assert_eq!(run.w.roots, vec![here.clone(), nas.clone()]);
        assert!(find(&w, &via).is_none());
        assert!(find(&w, &nas.join("x")).is_some());
        assert!(find(&w, &here.join("x")).is_some());
    }

    /// A root that resolves to a folder that holds another root takes that root's place, and
    /// one that resolves inside another root is dropped, unwalked: either way no folder is
    /// walked and followed twice, nor taken for a root when it is not one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_root_that_resolves_over_or_inside_another_is_merged() {
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let (nas, sub) = (base.join("nas"), base.join("nas/sub"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("x"), b"1").unwrap();
        let (hop, via) = (base.join("hop"), base.join("via"));
        std::os::unix::fs::symlink(&hop, &via).unwrap();
        let lead = |to: &Path| {
            let _ = std::fs::remove_file(&hop);
            std::os::unix::fs::symlink(to, &hop).unwrap();
        };
        let started = |roots: &[PathBuf], items: &Arc<Mutex<Vec<Item>>>| {
            let mut run = run_for(
                Watcher::new(roots, &WatchOptions::default()).unwrap(),
                items,
            );
            for r in std::mem::take(&mut run.w.rewatch) {
                run.rewatch.insert(r, (Instant::now(), REWATCH_FIRST));
            }
            run
        };
        let items = Arc::new(Mutex::new(Vec::new()));

        // Out of reach (a link that leads to itself), then a link to the folder above a root.
        lead(&hop);
        let mut run = started(&[sub.clone(), via.clone()], &items);
        assert_eq!(run.w.roots, vec![sub.clone(), via.clone()]);
        lead(&nas);
        run.rewatch_tick().unwrap();
        run.settle().unwrap();
        assert!(run.rewatch.is_empty());
        assert_eq!(run.w.roots, vec![nas.clone()]);
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 1);

        // Then a link to a folder inside a root.
        lead(&hop);
        let mut run = started(&[nas.clone(), via.clone()], &items);
        assert_eq!(run.w.roots, vec![nas.clone(), via.clone()]);
        lead(&sub);
        run.rewatch_tick().unwrap();
        run.settle().unwrap();
        assert!(run.rewatch.is_empty());
        assert_eq!(run.w.roots, vec![nas.clone()]);
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 0);
    }

    /// A root that cannot be reached (a share gone offline) keeps its entries when a loss
    /// re-walks it, and is walked in full once it can be reached again.
    #[test]
    fn an_unreachable_root_keeps_its_entries() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap().join("share");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/f"), b"1").unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((root.clone(), io::ErrorKind::NotConnected));
        run.note(Err(notify::Error::generic("gone").add_path(root.clone())));
        run.note(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        run.flush().unwrap();
        run.settle().unwrap();
        for item in items.lock().unwrap().drain(..) {
            item(&mut w);
        }
        assert_eq!(find(&w, &root.join("a/f")).map(|f| f.size), Some(1));
        assert!(find(&w, &root).is_some());

        crate::net::FAULTS
            .lock()
            .unwrap()
            .retain(|(p, _)| p != &root);
        std::fs::write(root.join("a/g"), b"22").unwrap();
        run.note(Err(notify::Error::generic("back").add_path(root.clone())));
        run.flush().unwrap();
        run.settle().unwrap();
        for item in items.lock().unwrap().drain(..) {
            item(&mut w);
        }
        assert_eq!(find(&w, &root.join("a/g")).map(|f| f.size), Some(2));

        // A root that is really gone, under a folder that can be read, is removed.
        std::fs::remove_dir_all(&root).unwrap();
        run.note(Err(notify::Error::generic("gone").add_path(root.clone())));
        run.flush().unwrap();
        run.settle().unwrap();
        for item in items.lock().unwrap().drain(..) {
            item(&mut w);
        }
        assert!(find(&w, &root).is_none());
    }

    /// A folder on a share whose listing failed is in the log with a time to try again; once
    /// that time comes the watcher walks it, what is inside it lands, and it leaves the log.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_folder_that_failed_is_walked_again_later() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        let a = nas.join("a");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(nas.join("b")).unwrap();
        for n in ["f", "g"] {
            std::fs::write(a.join(n), b"1").unwrap();
        }
        std::fs::write(nas.join("b/h"), b"1").unwrap();
        let failures = Arc::new(crate::failed::Failures::new());
        let mut opt = WatchOptions::default();
        opt.walk.failures = Some(failures.clone());
        opt.walk.list_retries = Vec::new();
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        let g = a.join("g");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((g.clone(), io::ErrorKind::NotConnected));
        let walked = watcher.walk();
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &g);
        assert_eq!(walked.cut_short(), 1);
        let failed = failures.snapshot();
        assert_eq!(failed.total(), 1);
        let f = &failed.folders[0];
        assert_eq!(
            (f.path.as_path(), f.kind),
            (a.as_path(), FailureKind::ReadError)
        );
        assert!(f.next_try.is_some(), "on a share it is tried again");
        // The rest of the walk is there; the failed folder's entry is, without its contents.
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        assert!(find(&w, &nas.join("b/h")).is_some());
        assert!(find(&w, &a).is_some());
        assert!(find(&w, &a.join("f")).is_none());

        std::fs::write(a.join("new"), b"1").unwrap();
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        // Not due yet.
        run.retry_tick(Instant::now()).unwrap();
        assert_eq!(run.w.stats.retries.load(Relaxed), 0);
        run.retry_tick(Instant::now() + Duration::from_secs(31))
            .unwrap();
        assert_eq!(run.w.stats.retries.load(Relaxed), 1);
        apply(&items, &mut w);
        for n in ["f", "g", "new"] {
            assert!(find(&w, &a.join(n)).is_some(), "{n} landed");
        }
        assert!(failures.snapshot().is_empty());
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// A folder that changed while its share did not answer is listed again later: a try that
    /// finds the share still away keeps it in the log, and once it is back, what changed lands.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_change_while_the_share_is_away_lands_later() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        let a = nas.join("a");
        std::fs::create_dir_all(a.join("sub")).unwrap();
        let failures = Arc::new(crate::failed::Failures::new());
        let mut opt = WatchOptions::default();
        opt.walk.failures = Some(failures.clone());
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);

        std::fs::write(a.join("new"), b"1").unwrap();
        crate::net::DOWN.lock().unwrap().push(nas.clone());
        std::fs::create_dir(a.join("added")).unwrap();
        std::fs::write(a.join("added/x"), b"1").unwrap();
        let polled = [(a.clone(), modified(&a)), (nas.join("other"), None)];
        assert_eq!(run.w.times_of(&polled), vec![None, None], "not known");
        run.lists.insert(a.clone());
        run.flush().unwrap();
        assert_eq!(failures.snapshot().total(), 1);
        let later = |s| Instant::now() + Duration::from_secs(s);
        run.retry_tick(later(31)).unwrap();
        assert_eq!(
            failures.snapshot().total(),
            1,
            "still away, still in the log"
        );
        apply(&items, &mut w);
        assert!(find(&w, &a.join("new")).is_none());
        assert!(find(&w, &a.join("sub")).is_some());

        crate::net::DOWN.lock().unwrap().retain(|p| p != &nas);
        run.retry_tick(later(10_000)).unwrap();
        apply(&items, &mut w);
        assert!(find(&w, &a.join("new")).is_some());
        assert!(find(&w, &a.join("added/x")).is_some(), "a new folder too");
        assert!(failures.snapshot().is_empty());
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// A folder cut short on a local disk is walked again later too. Listed again alone (an
    /// event in it), it stays in the log, due at once, since that listing does not go into its
    /// folders, which were never walked: the next retry tick walks it, and what is inside them
    /// lands.
    #[test]
    fn a_failed_folder_listed_alone_is_walked_whole_soon() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let a = root.join("a");
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::write(a.join("f"), b"1").unwrap();
        std::fs::write(a.join("sub/x"), b"1").unwrap();
        let failures = Arc::new(crate::failed::Failures::new());
        let mut opt = WatchOptions::default();
        opt.walk.failures = Some(failures.clone());
        let watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        let f = a.join("f");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((f.clone(), io::ErrorKind::InvalidData));
        let walked = watcher.walk();
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &f);
        assert_eq!(walked.cut_short(), 1);
        let failed = failures.snapshot();
        assert_eq!(failed.total(), 1);
        assert_eq!(failed.folders[0].kind, FailureKind::ReadError);
        assert!(failed.folders[0].next_try.is_some(), "a local disk too");
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        assert!(find(&w, &a).is_some());
        assert!(find(&w, &a.join("sub")).is_none());

        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        run.relist(&a).unwrap();
        apply(&items, &mut w);
        // The listing alone puts the folder in it, not what that folder holds.
        assert!(find(&w, &a.join("sub")).is_some());
        assert!(find(&w, &a.join("sub/x")).is_none());
        let failed = failures.snapshot();
        assert_eq!(failed.total(), 1, "still missing what is inside");
        assert!(failed.folders[0].next_try.unwrap() <= Instant::now());

        run.retry_tick(Instant::now()).unwrap();
        assert_eq!(run.w.stats.retries.load(Relaxed), 1);
        apply(&items, &mut w);
        assert!(find(&w, &a.join("sub/x")).is_some());
        assert!(failures.snapshot().is_empty());
    }

    /// A retry tick walks at most `RETRIES_PER_TICK` folders, so the watcher thread gets back
    /// to its events; the others stay due and the next ticks take them.
    #[test]
    fn a_retry_tick_walks_a_few_folders_at_a_time() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let n = RETRIES_PER_TICK + 8;
        for i in 0..n {
            std::fs::create_dir_all(root.join(format!("d{i}"))).unwrap();
        }
        let failures = Arc::new(crate::failed::Failures::new());
        let mut opt = WatchOptions::default();
        opt.walk.failures = Some(failures.clone());
        let watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        watcher.walk();
        for i in 0..n {
            let e = io::Error::from(io::ErrorKind::TimedOut);
            failures.record(
                &root.join(format!("d{i}")),
                FailureKind::ReadError,
                &e,
                true,
            );
        }
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        let later = Instant::now() + Duration::from_secs(31);
        run.retry_tick(later).unwrap();
        assert_eq!(run.w.stats.retries.load(Relaxed), RETRIES_PER_TICK as u64);
        assert_eq!(failures.snapshot().total(), 8);
        run.retry_tick(later).unwrap();
        assert_eq!(run.w.stats.retries.load(Relaxed), n as u64);
        assert!(failures.snapshot().is_empty());
    }

    /// A share unmounted on Linux leaves the folder it was mounted on, empty. Polling that
    /// folder or walking it keeps the share's entries; once mounted again, it is read again.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unmounted_share_keeps_its_entries() {
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let root = base.join("root");
        let nas = root.join("nas");
        let away = base.join("away");
        std::fs::create_dir_all(nas.join("a")).unwrap();
        std::fs::write(nas.join("a/f"), b"1").unwrap();
        // All the time to polling: ticks come back to back here, and a share's chunk that
        // runs past a tick's share is paid for by the next ticks.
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
        assert!(find(&w, &nas.join("a/f")).is_some());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        let round = |run: &mut Run<Collect>| {
            let n = run.w.stats.rounds.load(Relaxed);
            for _ in 0..1000 {
                run.poll_tick().unwrap();
                if run.w.stats.rounds.load(Relaxed) > n {
                    return;
                }
            }
            panic!("no polling round ended");
        };

        // Unmounted: the folder it was mounted on shows what is beneath, nothing.
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        std::fs::rename(&nas, &away).unwrap();
        std::fs::create_dir(&nas).unwrap();
        round(&mut run);
        assert!(run.w.stats.poll_changes.load(Relaxed) >= 1);
        run.note(Err(notify::Error::generic("lost").add_path(nas.clone())));
        run.flush().unwrap();
        apply(&items, &mut w);
        assert_eq!(find(&w, &nas.join("a/f")).map(|f| f.size), Some(1));

        // Mounted again, with a file added meanwhile.
        std::fs::remove_dir(&nas).unwrap();
        std::fs::rename(&away, &nas).unwrap();
        std::fs::write(nas.join("a/g"), b"22").unwrap();
        crate::net::MOUNTED.lock().unwrap().push(nas.clone());
        round(&mut run);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        apply(&items, &mut w);
        assert_eq!(find(&w, &nas.join("a/g")).map(|f| f.size), Some(2));
    }

    /// On Windows notify reports a watched share root that went offline as removed, with no
    /// error, and drops its watch. The root is walked, which keeps its entries while it
    /// cannot be reached, and watched again.
    #[cfg(windows)]
    #[test]
    fn a_share_root_reported_removed_is_watched_again() {
        let d = testkit::TempDir::new();
        let mut watcher =
            Watcher::new(&[d.path().to_path_buf()], &WatchOptions::default()).unwrap();
        let share = PathBuf::from(r"\\nas\share\photos");
        watcher.roots = vec![share.clone()];
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        run.note(Ok(Event::new(EventKind::Remove(
            notify::event::RemoveKind::Folder,
        ))
        .add_path(share.clone())));
        assert!(run.trees.contains(&share));
        assert!(run.rewatch.contains_key(&share));
    }
}
