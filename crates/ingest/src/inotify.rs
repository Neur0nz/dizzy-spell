//! The watches on Linux and Android: inotify, one watch per folder, without notify's
//! bookkeeping.
//!
//! notify's inotify watcher keeps several copies of every watched folder's path (a map from
//! path to watch, one from watch to paths, the path it was asked for, its absolute form, and a
//! set for its walks): about 700 bytes a folder, 170 MiB of the tiny profile's 230-330 MiB for
//! a tree of 249k folders. The watcher here keeps
//! each folder's name once, in a tree (`Tree`), and a number per watch.
//!
//! It reports what notify reported for a folder watched alone (`watch_non_recursive`), with
//! the same event kinds, so that `Run::note` reads both alike: created and removed entries,
//! renames (`From` and `To`; not `Both` for the pair after them, which says nothing new),
//! changed contents and attributes, a written
//! file closed, the folder itself removed or moved, its file system unmounted, and an overflow
//! of the kernel's queue as a rescan. Unlike notify it drops no watch on its own when a folder
//! moves away: `Watches::forget` unwatches what a removal or rename names, as it did with
//! notify. When the kernel drops a watch itself (`IN_IGNORED`: the folder is gone), its
//! number is forgotten here. An overflow can lose any of that, so after one `recheck` asks
//! after every watch.
//!
//! Watches are added straight from the walk's threads, a system call each, with no round trip
//! to another thread; the reading thread only turns events into paths.

use crate::watch::Outbox;
use notify::event::{
    AccessKind, AccessMode, CreateKind, DataChange, Flag, MetadataKind, ModifyKind, RemoveKind,
    RenameMode,
};
use notify::{Event, EventKind};
use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use std::thread::JoinHandle;

/// A watch's number, as the kernel gives it.
pub(crate) type Wd = i32;

/// What each watch asks the kernel for: notify's mask for `EventKindMask::CORE |
/// ACCESS_CLOSE` on a folder watched alone, which requests its own removal and move too.
const MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_MODIFY
    | libc::IN_ATTRIB
    | libc::IN_CLOSE_WRITE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR
    | libc::IN_DONT_FOLLOW;

/// Why a watch was not added.
#[derive(Debug)]
pub(crate) enum AddError {
    /// The user's watch limit is reached (`ENOSPC`): no later watch will be added either.
    Full,
    /// This folder cannot be watched: gone, not a folder, not readable.
    Other,
}

/// The folders watched, as a tree of names: a folder's path is its parent's and its own name,
/// so each name is kept once rather than in every path beneath it. For 55k folders, full paths
/// kept as `Arc<Path>`, with a map from each watch to its path and the watcher's own ordered
/// map back, took about 11 MB; the tree takes a fraction of that.
///
/// A node is a folder with a watch, or one on the way to such a folder. A folder reached by two
/// paths (a bind mount inside a root) is one watch with two nodes.
#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
    /// Nodes no longer used, for the next ones.
    free: Vec<u32>,
    /// Every node's name, one after another.
    names: Vec<u8>,
    /// Bytes of `names` that no node uses any more.
    garbage: usize,
    /// The nodes with a watch.
    watched: usize,
}

/// No watch.
const NONE: Wd = -1;

/// The two nodes every tree starts with: the root folder, and what relative paths hang from.
const ROOT: u32 = 0;
const RELATIVE: u32 = 1;

struct Node {
    parent: u32,
    wd: Wd,
    name: (u32, u32),
    /// The children, in the order of their names.
    kids: Vec<u32>,
}

impl Tree {
    fn ready(&mut self) {
        if self.nodes.is_empty() {
            for parent in [ROOT, RELATIVE] {
                self.nodes.push(Node {
                    parent,
                    wd: NONE,
                    name: (0, 0),
                    kids: Vec::new(),
                });
            }
        }
    }

    fn name(&self, n: u32) -> &[u8] {
        let (at, len) = self.nodes[n as usize].name;
        &self.names[at as usize..(at + len) as usize]
    }

