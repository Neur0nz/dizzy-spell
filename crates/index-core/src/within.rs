//! Folder chains: the folders that lie beneath folders with certain words in their names, in
//! order along the path. What a query's `docs\report` asks of the folders above an entry.
//!
//! A chain is a list of words. A folder completes a chain when its path, from the top down to
//! and including itself, holds folders whose names contain the words, in that order; the
//! folders need not be next to one another. Taking each word at the first folder down the path
//! that contains it is enough to decide: whatever folder a later match uses, the first one leaves
//! at least as much path for the words after it. So each folder's progress along a chain is its
//! parent's, plus one when its own name contains the next word, and one pass over the folders,
//! parents first, decides them all.
//!
//! A chain of whole names (`in:projects\app`) asks more: each word is a folder's whole name,
//! and the folders are next to one another, each the parent of the next. Its progress is the
//! longest start of the chain that the path ends with, worked out as a string search does
//! (Knuth, Morris and Pratt): a folder whose name is not the next word falls back to the longest
//! shorter start that still fits. Two words are the same name or have no name in common (a
//! word's other names, `Chain::also`, keep this: they are a class), so the fall-backs come
//! from comparing the words. Once a folder completes the chain, its subtree
//! does too.
//!
//! The folders that complete a chain are whole subtrees: a folder's subfolders complete it
//! whenever it does. `FolderSet` holds them as one bit per folder ID, for testing a row's folder,
//! and as the roots of those subtrees (`anchors`), for applying them as scopes.

use crate::base::ROOT;
use crate::chunks::IdSet;
use crate::tree::{FolderId, NONE};
use crate::view::View;
use std::sync::Arc;

/// The folders that complete every one of a query's folder chains (see the module), for one
/// snapshot: built by `Snapshot::folder_set_of`, and meaningful only for queries of that snapshot.
/// An entry lies beneath the chains when its folder is in the set.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FolderSet {
    /// The folder IDs. Shared, so that a copy is cheap.
    ids: Arc<IdSet>,
    /// The folders of the set whose parent is not in it, in ID order: the set is their
    /// subtrees, which do not overlap.
    anchors: Arc<[FolderId]>,
    /// How many folders the set holds.
    len: u64,
    /// Whether the set is exactly the subtrees of its anchors, as every set of chains is.
    /// A difference of sets (`minus`) is not: its anchors only cover it, and a row's folder
    /// must still be tested.
    subtrees: bool,
    /// A test of each row by its folder and its name, beyond its folder being in the set
    /// (`with_rows`): what a `path:` pattern asks of the whole path.
    rows: Option<RowMatch>,
}

/// A test of a row by its folder's ID and its name's bytes (`FolderSet::with_rows`). Two are
/// equal only when they are the same test.
#[derive(Clone)]
pub struct RowMatch(Arc<RowFn>);

type RowFn = dyn Fn(FolderId, &[u8]) -> bool + Send + Sync;

impl RowMatch {
    pub fn new(f: impl Fn(FolderId, &[u8]) -> bool + Send + Sync + 'static) -> RowMatch {
        RowMatch(Arc::new(f))
    }
}

impl std::fmt::Debug for RowMatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RowMatch")
    }
}

impl PartialEq for RowMatch {
    fn eq(&self, other: &RowMatch) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for RowMatch {}

impl FolderSet {
    /// Whether folder `f` is in the set.
    #[inline]
    pub fn contains(&self, f: FolderId) -> bool {
        self.ids.contains(f)
    }

    /// Whether a row in `folder` named `name` passes: its folder is in the set, and the
    /// set's row test (`with_rows`), if any, holds.
    #[inline]
    pub fn admits(&self, folder: FolderId, name: &[u8]) -> bool {
        self.contains(folder) && self.rows.as_ref().is_none_or(|m| (m.0)(folder, name))
    }

    /// Whether rows are tested by their names as well as their folders (`with_rows`): then
    /// `contains` alone is not the answer, and the set cannot be tested once per folder.
    #[inline]
    pub fn tests_rows(&self) -> bool {
        self.rows.is_some()
    }

