//! Paths as the index sees them: a list of names under the base's root.
//!
//! `/home/u` is `["home", "u"]`. `C:\Users` is `["C:", "Users"]`, and a share
//! `\\server\share\x` is `["\\server\share", "x"]`. A name is the platform's encoded bytes:
//! raw bytes on Unix, WTF-8 on Windows, so every name the file system hands out round-trips.

use std::collections::BTreeSet;
use std::io;
use std::ops::Bound;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The names from the base's root down to `path`. `path` is absolute and normalised.
pub(crate) fn components(path: &Path) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for c in path.components() {
        match c {
            Component::Prefix(p) => out.push(prefix_name(p.kind())),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n.as_encoded_bytes().to_vec()),
        }
    }
    out
}

#[cfg(windows)]
fn prefix_name(p: std::path::Prefix<'_>) -> Vec<u8> {
    use std::path::Prefix::*;
    match p {
        Disk(d) | VerbatimDisk(d) => vec![d.to_ascii_uppercase(), b':'],
        UNC(server, share) | VerbatimUNC(server, share) => {
            let mut v = b"\\\\".to_vec();
            v.extend_from_slice(server.as_encoded_bytes());
            v.push(b'\\');
            v.extend_from_slice(share.as_encoded_bytes());
            v
        }
        Verbatim(s) | DeviceNS(s) => s.as_encoded_bytes().to_vec(),
    }
}

#[cfg(not(windows))]
fn prefix_name(_: std::path::Prefix<'_>) -> Vec<u8> {
    unreachable!("prefixes exist only on Windows")
}

/// A root as the walker uses it: absolute, with links in it resolved, so that its names are
/// the names of real folders. On Windows the `\\?\` form is dropped again where it can be,
/// so that event paths and walk paths agree.
pub(crate) fn normalise(root: &Path) -> io::Result<PathBuf> {
    #[cfg(test)]
    crate::net::fault(root)?;
    let p = std::fs::canonicalize(root)?;
    #[cfg(windows)]
    let p = normalise_verbatim(p);
    Ok(p)
}

/// A path as `GetFinalPathNameByHandleW` gives it (which `canonicalize` uses), without the
/// `\\?\` form where it can be dropped, as `normalise` gives roots.
#[cfg(windows)]
pub(crate) fn normalise_verbatim(p: PathBuf) -> PathBuf {
    match p.to_str().map(oskit::path::plain) {
        Some(plain) => plain.into_owned().into(),
        None => p,
    }
}

/// As `normalise`, for a path that may not exist yet, such as a file about to be written: the
/// part that exists is normalised and the rest appended. A path with no part that exists is
/// returned as it is.
pub(crate) fn normalise_lenient(p: &Path) -> PathBuf {
    if let Ok(n) = normalise(p) {
        return n;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            normalise_lenient(parent).join(name)
        }
        _ => p.to_path_buf(),
    }
}

/// `roots` as an index of them has them: with their real paths, and without one that lies in
/// another. One out of reach keeps its name, as far as it can be told. Asks the disk.
pub fn real_roots(typed: &[PathBuf]) -> Vec<PathBuf> {
    match roots(typed, true) {
        Ok(r) => r.roots,
        Err(_) => typed.iter().map(|p| normalise_lenient(p)).collect(),
    }
}

/// Roots as the walker and the watcher use them.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Roots {
    /// Sorted, as `outermost` leaves them.
    pub roots: Vec<PathBuf>,
    /// Those that did not resolve, kept under the name they would normalise to: the walk
    /// reports them unreachable without looking at them, and the watcher watches and walks
    /// each once it resolves, under the name it then has.
    pub unresolved: Vec<PathBuf>,
    /// Those of `unresolved` that are gone, not out of reach (kept only with `keep_gone`):
    /// the walk removes what the index holds there, as for any folder that is gone, and the
    /// watcher still walks each once it is there again.
    pub gone: Vec<PathBuf>,
}

