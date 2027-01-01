//! Network file systems: which folders are reached over a network, and telling "gone" from
//! "cannot be reached right now".
//!
//! Listing a share is bound by round trips, not by the disk or the CPU: each folder costs an
//! open, one or more queries and a close, each a round trip to the server. So the walker keeps
//! many more listings in flight for folders on a network, as many as the share takes without
//! queueing them (`flight`, up to `WalkOptions::remote_threads`).
//! Change notification does not see changes made on the server by others on Linux mounts
//! (inotify reports only what this machine did), so the watcher polls those folders instead.
//! And a share that is offline must never read as empty: only a "not found" from a reachable
//! parent means a root was removed.

use std::io;
use std::path::{Path, PathBuf};

/// Where the network file systems are mounted (Linux). On Windows a share is reached by its
/// UNC path, which is what a root normalises to, mapped drive letters included.
#[derive(Clone, Debug, Default)]
pub(crate) struct NetMounts {
    /// Mount points and whether each is a network file system, longest path first, so that
    /// the first one a path is under is the one it is on.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    mounts: Vec<(PathBuf, bool)>,
}

/// Which paths are on a network share, as the system has its file systems mounted when made
/// (`Shares::now`): for those that read files rather than list them, such as a search inside
/// files, which reads fewer at once and asks sooner on a share.
#[derive(Clone, Debug, Default)]
pub struct Shares(NetMounts);

impl Shares {
    pub fn now() -> Shares {
        Shares(NetMounts::read())
    }

    /// With these mounts, as `/proc/self/mountinfo` has them, for tests.
    #[cfg(target_os = "linux")]
    pub fn parse(mountinfo: &str) -> Shares {
        Shares(NetMounts::of(oskit::mounts::parse(mountinfo.as_bytes())))
    }

    /// Whether `p` is on a network share: a UNC path on Windows, a path under a network
    /// mount on Linux.
    pub fn holds(&self, p: &Path) -> bool {
        self.0.is_remote(p)
    }

    /// Which server a file on a share is read from (`NetMounts::server_of`).
    pub fn server_of(&self, p: &Path) -> String {
        self.0.server_of(p)
    }
}

/// File system types reached over a network.
#[cfg(target_os = "linux")]
const NETWORK: &[&str] = &[
    "cifs",
    "smb3",
    "smbfs",
    "nfs",
    "nfs4",
    "ceph",
    "9p",
    "afs",
    "coda",
    "ncpfs",
    "glusterfs",
    "lustre",
    "gpfs",
    "beegfs",
    "davfs",
    "fuse.sshfs",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.gcsfuse",
    "fuse.glusterfs",
    "fuse.davfs2",
    "fuse.smbnetfs",
];

/// File systems served by a program (FUSE) that read a disk or an image file. Not those over
/// other folders (mergerfs, gocryptfs), which may be a cloud client's.
#[cfg(target_os = "linux")]
const LOCAL_FUSE: &[&str] = &["fuse.exfat", "fuse.ntfs-3g", "fuse.squashfuse"];

/// Whether to read a file at `p`, a real path, may fetch it from elsewhere: from a share, or
/// from a cloud service whose client serves its files as a file system. No list keeps up with
/// those clients, so any FUSE file system is taken for one that is not known to be local. (They
/// are not shares to the walk: listing them is their client's to make fast.)
pub fn may_fetch(p: &Path) -> bool {
    #[cfg(target_os = "linux")]
    return fetched(&oskit::mounts::read().unwrap_or_default(), p);
    #[cfg(not(target_os = "linux"))]
    NetMounts::read().is_remote(p)
}

/// `may_fetch` with these mounts.
#[cfg(target_os = "linux")]
fn fetched(mounts: &[oskit::mounts::Mount], p: &Path) -> bool {
    innermost(mounts, p).is_some_and(|m| {
        let kind = &*m.kind;
        let fuse = kind == "fuse" || kind.starts_with("fuse.");
        NETWORK.contains(&kind) || (fuse && !LOCAL_FUSE.contains(&kind))
    })
}

/// Whether a file that is kept at `p`, a real path, is kept on a server: on a share, one that
/// GNOME's file manager opened included. (The walk does not take those for shares: they are
/// reached through one folder for all servers.)
pub(crate) fn kept_on_a_server(p: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mounts = oskit::mounts::read().unwrap_or_default();
        let kind = innermost(&mounts, p).map(|m| &*m.kind);
        kind.is_some_and(|k| NETWORK.contains(&k) || k == "fuse.gvfsd-fuse")
    }
    #[cfg(not(target_os = "linux"))]
    NetMounts::read().is_remote(p)
}

