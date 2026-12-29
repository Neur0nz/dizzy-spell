//! Turning listings into writer items, and sending them.
//!
//! One listed folder is one item: it finds the folder by its names (creating missing folders on
//! the way), puts every listed child, and removes every child the listing does not have. So an
//! item says "this folder holds exactly this", which is right however often it is applied and
//! whatever was applied before it. Items go parent-first, so a folder's item finds the folder
//! its parent's item created.

use crate::list::{Child, Meta};
use crate::walk::{Walked, NONE};
use index_core::{Attrs, Change, Feed, FolderId, ListedChild, SendError, Target, Writer, ROOT};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Find the folder at `comps`, creating it and the folders above it when missing. The last
/// folder is put with its own `modified` and `extra`, so listing a folder again keeps (or
/// updates) its own values rather than resetting them; folders created above it get 0 and
/// unknown values until their own parent is listed.
pub(crate) fn ensure(
    w: &mut dyn Target,
    comps: &[impl AsRef<[u8]>],
    modified: i64,
    extra: &Attrs,
) -> Option<FolderId> {
    let mut f = ROOT;
    for (i, c) in comps.iter().enumerate() {
        let c = c.as_ref();
        let last = i + 1 == comps.len();
        if let Some(x) = w.find(f, c) {
            // The last one is put only to change it: putting a folder as it is changes
            // nothing, but the tiny profile's live layer reads in the folder holding it.
            if let Some(g) = x
                .folder
                .filter(|_| !last || (x.modified == modified && x.extra == *extra))
            {
                f = g;
                continue;
            }
        }
        f = if last {
            w.put_folder_with(f, c, modified, extra)
        } else {
            w.put_folder(f, c, 0)
        }
        .ok()?;
    }
    Some(f)
}

/// Make folder `id` hold exactly `children`, each with what the index keeps of it: its
/// optional attribute values too, so that listing a folder again keeps them rather than
/// resetting them to unknown. A refused change (a name the index cannot hold) leaves that
/// child out. Returns the folder ID of each child that is a folder (`Writer::sync_children`).
pub(crate) fn apply_children<'a>(
    w: &mut dyn Target,
    id: FolderId,
    children: impl Iterator<Item = (&'a [u8], Meta)>,
) -> Vec<Option<FolderId>> {
    let listing: Vec<ListedChild<'_>> = children
        .map(|(name, m)| ListedChild {
            name,
            is_dir: m.is_dir,
            size: m.size,
            modified: m.modified,
            extra: m.extra,
        })
        .collect();
    w.sync_children(id, &listing)
}

/// Remove the entry at `comps`, if it is there.
pub(crate) fn remove_at(w: &mut dyn Target, comps: &[Vec<u8>]) {
    let Some((name, above)) = comps.split_last() else {
        return;
    };
    let mut f = ROOT;
    for c in above {
        match w.find(f, c).and_then(|x| x.folder) {
            Some(g) => f = g,
            None => return,
        }
    }
    w.remove(f, name);
}

/// One folder's listing, owned, for the watcher.
pub(crate) struct Listing {
    pub comps: Vec<Vec<u8>>,
    /// The folder's own modified time and attributes.
    pub modified: i64,
    pub extra: Attrs,
    pub children: Vec<Child>,
    /// The time to keep as listed (`walk::Seen`); `None` forgets.
    pub kept: Option<i64>,
}

impl Listing {
    pub fn apply(&self, w: &mut dyn Target) {
        if let Some(id) = ensure(w, &self.comps, self.modified, &self.extra) {
            apply_children(
                w,
                id,
                self.children
                    .iter()
                    .map(|c| (c.name.as_encoded_bytes(), c.meta)),
            );
            w.set_listed(id, self.kept);
        }
    }
}

/// Forget the time kept as listed for the folder at `comps`, if it is there: its listing
/// failed (`walk::Seen`).
pub(crate) fn forget_listed(w: &mut dyn Target, comps: &[Vec<u8>]) {
    if let Some(id) = resolve(w, comps) {
        w.set_listed(id, None);
    }
}

/// As `forget_listed`, for the folder and all beneath it: what changed there is not known.
pub(crate) fn forget_listed_under(w: &mut dyn Target, comps: &[Vec<u8>]) {
    if let Some(id) = resolve(w, comps) {
        w.forget_listed_under(id);
    }
}

