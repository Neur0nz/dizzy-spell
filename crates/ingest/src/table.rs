//! Folders listed from their drive's own table of files, once that was read whole (`mft`, by
//! the helper that `admin` starts), rather than each by opening it.
//!
//! The walk stays as it is: it starts from the same roots, applies the same rules and hands on
//! the same children. Only where a folder's entries come from changes, folder by folder
//! (`list::list_at`). One the table does not have is listed as usual, and so is everything
//! found through it: a folder the person may not open, one of a driver that makes up what is in
//! it, a root on another file system.
//!
//! What another computer found on a share comes as such a table too (`shared`). That one is taken
//! from a file which anyone who may write on the share can change, so a name in it must be one,
//! and a folder it does not have is looked at before it is listed.

use crate::list::{flags_of_attributes, At, EntryMeta, ListEntry};
use crate::path::system_time;
use index_core::Attrs;
use mft::{Table, Within};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// What was read of the drives a walk's roots are on: where each root is. Nothing by default.
#[derive(Clone, Debug, Default)]
pub struct Tables(Arc<HashMap<PathBuf, InTable>>);

impl Tables {
    /// `table` holds what is below each of `roots`, under the number beside it.
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn of(tables: impl IntoIterator<Item = (Table, Vec<(PathBuf, u32)>)>) -> Tables {
        let mut all = HashMap::new();
        for (table, roots) in tables {
            let table = Arc::new(table);
            for (root, folder) in roots {
                let table = table.clone();
                let shared = false;
                all.insert(
                    root,
                    InTable {
                        table,
                        folder,
                        shared,
                    },
                );
            }
        }
        Tables(Arc::new(all))
    }

    /// `table` came from another computer and holds, under 0, a folder in which `root` is at
    /// `below`. `None` when it does not have that.
    pub(crate) fn shared(table: Table, root: &Path, below: &Path) -> Option<Tables> {
        let mut at = InTable {
            table: Arc::new(table),
            folder: 0,
            shared: true,
        };
        for name in below {
            let entries = at.read_dir(Path::new(""))?;
            at = entries.into_iter().find(|e| e.name == name)?.below?;
        }
        at.is_there()
            .then(|| Tables(Arc::new(HashMap::from([(root.to_path_buf(), at)]))))
    }

    /// These and `others`.
    pub(crate) fn with(self, others: Tables) -> Tables {
        let mut all = Arc::unwrap_or_clone(self.0);
        all.extend(Arc::unwrap_or_clone(others.0));
        Tables(Arc::new(all))
    }

    pub(crate) fn at(&self, root: &Path) -> At {
        At::table(self.0.get(root).cloned())
    }
}

/// A folder's place in a table.
#[derive(Clone, Debug)]
pub(crate) struct InTable {
    table: Arc<Table>,
    folder: u32,
    /// The table is another computer's.
    shared: bool,
}

/// The time of an entry whose file system gives none, in another computer's table.
pub(crate) const NO_TIME: u64 = u64::MAX;

impl InTable {
    /// Whether another computer made the listings.
    pub fn is_shared(&self) -> bool {
        self.shared
    }

    /// Whether the folder's listing is still to be taken.
    pub fn is_there(&self) -> bool {
        self.table.has(self.folder)
    }

    /// The entries of the folder, whose path `dir` is: `None` if it is to be listed as usual,
    /// as one is that was listed from here before.
    pub fn read_dir(&self, dir: &Path) -> Option<Vec<Entry>> {
        let dir: Arc<Path> = Arc::from(dir);
        let entry = |e: io::Result<mft::Entry>| {
            let e = e.ok()?;
            let folder = e.folder.filter(|&n| self.table.has(n));
            let name = name(e.name)?;
            if self.shared && !only_a_name(&name) {
                return None;
            }
            // One that the other computer could not vouch for may be a cloud service's, which
            // only its attributes now tell.
            let lacks = self.shared && e.folder.is_some() && folder.is_none();
            Some(Entry {
                name,
                dir: dir.clone(),
                meta: Meta {
                    attributes: e.attributes,
                    link: e.link,
                    len: e.size,
                    allocated: e.size,
                    file: e.file,
                    created: e.created,
                    accessed: e.accessed,
                    modified: e.modified,
                },
                ask: e.ask || lacks,
                closed: e.closed,
                below: folder.map(|folder| InTable {
                    table: self.table.clone(),
                    folder,
                    shared: self.shared,
                }),
            })
        };
        self.table.take(self.folder)?.map(entry).collect()
    }
}

/// Whether `n` names an entry of a folder and nothing else: joined to the folder's path, it
/// leads nowhere but into it.
fn only_a_name(n: &OsStr) -> bool {
    let mut parts = Path::new(n).components();
    let one = matches!((parts.next(), parts.next()), (Some(Component::Normal(c)), None) if c == n);
    let b = n.as_encoded_bytes();
    one && !b.contains(&0) && !(cfg!(windows) && b.iter().any(|c| br"/\:".contains(c)))
}

