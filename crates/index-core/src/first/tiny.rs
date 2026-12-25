//! Writing a first index straight into a tiny file, without building a base: what the tiny
//! profile needs for an index larger than the memory it may use.
//!
//! The chunks' names are merged once into dictionary order (a file of the names, and each
//! chunk's map from its ranks to IDs); then each entry, chunk by chunk, goes into an external
//! sort by parent and name ID, with its values, and each folder's name into a file of folder
//! names. The sorted entries, written out, are every folder's children together in name order:
//! the depth-first pass reads a folder's group where an index of group starts says it is. The
//! file is the one `Tiny::write` gives for the snapshot of the same first index, byte for byte.

use super::merge::Merged;
use super::rows::read_name;
use super::{FirstIndex, Held, SaveError, SPILL_REST};
use crate::attr::{AttrSet, Attrs};
use crate::base::NO_PARENT;
use crate::dict::OrderedNames;
use crate::error::BuildError;
use crate::phases::phase;
use crate::spill::Reader;
use crate::store::OpenError;
use crate::tiny::{build_tiny, Entry, Sorter, Temp, TinyRow, TinySource, TinyWritten};
use std::borrow::Cow;
use std::cell::RefCell;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

/// A sorted entry: parent << 32 | name ID, entry << 1 | folder, size, modified, created,
/// accessed, owner << 8 | flags, and for a folder where its name is in the folder names.
type Sorted = [u64; 8];
const SORTED: usize = 64;

fn other(e: BuildError) -> io::Error {
    io::Error::other(e.to_string())
}

/// A folder of the first index as the pass meets it: the entry that stands for it
/// (`NO_PARENT` for the root), and where its name is in the folder names.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Folder {
    entry: u32,
    name_at: u64,
}

struct FirstSource {
    attrs: AttrSet,
    names: usize,
    /// Every name in ID order: length u32, bytes.
    name_file: Temp,
    /// Folders' names: length u32, bytes.
    folder_names: Temp,
    /// The sorted entries, `SORTED` bytes each.
    groups: Temp,
    /// The parents with children, ascending, and where each one's group starts and ends (by
    /// entry): `starts[k]..starts[k + 1]`.
    parents: Vec<u32>,
    starts: Vec<u64>,
    buf: RefCell<Vec<u8>>,
    /// Where the client's change journal stood before the walk began (`Tiny::mark`).
    mark: Option<Vec<u8>>,
}

impl TinySource for FirstSource {
    type Folder = Folder;

    fn attrs(&self) -> AttrSet {
        self.attrs
    }

    fn names(&self) -> usize {
        self.names
    }

    fn each_name(&self, f: &mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let mut r = BufReader::with_capacity(256 << 10, self.name_file.reopen()?);
        let mut name = Vec::new();
        for _ in 0..self.names {
            let mut len = [0u8; 4];
            r.read_exact(&mut len)?;
            name.resize(u32::from_le_bytes(len) as usize, 0);
            r.read_exact(&mut name)?;
            f(&name)?;
        }
        Ok(())
    }

    fn root(&self) -> Folder {
        Folder {
            entry: NO_PARENT,
            name_at: 0,
        }
    }

    fn children(
        &self,
        f: Folder,
        each: &mut dyn FnMut(&TinyRow) -> io::Result<()>,
        kids: &mut Vec<(Folder, u32)>,
    ) -> io::Result<()> {
        let Ok(k) = self.parents.binary_search(&f.entry) else {
            return Ok(());
        };
        let (a, b) = (self.starts[k], self.starts[k + 1]);
        let mut buf = self.buf.borrow_mut();
        // A large folder is read a stretch at a time: the buffer stays within `GROUP_READ`.
        let mut prev: Option<u32> = None;
        let mut at = a;
        while at < b {
            let n = (b - at).min(GROUP_READ as u64);
            buf.resize(n as usize * SORTED, 0);
            self.groups.read_at(&mut buf, at * SORTED as u64)?;
            at += n;
            self.group_part(&buf, &mut prev, each, kids)?;
        }
        Ok(())
    }