    /// The node for each part of `path`, from the root: the parent to start under, and each
    /// part's name.
    fn parts(path: &Path) -> (u32, impl Iterator<Item = &[u8]>) {
        let start = if path.has_root() { ROOT } else { RELATIVE };
        let names = path.components().filter_map(|c| match c {
            std::path::Component::RootDir | std::path::Component::Prefix(_) => None,
            c => Some(c.as_os_str().as_bytes()),
        });
        (start, names)
    }

    fn kid(&self, parent: u32, name: &[u8]) -> Result<usize, usize> {
        self.nodes[parent as usize]
            .kids
            .binary_search_by(|&k| self.name(k).cmp(name))
    }

    /// The node of `path`, if it has one.
    fn find(&self, path: &Path) -> Option<u32> {
        if self.nodes.is_empty() {
            return None;
        }
        let (mut n, names) = Self::parts(path);
        for name in names {
            let i = self.kid(n, name).ok()?;
            n = self.nodes[n as usize].kids[i];
        }
        Some(n)
    }

    /// The node of `path`, made with any missing on the way.
    fn insert(&mut self, path: &Path) -> u32 {
        self.ready();
        let (mut n, names) = Self::parts(path);
        for name in names {
            n = match self.kid(n, name) {
                Ok(i) => self.nodes[n as usize].kids[i],
                Err(i) => {
                    let at = self.names.len() as u32;
                    self.names.extend_from_slice(name);
                    let node = Node {
                        parent: n,
                        wd: NONE,
                        name: (at, name.len() as u32),
                        kids: Vec::new(),
                    };
                    let id = match self.free.pop() {
                        Some(id) => {
                            self.nodes[id as usize] = node;
                            id
                        }
                        None => {
                            self.nodes.push(node);
                            (self.nodes.len() - 1) as u32
                        }
                    };
                    self.nodes[n as usize].kids.insert(i, id);
                    id
                }
            };
        }
        n
    }

    fn path(&self, mut n: u32) -> PathBuf {
        let mut names = Vec::new();
        while n != ROOT && n != RELATIVE {
            names.push(self.name(n));
            n = self.nodes[n as usize].parent;
        }
        let mut p = PathBuf::from(if n == ROOT { "/" } else { "" });
        for name in names.into_iter().rev() {
            p.push(OsStr::from_bytes(name));
        }
        p
    }

    fn set_wd(&mut self, n: u32, wd: Wd) {
        let was = std::mem::replace(&mut self.nodes[n as usize].wd, wd);
        match (was == NONE, wd == NONE) {
            (true, false) => self.watched += 1,
            (false, true) => self.watched -= 1,
            _ => {}
        }
    }

    /// `n` and the nodes beneath it.
    fn subtree(&self, n: u32) -> Vec<u32> {
        let mut out = vec![n];
        let mut i = 0;
        while i < out.len() {
            out.extend_from_slice(&self.nodes[out[i] as usize].kids);
            i += 1;
        }
        out
    }

    /// Drop `n` and everything beneath it, and then each folder above it left with neither a
    /// watch nor children.
    fn cut(&mut self, n: u32) {
        if n == ROOT || n == RELATIVE {
            for k in std::mem::take(&mut self.nodes[n as usize].kids) {
                self.drop_nodes(k);
            }
            return;
        }
        let parent = self.nodes[n as usize].parent;
        if let Ok(i) = self.kid(parent, self.name(n)) {
            self.nodes[parent as usize].kids.remove(i);
        }
        self.drop_nodes(n);
        let mut p = parent;
        while p != ROOT && p != RELATIVE {
            let node = &self.nodes[p as usize];
            if node.wd != NONE || !node.kids.is_empty() {
                break;
            }
            let up = node.parent;
            if let Ok(i) = self.kid(up, self.name(p)) {
                self.nodes[up as usize].kids.remove(i);
            }
            self.drop_nodes(p);
            p = up;
        }
        self.compact();
    }

