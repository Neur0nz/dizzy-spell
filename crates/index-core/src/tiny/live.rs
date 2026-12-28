//! The tiny index, live: changes made after the file was written, kept beside it.
//!
//! The changes go to a `Writer` of their own (the shadow), over an index that starts empty. The
//! first time a change touches a folder, the folder's children are read in from the file and
//! put into the shadow ("imported"); the change is then applied by the writer itself, so it
//! means exactly what it means on an index held whole. From then on the shadow answers for
//! that folder's children, and the file's rows of the folder are hidden. A folder of the file
//! that the shadow removes, or replaces, is "gone": its whole subtree is hidden.
//!
//! A folder of the file that no change has touched yet is named by an ID of its own, `VIRT`
//! and its number in the file, so that the ingest layer can look up and list folders without
//! reading them in: a listing that matches the file's children changes nothing, and only a
//! change reads a folder in (with the folders above it). Those IDs stay valid once the folder
//! is read in (they then name its copy), and each layer has its own `folder_epoch`, so IDs
//! never carry over to the layer of a rewritten file. When each folder was last listed is kept
//! in the file (`S_LISTED`), for the file's folders, and by the shadow for its own.
//!
//! A search asks the file with those rows hidden and the shadow, each in the order asked for,
//! and merges the two by the same order (`Snapshot::query` is the definition): names in
//! dictionary order, tree order as the parents' paths then the names, attribute values, labels
//! and flags, ties in tree order.

use super::{Rec, Tiny, TinyCount, TinyEntry, TinyPlan, TinyWritten};
use crate::attr::{Attr, Attrs};
use crate::base::{Base, BuildOptions};
use crate::error::QueryError;
use crate::fold::cmp_folded;
use crate::rows::{cmp_labels, RowHits, RowOptions, RowQuery, SortKey};
use crate::snapshot::Snapshot;
use crate::target::{ListedChild, Target};
use crate::tree::FolderId;
use crate::view::{Found, Hit};
use crate::writer::{ChangeError, Outcome, Writer, WriterOptions};
use crate::ROOT;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::Path;
use std::sync::Arc;

/// The changes over a tiny file: a `Target` for the ingest layer, applied on one thread.
pub struct TinyLive {
    tiny: Arc<Tiny>,
    state: RefCell<State>,
    /// Added to the shadow's `folder_epoch`: each layer's own.
    epoch: u64,
    /// Whether the file's folders fit below `VIRT` (else every lookup reads folders in).
    virt: bool,
    /// The children of the file's folder last looked up.
    kids: RefCell<Option<(u32, Arc<Vec<Kid>>)>>,
}

/// A child in the file: name, record, folder number for a folder.
type Kid = (Vec<u8>, Rec, Option<u32>);

/// The place of the child called `name` among a folder's children, which are in name order.
fn place_in(kids: &[Kid], name: &[u8]) -> Option<usize> {
    let at = kids.binary_search_by(|k| cmp_folded(&k.0, name)).ok()?;
    (kids[at].0 == name).then_some(at)
}

/// The bit that marks a folder ID as a folder of the file (its number below it).
pub(crate) const VIRT: FolderId = 1 << 31;

static LAYERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Where a folder ID points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    /// A folder of the file the shadow has no copy of.
    File(u32),
    /// A folder of the shadow.
    Shadow(FolderId),
}

struct State {
    w: Writer,
    /// Shadow folders whose children the shadow answers for.
    imported: HashSet<FolderId>,
    /// Shadow folders put as copies of a folder of the file, by its number there.
    copied: HashMap<FolderId, u32>,
    /// The shadow's copy of each folder of the file it has one of (`copied` reversed). In the
    /// order of the file, where what is beneath a folder follows it (`settle`).
    shadow_of: BTreeMap<u32, FolderId>,
    /// Listed times set for folders of the file the shadow has no copy of.
    listed: BTreeMap<u32, Option<i64>>,
    /// Folders of the file the shadow removed or replaced.
    gone: BTreeSet<u32>,
    last: Arc<Snapshot>,
    /// The changes since `start_log`, by paths.
    log: Option<Vec<Logged>>,
    /// The bytes that `log` holds, about.
    log_bytes: usize,
}

/// A change kept by paths, to apply again over a new file (`TinyLive::start_log`).
#[derive(Clone, Debug)]
enum Logged {
    Folder {
        at: Vec<Vec<u8>>,
        name: Vec<u8>,
        modified: i64,
        extra: Attrs,
    },
    Sync {
        at: Vec<Vec<u8>>,
        listing: Vec<(Vec<u8>, bool, u64, i64, Attrs)>,
    },
    Remove {
        at: Vec<Vec<u8>>,
        name: Vec<u8>,
    },
    Listed {
        at: Vec<Vec<u8>>,
        time: Option<i64>,
    },
    Mark(Vec<u8>),
}