    /// The set of the folders whose bits `bits` sets (one per folder ID; `parent` gives each
    /// ID's parent, `NONE` for a free one), each tested alone: not whole subtrees. Its anchors
    /// are the topmost of them, those with no ancestor in the set, so that their subtrees,
    /// which queries visit, do not overlap.
    pub fn of_folders(bits: Vec<u64>, parent: &[FolderId]) -> FolderSet {
        let set = IdSet(bits);
        // Whether each folder has an ancestor in the set, worked out up each chain once.
        const UNSEEN: u8 = 2;
        let mut below = vec![UNSEEN; parent.len()];
        let mut chain: Vec<usize> = Vec::new();
        for f in 0..parent.len() {
            let mut at = f;
            while below[at] == UNSEEN {
                chain.push(at);
                let p = parent[at];
                if p == NONE || p as usize >= parent.len() {
                    below[at] = 0;
                    chain.pop();
                    break;
                }
                at = p as usize;
            }
            while let Some(c) = chain.pop() {
                let p = parent[c] as usize;
                below[c] = (below[p] == 1 || set.contains(p as FolderId)) as u8;
            }
        }
        let anchors: Vec<FolderId> = (0..parent.len() as FolderId)
            .filter(|&f| set.contains(f) && below[f as usize] == 0)
            .collect();
        FolderSet {
            len: set.count(),
            ids: set.into(),
            anchors: anchors.into(),
            subtrees: false,
            rows: None,
        }
    }

    /// This set, with rows tested by `m` as well (`admits`).
    pub fn with_rows(mut self, m: RowMatch) -> FolderSet {
        self.subtrees = false;
        self.rows = Some(m);
        self
    }

    /// The folders in both sets, with the row test of whichever has one (both may not).
    pub fn and(&self, other: &FolderSet) -> FolderSet {
        assert!(
            !(self.tests_rows() && other.tests_rows()),
            "at most one set tests rows"
        );
        let ids = self.ids_where(other, |w, o| w & o);
        let len = ids.count();
        let anchors = if len == 0 {
            Arc::from([])
        } else if self.len <= other.len {
            self.anchors.clone()
        } else {
            other.anchors.clone()
        };
        FolderSet {
            ids: ids.into(),
            anchors,
            len,
            subtrees: false,
            rows: self.rows.clone().or_else(|| other.rows.clone()),
        }
    }

    /// The folders whose subtrees make up the set, in ID order; for a set that is not whole
    /// subtrees (`subtrees`), folders whose subtrees cover it.
    pub fn anchors(&self) -> &[FolderId] {
        &self.anchors
    }

    /// Whether the set is exactly the subtrees of its anchors, so that one anchor can stand
    /// for it as a scope.
    pub fn subtrees(&self) -> bool {
        self.subtrees
    }

    /// The folders of this set that are not in `other`. Not whole subtrees in general (a
    /// folder of `other` may lie beneath one of this set's), so the anchors are this set's,
    /// which cover it.
    pub fn minus(&self, other: &FolderSet) -> FolderSet {
        let ids = self.ids_where(other, |w, o| w & !o);
        let len = ids.count();
        FolderSet {
            ids: ids.into(),
            anchors: if len == 0 {
                Arc::from([])
            } else {
                self.anchors.clone()
            },
            len,
            subtrees: self.subtrees && other.is_empty(),
            rows: self.rows.clone(),
        }
    }

    /// Each word of this set's IDs combined with `other`'s at the same place by `f`.
    fn ids_where(&self, other: &FolderSet, f: impl Fn(u64, u64) -> u64) -> IdSet {
        let theirs = other.ids.0.iter().copied().chain(std::iter::repeat(0));
        IdSet(
            self.ids
                .0
                .iter()
                .zip(theirs)
                .map(|(&w, o)| f(w, o))
                .collect(),
        )
    }

    /// How many folders the set holds.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// One chain of folder words, as `Snapshot::folder_set_of` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chain<'a> {
    /// The words, from the top down.
    pub words: &'a [&'a [u8]],
    /// Whether each word is a folder's whole name and the folders are next to one another,
    /// each the parent of the next (`in:projects\app`). Otherwise each word is in a folder's
    /// name, with any folders between (`projects\app\x`).
    pub whole: bool,
    /// Other names a word stands for, by the word's place in `words`: a folder whose name is
    /// one of them counts as matching that word too. What a Windows folder's shown name
    /// (`Downloads` shown as `הורדות`) asks of the name it has on disk. Usually empty. In a
    /// chain of whole names, two words must still stand for the same names or for none in
    /// common (see the module), so a word's other names are a whole class of names that
    /// stand for one another.
    pub also: &'a [(usize, &'a [u8])],
}