    fn drop_nodes(&mut self, n: u32) {
        for m in self.subtree(n) {
            self.set_wd(m, NONE);
            let node = &mut self.nodes[m as usize];
            self.garbage += node.name.1 as usize;
            node.name = (0, 0);
            node.kids = Vec::new();
            self.free.push(m);
        }
    }

    /// Write the names again without those no node uses, once they are most of them.
    fn compact(&mut self) {
        if self.garbage < 4096 || self.garbage * 2 < self.names.len() {
            return;
        }
        let free: std::collections::HashSet<u32> = self.free.iter().copied().collect();
        let mut names = Vec::with_capacity(self.names.len() - self.garbage);
        for (i, node) in self.nodes.iter_mut().enumerate() {
            if i < 2 || free.contains(&(i as u32)) {
                continue;
            }
            let (at, len) = node.name;
            let to = names.len() as u32;
            names.extend_from_slice(&self.names[at as usize..(at + len) as usize]);
            node.name = (to, len);
        }
        self.names = names;
        self.garbage = 0;
        // With every free node at the end, the list can shrink too.
        while self.nodes.len() > 2 && free.contains(&((self.nodes.len() - 1) as u32)) {
            self.nodes.pop();
        }
        let len = self.nodes.len() as u32;
        self.free.retain(|&f| f < len);
    }
}

/// The watches and the folders they stand for: almost always one each, but a folder reached by
/// two paths is one watch with two.
#[derive(Default)]
struct Map {
    tree: Tree,
    by_wd: HashMap<Wd, u32>,
    /// Further nodes of a watch in `by_wd`; almost always empty.
    aliases: HashMap<Wd, Vec<u32>>,
}

impl Map {
    fn paths(&self, wd: Wd) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self
            .by_wd
            .get(&wd)
            .map(|&n| self.tree.path(n))
            .into_iter()
            .collect();
        if let Some(a) = self.aliases.get(&wd) {
            v.extend(a.iter().map(|&n| self.tree.path(n)));
        }
        v
    }

    /// Stop `node` standing for `wd`: whether the kernel's watch should go, no other node
    /// standing for it.
    fn unlink(&mut self, wd: Wd, node: u32) -> bool {
        let Some(&first) = self.by_wd.get(&wd) else {
            return false;
        };
        if let Some(a) = self.aliases.get_mut(&wd) {
            if first == node {
                let next = a.remove(0);
                self.by_wd.insert(wd, next);
            } else {
                a.retain(|&n| n != node);
            }
            if a.is_empty() {
                self.aliases.remove(&wd);
            }
            return false;
        }
        if first != node {
            return false;
        }
        self.by_wd.remove(&wd);
        true
    }
}

struct Inner {
    fd: OwnedFd,
    map: Mutex<Map>,
}

/// An inotify instance and the thread that reads it. Dropping it stops the thread and closes
/// the instance, which removes its watches.
pub(crate) struct Inotify {
    inner: Arc<Inner>,
    /// Written to stop the reading thread.
    wake: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

impl Inotify {
    /// A new instance whose events go to `tx`.
    pub(crate) fn new(tx: Outbox) -> io::Result<Inotify> {
        // SAFETY: plain system calls; each result is checked before it is owned.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened and nothing else owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: as above.
        let wake = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if wake < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `wake` was just opened and nothing else owns it.
        let wake = unsafe { OwnedFd::from_raw_fd(wake) };
        let inner = Arc::new(Inner {
            fd,
            map: Mutex::new(Map::default()),
        });
        let (r, w) = (Arc::clone(&inner), wake.as_raw_fd());
        let thread = std::thread::Builder::new()
            .name("dizzy-inotify".into())
            .spawn(move || read_loop(&r, w, &tx))?;
        Ok(Inotify {
            inner,
            wake,
            thread: Some(thread),
        })
    }