impl Logged {
    /// The bytes it holds, about.
    fn bytes(&self) -> usize {
        match self {
            Logged::Sync { at, listing } => {
                64 + at.iter().map(Vec::len).sum::<usize>()
                    + listing.iter().map(|x| 64 + x.0.len()).sum::<usize>()
            }
            _ => 96,
        }
    }
}

impl State {
    fn keep(&mut self, c: Logged) {
        if let Some(log) = &mut self.log {
            self.log_bytes += c.bytes();
            log.push(c);
        }
    }
}

/// The changes made to a live layer since `TinyLive::start_log`.
#[derive(Debug, Default)]
pub struct ChangeLog(Vec<Logged>);

impl ChangeLog {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl TinyLive {
    /// No changes yet over `tiny`.
    pub fn new(tiny: Arc<Tiny>) -> TinyLive {
        let opt = BuildOptions {
            attrs: tiny.attrs(),
            ..BuildOptions::default()
        };
        let base = Base::build(&[], &opt).expect("an empty index builds");
        let snap = Arc::new(Snapshot::new(Arc::new(base)));
        let w = Writer::new(&snap, WriterOptions::default());
        let mut copied = HashMap::new();
        copied.insert(ROOT, 0u32);
        let mut shadow_of = BTreeMap::new();
        shadow_of.insert(0u32, ROOT);
        let mut w = w;
        w.set_listed(ROOT, tiny.listed(0));
        let virt = tiny.folders() < VIRT as u64;
        TinyLive {
            tiny,
            state: RefCell::new(State {
                w,
                imported: HashSet::new(),
                copied,
                shadow_of,
                listed: BTreeMap::new(),
                gone: BTreeSet::new(),
                last: snap,
                log: None,
                log_bytes: 0,
            }),
            epoch: LAYERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) << 40,
            virt,
            kids: RefCell::new(None),
        }
    }

    /// Publish what changed and give the view searches read.
    pub fn view(&self) -> Arc<TinyView> {
        let mut st = self.state.borrow_mut();
        if let Some(s) = st.w.publish() {
            st.last = s;
        }
        let mut hidden: Vec<(u64, u64)> = Vec::new();
        let mut taken: Vec<u32> = Vec::new();
        for &f in &st.imported {
            if let Some(&t) = st.copied.get(&f) {
                if st.w.exists(f) {
                    hidden.push(self.tiny.group(t));
                    taken.push(t);
                }
            }
        }
        for &t in &st.gone {
            let (s, e, _, _, _) = self.tiny.folder(t);
            hidden.push((s, e));
        }
        taken.sort_unstable();
        Arc::new(TinyView {
            tiny: self.tiny.clone(),
            snap: st.last.clone(),
            hidden: super::query::tidy(hidden),
            gone: st.gone.iter().copied().collect(),
            taken,
        })
    }

    /// The file and the changes as they stand, frozen: what `Frozen::write` writes a new file
    /// from while changes go on.
    pub fn freeze(&self) -> Frozen {
        let view = self.view();
        let st = self.state.borrow();
        // The file's folders the rewrite reads from the file: their listed times as set here,
        // the copies' (not read in) from the shadow.
        let mut listed = st.listed.clone();
        for (&s, &t) in &st.copied {
            if !st.imported.contains(&s) {
                listed.insert(t, st.last.listed(s));
            }
        }
        Frozen {
            view,
            imported: st.imported.clone(),
            copied: st.copied.clone(),
            listed,
            identity: None,
        }
    }

    /// The folders at or below any of `tops` that hold a change over the file, and those on the way
    /// to them, each as the names that lead to it, parents first: all that the file lacks there,
    /// for whoever drops the layer to list again. `None` when there are more than `most`.
    pub fn changed_under(&self, tops: &[Vec<Vec<u8>>], most: usize) -> Option<Vec<Vec<Vec<u8>>>> {
        let st = self.state.borrow();
        let mut out = Vec::new();
        for &f in &st.imported {
            let Some(path) = st.w.folder_path(f) else {
                continue;
            };
            if tops.iter().any(|t| path.starts_with(t)) {
                if out.len() == most {
                    return None;
                }
                out.push(path);
            }
        }
        out.sort();
        Some(out)
    }

    /// Keep every change from now on by paths, to apply again over the file `freeze` writes.
    pub fn start_log(&self) {
        let mut st = self.state.borrow_mut();
        st.log = Some(Vec::new());
        st.log_bytes = 0;
    }

    /// The changes kept since `start_log`; keeping stops.
    pub fn take_log(&self) -> ChangeLog {
        let mut st = self.state.borrow_mut();
        st.log_bytes = 0;
        ChangeLog(st.log.take().unwrap_or_default())
    }