    fn folder_name(&self, f: Folder, _: u32, out: &mut Vec<u8>) -> io::Result<()> {
        let mut len = [0u8; 4];
        self.folder_names.read_at(&mut len, f.name_at)?;
        let at = out.len();
        out.resize(at + u32::from_le_bytes(len) as usize, 0);
        self.folder_names.read_at(&mut out[at..], f.name_at + 4)
    }

    /// A first index keeps no listed times: the walk's are set on the snapshot after it.
    fn listed(&self, _: Folder) -> Option<i64> {
        None
    }

    fn mark(&self) -> Option<Vec<u8>> {
        self.mark.clone()
    }
}

/// Entries of a folder's group read at once (`SORTED` bytes each).
const GROUP_READ: usize = 4096;

impl FirstSource {
    /// A stretch of a folder's group, in name order, to `each` and `kids`. `prev`: the name
    /// before the stretch; two entries of one folder with the same name are refused, as a
    /// build refuses them.
    fn group_part(
        &self,
        buf: &[u8],
        prev: &mut Option<u32>,
        each: &mut dyn FnMut(&TinyRow) -> io::Result<()>,
        kids: &mut Vec<(Folder, u32)>,
    ) -> io::Result<()> {
        for rec in buf.as_chunks::<SORTED>().0 {
            let s = Sorted::read(&mut rec.as_slice())?;
            if *prev == Some(s[0] as u32) {
                return Err(other(BuildError::DuplicateName((s[1] >> 1) as usize)));
            }
            *prev = Some(s[0] as u32);
            let name = s[0] as u32;
            let is_dir = s[1] & 1 != 0;
            // What the index keeps of the attributes, as a base keeps them.
            let a = self.attrs;
            let extra = Attrs {
                created: if a.contains(AttrSet::CREATED) {
                    s[4] as i64
                } else {
                    Attrs::UNKNOWN_TIME
                },
                accessed: if a.contains(AttrSet::ACCESSED) {
                    s[5] as i64
                } else {
                    Attrs::UNKNOWN_TIME
                },
                owner: if a.contains(AttrSet::OWNER) {
                    (s[6] >> 8) as u32
                } else {
                    Attrs::UNKNOWN_OWNER
                },
                flags: s[6] as u8 & a.flag_bits(),
            };
            each(&TinyRow {
                name,
                is_dir,
                size: s[2],
                modified: s[3] as i64,
                extra,
            })?;
            if is_dir {
                kids.push((
                    Folder {
                        entry: (s[1] >> 1) as u32,
                        name_at: s[7],
                    },
                    name,
                ));
            }
        }
        Ok(())
    }
}

impl FirstIndex {
    /// The names of chunk `c` in one buffer, and where each starts, by rank, with one more
    /// element at the end. Read into memory when they are in the spill file.
    #[allow(clippy::type_complexity)]
    fn chunk_names(&self, c: usize) -> Result<(Cow<'_, [u8]>, Cow<'_, [u32]>), BuildError> {
        let chunk = &self.chunks[c];
        let stream = match &chunk.held {
            Held::Ram { bytes, starts, .. } => return Ok((bytes.into(), starts.into())),
            Held::Disk { names, .. } => names,
        };
        let mut r = Reader::new(self.spill_file().expect("a spill file"), stream);
        let mut bytes = Vec::new();
        let mut starts = vec![0u32];
        for _ in 0..chunk.len {
            bytes.extend_from_slice(read_name(&mut r)?.1);
            starts.push(bytes.len() as u32);
        }
        Ok((bytes.into(), starts.into()))
    }

