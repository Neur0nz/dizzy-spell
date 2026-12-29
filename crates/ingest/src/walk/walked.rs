//! What a walk found.

use crate::list::Meta;
use index_core::{AttrSet, Attrs, Base, BuildError, BuildOptions, EntryInput, Snapshot, NO_PARENT};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

/// One entry found.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rec {
    /// The number of the folder it is in.
    pub(super) folder: u32,
    pub(super) name_at: usize,
    pub(super) name_len: u32,
    pub(super) is_dir: bool,
    pub(super) size: u64,
    pub(super) modified: i64,
}

/// The optional attributes of each entry, by its position: one vector per attribute wanted,
/// and none for the others, so an attribute that is off costs nothing while walking.
#[derive(Debug, Default)]
pub(super) struct Extras {
    wanted: AttrSet,
    created: Vec<i64>,
    accessed: Vec<i64>,
    owner: Vec<u32>,
    flags: Vec<u8>,
}

impl Extras {
    pub(super) fn new(wanted: AttrSet) -> Extras {
        Extras {
            wanted,
            ..Extras::default()
        }
    }

    /// Keep the wanted values of the next entry.
    pub(super) fn push(&mut self, a: &Attrs) {
        let w = self.wanted;
        if w.contains(AttrSet::CREATED) {
            self.created.push(a.created);
        }
        if w.contains(AttrSet::ACCESSED) {
            self.accessed.push(a.accessed);
        }
        if w.contains(AttrSet::OWNER) {
            self.owner.push(a.owner);
        }
        if w.flag_bits() != 0 {
            self.flags.push(a.flags);
        }
    }

    pub(super) fn append(&mut self, other: &Extras) {
        self.created.extend_from_slice(&other.created);
        self.accessed.extend_from_slice(&other.accessed);
        self.owner.extend_from_slice(&other.owner);
        self.flags.extend_from_slice(&other.flags);
    }

    /// Entry `i`'s values; unknown for an attribute not wanted.
    pub(super) fn get(&self, i: usize) -> Attrs {
        let d = Attrs::default();
        Attrs {
            created: self.created.get(i).copied().unwrap_or(d.created),
            accessed: self.accessed.get(i).copied().unwrap_or(d.accessed),
            owner: self.owner.get(i).copied().unwrap_or(d.owner),
            flags: self.flags.get(i).copied().unwrap_or(d.flags),
        }
    }

    /// Values kept, over every attribute.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.created.len() + self.accessed.len() + self.owner.len() + self.flags.len()
    }
}

/// One folder the walk went into, or one above a root.
#[derive(Clone, Debug)]
pub(crate) struct Folder {
    /// The position of its own entry; `u32::MAX` for the base's root.
    pub entry: u32,
    pub modified: i64,
    /// Where its children are in the entries, when it was listed.
    pub children: Option<Range<u32>>,
    /// When listed: the time to keep as listed (`Seen`), `None` to forget.
    pub kept: Option<i64>,
    /// Its listing failed: what the index keeps as listed is forgotten.
    pub unreadable: bool,
    /// Its listing is what the walk's `Baseline` holds: not sent, and its children are not
    /// kept, besides the folders the walk went into.
    pub same: bool,
}

impl Folder {
    /// The same folder, its entry at `entry`, as one that was not listed.
    pub(super) fn bare(&self, entry: u32) -> Folder {
        Folder {
            entry,
            modified: self.modified,
            children: None,
            kept: None,
            unreadable: false,
            same: false,
        }
    }
}

