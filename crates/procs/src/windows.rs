//! Windows: one call of the system's lists every process, and the rest is asked of each once.

use super::entries::{entries, inside, Entry, Text};
use super::shared::{command, Meter, COMMAND};
use super::{Id, No, Process, Snapshot};
use oskit::wide;
use std::collections::HashMap;
use std::ffi::{c_void, OsString};
use std::io;
use std::mem::offset_of;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBreakOnTermination, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, RtlNtStatusToDosError, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER,
    ERROR_INVALID_WINDOW_HANDLE, ERROR_MORE_DATA, FILETIME, HANDLE, HWND, LPARAM, NTSTATUS,
    STATUS_INFO_LENGTH_MISMATCH, STATUS_INVALID_INFO_CLASS, STATUS_NOT_IMPLEMENTED, STILL_ACTIVE,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
    RM_PROCESS_INFO,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, GetSystemTimes, OpenProcess, QueryFullProcessImageNameW,
    TerminateProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION as Published;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_NO_ROOT_DIR, DRIVE_REMOTE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetClassNameW, GetWindow, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, GW_OWNER, WM_CLOSE,
};

/// How long one reading may read the titles of programs. Each takes about a millisecond, more
/// from a slow disk, and the first reading meets a hundred programs: the next readings read on
/// where one stopped, and until then those programs go by their files' names.
const TITLES: Duration = Duration::from_millis(30);

/// A tick of the clock that processor time is counted by, in its units of 100 ns.
const TICK: u64 = 156_250;

/// Not a program: what the processors do when there is nothing to do.
const IDLE: u32 = 0;
const SYSTEM: u32 = 4;

#[derive(Default)]
pub struct Reader {
    known: HashMap<Id, Known>,
    titles: HashMap<Arc<Path>, Option<Arc<str>>>,
    /// Counts the readings, to tell which of `known` the last one saw.
    reading: u64,
    cpu: Meter,
    /// The list of processes, in pieces of eight bytes as its numbers are aligned.
    list: Vec<u64>,
    /// A path or a command line.
    text: Vec<u64>,
}

/// What does not change while a process runs, and what the next reading is compared with.
struct Known {
    seen: u64,
    name: Arc<str>,
    exe: Option<Arc<Path>>,
    /// Nothing until it was looked for.
    title: Option<Option<Arc<str>>>,
    command: Option<Arc<str>>,
    own: bool,
    cpu: Meter,
}

impl Reader {
    pub fn read(&mut self) -> io::Result<Snapshot> {
        self.reading += 1;
        let (idle, total) = processor()?;
        let memory = memory()?;
        list(&mut self.list)?;
        let start = Instant::now();
        let mut processes = Vec::with_capacity(self.known.len() + 16);
        for (entry, name) in entries(&self.list) {
            let id = Id {
                pid: entry.id as usize as u32,
                started: entry.created as u64,
            };
            // One without threads has ended, and something still holds on to it.
            if id.pid == IDLE || entry.threads == 0 {
                continue;
            }
            let titles = &mut self.titles;
            let known = self
                .known
                .entry(id)
                .or_insert_with(|| Known::new(id.pid, name, &mut self.text, titles));
            known.seen = self.reading;
            if known.title.is_none() {
                known.title = match &known.exe {
                    None => Some(None),
                    Some(exe) => titles.get(exe).cloned().or_else(|| {
                        let title = (start.elapsed() < TITLES).then(|| title(exe))?;
                        titles.insert(exe.clone(), title.clone());
                        Some(title)
                    }),
                };
            }
            let used = (entry.user as u64).saturating_add(entry.kernel as u64);
            processes.push(Process {
                id,
                parent: entry.parent as usize as u32,
                name: known.name.clone(),
                title: known.title.clone().flatten(),
                exe: known.exe.clone(),
                command: known.command.clone(),
                // Wine does not count the first.
                memory: match entry.private_working_set {
                    0 => entry.working_set as u64,
                    private => private as u64,
                },
                cpu: known.cpu.read(used, total, TICK),
                own: known.own,
            });
        }
        self.known.retain(|_, k| k.seen == self.reading);
        // Each path is shared with the processes that run it.
        self.titles.retain(|exe, _| Arc::strong_count(exe) > 1);
        Ok(Snapshot {
            processes,
            cpu: self.cpu.read(total.saturating_sub(idle), total, TICK),
            memory,
        })
    }
}

