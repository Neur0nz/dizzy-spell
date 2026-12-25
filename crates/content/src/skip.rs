//! Files whose reading timed out or crashed a helper, remembered until they change, so that one
//! bad file costs one helper once and not at every search.
//!
//! A file is known by its path, size and modification time; when either changes it is tried
//! again. The list is saved as one small file, replaced whole on each save.

use std::collections::HashMap;
use std::fs::Metadata;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use oskit::path;

/// Why a file is skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    TimedOut,
    Crashed,
}

/// What tells a file from the same one changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub size: u64,
    /// Nanoseconds since 1970; 0 when the system gives none.
    pub modified: u128,
}

impl Version {
    pub fn of(meta: &Metadata) -> Version {
        let modified = meta.modified().ok();
        Version {
            size: meta.len(),
            modified: modified
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    version: Version,
    why: Why,
}

/// The most files remembered; past it new ones are not (a folder of thousands of files that
/// all fail says more about the decoder than the files).
const MAX: usize = 50_000;
const MAGIC: &[u8; 8] = b"DZSKIP1\n";

#[derive(Debug, Default)]
pub struct SkipList {
    file: Option<PathBuf>,
    entries: HashMap<PathBuf, Entry>,
    changed: bool,
}

impl SkipList {
    /// A list kept only in memory.
    pub fn in_memory() -> SkipList {
        SkipList::default()
    }

    /// The list saved at `file`; empty when the file is missing or unreadable.
    pub fn open(file: &Path) -> SkipList {
        let entries = std::fs::read(file)
            .ok()
            .and_then(|b| parse(&b))
            .unwrap_or_default();
        SkipList {
            file: Some(file.to_path_buf()),
            entries,
            changed: false,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The version of the file that failed, and why. It may have changed since.
    pub fn failed(&self, path: &Path) -> Option<(Version, Why)> {
        self.entries.get(path).map(|e| (e.version, e.why))
    }

    pub fn remember(&mut self, path: &Path, version: Version, why: Why) {
        if self.entries.len() >= MAX && !self.entries.contains_key(path) {
            return;
        }
        let e = Entry { version, why };
        if self.entries.insert(path.to_path_buf(), e) != Some(e) {
            self.changed = true;
        }
    }

    /// Writes the list to its file, if it has one and changed.
    pub fn save(&mut self) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        if !self.changed {
            return Ok(());
        }
        let mut b = MAGIC.to_vec();
        for (p, e) in &self.entries {
            let pb = path::to_bytes(p);
            b.extend((pb.len() as u32).to_le_bytes());
            b.extend(pb);
            b.extend(e.version.size.to_le_bytes());
            b.extend(e.version.modified.to_le_bytes());
            b.push(match e.why {
                Why::TimedOut => 0,
                Why::Crashed => 1,
            });
        }
        oskit::file::replace(file, &b)?;
        self.changed = false;
        Ok(())
    }
}

fn parse(b: &[u8]) -> Option<HashMap<PathBuf, Entry>> {
    let mut r = b.strip_prefix(MAGIC)?;
    let mut out = HashMap::new();
    let take = |r: &mut &[u8], n: usize| -> Option<Vec<u8>> {
        let mut v = vec![0; n];
        r.read_exact(&mut v).ok()?;
        Some(v)
    };
    while !r.is_empty() && out.len() < MAX {
        let len = u32::from_le_bytes(take(&mut r, 4)?.try_into().ok()?) as usize;
        if len > r.len() {
            return None;
        }
        let path = path::from_bytes(&take(&mut r, len)?)?;
        let size = u64::from_le_bytes(take(&mut r, 8)?.try_into().ok()?);
        let modified = u128::from_le_bytes(take(&mut r, 16)?.try_into().ok()?);
        let why = match take(&mut r, 1)?[0] {
            0 => Why::TimedOut,
            1 => Why::Crashed,
            _ => return None,
        };
        let version = Version { size, modified };
        out.insert(path, Entry { version, why });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(path: &Path) -> Version {
        Version::of(&std::fs::metadata(path).unwrap())
    }

    #[test]
    fn a_file_is_known_until_it_changes() {
        let d = testkit::TempDir::new();
        let f = d.join("bad.pdf");
        std::fs::write(&f, "1234").unwrap();
        let mut s = SkipList::in_memory();
        let first = version(&f);
        assert_eq!(s.failed(&f), None);
        s.remember(&f, first, Why::TimedOut);
        assert_eq!(s.failed(&f), Some((first, Why::TimedOut)));
        assert_eq!(version(&f), first);
        std::fs::write(&f, "12345").unwrap();
        assert_ne!(version(&f), first);
    }

    #[test]
    fn the_list_survives_a_save_and_a_reopen() {
        let d = testkit::TempDir::new();
        let a = d.join("שלום.docx");
        let b = d.join("b.pdf");
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&b, "y").unwrap();
        let file = d.join("skip.bin");
        let mut s = SkipList::open(&file);
        assert!(s.is_empty());
        s.remember(&a, version(&a), Why::Crashed);
        s.remember(&b, version(&b), Why::TimedOut);
        s.save().unwrap();
        let back = SkipList::open(&file);
        assert_eq!(back.len(), 2);
        assert_eq!(back.failed(&a), Some((version(&a), Why::Crashed)));
        assert_eq!(back.failed(&b), Some((version(&b), Why::TimedOut)));
    }

    #[test]
    fn a_damaged_list_reads_as_empty() {
        let d = testkit::TempDir::new();
        let file = d.join("skip.bin");
        let mut b = MAGIC.to_vec();
        b.extend(1000u32.to_le_bytes());
        b.extend(b"short");
        std::fs::write(&file, b).unwrap();
        assert!(SkipList::open(&file).is_empty());
        std::fs::write(&file, b"not a list").unwrap();
        assert!(SkipList::open(&file).is_empty());
    }
}
