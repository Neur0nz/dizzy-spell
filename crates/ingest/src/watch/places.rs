//! Changes of the places that are indexed, while the watcher runs.

use super::aside::Why;
use super::catch_up::remove_entries;
use super::handle::{PlacesChanged, PlacesRequest};
use super::lost::REWATCH_FIRST;
use super::marks::Marks;
use super::run::Run;
use super::settings_key::settings_key;
use super::watches::{unwatch_root, watch_root, PER_FOLDER};
use crate::apply::{send_retry, Closed, Sink};
use crate::list::Rules;
use crate::path::{roots as normalise_roots, Roots};
use crate::settings::IndexSettings;
use crate::table::Tables;
use index_core::{FullListing, Target};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Instant;

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// Make the change of places asked for, if any (`WatchHandle::change_places`), and answer
    /// once the writer has applied it. A long walk under way ends first: it follows the places
    /// as they were.
    pub(super) fn places_tick(&mut self) -> Result<(), Closed> {
        if let Some(a) = &mut self.aside {
            // The check of a share goes on after it, from where it is.
            if matches!(a.why, Why::Check { .. }) && self.w.places.lock().unwrap().is_some() {
                a.cancel.store(true, Relaxed);
                a.again = true;
            }
            return Ok(());
        }
        let Some(req) = self.w.places.lock().unwrap().take() else {
            return Ok(());
        };
        let PlacesRequest {
            roots,
            settings,
            admin,
            listed,
            done,
        } = req;
        let roots = match normalise_roots(&roots, self.w.opt.walk.roots_are_places) {
            Ok(r) => r,
            // The roots could not be read: nothing changes.
            Err(e) => {
                let _ = done.send(Err(e.to_string()));
                return Ok(());
            }
        };
        self.w.opt.admin = admin;
        self.w.opt.walk.progress = Some(listed);
        let changed = self.change_places(roots, settings);
        self.w.opt.walk.progress = None;
        self.w.opt.admin = None;
        let changed = changed?;
        // Run by the writer after everything sent before it.
        send_retry(&self.sink, || {
            let (done, changed) = (done.clone(), changed.clone());
            Box::new(move |_: &mut dyn Target| {
                let _ = done.send(Ok(changed));
            })
        })
    }

    /// Follow `roots` with `settings`, which differ from the ones in use only in their places,
    /// and bring the index in line: remove what the old roots held that the new ones do not,
    /// walk each root added, and walk again each place inside a kept root whose mark changed,
    /// or remove it when it is now left out (`places::diff`). Nothing else is read.
    fn change_places(
        &mut self,
        roots: Roots,
        settings: IndexSettings,
    ) -> Result<PlacesChanged, Closed> {
        let diff = self.swap_places(roots, settings);
        let mut walk = self.follow(&diff);
        self.renew_journal();

        // The index: what is left behind goes, then what is new is walked.
        let mut removed = diff.left_behind;
        for p in &removed {
            remove_entries(&self.sink, p)?;
        }
        let mut seen = HashMap::new();
        let mut lists = Vec::new();
        for p in diff.changed {
            let file = std::fs::symlink_metadata(&p).is_ok_and(|m| !m.is_dir());
            if self.w.left_out(&p, &mut seen) {
                remove_entries(&self.sink, &p)?;
                removed.push(p);
            } else if let Some(d) = p.parent().filter(|_| file) {
                // A file's entry is put by its folder's listing.
                lists.push(d.to_path_buf());
            } else {
                walk.push(p);
            }
        }
        // Shares added count as rescanned once walked (`walked_whole`), not at the start.
        self.refresh_shares();
        let mut checks = std::mem::take(&mut self.w.checks);
        checks.keep(|t| self.w.under_roots(t) && !self.w.left_out(t, &mut seen));
        self.w.checks = checks;
        for d in &lists {
            self.relist_found(d)?;
        }
        // A root added that is gone may lie in a place taken back.
        let walk = crate::path::outermost_only(walk);
        self.w.opt.walk.tables = self.w.drives_tables(&crate::admin::whole_drives(&walk));
        let copies = self.w.copies(&walk);
        self.w.opt.walk.tables = std::mem::take(&mut self.w.opt.walk.tables).with(copies);
        let began = oskit::now();
        let sent = self.walk_trees(&walk);
        self.w.opt.walk.tables = Tables::default();
        sent?;
        // Every share folder still in the index was listed since the last full listing, or
        // just now: it stands, under the new settings' key.
        // What another computer listed may be from before that.
        let settings = self.w.settings_key;
        let of_others = self.w.copied.lock().unwrap().clone();
        let own =
            |t: &&PathBuf| !of_others.contains_key(*t) && walk.iter().any(|w| t.starts_with(w));
        let read: Vec<PathBuf> = self.shares.keys().filter(own).cloned().collect();
        for t in &read {
            self.owe_listing(t, Some(began));
        }
        let copied = self.check_copied().unwrap_or(i64::MAX);
        let stands = |f: &FullListing| f.settings == settings && f.began <= copied;
        if let Some(f) = self.w.full_listing.filter(|f| !stands(f)) {
            let began = f.began.min(copied);
            let full = FullListing { settings, began };
            self.w.send_full_listing(&self.sink, full)?;
        }
        removed.sort();
        Ok(PlacesChanged {
            removed,
            walked: walk,
            listed: lists,
        })
    }

    /// Take over `roots` and `settings`, with their rules. Returns what is different.
    fn swap_places(&mut self, roots: Roots, settings: IndexSettings) -> crate::places::Diff {
        let w = &mut self.w;
        let old_places = std::mem::replace(&mut w.opt.walk.settings, settings).places;
        let (mut rules, roots) = Rules::for_roots(&w.opt.walk, roots);
        // What the watcher learnt of folders stays true: the same names are left out.
        rules.learnt = w.rules.learnt.clone();
        let old_rules = std::mem::replace(&mut w.rules, rules);
        let old_roots = std::mem::replace(&mut w.roots, roots);
        w.rx.set_roots(&w.roots);
        w.watches.lock().unwrap().net = w.rules.net.clone();
        w.settings_key = settings_key(&w.opt.walk.settings, &w.opt.walk.skip, &w.rules);
        crate::places::diff(
            (&old_roots, &old_places),
            (&w.roots, &w.opt.walk.settings.places),
            &|q| old_rules.way.contains(q) || w.rules.way.contains(q),
        )
    }

    /// Watch, wait for and remember what the new places hold, and nothing they do not.
    /// Returns the roots added that can be walked now.
    fn follow(&mut self, diff: &crate::places::Diff) -> Vec<PathBuf> {
        for r in &diff.left_behind {
            self.w.rules.learnt.failures.forget_under(r);
        }
        let backend = Arc::clone(&self.w.watches.lock().unwrap().backend);
        for r in &diff.dropped {
            self.rewatch.remove(r);
            if !PER_FOLDER {
                unwatch_root(&backend, r);
            }
        }
        for p in diff.left_behind.iter().chain(&diff.changed) {
            self.w.watches.lock().unwrap().forget(p, &self.w.stats);
        }
        self.w.keep_deferred(|r| !diff.dropped.contains(r));
        let roots = &self.w.roots;
        let under = |p: &Path| roots.iter().any(|r| p.starts_with(r));
        self.lists.retain(|p| under(p));
        self.trees.retain(|p| under(p));
        self.w.paces.lock().unwrap().keep(under);
        let mut walk = Vec::new();
        for r in &diff.added {
            // One out of reach is walked once it is there (`rewatch_tick`).
            let waits = self.w.rules.unresolved.contains(r) && !self.w.rules.gone.contains(r);
            let watched = waits || PER_FOLDER || watch_root(&backend, r);
            if waits || !watched {
                let since = Instant::now();
                self.rewatch.insert(r.clone(), (since, REWATCH_FIRST));
            } else {
                walk.push(r.clone());
            }
        }
        walk
    }

    /// Follow the journals of the roots as they are now. Marks of other roots and settings
    /// would not answer for these: the next mark is taken once what follows is sent
    /// (`mark_tick`).
    fn renew_journal(&mut self) {
        let Some(j) = &self.w.journal else {
            return;
        };
        let j = j.renew(self.w.settings_key, &self.w.roots);
        // The roots may not all be MediaStore's: ask again, which also starts the new
        // source's count of live changes.
        if let Some((flag, wake)) = self.woke.take() {
            if j.observe(wake.clone()) {
                self.woke = Some((flag, wake));
            }
        }
        self.w.journal = Some(j);
        // Shown again from these roots at the next sample.
        self.journals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.marks = Marks::default();
        self.marks.dirty = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::run::Run;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Snapshot, Writer, WriterOptions};
    use std::sync::Mutex;

    /// Changing places while the watcher runs removes what is no longer indexed and walks
    /// only what is new, and the index then holds what a fresh walk of the new places finds:
    /// a root added, a folder left out with one inside it re-included, the re-include taken
    /// back, a root swapped for a folder inside it, and roots swapped for one elsewhere (the
    /// folders that only led to the old ones go too).
    #[test]
    fn changing_places_keeps_the_index_equal_to_a_fresh_walk() {
        use crate::settings::Place;
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let (a, b) = (base.join("a"), base.join("b"));
        for f in [
            "a/docs/in-a.txt",
            "a/tmp/scratch.txt",
            "a/tmp/keep/kept.txt",
            "a/big/x/y.txt",
            "b/in-b.txt",
            "c/sub/in-c.txt",
        ] {
            std::fs::create_dir_all(base.join(f).parent().unwrap()).unwrap();
            std::fs::write(base.join(f), f.as_bytes()).unwrap();
        }
        let opt_of = |places: &[Place]| {
            let mut o = WatchOptions::default();
            o.walk.settings.places = places.to_vec();
            o
        };
        let roots_of = |places: &[Place]| crate::places::walk_roots(places, &[], None);
        let fresh = |places: &[Place]| {
            let w = Watcher::new(&roots_of(places), &opt_of(places)).unwrap();
            let snap = Snapshot::new(Arc::new(w.walk().build(&BuildOptions::default()).unwrap()));
            dump_under(&Writer::new(&snap, WriterOptions::default()), &base)
        };

        let mut places = vec![Place::index(&a)];
        let watcher = Watcher::new(&roots_of(&places), &opt_of(&places)).unwrap();
        let first = Snapshot::new(Arc::new(
            watcher.walk().build(&BuildOptions::default()).unwrap(),
        ));
        let mut w = Writer::new(&first, WriterOptions::default());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        let mut change = |places: &[Place], w: &mut Writer| {
            let mut s = run.w.opt.walk.settings.clone();
            s.places = places.to_vec();
            let got = {
                let roots = normalise_roots(&roots_of(places), false).unwrap();
                run.change_places(roots, s).unwrap()
            };
            apply(&items, w);
            assert_eq!(dump_under(w, &base), fresh(places), "{places:?}");
            got
        };

        places.push(Place::index(&b));
        let got = change(&places, &mut w);
        assert_eq!(got.walked, vec![b.clone()]);
        assert!(got.removed.is_empty());

        places.push(Place::leave_out(a.join("tmp")));
        places.push(Place::index(a.join("tmp/keep")));
        let got = change(&places, &mut w);
        assert_eq!(
            got.walked,
            vec![a.join("tmp")],
            "the way to what it re-includes"
        );

        places.pop();
        let got = change(&places, &mut w);
        assert_eq!(got.removed, vec![a.join("tmp")]);
        assert!(got.walked.is_empty(), "nothing read");

        places.retain(|p| p.path != a);
        places.push(Place::index(a.join("big")));
        let got = change(&places, &mut w);
        assert_eq!(got.removed, vec![a.clone()]);
        assert_eq!(got.walked, vec![a.join("big")]);

        let places = vec![Place::index(base.join("c/sub"))];
        let got = change(&places, &mut w);
        assert_eq!(got.removed, vec![a.clone(), b.clone()]);
        assert_eq!(got.walked, vec![base.join("c/sub")]);

        // A file left out, and taken back: its folder is listed again, nothing walked.
        let file = base.join("c/sub/in-c.txt");
        let mut places = places;
        places.push(Place::leave_out(&file));
        let got = change(&places, &mut w);
        assert_eq!(got.removed, vec![file.clone()]);
        places.pop();
        let got = change(&places, &mut w);
        assert_eq!(got.listed, vec![base.join("c/sub")]);
        assert!(got.walked.is_empty() && got.removed.is_empty());
    }

    /// A change that waits for its folder's next listing goes with its place: listed after it, it
    /// would put the folder and those above it back in the index.
    #[test]
    fn a_change_that_waits_goes_with_its_place() {
        use crate::Place;
        use std::time::Duration;
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let (a, b) = (base.join("a"), base.join("b"));
        for r in [&a, &b] {
            std::fs::create_dir_all(r.join("sub")).unwrap();
        }
        let watcher = Watcher::new(&[a.clone(), b.clone()], &WatchOptions::default()).unwrap();
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let now = Instant::now();
        for r in [&a, &b] {
            let mut paces = run.w.paces.lock().unwrap();
            paces.listed(&r.join("sub"), Duration::from_secs(60), now);
            drop(paces);
            std::fs::write(r.join("sub/new"), b"1").unwrap();
            run.touched(&r.join("sub/new"), false, true);
        }
        assert!(run.lists.is_empty(), "both wait");
        let mut settings = run.w.opt.walk.settings.clone();
        settings.places = vec![Place::index(&b)];
        let roots = normalise_roots(std::slice::from_ref(&b), false).unwrap();
        run.change_places(roots, settings).unwrap();
        assert!(ix.find(&a).is_none());
        let due = run
            .w
            .paces
            .lock()
            .unwrap()
            .due(now + Duration::from_secs(60));
        assert_eq!(due, [b.join("sub")]);
        run.lists.extend(due);
        run.flush().unwrap();
        assert!(ix.find(&a).is_none(), "it came back");
        assert!(ix.find(&b.join("sub/new")).is_some());
    }

    /// A change of places counts what it lists, for whoever waits for it, and only until it is
    /// done: what is listed after it is no part of it.
    #[test]
    fn a_change_of_places_says_how_far_it_is() {
        use crate::Place;
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let (a, b) = (base.join("a"), base.join("b"));
        for r in [&a, &b] {
            std::fs::create_dir_all(r.join("sub")).unwrap();
            std::fs::write(r.join("sub/x"), b"1").unwrap();
        }
        let watcher = Watcher::new(std::slice::from_ref(&a), &WatchOptions::default()).unwrap();
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let mut settings = run.w.opt.walk.settings.clone();
        settings.places = vec![Place::index(&a), Place::index(&b)];
        let listed = Arc::new(AtomicU64::new(0));
        *run.w.places.lock().unwrap() = Some(PlacesRequest {
            roots: vec![a.clone(), b.clone()],
            settings,
            admin: None,
            listed: listed.clone(),
            done: std::sync::mpsc::channel().0,
        });
        run.places_tick().unwrap();
        assert!(ix.find(&b.join("sub/x")).is_some());
        assert_eq!(listed.load(Relaxed), 2, "b's sub and x, and nothing of a");
        std::fs::write(b.join("sub/y"), b"1").unwrap();
        run.relist(&b.join("sub")).unwrap();
        assert_eq!(listed.load(Relaxed), 2);
    }

    /// A folder taken back together with a place in it that is not there: one walk finds what
    /// the folder holds. (Only a root given through a link leaves both to be walked:
    /// `walk_roots` drops a place inside another by its name.)
    #[cfg(unix)]
    #[test]
    fn a_folder_taken_back_with_a_missing_place_in_it_is_walked() {
        use crate::Place;
        let d = testkit::TempDir::new();
        let top = crate::path::normalise(d.path()).unwrap();
        let root = top.join("real");
        std::fs::create_dir_all(root.join("x")).unwrap();
        std::fs::write(root.join("x/f"), b"1").unwrap();
        std::os::unix::fs::symlink(&root, top.join("link")).unwrap();
        let link = top.join("link");

        let mut opt = WatchOptions::default();
        opt.walk.roots_are_places = true;
        opt.walk.settings.places = vec![Place::index(&link), Place::leave_out(root.join("x"))];
        let watcher = Watcher::new(std::slice::from_ref(&link), &opt).unwrap();
        let first = watcher.walk().build(&BuildOptions::default()).unwrap();
        let mut w = Writer::new(&Snapshot::new(Arc::new(first)), WriterOptions::default());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        let file = |w: &Writer| dump_under(w, &root).iter().any(|e| e.0 == root.join("x/f"));
        assert!(!file(&w), "left out");

        let gone = root.join("x/gone");
        let mut s = opt.walk.settings.clone();
        s.places = vec![
            Place::index(&link),
            Place::index(root.join("x")),
            Place::index(&gone),
        ];
        let roots = normalise_roots(&[link, gone.clone()], true).unwrap();
        assert!(roots.gone.contains(&gone));
        let got = run.change_places(roots, s).unwrap();
        apply(&items, &mut w);
        assert!(file(&w), "{got:?}");
    }
}