impl Known {
    fn new(
        pid: u32,
        name: &[u16],
        text: &mut Vec<u64>,
        titles: &HashMap<Arc<Path>, Option<Arc<str>>>,
    ) -> Known {
        let handle = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok();
        let exe = handle.as_ref().and_then(|h| exe(h, text));
        let exe = exe.map(|exe| match titles.get_key_value(&*exe) {
            Some((same, _)) => same.clone(),
            None => exe,
        });
        Known {
            seen: 0,
            name: match name {
                [] => "System".into(),
                name => String::from_utf16_lossy(name).into(),
            },
            exe,
            title: None,
            command: handle.and_then(|h| command_line(&h, text)),
            own: open(pid, PROCESS_TERMINATE).is_ok(),
            cpu: Meter::default(),
        }
    }
}

// What `entries` reads is where the system writes it.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(offset_of!(Entry, private_working_set) == 8);
    assert!(offset_of!(Entry, created) == 32);
    assert!(offset_of!(Entry, user) == 40);
    assert!(offset_of!(Entry, kernel) == 48);
    assert!(offset_of!(Entry, parent) == 88);
};
// Where the published form has a name, it is in the same place.
const _: () = {
    assert!(offset_of!(Entry, name) == offset_of!(Published, ImageName));
    assert!(size_of::<Text>() == size_of::<UNICODE_STRING>());
    assert!(offset_of!(Text, units) == offset_of!(UNICODE_STRING, Buffer));
    assert!(offset_of!(Entry, id) == offset_of!(Published, UniqueProcessId));
    assert!(offset_of!(Entry, session) == offset_of!(Published, SessionId));
    assert!(offset_of!(Entry, working_set) == offset_of!(Published, WorkingSetSize));
};

/// Fill `list` with an `Entry` for every process.
fn list(list: &mut Vec<u64>) -> io::Result<()> {
    if list.is_empty() {
        list.resize(1 << 15, 0);
    }
    loop {
        let mut needed = 0;
        // SAFETY: the call writes no more than the bytes that `list` is told to have.
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                list.as_mut_ptr().cast(),
                size_of_val(&**list) as u32,
                &mut needed,
            )
        };
        if status != STATUS_INFO_LENGTH_MISMATCH {
            return done(status);
        }
        // With room for the processes that start before the next call.
        let more = (needed as usize / 8).max(list.len()) + (1 << 13);
        list.resize(more, 0);
    }
}

/// The idle and the whole processor time so far, in units of 100 ns.
fn processor() -> io::Result<(u64, u64)> {
    let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
    // SAFETY: the call writes one FILETIME into each of the three.
    yes(unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) })?;
    // The kernel's has the idle time in it.
    Ok((number(idle), number(kernel).saturating_add(number(user))))
}

/// Bytes in use and in all.
fn memory() -> io::Result<(u64, u64)> {
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure says how large it is, and the call fills it.
    yes(unsafe { GlobalMemoryStatusEx(&mut m) })?;
    Ok((
        m.ullTotalPhys.saturating_sub(m.ullAvailPhys),
        m.ullTotalPhys,
    ))
}

fn number(t: FILETIME) -> u64 {
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}

/// Whether a call that answers with a BOOL did what it was to.
fn yes(ok: i32) -> io::Result<()> {
    match ok {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn done(status: NTSTATUS) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: a plain call.
    let e = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(e as i32))
}

/// A process's handle, closed when this is dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `open` got it, and nothing uses it any more.
        unsafe { CloseHandle(self.0) };
    }
}

fn open(pid: u32, rights: PROCESS_ACCESS_RIGHTS) -> io::Result<Handle> {
    // SAFETY: a plain call.
    let handle = unsafe { OpenProcess(rights, 0, pid) };
    match handle.is_null() {
        true => Err(io::Error::last_os_error()),
        false => Ok(Handle(handle)),
    }
}

