//! The app's side: finds which drives to ask for, starts the helper, and takes what it sends.

use super::sys::{open, owned, pipe_path, volume_number, PATIENCE, PIPE_ACCESS};
use super::{state, LastRead, NotDone, Reading, SWITCH};
use crate::table::Tables;
use crate::JournalReach;
use mft::{Ask, Lengthen, Reply, Request, Table, Want};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{LocalFree, ERROR_CANCELLED, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
    SECURITY_IMPERSONATION,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessId, OpenProcessToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SW_HIDE,
};

/// How often a wait looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(50);

/// How long the person has to answer Windows. It takes its question back after about two minutes
/// by itself, as a rule; where it does not, the walk goes on without an answer, since nobody may
/// be there, and a watcher that waits for one applies no change meanwhile.
const ANSWER: Duration = Duration::from_secs(3 * 60);

/// Why no drive was read.
enum No {
    Declined,
    /// The walk itself was called off.
    Cancelled,
    Failed(String),
}

impl From<io::Error> for No {
    fn from(e: io::Error) -> No {
        No::Failed(e.to_string())
    }
}

/// As `admin::read`; and how it went, unless the walk was called off.
pub fn read(
    roots: &[PathBuf],
    want: Want,
    limit: u64,
    cancel: &AtomicBool,
) -> (Tables, Option<LastRead>) {
    let drives = drives(roots);
    if drives.is_empty() {
        return (Tables::default(), Some(LastRead::NoDrive));
    }
    let mut got = Got::default();
    let last = match ask(&drives, want, limit, cancel, &mut got) {
        Ok(began) => LastRead::Read {
            drives: got.tables.len(),
            entries: got.entries,
            took: began.elapsed(),
        },
        Err(No::Declined) => LastRead::Declined,
        Err(No::Failed(why)) => LastRead::Failed(why),
        Err(No::Cancelled) => return (Tables::default(), None),
    };
    // Each is whole, also if another failed.
    (Tables::of(got.tables), Some(last))
}

/// As `admin::lengthen_journals`.
pub fn lengthen(drives: &[&JournalReach]) -> Result<(), NotDone> {
    let all: Vec<Lengthen> = drives
        .iter()
        .map(|d| Lengthen {
            volume: d.volume,
            size: d.wanted,
        })
        .collect();
    let name = pipe_name();
    let never = AtomicBool::new(false);
    let ask = || -> Result<Vec<String>, No> {
        let helper = start(&name, &never)?;
        let mut pipe = connect(&name, &helper, &never)?;
        mft::write_lengthen(&mut pipe, &all)?;
        let mut failed = Vec::new();
        for d in drives {
            if let Reply::Failed(why) = mft::read_reply(&mut pipe)? {
                failed.push(format!("{}: {why}", d.drive.display()));
            }
        }
        Ok(failed)
    };
    match ask() {
        Ok(failed) if failed.is_empty() => Ok(()),
        Ok(failed) => Err(NotDone::Failed(failed.join("; "))),
        Err(No::Declined) => Err(NotDone::Declined),
        Err(No::Failed(why)) => Err(NotDone::Failed(why)),
        Err(No::Cancelled) => Err(NotDone::Failed("called off".into())),
    }
}

/// The drives that `roots` are on which have a table to read, each with the reference of every
/// root on it.
fn drives(roots: &[PathBuf]) -> BTreeMap<[u8; 16], Vec<(PathBuf, u64)>> {
    let mut all = BTreeMap::<_, Vec<_>>::new();
    for r in roots {
        if let Some((volume, id)) = place(r) {
            all.entry(volume).or_default().push((r.clone(), id));
        }
    }
    all
}

/// The number of the NTFS drive that `root` is on, and the reference of its record there.
/// `None` for one on another file system, or on a share, which has no such number: its server is
/// not asked, as it may not answer.
pub fn place(root: &Path) -> Option<([u8; 16], u64)> {
    if !crate::path::on_own_drive(root) {
        return None;
    }
    let mut mount = crate::space::drive_of(root)?;
    mount.push(0);
    let mut name = [0u16; 64];
    // SAFETY: `mount` is NUL-terminated and ends in `\` before that, as `GetVolumePathNameW`
    // gives it; `name` is written up to the length passed.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    if ok == 0 {
        return None;
    }
    let mut kind = [0u16; 32];
    // SAFETY: `name` is NUL-terminated by the call above; `kind` is written up to the length
    // passed, and nothing else is asked for.
    let ok = unsafe {
        GetVolumeInformationW(
            name.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            kind.as_mut_ptr(),
            kind.len() as u32,
        )
    };
    if ok == 0 || text(&kind) != "NTFS" {
        return None;
    }
    let volume = volume_number(&text(&name))?;
    let h = open(root, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: an open handle, and a structure of the call's own type to fill.
    if unsafe { GetFileInformationByHandle(h.as_raw_handle(), &mut i) } == 0 {
        return None;
    }
    let id = u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow);
    Some((volume, id))
}