    /// Watch the folder at `path`. Returns its watch, and whether `path` was not watched
    /// already.
    ///
    /// The watch is in place before its path is recorded, so the reading thread drops events
    /// it reads in between (it cannot name them). Every caller lists the folder, or reads its
    /// time, after this returns, which sees any change those events stood for. Holding the map
    /// across the system call would close the gap but make the walk's threads wait on each
    /// other.
    pub(crate) fn add(&self, path: &Path) -> Result<(Wd, bool), AddError> {
        let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| AddError::Other)?;
        // SAFETY: `c` is a valid C string for the call's length; the fd is open.
        let wd = unsafe { libc::inotify_add_watch(self.inner.fd.as_raw_fd(), c.as_ptr(), MASK) };
        if wd < 0 {
            let e = io::Error::last_os_error();
            return Err(if e.raw_os_error() == Some(libc::ENOSPC) {
                AddError::Full
            } else {
                AddError::Other
            });
        }
        let mut m = self.inner.map.lock().unwrap();
        let node = m.tree.insert(path);
        let was = m.tree.nodes[node as usize].wd;
        if was == wd {
            return Ok((wd, false));
        }
        if was != NONE {
            // The path was watched as another folder (it was replaced): that watch goes.
            Self::drop_watch(&self.inner.fd, &mut m, was, node);
        }
        m.tree.set_wd(node, wd);
        match m.by_wd.get(&wd) {
            None => {
                m.by_wd.insert(wd, node);
            }
            Some(&first) if first == node => {}
            Some(_) => {
                let a = m.aliases.entry(wd).or_default();
                if !a.contains(&node) {
                    a.push(node);
                }
            }
        }
        Ok((wd, was == NONE))
    }

    /// Whether `path` has a watch: added, and not removed or forgotten since. A watch the
    /// kernel dropped on its own (its folder is gone) counts until it is forgotten.
    pub(crate) fn is_watched(&self, path: &Path) -> bool {
        let m = self.inner.map.lock().unwrap();
        m.tree
            .find(path)
            .is_some_and(|n| m.tree.nodes[n as usize].wd != NONE)
    }

    /// How many paths have a watch.
    pub(crate) fn watched(&self) -> usize {
        self.inner.map.lock().unwrap().tree.watched
    }

    /// Stop watching `path` and every folder beneath it: how many watched paths that was.
    pub(crate) fn forget(&self, path: &Path) -> usize {
        let mut m = self.inner.map.lock().unwrap();
        let Some(top) = m.tree.find(path) else {
            return 0;
        };
        let watched: Vec<(u32, Wd)> = m
            .tree
            .subtree(top)
            .into_iter()
            .map(|n| (n, m.tree.nodes[n as usize].wd))
            .filter(|&(_, wd)| wd != NONE)
            .collect();
        for &(n, wd) in &watched {
            Self::drop_watch(&self.inner.fd, &mut m, wd, n);
        }
        m.tree.cut(top);
        watched.len()
    }