/// The path of a process's program.
fn exe(process: &Handle, text: &mut Vec<u64>) -> Option<Arc<Path>> {
    // The longest path there is, in UTF-16 units.
    const LONGEST: usize = 1 << 15;
    text.resize(text.len().max(LONGEST / 4), 0);
    let mut len = LONGEST as u32;
    // SAFETY: `text` has room for the units that `len` says, and the call sets `len` to those
    // it wrote.
    let path = unsafe {
        yes(QueryFullProcessImageNameW(
            process.0,
            0,
            text.as_mut_ptr().cast(),
            &mut len,
        ))
        .ok()?;
        std::slice::from_raw_parts(text.as_ptr().cast::<u16>(), len as usize)
    };
    (len > 0).then(|| Path::new(&OsString::from_wide(path)).into())
}

fn command_line(process: &Handle, text: &mut Vec<u64>) -> Option<Arc<str>> {
    // The longest command line there is, its zero and the structure before it.
    text.resize(text.len().max((1 << 13) * 2 + 8), 0);
    // SAFETY: the call writes no more than the bytes that `text` is told to have.
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            ProcessCommandLineInformation,
            text.as_mut_ptr().cast(),
            size_of_val(&**text) as u32,
            null_mut(),
        )
    };
    done(status).ok()?;
    // SAFETY: the call succeeded, so a string's place is at the start, which is aligned for it.
    let line = unsafe { &*text.as_ptr().cast::<Text>() };
    let line = inside(text, line);
    // One unit is one byte or more of the text kept.
    command(&String::from_utf16_lossy(&line[..line.len().min(COMMAND)]))
}

/// What the program at `exe` says it is called: the "File description" of its properties.
fn title(exe: &Path) -> Option<Arc<str>> {
    let mut path = wide(exe);
    // On a share, a server that is away would hold up the whole reading. Windows says of a drive
    // letter that it is of one, and does not ask the server for it.
    let letter = path
        .get(..3)
        .filter(|p| p[1..] == [u16::from(b':'), u16::from(b'\\')]);
    let remote = letter.is_none_or(|l| {
        let root = [l[0], l[1], l[2], 0];
        // SAFETY: a NUL-ended path.
        matches!(
            unsafe { GetDriveTypeW(root.as_ptr()) },
            DRIVE_NO_ROOT_DIR | DRIVE_REMOTE
        )
    });
    if remote {
        return None;
    }
    // The call takes a path beyond the usual length in this form alone.
    if path.len() > 260 {
        path.splice(..0, r"\\?\".encode_utf16());
    }
    // SAFETY: a NUL-ended path; the call may leave out the second answer.
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), null_mut()) };
    if size == 0 {
        return None;
    }
    let mut info = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: a NUL-ended path, and room for the `size` bytes that the call may write.
    yes(unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, info.as_mut_ptr().cast()) }).ok()?;
    // The language and the code page of its first texts, then English in Unicode and in Latin.
    let first = value(&info, r"\VarFileInfo\Translation", 1).and_then(|t| t.first_chunk().copied());
    let translations = first
        .into_iter()
        .chain([[0x0409, 0x04b0], [0x0409, 0x04e4]]);
    translations.into_iter().find_map(|[language, page]| {
        let name = format!(r"\StringFileInfo\{language:04x}{page:04x}\FileDescription");
        let text = value(&info, &name, 2)?;
        let text = text.split(|&u| u == 0).next()?;
        command(&String::from_utf16_lossy(text))
    })
}

/// A value of a file's version information, as UTF-16 units. `unit` is how many bytes its
/// length counts by: a text's counts letters, any other's bytes.
fn value<'a>(info: &'a [u64], name: &str, unit: usize) -> Option<&'a [u16]> {
    let name = wide(name);
    let mut at: *mut c_void = null_mut();
    let mut len = 0;
    // SAFETY: `info` is what GetFileVersionInfoW wrote, and the name ends with a NUL; the call
    // sets `at` to a place in `info`.
    let ok = unsafe { VerQueryValueW(info.as_ptr().cast(), name.as_ptr(), &mut at, &mut len) };
    let from = (at as usize).checked_sub(info.as_ptr() as usize)?;
    let room = size_of_val(info).checked_sub(from)?;
    if ok == 0 || from % 2 != 0 {
        return None;
    }
    // A file may say any length.
    let units = (len as usize * unit).min(room) / 2;
    // SAFETY: within `info` and aligned, by the checks above.
    Some(unsafe { std::slice::from_raw_parts(at.cast(), units) })
}