/// Everything a walk found. Build a base from it, send it to a running writer as changes, or
/// hand it to the watcher, which watches the folders it lists.
pub struct Walked {
    pub(super) names: Vec<u8>,
    pub(super) recs: Vec<Rec>,
    pub(super) extras: Extras,
    pub(crate) folders: Vec<Folder>,
    pub(crate) roots: Vec<PathBuf>,
    /// Roots that could not be reached (a share that is offline): not walked, and not gone, so
    /// what the index holds for them stays.
    pub(crate) unreachable_roots: Vec<PathBuf>,
    /// Roots that are not there, or no longer folders: what the index holds for them goes.
    pub(crate) gone_roots: Vec<PathBuf>,
    pub(super) unreadable: u64,
    pub(super) cut_short: u64,
    pub(super) skipped: u64,
    pub(super) same: u64,
}

pub(crate) const NONE: u32 = u32::MAX;

impl Walked {
    /// Entries found.
    pub fn entries(&self) -> usize {
        self.recs.len()
    }

    /// Folders that could not be listed in full, for whatever reason: for lack of permission,
    /// because their share could not be reached, or because they went away. Their entries are
    /// there; their contents are not, and sending the walk leaves what the index holds for
    /// them.
    pub fn unreadable(&self) -> u64 {
        self.unreadable
    }

    /// Of the `unreadable` folders, those that failed for another reason than lack of
    /// permission or having gone away: a share out of reach or dropped mid-listing, a read
    /// error. Their contents are still there, only not read now, so a walk with any is not a
    /// whole picture of the roots: an index built from it alone would lose them.
    pub fn cut_short(&self) -> u64 {
        self.cut_short
    }

    /// Share folders not listed because they had not changed since the watcher last listed
    /// them (`Watcher::walk_skipping_unchanged`, share rescans). Their entries are there and
    /// their contents are not: sending the walk keeps what the index holds for them, but an
    /// index built from it alone would lose it, as with `cut_short`. Always 0 for `walk`,
    /// `Watcher::walk` and the staged walks.
    pub fn skipped_unchanged(&self) -> u64 {
        self.skipped
    }

    /// Folders listed whose listing was what the walk's `Baseline` holds: their children are
    /// not kept, and sending the walk leaves them as the index has them.
    pub fn same_as_baseline(&self) -> u64 {
        self.same
    }

    /// Folders the walk met: listed, cut short, unreadable or skipped, and those above the
    /// roots.
    pub fn folders(&self) -> usize {
        self.folders.len()
    }

    /// The roots, normalised.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Roots that could not be reached, such as a share that is offline. They were not
    /// walked, and sending the walk leaves what the index holds for them.
    pub fn unreachable_roots(&self) -> &[PathBuf] {
        &self.unreachable_roots
    }

    pub(crate) fn name(&self, i: u32) -> &[u8] {
        let r = &self.recs[i as usize];
        &self.names[r.name_at..r.name_at + r.name_len as usize]
    }