    /// Apply changes kept on another live layer, in order, by their paths.
    pub fn replay(&mut self, log: ChangeLog) {
        fn resolve(t: &TinyLive, at: &[Vec<u8>]) -> Option<FolderId> {
            let mut f = ROOT;
            for c in at {
                f = t.find(f, c)?.folder?;
            }
            Some(f)
        }
        for c in log.0 {
            match c {
                Logged::Folder {
                    at,
                    name,
                    modified,
                    extra,
                } => {
                    if let Some(p) = resolve(self, &at) {
                        let _ = self.put_folder_with(p, &name, modified, &extra);
                    }
                }
                Logged::Sync { at, listing } => {
                    if let Some(p) = resolve(self, &at) {
                        let l: Vec<ListedChild<'_>> = listing
                            .iter()
                            .map(|&(ref name, is_dir, size, modified, extra)| ListedChild {
                                name,
                                is_dir,
                                size,
                                modified,
                                extra,
                            })
                            .collect();
                        self.sync_children(p, &l);
                    }
                }
                Logged::Remove { at, name } => {
                    if let Some(p) = resolve(self, &at) {
                        self.remove(p, &name);
                    }
                }
                Logged::Listed { at, time } => {
                    if let Some(f) = resolve(self, &at) {
                        self.set_listed(f, time);
                    }
                }
                Logged::Mark(m) => {
                    self.set_mark(&m);
                }
            }
        }
    }

    /// Keep a change at folder `f` when keeping.
    fn log(&self, f: FolderId, make: impl FnOnce(Vec<Vec<u8>>) -> Logged) {
        let mut st = self.state.borrow_mut();
        if st.log.is_none() {
            return;
        }
        let Some(at) = self.path_of(&st, f) else {
            return;
        };
        st.keep(make(at));
    }

    /// Bytes the shadow holds, about.
    pub fn held_bytes(&self) -> usize {
        let st = self.state.borrow();
        let b = st.last.bytes();
        b.base.total()
            + b.changes()
            + b.listed
            + st.imported.len() * 16
            + st.copied.len() * 48
            + st.listed.len() * 32
            + st.log_bytes
    }

    /// Read in folder `f`'s children from the file, once.
    fn import(&self, st: &mut State, f: FolderId) {
        if !st.imported.insert(f) {
            return;
        }
        let Some(&t) = st.copied.get(&f) else {
            return;
        };
        if !st.w.exists(f) {
            return;
        }
        for (name, rec, folder) in self.tiny.children(t) {
            let extra = rec.extra();
            if rec.is_dir {
                if let Ok(id) = st.w.put_folder_with(f, &name, rec.modified, &extra) {
                    if let Some(k) = folder {
                        st.copied.insert(id, k);
                        st.shadow_of.insert(k, id);
                        let time = st.listed.remove(&k).unwrap_or_else(|| self.tiny.listed(k));
                        st.w.set_listed(id, time);
                    }
                }
            } else {
                let _ = st.w.put_file_with(f, &name, rec.size, rec.modified, &extra);
            }
        }
    }

    /// The copied folders among the children of `parent` that a change can take away: the one
    /// called `name`, or any for `None`.
    fn copies_in(
        &self,
        st: &State,
        parent: FolderId,
        name: Option<&[u8]>,
    ) -> Vec<(Vec<u8>, FolderId)> {
        let children = match name {
            Some(n) => Vec::from_iter(st.w.find(parent, n).map(|f| (n.to_vec(), f))),
            None => st.w.children(parent).unwrap_or_default(),
        };
        children
            .into_iter()
            .filter_map(|(name, f)| {
                let id = f.folder?;
                st.copied.contains_key(&id).then_some((name, id))
            })
            .collect()
    }

    /// After a change under `parent`: the copied folders it took away are gone.
    fn settle(&self, st: &mut State, parent: FolderId, before: Vec<(Vec<u8>, FolderId)>) {
        for (name, id) in before {
            if st.w.is_folder_at(id, parent, &name) {
                continue;
            }
            if let Some(t) = st.copied.remove(&id) {
                st.gone.insert(t);
                // Copies beneath it went with it.
                let (_, _, _, _, size) = self.tiny.folder(t);
                let beneath = t..t + size;
                let copies = st.shadow_of.range(beneath.clone());
                for (k, id) in copies.map(|(&k, &id)| (k, id)).collect::<Vec<_>>() {
                    st.shadow_of.remove(&k);
                    st.copied.remove(&id);
                }
                let times = st.listed.range(beneath).map(|(&k, _)| k);
                for k in times.collect::<Vec<_>>() {
                    st.listed.remove(&k);
                }
            }
        }
    }

    /// Apply `f` to the shadow's folder `parent`, read in first: a change to its child `name`,
    /// or to any of its children for `None`.
    fn changing<R>(
        &self,
        parent: FolderId,
        name: Option<&[u8]>,
        f: impl FnOnce(&mut Writer) -> R,
    ) -> R {
        let mut st = self.state.borrow_mut();
        let st = &mut *st;
        self.import(st, parent);
        let before = self.copies_in(st, parent, name);
        let r = f(&mut st.w);
        self.settle(st, parent, before);
        r
    }
}