/// The mount that `p` is on: of those over it the innermost, the last of two at one place.
#[cfg(target_os = "linux")]
fn innermost<'a>(mounts: &'a [oskit::mounts::Mount], p: &Path) -> Option<&'a oskit::mounts::Mount> {
    let over = mounts.iter().filter(|m| under(p, &m.point));
    over.max_by_key(|m| m.point.as_os_str().len())
}

/// Whether `p` is `m` or below it, for the normalised absolute paths of mount points and
/// walks: `Path::starts_with` by bytes, a component at a time only where the bytes end.
#[cfg(not(windows))]
fn under(p: &Path, m: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let (p, m) = (p.as_os_str().as_bytes(), m.as_os_str().as_bytes());
    let m = match m {
        [rest @ .., b'/'] if !rest.is_empty() => rest,
        _ => m,
    };
    p.starts_with(m) && (p.len() == m.len() || m == b"/" || p[m.len()] == b'/')
}

impl NetMounts {
    /// The mount table now (Linux); empty elsewhere.
    pub fn read() -> NetMounts {
        #[cfg(target_os = "linux")]
        if let Ok(all) = oskit::mounts::read() {
            return NetMounts::of(all);
        }
        NetMounts::default()
    }

    #[cfg(all(test, target_os = "linux"))]
    pub fn parse(mountinfo: &str) -> NetMounts {
        NetMounts::of(oskit::mounts::parse(mountinfo.as_bytes()))
    }

    #[cfg(target_os = "linux")]
    fn of(all: Vec<oskit::mounts::Mount>) -> NetMounts {
        let mut mounts: Vec<(PathBuf, bool)> = all
            .into_iter()
            .map(|m| (m.point, NETWORK.contains(&&*m.kind)))
            .collect();
        // Longest first; a later mount over the same point hides the earlier one.
        mounts.reverse();
        mounts.sort_by_key(|(p, _)| std::cmp::Reverse(p.as_os_str().len()));
        NetMounts { mounts }
    }

    /// Whether `p` is on a network file system.
    pub fn is_remote(&self, p: &Path) -> bool {
        #[cfg(windows)]
        {
            use std::path::{Component, Prefix};
            if let Some(Component::Prefix(x)) = p.components().next() {
                return matches!(x.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..));
            }
            false
        }
        #[cfg(not(windows))]
        {
            // Most machines mount no network file system: then no path is remote, and none
            // needs comparing with every mount point (the walk asks for every folder).
            // A path is remote only under a network mount point: most are under none, told by
            // comparing bytes with those few, not components with every mount (the walk asks
            // for every folder; with 27 mounts, one of them rclone's, that was 10% of a
            // catch-up's time, 2026-12-13).
            self.any_network()
                && self.mounts.iter().any(|(m, net)| *net && under(p, m))
                && self.on(p).is_some_and(|&(_, net)| net)
        }
    }

    /// The mount `p` is on: the longest mount point it is under.
    #[cfg(not(windows))]
    fn on(&self, p: &Path) -> Option<&(PathBuf, bool)> {
        self.mounts.iter().find(|(m, _)| under(p, m))
    }

    /// Which server `p` is listed from, to keep a controller for each (`flight::Flights`): the
    /// server's name, lowercased, on Windows; the network mount `p` is under on Linux (two
    /// mounts of one server count as two). Empty for a path not on a share.
    pub fn server_of(&self, p: &Path) -> String {
        #[cfg(windows)]
        {
            use std::path::{Component, Prefix};
            if let Some(Component::Prefix(x)) = p.components().next() {
                if let Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) = x.kind() {
                    return server.to_string_lossy().to_lowercase();
                }
            }
            String::new()
        }
        #[cfg(not(windows))]
        {
            self.on(p)
                .filter(|&&(_, net)| net)
                .map(|(m, _)| m.to_string_lossy().into_owned())
                .unwrap_or_default()
        }
    }

    /// Whether a network file system is at or below `p`: walking `p` then waits on a network.
    pub fn any_under(&self, p: &Path) -> bool {
        self.is_remote(p) || self.mounts.iter().any(|(m, net)| *net && m.starts_with(p))
    }

    /// Every network mount point (Linux); none elsewhere.
    pub fn network_mounts(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.mounts
            .iter()
            .filter(|(_, net)| *net)
            .map(|(m, _)| m.clone())
    }

    /// Network mount points strictly below `p` (Linux), outermost only.
    pub fn mounts_under(&self, p: &Path) -> Vec<PathBuf> {
        let below = self.network_mounts().filter(|m| m != p && m.starts_with(p));
        crate::path::outermost_only(below)
    }

    /// Whether a network file system is mounted at `p` itself.
    fn mount_point(&self, p: &Path) -> bool {
        // Only a network mount at `p` can make it one: the paths of the others need no
        // comparing unless one is (a later mount at `p` hides it).
        self.mounts.iter().any(|(m, net)| *net && m == p)
            && self
                .mounts
                .iter()
                .find(|(m, _)| m == p)
                .is_some_and(|&(_, net)| net)
    }

    /// Whether any network file system is mounted.
    #[cfg_attr(windows, allow(dead_code))]
    fn any_network(&self) -> bool {
        self.mounts.iter().any(|&(_, net)| net)
    }

    /// Fails with `NotConnected` when a network file system was mounted at `dir` at the start
    /// and none is now (Linux). The folder then shows what is beneath the mount, usually
    /// nothing, and a listing of it taken for the share's would remove the share's entries.
    /// Reads the mount table only for such folders, so it costs nothing elsewhere.
    pub fn check_mounted(&self, dir: &Path) -> io::Result<()> {
        if self.mount_point(dir) && !mounted_now(dir) {
            return Err(io::Error::new(io::ErrorKind::NotConnected, Unmounted));
        }
        Ok(())
    }
}

