//! Linux: `/proc`, a folder for each process.

use super::shared::{command, Meter, COMMAND};
use super::{Id, No, Process, Snapshot};
use std::collections::HashMap;
use std::ffi::{CStr, OsStr};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::linux::fs::MetadataExt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The bytes of a process's name that Linux keeps.
pub(super) const COMM: usize = 15;

/// At the latest every so many readings each process's own pages are read.
const ASK_AGAIN: u64 = 5;

pub struct Reader {
    known: HashMap<Id, Known>,
    /// Counts the readings, to tell which of `known` the last one saw.
    reading: u64,
    cpu: Meter,
    page: u64,
    user: u32,
    files: Files,
}

/// What does not change while a process runs one program, and what the next reading is compared
/// with.
struct Known {
    seen: u64,
    /// The name that Linux has for it, and where its stack starts, or 0 where this user may not
    /// know: with another of either it runs another program, as after a fork and an exec.
    comm: Box<[u8]>,
    stack: u64,
    name: Arc<str>,
    exe: Option<Arc<Path>>,
    command: Option<Arc<str>>,
    own: bool,
    cpu: Meter,
    /// The pages it had to itself, and what `Stat::spent` said then.
    pages: Option<(Spent, u64)>,
}

impl Default for Reader {
    fn default() -> Reader {
        // SAFETY: plain calls without arguments that matter to memory.
        let (page, user) = unsafe { (libc::sysconf(libc::_SC_PAGESIZE), libc::geteuid()) };
        Reader {
            known: HashMap::new(),
            reading: 0,
            cpu: Meter::default(),
            page: u64::try_from(page).unwrap_or(4096),
            user,
            files: Files::default(),
        }
    }
}

impl Reader {
    pub fn read(&mut self) -> io::Result<Snapshot> {
        self.reading += 1;
        let (idle, total) = File::open("/proc/stat")
            .and_then(|f| self.files.first(f))
            .and_then(|s| processor(s).ok_or_else(|| odd("/proc/stat")))?;
        let memory = File::open("/proc/meminfo")
            .and_then(|f| self.files.first(f))
            .and_then(|s| memory(s).ok_or_else(|| odd("/proc/meminfo")))?;
        let mut processes = Vec::with_capacity(self.known.len() + 16);
        for pid in pids()? {
            // One that ends while it is read is left out.
            processes.extend(self.process(pid, total));
        }
        self.known.retain(|_, k| k.seen == self.reading);
        Ok(Snapshot {
            processes,
            cpu: self.cpu.read(total.saturating_sub(idle), total, 1),
            memory,
        })
    }

    fn process(&mut self, pid: u32, total: u64) -> Option<Process> {
        let stat = parse(self.files.of(pid, "stat").ok()?)?;
        if !stat.program() {
            return None;
        }
        let (parent, stack, spent) = (stat.parent, stat.stack, stat.spent);
        let id = Id {
            pid,
            started: stat.started,
        };
        let known = match self.known.get_mut(&id) {
            Some(k) if *k.comm == *stat.comm && k.stack == stack => k,
            // Its processor time goes on from the program before.
            old => {
                let cpu = old.map_or_else(Meter::default, |k| k.cpu);
                let comm = stat.comm.into();
                let new = self.files.known(pid, comm, stack, cpu, self.user)?;
                self.known.entry(id).insert_entry(new).into_mut()
            }
        };
        known.seen = self.reading;
        // Most processes did nothing since the last reading, and this file is a third of what a
        // reading takes. Each is asked again now and then, at a reading of its own.
        let again = (self.reading + u64::from(pid)).is_multiple_of(ASK_AGAIN);
        let pages = match known.pages {
            Some((then, pages)) if then == spent && !again => pages,
            _ => pages(self.files.of(pid, "statm").ok()?)?,
        };
        known.pages = Some((spent, pages));
        Some(Process {
            id,
            parent,
            name: known.name.clone(),
            title: None,
            exe: known.exe.clone(),
            command: known.command.clone(),
            memory: pages.saturating_mul(self.page),
            cpu: known.cpu.read(spent.used, total, 1),
            own: known.own,
        })
    }
}

/// Reads the small files of `/proc` into one piece of memory.
struct Files {
    path: String,
    bytes: Box<[u8]>,
}

impl Default for Files {
    fn default() -> Files {
        Files {
            path: String::new(),
            // More than any of the files read whole takes.
            bytes: vec![0; 4096].into(),
        }
    }
}

