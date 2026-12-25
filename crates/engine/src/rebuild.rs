//! Settings that change the index, and building it again: for them, or for damage.

use crate::catch_up::Guarded;
use crate::identity::whole;
use crate::settings_files::SettingsFile;
use crate::start::{build_options, use_own_smb_client, walk_roots, Cause, Walking, Watch, NO_WALK};
use crate::{AttrSet, Engine, IndexSettings, Progress, Status};
use index_core::Snapshot;
use oskit::lock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::Duration;

/// How long searches must have been quiet before the audit takes its next step. Typing pauses
/// it; a step is about a tenth of a second at 20M entries on one core.
const AUDIT_AFTER_QUIET: Duration = Duration::from_millis(250);

impl Engine {
    /// The set an index may lack without being wrong to use (`lags`).
    pub(crate) fn lag(&self) -> AttrSet {
        #[cfg(test)]
        return *lock(&self.shared.lag);
        #[cfg(not(test))]
        AttrSet::ONLINE
    }

    /// Whether an index that keeps `kept` only lacks what is online only of the `wanted` set:
    /// one from before the index knew. Nobody asked for the difference in the settings, so
    /// while a root is out of reach such an index goes on as it is, following every other
    /// setting, rather than losing what it holds there or waiting. The next start with every
    /// root in reach builds it again.
    pub(crate) fn lags(&self, kept: AttrSet, wanted: AttrSet) -> bool {
        kept != wanted && kept.union(self.lag()) == wanted
    }

    /// Whether the index follows changes with the settings in use: it was walked with them,
    /// and is watched with them. False from a `set_settings` that changes them until the walk
    /// again for them has been applied (the status is `Ready` again once it has), and false
    /// for an engine that does not follow changes, such as a read-only one: settings set
    /// there take effect when it next indexes. It turns true only with a change of
    /// `generation()`, so a client that re-reads it on each change never misses that.
    pub fn follows_settings(&self) -> bool {
        let (latest, attrs, roots) = {
            let s = lock(&self.shared.settings);
            (
                s.gen,
                s.now.attributes.set(),
                walk_roots(&s.now, &self.shared.given),
            )
        };
        let r = lock(&self.shared.run);
        r.watch.is_some()
            && r.watch_gen == latest
            && (r.attrs == attrs || self.lags(r.attrs, attrs))
            && roots == self.shared.roots()
    }

    /// Use new indexing settings: save them (when the engine has a save folder), then, if the
    /// engine follows changes, walk again in the background with `Status::CatchingUp` and bring
    /// the index in line: entries now skipped go, entries no longer skipped come in. New
    /// attributes build the index again from that walk, and replace the save with one named by
    /// them. Searches keep answering meanwhile. An index still being built is walked again once it
    /// is done. Errs, changing nothing, when the settings cannot be saved. Settings equal to those
    /// in use are not saved again, unless the saved ones could not be read (`settings_problem`) or
    /// their attributes are not applied yet, which tries again. Settings that walk the same
    /// (`IndexSettings::same_walk`), such as a new share rescan interval or how background walks
    /// run, are saved and used at once, with no walk. An attribute this platform does not index
    /// (the owner on Windows) is kept in the settings and left out of the index; the rest is
    /// applied, and `settings_problem` says why. Waits for the disk; whoever reads the settings
    /// meanwhile does not.
    pub fn set_settings(&self, settings: IndexSettings) -> Result<(), String> {
        // Held until the settings are saved and in use, so that two calls at once cannot leave
        // the file holding one call's settings and the engine using the other's.
        let saving = lock(&self.shared.settings_saving);
        // `now` changes only below, under `saving`.
        let changed = {
            let s = lock(&self.shared.settings);
            let changed = s.now != settings;
            if !changed && s.error.is_none() && s.not_applied.is_none() {
                return Ok(());
            }
            changed
        };
        if let Some(SettingsFile { path: p, .. }) = &self.shared.settings_file {
            settings
                .save(p)
                .map_err(|e| format!("the settings cannot be saved to {}: {e}", p.display()))?;
        }
        let rewalk = {
            let mut s = lock(&self.shared.settings);
            s.error = None;
            // The same settings again, while the index could not be built for their
            // attributes: try again.
            let retry = !changed && s.not_applied.is_some();
            if !changed && !retry {
                return Ok(());
            }
            let b = settings.background;
            self.shared
                .low_priority
                .store(b.low_priority, Ordering::Relaxed);
            self.shared
                .wait_for_idle
                .store(b.wait_for_idle, Ordering::Relaxed);
            use_own_smb_client(&settings);
            let rewalk = retry || !s.now.same_walk(&settings);
            s.now = settings;
            if rewalk {
                s.gen += 1;
                s.not_applied = None;
            }
            rewalk
        };
        drop(saving);
        if !rewalk {
            // The interval as it is now, under the run lock and then the settings lock, the
            // order `attach` takes them in, so that a watcher attaching meanwhile, or another
            // call, cannot leave an older interval in place.
            let r = lock(&self.shared.run);
            if let Some(h) = &r.watch {
                h.set_share_rescan(lock(&self.shared.settings).now.share_rescan());
            }
            drop(r);
            // A client showing the settings is told.
            self.shared.bump();
            return Ok(());
        }
        let n = self.shared.installs.load(Ordering::SeqCst);
        // Only an index the engine follows is walked again now; one still being built sees
        // the new generation when it attaches.
        if lock(&self.shared.run).watch.is_some() {
            self.reindex_soon(n);
        }
        Ok(())
    }