    /// Ask the system after every watch, once events were lost: the end of a watched folder may
    /// have been among them. The folders that are gone, or that a new one took the place of
    /// which cannot be watched, are returned, for `forget`; of those beneath one another, the
    /// upper alone. A new folder in the place of another is watched instead of it.
    pub(crate) fn recheck(&self) -> Vec<PathBuf> {
        let mut gone: std::collections::BTreeSet<PathBuf> = Default::default();
        let nodes = self.inner.map.lock().unwrap().tree.nodes.len();
        for n in 0..nodes as u32 {
            // The lock is let go of in between: walks may be adding watches.
            let path = {
                let m = self.inner.map.lock().unwrap();
                match m.tree.nodes.get(n as usize) {
                    Some(node) if node.wd != NONE => m.tree.path(n),
                    _ => continue,
                }
            };
            if path.ancestors().any(|a| gone.contains(a)) {
                continue;
            }
            // Watching a folder that is watched already changes nothing.
            let there = match self.add(&path) {
                Ok(_) => true,
                Err(AddError::Full) => false,
                // One that may no longer be read is still watched as before.
                Err(AddError::Other) => std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()),
            };
            if !there {
                gone.insert(path);
            }
        }
        let upper = |p: &&PathBuf| !p.ancestors().skip(1).any(|a| gone.contains(a));
        gone.iter().filter(upper).cloned().collect()
    }

    /// Stop watching `path`, watched as `wd`. The kernel's watch goes when no other path
    /// stands for it. A watch the kernel already dropped is no error.
    #[cfg(test)]
    pub(crate) fn remove(&self, wd: Wd, path: &Path) {
        let mut m = self.inner.map.lock().unwrap();
        let Some(n) = m
            .tree
            .find(path)
            .filter(|&n| m.tree.nodes[n as usize].wd == wd)
        else {
            return;
        };
        Self::drop_watch(&self.inner.fd, &mut m, wd, n);
        if m.tree.nodes[n as usize].kids.is_empty() {
            m.tree.cut(n);
        }
    }

    /// `node` no longer stands for `wd`; the kernel's watch goes with the last path for it.
    fn drop_watch(fd: &OwnedFd, m: &mut Map, wd: Wd, node: u32) {
        m.tree.set_wd(node, NONE);
        if m.unlink(wd, node) {
            // SAFETY: plain system call on an open fd; EINVAL (already dropped) is ignored.
            // Bionic takes the watch as u32, glibc and musl as i32.
            #[allow(clippy::useless_conversion)]
            unsafe {
                libc::inotify_rm_watch(fd.as_raw_fd(), wd.try_into().unwrap_or_default())
            };
        }
    }

    /// Every path watched now. For tests.
    #[cfg(test)]
    pub(crate) fn watched_paths(&self) -> Vec<PathBuf> {
        let m = self.inner.map.lock().unwrap();
        m.by_wd
            .values()
            .chain(m.aliases.values().flatten())
            .map(|&n| m.tree.path(n))
            .collect()
    }
}