impl Files {
    /// The start of `file`, as far as one read has it.
    fn first(&mut self, mut file: File) -> io::Result<&[u8]> {
        let n = file.read(&mut self.bytes)?;
        Ok(&self.bytes[..n])
    }

    fn path(&mut self, pid: u32, name: &str) -> &str {
        self.path.clear();
        // Writing to a string does not fail.
        let _ = write!(self.path, "/proc/{pid}/{name}");
        &self.path
    }

    fn of(&mut self, pid: u32, name: &str) -> io::Result<&[u8]> {
        let file = File::open(self.path(pid, name))?;
        self.first(file)
    }

    /// What is kept of a process that is new, or runs another program than before.
    fn known(
        &mut self,
        pid: u32,
        comm: Box<[u8]>,
        stack: u64,
        cpu: Meter,
        user: u32,
    ) -> Option<Known> {
        // The folder's owner is the process's user; its files may say root for its sake.
        let owner = fs::metadata(self.path(pid, "")).ok()?.st_uid();
        let exe = fs::read_link(self.path(pid, "exe")).ok().map(present);
        let line = self.of(pid, "cmdline").unwrap_or_default();
        Some(Known {
            seen: 0,
            name: name(&comm, exe.as_deref(), line),
            command: joined(line),
            exe: exe.map(Arc::from),
            own: user == 0 || user == owner,
            comm,
            stack,
            cpu,
            pages: None,
        })
    }
}

fn odd(file: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{file} is odd"))
}

/// The number of every process, in no order.
fn pids() -> io::Result<impl Iterator<Item = u32>> {
    let all = fs::read_dir("/proc")?;
    Ok(all.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok()))
}

/// What `/proc/<pid>/stat` says.
#[derive(Debug, PartialEq)]
pub(super) struct Stat<'a> {
    pub comm: &'a [u8],
    pub state: u8,
    pub parent: u32,
    pub flags: u32,
    pub spent: Spent,
    pub threads: u32,
    /// Ticks from the system's start to its own.
    pub started: u64,
    pub stack: u64,
}

/// What changes with the memory of a process: a page that comes to it is a fault, and one that goes
/// is no longer resident. But Linux counts the resident pages here for each processor and adds them
/// up only now and then, so that a few may go unseen (`ASK_AGAIN`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Spent {
    /// Ticks of processor time so far, all threads.
    pub used: u64,
    pub faults: u64,
    /// The pages it has in memory, shared ones too.
    pub resident: u64,
}

impl Stat<'_> {
    /// Whether it is a program that runs: not a thread of the system's, and not one that ended
    /// and that its parent has not asked about yet. One whose first thread ended runs on while
    /// it has others.
    pub(super) fn program(&self) -> bool {
        const PF_KTHREAD: u32 = 0x0020_0000;
        self.flags & PF_KTHREAD == 0 && (!matches!(self.state, b'Z' | b'X') || self.threads > 1)
    }
}

/// `pid (comm) state ppid ...`, where `comm` may hold anything, spaces and brackets too.
pub(super) fn parse(stat: &[u8]) -> Option<Stat<'_>> {
    let open = stat.iter().position(|&b| b == b'(')?;
    let close = stat.iter().rposition(|&b| b == b')')?;
    let comm = stat.get(open + 1..close)?;
    let mut fields = stat[close + 1..].split(|b| b.is_ascii_whitespace()).skip(1);
    // The fields are numbered as in proc(5), where the state is the third.
    let state = *fields.next()?.first()?;
    let parent = number(fields.next()?)? as u32;
    let flags = number(fields.nth(9 - 5)?)? as u32;
    let minor = number(fields.next()?)?;
    let major = number(fields.nth(12 - 11)?)?;
    let user = number(fields.nth(14 - 13)?)?;
    let system = number(fields.next()?)?;
    let threads = number(fields.nth(20 - 16)?)? as u32;
    let started = number(fields.nth(22 - 21)?)?;
    let resident = number(fields.nth(24 - 23)?)?;
    let stack = number(fields.nth(28 - 25)?)?;
    Some(Stat {
        comm,
        state,
        parent,
        flags,
        spent: Spent {
            used: user.saturating_add(system),
            faults: minor.saturating_add(major),
            resident,
        },
        threads,
        started,
        stack,
    })
}