/// The folder at `comps`, in the writer's working state.
fn resolve(w: &dyn Target, comps: &[Vec<u8>]) -> Option<FolderId> {
    let mut f = ROOT;
    for c in comps {
        f = w.find(f, c)?.folder?;
    }
    Some(f)
}

/// How long a walk waits for the index to answer `unchanged` before it lists every folder it
/// asked about. The writer answers between batches; a merge of a large index holds it for
/// seconds.
pub(crate) const ASK_WAIT: Duration = Duration::from_secs(30);

/// For each folder at `comps` with its time from its parent's listing, whether the index keeps
/// that time as when the folder was last listed (`walk::Seen`): it did not change since, and
/// listing it again would find what the index holds. Asked of the writer behind `index`, after
/// everything sent before. A writer that has ended, or does not answer within `ASK_WAIT`,
/// answers no for each: listing is always safe.
pub(crate) fn unchanged(index: &dyn Sink, asks: Vec<(Vec<Vec<u8>>, i64)>) -> Vec<bool> {
    let n = asks.len();
    if n == 0 {
        return Vec::new();
    }
    let asks = Arc::new(asks);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let sent = send_retry(index, || {
        let (asks, tx) = (asks.clone(), tx.clone());
        Box::new(move |w: &mut dyn Target| {
            let _ = tx.send(answer(w, &asks));
        })
    });
    drop(tx);
    match sent {
        Ok(()) => rx.recv_timeout(ASK_WAIT).unwrap_or_else(|_| vec![false; n]),
        Err(Closed) => vec![false; n],
    }
}

fn answer(w: &dyn Target, asks: &[(Vec<Vec<u8>>, i64)]) -> Vec<bool> {
    // The folders of one batch are mostly siblings: each parent is found once.
    let mut parents: HashMap<&[Vec<u8>], Option<FolderId>> = HashMap::new();
    asks.iter()
        .map(|(comps, modified)| {
            let Some((name, above)) = comps.split_last() else {
                return false;
            };
            let parent = *parents.entry(above).or_insert_with(|| resolve(w, above));
            parent
                .and_then(|p| w.find(p, name)?.folder)
                .is_some_and(|f| w.listed(f) == Some(*modified))
        })
        .collect()
}

/// A walk being sent, and the folder IDs its items have learned so far.
pub(crate) struct Sending {
    walked: Arc<Walked>,
    /// The writer's `folder_epoch` when the IDs were learned, and for each walk folder its
    /// folder ID, once the item of the folder above it has put it (`NONE` before). IDs learned
    /// under another epoch are dropped: a restarted writer gives the same IDs to other folders,
    /// and a rename moves folders to other paths. Only the writer thread's items touch it.
    ids: Mutex<(u64, Vec<FolderId>)>,
    /// For each entry of the walk that is a folder it went into, that folder's number; `NONE`
    /// for the others.
    folder_at: Vec<u32>,
}

impl Sending {
    pub(crate) fn new(walked: Arc<Walked>) -> Sending {
        let mut folder_at = vec![NONE; walked.entries()];
        for (f, folder) in walked.folders.iter().enumerate() {
            if let Some(at) = folder_at.get_mut(folder.entry as usize) {
                *at = f as u32;
            }
        }
        Sending {
            ids: Mutex::new((u64::MAX, vec![NONE; walked.folders.len()])),
            walked,
            folder_at,
        }
    }

    /// Apply the walk's folder `f`: its listing when it was listed, else only make sure it
    /// exists. Its ID comes from its parent's item when that item put it, in the same folder
    /// epoch, and it still names this folder under the parent's ID (that item put its own
    /// modified time and attribute values too); otherwise it is found by its path from the
    /// root, and put with its own values.
    pub(crate) fn apply_folder(&self, w: &mut dyn Target, f: usize) {
        let walked = &*self.walked;
        let folder = &walked.folders[f];
        let mut guard = self.ids.lock().unwrap_or_else(|e| e.into_inner());
        let (epoch, ids) = &mut *guard;
        if *epoch != w.folder_epoch() {
            ids.fill(NONE);
            *epoch = w.folder_epoch();
        }
        let known = walked.parent_folder(f).and_then(|p| {
            let (id, parent) = (ids[f], ids[p as usize]);
            (id != NONE && parent != NONE && w.is_folder_at(id, parent, walked.name(folder.entry)))
                .then_some(id)
        });
        let id = match known {
            Some(id) => id,
            None => {
                let comps = walked.names_to(f);
                // The base's root (no entry) has no values of its own; `ensure` puts nothing
                // for it.
                let extra = walked.attrs(folder.entry as usize);
                match ensure(w, &comps, folder.modified, &extra) {
                    Some(id) => id,
                    None => return,
                }
            }
        };
        ids[f] = id;
        if folder.children.is_some() || folder.unreadable {
            w.set_listed(id, folder.kept);
        }
        if let Some(r) = folder.children.clone() {
            let put = apply_children(w, id, r.clone().map(|i| walked.child(i)));
            for (i, got) in r.zip(put) {
                let g = self.folder_at[i as usize];
                if g != NONE {
                    ids[g as usize] = got.unwrap_or(NONE);
                }
            }
        }
    }
}

