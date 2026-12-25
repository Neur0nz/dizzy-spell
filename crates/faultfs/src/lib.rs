//! faultfs: a FUSE file system for tests that passes a real directory through and makes its
//! reads fail or slow down on purpose. Linux only; on other systems this crate is empty.
//!
//! - Fault rules per file and byte range ([`Rule`], syntax in [`rules`]): EIO, short reads, a
//!   file that ends early, stalls, flipped bytes, and a file replaced while it is open.
//! - A slow disk for every read that reaches it ([`DeviceSpec`], the model index-core's pager
//!   can put under its reads): mounted with `direct_io`, so the kernel's page cache does not
//!   answer reads, and served by several threads, so reads in flight overlap up to the
//!   model's queue depth.
//! - [`Mount`]: mount over a temporary directory, unmount on drop; [`mount_for_test`] skips a
//!   test with a message where FUSE is not available.
//!
//! See docs/perf/faultfs.md.

#![cfg(target_os = "linux")]

mod fs;
pub mod rules;

pub use fs::Stats;
pub use index_core::DeviceSpec;
pub use rules::{Fault, Rule};

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// How to mount.
#[derive(Clone, Debug)]
pub struct Options {
    /// Open files with `FOPEN_DIRECT_IO`, so every read reaches the file system and the
    /// kernel's page cache holds none of the mount's pages. On by default.
    pub direct_io: bool,
    /// Threads that serve requests, each with its own FUSE channel: the most reads in flight
    /// at once. Default 32, more than the SATA SSD's model serves at once; each costs little
    /// memory (8.5 MB for the process with 64 on 2026-12-05).
    pub threads: usize,
    /// Refuse every change (EROFS).
    pub read_only: bool,
    /// The slow disk; it sleeps whatever its `virtual_time` says.
    pub device: Option<DeviceSpec>,
    pub rules: Vec<Rule>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            direct_io: true,
            threads: 32,
            read_only: false,
            device: None,
            rules: Vec::new(),
        }
    }
}

/// Why this machine cannot mount, if it cannot: `/dev/fuse` must open for reading and
/// writing, and mounting needs root (fuser mounts directly) or a `fusermount` on the path.
pub fn available() -> Result<(), String> {
    if let Err(e) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fuse")
    {
        return Err(format!("/dev/fuse cannot be opened: {e}"));
    }
    // SAFETY: geteuid has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;
    let helper = ["fusermount3", "fusermount"].iter().any(|b| {
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(b).is_file()))
    });
    if !root && !helper {
        return Err("not root, and no fusermount3 or fusermount on PATH".into());
    }
    Ok(())
}

/// A mounted faultfs. Unmounted when dropped; a mount point it made is then removed.
pub struct Mount {
    point: PathBuf,
    made_point: bool,
    session: Option<fuser::BackgroundSession>,
    shared: Arc<fs::Shared>,
}

impl Mount {
    /// Mount `source` over a new temporary directory.
    pub fn new(source: &Path, opt: Options) -> io::Result<Mount> {
        static N: AtomicU64 = AtomicU64::new(0);
        let point = std::env::temp_dir().join(format!(
            "faultfs-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&point)?;
        match Mount::at(source, &point, opt) {
            Ok(mut m) => {
                m.made_point = true;
                Ok(m)
            }
            Err(e) => {
                let _ = std::fs::remove_dir(&point);
                Err(e)
            }
        }
    }

    /// Mount `source` over the directory `point`.
    pub fn at(source: &Path, point: &Path, opt: Options) -> io::Result<Mount> {
        let (shared, fs, config) = prepare(source, opt)?;
        let session = fuser::spawn_mount(fs, point, &config)?;
        Ok(Mount {
            point: point.to_path_buf(),
            made_point: false,
            session: Some(session),
            shared,
        })
    }

    /// Where the source is seen through faults.
    pub fn path(&self) -> &Path {
        &self.point
    }

    /// Replace the rules; the counts of `after` and `times` start again.
    pub fn set_rules(&self, rules: Vec<Rule>) {
        *self.shared.rules.write().unwrap_or_else(|e| e.into_inner()) =
            rules.into_iter().map(Arc::new).collect();
    }

    /// The rules in force, with how many reads each has covered (`Rule::seen`).
    pub fn rules(&self) -> Vec<Arc<Rule>> {
        self.shared
            .rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Slow every read down from now on, or (`None`) stop.
    pub fn set_device(&self, spec: Option<DeviceSpec>) {
        *self
            .shared
            .device
            .write()
            .unwrap_or_else(|e| e.into_inner()) = spec.map(fs::device);
    }

    /// From now on the file at `rel` (below the mount) holds the bytes of `with`, for handles
    /// already open too, as a file replaced on a network share is. The source is not changed.
    pub fn replace(&self, rel: &Path, with: &Path) -> io::Result<()> {
        self.shared.replace(rel, with)
    }

    pub fn stats(&self) -> Stats {
        self.shared.stats()
    }

    /// Start (`true`) or stop recording every read as (path below the mount, offset, length);
    /// returns the reads recorded so far.
    pub fn trace(&self, on: bool) -> Vec<(PathBuf, u64, u32)> {
        self.shared.trace(on)
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        if let Some(s) = self.session.take() {
            if let Err(e) = s.umount_and_join() {
                eprintln!("faultfs: unmounting {}: {e}", self.point.display());
            }
        }
        if self.made_point {
            let _ = std::fs::remove_dir(&self.point);
        }
    }
}

/// The file system and its session config.
fn prepare(
    source: &Path,
    opt: Options,
) -> io::Result<(Arc<fs::Shared>, impl fuser::Filesystem, fuser::Config)> {
    let root = std::fs::canonicalize(source)?;
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is not a directory", root.display()),
        ));
    }
    let shared = Arc::new(fs::Shared::new(root, opt.direct_io, opt.read_only));
    *shared.rules.write().unwrap() = opt.rules.into_iter().map(Arc::new).collect();
    *shared.device.write().unwrap() = opt.device.map(fs::device);
    let mut config = fuser::Config::default();
    config.mount_options = vec![
        fuser::MountOption::FSName("faultfs".into()),
        fuser::MountOption::Subtype("faultfs".into()),
    ];
    if opt.read_only {
        config.mount_options.push(fuser::MountOption::RO);
    }
    config.n_threads = Some(opt.threads.max(1));
    config.clone_fd = true;
    Ok((shared.clone(), fs::FaultFs::new(shared), config))
}

/// For tests: mount `source`, or say why not on stderr and return `None`, so that the test
/// can return early where FUSE is missing (a container without /dev/fuse, a user without
/// rights). With `FAULTFS_REQUIRE=1` it panics instead, for a machine where the tests must
/// run.
pub fn mount_for_test(source: &Path, opt: Options) -> Option<Mount> {
    let why = match available() {
        Ok(()) => match Mount::new(source, opt) {
            Ok(m) => return Some(m),
            Err(e) => format!("mounting failed: {e}"),
        },
        Err(why) => why,
    };
    if std::env::var_os("FAULTFS_REQUIRE").is_some_and(|v| v == "1") {
        panic!("faultfs: {why}");
    }
    eprintln!("SKIPPED: faultfs cannot mount here ({why}); the test checked nothing");
    None
}