/// Normalise roots and drop each one that lies inside another, and duplicates. A root that
/// cannot be reached now, such as a share that is offline, is kept under the name it would
/// normalise to (`unreachable_root`), so that the walk reports it unreachable and the index
/// keeps what it has, rather than every root failing for it. Whether it is gone, which fails as
/// before, is told by following links: a root reached through a link that leads nowhere fails
/// as one that is not there does. One whose name can be read but not resolved fails too: it
/// is not out of reach, so what failed is something else.
///
/// With `keep_gone` (the roots are places from the settings, not folders the caller named:
/// `WalkOptions::roots_are_places`), a root that is gone is kept as one out of reach is: a
/// folder chosen once and deleted since, or one on a share whose mount point is there while
/// the share is not mounted, is waited for rather than failing the other roots.
pub(crate) fn roots(roots: &[PathBuf], keep_gone: bool) -> io::Result<Roots> {
    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    let mut gone = Vec::new();
    for r in roots {
        match normalise(r) {
            Ok(p) => resolved.push(p),
            Err(e) => {
                let p = unreachable_root(r)?;
                // Judged where its links lead, as a root named there would be: a link to a
                // folder on a drive that is not plugged in is out of reach, and a link into a
                // folder that is there, to something that is not, is gone.
                let t = through_links(&p);
                let remote = crate::net::NetMounts::read().is_remote(&t);
                match crate::net::target_metadata(&p) {
                    Err(at) if !crate::net::gone(&t, &at, remote) => unresolved.push(p),
                    Err(_) if keep_gone => {
                        gone.push(p.clone());
                        unresolved.push(p)
                    }
                    _ => return Err(e),
                }
            }
        }
    }
    unresolved.retain(|u| !resolved.contains(u));
    unresolved.sort();
    unresolved.dedup();
    let roots = outermost(resolved.into_iter().chain(unresolved.clone()), &unresolved);
    gone.retain(|g| unresolved.contains(g));
    Ok(Roots {
        roots,
        unresolved,
        gone,
    })
}

/// Where `p` leads, following each link in it as far as the folders exist; past the first
/// name that is not there, the rest is taken as written. A link that cannot be read, or a
/// chain of more than 40, is left as it is.
fn through_links(p: &Path) -> PathBuf {
    let mut rest: Vec<PathBuf> = p
        .components()
        .rev()
        .map(|c| PathBuf::from(c.as_os_str()))
        .collect();
    let mut out = PathBuf::new();
    let mut hops = 0;
    while let Some(c) = rest.pop() {
        if c.as_os_str() == ".." {
            out.pop();
            continue;
        }
        let next = out.join(&c);
        let is_link = std::fs::symlink_metadata(&next).is_ok_and(|m| m.is_symlink());
        match std::fs::read_link(&next) {
            Ok(to) if is_link && hops < 40 => {
                hops += 1;
                // A relative target is from the link's folder, which `out` is.
                if to.is_absolute() {
                    out = PathBuf::new();
                }
                rest.extend(to.components().rev().map(|c| PathBuf::from(c.as_os_str())));
            }
            _ => out = next,
        }
    }
    out
}

/// Roots sorted, without duplicates, and without one that lies inside another, whose walk and
/// watch cover it. A root that did not resolve is never dropped as inside another, nor drops
/// one: its name may pass through a link (`unreachable_root`), so where it is is not known
/// until it resolves.
pub(crate) fn outermost(
    roots: impl IntoIterator<Item = PathBuf>,
    unresolved: &[PathBuf],
) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = roots.into_iter().collect();
    v.sort();
    v.dedup();
    let mut out: Vec<PathBuf> = Vec::new();
    for r in v {
        let inside = || {
            out.iter()
                .any(|o| r.starts_with(o) && !unresolved.contains(o))
        };
        if unresolved.contains(&r) || !inside() {
            out.push(r);
        }
    }
    out
}

/// `paths` sorted, without repeats, and without one that lies inside another.
pub(crate) fn outermost_only(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = paths.into_iter().collect();
    v.sort();
    // Paths sort name by name, so what lies inside one follows it directly.
    v.dedup_by(|p, before| p.starts_with(before));
    v
}