impl TinyLive {
    /// Where folder ID `id` points, if it names a living folder.
    fn at(&self, st: &State, id: FolderId) -> Option<At> {
        if self.virt && id & VIRT != 0 {
            let t = id & !VIRT;
            if t as u64 >= self.tiny.folders() {
                return None;
            }
            if let Some(&s) = st.shadow_of.get(&t) {
                return st.w.exists(s).then_some(At::Shadow(s));
            }
            // Not copied: no folder above it was read in, unless one above it is gone.
            return (!self.under_gone(st, t)).then_some(At::File(t));
        }
        if !st.w.exists(id) {
            return None;
        }
        match st.copied.get(&id) {
            Some(&t) if self.virt && !st.imported.contains(&id) => Some(At::File(t)),
            _ => Some(At::Shadow(id)),
        }
    }

    /// Whether folder `t` of the file is in a subtree the shadow removed.
    fn under_gone(&self, st: &State, t: u32) -> bool {
        !st.gone.is_empty() && self.tiny.climb_finds(t, |t| st.gone.contains(&t))
    }

    /// The ID handed out for folder `t` of the file.
    fn id_of(&self, st: &State, t: u32) -> FolderId {
        st.shadow_of.get(&t).copied().unwrap_or(VIRT | t)
    }

    /// The shadow folder for folder ID `id`, reading in the folders above it as needed.
    fn shadow(&self, st: &mut State, id: FolderId) -> Option<FolderId> {
        match self.at(st, id)? {
            At::Shadow(s) => Some(s),
            At::File(t) => self.materialize(st, t),
        }
    }

    /// The shadow's copy of folder `t` of the file, made by reading in its parent.
    fn materialize(&self, st: &mut State, t: u32) -> Option<FolderId> {
        if let Some(&s) = st.shadow_of.get(&t) {
            return Some(s);
        }
        let parent = self.tiny.folder(t).2;
        if parent >= t {
            return None;
        }
        let p = self.materialize(st, parent)?;
        self.import(st, p);
        st.shadow_of.get(&t).copied()
    }

    /// Folder `t`'s children in the file, from the last lookup when it was the same folder.
    fn kids_of(&self, t: u32) -> Arc<Vec<Kid>> {
        let mut c = self.kids.borrow_mut();
        if let Some((k, v)) = &*c {
            if *k == t {
                return v.clone();
            }
        }
        let v = Arc::new(self.tiny.children(t));
        *c = Some((t, v.clone()));
        v
    }

    /// The path of the folder `id` names, from the root.
    fn path_of(&self, st: &State, id: FolderId) -> Option<Vec<Vec<u8>>> {
        match self.at(st, id)? {
            At::Shadow(s) => st.w.folder_path(s),
            At::File(t) => {
                let p = self.tiny.folder_path(t);
                if t == 0 {
                    return Some(Vec::new());
                }
                Some(
                    p.split(|&b| b == crate::fold::SEP)
                        .map(<[u8]>::to_vec)
                        .collect(),
                )
            }
        }
    }