fn number(digits: &[u8]) -> Option<u64> {
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// The pages a process has to itself, from `/proc/<pid>/statm`: `size resident shared ...`.
pub(super) fn pages(statm: &[u8]) -> Option<u64> {
    let mut fields = statm.split(|b| b.is_ascii_whitespace()).skip(1);
    let resident = number(fields.next()?)?;
    let shared = number(fields.next()?)?;
    // Each is counted on its own, so the second may be ahead.
    Some(resident.saturating_sub(shared))
}

/// The idle and the whole processor time so far, in ticks: the first line of `/proc/stat`,
/// `cpu user nice system idle iowait irq softirq steal`. Guests, which follow, are in `user`.
pub(super) fn processor(stat: &[u8]) -> Option<(u64, u64)> {
    let line = stat.split(|&b| b == b'\n').next()?.strip_prefix(b"cpu ")?;
    let fields = line.split(|&b| b == b' ').filter(|f| !f.is_empty());
    let (mut idle, mut total) = (0u64, 0u64);
    let mut n = 0;
    for field in fields.take(8) {
        let ticks = number(field)?;
        total = total.saturating_add(ticks);
        if matches!(n, 3 | 4) {
            idle = idle.saturating_add(ticks);
        }
        n += 1;
    }
    (n >= 4).then_some((idle, total))
}

/// Bytes in use and in all, from `/proc/meminfo`.
pub(super) fn memory(info: &[u8]) -> Option<(u64, u64)> {
    let of = |name: &[u8]| {
        let mut lines = info.split(|&b| b == b'\n');
        let value = lines.find_map(|l| l.strip_prefix(name))?;
        let kib = value.trim_ascii().split(|&b| b == b' ').next()?;
        number(kib)?.checked_mul(1024)
    };
    let total = of(b"MemTotal:")?;
    Some((total.saturating_sub(of(b"MemAvailable:")?), total))
}

/// The path that a link to a program had: Linux marks one whose file was replaced since, as an
/// update does.
fn present(exe: PathBuf) -> PathBuf {
    match exe.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
        Some(path) => OsStr::from_bytes(path).into(),
        None => exe,
    }
}

/// The program's name: `comm`, which Linux cuts to 15 bytes, or the whole name where the
/// program's file or its command line has it.
pub(super) fn name(comm: &[u8], exe: Option<&Path>, cmdline: &[u8]) -> Arc<str> {
    let exe = exe.map(|e| e.as_os_str().as_bytes());
    // Of another user's program only the command line may be known. A script is an argument of
    // the program that runs it.
    let args = cmdline.split(|&b| b == 0).take(2);
    let args = args.filter(|_| comm.len() == COMM);
    // A browser's helpers write all their arguments as one.
    let args = args.flat_map(|a| [a.split(|&b| b == b' ').next().unwrap_or(a), a]);
    let file = |path: &[u8]| path.rsplit(|&b| b == b'/').next().map(<[u8]>::to_vec);
    let whole = exe
        .into_iter()
        .chain(args)
        .filter_map(file)
        .find(|f| !comm.is_empty() && f.starts_with(comm));
    String::from_utf8_lossy(whole.as_deref().unwrap_or(comm)).into()
}

/// A process's arguments, each ended by a zero, with spaces between them.
pub(super) fn joined(cmdline: &[u8]) -> Option<Arc<str>> {
    // A few bytes more than are kept, so that no letter is cut in half within them.
    let start = &cmdline[..cmdline.len().min(COMMAND + 4)];
    command(&String::from_utf8_lossy(start))
}

pub fn close(id: Id) -> Result<(), No> {
    signal(id, libc::SIGTERM)
}

pub fn kill(id: Id) -> Result<(), No> {
    signal(id, libc::SIGKILL)
}

/// Whether all that the person has open would end with a program of this name (`comm`): what draws
/// the desktop's windows, and what their session is run by.
fn holds_session(comm: &[u8]) -> bool {
    const NAMES: [&str; 44] = [
        "systemd",
        "dbus-daemon",
        "dbus-broker",
        "dbus-broker-launch",
        "Xorg",
        "X",
        "Xwayland",
        "gdm-wayland-session",
        "gdm-x-session",
        "gnome-shell",
        "gnome-session-binary",
        "gnome-session-service",
        "kwin_wayland",
        "kwin_wayland_wrapper",
        "startplasma-wayland",
        "startplasma-x11",
        "plasma_session",
        "ksmserver",
        "cinnamon-session",
        "cinnamon-session-binary",
        "mate-session",
        "xfce4-session",
        "lxqt-session",
        "lxsession",
        "sway",
        "Hyprland",
        "labwc",
        "wayfire",
        "niri",
        "river",
        "cosmic-comp",
        "cosmic-session",
        "weston",
        "i3",
        "openbox",
        "awesome",
        "bspwm",
        "dwm",
        "qtile",
        "xmonad",
        "herbstluftwm",
        "fluxbox",
        "icewm",
        "enlightenment",
    ];
    (NAMES.iter()).any(|n| comm == &n.as_bytes()[..n.len().min(COMM)])
}

