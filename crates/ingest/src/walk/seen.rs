//! What the index holds already: which folders to skip, and what a listing is compared with.

use super::pool::Job;
use crate::apply::Sink;
use crate::list::Child;
use crate::path::components;
use index_core::ListedChild;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;

/// What the index held when a catch-up began, for its walk to compare each listing with as it
/// lists, on its own threads: a folder whose listing changes nothing is not kept, nor sent
/// (`Walked` keeps only its child folders' entries), so a walk over a tree that did not change
/// holds and sends little. Only for a walk sent to an index that holds what the baseline
/// holds, with no change applied since.
pub trait Baseline: Sync + Send {
    /// The baseline's number for the folder at `components` below the root, if it holds one.
    fn folder(&self, components: &[&[u8]]) -> Option<u32>;
    /// A `Compare` for one of the walk's threads, which may keep what it read for the next
    /// folders it compares.
    fn comparer(&self) -> Box<dyn Compare + '_>;
}

/// Compares listings with a `Baseline`, on one thread.
pub trait Compare {
    /// Whether listing folder `f` again, as `listing`, with `kept` as its time listed, would
    /// change nothing (`Target::sync_children`, then `Target::set_listed`); and for each entry
    /// of `listing` that is a folder, the baseline's number of the child folder of that name,
    /// whatever its time: sending the parent's listing keeps that folder and what it holds.
    fn compare(
        &mut self,
        f: u32,
        listing: &[ListedChild<'_>],
        kept: Option<i64>,
    ) -> (bool, Vec<Option<u32>>);
}

/// How one walk keeps the index's record of share folders listed (`Writer::set_listed`), and,
/// when it has an index to ask, skips the ones that did not change.
///
/// A folder's modified time moves when an entry is added to it, removed from it or renamed in
/// it, and its parent's listing gives that time for free. So a folder whose time is the one it
/// had when it was last listed, and which then held no folders, still holds what that listing
/// found: listing it again would change nothing. On a share most folders are such leaves (73%
/// of folders on the measured tree), and each listing costs 3 to 4 round trips.
///
/// The time kept is the one the folder had when it was listed, never one that only its
/// parent's listing reported: the index's folder times come from parent listings, so the index
/// can hold a new time for a folder whose own listing never happened or failed. Each listing
/// of a folder carries the time to keep with it (or none, which forgets), and the writer keeps
/// it by folder ID when it applies that listing, so the time and what the listing found arrive
/// together. The index saves the times with its state, so the catch-up after a restart skips
/// too (`Watcher::catch_up_skipping`), while the last full listing is recent.
///
/// Skipping also assumes the index holds what that listing found, which stops being true once
/// the folder leaves the index: a listing of its parent no longer has it, or its root is gone.
/// It can come back with the same time (renamed back, or restored by a copy that keeps times)
/// and must then be listed. Kept by folder ID, that is structural: a folder that leaves the
/// index takes its time with it, and one that comes back is a new folder with none. A folder
/// whose listing fails is forgotten too. Forgetting is always safe: it only means listing
/// again.
///
/// Times are whole seconds, so a change in the same second as a listing, but after it, leaves
/// the time as listed. A time within `SETTLE` seconds of when the listing began, by this
/// machine's clock, is therefore not kept; that holds unless the server's clock runs more than
/// `SETTLE` seconds behind this machine's. Two cases escape the rule, which is why a full walk
/// must still come now and then: a file changed in place (its size, date and attributes in the
/// index go stale; the names stay right), and a tool that resets a folder's time after
/// changing it.
pub(crate) struct Seen<'a> {
    /// The index to ask which folders did not change; `None` lists every folder.
    pub index: Option<&'a (dyn Sink + Sync)>,
    /// What to compare each listing with, to leave out the folders that did not change.
    pub baseline: Option<&'a dyn Baseline>,
    /// Folders not gone into, whose contents the index keeps: the shares that are walked apart
    /// from the root around them.
    pub apart: &'a [PathBuf],
    /// When the walk began (Unix seconds, this machine's clock): before any of its listings.
    pub(super) began: i64,
    pub skipped: AtomicU64,
}

/// See `Seen`.
pub(crate) const SETTLE: i64 = 2;

impl Seen<'_> {
    pub fn new(index: Option<&(dyn Sink + Sync)>) -> Seen<'_> {
        Seen {
            index,
            baseline: None,
            apart: &[],
            began: oskit::now(),
            skipped: AtomicU64::new(0),
        }
    }
}

/// The time to keep for a folder listed now: its own time, read before the listing, when it
/// is on a share (`modified`), was not changed within `SETTLE` seconds of `began` (this
/// machine's clock, read before that), and holds no folder the walk goes into. `None` forgets.
pub(crate) fn to_keep(modified: Option<i64>, began: i64, children: &[Child]) -> Option<i64> {
    modified
        .filter(|&m| m < began - SETTLE)
        .filter(|_| !children.iter().any(|c| c.descend))
}

/// For each job of `batch`, whether the index says its folder did not change since listed:
/// the time it keeps as listed is the job's `modified` (from its parent's listing, `None` when
/// not on a share). Only the folders on a share are asked about.
pub(super) fn ask_unchanged(
    index: &dyn Sink,
    batch: &[Job],
    modified: &[Option<i64>],
) -> Vec<bool> {
    let at: Vec<usize> = (0..batch.len())
        .filter(|&i| modified[i].is_some())
        .collect();
    let mut out = vec![false; batch.len()];
    if at.is_empty() {
        return out;
    }
    let asks = at
        .iter()
        .filter_map(|&i| Some((components(&batch[i].path), modified[i]?)))
        .collect();
    let got = crate::apply::unchanged(index, asks);
    for (k, &i) in at.iter().enumerate() {
        out[i] = got.get(k) == Some(&true);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::{At, Meta};

    fn child(name: &str, descend: bool) -> Child {
        Child {
            name: name.into(),
            meta: Meta {
                is_dir: true,
                size: 0,
                modified: 0,
                extra: index_core::Attrs::default(),
            },
            descend,
            at: At::default(),
        }
    }

    /// A folder listed now keeps its own time only when it is on a share, was not changed
    /// within `SETTLE` of the listing, and holds no folder the walk goes into.
    #[test]
    fn a_listing_keeps_the_time_of_settled_leaves_only() {
        let leaf = [child("f", false)];
        assert_eq!(to_keep(Some(5), 100, &leaf), Some(5));
        assert_eq!(to_keep(Some(5), 100, &[]), Some(5));
        assert_eq!(to_keep(None, 100, &leaf), None, "not on a share");
        assert_eq!(
            to_keep(Some(98), 100, &leaf),
            None,
            "changed as it was listed"
        );
        assert_eq!(to_keep(Some(97), 100, &leaf), Some(97));
        assert_eq!(
            to_keep(Some(5), 100, &[child("f", false), child("d", true)]),
            None
        );
    }
}