    /// Whether `listing` is what folder `t` of the file holds, as `Writer::sync_children`
    /// compares a listing with a folder's children; with the IDs to answer then.
    fn same_listing(
        &self,
        st: &State,
        t: u32,
        listing: &[ListedChild<'_>],
    ) -> Option<Vec<Option<FolderId>>> {
        let kids = self.kids_of(t);
        let names: Vec<&[u8]> = kids.iter().map(|k| k.0.as_slice()).collect();
        let recs: Vec<(Rec, Option<u32>)> = kids.iter().map(|k| (k.1, k.2)).collect();
        let (same, folders) =
            super::compare::compare_kids(&names, &recs, self.tiny.attrs(), listing);
        same.then(|| {
            folders
                .into_iter()
                .map(|f| f.map(|f| self.id_of(st, f)))
                .collect()
        })
    }

    /// `changing` for any folder ID; `none` for a parent that does not exist.
    fn change_under<R>(
        &self,
        parent: FolderId,
        name: Option<&[u8]>,
        none: R,
        f: impl FnOnce(&mut Writer, FolderId) -> R,
    ) -> R {
        let p = {
            let mut st = self.state.borrow_mut();
            self.shadow(&mut st, parent)
        };
        match p {
            Some(p) => self.changing(p, name, |w| f(w, p)),
            None => none,
        }
    }
}

impl Target for TinyLive {
    fn find(&self, parent: FolderId, name: &[u8]) -> Option<Found> {
        let mut st = self.state.borrow_mut();
        match self.at(&st, parent)? {
            At::Shadow(s) => {
                self.import(&mut st, s);
                st.w.find(s, name)
            }
            At::File(t) => {
                let kids = self.kids_of(t);
                let (_, rec, folder) = &kids[place_in(&kids, name)?];
                Some(Found {
                    is_dir: rec.is_dir,
                    size: rec.size,
                    modified: rec.modified,
                    folder: folder.map(|f| self.id_of(&st, f)),
                    extra: rec.extra(),
                })
            }
        }
    }
    fn put_folder_with(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
        extra: &Attrs,
    ) -> Result<FolderId, ChangeError> {
        self.log(parent, |at| Logged::Folder {
            at,
            name: name.to_vec(),
            modified,
            extra: *extra,
        });
        let none = Err(ChangeError::NoParent);
        self.change_under(parent, Some(name), none, |w, p| {
            w.put_folder_with(p, name, modified, extra)
        })
    }
    fn sync_children(
        &mut self,
        parent: FolderId,
        listing: &[ListedChild<'_>],
    ) -> Vec<Option<FolderId>> {
        {
            let st = self.state.borrow();
            match self.at(&st, parent) {
                None => return vec![None; listing.len()],
                Some(At::File(t)) => {
                    if let Some(ids) = self.same_listing(&st, t, listing) {
                        return ids;
                    }
                }
                Some(At::Shadow(_)) => {}
            }
        }
        self.log(parent, |at| Logged::Sync {
            at,
            listing: listing
                .iter()
                .map(|c| (c.name.to_vec(), c.is_dir, c.size, c.modified, c.extra))
                .collect(),
        });
        self.change_under(parent, None, vec![None; listing.len()], |w, p| {
            w.sync_children(p, listing)
        })
    }
    fn remove(&mut self, parent: FolderId, name: &[u8]) -> Outcome {
        {
            let st = self.state.borrow();
            match self.at(&st, parent) {
                None => return Outcome::Unchanged,
                Some(At::File(t)) => {
                    if place_in(&self.kids_of(t), name).is_none() {
                        return Outcome::Unchanged;
                    }
                }
                Some(At::Shadow(_)) => {}
            }
        }
        self.log(parent, |at| Logged::Remove {
            at,
            name: name.to_vec(),
        });
        self.change_under(parent, Some(name), Outcome::Unchanged, |w, p| {
            w.remove(p, name)
        })
    }
    fn set_listed(&mut self, folder: FolderId, time: Option<i64>) {
        self.log(folder, |at| Logged::Listed { at, time });
        // As the shadow keeps it: a time it cannot keep is forgotten.
        let time = match super::build::listed_secs(time) {
            0 => None,
            t => Some(t as i64),
        };
        let mut st = self.state.borrow_mut();
        match self.at(&st, folder) {
            Some(At::File(t)) if !st.shadow_of.contains_key(&t) => {
                if self.tiny.listed(t) == time {
                    st.listed.remove(&t);
                } else {
                    st.listed.insert(t, time);
                }
            }
            Some(At::File(t)) => {
                let s = st.shadow_of[&t];
                st.w.set_listed(s, time)
            }
            Some(At::Shadow(s)) => st.w.set_listed(s, time),
            None => {}
        }
    }
    fn listed(&self, folder: FolderId) -> Option<i64> {
        let st = self.state.borrow();
        match self.at(&st, folder)? {
            At::File(t) => match st.shadow_of.get(&t) {
                Some(&s) => st.w.listed(s),
                None => st
                    .listed
                    .get(&t)
                    .copied()
                    .unwrap_or_else(|| self.tiny.listed(t)),
            },
            At::Shadow(s) => st.w.listed(s),
        }
    }
    /// The tiny file does not keep a full listing yet: none is kept, so a start under the tiny
    /// profile lists every share folder, as before listed times were saved.
    fn set_full_listing(&mut self, _full: Option<crate::FullListing>) {}
    fn full_listing(&self) -> Option<crate::FullListing> {
        None
    }
    fn restart_full_listing(&mut self, _full: crate::FullListing) -> bool {
        false
    }
    fn forget_listed_under(&mut self, _top: FolderId) {}
    /// What the layer holds is not saved until a new file is written, which keeps the times.
    fn publish_listed(&mut self) {}
    fn folder_epoch(&self) -> u64 {
        self.epoch + self.state.borrow().w.folder_epoch()
    }
    fn is_folder_at(&self, folder: FolderId, parent: FolderId, name: &[u8]) -> bool {
        let st = self.state.borrow();
        let (Some(f), Some(p)) = (self.at(&st, folder), self.at(&st, parent)) else {
            return false;
        };
        // The shadow's folder, or the file's when the shadow has no copy.
        let key = |a: At| match a {
            At::Shadow(s) => Ok(s),
            At::File(t) => st.shadow_of.get(&t).copied().ok_or(t),
        };
        match (key(f), key(p)) {
            (Ok(fs), Ok(ps)) => st.w.is_folder_at(fs, ps, name),
            (Err(c), pk) => {
                // Under a copy not read in yet, the file's children are its children.
                let t = match pk {
                    Err(t) => t,
                    Ok(ps) => match st.copied.get(&ps) {
                        Some(&t) if !st.imported.contains(&ps) => t,
                        _ => return false,
                    },
                };
                let (_, _, cp, cname, _) = self.tiny.folder(c);
                c != 0 && cp == t && self.tiny.name_bytes(cname) == name
            }
            (Ok(_), Err(_)) => false,
        }
    }
    fn set_mark(&mut self, mark: &[u8]) -> Outcome {
        let mut st = self.state.borrow_mut();
        st.keep(Logged::Mark(mark.to_vec()));
        st.w.set_mark(mark)
    }
}

/// The file and the changes over it at one moment (`TinyLive::freeze`).
pub struct Frozen {
    pub(super) view: Arc<TinyView>,
    pub(super) imported: HashSet<FolderId>,
    pub(super) copied: HashMap<FolderId, u32>,
    pub(super) listed: BTreeMap<u32, Option<i64>>,
    /// The identity the new file is written with; the file's own when `None`.
    pub(super) identity: Option<Vec<u8>>,
}

impl Frozen {
    /// Write the new file with this identity (`Tiny::identity`): the settings it now holds
    /// the index under, after a change of them was caught up into the layer.
    pub fn set_identity(&mut self, identity: Vec<u8>) {
        self.identity = Some(identity);
    }

