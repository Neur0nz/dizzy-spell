//! A folder for one test.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A new, empty folder in the system's temporary one, removed with all it holds when this is
/// dropped, by a failed test too. Its path is the real one: no links, and without the `\\?\` form
/// on Windows where there is another. It stands for its path wherever one is asked for.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    #[allow(clippy::new_without_default)]
    pub fn new() -> TempDir {
        TempDir::new_in(&std::env::temp_dir())
    }

    /// One in `parent`, which exists.
    pub fn new_in(parent: &Path) -> TempDir {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let real = parent.canonicalize().unwrap();
        let plain = real.to_str().map(oskit::path::plain);
        let parent = plain.as_deref().map_or(real.as_path(), Path::new);
        loop {
            let name = format!(
                "dizzy-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            );
            let p = parent.join(name);
            match std::fs::create_dir(&p) {
                Ok(()) => return TempDir(p),
                // Left by a process that was killed, whose ID this one has now.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => panic!("no temporary folder at {}: {e}", p.display()),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_is_new_and_goes_with_its_test() {
        let (a, b) = (TempDir::new(), TempDir::new());
        assert_ne!(a.path(), b.path());
        let kept = a.to_path_buf();
        let failed = std::panic::catch_unwind(move || {
            std::fs::create_dir(a.join("in")).unwrap();
            std::fs::write(a.join("in/f"), "x").unwrap();
            panic!("a test that fails");
        });
        assert!(failed.is_err() && !kept.exists() && b.is_dir());
    }
}