/// Why a folder whose network file system is no longer mounted cannot be listed
/// (`NetMounts::check_mounted`). Someone unmounted it: that is no server to wait for.
#[derive(Debug)]
struct Unmounted;

impl std::fmt::Display for Unmounted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the network file system is no longer mounted here")
    }
}

impl std::error::Error for Unmounted {}

/// Whether a listing on a share, or the opening of a file, that failed with `e` got no answer
/// from its server: the connection dropped, timed out or could not be made. A busy server
/// answers.
pub fn unanswered(e: &io::Error) -> bool {
    crate::failed::transient(e)
        && !crate::failed::too_busy(e)
        && !e.get_ref().is_some_and(|i| i.is::<Unmounted>())
}

/// Whether the server of `top`, a folder on a share, answers: asked to list it. Any answer
/// about the folder will do, "access denied" too, and so will finding the share unmounted:
/// its folders are not to wait then.
pub(crate) fn answers(top: &Path, net: &NetMounts) -> bool {
    let ask = || {
        #[cfg(test)]
        down_fault(top)?;
        std::fs::read_dir(top)?.next().transpose()?;
        net.check_mounted(top)
    };
    match ask() {
        Ok(()) => true,
        Err(e) => !unanswered(&e),
    }
}

/// The error of a folder whose server has been given up (`WalkOptions::outage_wait`).
pub(crate) fn no_answer() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "the share stopped answering")
}

/// Whether a network file system is mounted at `dir` now.
fn mounted_now(dir: &Path) -> bool {
    #[cfg(test)]
    if MOUNTED.lock().unwrap().iter().any(|m| m == dir) {
        return true;
    }
    NetMounts::read().mount_point(dir)
}

/// Whether `p` is on a network file system now.
pub(crate) fn remote_now(p: &Path) -> bool {
    #[cfg(test)]
    if MOUNTED.lock().unwrap().iter().any(|m| p.starts_with(m)) {
        return true;
    }
    NetMounts::read().is_remote(p)
}

/// Network mount points that tests have mounted: they count as mounted now, whatever the
/// mount table says. Tests unmount one by taking it out.
#[cfg(test)]
pub(crate) static MOUNTED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// A root's metadata, not following a link.
pub(crate) fn root_metadata(p: &Path) -> io::Result<std::fs::Metadata> {
    #[cfg(test)]
    fault(p)?;
    std::fs::symlink_metadata(p)
}

/// What a root leads to, following links: whether a root that did not resolve is gone or only
/// out of reach is told by the folder it names, not by a link on the way to it.
pub(crate) fn target_metadata(p: &Path) -> io::Result<std::fs::Metadata> {
    #[cfg(test)]
    fault(p)?;
    std::fs::metadata(p)
}

