//! The ranking the usage history feeds, and the engine's calls for recording and correcting
//! it.
//!
//! Top hits: at most a few rows above a query's exact, sorted list, chosen from the items used
//! before that the query keeps, and from files changed in the last week in a folder the person
//! uses. Suggestions: the same for the first view, before anything is typed. Each candidate's
//! score is `WEIGHTS · features`; pins and lowers are rules applied around it, never weights
//! the model can outvote.

use super::{
    components_of, freshness, generated, match_features, name_matches, typed_key, Features,
    History, Item, Model, Use, WEIGHTS,
};
use crate::usage::log::{Event, Kind};
use crate::{Engine, Handle, Row, Tab};
use index_core::fuzzy::{Pattern, Scratch};
use index_core::{fold_name, Base, Fold, FolderId, Snapshot};
use oskit::lock;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard, Weak};

/// Why a row is a top hit or a suggestion: the facts behind its place, for a person to read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Why {
    /// Times used (opened, revealed, copied, jumped to); imported history is not counted.
    pub uses: u32,
    /// Unix seconds of the last use.
    pub last_used: Option<i64>,
    /// Unix seconds it was last opened, which showing, copying and jumping to it are not.
    pub opened: Option<i64>,
    /// Times picked for text that starts with what is typed now, rounded.
    pub picked: u32,
    /// Pinned to be first for what is typed now.
    pub pinned: bool,
    /// Pinned to the first view.
    pub home: bool,
    /// Modified this recently (Unix seconds), which counted.
    pub changed: Option<i64>,
    /// In a folder the person uses.
    pub in_used_folder: bool,
    /// Its name holds the words only as letters in order (a similar name,
    /// `index_core::fuzzy`): the text typed, which it was picked or pinned for.
    pub similar: Option<String>,
}

/// A row placed by usage.
#[derive(Clone, Debug, PartialEq)]
pub struct TopHit {
    pub row: Row,
    pub why: Why,
    /// The ranking's score; higher is better, and 0 where only the time counts
    /// (`Engine::last_opened`). For tests and tuning.
    pub score: f64,
}

/// One item of the history, for listing it.
#[derive(Clone, Debug, PartialEq)]
pub struct UsedItem {
    pub path: PathBuf,
    pub uses: u32,
    /// Unix seconds; `None` for an item only imported or only pinned.
    pub last_used: Option<i64>,
    /// The short- and long-term scores now.
    pub short: f64,
    pub long: f64,
    pub home: bool,
    pub lowered: bool,
    /// The texts it is pinned for.
    pub pins: Vec<String>,
}