fn signal(id: Id, signal: libc::c_int) -> Result<(), No> {
    if id.pid <= 1 {
        return Err(No::Critical);
    }
    // To kill(), a negative number is a group of processes, or all of them.
    let pid = libc::pid_t::try_from(id.pid).map_err(|_| No::Gone)?;
    // The handle stays with the process it was opened for. `id` had the number before that, so
    // when `id` is seen to have it after, the handle is of `id`.
    let handle = match handle(pid) {
        Ok(h) => Some(h),
        // Linux before 5.3, or a sandbox that does not know the call.
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EPERM)) => None,
        Err(e) => return Err(why(e)),
    };
    if !runs(id) {
        return Err(No::Gone);
    }
    if std::fs::read(format!("/proc/{pid}/comm")).is_ok_and(|c| holds_session(c.trim_ascii_end())) {
        return Err(No::Critical);
    }
    let sent = match handle {
        // SAFETY: an open handle, and no details of the signal, for which null stands.
        Some(h) => unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                h.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        },
        // SAFETY: a plain call.
        None => unsafe { libc::kill(pid, signal).into() },
    };
    match sent {
        0 => Ok(()),
        _ => Err(why(io::Error::last_os_error())),
    }
}

fn handle(pid: libc::pid_t) -> io::Result<OwnedFd> {
    // SAFETY: a plain call.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call opened it, and nothing else has it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

fn why(e: io::Error) -> No {
    match e.raw_os_error() {
        Some(libc::ESRCH) => No::Gone,
        Some(libc::EPERM) => No::NotAllowed,
        _ => No::Failed(e),
    }
}

/// Whether the process `id` is a program that still runs.
fn runs(id: Id) -> bool {
    let mut files = Files::default();
    let stat = files.of(id.pid, "stat").ok().and_then(parse);
    stat.is_some_and(|s| s.program() && s.started == id.started)
}

/// A file, whatever paths it has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Node {
    pub device: (u32, u32),
    pub inode: u64,
}

pub fn holders(path: &Path) -> io::Result<Vec<Id>> {
    let about = fs::metadata(path)?;
    if about.is_dir() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let device = about.st_dev();
    let file = Node {
        device: (libc::major(device), libc::minor(device)),
        inode: about.st_ino(),
    };
    let mut files = Files::default();
    let mut maps = Vec::new();
    let mut found = Vec::new();
    for pid in pids()? {
        if !holds(&mut files, &mut maps, pid, file) {
            continue;
        }
        let stat = files.of(pid, "stat").ok().and_then(parse);
        let Some(started) = stat.filter(Stat::program).map(|s| s.started) else {
            continue;
        };
        // Again, as another process may have got the number before its start was read.
        if holds(&mut files, &mut maps, pid, file) {
            found.push(Id { pid, started });
        }
    }
    Ok(found)
}

/// Whether the process has `file` open, runs it or has it mapped. No for one that this user may
/// not ask about. `buffer` is room to read with.
fn holds(files: &mut Files, buffer: &mut Vec<u8>, pid: u32, file: Node) -> bool {
    let Ok(open) = fs::read_dir(files.path(pid, "fd")) else {
        return false;
    };
    // Each is looked up in the folder, which takes half as long as by its whole path.
    let Ok(folder) = File::open(&files.path) else {
        return false;
    };
    files.path(pid, "exe\0");
    if node(None, &files.path) == Some(file) {
        return true;
    }
    for entry in open.flatten() {
        files.path.clear();
        files
            .path
            .push_str(entry.file_name().to_str().unwrap_or_default());
        files.path.push('\0');
        if node(Some(&folder), &files.path) == Some(file) {
            return true;
        }
    }
    let Ok(maps) = File::open(files.path(pid, "maps")) else {
        return false;
    };
    let mut maps = BufReader::with_capacity(1 << 16, maps);
    let mut last = None;
    loop {
        buffer.clear();
        if !matches!(maps.read_until(b'\n', buffer), Ok(1..)) {
            return false;
        }
        // A file is mapped in several pieces, one after the other.
        let Some((mapped, path)) = mapping(buffer) else {
            continue;
        };
        if mapped.inode != file.inode || last.replace(mapped) == Some(mapped) {
            continue;
        }
        // On btrfs and overlays the device here is another than the one a file says it is on.
        if mapped.device == file.device || node(None, &format!("{path}\0")) == Some(file) {
            return true;
        }
    }
}

