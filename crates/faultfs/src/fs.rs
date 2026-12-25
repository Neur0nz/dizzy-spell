//! The FUSE file system: a passthrough of a real directory, by path, whose reads go through
//! the fault rules and the device model.

use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo,
    KernelConfig, LockOwner, OpenFlags, RenameFlags, ReplyAttr, ReplyCreate, ReplyData,
    ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request, TimeOrNow,
    WriteFlags,
};

use crate::rules::{Fault, Rule};
use index_core::{Device, DeviceSpec};

/// Attributes and names are never cached by the kernel: a replaced file's new size must show
/// at once, and only metadata calls pay for it, never the reads.
const TTL: Duration = Duration::ZERO;

/// Counts of what the file system served since it was mounted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Read requests, and the bytes they asked for.
    pub reads: u64,
    pub read_bytes: u64,
    /// Reads a rule acted on.
    pub faults: u64,
    /// Time reads spent in the device model, summed over reads.
    pub device_wait: Duration,
    pub writes: u64,
}

#[derive(Default)]
pub(crate) struct Counters {
    reads: AtomicU64,
    read_bytes: AtomicU64,
    faults: AtomicU64,
    device_ns: AtomicU64,
    writes: AtomicU64,
}

/// What a mount and its file system share: the rules and the device can change while mounted.
pub(crate) struct Shared {
    pub(crate) root: PathBuf,
    pub(crate) rules: RwLock<Vec<Arc<Rule>>>,
    pub(crate) device: RwLock<Option<Arc<Device>>>,
    pub(crate) direct_io: bool,
    pub(crate) read_only: bool,
    counters: Counters,
    /// Files replaced while open, by path below the root: their reads come from here.
    replaced: Mutex<HashMap<PathBuf, Arc<Replacement>>>,
    trace: Mutex<Option<Vec<(PathBuf, u64, u32)>>>,
}

struct Replacement {
    file: File,
    generation: u64,
}

impl Shared {
    pub(crate) fn new(root: PathBuf, direct_io: bool, read_only: bool) -> Shared {
        Shared {
            root,
            rules: RwLock::new(Vec::new()),
            device: RwLock::new(None),
            direct_io,
            read_only,
            counters: Counters::default(),
            replaced: Mutex::new(HashMap::new()),
            trace: Mutex::new(None),
        }
    }

    pub(crate) fn stats(&self) -> Stats {
        let c = &self.counters;
        Stats {
            reads: c.reads.load(Ordering::Relaxed),
            read_bytes: c.read_bytes.load(Ordering::Relaxed),
            faults: c.faults.load(Ordering::Relaxed),
            device_wait: Duration::from_nanos(c.device_ns.load(Ordering::Relaxed)),
            writes: c.writes.load(Ordering::Relaxed),
        }
    }

    /// Start (`true`) or stop recording reads; returns those recorded so far.
    pub(crate) fn trace(&self, on: bool) -> Vec<(PathBuf, u64, u32)> {
        let mut t = self.trace.lock().unwrap_or_else(|e| e.into_inner());
        let old = t.take().unwrap_or_default();
        if on {
            *t = Some(Vec::new());
        }
        old
    }

    /// From now on `rel` holds the bytes of `with`, for handles already open too.
    pub(crate) fn replace(&self, rel: &Path, with: &Path) -> io::Result<()> {
        let file = File::open(with)?;
        let mut r = self.replaced.lock().unwrap_or_else(|e| e.into_inner());
        let generation = r.get(rel).map_or(1, |o| o.generation + 1);
        r.insert(
            rel.to_path_buf(),
            Arc::new(Replacement { file, generation }),
        );
        Ok(())
    }

    fn replacement(&self, rel: &Path) -> Option<Arc<Replacement>> {
        self.replaced
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(rel)
            .cloned()
    }

    /// A real file now stands at `rel` (written, renamed over, removed): it is no longer
    /// replaced.
    fn unreplace(&self, rel: &Path) {
        self.replaced
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(rel);
    }
}

#[derive(Default)]
struct Inodes {
    by_ino: HashMap<u64, PathBuf>,
    by_path: HashMap<PathBuf, u64>,
    next: u64,
}

struct Open {
    ino: u64,
    /// The path below the root when the file was opened: what the rules see once the name
    /// has gone (removed, or another file renamed over it) while this handle still reads the
    /// old file, as a handle on a real file system does.
    rel: PathBuf,
    file: File,
}