    /// Write the tiny file of the index the file and the changes make as `dir/name`,
    /// replacing any file there, holding about `grant` bytes: the file a fresh write of that
    /// index gives, without the index held whole.
    pub fn write(
        &self,
        source: u64,
        dir: &Path,
        name: &str,
        grant: usize,
    ) -> io::Result<TinyWritten> {
        super::rewrite::write(self, source, Some((dir, name)), grant, None).map(|(w, _)| w)
    }

    /// As `write`, giving up with an error soon after `stop` is set.
    pub fn write_until(
        &self,
        source: u64,
        dir: &Path,
        name: &str,
        grant: usize,
        stop: &std::sync::atomic::AtomicBool,
    ) -> io::Result<TinyWritten> {
        super::rewrite::write(self, source, Some((dir, name)), grant, Some(stop)).map(|(w, _)| w)
    }

    /// As `write`, in memory: for tests.
    #[doc(hidden)]
    pub fn write_to_vec(&self, source: u64) -> io::Result<Vec<u8>> {
        super::rewrite::write(self, source, None, usize::MAX, None)
            .map(|(_, v)| v.expect("in memory"))
    }

    /// The view the file is written from.
    pub fn view(&self) -> &Arc<TinyView> {
        &self.view
    }
}

/// What searches read: the file with the rows the shadow answers for hidden, and the shadow.
pub struct TinyView {
    pub(super) tiny: Arc<Tiny>,
    pub(super) snap: Arc<Snapshot>,
    /// Sorted and apart.
    pub(super) hidden: Vec<(u64, u64)>,
    /// Folders of the file that are gone, with everything beneath them, and those whose
    /// children the shadow answers for, both ascending.
    pub(super) gone: Vec<u32>,
    pub(super) taken: Vec<u32>,
}

/// A row of a live search: from the file, or from the shadow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiveRow {
    Tiny(u64),
    Shadow(Hit),
}

/// A live search's answer.
#[derive(Clone, Debug, Default)]
pub struct LiveHits {
    pub total: Option<u64>,
    pub rows: Vec<LiveRow>,
}

impl TinyView {
    pub fn tiny(&self) -> &Arc<Tiny> {
        &self.tiny
    }

    /// The shadow's snapshot: the changes since the file.
    pub fn shadow(&self) -> &Arc<Snapshot> {
        &self.snap
    }

    /// The entries of the index the file and the changes make.
    pub fn rows(&self) -> u64 {
        let hidden: u64 = self.hidden.iter().map(|&(lo, hi)| hi - lo).sum();
        self.tiny.rows().saturating_sub(hidden) + self.snap.rows()
    }

    /// Whether nothing changed since the file was written.
    pub fn unchanged(&self) -> bool {
        self.hidden.is_empty() && self.snap.rows() == 0
    }

    /// The folder of the file at `components`, unless it is gone.
    pub(super) fn tiny_folder(&self, components: &[&[u8]]) -> Option<u32> {
        let t = self.tiny.folder_by_path(components)?;
        (!self.is_gone(t)).then_some(t)
    }

    /// Whether folder `f` of the file, or one above it, is gone.
    pub(super) fn is_gone(&self, f: u32) -> bool {
        !self.gone.is_empty()
            && self
                .tiny
                .climb_finds(f, |f| self.gone.binary_search(&f).is_ok())
    }

    /// Whether the index the file and the changes make has a folder at `components`.
    pub fn has_folder(&self, components: &[&[u8]]) -> bool {
        self.tiny_folder(components).is_some() || self.snap.folder_by_path(components).is_some()
    }