/// The name a root that cannot be resolved now would normalise to, as far as it can be told
/// without reaching it: absolute, with `.` and `..` taken out, and on Windows a mapped drive
/// letter replaced by the share it is mapped to (which Windows remembers while the share is
/// offline), since a root on a share normalises to its `\\server\share` form. Links inside
/// it cannot be resolved, so a root reached through one keeps the link's name until it can.
pub(crate) fn unreachable_root(root: &Path) -> io::Result<PathBuf> {
    let abs = std::path::absolute(root)?;
    let mut p = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::ParentDir => {
                p.pop();
            }
            Component::CurDir => {}
            c => p.push(c),
        }
    }
    #[cfg(windows)]
    if let Some(share) = mapped_share(&p) {
        let mut out = share;
        out.extend(p.components().skip(2));
        return Ok(out);
    }
    Ok(p)
}

/// The share a drive letter (`Z:\\`) is a network drive for, connected or remembered.
#[cfg(windows)]
pub(crate) fn network_drive(letter: &str) -> Option<PathBuf> {
    let w = oskit::wide(letter);
    // SAFETY: `w` is NUL-terminated.
    let t = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(w.as_ptr()) };
    // DRIVE_REMOTE, or DRIVE_NO_ROOT_DIR for a remembered drive not connected now.
    if t != 4 && t != 1 {
        return None;
    }
    mapped_share(Path::new(letter))
}

/// Whether `p`, normalised, is on a drive of this computer, by its name and what Windows says of
/// its letter. Neither the drive nor a server is asked: one out of reach can take long to answer.
#[cfg(windows)]
pub(crate) fn on_own_drive(p: &Path) -> bool {
    use std::path::Prefix;
    let Some(Component::Prefix(x)) = p.components().next() else {
        return false;
    };
    match x.kind() {
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
            let w = oskit::wide(format!(r"{}:\", d as char));
            // SAFETY: `w` is NUL-terminated.
            let t = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(w.as_ptr()) };
            // As in `network_drive`.
            t != 4 && t != 1
        }
        // One without a letter.
        Prefix::Verbatim(v) => v.to_str().is_some_and(|v| v.starts_with("Volume{")),
        _ => false,
    }
}

/// The share a path's drive letter is mapped to (`\\server\share`), if it is a mapped drive.
#[cfg(windows)]
fn mapped_share(p: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::path::Prefix;
    let Some(Component::Prefix(x)) = p.components().next() else {
        return None;
    };
    let Prefix::Disk(d) = x.kind() else {
        return None;
    };
    let local = oskit::wide(format!("{}:", d as char));
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `local` is NUL-terminated and `buf` holds `len` units.
    let r = unsafe {
        windows_sys::Win32::NetworkManagement::WNet::WNetGetConnectionW(
            local.as_ptr(),
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    // NO_ERROR, or ERROR_CONNECTION_UNAVAIL: remembered, not connected now.
    if r != 0 && r != 1201 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let share = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
    share.to_str()?.starts_with(r"\\").then_some(share)
}

/// A time as Unix seconds, the unit of the index's modified column.
pub fn seconds(t: io::Result<SystemTime>) -> i64 {
    match t {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs_f64().ceil() as i64),
        },
        Err(_) => 0,
    }
}

/// Where the times of Windows' file systems, in 100 ns, have 1970.
const TO_UNIX: u64 = 116_444_736_000_000_000;

/// 100 ns intervals since 1601 as a `SystemTime`, as std converts a `FILETIME`. A time past
/// what `SystemTime` holds (a corrupt one from the share; Windows' own stops at 2^63
/// intervals) is the Unix epoch, rather than a panic.
pub(crate) fn system_time(intervals: u64) -> SystemTime {
    let since = |n: u64| Duration::new(n / 10_000_000, ((n % 10_000_000) * 100) as u32);
    if intervals >= TO_UNIX {
        UNIX_EPOCH.checked_add(since(intervals - TO_UNIX))
    } else {
        UNIX_EPOCH.checked_sub(since(TO_UNIX - intervals))
    }
    .unwrap_or(UNIX_EPOCH)
}