/// The process `id`, if it still runs. The number stays with it while the handle is open.
fn find(id: Id, rights: PROCESS_ACCESS_RIGHTS) -> Result<Handle, No> {
    let process = open(id.pid, rights | PROCESS_QUERY_LIMITED_INFORMATION).map_err(why)?;
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: an open handle; the call writes one FILETIME into each of the four.
    yes(unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) })
        .map_err(why)?;
    if number(created) != id.started || !runs(&process) {
        return Err(No::Gone);
    }
    Ok(process)
}

/// Whether it still runs: one that ended is there for as long as anything has a handle of it.
fn runs(process: &Handle) -> bool {
    let mut code = 0;
    // SAFETY: an open handle, and room for the code.
    let ok = unsafe { GetExitCodeProcess(process.0, &mut code) };
    ok == 0 || code == STILL_ACTIVE as u32
}

fn why(e: io::Error) -> No {
    match e.raw_os_error().map(|e| e as u32) {
        Some(ERROR_INVALID_PARAMETER) => No::Gone,
        Some(ERROR_ACCESS_DENIED) => No::NotAllowed,
        _ => No::Failed(e),
    }
}

pub fn kill(id: Id) -> Result<(), No> {
    if matches!(id.pid, IDLE | SYSTEM) {
        return Err(No::Critical);
    }
    let process = find(id, PROCESS_TERMINATE)?;
    if critical(&process).map_err(No::Failed)? {
        return Err(No::Critical);
    }
    // SAFETY: an open handle.
    match yes(unsafe { TerminateProcess(process.0, 1) }) {
        // Windows refuses this of one that is ending.
        Err(_) if !runs(&process) => Err(No::Gone),
        ended => ended.map_err(why),
    }
}

/// Whether Windows stops with a blue screen when it ends. What IsProcessCritical asks, which Wine
/// does not have.
fn critical(process: &Handle) -> io::Result<bool> {
    let mut critical = 0u32;
    // SAFETY: an open handle, and room for the one number that this class writes.
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            ProcessBreakOnTermination,
            (&raw mut critical).cast(),
            size_of_val(&critical) as u32,
            null_mut(),
        )
    };
    match status {
        // A system that does not know the question has no such processes.
        STATUS_INVALID_INFO_CLASS | STATUS_NOT_IMPLEMENTED => Ok(false),
        status => done(status).map(|()| critical != 0),
    }
}

pub fn close(id: Id) -> Result<(), No> {
    if matches!(id.pid, IDLE | SYSTEM) {
        return Err(No::Critical);
    }
    // Held until its windows are asked, so that they are not another process's.
    let _process = find(id, 0)?;
    let mut asked = false;
    let mut refused = None;
    for window in windows() {
        if !closes(window, id.pid) {
            continue;
        }
        // SAFETY: a plain call; the window may be gone, which it then says.
        match yes(unsafe { PostMessageW(window, WM_CLOSE, 0, 0) }) {
            Ok(()) => asked = true,
            Err(e) if e.raw_os_error() == Some(ERROR_INVALID_WINDOW_HANDLE as i32) => {}
            Err(e) => refused = Some(e),
        }
    }
    match refused {
        _ if asked => Ok(()),
        // Windows takes no messages from a program with fewer rights than the window's.
        Some(e) => Err(why(e)),
        None => Err(No::NoWindow),
    }
}

/// Every window that is in no other, as they lie on the screen.
fn windows() -> Vec<HWND> {
    unsafe extern "system" fn add(window: HWND, all: LPARAM) -> i32 {
        // SAFETY: `all` is the list that the call below passes on, which nothing else uses
        // during it.
        unsafe { (*(all as *mut Vec<HWND>)).push(window) };
        1
    }
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: the call has returned from the last `add` when it returns itself.
    unsafe { EnumWindows(Some(add), &raw mut all as LPARAM) };
    all
}