/// A chain as `build` takes it: per word, the IDs of the names it matches, and whether the
/// chain is of whole names next to one another (`Chain::whole`).
pub(crate) struct ChainNames {
    pub(crate) words: Vec<IdSet>,
    pub(crate) whole: bool,
}

/// The set for `chains`. A folder is in the set when it completes every chain. With no chain,
/// every folder but the root completes them all.
pub(crate) fn build(view: &View<'_>, chains: &[ChainNames]) -> FolderSet {
    // A word no name matches leaves no folder to complete its chain: no pass needed.
    if !can_match(chains) {
        return FolderSet::default();
    }
    build_in(&Folders::read(view), chains)
}

/// Whether every word of `chains` matches some name: else no folder completes them.
pub(crate) fn can_match(chains: &[ChainNames]) -> bool {
    !chains.iter().any(|c| c.words.iter().any(IdSet::is_empty))
}

/// The directory read once, in ID order: parent and name per ID, `NONE` for a free ID. Read
/// once for several sets of the same snapshot (`build_in`).
pub(crate) struct Folders {
    pub(crate) parent: Vec<FolderId>,
    pub(crate) name: Vec<u32>,
}

impl Folders {
    pub(crate) fn read(view: &View<'_>) -> Folders {
        let mut parent: Vec<FolderId> = Vec::new();
        let mut name: Vec<u32> = Vec::new();
        for e in view.tree.dir.entries() {
            let live = e.exists();
            parent.push(if live { e.parent } else { NONE });
            name.push(if live { e.name } else { NONE });
        }
        Folders { parent, name }
    }
}

/// `build` with the directory already read.
pub(crate) fn build_in(dir: &Folders, chains: &[ChainNames]) -> FolderSet {
    if !can_match(chains) {
        return FolderSet::default();
    }
    let (parent, name) = (&dir.parent, &dir.name);
    let ids = parent.len();
    let exists = |id: usize| id == ROOT as usize || parent[id] != NONE;
    let mut set = IdSet::with_ids(ids);
    set.extend((0..ids as FolderId).filter(|&id| id != ROOT && exists(id as usize)));
    const UNKNOWN: u16 = u16::MAX;
    let mut stack: Vec<usize> = Vec::new();
    let mut progress = vec![UNKNOWN; ids];
    for chain in chains {
        let ChainNames {
            words: chain,
            whole,
        } = chain;
        let words = chain.len().min(UNKNOWN as usize - 1) as u16;
        // Whole names: where to fall back to after matching `k + 1` words, as in a string
        // search's failure function.
        let mut back = vec![0u16; words as usize];
        if *whole {
            let mut k = 0usize;
            for i in 1..words as usize {
                while k > 0 && chain[i] != chain[k] {
                    k = back[k - 1] as usize;
                }
                if chain[i] == chain[k] {
                    k += 1;
                }
                back[i] = k as u16;
            }
        }
        progress.fill(UNKNOWN);
        for id in 0..ids {
            if progress[id] != UNKNOWN {
                continue;
            }
            // Up to the first folder already decided, then down again, parents first.
            let mut at = id;
            let mut known = 0;
            loop {
                stack.push(at);
                let p = parent[at] as usize;
                if parent[at] == NONE || p >= ids {
                    // The top, a free ID, or a parent that does not exist: nothing above it.
                    break;
                }
                if progress[p] != UNKNOWN {
                    known = progress[p];
                    break;
                }
                at = p;
            }
            while let Some(f) = stack.pop() {
                let n = name[f];
                if known < words && *whole {
                    // The longest start of the chain the path ends with; none at a free name.
                    let mut k = known;
                    loop {
                        if n != NONE && chain[k as usize].contains(n) {
                            k += 1;
                            break;
                        }
                        if k == 0 {
                            break;
                        }
                        k = back[k as usize - 1];
                    }
                    known = k;
                } else if known < words && n != NONE && chain[known as usize].contains(n) {
                    known += 1;
                }
                progress[f] = known;
            }
        }
        for (id, &p) in progress.iter().enumerate() {
            if p != words {
                set.remove(id as FolderId);
            }
        }
    }
    let anchors: Arc<[FolderId]> = set
        .iter()
        .filter(|&id| !set.contains(parent[id as usize]))
        .collect();
    FolderSet {
        len: set.count(),
        ids: set.into(),
        anchors,
        subtrees: true,
        rows: None,
    }
}