    /// The shadow's answer to `q` (whose `scope` is ignored) in the folder at `scope`, empty
    /// when it does not have the folder, and that folder's number in the file, `None` when the
    /// file does not have it. Refuses what the definition refuses, for the file too: the query
    /// first, then a folder that neither has.
    fn ask_shadow(
        &self,
        q: &RowQuery<'_>,
        scope: Option<&[&[u8]]>,
    ) -> Result<(RowHits, Option<Option<u32>>), QueryError> {
        let ask = |q: &RowQuery<'_>| self.snap.query_own_sizes(q, &RowOptions::default());
        let mut q = *q;
        q.scope = None;
        let Some(path) = scope else {
            return Ok((ask(&q)?, Some(None)));
        };
        let mut check = q;
        check.limit = 0;
        check.want_total = false;
        ask(&check)?;
        let in_file = self.tiny_folder(path);
        q.scope = self.snap.folder_by_path(path);
        let hits = match (q.scope, in_file) {
            (Some(_), _) => ask(&q)?,
            (None, Some(_)) => RowHits::default(),
            (None, None) => return Err(QueryError::UnknownScope),
        };
        Ok((hits, in_file.map(Some)))
    }

    /// The entries matching `q` (whose `scope` is ignored) in the folder at `scope`, as
    /// `Snapshot::query` answers on the index the file and the changes make.
    pub fn query(&self, q: &RowQuery<'_>, scope: Option<&[&[u8]]>) -> Result<LiveHits, QueryError> {
        self.query_planned(q, scope, TinyPlan::Auto)
    }

    #[doc(hidden)]
    pub fn query_planned(
        &self,
        q: &RowQuery<'_>,
        scope: Option<&[&[u8]]>,
        plan: TinyPlan,
    ) -> Result<LiveHits, QueryError> {
        let want = q.offset.saturating_add(q.limit);
        let mut sq = *q;
        sq.offset = 0;
        sq.limit = want;
        sq.want_total = true;
        let (shadow, ts) = self.ask_shadow(&sq, scope)?;
        let m = shadow.total.unwrap_or(0);
        let srows = shadow.rows;
        let a = q.offset.saturating_sub(m.min(q.offset as u64) as usize);
        let mut tq = *q;
        tq.offset = a;
        tq.limit = want - a;
        let tiny = match ts {
            Some(f) => {
                tq.scope = f;
                self.tiny.query_hiding(&tq, plan, &self.hidden)?
            }
            None => {
                // Refused as the file would refuse it, with no rows.
                tq.scope = None;
                tq.limit = 0;
                let mut h = self.tiny.query_hiding(&tq, plan, &self.hidden)?;
                h.total = q.want_total.then_some(0);
                h.rows.clear();
                h
            }
        };
        let total = q.want_total.then(|| tiny.total.unwrap_or(0) + m);
        if srows.is_empty() {
            let rows = tiny
                .rows
                .into_iter()
                .skip(q.offset - a)
                .take(q.limit)
                .map(LiveRow::Tiny)
                .collect();
            return Ok(LiveHits { total, rows });
        }
        let keys = |rows: &[u64]| -> Vec<Key> {
            let entries = self.tiny.entries(rows);
            entries.into_iter().map(Key::of_tiny).collect()
        };
        let skeys: Vec<Key> = srows
            .iter()
            .map(|&h| Key::of_shadow(&self.snap, h))
            .collect();
        let before = |x: &Key, y: &Key| x.cmp(y, q.order.key, q.order.descending).is_lt();
        // The next row of the shadow and of the file. Before a file's window that starts at
        // `a` > 0 go the shadow's rows before its first, all of them in hand.
        let (mut i, mut j) = (0, 0);
        if let (true, [first, ..]) = (a > 0, &tiny.rows[..]) {
            let first = &keys(&[*first])[0];
            j = skeys.iter().take_while(|s| before(s, first)).count();
        }
        let skip = if a == 0 { q.offset } else { q.offset - (a + j) };
        let end = skip.saturating_add(q.limit);
        let mut rows: Vec<LiveRow> = Vec::new();
        while rows.len() < end {
            let rest = &tiny.rows[i..];
            if rest.is_empty() {
                rows.extend(srows[j..].iter().map(|&h| LiveRow::Shadow(h)));
                break;
            }
            if j == srows.len() {
                rows.extend(rest.iter().map(|&t| LiveRow::Tiny(t)));
                break;
            }
            // A stretch of the file's rows at a time, so that the keys of all of a long list
            // are never held at once; one that ends before the shadow's next row goes whole.
            let stretch = &rest[..rest.len().min(MERGE)];
            if rest.len() > MERGE && before(&keys(&stretch[MERGE - 1..])[0], &skeys[j]) {
                rows.extend(stretch.iter().map(|&t| LiveRow::Tiny(t)));
                i += MERGE;
                continue;
            }
            for (&t, key) in stretch.iter().zip(keys(stretch)) {
                while j < srows.len() && !before(&key, &skeys[j]) {
                    rows.push(LiveRow::Shadow(srows[j]));
                    j += 1;
                }
                rows.push(LiveRow::Tiny(t));
            }
            i += stretch.len();
        }
        let rows = rows.into_iter().skip(skip).take(q.limit).collect();
        Ok(LiveHits { total, rows })
    }