pub(crate) struct FaultFs {
    shared: Arc<Shared>,
    inodes: Mutex<Inodes>,
    handles: Mutex<HashMap<u64, Arc<Open>>>,
    next_fh: AtomicU64,
}

fn errno(e: &io::Error) -> Errno {
    Errno::from_i32(e.raw_os_error().unwrap_or(libc::EIO))
}

impl FaultFs {
    pub(crate) fn new(shared: Arc<Shared>) -> FaultFs {
        let mut ins = Inodes {
            next: 2,
            ..Inodes::default()
        };
        ins.by_ino.insert(1, PathBuf::new());
        ins.by_path.insert(PathBuf::new(), 1);
        FaultFs {
            shared,
            inodes: Mutex::new(ins),
            handles: Mutex::new(HashMap::new()),
            next_fh: AtomicU64::new(1),
        }
    }

    fn rel(&self, ino: INodeNo) -> Option<PathBuf> {
        self.inodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_ino
            .get(&ino.0)
            .cloned()
    }

    fn intern(&self, rel: &Path) -> u64 {
        let mut ins = self.inodes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&i) = ins.by_path.get(rel) {
            return i;
        }
        let i = ins.next;
        ins.next += 1;
        ins.by_ino.insert(i, rel.to_path_buf());
        ins.by_path.insert(rel.to_path_buf(), i);
        i
    }

    fn real(&self, rel: &Path) -> PathBuf {
        self.shared.root.join(rel)
    }

    fn child(&self, parent: INodeNo, name: &OsStr) -> Result<PathBuf, Errno> {
        let p = self.rel(parent).ok_or(Errno::ENOENT)?;
        Ok(p.join(name))
    }

    fn attr(&self, rel: &Path) -> io::Result<(FileAttr, Generation)> {
        let md = fs::symlink_metadata(self.real(rel))?;
        let mut a = FileAttr::try_from(&md)?;
        a.ino = INodeNo(self.intern(rel));
        let mut generation = 0;
        if let Some(r) = self.shared.replacement(rel) {
            if let Ok(m) = r.file.metadata() {
                a.size = m.len();
                a.blocks = m.len().div_ceil(512);
            }
            generation = r.generation;
        }
        Ok((a, Generation(generation)))
    }

    fn handle(&self, fh: FileHandle) -> Option<Arc<Open>> {
        self.handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&fh.0)
            .cloned()
    }

    fn add_handle(&self, ino: u64, rel: &Path, file: File) -> FileHandle {
        let fh = self.next_fh.fetch_add(1, Ordering::Relaxed);
        let rel = rel.to_path_buf();
        self.handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(fh, Arc::new(Open { ino, rel, file }));
        FileHandle(fh)
    }

    fn open_flags(&self) -> FopenFlags {
        if self.shared.direct_io {
            FopenFlags::FOPEN_DIRECT_IO
        } else {
            FopenFlags::empty()
        }
    }

    fn writes(&self, flags: i32) -> bool {
        flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0
    }

    /// Move the names under `from` to `to` after a rename.
    fn renamed(&self, from: &Path, to: &Path) {
        let mut ins = self.inodes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gone) = ins.by_path.remove(to) {
            ins.by_ino.remove(&gone);
        }
        let moved: Vec<(PathBuf, u64)> = ins
            .by_path
            .iter()
            .filter(|(p, _)| p.starts_with(from))
            .map(|(p, &i)| (p.clone(), i))
            .collect();
        for (p, i) in moved {
            // `join("")` would add a trailing slash, which names no file.
            let rest = p.strip_prefix(from).expect("under from");
            let np = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
            ins.by_path.remove(&p);
            ins.by_path.insert(np.clone(), i);
            ins.by_ino.insert(i, np);
        }
    }

    fn forget_path(&self, rel: &Path) {
        let mut ins = self.inodes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = ins.by_path.remove(rel) {
            ins.by_ino.remove(&i);
        }
    }

    /// Serve a read: the rules, the device, then the bytes.
    fn serve_read(
        &self,
        open: &Open,
        rel: &Path,
        offset: u64,
        size: u32,
    ) -> Result<Vec<u8>, Errno> {
        let sh = &self.shared;
        sh.counters.reads.fetch_add(1, Ordering::Relaxed);
        sh.counters
            .read_bytes
            .fetch_add(size as u64, Ordering::Relaxed);
        if let Some(t) = sh.trace.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            t.push((rel.to_path_buf(), offset, size));
        }
        let acting: Vec<Arc<Rule>> = sh
            .rules
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|r| r.covers(rel, offset, size as u64) && r.fire())
            .cloned()
            .collect();
        if !acting.is_empty() {
            sh.counters.faults.fetch_add(1, Ordering::Relaxed);
        }
        let mut len = size as u64;
        let mut eio = false;
        for r in &acting {
            match &r.fault {
                Fault::Replace(p) => sh.replace(rel, p).map_err(|e| errno(&e))?,
                Fault::Stall(d) => std::thread::sleep(*d),
                Fault::Eio => eio = true,
                Fault::Short(n) => len = len.min(*n as u64),
                Fault::Eof => len = len.min(r.start.saturating_sub(offset)),
                Fault::Flip(_) => {}
            }
        }
        let device = sh.device.read().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(d) = device {
            fine_sleeps();
            let start = Instant::now();
            d.read(open.ino, offset, size as u64);
            sh.counters
                .device_ns
                .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        if eio {
            return Err(Errno::EIO);
        }
        let mut buf = vec![0u8; len as usize];
        let replaced = sh.replacement(rel);
        let file = replaced.as_ref().map_or(&open.file, |r| &r.file);
        let mut got = 0;
        while got < buf.len() {
            match file.read_at(&mut buf[got..], offset + got as u64) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(errno(&e)),
            }
        }
        buf.truncate(got);
        for r in &acting {
            if let Fault::Flip(x) = r.fault {
                let lo = r.start.max(offset);
                let hi = r.end.min(offset + got as u64);
                if hi > lo {
                    for b in &mut buf[(lo - offset) as usize..(hi - offset) as usize] {
                        *b ^= x;
                    }
                }
            }
        }
        Ok(buf)
    }
}