    /// Write the tiny file of everything added, keeping `attrs`, as `dir/name`, holding about
    /// `grant` bytes besides what the index holds and a map of 4 bytes per name of each chunk:
    /// the file `Tiny::write` gives for `snapshot`, without building one. Temporary files go
    /// to `dir`. Two entries of one folder with the same name are an error, as `snapshot`
    /// refuses them (`BuildError::DuplicateName`). The index stays whole, so that a write that
    /// fails (a full drive) costs no second walk: `save` or `snapshot` can follow. What it
    /// holds in memory goes to its spill file first, unless it is little, so that the index and
    /// the sort's allowance are not held together.
    pub fn write_tiny(
        &mut self,
        attrs: AttrSet,
        source: u64,
        identity: &[u8],
        dir: &Path,
        name: &str,
        grant: usize,
    ) -> io::Result<TinyWritten> {
        self.write_tiny_marked(attrs, source, identity, None, dir, name, grant)
    }

    /// `write_tiny`, the file recording `mark`: where the client's change journal stood
    /// before the walk that found these entries began, so that a start catches up from the
    /// journal instead of walking again (`Tiny::mark`).
    #[allow(clippy::too_many_arguments)]
    pub fn write_tiny_marked(
        &mut self,
        attrs: AttrSet,
        source: u64,
        identity: &[u8],
        mark: Option<&[u8]>,
        dir: &Path,
        name: &str,
        grant: usize,
    ) -> io::Result<TinyWritten> {
        self.ready_to_build(SPILL_REST);
        if self.len() >= u32::MAX as usize {
            return Err(io::Error::other("too many entries for the tiny profile"));
        }
        // Names in dictionary order, once each, and each chunk's ranks to IDs.
        let p = phase("first.tiny.1_names");
        let mut remap: Vec<Vec<u32>> = self.chunks.iter().map(|c| vec![0; c.len]).collect();
        let mut name_file = Temp::new(dir, "names")?;
        let mut names = 0usize;
        {
            let mut w = BufWriter::with_capacity(256 << 10, name_file.file()?);
            let mut last: Vec<u8> = Vec::new();
            let merged = Merged::new(self.spill_file(), &self.chunks, &mut remap).map_err(other)?;
            let mut err = None;
            merged
                .each_name(&mut |n: &[u8], _| {
                    if names == 0 || last != n {
                        last.clear();
                        last.extend_from_slice(n);
                        names += 1;
                        let r = w
                            .write_all(&(n.len() as u32).to_le_bytes())
                            .and_then(|_| w.write_all(n));
                        if let Err(e) = r {
                            err = Some(e);
                            return Err(BuildError::Damaged("writing names".into()));
                        }
                    }
                    Ok(())
                })
                .map_err(|e| err.take().unwrap_or_else(|| other(e)))?;
            w.flush()?;
        }
        name_file.written();
        drop(p);

        // Every entry by parent and name, with its values; folders' names aside.
        let p = phase("first.tiny.2_entries");
        let mut sorter: Sorter<Sorted> = Sorter::new(Some(dir), "first", grant / 4);
        let mut folder_names = Temp::new(dir, "folders")?;
        {
            let mut fw = BufWriter::with_capacity(256 << 10, folder_names.file()?);
            let mut name_at = 0u64;
            for (c, ids) in remap.iter().enumerate() {
                let (bytes, starts) = self.chunk_names(c).map_err(other)?;
                self.each_of(c, ids, true, |e| -> Result<(), SaveError> {
                    let at = if e.is_dir {
                        let at = name_at;
                        let r = e.rank as usize;
                        let name = &bytes[starts[r] as usize..starts[r + 1] as usize];
                        fw.write_all(&(name.len() as u32).to_le_bytes())?;
                        fw.write_all(name)?;
                        name_at += 4 + name.len() as u64;
                        at
                    } else {
                        0
                    };
                    let x = &e.extra;
                    sorter.push([
                        (e.parent as u64) << 32 | e.name as u64,
                        (e.index as u64) << 1 | e.is_dir as u64,
                        e.size,
                        e.modified as u64,
                        x.created as u64,
                        x.accessed as u64,
                        (x.owner as u64) << 8 | x.flags as u64,
                        at,
                    ])?;
                    Ok(())
                })
                .map_err(|e| match e {
                    SaveError::Save(OpenError::Io(e)) => e,
                    e => io::Error::other(e.to_string()),
                })?;
            }
            fw.flush()?;
        }
        folder_names.written();
        drop(remap);
        drop(p);
        // The groups, written out in order, and where each starts.
        let p = phase("first.tiny.3_groups");
        let mut groups = Temp::new(dir, "groups")?;
        let mut parents: Vec<u32> = Vec::new();
        let mut starts: Vec<u64> = Vec::new();
        {
            let mut s = sorter.finish()?;
            let mut w = BufWriter::with_capacity(256 << 10, groups.file()?);
            let mut b = Vec::with_capacity(SORTED);
            let mut n = 0u64;
            while let Some(rec) = s.next()? {
                let p = (rec[0] >> 32) as u32;
                if parents.last() != Some(&p) {
                    parents.push(p);
                    starts.push(n);
                }
                b.clear();
                rec.put(&mut b);
                w.write_all(&b)?;
                n += 1;
            }
            starts.push(n);
            w.flush()?;
        }
        groups.written();
        drop(p);
        let src = FirstSource {
            attrs,
            names,
            name_file,
            folder_names,
            groups,
            parents,
            starts,
            buf: RefCell::new(Vec::new()),
            mark: mark.map(<[u8]>::to_vec),
        };
        build_tiny(&src, source, identity, Some((dir, name)), grant / 2).map(|(w, _)| w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::{BuildOptions, ROOT};
    use crate::tiny::Tiny;
    use crate::tree::FolderId;
    use testkit::Rng;

    const WORDS: [&str; 12] = [
        "a",
        "A",
        "b",
        "B.txt",
        "b.txt",
        "main.rs",
        "docs",
        "\u{e7}a",
        "zz",
        "Zz",
        "Résumé.pdf",
        "notes",
    ];

    /// A random tree added as a crawl adds it, folder by folder.
    fn crawl(first: &mut FirstIndex, rng: &mut Rng, n: usize) {
        let mut folders: Vec<FolderId> = vec![ROOT];
        let mut next = 0;
        let mut added = 0;
        while added < n && next < folders.len() {
            let f = folders[next];
            next += 1;
            let kids = 1 + rng.below(12);
            for k in 0..kids {
                let name = format!("{} {}", WORDS[rng.below(12) as usize], k);
                let x = Attrs {
                    created: rng.below(1000) as i64,
                    accessed: rng.below(1000) as i64,
                    owner: rng.below(5) as u32,
                    flags: (rng.below(16) as u8) << 1,
                };
                if rng.below(4) == 0 || folders.len() <= next {
                    if let Ok(id) =
                        first.add_folder_with(f, name.as_bytes(), rng.below(99) as i64, &x)
                    {
                        folders.push(id);
                    }
                } else {
                    let _ = first.add_file_with(
                        f,
                        name.as_bytes(),
                        rng.below(1 << 20),
                        rng.below(99) as i64,
                        &x,
                    );
                }
                added += 1;
            }
        }
    }

    fn check(spill: bool, attrs: AttrSet, seed: u64) {
        let dir = testkit::TempDir::new();
        let mut first = FirstIndex::with_chunks(300, 1 << 20);
        if spill {
            first.spill_for_test(1, 512, 64, None);
        }
        crawl(&mut first, &mut Rng(seed), 4000);
        let opt = BuildOptions {
            attrs,
            ..BuildOptions::default()
        };
        let want = Tiny::write_to_vec(&first.snapshot(&opt).unwrap(), 5).unwrap();
        if spill {
            assert!(first.spilled_bytes() > 0);
        }
        first.write_tiny(attrs, 5, &[], &dir, "tiny", 4096).unwrap();
        let got = std::fs::read(dir.join("tiny")).unwrap();
        std::fs::remove_file(dir.join("tiny")).unwrap();
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert!(left.is_empty(), "temporaries left: {left:?}");
        std::fs::remove_dir(&dir).unwrap();
        assert!(
            got == want,
            "seed {seed} spill {spill} attrs {attrs:?}: differs"
        );
    }

    #[test]
    fn a_first_index_writes_the_tiny_file_of_its_snapshot() {
        for seed in [3u64, 77, 1234] {
            for spill in [false, true] {
                check(spill, AttrSet::EMPTY, seed);
                check(spill, AttrSet::from_bits(31).unwrap(), seed);
            }
        }
    }

    /// A folder with more children than one read takes comes out the same; two children of
    /// one name are refused, as the snapshot refuses them.
    #[test]
    fn a_flat_folder_reads_in_stretches_and_a_twin_name_is_refused() {
        let dir = testkit::TempDir::new();
        let mut first = FirstIndex::with_chunks(300, 1 << 20);
        let sub = first.add_folder(ROOT, b"sub", 1).unwrap();
        for i in 0..(2 * GROUP_READ + 7) {
            first
                .add_file(ROOT, format!("f{i:05}").as_bytes(), i as u64, 2)
                .unwrap();
        }
        first.add_file(sub, b"inner", 3, 4).unwrap();
        let opt = BuildOptions::default();
        let want = Tiny::write_to_vec(&first.snapshot(&opt).unwrap(), 5).unwrap();
        first
            .write_tiny(AttrSet::EMPTY, 5, &[], &dir, "tiny", 4096)
            .unwrap();
        assert!(std::fs::read(dir.join("tiny")).unwrap() == want);
        std::fs::remove_file(dir.join("tiny")).unwrap();

        let mut twins = FirstIndex::with_chunks(300, 1 << 20);
        twins.add_file(ROOT, b"x", 1, 1).unwrap();
        twins.add_file(ROOT, b"x", 2, 2).unwrap();
        assert!(twins.snapshot(&opt).is_err());
        assert!(twins
            .write_tiny(AttrSet::EMPTY, 5, &[], &dir, "tiny", 4096)
            .is_err());
        assert!(!dir.join("tiny").exists());
    }

    /// A write that fails near its end leaves no file and the index whole: another write gives
    /// the same file, and the index still builds.
    #[test]
    fn a_failed_write_keeps_the_index_and_leaves_nothing() {
        for spill in [false, true] {
            let dir = testkit::TempDir::new();
            // A folder where the file goes: the last step, the rename, fails.
            std::fs::create_dir_all(dir.join("tiny/in-the-way")).unwrap();
            let mut first = FirstIndex::with_chunks(300, 1 << 20);
            if spill {
                first.spill_for_test(1, 512, 64, None);
            }
            crawl(&mut first, &mut Rng(9), 2000);
            let opt = BuildOptions::default();
            let want = Tiny::write_to_vec(&first.snapshot(&opt).unwrap(), 5).unwrap();
            assert!(first
                .write_tiny(AttrSet::EMPTY, 5, &[], &dir, "tiny", 4096)
                .is_err());
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "leftovers");
            first
                .write_tiny(AttrSet::EMPTY, 5, &[], &dir, "other", 4096)
                .unwrap();
            assert!(std::fs::read(dir.join("other")).unwrap() == want);
            let again = Tiny::write_to_vec(&first.snapshot(&opt).unwrap(), 5).unwrap();
            assert!(again == want);
        }
    }

    /// The journal's mark given to the write is the file's (`Tiny::mark`): a start catches up
    /// from it instead of walking again.
    #[test]
    fn a_first_index_written_with_a_mark_keeps_it() {
        let dir = testkit::TempDir::new();
        for mark in [None, Some(&b"journal at 42"[..])] {
            let mut first = FirstIndex::with_chunks(300, 1 << 20);
            first.add_file(ROOT, b"a", 1, 1).unwrap();
            first
                .write_tiny_marked(AttrSet::EMPTY, 5, &[], mark, &dir, "tiny", 4096)
                .unwrap();
            let pager = crate::Pager::new(crate::Budget::new(None));
            let t = Tiny::open(&dir.join("tiny"), &pager).unwrap();
            assert_eq!(t.mark(), mark);
            drop(t);
            std::fs::remove_file(dir.join("tiny")).unwrap();
        }
    }
}