    /// `Tiny::quick_count` over the file and the changes.
    pub fn quick_count(
        &self,
        q: &RowQuery<'_>,
        scope: Option<&[&[u8]]>,
    ) -> Result<TinyCount, QueryError> {
        let mut sq = *q;
        sq.offset = 0;
        sq.limit = 0;
        sq.want_total = true;
        let (shadow, ts) = self.ask_shadow(&sq, scope)?;
        let m = shadow.total.unwrap_or(0);
        let mut tq = *q;
        let Some(f) = ts else {
            tq.scope = None;
            self.tiny.quick_count_hiding(&tq, &self.hidden)?;
            return Ok(TinyCount::Exact(m));
        };
        tq.scope = f;
        Ok(match self.tiny.quick_count_hiding(&tq, &self.hidden)? {
            TinyCount::Exact(n) => TinyCount::Exact(n + m),
            TinyCount::AtMost(n) => TinyCount::AtMost(n + m),
        })
    }

    /// The entries of these rows, in the same order. A shadow entry's `parent` is `u32::MAX`.
    pub fn entries(&self, rows: &[LiveRow]) -> Vec<TinyEntry> {
        let ts: Vec<u64> = rows
            .iter()
            .filter_map(|r| match r {
                LiveRow::Tiny(t) => Some(*t),
                LiveRow::Shadow(_) => None,
            })
            .collect();
        let mut te = self.tiny.entries(&ts).into_iter();
        rows.iter()
            .filter_map(|r| match *r {
                LiveRow::Tiny(_) => te.next(),
                LiveRow::Shadow(h) => {
                    let e = self.snap.entry(h)?;
                    let path = self.snap.path(h)?.iter().map(|n| n.to_vec()).collect();
                    Some(TinyEntry {
                        path,
                        parent: u32::MAX,
                        is_dir: e.is_dir,
                        size: e.size,
                        modified: e.modified,
                        extra: e.extra,
                    })
                }
            })
            .collect()
    }
}

/// How many of the file's rows a merge with the changes compares at a time. Few in tests, so
/// that short lists take several.
const MERGE: usize = if cfg!(test) { 3 } else { 512 };

/// What an order compares of an entry.
struct Key {
    path: Vec<Vec<u8>>,
    is_dir: bool,
    size: u64,
    modified: i64,
    extra: Attrs,
}

impl Key {
    fn of_tiny(e: TinyEntry) -> Key {
        Key {
            path: e.path,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
            extra: e.extra,
        }
    }

    fn of_shadow(s: &Snapshot, h: Hit) -> Key {
        let e = s.entry(h);
        let path = s
            .path(h)
            .map(|p| p.iter().map(|n| n.to_vec()).collect())
            .unwrap_or_default();
        let (is_dir, size, modified, extra) = e.map_or((false, 0, 0, Attrs::default()), |e| {
            (e.is_dir, e.size, e.modified, e.extra)
        });
        Key {
            path,
            is_dir,
            size,
            modified,
            extra,
        }
    }

    fn name(&self) -> &[u8] {
        self.path.last().map_or(&[], Vec::as_slice)
    }

    fn stored(&self, a: Attr) -> u64 {
        Rec {
            name: 0,
            parent: 0,
            size: self.size,
            modified: self.modified,
            is_dir: self.is_dir,
            flags: self.extra.flags,
            created: self.extra.created,
            accessed: self.extra.accessed,
            owner: self.extra.owner,
        }
        .stored(a)
    }

    /// Tree order: the parents' paths, then the names.
    fn tree(&self, o: &Key) -> Ordering {
        let (a, b) = (&self.path, &o.path);
        let (pa, pb) = (
            &a[..a.len().saturating_sub(1)],
            &b[..b.len().saturating_sub(1)],
        );
        for (x, y) in pa.iter().zip(pb) {
            match cmp_folded(x, y) {
                Ordering::Equal => {}
                c => return c,
            }
        }
        pa.len()
            .cmp(&pb.len())
            .then_with(|| cmp_folded(self.name(), o.name()))
    }

    fn cmp(&self, o: &Key, key: SortKey, descending: bool) -> Ordering {
        let rev = |c: Ordering| if descending { c.reverse() } else { c };
        let c = match key {
            SortKey::Tree => return rev(self.tree(o)),
            SortKey::Name => cmp_folded(self.name(), o.name()),
            SortKey::Attr(a) => self.stored(a).cmp(&o.stored(a)),
            SortKey::Label(labels) => {
                let (a, b) = (self.name(), o.name());
                cmp_labels(labels.of_name(self.is_dir, a), labels.of_name(o.is_dir, b))
            }
            SortKey::Flags => {
                let flags = |k: &Key| k.extra.flags & Attrs::FLAG_BITS;
                flags(self).cmp(&flags(o))
            }
        };
        rev(c).then_with(|| self.tree(o))
    }
}