/// `t` as `system_time` takes it; one before 1601 is 0.
pub(crate) fn intervals(t: SystemTime) -> u64 {
    let n = |d: Duration| u64::try_from(d.as_nanos() / 100).unwrap_or(u64::MAX);
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => TO_UNIX.saturating_add(n(d)),
        Err(e) => TO_UNIX.saturating_sub(n(e.duration())),
    }
}

/// The time `seconds` gives `t` for, as `intervals` has it.
pub(crate) fn intervals_of(t: i64) -> u64 {
    let n = i128::from(TO_UNIX) + i128::from(t) * 10_000_000;
    u64::try_from(n.max(0)).unwrap_or(u64::MAX - 1)
}

/// Take `p` and every path beneath it out of `set`.
pub(crate) fn take_under(set: &mut BTreeSet<PathBuf>, p: &Path) {
    let from = (Bound::Included(p), Bound::Unbounded);
    let under = set.range::<Path, _>(from).take_while(|q| q.starts_with(p));
    for q in under.cloned().collect::<Vec<_>>() {
        set.remove(&q);
    }
}

#[cfg(test)]
mod time_tests {
    use super::*;

    /// Times std cannot hold become the Unix epoch, not a panic; the rest convert exactly.
    #[test]
    fn times_past_what_std_holds_do_not_panic() {
        // Unix holds 2^63 seconds, Windows 2^63 intervals.
        #[cfg(windows)]
        assert_eq!(system_time(u64::MAX), UNIX_EPOCH);
        let _ = system_time(u64::MAX);
        assert_eq!(system_time(TO_UNIX), UNIX_EPOCH);
        let second = UNIX_EPOCH + Duration::from_secs(1);
        assert_eq!(system_time(TO_UNIX + 10_000_000), second);
        for t in [0, 1, TO_UNIX - 7, TO_UNIX, TO_UNIX + 12_345_678] {
            assert_eq!(intervals(system_time(t)), t);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_root_out_of_reach_is_kept_and_one_gone_fails() {
        let d = testkit::TempDir::new();
        let base = normalise(d.path()).unwrap();
        let (nas, here) = (base.join("nas"), base.join("here"));
        std::fs::create_dir(&here).unwrap();
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((nas.clone(), io::ErrorKind::NotConnected));
        assert!(normalise(&nas).is_err());
        let r = roots(&[here.clone(), base.join("x/../nas")], false).unwrap();
        assert_eq!(r.roots, vec![here.clone(), nas.clone()]);
        assert_eq!(r.unresolved, vec![nas.clone()]);
        // Not there, under a folder that is: gone, which fails as before.
        assert!(roots(&[here.clone(), base.join("missing")], false).is_err());
        // Unless the roots are places, where it is waited for.
        let r = roots(&[here.clone(), base.join("missing")], true).unwrap();
        assert_eq!(r.roots, vec![here, base.join("missing")]);
        assert_eq!(r.unresolved, vec![base.join("missing")]);
        assert_eq!(r.gone, vec![base.join("missing")]);
        crate::net::FAULTS
            .lock()
            .unwrap()
            .retain(|(p, _)| p != &nas);
    }

    #[cfg(unix)]
    #[test]
    fn unix_components() {
        assert_eq!(
            components(Path::new("/home/u")),
            vec![b"home".to_vec(), b"u".to_vec()]
        );
        assert!(components(Path::new("/")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn paths_not_yet_there_normalise_through_what_is() {
        let d = testkit::TempDir::new();
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, d.path().join("link")).unwrap();
        assert_eq!(
            normalise_lenient(&d.path().join("link/not-yet/f.tmp")),
            normalise(&real).unwrap().join("not-yet/f.tmp")
        );
        assert_eq!(
            normalise_lenient(Path::new("nowhere")),
            Path::new("nowhere")
        );
    }

    /// Against comparing each path with every other, over names that sort around a separator.
    #[test]
    fn outermost_only_keeps_what_is_inside_no_other() {
        let names = ["a", "a.b", "a b", "a-", "b", "ab"];
        let mut all: Vec<PathBuf> = Vec::new();
        for a in names {
            for b in names {
                all.push(Path::new("/").join(a));
                all.push(Path::new("/").join(a).join(b));
                all.push(Path::new("/").join(a).join(b).join("c"));
            }
        }
        let mut x = 1u64;
        for _ in 0..500 {
            let mut some: Vec<PathBuf> = Vec::new();
            for p in &all {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                if x >> 61 == 0 {
                    some.push(p.clone());
                }
            }
            let mut expect: Vec<PathBuf> = some
                .iter()
                .filter(|p| !some.iter().any(|o| o != *p && p.starts_with(o)))
                .cloned()
                .collect();
            expect.sort();
            expect.dedup();
            assert_eq!(outermost_only(some), expect);
        }
    }

    #[cfg(unix)]
    #[test]
    fn nested_roots_are_dropped() {
        let d = testkit::TempDir::new();
        let a = d.path().join("a");
        std::fs::create_dir_all(a.join("b")).unwrap();
        let r = roots(&[a.join("b"), a.clone(), a.clone()], false).unwrap();
        assert_eq!(r.roots, vec![normalise(&a).unwrap()]);
        // One that did not resolve is not known to be inside: it may be a link to elsewhere.
        let (a, l) = (PathBuf::from("/a"), PathBuf::from("/a/l"));
        let kept = outermost(
            [a.join("b"), l.clone(), a.clone()],
            std::slice::from_ref(&l),
        );
        assert_eq!(kept, vec![a, l]);
    }

    #[test]
    fn real_roots_are_named_as_the_index_names_them() {
        let d = testkit::TempDir::new();
        let base = normalise(d.path()).unwrap();
        let (a, gone) = (base.join("a"), base.join("gone"));
        std::fs::create_dir_all(a.join("b")).unwrap();
        std::os::unix::fs::symlink(&a, base.join("way")).unwrap();
        let typed = [base.join("way"), a.join("b"), gone.clone()];
        assert_eq!(real_roots(&typed), [a, gone]);
        assert!(real_roots(&[]).is_empty());
    }

    /// A root reached through a link is gone, or out of reach, as what the link leads to is.
    #[cfg(unix)]
    #[test]
    fn a_root_through_a_link_is_judged_by_where_it_leads() {
        let d = testkit::TempDir::new();
        let base = normalise(d.path()).unwrap();
        // A link that leads to itself cannot be followed, and not for want of a folder: as
        // with a link to a share that is offline.
        let (hop, via) = (base.join("hop"), base.join("via"));
        std::os::unix::fs::symlink(&hop, &hop).unwrap();
        std::os::unix::fs::symlink(&hop, &via).unwrap();
        let dangling = base.join("dangling");
        std::os::unix::fs::symlink(base.join("deleted"), &dangling).unwrap();
        assert!(std::fs::symlink_metadata(&via).is_ok());
        assert!(std::fs::symlink_metadata(&dangling).is_ok());
        let e = std::fs::metadata(&via).unwrap_err();
        assert_ne!(e.kind(), io::ErrorKind::NotFound);

        // Out of reach: kept under the link's name, and not dropped as inside `base`.
        let r = roots(&[base.clone(), via.clone()], false).unwrap();
        assert_eq!(r.roots, vec![base.clone(), via.clone()]);
        assert_eq!(r.unresolved, vec![via]);
        // Leads to a folder that is not there: gone, which fails as before.
        assert!(roots(&[base.clone(), dangling], false).is_err());

        // Leads below a folder that is not there (a drive not plugged in): out of reach, as
        // the same folder named directly is.
        let photos = base.join("usb/photos");
        let link = base.join("photos");
        std::os::unix::fs::symlink(&photos, &link).unwrap();
        assert!(!base.join("usb").exists());
        for r in [&photos, &link] {
            let got = roots(std::slice::from_ref(r), false).unwrap();
            assert_eq!(got.unresolved, vec![r.clone()], "{}", r.display());
        }
        // Relative, through two links.
        let rel = base.join("rel");
        std::os::unix::fs::symlink("photos", &rel).unwrap();
        assert_eq!(through_links(&rel), photos);
        assert_eq!(
            roots(std::slice::from_ref(&rel), false).unwrap().unresolved,
            vec![rel.clone()]
        );
    }
}