/// The file at a path that ends with a zero, from `folder` if it is not a whole one, as far as
/// the system knows it without asking a server: one that no longer answers would hold this up for
/// good.
fn node(folder: Option<&File>, path: &str) -> Option<Node> {
    let path = CStr::from_bytes_with_nul(path.as_bytes()).ok()?;
    let mut about = MaybeUninit::<libc::statx>::uninit();
    // SAFETY: a folder that stays open meanwhile, a zero-ended path, and room for the one
    // structure that the call writes.
    let done = unsafe {
        libc::statx(
            folder.map_or(libc::AT_FDCWD, |f| f.as_raw_fd()),
            path.as_ptr(),
            libc::AT_STATX_DONT_SYNC | libc::AT_NO_AUTOMOUNT,
            libc::STATX_INO,
            about.as_mut_ptr(),
        )
    };
    if done != 0 {
        return None;
    }
    // SAFETY: the call succeeded, so it wrote it.
    let about = unsafe { about.assume_init() };
    Some(Node {
        device: (about.stx_dev_major, about.stx_dev_minor),
        inode: about.stx_ino,
    })
}

/// A line of `/proc/<pid>/maps` that is of a file: `from-to rights offset major:minor inode
/// path`, the device in hexadecimal.
pub(super) fn mapping(line: &[u8]) -> Option<(Node, &str)> {
    let mut fields = line.trim_ascii_end().splitn(6, |&b| b == b' ');
    let device = std::str::from_utf8(fields.nth(3)?).ok()?;
    let inode = number(fields.next()?).filter(|&i| i != 0)?;
    let path = std::str::from_utf8(fields.next().unwrap_or_default()).ok();
    let (major, minor) = device.split_once(':')?;
    let hex = |s| u32::from_str_radix(s, 16).ok();
    let device = (hex(major)?, hex(minor)?);
    // A name that is not Unicode is told by its device alone.
    Some((
        Node { device, inode },
        path.unwrap_or_default().trim_start(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line of proc(5)'s fields, with this name and state, and as many threads.
    fn line(comm: &str, state: char, flags: u32, threads: u32) -> String {
        format!(
            "42 ({comm}) {state} 7 42 42 0 -1 {flags} 1 2 3 4 300 45 8 9 20 0 {threads} 0 987654 \
             1000 50 18446744073709551615 11 12 140720000000000 0 0 0 0 0 0 0 0 0 17 3 0 0\n"
        )
    }

    #[test]
    fn a_name_may_hold_anything() {
        for comm in ["sleep", "a) S (b", ")", "((", "", "x\n) R 1 1", "two words"] {
            let text = line(comm, 'S', 0x40_0000, 2);
            let stat = parse(text.as_bytes()).unwrap();
            assert_eq!(stat.comm, comm.as_bytes());
            assert_eq!((stat.state, stat.parent, stat.threads), (b'S', 7, 2));
            assert_eq!((stat.flags, stat.spent.used), (0x40_0000, 345));
            assert_eq!((stat.spent.faults, stat.spent.resident), (4, 50));
            assert_eq!((stat.started, stat.stack), (987_654, 140_720_000_000_000));
            assert!(stat.program());
        }
    }

    #[test]
    fn a_line_cut_short_is_no_process() {
        let whole = line("a", 'S', 0, 1);
        let last = whole.find("140720000000000").unwrap();
        for end in 0..last {
            assert_eq!(parse(&whole.as_bytes()[..end]), None, "{end}");
        }
        assert_eq!(parse(b") 1 (a"), None);
        assert!(parse(&whole.as_bytes()[..=last]).is_some());
    }

    #[test]
    fn kernel_threads_and_ended_processes_are_no_programs() {
        let program = |state, flags, threads| {
            let text = line("a", state, flags, threads);
            parse(text.as_bytes()).unwrap().program()
        };
        assert!(program('R', 0x40_0000, 1));
        assert!(!program('I', 0x20_8040, 1));
        assert!(!program('Z', 0x40_0000, 1));
        assert!(!program('X', 0x40_0000, 0));
        // Its first thread ended, and the others go on.
        assert!(program('Z', 0x40_0000, 5));
    }

    #[test]
    fn counts_of_the_whole_machine_are_read() {
        let stat = b"cpu  10 20 30 400 50 6 7 8 9 10\ncpu0 1 2 3 4\n";
        assert_eq!(processor(stat), Some((450, 531)));
        assert_eq!(processor(b"cpu 1 2 3 4\n"), Some((4, 10)));
        assert_eq!(processor(b"cpu 1 2\n"), None);
        assert_eq!(processor(b""), None);
        let info = b"MemTotal:       100 kB\nMemFree:   5 kB\nMemAvailable:    30 kB\n";
        assert_eq!(memory(info), Some((70 * 1024, 100 * 1024)));
        assert_eq!(memory(b"MemTotal: 100 kB\n"), None);
        assert_eq!(pages(b"900 70 30 1 0 5 0\n"), Some(40));
        assert_eq!(pages(b"900 30 70 1 0 5 0\n"), Some(0));
        assert_eq!(pages(b""), None);
    }

    #[test]
    fn a_name_that_linux_cut_is_made_whole() {
        let name = |comm: &str, exe: &str, line: &str| {
            let exe = Some(Path::new(exe)).filter(|e| *e != Path::new(""));
            name(comm.as_bytes(), exe, line.as_bytes()).to_string()
        };
        let journal = "/usr/lib/systemd/systemd-journald";
        assert_eq!(name("systemd-journal", journal, ""), "systemd-journald");
        assert_eq!(name("systemd-journal", "", journal), "systemd-journald");
        assert_eq!(name("systemd-journal", "", ""), "systemd-journal");
        let script = "/bin/python3\0/opt/a-script-of-a-long-name\0--x";
        assert_eq!(
            name("a-script-of-a-l", "/bin/python3", script),
            "a-script-of-a-long-name"
        );
        let helper = "/usr/lib/chromium-browser --type=renderer --crash=/usr/lib/x --y";
        assert_eq!(name("chromium-browse", "", helper), "chromium-browser");
        assert_eq!(
            name("a-program-with-", "", "/opt/My Own/a-program-with-it"),
            "a-program-with-it"
        );
        // One that chose another name, and one whose name is not cut.
        assert_eq!(name("Web Content", "/usr/bin/firefox", ""), "Web Content");
        assert_eq!(name("sh", "/usr/bin/dash", "sh.exe"), "sh");
        assert_eq!(name("", "/usr/bin/x", ""), "");
    }

    #[test]
    fn a_program_replaced_since_has_its_path() {
        let of = |p: &str| present(p.into());
        assert_eq!(of("/usr/bin/a (deleted)"), Path::new("/usr/bin/a"));
        assert_eq!(of("/usr/bin/a"), Path::new("/usr/bin/a"));
    }

    #[test]
    fn what_a_session_ends_with_is_known_by_its_cut_name() {
        assert!(holds_session(b"gnome-shell") && holds_session(b"gnome-session-b"));
        assert!(!holds_session(b"gnome-calculato") && !holds_session(b"swaybg"));
    }

    #[test]
    fn arguments_are_joined() {
        assert_eq!(joined(b"sleep\x0010\0").as_deref(), Some("sleep 10"));
        assert_eq!(joined(b"a\0\0b\xff\0\0\0").as_deref(), Some("a  b\u{fffd}"));
        assert_eq!(joined(b""), None);
        assert_eq!(joined(b"\0\0"), None);
        let long = "x".to_owned() + &"é".repeat(COMMAND);
        assert_eq!(
            joined(long.as_bytes()).as_deref(),
            Some(&long[..COMMAND - 1])
        );
    }

    #[test]
    fn lines_of_mapped_files_are_read() {
        let device = (0xfd, 0x1f);
        let node = |inode| Node { device, inode };
        let line = b"7f00-7f01 r--p 00000000 fd:1f 1234        /usr/lib/a b.so\n";
        assert_eq!(mapping(line), Some((node(1234), "/usr/lib/a b.so")));
        let odd = b"7f00-7f01 r--p 00000000 fd:1f 1234        /\xff\n";
        assert_eq!(mapping(odd), Some((node(1234), "")));
        assert_eq!(mapping(b"7f00-7f01 rw-p 00000000 00:00 0 \n"), None);
        assert_eq!(
            mapping(b"7f00-7f01 rw-p 00000000 00:00 0      [heap]\n"),
            None
        );
        assert_eq!(mapping(b"7f00"), None);
    }
}