    /// Build the index again from a walk of every folder, as the person asked, and save it
    /// anew. Blocks until the new one is installed; the one before answers searches, and
    /// follows changes, until then. If it cannot be built the one before stays as it was, and
    /// `Err` says why, as it does while the index is still being built or brought up to date,
    /// or is another process's.
    pub fn rebuild_index(&self) -> Result<(), String> {
        const BUSY: &str = "the index is still being brought up to date";
        let Ok(_one) = self.shared.reindexing.try_lock() else {
            return Err(BUSY.into());
        };
        let _job = self.job();
        let n = self.shared.installs.load(Ordering::SeqCst);
        let before = {
            let mut at = lock(&self.shared.status);
            match &*at {
                Status::Ready { .. } | Status::Failed(_) => {}
                Status::ReadOnly(why) => return Err(why.clone()),
                _ => return Err(BUSY.into()),
            }
            if self.shared.stopped(n) {
                return Err("Dizzy Spell is stopping".into());
            }
            let before = at.clone();
            self.shared
                .put_status(&mut at, Status::CatchingUp(Progress::Starting));
            before
        };
        // The person waits for it: no waiting for idle.
        self.rebuild(n, false, true).inspect_err(|_| {
            self.report(Some(n), before);
        })
    }

    /// A page of the saved index read from disk since it opened failed its checksum or its
    /// bounds (a disk going bad, a file changed under the index): the answers from it are
    /// clamped, not trusted. The index is then built again from a walk, as when it fails its
    /// audit; the damaged one answers searches until the new one is installed. Checked as
    /// each search starts, which costs a lock and a load.
    pub(crate) fn check_pages(&self) {
        {
            // Held until the damage is noted: a rebuild lets go of both together.
            let pager = lock(&self.shared.pager);
            if !pager.as_ref().is_some_and(|p| p.damaged()) {
                return;
            }
            let mut d = lock(&self.shared.damaged);
            if d.is_some() {
                return;
            }
            *d = Some("a page of the saved index failed its check while it was read".into());
        }
        let n = self.shared.installs.load(Ordering::SeqCst);
        // One not following yet is built again once its catch-up attaches the watcher.
        if lock(&self.shared.run).watch.is_some() {
            self.reindex_soon(n);
        }
    }