/// Where items go. A `Feed` in the app; tests apply items to a writer directly.
pub trait Sink {
    fn send(&self, item: Change) -> Result<(), SendError>;
}

impl<T: Sink + ?Sized> Sink for &T {
    fn send(&self, item: Change) -> Result<(), SendError> {
        (**self).send(item)
    }
}

impl<T: Sink + ?Sized> Sink for Arc<T> {
    fn send(&self, item: Change) -> Result<(), SendError> {
        (**self).send(item)
    }
}

impl<T: Sink + ?Sized> Sink for Box<T> {
    fn send(&self, item: Change) -> Result<(), SendError> {
        (**self).send(item)
    }
}

impl Sink for Feed {
    fn send(&self, item: Change) -> Result<(), SendError> {
        Feed::send(self, Box::new(move |w: &mut Writer| item(w)))
    }
}

/// The writer thread has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closed;

impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the writer thread has ended")
    }
}

impl std::error::Error for Closed {}

/// Send an item, waiting while the queue is full. A full queue drops the item it refused, so
/// the item is made again for each try.
pub(crate) fn send_retry(sink: &dyn Sink, make: impl Fn() -> Change) -> Result<(), Closed> {
    let mut wait = Duration::from_micros(200);
    loop {
        match sink.send(make()) {
            Ok(()) => return Ok(()),
            Err(SendError::Closed) => return Err(Closed),
            Err(SendError::Full) => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(50));
            }
        }
    }
}

/// Send a whole walk: one item per folder, parent-first.
pub(crate) fn send_walk(sink: &dyn Sink, walked: &Arc<Walked>) -> Result<(), Closed> {
    let sending = Arc::new(Sending::new(walked.clone()));
    // Folder 0 is the base's root; it has a listing only when `/` was walked.
    for (f, folder) in walked.folders.iter().enumerate() {
        // As the index holds it already (`walk::Baseline`).
        if folder.same {
            continue;
        }
        send_retry(sink, || {
            let s = sending.clone();
            Box::new(move |w: &mut dyn Target| s.apply_folder(w, f))
        })?;
    }
    for root in &walked.gone_roots {
        let comps = crate::path::components(root);
        send_retry(sink, move || {
            let comps = comps.clone();
            Box::new(move |w: &mut dyn Target| remove_at(w, &comps))
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes each item and drops it unapplied, as a writer that ends with items queued does.
    struct Dropping;

    impl Sink for Dropping {
        fn send(&self, _item: Change) -> Result<(), SendError> {
            Ok(())
        }
    }

    struct Ended;

    impl Sink for Ended {
        fn send(&self, _item: Change) -> Result<(), SendError> {
            Err(SendError::Closed)
        }
    }

    /// An index that cannot answer says no for every folder, at once: listing is always safe.
    #[test]
    fn an_index_that_cannot_answer_lists_everything() {
        let asks = || {
            vec![
                (vec![b"s".to_vec(), b"a".to_vec()], 5),
                (vec![b"b".to_vec()], 6),
            ]
        };
        let t = std::time::Instant::now();
        assert_eq!(unchanged(&Dropping, asks()), vec![false, false]);
        assert_eq!(unchanged(&Ended, asks()), vec![false, false]);
        assert!(
            t.elapsed() < ASK_WAIT / 2,
            "no wait for an item that is gone"
        );
        assert!(unchanged(&Ended, Vec::new()).is_empty());
    }
}