fn ago(secs: i64) -> String {
    let (n, unit) = match secs {
        s if s < 90 => return "just now".into(),
        s if s < 3_600 => (s / 60, "minute"),
        s if s < 86_400 => (s / 3_600, "hour"),
        s if s < 2 * 86_400 => return "yesterday".into(),
        s if s < 14 * 86_400 => (s / 86_400, "day"),
        s if s < 60 * 86_400 => (s / (7 * 86_400), "week"),
        s if s < 730 * 86_400 => (s / (30 * 86_400), "month"),
        s => (s / (365 * 86_400), "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

impl Why {
    /// One line in words: "Used 12 times, last yesterday; picked for this text 4 times", or for
    /// a similar name: "Picked for "rprt" 3 times; used 5 times, last yesterday · letters in
    /// order".
    pub fn describe(&self, now: i64) -> String {
        let mut parts = Vec::new();
        if self.pinned {
            parts.push("Pinned for this text".to_string());
        }
        if self.home {
            parts.push("Pinned here".to_string());
        }
        let times = |n: u32| match n {
            1 => "once".to_string(),
            2 => "twice".to_string(),
            n => format!("{n} times"),
        };
        // A similar name is a top hit for what it was picked for: that comes first.
        if let (Some(text), true) = (&self.similar, self.picked > 0) {
            parts.insert(0, format!("picked for \"{text}\" {}", times(self.picked)));
        }
        if self.uses > 0 {
            let last = self
                .last_used
                .map(|t| format!(", last {}", ago(now - t)))
                .unwrap_or_default();
            parts.push(format!("Used {}{last}", times(self.uses)));
        }
        if self.picked > 0 && self.similar.is_none() {
            parts.push(match self.picked {
                1 => "picked for this text before".to_string(),
                n => format!("picked for this text {n} times"),
            });
        }
        if let Some(t) = self.changed {
            parts.push(format!("changed {}", ago(now - t)));
        }
        if self.in_used_folder && self.uses == 0 {
            parts.push("in a folder you use".to_string());
        }
        let mut s = parts.join("; ");
        if let Some(c) = s.get(..1) {
            let up = c.to_uppercase();
            s.replace_range(..1, &up);
        }
        if self.similar.is_some() {
            s.push_str(" \u{b7} letters in order");
        }
        s
    }
}

/// Where a history item's entry is, in one base: its parent folder's ID, found once per base
/// (a folder keeps its ID through every change), and looked up again when not found once the
/// index changed.
#[derive(Default)]
pub(crate) struct Resolver {
    /// The base the IDs below were found in. Held weakly, so that its memory stays allocated
    /// while it is kept here: a later base can never be given the same address and pass for
    /// it. Only the address is compared.
    base: Weak<Base>,
    version: u64,
    parents: HashMap<u32, Option<FolderId>>,
    /// Per folder: the files in it changed since the time kept with them, as of this
    /// snapshot version.
    fresh: HashMap<Vec<u8>, (i64, Vec<index_core::Hit>)>,
}

impl Resolver {
    /// Forget what a different snapshot made stale.
    fn follow(&mut self, snap: &Snapshot) {
        if !std::ptr::eq(self.base.as_ptr(), Arc::as_ptr(snap.base())) {
            self.base = Arc::downgrade(snap.base());
            self.parents.clear();
            self.fresh.clear();
        }
        if snap.version() != self.version {
            self.version = snap.version();
            self.parents.retain(|_, p| p.is_some());
            self.fresh.clear();
        }
    }

    /// The files directly in `folder` changed since `since`. Listed once per snapshot
    /// version (and again when `since` has moved on by more than a minute), so a keystroke
    /// costs a test of each, whatever the size of the index.
    fn fresh_in(&mut self, snap: &Snapshot, folder: &[u8], since: i64) -> &[index_core::Hit] {
        self.follow(snap);
        let stale = self
            .fresh
            .get(folder)
            .is_none_or(|(at, _)| since - at > 60 || since < *at);
        if stale {
            let comps = components_of(folder);
            let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
            let hits = snap
                .folder_by_path(&refs)
                .and_then(|f| snap.children(f))
                .unwrap_or_default()
                .into_iter()
                .filter(|&h| {
                    snap.entry(h)
                        .is_some_and(|e| !e.is_dir && e.modified >= since)
                })
                .collect();
            self.fresh.insert(folder.to_vec(), (since, hits));
        }
        &self.fresh[folder].1
    }

    pub(crate) fn hit(&mut self, snap: &Snapshot, id: u32, item: &Item) -> Option<index_core::Hit> {
        self.follow(snap);
        let comps = components_of(&item.path);
        let (name, parent) = comps.split_last()?;
        let folder = *self.parents.entry(id).or_insert_with(|| {
            let refs: Vec<&[u8]> = parent.iter().map(Vec::as_slice).collect();
            snap.folder_by_path(&refs)
        });
        let hit = snap.lookup(folder?, name);
        if hit.is_none() {
            // The folder may be gone or moved: look again next time.
            self.parents.remove(&id);
        }
        hit
    }
}

/// Folders where new files land before a person has used anything in them: under their home,
/// and on Windows under their profile too, where programs save whatever `HOME` a shell sets.
fn landing_folders() -> Vec<Vec<u8>> {
    let profile = std::env::var_os("USERPROFILE").filter(|_| cfg!(windows));
    let mut homes: Vec<PathBuf> = oskit::dirs::home().into_iter().collect();
    homes.extend(profile.map(PathBuf::from));
    homes.dedup();
    homes
        .iter()
        .flat_map(|h| ["Downloads", "Desktop"].map(|d| h.join(d)))
        .map(|p| p.as_os_str().as_encoded_bytes().to_vec())
        .collect()
}

/// The folder part of a path's bytes, without the separator.
pub(crate) fn parent_bytes(path: &[u8]) -> &[u8] {
    let p = &path[..super::name_start(path)];
    match p.split_last() {
        Some((&b, folder)) if super::is_sep(b) => folder,
        _ => p,
    }
}

/// A folder's short-term score at least this much counts as "a folder you use".
const USED_FOLDER: f64 = 0.05;
/// The used folders whose recently changed files can be top hits, at most: the best by
/// their short-term score.
const FRESH_FOLDERS: usize = 64;

impl History {
    fn features(&self, it: &Item, now: f64, first: &[u8], fold: Fold) -> Features {
        self.model.features(it, now, first, fold)
    }

    /// Rank `cands` (item ID, score without freshness, `Why` so far): resolve each in `snap`,
    /// keep those `keep` accepts (given the `Why` so far and the entry), add freshness, and stop once no later one can reach the
    /// `limit` best. Returns (row, score, why) in no particular order.
    #[allow(clippy::too_many_arguments)]
    fn resolve_best(
        &self,
        resolver: &mut Resolver,
        snap: &Snapshot,
        mut cands: Vec<(u32, f64, Why)>,
        limit: usize,
        now: i64,
        keep: impl Fn(&Why, index_core::Hit) -> bool,
    ) -> Vec<(Row, f64, Why)> {
        if limit == 0 {
            return Vec::new();
        }
        cands.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut out: Vec<(Row, f64, Why)> = Vec::new();
        let bound = WEIGHTS.fresh.max(0.0);
        for (id, s, mut why) in cands {
            if out.len() >= limit {
                let mut scores: Vec<f64> = out.iter().map(|o| o.1).collect();
                scores.sort_by(|a, b| b.total_cmp(a));
                if s + bound < scores[limit - 1] {
                    break;
                }
            }
            let it = &self.model.items[id as usize];
            let Some(hit) = resolver.hit(snap, id, it) else {
                continue;
            };
            if !keep(&why, hit) {
                continue;
            }
            let Some(row) = crate::row(snap, hit) else {
                continue;
            };
            // A folder's time changes whenever anything is added to it: not a sign of use.
            let fresh = if row.is_dir {
                0.0
            } else {
                freshness(row.modified, now)
            };
            if fresh > 0.0 {
                why.changed = Some(row.modified);
            }
            out.push((row, s + WEIGHTS.fresh * fresh, why));
        }
        out
    }

    fn why_of(&self, id: u32, now: f64) -> Why {
        let it = &self.model.items[id as usize];
        Why {
            uses: it.uses,
            last_used: (it.last > 0 && it.uses > 0).then_some(it.last),
            opened: (it.opened > 0).then_some(it.opened),
            home: it.home,
            in_used_folder: self.model.folder_score(parent_bytes(&it.path), now) >= USED_FOLDER,
            ..Why::default()
        }
    }
}

fn sort_and_cut(mut v: Vec<(Row, f64, Why)>, limit: usize) -> Vec<TopHit> {
    // Pins first, then by score, ties by path so the order never depends on hashing.
    v.sort_by(|a, b| {
        (b.2.pinned, b.2.home)
            .cmp(&(a.2.pinned, a.2.home))
            .then(b.1.total_cmp(&a.1))
            .then_with(|| a.0.path.cmp(&b.0.path))
    });
    v.truncate(limit);
    v.into_iter()
        .map(|(row, score, why)| TopHit { row, why, score })
        .collect()
}

/// A path the engine gave, which is in the history's form already (`canonical`).
pub(crate) fn path_bytes(p: &Path) -> Vec<u8> {
    p.as_os_str().as_encoded_bytes().to_vec()
}

/// The path in the form the history keeps: the index's own form of it, so that it can be
/// found in the index again. Asks the disk, which a sleeping share may hold up for seconds:
/// never with the history held.
pub(crate) fn canonical(path: &Path) -> Vec<u8> {
    // Not taken for a file of the folder this runs in, which would count as used with it.
    if crate::pages::is_link(path) {
        return path_bytes(path);
    }
    let comps = crate::components(path);
    let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
    path_bytes(&crate::path_of(&refs))
}

fn used_item(m: &Model, id: u32, now: f64) -> UsedItem {
    let it = &m.items[id as usize];
    UsedItem {
        path: PathBuf::from(crate::os(&it.path)),
        uses: it.uses,
        last_used: (it.uses > 0).then_some(it.last),
        short: m.short(it, now),
        long: m.long(it, now),
        home: it.home,
        lowered: it.lowered,
        pins: m.pins_of(id),
    }
}

impl UsedItem {
    /// Whether the history holds anything about it that still counts.
    fn matters(&self) -> bool {
        self.uses > 0 || self.short > 0.0 || self.home || self.lowered || !self.pins.is_empty()
    }
}

impl Engine {
    /// The usage history, held. A panic while it was held (a bug) leaves the lock poisoned and
    /// the tables perhaps half updated: they are rebuilt from the file, or from the events
    /// kept, and the history is used again, rather than every later call panicking too.
    pub(crate) fn usage(&self) -> MutexGuard<'_, super::Usage> {
        self.shared.usage.lock().unwrap_or_else(|poisoned| {
            let mut g = poisoned.into_inner();
            g.history.reload();
            g.resolver = Resolver::default();
            self.shared.usage.clear_poison();
            g
        })
    }

    /// Keep the usage history in `file` from now on, reading what is in it. Until this has
    /// returned the history is kept in memory only, and what comes in meanwhile goes to the file
    /// then: a long one takes a while to read, so this may run on a thread of its own.
    /// `usage_path` names the usual file.
    pub fn attach_history(&self, file: PathBuf) {
        let _reading = lock(&self.shared.usage_read);
        let history = History::open(file);
        let mut g = self.usage();
        let resolver = Resolver::default();
        let before = std::mem::replace(&mut *g, super::Usage { history, resolver });
        if before.history.path().is_none() && !before.history.events.is_empty() {
            g.history.push(before.history.events);
        }
    }

    /// The usage history, held, once the file being read for it is in: what is deleted from it
    /// goes from the file.
    fn usage_read(&self) -> MutexGuard<'_, super::Usage> {
        let _read = lock(&self.shared.usage_read);
        self.usage()
    }

    /// The file the history is kept in; `None` while it is kept in memory only.
    pub fn history_path(&self) -> Option<PathBuf> {
        self.usage().history.path().map(Path::to_path_buf)
    }

    /// Why the history file could not be read or written, while that lasts.
    pub fn history_error(&self) -> Option<String> {
        self.usage().history.error.clone()
    }

    /// Record that `path` was used, and what was typed in the search box when it was picked
    /// (empty for none). Only the words count, not the filters.
    pub fn record_use(&self, path: &Path, how: Use, typed: &str) {
        self.record_use_at(path, how, typed, crate::now());
        // Opening a file, or a folder, on a share reads the share: its disks are awake, so a
        // share rescan that is due runs now. Copying a path reads nothing.
        if how != Use::Copy {
            if let Some(h) = &lock(&self.shared.run).watch {
                h.share_used(path);
            }
        }
    }

    /// This program just deleted, or moved to the bin, what was at each of `paths`: they leave
    /// the index at once, not when the watcher gets to their folder.
    pub fn gone(&self, paths: &[PathBuf]) {
        if let Some(h) = &lock(&self.shared.run).watch {
            h.gone(paths);
        }
    }

    /// As `record_use`, at a given time (Unix seconds).
    pub fn record_use_at(&self, path: &Path, how: Use, typed: &str, at: i64) {
        let e = Event {
            at,
            kind: how.kind(),
            path: canonical(path),
            text: typed.to_string(),
        };
        self.usage().history.push(vec![e]);
    }

    /// Add history from elsewhere (zoxide, the system's recent files): each path used at its
    /// time, counting its weight of an open. Imported history ranks like real use but is not
    /// counted as uses, nor as picks for any text. One write for all of them.
    pub fn import_uses(&self, uses: &[(PathBuf, i64, f32)]) {
        let events = uses
            .iter()
            .filter(|u| u.2 > 0.0)
            .map(|(p, at, w)| Event {
                at: *at,
                kind: Kind::Seed(*w),
                path: canonical(p),
                text: String::new(),
            })
            .collect();
        self.usage().history.push(events);
    }

    fn mark(&self, path: &Path, kind: Kind, text: &str) {
        let e = Event {
            at: crate::now(),
            kind,
            path: canonical(path),
            text: text.to_string(),
        };
        self.usage().history.push(vec![e]);
    }

    /// Make `path` always the first top hit when the words typed start with the words of
    /// `text`, the last of which may be the start of the word typed there (a pin for "rep"
    /// holds for "reply"), or stop it (`on` false).
    pub fn pin_for_text(&self, path: &Path, text: &str, on: bool) {
        self.mark(path, if on { Kind::Pin } else { Kind::Unpin }, text);
    }

    /// Pin `path` to the first view, above the suggestions, or unpin it.
    pub fn pin_home(&self, path: &Path, on: bool) {
        self.mark(path, if on { Kind::Home } else { Kind::Unhome }, "");
    }

    /// Never suggest `path` or make it a top hit, or allow it again. Search still finds it.
    pub fn lower(&self, path: &Path, on: bool) {
        self.mark(path, if on { Kind::Lower } else { Kind::Unlower }, "");
    }

    /// Delete everything the history holds about `path` and anything under it, for good.
    /// Returns how many events went.
    pub fn forget(&self, path: &Path) -> io::Result<usize> {
        let canon = canonical(path);
        let mut g = self.usage_read();
        let h = &mut g.history;
        let exact = h.forget(&path_bytes(path))?;
        let more = if canon != path_bytes(path) {
            h.forget(&canon)?
        } else {
            0
        };
        Ok(exact + more)
    }

    /// Delete the whole history.
    pub fn clear_history(&self) -> io::Result<()> {
        self.usage_read().history.clear()
    }

    /// Every item of the history, best short-term score first.
    pub fn used_items(&self) -> Vec<UsedItem> {
        let mut g = self.usage();
        let h = &mut g.history;
        h.refresh();
        let now = crate::now() as f64;
        let m = &h.model;
        let mut v: Vec<UsedItem> = (0..m.items.len() as u32)
            .map(|id| used_item(m, id, now))
            .filter(UsedItem::matters)
            .collect();
        v.sort_by(|a, b| {
            b.short
                .total_cmp(&a.short)
                .then(b.long.total_cmp(&a.long))
                .then_with(|| a.path.cmp(&b.path))
        });
        v
    }

    /// What the history holds about `path`, if anything.
    pub fn used_item(&self, path: &Path) -> Option<UsedItem> {
        let key = canonical(path);
        let mut g = self.usage();
        let h = &mut g.history;
        h.refresh();
        let m = &h.model;
        let id = m.id_of(&key)?;
        Some(used_item(m, id, crate::now() as f64)).filter(UsedItem::matters)
    }

    /// At most `limit` rows the query keeps, ranked by usage: the person's own pins first,
    /// then items used before, and files changed in the last week in a folder they use. Every
    /// one is also in the handle's exact list, or, for an item picked or pinned for this text
    /// whose name holds the words only as letters in order (`Why::similar`), in its similar
    /// rows (`Engine::similar`, uncapped). Empty for a refused query and for one with no
    /// words, whose first view is `suggestions`.
    pub fn top_hits(&self, h: &Handle, limit: usize) -> Vec<TopHit> {
        if limit == 0 || h.q.terms.is_empty() {
            return Vec::new();
        }
        // The tiny profile reads entries from disk a page at a time; ranking by usage tests
        // each used item against the index and is left to the full index.
        let Some(crate::Pinned::Snap(snap)) = h.snap.as_ref() else {
            return Vec::new();
        };
        let Some(Ok(test)) = h.full_query(Tab::Own, |_, rq| snap.row_test(rq)) else {
            return Vec::new();
        };
        let fold = h.fold;
        let words: Vec<Vec<u8>> = h.q.terms.iter().map(|t| fold_name(t, fold)).collect();
        let not: Vec<Vec<u8>> = h.q.excluded.iter().map(|t| fold_name(t, fold)).collect();
        let first = words.first().cloned().unwrap_or_default();
        let key = typed_key(&h.q.terms);
        let now = crate::now();
        let nowf = now as f64;

        let mut guard = self.usage();
        let u = &mut *guard;
        u.history.refresh();
        let (hist, resolver) = (&u.history, &mut u.resolver);
        let m = &hist.model;
        let boosts = m.typed_boost(&key);
        let follows = m.follows(now);
        let pinned = m.pinned_for(&key);

        // A name that holds the words only as letters in order is a candidate when it was
        // picked or pinned for this text, never for its use alone (`similar`, below).
        let pattern = {
            let w: Vec<&[u8]> = h.q.terms.iter().map(Vec::as_slice).collect();
            Pattern::new(&w, fold)
        };
        let mut scratch = Scratch::default();
        let mut cands = Vec::new();
        for (id, it) in m.items.iter().enumerate() {
            let id = id as u32;
            let is_pinned = pinned == Some(id);
            if it.lowered || !(it.used() || is_pinned) {
                continue;
            }
            let similar = if name_matches(it.name(), &words, &not, fold) {
                false
            } else if (is_pinned || boosts.contains_key(&id))
                && pattern.is_similar(it.name(), &mut scratch)
            {
                true
            } else {
                continue;
            };
            // How the name matches the first word counts only for an exact match.
            let first: &[u8] = if similar { &[] } else { &first };
            let mut f = hist.features(it, nowf, first, fold);
            let (b, picks) = boosts.get(&id).copied().unwrap_or((0.0, 0.0));
            f.typed = b;
            f.follows = follows.get(&id).copied().unwrap_or(0.0);
            let mut why = hist.why_of(id, nowf);
            why.pinned = is_pinned;
            why.picked = picks.round() as u32;
            why.similar = similar.then(|| key.clone());
            cands.push((id, f.score(&WEIGHTS), why));
        }
        // Similar candidates are tested as the similar section takes its rows: every
        // condition of the query, with the name words as letters in order. Prepared only when
        // there is one.
        let similar_test = if cands.iter().any(|c| c.2.similar.is_some()) {
            h.similar_test()
        } else {
            None
        };
        let keep = |why: &Why, hit| match &why.similar {
            None => test.holds(hit),
            Some(_) => similar_test
                .as_ref()
                .is_some_and(|t| t.score(hit, &mut Scratch::default()).is_some()),
        };
        // The pin is resolved whatever its score: it goes first if the query keeps it.
        let (pins, rest): (Vec<_>, Vec<_>) = cands.into_iter().partition(|c| c.2.pinned);
        let mut best = hist.resolve_best(resolver, snap, pins, 1, now, keep);
        best.extend(hist.resolve_best(resolver, snap, rest, limit, now, keep));

        // Files that changed this week in a folder the person uses, or where downloads land.
        let seen: HashSet<PathBuf> = best.iter().map(|b| b.0.path.clone()).collect();
        let landing = landing_folders();
        let since = now - 7 * 86_400;
        // Listed per folder, not asked of the whole index: the cost stays that of the
        // folders a person uses, whatever the index holds.
        let mut folders: Vec<(f64, Vec<u8>)> = m
            .folders()
            .map(|(f, _)| (m.folder_score(f, nowf), f.clone()))
            .filter(|(s, _)| *s >= USED_FOLDER)
            .collect();
        folders.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        folders.truncate(FRESH_FOLDERS);
        for l in &landing {
            if !folders.iter().any(|(_, f)| f == l) {
                folders.push((m.folder_score(l, nowf), l.clone()));
            }
        }
        let mut recent = Vec::new();
        for (_, f) in &folders {
            recent.extend(
                resolver
                    .fresh_in(snap, f, since)
                    .iter()
                    .copied()
                    .filter(|&hit| test.holds(hit)),
            );
        }
        for hit in recent {
            let Some(row) = crate::row(snap, hit) else {
                continue;
            };
            if row.is_dir || seen.contains(&row.path) {
                continue;
            }
            let bytes = path_bytes(&row.path);
            if m.get(&bytes).is_some_and(|it| it.lowered) {
                continue;
            }
            let parent = parent_bytes(&bytes);
            let folder = m.folder_score(parent, nowf);
            if folder < USED_FOLDER && !landing.iter().any(|l| l == parent) {
                continue;
            }
            let comps = components_of(&bytes);
            if generated(&comps) {
                continue;
            }
            let name = bytes[super::name_start(&bytes)..].to_vec();
            let (equal, start, word) = match_features(&name, &first, fold);
            let f = Features {
                equal,
                start,
                word,
                fresh: freshness(row.modified, now),
                folder: folder.ln_1p(),
                depth: comps.len() as f64,
                ..Features::default()
            };
            let why = Why {
                changed: Some(row.modified),
                in_used_folder: folder >= USED_FOLDER,
                ..Why::default()
            };
            best.push((row, f.score(&WEIGHTS), why));
        }
        sort_and_cut(best, limit)
    }

    /// At most `limit` past searches, best first: what was typed when something was opened,
    /// revealed or copied (see `History::past_searches`). Forgetting an entry or clearing the
    /// history takes its searches with it.
    pub fn past_searches(&self, limit: usize) -> Vec<String> {
        let now = crate::now() as f64;
        let mut guard = self.usage();
        guard.history.refresh();
        guard.history.past_searches(now, limit)
    }

    /// At most `limit` rows for the first view, before anything is typed: the person's pins
    /// to it first, in the order pinned, then what they are likely to want next by usage.
    /// Only entries in the index now.
    pub fn suggestions(&self, limit: usize) -> Vec<TopHit> {
        let Some(snap) = self.pin() else {
            return Vec::new();
        };
        let now = crate::now();
        let nowf = now as f64;
        let mut guard = self.usage();
        let u = &mut *guard;
        u.history.refresh();
        let (hist, resolver) = (&u.history, &mut u.resolver);
        let m = &hist.model;
        let follows = m.follows(now);
        let mut cands = Vec::new();
        for (id, it) in m.items.iter().enumerate() {
            let id = id as u32;
            if it.lowered || !(it.used() || it.home) {
                continue;
            }
            let mut f = hist.features(it, nowf, &[], Fold::Bare);
            f.follows = follows.get(&id).copied().unwrap_or(0.0);
            cands.push((id, f.score(&WEIGHTS), hist.why_of(id, nowf)));
        }
        // Pins are always shown, so they are resolved whatever their score.
        let homes: Vec<(u32, f64, Why)> = cands.iter().filter(|c| c.2.home).cloned().collect();
        let rest: Vec<(u32, f64, Why)> = cands.into_iter().filter(|c| !c.2.home).collect();
        let mut out = hist.resolve_best(resolver, &snap, homes, usize::MAX, now, |_, _| true);
        let order: HashMap<u32, usize> =
            m.home.iter().enumerate().map(|(i, &id)| (id, i)).collect();
        out.sort_by_key(|o| {
            m.id_of(&path_bytes(&o.0.path))
                .and_then(|id| order.get(&id).copied())
                .unwrap_or(usize::MAX)
        });
        // Order pins by when they were pinned, then the rest by score.
        for (i, o) in out.iter_mut().enumerate() {
            o.1 = 1e9 - i as f64;
        }
        let room = limit.saturating_sub(out.len());
        out.extend(hist.resolve_best(resolver, &snap, rest, room, now, |_, _| true));
        sort_and_cut(out, limit)
    }

    /// At most `limit` entries opened, the one opened last first, but for those in `listed` and
    /// those never to be suggested. By time alone: a file opened once shows here however much
    /// others are used. Only entries in the index now, and only what was opened: a shell's jumps
    /// would leave no room for files.
    pub fn last_opened(&self, limit: usize, listed: &[TopHit]) -> Vec<TopHit> {
        let Some(snap) = self.pin() else {
            return Vec::new();
        };
        let now = crate::now() as f64;
        let mut guard = self.usage();
        let u = &mut *guard;
        u.history.refresh();
        let (hist, resolver) = (&u.history, &mut u.resolver);
        let m = &hist.model;
        let listed: HashSet<u32> = listed
            .iter()
            .filter_map(|t| m.id_of(&path_bytes(&t.row.path)))
            .collect();
        let mut opened: Vec<(u32, &Item)> = (0u32..)
            .zip(&m.items)
            .filter(|(id, it)| it.opened > 0 && !it.lowered && !listed.contains(id))
            .collect();
        opened.sort_by(|(_, a), (_, b)| (b.opened, &a.path).cmp(&(a.opened, &b.path)));
        opened
            .into_iter()
            .filter_map(|(id, it)| {
                let row = crate::row(&snap, resolver.hit(&snap, id, it)?)?;
                Some(TopHit {
                    row,
                    why: hist.why_of(id, now),
                    score: 0.0,
                })
            })
            .take(limit)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{base_of, path_in, tree, E};

    /// `/r`, then `extra` empty folders, then `/r/d/x.txt`.
    fn with_folders_before(extra: usize) -> Vec<E> {
        let mut es = tree(1, 0);
        let r = es.len() as u32 - 1;
        let dir = |parent, name: String| E {
            parent,
            name: name.into_bytes(),
            is_dir: true,
            size: 0,
            modified: 0,
        };
        for i in 0..extra {
            es.push(dir(r, format!("a{i}")));
        }
        es.push(dir(r, "d".into()));
        let d = es.len() as u32 - 1;
        es.push(E {
            parent: d,
            name: b"x.txt".to_vec(),
            is_dir: false,
            size: 1,
            modified: 0,
        });
        es
    }

    #[test]
    fn a_new_index_is_never_taken_for_the_one_before() {
        let (one, two) = (with_folders_before(0), with_folders_before(3));
        let p = path_in(&one, one.len() - 1);
        assert_eq!(p, path_in(&two, two.len() - 1));
        let mut m = Model::new();
        m.apply(&Event {
            at: 1,
            kind: Kind::Open,
            path: canonical(&p),
            text: String::new(),
        });
        let id = m.id_of(&canonical(&p)).unwrap();
        let it = m.items[id as usize].clone();
        let mut r = Resolver::default();
        let a = Snapshot::new(Arc::new(base_of(&one)));
        let was = Arc::as_ptr(a.base()) as usize;
        assert!(r.hit(&a, id, &it).is_some());
        let second = base_of(&two);
        drop(a);
        // Were the first not held, the second would often land at its address.
        let b = Snapshot::new(Arc::new(second));
        let reused = Arc::as_ptr(b.base()) as usize == was;
        let row = r.hit(&b, id, &it).and_then(|h| crate::row(&b, h));
        assert_eq!(row.map(|r| r.path), Some(p), "same address: {reused}");
    }
}