    /// Under `catch_up_without_walking`, say why index path `n` stops rather than walk, and
    /// true; false otherwise.
    pub(crate) fn refuse_walk(&self, n: u64, why: &str) -> bool {
        if !self.shared.catch_up_only.load(Ordering::SeqCst) {
            return false;
        }
        self.report(Some(n), Status::Failed(format!("{NO_WALK}: {why}")));
        true
    }

    /// Walk install `n` again with the current settings, on a thread of its own.
    pub(crate) fn reindex_soon(&self, n: u64) {
        let e = self.clone();
        let _ = std::thread::Builder::new()
            .name("dizzy-reindex".into())
            .spawn(move || e.reindex(n));
    }

    pub(crate) fn reindex(&self, n: u64) {
        // A rebuild or a change of places walks: the background job's catch-up leaves them,
        // and a damaged save, to the app's next start.
        if self.refuse_walk(n, "the index needs a rebuild") {
            return;
        }
        // One at a time. A request queued behind one whose walk already used the latest
        // settings finds them applied and does nothing.
        let _one = lock(&self.shared.reindexing);
        let _job = self.job();
        if self.change_places(n) {
            return;
        }
        let (latest, attrs, roots) = {
            let s = lock(&self.shared.settings);
            (
                s.gen,
                s.now.attributes.set(),
                walk_roots(&s.now, &self.shared.given),
            )
        };
        // Other folders to walk name another save: built again, as for other attributes.
        let moved = roots != self.shared.roots();
        let kept = lock(&self.shared.run).attrs;
        let late = self.lags(kept, attrs) && !self.roots_in_reach();
        let attrs = if late { kept } else { attrs };
        let (watch, rebuild) = {
            let mut r = lock(&self.shared.run);
            // Installs and `shutdown` change under this lock, so the watcher taken below is
            // install `n`'s, never a later install's.
            if self.shared.stopped(n) {
                return;
            }
            // Not following (yet): the path that attaches walks again if it must. Or following
            // with the latest settings already, attributes included: an index kept with its own
            // attributes after a rebuild for new ones failed is built again.
            let damaged = lock(&self.shared.damaged).is_some();
            if r.watch.is_none() || (r.watch_gen == latest && r.attrs == attrs && !damaged) {
                return;
            }
            let rebuild = r.attrs != attrs || damaged || moved;
            // A rebuild keeps the old watcher following changes into the old index until the
            // new one is ready, and for good if it cannot be built. Under the tiny profile the
            // route to the live layer stays: the walk's changes go there (`catch_up_with`).
            if !rebuild && r.feed.is_some() {
                if let Some(route) = r.route.take() {
                    route.close();
                }
            }
            (if rebuild { None } else { r.watch.take() }, rebuild)
        };
        // The old watcher's rules are stale; the new walk watches from before it lists.
        drop(watch);
        // Before a client hears of the walk and asks.
        *lock(&self.shared.walk_attrs) = rebuild.then_some(attrs);
        self.report(Some(n), Status::CatchingUp(Progress::Starting));
        // Asked for by the person: no waiting for idle.
        if rebuild {
            let _ = self.rebuild(n, false, false);
        } else {
            // Other settings: walk whole, never from the journal.
            self.catch_up_with(n, false, late, None, None);
        }
    }