/// The slow disk `spec` describes, waiting in real time: the reads come from other processes.
pub(crate) fn device(spec: DeviceSpec) -> Arc<Device> {
    Arc::new(Device::new(DeviceSpec {
        virtual_time: false,
        ..spec
    }))
}

/// Cut this thread's timer slack to 1 us, once, so that a 0.2 ms wait does not overshoot by the
/// default 50 us.
fn fine_sleeps() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !DONE.replace(true) {
        // SAFETY: prctl(PR_SET_TIMERSLACK) takes a plain integer and touches no memory.
        unsafe {
            libc::prctl(libc::PR_SET_TIMERSLACK, 1000 as libc::c_ulong, 0, 0, 0);
        }
    }
}

fn system_time(t: TimeOrNow) -> SystemTime {
    match t {
        TimeOrNow::SpecificTime(t) => t,
        TimeOrNow::Now => SystemTime::now(),
    }
}

fn cpath(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

impl Filesystem for FaultFs {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> io::Result<()> {
        // Room for many reads in flight; the device model, not the kernel, sets the depth.
        let _ = config.set_max_background(256);
        let _ = config.set_congestion_threshold(192);
        Ok(())
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let rel = match self.child(parent, name) {
            Ok(r) => r,
            Err(e) => return reply.error(e),
        };
        match self.attr(&rel) {
            Ok((a, g)) => reply.entry(&TTL, &a, g),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, fh: Option<FileHandle>, reply: ReplyAttr) {
        let Some(rel) = self.rel(ino) else {
            // A name gone while the file is open: `fstat` on a handle still works. The kernel
            // does not say which handle an `fstat` is for, so take any open on this inode.
            let open = fh.and_then(|h| self.handle(h)).or_else(|| {
                self.handles
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .values()
                    .find(|o| o.ino == ino.0)
                    .cloned()
            });
            let attr = open.ok_or(Errno::ENOENT).and_then(|o| {
                let md = o.file.metadata().map_err(|e| errno(&e))?;
                let mut a = FileAttr::try_from(&md).map_err(|e| errno(&e))?;
                a.ino = ino;
                Ok(a)
            });
            return match attr {
                Ok(a) => reply.attr(&TTL, &a),
                Err(e) => reply.error(e),
            };
        };
        match self.attr(&rel) {
            Ok((a, _)) => reply.attr(&TTL, &a),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        let Some(rel) = self.rel(ino) else {
            return reply.error(Errno::ENOENT);
        };
        if self.shared.read_only {
            return reply.error(Errno::EROFS);
        }
        let real = self.real(&rel);
        let r = (|| -> io::Result<()> {
            if let Some(m) = mode {
                fs::set_permissions(&real, fs::Permissions::from_mode(m & 0o7777))?;
            }
            if size.is_some() || atime.is_some() || mtime.is_some() {
                let own = fh.and_then(|h| self.handle(h));
                let opened;
                let file = match &own {
                    Some(o) => &o.file,
                    None => {
                        opened = OpenOptions::new()
                            .write(size.is_some())
                            .read(true)
                            .open(&real)?;
                        &opened
                    }
                };
                if let Some(s) = size {
                    file.set_len(s)?;
                    self.shared.unreplace(&rel);
                }
                let mut t = fs::FileTimes::new();
                if let Some(a) = atime {
                    t = t.set_accessed(system_time(a));
                }
                if let Some(m) = mtime {
                    t = t.set_modified(system_time(m));
                }
                if atime.is_some() || mtime.is_some() {
                    file.set_times(t)?;
                }
            }
            Ok(())
        })();
        match r.and_then(|()| self.attr(&rel)) {
            Ok((a, _)) => reply.attr(&TTL, &a),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        _owner: fuser::Owner,
        reply: ReplyEntry,
    ) {
        if self.shared.read_only {
            return reply.error(Errno::EROFS);
        }
        let rel = match self.child(parent, name) {
            Ok(r) => r,
            Err(e) => return reply.error(e),
        };
        let real = self.real(&rel);
        let r = fs::create_dir(&real)
            .and_then(|()| {
                fs::set_permissions(&real, fs::Permissions::from_mode(mode & !umask & 0o7777))
            })
            .and_then(|()| self.attr(&rel));
        match r {
            Ok((a, g)) => reply.entry(&TTL, &a, g),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        if self.shared.read_only {
            return reply.error(Errno::EROFS);
        }
        let rel = match self.child(parent, name) {
            Ok(r) => r,
            Err(e) => return reply.error(e),
        };
        match fs::remove_file(self.real(&rel)) {
            Ok(()) => {
                self.forget_path(&rel);
                self.shared.unreplace(&rel);
                reply.ok()
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        if self.shared.read_only {
            return reply.error(Errno::EROFS);
        }
        let rel = match self.child(parent, name) {
            Ok(r) => r,
            Err(e) => return reply.error(e),
        };
        match fs::remove_dir(self.real(&rel)) {
            Ok(()) => {
                self.forget_path(&rel);
                reply.ok()
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<fuser::Owner>,
        reply: ReplyEmpty,
    ) {
        if self.shared.read_only {
            return reply.error(Errno::EROFS);
        }
        let (from, to) = match (self.child(parent, name), self.child(newparent, newname)) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => return reply.error(e),
        };
        let r = if flags.is_empty() {
            fs::rename(self.real(&from), self.real(&to))
        } else if flags.contains(RenameFlags::RENAME_EXCHANGE) {
            Err(io::Error::from_raw_os_error(libc::EINVAL))
        } else {
            (|| {
                let (a, b) = (cpath(&self.real(&from))?, cpath(&self.real(&to))?);
                // SAFETY: two NUL-terminated paths that live across the call.
                let rc = unsafe {
                    libc::renameat2(
                        libc::AT_FDCWD,
                        a.as_ptr(),
                        libc::AT_FDCWD,
                        b.as_ptr(),
                        flags.bits(),
                    )
                };
                if rc == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            })()
        };
        match r {
            Ok(()) => {
                self.renamed(&from, &to);
                self.shared.unreplace(&to);
                self.shared.unreplace(&from);
                reply.ok()
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn open(
        &self,
        _req: &Request,
        ino: INodeNo,
        flags: OpenFlags,
        _kill_suid_gid: bool,
        reply: ReplyOpen,
    ) {
        let Some(rel) = self.rel(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let f = flags.0;
        if self.writes(f) && self.shared.read_only {
            return reply.error(Errno::EROFS);
        }
        let mut o = OpenOptions::new();
        match f & libc::O_ACCMODE {
            libc::O_WRONLY => o.write(true),
            libc::O_RDWR => o.read(true).write(true),
            _ => o.read(true),
        };
        o.append(f & libc::O_APPEND != 0)
            .truncate(f & libc::O_TRUNC != 0);
        match o.open(self.real(&rel)) {
            Ok(file) => {
                if f & libc::O_TRUNC != 0 {
                    self.shared.unreplace(&rel);
                }
                reply.opened(self.add_handle(ino.0, &rel, file), self.open_flags())
            }
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let Some(open) = self.handle(fh) else {
            return reply.error(Errno::EBADF);
        };
        // The name may be gone (removed, or renamed over) while the handle reads on.
        let rel = self.rel(ino).unwrap_or_else(|| open.rel.clone());
        debug_assert_eq!(open.ino, ino.0);
        match self.serve_read(&open, &rel, offset, size) {
            Ok(buf) => reply.data(&buf),
            Err(e) => reply.error(e),
        }
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let Some(open) = self.handle(fh) else {
            return reply.error(Errno::EBADF);
        };
        self.shared.counters.writes.fetch_add(1, Ordering::Relaxed);
        if let Some(rel) = self.rel(ino) {
            self.shared.unreplace(&rel);
        }
        let r = if flags.0 & libc::O_APPEND != 0 {
            use std::io::Write;
            (&open.file).write_all(data)
        } else {
            open.file.write_all_at(data, offset)
        };
        match r {
            Ok(()) => reply.written(data.len() as u32),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.handles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&fh.0);
        reply.ok();
    }

    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        datasync: bool,
        reply: ReplyEmpty,
    ) {
        let Some(open) = self.handle(fh) else {
            return reply.error(Errno::EBADF);
        };
        let r = if datasync {
            open.file.sync_data()
        } else {
            open.file.sync_all()
        };
        match r {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(errno(&e)),
        }
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        let Some(rel) = self.rel(ino) else {
            return reply.error(Errno::ENOENT);
        };
        let rd = match fs::read_dir(self.real(&rel)) {
            Ok(rd) => rd,
            Err(e) => return reply.error(errno(&e)),
        };
        let mut entries: Vec<(u64, FileType, std::ffi::OsString)> = vec![
            (ino.0, FileType::Directory, ".".into()),
            (ino.0, FileType::Directory, "..".into()),
        ];
        let mut kids: Vec<_> = rd
            .filter_map(Result::ok)
            .filter_map(|e| {
                let kind = FileType::from_std(e.file_type().ok()?)?;
                Some((e.file_name(), kind))
            })
            .collect();
        kids.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, kind) in kids {
            let i = self.intern(&rel.join(&name));
            entries.push((i, kind, name));
        }
        for (k, (i, kind, name)) in entries.into_iter().enumerate().skip(offset as usize) {
            if reply.add(INodeNo(i), k as u64 + 1, kind, &name) {
                break;
            }
        }
        reply.ok();
    }

    fn fsyncdir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        let Ok(c) = cpath(&self.shared.root) else {
            return reply.error(Errno::EINVAL);
        };
        // SAFETY: a zeroed statvfs is a valid value, and `c` is a NUL-terminated path.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return reply.error(Errno::EIO);
        }
        reply.statfs(
            s.f_blocks,
            s.f_bfree,
            s.f_bavail,
            s.f_files,
            s.f_ffree,
            s.f_bsize as u32,
            s.f_namemax as u32,
            s.f_frsize as u32,
        );
    }

    fn access(&self, _req: &Request, _ino: INodeNo, _mask: fuser::AccessFlags, reply: ReplyEmpty) {
        reply.ok();
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        _kill_suid_gid: bool,
        _owner: fuser::Owner,
        reply: ReplyCreate,
    ) {
        if self.shared.read_only {
            return reply.error(Errno::EROFS);
        }
        let rel = match self.child(parent, name) {
            Ok(r) => r,
            Err(e) => return reply.error(e),
        };
        let mut o = OpenOptions::new();
        match flags & libc::O_ACCMODE {
            libc::O_WRONLY => o.write(true),
            libc::O_RDWR => o.read(true).write(true),
            _ => o.read(true).write(true),
        };
        o.mode(mode & !umask & 0o7777)
            .truncate(flags & libc::O_TRUNC != 0)
            .append(flags & libc::O_APPEND != 0);
        if flags & libc::O_EXCL != 0 {
            o.create_new(true);
        } else {
            o.create(true);
        }
        let r = o.open(self.real(&rel)).and_then(|f| {
            self.shared.unreplace(&rel);
            let (a, g) = self.attr(&rel)?;
            Ok((f, a, g))
        });
        match r {
            Ok((f, a, g)) => {
                let fh = self.add_handle(a.ino.0, &rel, f);
                reply.created(&TTL, &a, g, fh, self.open_flags())
            }
            Err(e) => reply.error(errno(&e)),
        }
    }
}