impl Drop for Inotify {
    fn drop(&mut self) {
        let one: u64 = 1;
        // SAFETY: writes 8 bytes from a live u64 to an open eventfd.
        unsafe {
            libc::write(
                self.wake.as_raw_fd(),
                (&one as *const u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The pause after an unexpected error of `poll` or `read`, so that one that persists does not
/// spin.
const ERROR_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

/// Wait for events and send them on, until `wake` is written or the receiver is gone.
fn read_loop(inner: &Inner, wake: i32, tx: &Outbox) {
    // Aligned for `inotify_event`, and large enough for many events of a full name each.
    let mut buf = vec![0u64; 8192];
    loop {
        let mut fds = [
            libc::pollfd {
                fd: inner.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` is a live array of two pollfd.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if n < 0 {
            // Not expected beyond EINTR; keep watching rather than end the watcher, which the
            // run loop would take for a shutdown.
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                std::thread::sleep(ERROR_PAUSE);
            }
            continue;
        }
        if fds[1].revents != 0 {
            return;
        }
        loop {
            let bytes = std::mem::size_of_val(buf.as_slice());
            // SAFETY: reads at most `bytes` into the live buffer.
            let got = unsafe { libc::read(inner.fd.as_raw_fd(), buf.as_mut_ptr().cast(), bytes) };
            if got < 0 {
                let e = io::Error::last_os_error();
                match e.kind() {
                    io::ErrorKind::WouldBlock => break,
                    io::ErrorKind::Interrupted => continue,
                    // Reported, as notify did (`Run::note` walks again what it may have lost),
                    // and the watcher goes on.
                    _ => {
                        if !tx.send(Err(notify::Error::io(e))) {
                            return;
                        }
                        std::thread::sleep(ERROR_PAUSE);
                        break;
                    }
                }
            }
            // SAFETY: the kernel wrote `got` bytes into the buffer, which is u64 aligned.
            let data =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), got as usize) };
            for ev in parse(data) {
                for e in translate(&ev, &inner.map) {
                    if !tx.send(e) {
                        return;
                    }
                }
            }
        }
    }
}

/// One event as read.
struct Raw<'a> {
    wd: Wd,
    mask: u32,
    name: Option<&'a OsStr>,
}

/// The events in what one read returned.
fn parse(mut data: &[u8]) -> Vec<Raw<'_>> {
    const HEAD: usize = std::mem::size_of::<libc::inotify_event>();
    let mut out = Vec::new();
    while data.len() >= HEAD {
        let u = |i: usize| u32::from_ne_bytes(data[i..i + 4].try_into().unwrap());
        let (wd, mask, len) = (u(0) as i32, u(4), u(12) as usize);
        let Some(name) = data.get(HEAD..HEAD + len) else {
            break;
        };
        // The name is padded with NULs to an aligned length.
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        let name = (end > 0).then(|| OsStr::from_bytes(&name[..end]));
        out.push(Raw { wd, mask, name });
        data = &data[HEAD + len..];
    }
    out
}

/// What notify reported for `ev` on a folder watched alone.
fn translate(ev: &Raw<'_>, map: &Mutex<Map>) -> Vec<notify::Result<Event>> {
    let has = |bit: u32| ev.mask & bit != 0;
    let mut out = Vec::new();
    if has(libc::IN_Q_OVERFLOW) {
        out.push(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
    }
    if has(libc::IN_IGNORED) {
        // The kernel dropped the watch: the folder is gone, or its file system unmounted.
        let mut m = map.lock().unwrap();
        m.by_wd.remove(&ev.wd);
        m.aliases.remove(&ev.wd);
        return out;
    }
    let bases = map.lock().unwrap().paths(ev.wd);
    let dir = has(libc::IN_ISDIR);
    for base in bases {
        let path = match ev.name {
            Some(n) => base.join(n),
            None => base,
        };
        let mut push = |kind: EventKind| out.push(Ok(Event::new(kind).add_path(path.clone())));
        if has(libc::IN_MOVED_TO) {
            push(EventKind::Modify(ModifyKind::Name(RenameMode::To)));
        }
        if has(libc::IN_MOVED_FROM) || has(libc::IN_MOVE_SELF) {
            push(EventKind::Modify(ModifyKind::Name(RenameMode::From)));
        }
        if has(libc::IN_CREATE) {
            push(EventKind::Create(if dir {
                CreateKind::Folder
            } else {
                CreateKind::File
            }));
        }
        if has(libc::IN_DELETE) {
            push(EventKind::Remove(if dir {
                RemoveKind::Folder
            } else {
                RemoveKind::File
            }));
        }
        if has(libc::IN_DELETE_SELF) {
            push(EventKind::Remove(RemoveKind::Folder));
        }
        if has(libc::IN_MODIFY) {
            push(EventKind::Modify(ModifyKind::Data(DataChange::Any)));
        }
        if has(libc::IN_CLOSE_WRITE) {
            push(EventKind::Access(AccessKind::Close(AccessMode::Write)));
        }
        if has(libc::IN_ATTRIB) {
            push(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)));
        }
        if has(libc::IN_UNMOUNT) {
            out.push(Ok(Event::new(EventKind::Remove(RemoveKind::Other))
                .add_path(path)
                .set_info("unmount")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{inbox, Inbox};
    use std::time::{Duration, Instant};

    /// The events received until `until` holds for them, or 5 s.
    fn wait(rx: &Inbox, until: impl Fn(&[Event]) -> bool) -> Vec<Event> {
        let mut got = Vec::new();
        let began = Instant::now();
        while !until(&got) && began.elapsed() < Duration::from_secs(5) {
            if let Some(e) = rx.recv_timeout(Duration::from_millis(50)) {
                got.push(e.unwrap());
            }
        }
        got
    }

    fn has(evs: &[Event], kind: EventKind, path: &Path) -> bool {
        evs.iter()
            .any(|e| e.kind == kind && e.paths.iter().any(|p| p == path))
    }

    #[test]
    fn reports_what_notify_reported_for_a_folder_watched_alone() {
        let d = testkit::TempDir::new();
        let root = d.path().to_path_buf();
        let (tx, rx) = inbox();
        let ino = Inotify::new(tx).unwrap();
        let (wd, new) = ino.add(&root).unwrap();
        assert!(new && ino.is_watched(&root));

        let f = root.join("f.txt");
        std::fs::write(&f, b"x").unwrap();
        let close = EventKind::Access(AccessKind::Close(AccessMode::Write));
        let evs = wait(&rx, |e| has(e, close, &f));
        assert!(
            has(&evs, EventKind::Create(CreateKind::File), &f),
            "{evs:?}"
        );
        assert!(has(&evs, close, &f), "{evs:?}");

        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let mk = EventKind::Create(CreateKind::Folder);
        assert!(has(&wait(&rx, |e| has(e, mk, &sub)), mk, &sub));

        let g = root.join("g.txt");
        std::fs::rename(&f, &g).unwrap();
        let to = EventKind::Modify(ModifyKind::Name(RenameMode::To));
        let evs = wait(&rx, |e| has(e, to, &g));
        assert!(has(
            &evs,
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            &f
        ));
        assert!(has(&evs, to, &g));

        // A watched folder removed: its own removal is reported, and its watch forgotten once
        // the kernel drops it.
        let (_, _) = ino.add(&sub).unwrap();
        assert_eq!(ino.watched_paths().len(), 2);
        std::fs::remove_dir(&sub).unwrap();
        let rm = EventKind::Remove(RemoveKind::Folder);
        let evs = wait(&rx, |e| e.iter().filter(|e| e.kind == rm).count() >= 2);
        assert_eq!(evs.iter().filter(|e| e.kind == rm).count(), 2, "{evs:?}");
        let began = Instant::now();
        while ino.watched_paths().len() > 1 && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(ino.watched_paths(), vec![root.clone()]);

        // Unwatched, nothing more is reported.
        ino.remove(wd, &root);
        assert!(ino.watched_paths().is_empty());
        while rx.recv_timeout(Duration::from_millis(100)).is_some() {}
        std::fs::write(root.join("late"), b"").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_none());
    }

    #[test]
    fn a_folder_reached_by_two_paths_keeps_its_watch_until_both_go() {
        let d = testkit::TempDir::new();
        let (tx, _rx) = inbox();
        let ino = Inotify::new(tx).unwrap();
        let a = d.path().join("a");
        std::fs::create_dir(&a).unwrap();
        // The same folder by a second spelling: one watch, two paths.
        let b = a.join("../a");
        let (w1, _) = ino.add(&a).unwrap();
        let (w2, _) = ino.add(&b).unwrap();
        assert_eq!(w1, w2);
        assert_eq!(ino.watched_paths().len(), 2);
        // Adding a path again adds nothing.
        assert!(!ino.add(&a).unwrap().1);
        assert_eq!(ino.watched(), 2);
        ino.remove(w1, &a);
        assert_eq!(ino.watched_paths(), vec![b.clone()]);
        ino.remove(w2, &b);
        assert!(ino.watched_paths().is_empty());
    }

    #[test]
    fn the_tree_keeps_each_name_once_and_forgets_whole_branches() {
        let mut t = Tree::default();
        let paths: Vec<PathBuf> = (0..3000)
            .map(|i| PathBuf::from(format!("/home/u/{}/d{}/e{i}", i % 7, i % 50)))
            .collect();
        for (i, p) in paths.iter().enumerate() {
            let n = t.insert(p);
            t.set_wd(n, i as Wd);
            assert_eq!(&t.path(n), p);
        }
        assert_eq!(t.watched, paths.len());
        for (i, p) in paths.iter().enumerate() {
            assert_eq!(t.nodes[t.find(p).unwrap() as usize].wd, i as Wd);
        }
        assert_eq!(t.find(Path::new("/home/u/9")), None);
        // A relative path is its own.
        let r = t.insert(Path::new("home/u"));
        assert_eq!(t.path(r), PathBuf::from("home/u"));
        assert_ne!(Some(r), t.find(Path::new("/home/u")));
        // Forgetting branches until the names are compacted.
        let all = t.names.len();
        for d in 0..7 {
            let top = t.find(Path::new(&format!("/home/u/{d}"))).unwrap();
            t.cut(top);
        }
        assert_eq!(t.watched, 0);
        assert!(
            t.names.len() - t.garbage < 16,
            "{} {}",
            t.names.len(),
            t.garbage
        );
        assert!(t.names.len() < all / 4, "{} of {all}", t.names.len());
        // `/home/u` had only the branches cut, and goes with them.
        assert_eq!(t.find(Path::new("/home")), None);
        assert_eq!(
            t.path(t.find(Path::new("home/u")).unwrap()),
            PathBuf::from("home/u")
        );
        // Nodes freed are used again.
        let before = t.nodes.len();
        for p in &paths[..100] {
            t.insert(p);
        }
        assert_eq!(t.nodes.len(), before);
    }

    #[test]
    fn forgetting_a_folder_unwatches_it_and_what_is_beneath() {
        let d = testkit::TempDir::new();
        let (tx, _rx) = inbox();
        let ino = Inotify::new(tx).unwrap();
        let a = d.path().join("a");
        let b = a.join("b");
        std::fs::create_dir_all(&b).unwrap();
        let other = d.path().join("c");
        std::fs::create_dir(&other).unwrap();
        for p in [&a, &b, &other] {
            assert!(ino.add(p).unwrap().1);
        }
        assert_eq!(ino.watched(), 3);
        assert_eq!(ino.forget(&a), 2);
        assert!(!ino.is_watched(&a) && !ino.is_watched(&b) && ino.is_watched(&other));
        assert_eq!(ino.watched_paths(), vec![other.clone()]);
        assert_eq!(ino.forget(&a), 0);
        // Watched again from scratch.
        assert!(ino.add(&b).unwrap().1);
        assert_eq!(ino.watched(), 2);
    }

    #[test]
    fn a_file_or_a_missing_folder_is_not_watched() {
        let d = testkit::TempDir::new();
        let (tx, _rx) = inbox();
        let ino = Inotify::new(tx).unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, b"").unwrap();
        assert!(matches!(ino.add(&f), Err(AddError::Other)));
        assert!(matches!(
            ino.add(&d.path().join("missing")),
            Err(AddError::Other)
        ));
    }

    #[test]
    fn an_overflow_asks_for_a_rescan_and_parse_reads_padded_names() {
        let map = Mutex::new(Map::default());
        let ev = Raw {
            wd: -1,
            mask: libc::IN_Q_OVERFLOW,
            name: None,
        };
        let out = translate(&ev, &map);
        assert_eq!(out.len(), 1);
        assert!(out[0].as_ref().unwrap().need_rescan());

        // Two events, the first with a name padded to 16 bytes.
        let mut data = Vec::new();
        for (wd, name) in [
            (7i32, &b"ab\0\0\0\0\0\0\0\0\0\0\0\0\0\0"[..]),
            (8, &b""[..]),
        ] {
            data.extend_from_slice(&wd.to_ne_bytes());
            data.extend_from_slice(&libc::IN_CREATE.to_ne_bytes());
            data.extend_from_slice(&0u32.to_ne_bytes());
            data.extend_from_slice(&(name.len() as u32).to_ne_bytes());
            data.extend_from_slice(name);
        }
        let evs = parse(&data);
        assert_eq!(evs.len(), 2);
        assert_eq!((evs[0].wd, evs[0].name), (7, Some(OsStr::new("ab"))));
        assert_eq!((evs[1].wd, evs[1].name), (8, None));
    }
}