    /// The input for `Base::build`. Entries borrow their names from the walk.
    pub fn inputs(&self) -> Vec<EntryInput<'_>> {
        self.recs
            .iter()
            .map(|r| EntryInput {
                parent: match self.folders[r.folder as usize].entry {
                    NONE => NO_PARENT,
                    e => e,
                },
                name: &self.names[r.name_at..r.name_at + r.name_len as usize],
                is_dir: r.is_dir,
                size: r.size,
                modified: r.modified,
            })
            .collect()
    }

    /// The optional attributes of each entry, parallel to `inputs`; empty when the walk read
    /// none (`wanted` is empty), so a walk without attributes allocates nothing for them.
    pub fn extra(&self) -> Vec<Attrs> {
        if self.extras.wanted.is_empty() {
            return Vec::new();
        }
        (0..self.recs.len()).map(|i| self.extras.get(i)).collect()
    }

    /// Build a base from the walk. The base keeps the attributes the walk read (`wanted`),
    /// whatever `opt.attrs` says: a base keeping one the walk did not read would hold it as
    /// unknown for every entry.
    pub fn build(&self, opt: &BuildOptions) -> Result<Base, BuildError> {
        let opt = with_attrs(opt, self.extras.wanted);
        if opt.attrs.is_empty() {
            Base::build(&self.inputs(), &opt)
        } else {
            Base::build_attrs(&self.inputs(), &self.extra(), &opt)
        }
    }

    /// `build`, as the first snapshot of an index: with the times of the share folders the
    /// walk listed kept as listed (`Snapshot::set_listed`), so that the first rescan of a
    /// watcher attached to a writer started from it skips what did not change (`walk::Seen`).
    pub fn snapshot(&self, opt: &BuildOptions) -> Result<Snapshot, BuildError> {
        let mut s = Snapshot::new(Arc::new(self.build(opt)?));
        for (n, f) in self.folders.iter().enumerate() {
            let Some(t) = f.kept.filter(|_| f.children.is_some()) else {
                continue;
            };
            if let Some(id) = s.folder_by_path(&self.names_to(n)) {
                s.set_listed(id, Some(t));
            }
        }
        Ok(s)
    }

    /// The number of the folder holding folder `f`'s own entry; none for the base's root.
    pub(crate) fn parent_folder(&self, f: usize) -> Option<u32> {
        let e = self.folders[f].entry;
        (e != NONE).then(|| self.recs[e as usize].folder)
    }

    /// The names from the base's root down to folder `f`.
    pub(crate) fn names_to(&self, f: usize) -> Vec<&[u8]> {
        let mut names = Vec::new();
        let mut at = f;
        while let Some(above) = self.parent_folder(at) {
            names.push(self.name(self.folders[at].entry));
            at = above as usize;
        }
        names.reverse();
        names
    }

    /// The optional attributes the walk read (`IndexSettings::attributes`).
    pub fn wanted(&self) -> AttrSet {
        self.extras.wanted
    }

    /// The optional attributes of entry `i`, numbered as in `inputs`. Those not `wanted` are
    /// unknown.
    pub fn attrs(&self, i: usize) -> Attrs {
        self.extras.get(i)
    }

    /// One listed child: its name and what the index keeps of it.
    pub(crate) fn child(&self, i: u32) -> (&[u8], Meta) {
        let r = &self.recs[i as usize];
        let meta = Meta {
            is_dir: r.is_dir,
            size: r.size,
            modified: r.modified,
            extra: self.extras.get(i as usize),
        };
        (self.name(i), meta)
    }
}

/// `opt`, keeping the attributes `wanted`.
pub(super) fn with_attrs(opt: &BuildOptions, wanted: AttrSet) -> BuildOptions {
    let mut opt = *opt;
    opt.attrs = wanted;
    opt
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Attributes;
    use crate::walk::testing::walk_with;

    #[test]
    fn attributes_that_are_off_keep_nothing() {
        let d = testkit::TempDir::new();
        std::fs::create_dir_all(d.path().join("a/b")).unwrap();
        std::fs::write(d.path().join("a/b/f"), b"1").unwrap();
        std::fs::write(d.path().join(".g"), b"1").unwrap();

        let off = walk_with(d.path(), Attributes::default());
        let always = Attributes::default().set();
        assert_eq!(off.wanted(), always);
        assert_eq!(off.extras.len(), off.extras.flags.len());
        assert_eq!(off.extras.flags.is_empty(), always.is_empty());
        assert!((0..off.entries()).all(|i| off.attrs(i) == Attrs::default()));

        let flags = walk_with(
            d.path(),
            Attributes {
                flags: true,
                ..Attributes::default()
            },
        );
        assert_eq!(flags.wanted(), AttrSet::FLAGS.union(always));
        assert_eq!(flags.extras.flags.len(), flags.entries());
        assert_eq!(flags.extras.len(), flags.entries());

        let all = Attributes {
            created: true,
            accessed: true,
            flags: true,
            owner: true,
        };
        let on = walk_with(d.path(), all);
        let per_entry = if cfg!(windows) { 3 } else { 4 };
        assert_eq!(on.extras.len(), per_entry * on.entries());
    }
}