/// The Windows attributes that say what the index keeps of an entry (`flags_of_attributes`).
pub(crate) fn attributes_of(is_dir: bool, flags: u8) -> u32 {
    [
        (is_dir, DIRECTORY),
        (flags & Attrs::READONLY != 0, 0x1),
        (flags & Attrs::HIDDEN != 0, 0x2),
        (flags & Attrs::SYSTEM != 0, 0x4),
        (flags & Attrs::ONLINE != 0, 0x1000),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .fold(0, |all, (_, bit)| all | bit)
}

fn name(n: mft::Name) -> Option<OsString> {
    match n {
        mft::Name::Text(s) => Some(s.into()),
        #[cfg(windows)]
        mft::Name::Wide(w) => Some(std::os::windows::ffi::OsStringExt::from_wide(&w)),
        #[cfg(not(windows))]
        mft::Name::Wide(_) => None,
    }
}

pub(crate) struct Entry {
    pub(crate) name: OsString,
    dir: Arc<Path>,
    pub(crate) meta: Meta,
    pub(crate) ask: bool,
    closed: Option<Within>,
    below: Option<InTable>,
}

impl ListEntry for Entry {
    type Meta = Meta;
    fn file_name(&self) -> OsString {
        self.name.clone()
    }
    fn path(&self) -> PathBuf {
        self.dir.join(&self.name)
    }
    fn metadata(&self) -> io::Result<Meta> {
        if self.ask {
            return Meta::now(&self.path());
        }
        Ok(self.meta)
    }
    fn in_table(&self) -> Option<InTable> {
        self.below.clone()
    }
    fn closed(&self) -> Option<Within> {
        self.closed
    }
}

const DIRECTORY: u32 = 0x10;

/// What the table says of an entry: what a listing says.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Meta {
    attributes: u32,
    link: bool,
    /// What it takes instead, in a table read for that (`mft::Want::Space`), as `allocated`.
    len: u64,
    allocated: u64,
    file: Option<u64>,
    /// In 100 ns since 1601.
    created: u64,
    accessed: u64,
    modified: u64,
}

impl Meta {
    /// What a listing says now of the entry at `path`.
    fn now(path: &Path) -> io::Result<Meta> {
        #[cfg(windows)]
        let m = crate::find::one(path)?;
        #[cfg(not(windows))]
        let m = std::fs::symlink_metadata(path)?;
        let t = |t: io::Result<SystemTime>| t.map_or(0, crate::path::intervals);
        Ok(Meta {
            attributes: if m.is_dir() {
                m.attributes() | DIRECTORY
            } else {
                m.attributes()
            },
            link: m.is_symlink(),
            len: m.len(),
            allocated: m.allocated(),
            file: None,
            created: t(m.created()),
            accessed: t(m.accessed()),
            modified: t(m.modified()),
        })
    }
}