/// `s` up to its zero.
fn text(s: &[u16]) -> String {
    let len = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..len])
}

/// What the helper gave.
#[derive(Default)]
struct Got {
    tables: Vec<(Table, Vec<(PathBuf, u32)>)>,
    entries: u64,
}

/// Have the helper read `drives`. When the person let it.
fn ask(
    drives: &BTreeMap<[u8; 16], Vec<(PathBuf, u64)>>,
    want: Want,
    limit: u64,
    cancel: &AtomicBool,
    got: &mut Got,
) -> Result<Instant, No> {
    let name = pipe_name();
    state().now = Some(Reading::Asking);
    let helper = start(&name, cancel)?;
    let began = Instant::now();
    state().now = Some(Reading::Table { done: 0, total: 0 });
    let mut pipe = connect(&name, &helper, cancel)?;
    let volumes = drives.iter().map(|(volume, roots)| Ask {
        volume: *volume,
        roots: roots.iter().map(|r| r.1).collect(),
    });
    let request = Request {
        limit,
        want,
        volumes: volumes.collect(),
    };
    mft::write_request(&mut pipe, &request)?;
    let (mut held, mut trouble) = (0, None);
    for roots in drives.values() {
        let mut table = Table::default();
        loop {
            // The helper says something several times a second.
            let reply = mft::read_reply(&mut pipe)?;
            if cancel.load(Relaxed) {
                return Err(No::Cancelled);
            }
            match reply {
                Reply::Progress(done, total) => state().now = Some(Reading::Table { done, total }),
                Reply::Folders(chunk) => {
                    held += chunk.len() as u64;
                    if held > limit {
                        return Err(No::Failed(mft::Error::TooLarge.to_string()));
                    }
                    table.add(chunk)?;
                }
                Reply::Read(entries) => {
                    got.entries += entries;
                    let places = roots.iter().zip(0..).map(|(r, i)| (r.0.clone(), i));
                    got.tables.push((table, places.collect()));
                    break;
                }
                Reply::Failed(why) => {
                    trouble = Some(why);
                    break;
                }
            }
        }
    }
    match trouble {
        Some(why) => Err(No::Failed(why)),
        None => Ok(began),
    }
}

/// A name for the pipe that no other program guesses. (One that finds it out all the same gets
/// nothing by it: each side looks which process the other is.)
fn pipe_name() -> String {
    let random = || RandomState::new().hash_one(std::process::id());
    format!("dizzy-spell-{:016x}{:016x}", random(), random())
}

/// Start the helper, for which Windows asks the person.
fn start(name: &str, cancel: &AtomicBool) -> Result<OwnedHandle, No> {
    let mut exe = std::env::current_exe()?;
    // By its share's own name: an administrator's programs do not see the person's mapped drives.
    if crate::on_network(&exe) {
        exe = crate::path::normalise(&exe)?;
    }
    let args = format!("{SWITCH} {name} {} {}", std::process::id(), user()?);
    let window = own_window();
    let (tx, rx) = channel();
    // On a thread of its own: the call comes back with the person's answer, which may never be
    // given. A helper let in after nobody waits for it any more ends by itself (`PATIENCE`).
    oskit::spawn("ask", move || {
        let _ = tx.send(run_as_admin(&exe, &args, window));
    });
    answer(&rx, ANSWER, cancel)
}