/// Whether closing `window` closes the process `pid`, or a part of it.
fn closes(window: HWND, pid: u32) -> bool {
    // SAFETY: plain calls; a window that is gone is not visible.
    if unsafe { IsWindowVisible(window) == 0 || !GetWindow(window, GW_OWNER).is_null() } {
        return false;
    }
    let mut name = [0u16; 64];
    // SAFETY: the call writes no more than the units it is told of.
    let len = unsafe { GetClassNameW(window, name.as_mut_ptr(), name.len() as i32) };
    match &*String::from_utf16_lossy(&name[..len.max(0) as usize]) {
        // The desktop and the taskbar, which are Explorer's: the desktop takes this for a wish
        // to turn the computer off.
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" => false,
        // A Store app's window is in a frame that another process draws for all of them.
        "ApplicationFrameWindow" => owner(core(window)) == pid,
        _ => owner(window) == pid,
    }
}

/// The window of a Store app in its frame, or null.
fn core(frame: HWND) -> HWND {
    let class = wide("Windows.UI.Core.CoreWindow");
    // SAFETY: a NUL-ended name; a frame that is gone has nothing in it.
    unsafe { FindWindowExW(frame, null_mut(), class.as_ptr(), null()) }
}

/// The number of the process that a window is of, 0 if there is no such window.
fn owner(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: the call writes one number, or nothing for a window that is gone.
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    pid
}

/// A session of the Restart Manager, which installers ask what has a file open. A person's
/// programs may have 64 of them at once, so it ends when this is dropped.
struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a session that `holders` started, and that nothing uses any more.
        unsafe { RmEndSession(self.0) };
    }
}

fn rm(e: u32) -> io::Result<()> {
    match e {
        0 => Ok(()),
        e => Err(io::Error::from_raw_os_error(e as i32)),
    }
}

pub fn holders(path: &Path) -> io::Result<Vec<Id>> {
    // Of a folder it would say "access denied".
    if std::fs::metadata(path)?.is_dir() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let path = std::path::absolute(path)?;
    // It is made for paths as people write them.
    let path = match path.to_str() {
        Some(p) => wide(&*oskit::path::plain(p)),
        None => wide(&path),
    };
    let mut session = 0;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: room for the session's number, and for its key as long as the system says it is.
    rm(unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) })?;
    let session = Session(session);
    // SAFETY: a list of one NUL-ended path, and none of processes and of services.
    rm(unsafe { RmRegisterResources(session.0, 1, &path.as_ptr(), 0, null(), 0, null()) })?;
    // Most files have fewer, and the first call is the slow one.
    let mut found = vec![RM_PROCESS_INFO::default(); 8];
    loop {
        let (mut needed, mut len, mut reasons) = (0, found.len() as u32, 0);
        // SAFETY: `found` has room for as many as `len` says, and the call sets `len` to how
        // many it wrote.
        let e = unsafe {
            RmGetList(
                session.0,
                &mut needed,
                &mut len,
                found.as_mut_ptr(),
                &mut reasons,
            )
        };
        if e == ERROR_MORE_DATA {
            // With room for some that open it before the next call.
            found.resize(needed as usize + 4, RM_PROCESS_INFO::default());
            continue;
        }
        rm(e)?;
        found.truncate(len as usize);
        break;
    }
    let id = |p: &RM_PROCESS_INFO| Id {
        pid: p.Process.dwProcessId,
        started: number(p.Process.ProcessStartTime),
    };
    Ok(found.iter().map(id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list grows until all fit.
    #[test]
    fn the_system_s_list_has_this_process() {
        let mut all = vec![0; 16];
        list(&mut all).unwrap();
        let this = std::process::id() as usize;
        let (e, name) = entries(&all).find(|(e, _)| e.id as usize == this).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(OsString::from_wide(name), exe.file_name().unwrap());
        assert!(e.threads > 0 && e.working_set > 0);
        // What it is known by is what its handle says.
        let id = Id {
            pid: this as u32,
            started: e.created as u64,
        };
        assert!(find(id, 0).is_ok());
    }

    #[test]
    fn a_file_without_a_title_has_none() {
        assert_eq!(title(&std::env::current_exe().unwrap()), None);
        assert_eq!(title(Path::new(r"C:\none.exe")), None);
        let system = std::env::var_os("SystemRoot").unwrap();
        assert!(title(&Path::new(&system).join("explorer.exe")).is_some());
    }

    #[test]
    fn this_process_is_not_one_the_system_needs() {
        let this = open(std::process::id(), PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        assert!(!critical(&this).unwrap());
    }
}