fn known(t: u64) -> io::Result<SystemTime> {
    if t == NO_TIME {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(system_time(t))
}

impl EntryMeta for Meta {
    fn is_dir(&self) -> bool {
        !self.link && self.attributes & DIRECTORY != 0
    }
    fn is_symlink(&self) -> bool {
        self.link
    }
    fn len(&self) -> u64 {
        self.len
    }
    fn modified(&self) -> io::Result<SystemTime> {
        Ok(system_time(self.modified))
    }
    fn created(&self) -> io::Result<SystemTime> {
        known(self.created)
    }
    fn accessed(&self) -> io::Result<SystemTime> {
        known(self.accessed)
    }
    fn owner(&self) -> u32 {
        Attrs::UNKNOWN_OWNER
    }
    fn flags(&self, _: &[u8]) -> u8 {
        flags_of_attributes(self.attributes)
    }
    fn attributes(&self) -> u32 {
        self.attributes
    }
    fn allocated(&self) -> u64 {
        self.allocated
    }
    /// Within the one drive that is measured.
    fn linked(&self) -> Option<(u64, u64)> {
        Some((0, self.file?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::intervals;
    use crate::walk::{walk, WalkOptions, Walked};
    use crate::IndexSettings;
    use std::collections::BTreeMap;
    use std::fs;

    /// The table that a drive with only `root` in it would give, but for what `change` makes of
    /// each folder's listing: `None` leaves it out, with all below it.
    fn table(root: &Path, change: &dyn Fn(&Path, &mut Vec<mft::Entry>) -> Option<()>) -> Table {
        let mut t = Table::default();
        let (mut todo, mut next) = (vec![(0, root.to_path_buf())], 1);
        while let Some((n, dir)) = todo.pop() {
            let mut entries = Vec::new();
            for e in fs::read_dir(&dir).unwrap() {
                let e = e.unwrap();
                let m = e.metadata().unwrap();
                let time = |t: io::Result<SystemTime>| t.map_or(0, intervals);
                entries.push(mft::Entry {
                    name: mft::Name::Text(e.file_name().into_string().unwrap()),
                    attributes: if m.is_dir() { DIRECTORY } else { 0 },
                    link: m.is_symlink(),
                    ask: false,
                    size: if m.is_dir() { 0 } else { m.len() },
                    modified: time(m.modified()),
                    created: time(m.created()),
                    accessed: time(m.accessed()),
                    folder: None,
                    file: None,
                    closed: None,
                });
            }
            if change(&dir, &mut entries).is_none() {
                continue;
            }
            for e in entries.iter_mut().filter(|e| e.attributes & DIRECTORY != 0) {
                let mft::Name::Text(name) = &e.name else {
                    unreachable!()
                };
                todo.push((next, dir.join(name)));
                e.folder = Some(next);
                next += 1;
            }
            t.add(mft::chunk_of(mft::Want::Times, &[(n, entries)]))
                .unwrap();
        }
        t
    }

    fn sample() -> (testkit::TempDir, PathBuf) {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for dir in ["a/b/c", "a/.hidden", "node_modules/x", "empty", "шалом/é"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (i, f) in ["a/1", "a/b/2", "a/b/c/3", "node_modules/x/4", "шалом/é/5"]
            .iter()
            .enumerate()
        {
            fs::write(root.join(f), vec![b'x'; i + 1]).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();
        (d, root)
    }

    fn walked(root: &Path, table: Option<Table>) -> Walked {
        let opt = WalkOptions {
            settings: IndexSettings {
                skip_names: vec!["node_modules".into()],
                ..IndexSettings::default()
            },
            tables: Tables::of(table.map(|t| (t, vec![(root.to_path_buf(), 0)]))),
            ..WalkOptions::default()
        };
        walk(&[root.to_path_buf()], &opt).unwrap()
    }

    /// The entries below `root` by their paths there: whether each is a folder, its size and
    /// time.
    fn entries(root: &Path, w: &Walked) -> BTreeMap<String, (bool, u64, i64)> {
        let all = w.inputs();
        let path = |mut i: usize| {
            let mut p = String::new();
            loop {
                p = format!("/{}{p}", String::from_utf8_lossy(all[i].name));
                match all[i].parent {
                    index_core::NO_PARENT => return p,
                    up => i = up as usize,
                }
            }
        };
        let names = crate::path::components(root);
        let names: Vec<_> = names.iter().map(|n| String::from_utf8_lossy(n)).collect();
        let root = format!("/{}/", names.join("/"));
        (0..all.len())
            .filter_map(|i| {
                let at = path(i).strip_prefix(&root)?.to_string();
                Some((at, (all[i].is_dir, all[i].size, all[i].modified)))
            })
            .collect()
    }

    #[test]
    fn a_walk_from_a_table_finds_what_a_walk_finds() {
        let (_d, root) = sample();
        let mut want = entries(&root, &walked(&root, None));
        assert!(want.contains_key("a/b/c/3") && !want.contains_key("node_modules"));
        let t = table(&root, &|_, _| Some(()));
        // Made since: a walk that opened the folder would find it.
        fs::write(root.join("a/b/new"), b"").unwrap();
        let mut got = entries(&root, &walked(&root, Some(t)));
        // Nor did the folder's own time move, for the listing of the one above.
        for all in [&mut got, &mut want] {
            all.get_mut("a/b").unwrap().2 = 0;
        }
        assert_eq!(got, want);
    }

    #[test]
    fn a_folder_the_table_lacks_is_listed_with_all_below_it() {
        let (_d, root) = sample();
        let b = root.join("a/b");
        let t = table(&root, &|dir, _| (dir != b).then_some(()));
        fs::write(root.join("a/b/c/new"), b"").unwrap();
        fs::write(root.join("a/new"), b"").unwrap();
        let got = entries(&root, &walked(&root, Some(t)));
        assert!(!got.contains_key("a/new"));
        for there in ["a/b/2", "a/b/c/3", "a/b/c/new"] {
            assert!(got.contains_key(there), "{there}");
        }
    }

    #[test]
    fn what_the_table_is_not_sure_of_is_asked_of_the_disk() {
        let (_d, root) = sample();
        fs::write(root.join("a/gone"), b"").unwrap();
        let t = table(&root, &|_, entries| {
            for e in entries {
                (e.ask, e.size) = (true, 77);
            }
            Some(())
        });
        fs::remove_file(root.join("a/gone")).unwrap();
        let got = entries(&root, &walked(&root, Some(t)));
        assert!(!got.contains_key("a/gone"));
        assert_eq!(got, entries(&root, &walked(&root, None)));
    }

    #[test]
    fn a_folder_listed_from_a_table_before_is_listed_from_the_disk() {
        let (_d, root) = sample();
        let used = table(&root, &|_, _| Some(()));
        assert!(used.take(0).is_some());
        fs::write(root.join("a/new"), b"").unwrap();
        let got = entries(&root, &walked(&root, Some(used)));
        assert!(got.contains_key("a/new"));
        assert_eq!(got, entries(&root, &walked(&root, None)));
    }
}