/// What comes from `rx`, if it does `within` that long and the walk is not called off before.
fn answer<T>(rx: &Receiver<Result<T, No>>, within: Duration, cancel: &AtomicBool) -> Result<T, No> {
    let since = Instant::now();
    loop {
        match rx.recv_timeout(LOOK) {
            Ok(r) => return r,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(No::Failed("the question to Windows ended early".into()));
            }
            Err(RecvTimeoutError::Timeout) if cancel.load(Relaxed) => return Err(No::Cancelled),
            Err(RecvTimeoutError::Timeout) if since.elapsed() > within => {
                return Err(No::Failed("nobody answered Windows' question".into()));
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The app's window if it is in front, as a number: Windows puts its question before it.
/// Without one the question waits in the taskbar.
fn own_window() -> usize {
    // SAFETY: plain calls; the window may be gone by the second, which then says 0.
    unsafe {
        let w = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(w, &mut process);
        if process == std::process::id() {
            w as usize
        } else {
            0
        }
    }
}

fn run_as_admin(exe: &Path, args: &str, window: usize) -> Result<OwnedHandle, No> {
    let (exe, args, verb) = (oskit::wide(exe), oskit::wide(args), oskit::wide("runas"));
    // Not the current folder, from which a program loads what it does not find elsewhere.
    let mut folder = vec![0u16; 300];
    // SAFETY: written up to the length passed, with a zero at its end; it stays empty when
    // that is too short, which means the current one.
    unsafe { GetSystemDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    // SAFETY: plain data, for which all zeros is a value.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    // The process is wanted back, the call may not leave work to this thread's messages, and
    // an error is the walk's to deal with, not a box on the screen.
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.hwnd = window as _;
    info.lpVerb = verb.as_ptr();
    info.lpFile = exe.as_ptr();
    info.lpParameters = args.as_ptr();
    info.lpDirectory = folder.as_ptr();
    info.nShow = SW_HIDE;
    let mode = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
    // SAFETY: this thread is this function's alone, and every string that `info` points to
    // outlives the call. The error is read before anything else is called.
    let (ok, e) = unsafe {
        let com = CoInitializeEx(std::ptr::null(), mode);
        let ok = ShellExecuteExW(&mut info);
        let e = io::Error::last_os_error();
        if com >= 0 {
            CoUninitialize();
        }
        (ok, e)
    };
    match ok {
        0 if e.raw_os_error() == Some(ERROR_CANCELLED as i32) => Err(No::Declined),
        0 => Err(e.into()),
        _ => Ok(owned(info.hProcess)?),
    }
}

/// This process's user, as `S-1-5-...`.
fn user() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own handle, and a place for the token's.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = owned(token)?;
    // Room for the structure and the longest number of a user, aligned for it.
    let mut buf = [0u64; 32];
    let mut got = 0;
    // SAFETY: an open token, and `buf` with its length in bytes.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut got,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut s = std::ptr::null_mut();
    // SAFETY: the call above filled `buf` with a TOKEN_USER, whose number is in `buf` too; the
    // string it is turned into ends in a zero, is read before it is freed, and freed once.
    unsafe {
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        if ConvertSidToStringSidW(user.User.Sid, &mut s) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|&i| *s.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        LocalFree(s.cast());
        Ok(text)
    }
}

/// Open the pipe that `helper` makes, once it has.
fn connect(name: &str, helper: &OwnedHandle, cancel: &AtomicBool) -> Result<File, No> {
    let since = Instant::now();
    let pipe = loop {
        let pipe = OpenOptions::new()
            .access_mode(PIPE_ACCESS)
            // The helper looks at folders with this program's rights.
            .security_qos_flags(SECURITY_IMPERSONATION)
            .open(pipe_path(name));
        match pipe {
            Ok(p) => break p,
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            Err(_) => {}
        }
        if cancel.load(Relaxed) {
            return Err(No::Cancelled);
        }
        // SAFETY: an open process.
        let runs = unsafe { WaitForSingleObject(helper.as_raw_handle(), 0) } == WAIT_TIMEOUT;
        if !runs || since.elapsed() > PATIENCE {
            return Err(No::Failed("the helper did not start".into()));
        }
        std::thread::sleep(LOOK);
    };
    let mut server = 0;
    // SAFETY: an open pipe and a place for the number; an open process.
    let same = unsafe {
        GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server) != 0
            && server == GetProcessId(helper.as_raw_handle())
    };
    if !same {
        return Err(No::Failed("another program answered".into()));
    }
    Ok(pipe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_user_and_a_new_name_each_time() {
        assert!(user().unwrap().starts_with("S-1-"));
        assert_ne!(pipe_name(), pipe_name());
    }

    #[test]
    fn a_folder_on_a_local_drive_has_its_place() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        // Only where the test runs on NTFS.
        if let Some((_, id)) = place(&root) {
            let again = drives(&[root.clone(), root]);
            assert_eq!(again.len(), 1);
            assert!(again.values().flatten().all(|r| r.1 == id));
        }
        assert!(place(Path::new(r"\\localhost\nothing\here")).is_none());
    }

    #[test]
    fn a_question_nobody_answers_is_given_up() {
        let (tx, rx) = channel::<Result<(), No>>();
        let (on, off) = (AtomicBool::new(false), AtomicBool::new(true));
        let failed = |r| matches!(r, Err(No::Failed(_)));
        assert!(failed(answer(&rx, Duration::ZERO, &on)));
        assert!(matches!(answer(&rx, ANSWER, &off), Err(No::Cancelled)));
        tx.send(Err(No::Declined)).unwrap();
        assert!(matches!(answer(&rx, ANSWER, &on), Err(No::Declined)));
        drop(tx);
        assert!(failed(answer(&rx, ANSWER, &on)));
    }
}
