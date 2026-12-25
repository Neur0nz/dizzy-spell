//! The programs running on this computer: what each takes of the processor and the memory
//! ([`Reader`]), asking one to close ([`close`]), ending one ([`kill`]), and which of them have a
//! file open ([`holders`]).
//!
//! Read by this crate itself rather than through a library for it. One reading is one system
//! call on Windows and one small file a process on Linux, and the memory counted is what the
//! systems' own monitors show: what a process has to itself. Counting what processes share once
//! for each would make a browser of thirty processes look several times its size.

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;

#[cfg(any(windows, test, feature = "fuzzing"))]
mod entries;
#[cfg(all(target_os = "linux", any(test, feature = "fuzzing")))]
pub mod fuzzing;
#[cfg(any(windows, target_os = "linux"))]
mod shared;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;
#[cfg(not(any(windows, target_os = "linux")))]
mod none;
#[cfg(not(any(windows, target_os = "linux")))]
use none as sys;

/// One process, for as long as it runs. The system gives the number of one that ended to
/// another, so its start is part of what it is, and nothing here acts on a number alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id {
    pub pid: u32,
    /// When it started, on a clock of the system's own: only to be compared.
    pub started: u64,
}

/// A process as of one reading.
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub id: Id,
    /// The number of the process that started it, which may have ended.
    pub parent: u32,
    /// The program's file name: `chrome.exe`, `firefox`.
    pub name: Arc<str>,
    /// What people call the program, where its file says so (Windows: "Google Chrome").
    /// Files take time to read, so the first readings may lack some titles.
    pub title: Option<Arc<str>>,
    /// The program's file, where this user may know it.
    pub exe: Option<Arc<Path>>,
    /// What it was started with, on one line, where this user may know it.
    pub command: Option<Arc<str>>,
    /// Bytes of memory it has to itself.
    pub memory: u64,
    /// Thousandths of the whole computer's processor time that it took since the reading
    /// before; none in the first reading that has it. A reading within about a
    /// tenth of a second of the one before repeats what that one said.
    pub cpu: Option<u32>,
    /// Whether this user may end it: it runs as them, or they are an administrator.
    pub own: bool,
}

/// What runs, as of one reading. The system's own threads (Linux) and its idle process
/// (Windows) are no programs and are left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub processes: Vec<Process>,
    /// Thousandths of the processor time that all took together since the reading before.
    pub cpu: Option<u32>,
    /// Bytes of memory in use, and that there are.
    pub memory: (u64, u64),
}

/// Reads what runs, and keeps between readings what does not change and what the next one is
/// compared with.
#[derive(Default)]
pub struct Reader(sys::Reader);

impl Reader {
    /// What runs now. Blocks for some milliseconds; the first reading for longer.
    pub fn read(&mut self) -> io::Result<Snapshot> {
        self.0.read()
    }
}

/// Why a process was not closed or ended.
#[derive(Debug)]
pub enum No {
    /// It had ended already.
    Gone,
    /// It is another user's, or runs with administrator rights.
    NotAllowed,
    /// It has no window that could be asked to close (Windows).
    NoWindow,
    /// The system needs it to run: Windows stops when such a process ends, and so does Linux
    /// with its first; with others there the person's session ends.
    Critical,
    Failed(io::Error),
}

impl fmt::Display for No {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            No::Gone => f.write_str("it had ended already"),
            No::NotAllowed => f.write_str("it belongs to another user or an administrator"),
            No::NoWindow => f.write_str("it has no window to close"),
            No::Critical => f.write_str("the system needs it to run"),
            No::Failed(e) => e.fmt(f),
        }
    }
}

/// Ask a process to close. On Windows its windows are asked, as their close buttons would: it may
/// save, ask, or stay. On Linux it gets SIGTERM, at which most end and save nothing. Returns once
/// it is asked, not once it has ended.
pub fn close(id: Id) -> Result<(), No> {
    sys::close(id)
}

/// End a process at once. What it did not save is lost.
pub fn kill(id: Id) -> Result<(), No> {
    sys::kill(id)
}

/// The processes that have the file at `path` open, as far as this user may know.
pub fn holders(path: &Path) -> io::Result<Vec<Id>> {
    sys::holders(path)
}