/// A listed entry's metadata, not following a link: on Linux an lstat, which goes to the
/// server on a network mount; on Windows it comes with the listing.
pub(crate) fn entry_metadata(e: &std::fs::DirEntry) -> io::Result<std::fs::Metadata> {
    #[cfg(test)]
    fault(&e.path())?;
    e.metadata()
}

/// Paths whose metadata tests make fail, and how: `NotConnected` as for a share that went
/// offline, `NotFound` as for an entry that vanished.
#[cfg(test)]
pub(crate) static FAULTS: std::sync::Mutex<Vec<(PathBuf, io::ErrorKind)>> =
    std::sync::Mutex::new(Vec::new());

/// The paths of `FAULTS` that were met, once for each time.
#[cfg(test)]
pub(crate) static FAULTED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Folders whose server tests have taken down: everything at or below fails as a dropped
/// connection does.
#[cfg(test)]
pub(crate) static DOWN: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Folders whose listing tests hold back, as a slow server does (`Held`).
#[cfg(test)]
static HELD: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Listing the folder waits until this is dropped.
#[cfg(test)]
pub(crate) struct Held(PathBuf);

#[cfg(test)]
impl Held {
    pub fn new(p: &Path) -> Held {
        HELD.lock().unwrap().push(p.to_path_buf());
        Held(p.to_path_buf())
    }
}

#[cfg(test)]
impl Drop for Held {
    fn drop(&mut self) {
        HELD.lock().unwrap().retain(|p| p != &self.0);
    }
}

