//! Free space a large write must leave on its drive.
//!
//! The scratch files, the store and the tiny file of a large index are written by many small
//! writers, and any of them can fill a small drive, which hurts every other program on it. So
//! a client says once which folders to watch and how much to leave (`KeepFree::on`), and the
//! writers ask as they go (`Meter`): a write that would pass the floor fails as on a full
//! drive (`StorageFull`), while there is still room for the others.
//!
//! This crate asks the system nothing itself: the client brings the function that reads a
//! folder's free space.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Reads the bytes free to this user on the drive of a folder; `None` when it cannot tell.
pub type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// Bytes a writer writes between two looks at the drive.
const EVERY: u64 = 4 << 20;

struct Kept {
    id: u64,
    dir: PathBuf,
    floor: u64,
    free: FreeSpace,
}

static KEPT: RwLock<Vec<Kept>> = RwLock::new(Vec::new());
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// While held, large writes into its folder leave the floor free.
#[must_use = "the floor is kept while this is held"]
pub struct KeepFree(u64);

impl KeepFree {
    /// Leave at least `floor` bytes free on the drive of `dir`, as `free` reads it, in writes
    /// into `dir` itself.
    pub fn on(dir: &Path, floor: u64, free: FreeSpace) -> KeepFree {
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        KEPT.write().unwrap_or_else(|e| e.into_inner()).push(Kept {
            id,
            dir: dir.to_path_buf(),
            floor,
            free,
        });
        KeepFree(id)
    }
}

impl Drop for KeepFree {
    fn drop(&mut self) {
        KEPT.write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|k| k.id != self.0);
    }
}

/// An error when `dir` has less than its floor left.
fn check(dir: &Path) -> io::Result<()> {
    for k in KEPT.read().unwrap_or_else(|e| e.into_inner()).iter() {
        if k.dir == dir && (k.free)(dir).is_some_and(|f| f < k.floor) {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "the drive has too little free space left",
            ));
        }
    }
    Ok(())
}

/// Counts what one writer writes into a folder, and looks at the drive every `EVERY` bytes.
#[derive(Debug)]
pub(crate) struct Meter {
    dir: PathBuf,
    since: u64,
}

impl Meter {
    pub(crate) fn new(dir: &Path) -> Meter {
        Meter {
            dir: dir.to_path_buf(),
            since: 0,
        }
    }

    /// `n` more bytes are about to be written.
    pub(crate) fn add(&mut self, n: usize) -> io::Result<()> {
        self.since += n as u64;
        if self.since < EVERY {
            return Ok(());
        }
        self.since = 0;
        check(&self.dir)
    }
}

/// A file written through a `Meter`.
pub(crate) struct Metered {
    file: std::fs::File,
    meter: Meter,
}

impl Metered {
    pub(crate) fn new(file: std::fs::File, dir: &Path) -> Metered {
        Metered {
            file,
            meter: Meter::new(dir),
        }
    }

    pub(crate) fn file(&self) -> &std::fs::File {
        &self.file
    }
}

impl io::Write for Metered {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.meter.add(b.len())?;
        self.file.write(b)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl io::Seek for Metered {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn a_write_stops_at_the_floor_only_in_its_folder_and_while_kept() {
        let dir = Path::new("/keep-free-test/a");
        let free = Arc::new(AtomicU64::new(100));
        let f = free.clone();
        let kept = KeepFree::on(dir, 50, Arc::new(move |_| Some(f.load(Ordering::Relaxed))));
        let big = EVERY as usize;
        assert!(Meter::new(dir).add(big).is_ok());
        free.store(49, Ordering::Relaxed);
        let mut m = Meter::new(dir);
        assert!(m.add(big - 1).is_ok(), "small writes never look");
        assert_eq!(m.add(1).unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert!(Meter::new(Path::new("/keep-free-test/b")).add(big).is_ok());
        drop(kept);
        assert!(Meter::new(dir).add(big).is_ok());
    }

    #[test]
    fn a_drive_that_cannot_tell_stops_nothing() {
        let dir = Path::new("/keep-free-test/c");
        let _kept = KeepFree::on(dir, u64::MAX, Arc::new(|_| None));
        assert!(Meter::new(dir).add(EVERY as usize).is_ok());
    }
}