    /// When the settings now differ from the ones install `n`'s watcher follows only in their
    /// places, have the watcher change them while it runs (`WatchHandle::change_places`): it
    /// removes what is no longer indexed and walks only what is new, rather than the index
    /// being built again (other roots) or every root walked again (places inside them). True
    /// when that is done, or nothing is left to do; false to walk as for other settings.
    fn change_places(&self, n: u64) -> bool {
        let (latest, settings) = {
            let s = lock(&self.shared.settings);
            (s.gen, s.now.clone())
        };
        let roots = walk_roots(&settings, &self.shared.given);
        let attrs = settings.attributes.set();
        let listed = Arc::new(AtomicU64::new(0));
        let asked = {
            let r = lock(&self.shared.run);
            if self.shared.stopped(n) {
                return true;
            }
            let damaged = lock(&self.shared.damaged).is_some();
            match &r.watch {
                Some(h)
                    if r.watch_gen != latest
                        && (r.attrs == attrs || self.lags(r.attrs, attrs))
                        && !damaged =>
                {
                    let admin = self.admin_reads(Cause::Settings);
                    h.change_places(&roots, &settings, admin, listed.clone())
                }
                _ => None,
            }
        };
        let Some(asked) = asked else {
            return false;
        };
        self.report(Some(n), Status::CatchingUp(Progress::Starting));
        // Answered once the writer (or the live layer) applied every change.
        let mut last = (Progress::Starting, None);
        let answer = loop {
            match asked.recv_timeout(Duration::from_millis(100)) {
                Ok(a) => break a,
                Err(RecvTimeoutError::Timeout) if !self.shared.stopped(n) => {
                    // Only what is new is listed: how much that is, nobody knows.
                    let entries = listed.load(Ordering::Relaxed);
                    let now = (Progress::listing(entries, None), ingest::admin::reading());
                    if now != last {
                        last = now;
                        self.report(Some(n), Status::CatchingUp(now.0));
                    }
                }
                // Shutting down, or replaced: nothing to do.
                Err(RecvTimeoutError::Timeout) => return true,
                // The watcher stopped without answering: as for other settings.
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        };
        if answer.is_err() {
            // The roots could not be read: as for other settings.
            return false;
        }
        if listed.load(Ordering::Relaxed) > 0 {
            self.report(Some(n), Status::CatchingUp(Progress::Finishing));
        }
        *lock(&self.shared.roots) = roots;
        {
            let mut r = lock(&self.shared.run);
            if self.shared.stopped(n) {
                return true;
            }
            r.watch_gen = latest;
            // Saved with the places, a new interval is the watcher's now too.
            if let Some(h) = &r.watch {
                h.set_share_rescan(settings.share_rescan());
            }
        }
        {
            let mut s = lock(&self.shared.settings);
            if s.gen == latest {
                s.not_applied = None;
            }
        }
        match self.feed_for(n) {
            Some(feed) => {
                let sink = Guarded {
                    feed,
                    shared: &self.shared,
                    id: n,
                };
                if !self.settle(sink) {
                    return true;
                }
            }
            // The tiny profile: the next file names the places the live layer holds now.
            None => {
                *lock(&self.shared.tiny_id) = Some(self.tiny_identity(attrs, latest));
            }
        }
        self.shared.bump();
        self.report(
            Some(n),
            Status::Ready {
                entries: 0,
                unsaved: None,
            },
        );
        self.tiny_soon(n);
        if lock(&self.shared.settings).gen != latest {
            self.reindex_soon(n);
        }
        true
    }

    /// Audit install `n`'s snapshot `s`, as opened from the save, on a thread of its own at low
    /// priority, making way while searches run: opening checks only that every read stays in
    /// bounds (format 2), the audit everything else. A save that fails is built again from a
    /// walk, as for new attributes, once its catch-up has attached the watcher; the damaged
    /// index answers searches until then. Stops when the install is replaced or shut down.
    pub(crate) fn audit_soon(&self, n: u64, s: Arc<Snapshot>) {
        // The background job's catch-up is short and could not act on damage (a rebuild
        // walks): the app's next start audits.
        if self.shared.catch_up_only.load(Ordering::SeqCst) {
            return;
        }
        let e = self.clone();
        let _ = std::thread::Builder::new()
            .name("dizzy-audit".into())
            .spawn(move || {
                ingest::lower_this_thread(false);
                let shared = &e.shared;
                let mut pause = || loop {
                    if shared.stopped(n) {
                        return false;
                    }
                    if shared.searched.quiet_for() >= AUDIT_AFTER_QUIET {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                };
                let found = index_core::audit(&s, &mut pause);
                #[cfg(test)]
                let found = match lock(&shared.fail_audit).clone() {
                    Some(why) => Err(index_core::AuditError::Damaged(why)),
                    None => found,
                };
                drop(s);
                let index_core::AuditError::Damaged(why) = (match found {
                    Ok(()) => return,
                    Err(e) => e,
                }) else {
                    return;
                };
                {
                    // As `check_pages`: once a rebuild let go of the pager, the damage is gone.
                    let pager = lock(&shared.pager);
                    if shared.stopped(n) || pager.is_none() {
                        return;
                    }
                    *lock(&shared.damaged) =
                        Some(format!("the saved index failed its check ({why})"));
                }
                e.reindex_soon(n);
            });
    }

    /// Build install `n`'s index again from a fresh walk, for settings that change the
    /// attributes it keeps: an index keeps one set for its whole life, and a save is named by
    /// it. The old index answers searches, and its watcher (when it has one) keeps it current,
    /// until the new one is installed. If the new one cannot be built, the old one stays, still
    /// following changes when it was, and the status says so and when it is tried again. One
    /// that was not following yet (a saved index opened at start) is caught up with the
    /// attributes it keeps, and follows changes from then on. `settings_problem` says why the
    /// attributes are not applied until the next `set_settings` tries again. A walk that is
    /// not whole enough (`whole`: a root out of reach, many folders cut short) counts as one
    /// that failed: the old index keeps what it holds there, as a walk sent to it would. A few
    /// folders cut short do not: the new index is built without what is inside them, and the
    /// watcher lists them again (see `failed_folders`). The walk runs at
    /// low priority when the settings say so, since the old index answers searches meanwhile;
    /// it never waits for idle, which would leave it not whole. `at_start`: as `catch_up`, for
    /// the catch-up that follows a failed rebuild. `asked`: for `rebuild_index`, which answers
    /// for a failure itself, so nothing is changed or reported then.
    pub(crate) fn rebuild(&self, n: u64, at_start: bool, asked: bool) -> Result<(), String> {
        let stopping = || Err("the index was replaced, or Dizzy Spell is stopping".to_string());
        if self.shared.stopped(n) || self.refuse_walk(n, "the index needs a rebuild") {
            return stopping();
        }
        // A walk of everything again finds about what the index holds now.
        let held = self
            .pin()
            .map(|s| s.rows())
            .or_else(|| self.tiny().map(|v| v.rows()));
        let (mut opt, gen) = self.watch_options();
        opt.admin = self.admin_reads(match (asked, at_start) {
            (true, _) => Cause::Asked,
            (_, true) => Cause::Unasked,
            _ => Cause::Settings,
        });
        let mut walking = Walking::of(&mut opt);
        walking.expected = held;
        opt.walk.low_priority = Some(self.shared.low_priority.clone());
        // A log of its own: the old watcher goes on retrying, and taking out, the folders in
        // the engine's, for the old index, and a walk of every root empties the log it has.
        let failures = Arc::new(ingest::Failures::new());
        opt.walk.failures = Some(failures.clone());
        let attrs = opt.walk.settings.attributes.set();
        *lock(&self.shared.walk_attrs) = Some(attrs);
        let packed = self.packed();
        // The folders the settings walk, which may be new (`reindex`).
        let roots = walk_roots(&opt.walk.settings, &self.shared.given);
        let new_roots = roots.clone();
        let moved = roots != self.shared.roots();
        #[cfg(test)]
        let unwhole = lock(&self.shared.unwhole).clone();
        let status = Status::CatchingUp;
        let all_listed = walking.all_listed.clone();
        let cancelled = walking.cancel.clone();
        let done = self.run_walk(&walking, Some(n), status, move || -> Result<_, String> {
            let w = ingest::Watcher::new(&roots, &opt).map_err(|e| e.to_string())?;
            let walked = w.walk();
            all_listed.store(true, Ordering::Relaxed);
            if cancelled.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            whole(&walked, held)?;
            #[cfg(test)]
            if let Some(why) = unwhole {
                return Err(why);
            }
            let first = walked
                .snapshot(&build_options(attrs, packed))
                .map_err(|e| format!("{e:?}"))?;
            Ok((Arc::new(first), w))
        });
        let Some(done) = done else {
            return stopping();
        };
        let (last, w) = match done {
            Ok(Ok(done)) => done,
            failed => {
                let why = match failed {
                    Ok(Err(e)) => e,
                    _ => "the walker panicked".into(),
                };
                if asked {
                    return Err(why);
                }
                if let Some(damage) = lock(&self.shared.damaged).clone() {
                    // Searches go on in the damaged index; the next settings change or start
                    // tries again.
                    self.report(
                        Some(n),
                        Status::Failed(format!(
                            "{damage}; it could not be built again ({why}), so searches may \
                             miss or show wrong entries until it is"
                        )),
                    );
                    return Err(why);
                }
                let kept = lock(&self.shared.run).attrs;
                // What an index lacks from before it knew is no setting that waits.
                if moved || !self.lags(kept, attrs) {
                    let mut s = lock(&self.shared.settings);
                    // Unless newer settings came meanwhile, which their own walk answers.
                    if s.gen == gen {
                        s.not_applied = Some(if moved {
                            format!(
                                "the new folders are not indexed yet: the index could not be \
                                 built again for them ({why}); it keeps the folders it had, and \
                                 applying the settings again tries again"
                            )
                        } else {
                            format!(
                                "the new attributes are not applied yet: the index could not \
                                 be built again for them ({why}); it keeps the attributes it \
                                 had, and applying the settings again tries again"
                            )
                        });
                    }
                }
                if lock(&self.shared.run).watch.is_none() {
                    // Opened from the save and not following yet: follow changes with the
                    // attributes the index keeps rather than not at all, so that what changes
                    // under the roots that can be read still comes in. Nothing changed the save
                    // since it was opened, so its journal mark and listing still hold.
                    let saved = self.pin();
                    let mark = saved.as_ref().and_then(|s| s.mark().map(<[u8]>::to_vec));
                    let listing = saved.as_ref().and_then(|s| s.full_listing());
                    drop(saved);
                    self.catch_up_with(n, at_start, true, mark, listing);
                    return Err(why);
                }
                self.report(
                    Some(n),
                    Status::Failed(format!(
                        "the index could not be built again for the new {} ({why}); \
                         the old index still follows changes, and the next settings change \
                         tries again",
                        if moved { "folders" } else { "attributes" }
                    )),
                );
                return Err(why);
            }
        };
        {
            let mut s = lock(&self.shared.settings);
            if s.gen == gen {
                s.not_applied = None;
            }
        }
        {
            // The damage was the old index's, and so is the pager, which would tell of it again
            // while the new index is saved, or for good if that is kept in memory only.
            let mut pager = lock(&self.shared.pager);
            *pager = None;
            *lock(&self.shared.damaged) = None;
        }
        {
            // The old writer holds the save folder: stop the old watcher, which feeds it, end
            // the writer and wait for its last checkpoint before the folder is saved anew.
            // That may take seconds, so not under the lock `run`, which the window's thread
            // takes for what it shows. `shutdown` waits for it through `ending`.
            let _ending = lock(&self.shared.ending);
            let (watch, feed, writers) = {
                let mut r = lock(&self.shared.run);
                if self.shared.stopped(n) {
                    return stopping();
                }
                if let Some(route) = r.route.take() {
                    route.close();
                }
                (
                    r.watch.take(),
                    r.feed.take(),
                    std::mem::take(&mut r.writers),
                )
            };
            drop(watch);
            drop(feed);
            for join in writers {
                join();
            }
            // What failed is now what this walk could not list, which the new watcher retries.
            *lock(&self.shared.failures) = failures;
        }
        // The save from here on is named by the folders this walk read.
        *lock(&self.shared.roots) = new_roots;
        let w = Watch { w, gen, attrs };
        match self.shared.store_dir() {
            Some(dir) => self.save_and_follow(&dir, last, w),
            None => self.follow(last, None, w, None),
        }
        Ok(())
    }
}