#[cfg(test)]
pub(crate) fn wait_while_held(p: &Path) {
    while HELD.lock().unwrap().iter().any(|h| h == p) {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[cfg(test)]
pub(crate) fn down_fault(p: &Path) -> io::Result<()> {
    if DOWN.lock().unwrap().iter().any(|d| p.starts_with(d)) {
        return Err(io::Error::from(io::ErrorKind::ConnectionReset));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn fault(p: &Path) -> io::Result<()> {
    down_fault(p)?;
    match FAULTS.lock().unwrap().iter().find(|(f, _)| f == p) {
        Some(&(_, k)) => {
            FAULTED.lock().unwrap().push(p.to_path_buf());
            Err(io::Error::from(k))
        }
        None => Ok(()),
    }
}

/// Whether reading `p` failed with `e` because `p` is no longer there, as opposed to its
/// server or share being out of reach. Only a "not found" counts, and only when the folder
/// above it can still be read, and, for a path that was on a network mount, only while it is
/// on one still: an unmounted share leaves the folder it was mounted on, where a path below
/// is not found. (Listing that folder itself fails instead: see `NetMounts::check_mounted`.)
pub(crate) fn gone(p: &Path, e: &io::Error, was_remote: bool) -> bool {
    if !not_found(e) {
        return false;
    }
    let Some(parent) = p.parent() else {
        // A share's root (`\\server\share`), or `/`: never "removed", only unreachable.
        return false;
    };
    if std::fs::symlink_metadata(parent).is_err() {
        return false;
    }
    !was_remote || remote_now(p)
}

/// Whether the root `p` is out of reach now, as an offline share or an unplugged drive is, so
/// that a walk would find nothing there and leave what an index holds for it. A folder that is
/// gone is not: a walk takes it out.
pub fn root_away(p: &Path) -> bool {
    let was_remote = || NetMounts::read().is_remote(p);
    root_metadata(p).is_err_and(|e| !gone(p, &e, was_remote()))
}

/// A "not found" that is about the path itself, not the way to it. Windows reports an
/// unreachable server or share ("the network path was not found") as `NotFound` too.
pub(crate) fn not_found(e: &io::Error) -> bool {
    #[cfg(windows)]
    {
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        const ERROR_PATH_NOT_FOUND: i32 = 3;
        const ERROR_DIRECTORY: i32 = 267;
        matches!(
            e.raw_os_error(),
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_DIRECTORY)
        )
    }
    #[cfg(not(windows))]
    {
        matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// `under` answers as `Path::starts_with` for normalised absolute paths.
    #[test]
    fn under_is_starts_with() {
        let paths = [
            "/",
            "/a",
            "/a/b",
            "/a/bc",
            "/ab",
            "/a-b",
            "/a/b/c",
            "/mnt/nas",
            "/mnt/nas2",
        ];
        for p in paths {
            for m in paths.iter().chain(&["/a/"]) {
                let (p, m) = (Path::new(p), Path::new(m));
                assert_eq!(under(p, m), p.starts_with(m), "{p:?} under {m:?}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_system_that_a_program_serves_may_fetch_its_files() {
        let mounts = oskit::mounts::parse(
            b"24 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
              30 24 0:40 / /mnt/nas rw - cifs //nas/share rw\n\
              31 24 0:41 / /home/u/OneDrive rw - fuse.onedriver onedriver rw\n\
              32 24 0:42 / /home/u/Cloud rw - fuse cloud rw\n\
              33 24 0:43 / /home/u/Pool rw - fuse.mergerfs disk:cloud rw\n\
              34 24 8:17 / /media/u/usb rw - fuseblk /dev/sdb1 rw\n\
              36 24 0:45 / /media/u/image rw - fuse.squashfuse image rw\n\
              35 31 0:44 / /home/u/OneDrive/here rw - tmpfs tmpfs rw\n",
        );
        for (path, fetches) in [
            ("/home/u/a.jpg", false),
            ("/mnt/nas/a.jpg", true),
            ("/home/u/OneDrive/a.jpg", true),
            ("/home/u/OneDrives/a.jpg", false),
            ("/home/u/OneDrive/here/a.jpg", false),
            ("/home/u/Cloud/a.jpg", true),
            ("/home/u/Pool/a.jpg", true),
            ("/media/u/usb/a.jpg", false),
            ("/media/u/image/a.jpg", false),
        ] {
            assert_eq!(fetched(&mounts, Path::new(path)), fetches, "{path}");
        }
    }

    #[test]
    fn finds_the_mount_a_path_is_on() {
        let n = NetMounts::parse(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
             30 24 0:40 / /mnt/nas rw - cifs //nas/share rw\n\
             31 30 0:41 / /mnt/nas/local rw - ext4 /dev/sdb1 rw\n\
             32 24 0:42 / /home/u/remote rw - fuse.sshfs u@h: rw\n\
             33 24 0:43 / /mnt/nas2 rw - nfs4 nas:/x rw\n",
        );
        assert!(!n.is_remote(Path::new("/home/u")));
        assert!(n.is_remote(Path::new("/mnt/nas")));
        assert!(n.is_remote(Path::new("/mnt/nas/a/b")));
        assert!(!n.is_remote(Path::new("/mnt/nas/local/x")));
        assert!(n.is_remote(Path::new("/home/u/remote/x")));
        assert!(!n.is_remote(Path::new("/mnt/nas2x")));
        assert!(n.is_remote(Path::new("/mnt/nas2/y")));
        assert!(n.any_under(Path::new("/")));
        assert!(n.any_under(Path::new("/home/u")));
        assert!(!n.any_under(Path::new("/usr")));
        #[cfg(not(windows))]
        {
            assert_eq!(n.server_of(Path::new("/mnt/nas/a")), "/mnt/nas");
            assert_eq!(n.server_of(Path::new("/mnt/nas2/y")), "/mnt/nas2");
            assert_eq!(n.server_of(Path::new("/mnt/nas/local/x")), "");
            assert_eq!(n.server_of(Path::new("/home/u")), "");
        }
        #[cfg(windows)]
        {
            assert_eq!(n.server_of(Path::new(r"\\NAS\share\a")), "nas");
            assert_eq!(n.server_of(Path::new(r"\\?\UNC\Nas\share")), "nas");
            assert_eq!(n.server_of(Path::new(r"C:\x")), "");
        }
    }

    #[test]
    fn only_a_not_found_under_a_readable_folder_is_gone() {
        let d = testkit::TempDir::new();
        let p = d.path().join("x");
        let nf = io::Error::from(io::ErrorKind::NotFound);
        assert!(gone(&p, &nf, false));
        // Unreachable: not "gone", whatever the path.
        for k in [
            io::ErrorKind::NotConnected,
            io::ErrorKind::TimedOut,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Other,
        ] {
            assert!(!gone(&p, &io::Error::from(k), false));
        }
        // The folder above cannot be read either: the way there is broken, not the path.
        assert!(!gone(&d.path().join("no/x"), &nf, false));
        // `/` is never gone.
        assert!(!gone(Path::new("/"), &nf, false));
        // It was on a network mount that is no longer mounted here.
        assert!(!gone(&p, &nf, true));
    }
}
