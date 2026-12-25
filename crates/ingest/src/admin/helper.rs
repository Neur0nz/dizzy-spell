//! The helper: the program started once more, with administrator rights, to read drives' tables,
//! or to make their change journals larger, for the copy that started it. See `admin` for what it
//! may give away.

use super::sys::{open, open_by_id, owned, pipe_path, volume_path, PATIENCE, PIPE_ACCESS};
use mft::{Ask, Asked, Buffer, Lengthen, Progress, ReadAt, Reply, Request, ScanOptions, PAGE};
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_ACCESS_DENIED, ERROR_PIPE_CONNECTED, ERROR_WRITE_PROTECT, GENERIC_READ,
    GENERIC_WRITE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{RevertToSelf, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_NO_BUFFERING,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, PIPE_ACCESS_DUPLEX, SYNCHRONIZE,
};
use windows_sys::Win32::System::Ioctl::{CREATE_USN_JOURNAL_DATA, FSCTL_CREATE_USN_JOURNAL};
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, ImpersonateNamedPipeClient,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// How often the caller hears how far this is, and this whether the caller is still there.
const TICK: Duration = Duration::from_millis(200);

/// Threads that read a drive without moving parts: more gain nothing where a request is
/// megabytes.
const READERS: usize = 8;

/// Who started this, as its command line says.
struct Caller {
    pipe: String,
    process: u32,
    /// The user it runs as, who alone may open the pipe.
    user: String,
}

impl Caller {
    /// Checked, since what the pipe is made with is put together from it.
    fn of(mut args: impl Iterator<Item = OsString>) -> Option<Caller> {
        let mut next = || args.next()?.into_string().ok();
        let c = Caller {
            pipe: next()?,
            process: next()?.parse().ok()?,
            user: next()?,
        };
        let plain = |s: &str| {
            let ok = |c: char| c.is_ascii_alphanumeric() || c == '-';
            !s.is_empty() && s.len() < 200 && s.chars().all(ok)
        };
        let sid = c.user.strip_prefix("S-1-")?;
        let sid = sid.chars().all(|c| c.is_ascii_digit() || c == '-');
        (sid && plain(&c.pipe) && plain(&c.user)).then_some(c)
    }
}

/// Serve the one request of whoever started this. Nobody is there to be told of an error: the
/// caller sees the pipe close.
pub fn run(args: impl Iterator<Item = OsString>) {
    // The program's folder may be one that others can write to: nothing more is loaded from it.
    // SAFETY: a plain number.
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    let Some(caller) = Caller::of(args) else {
        return;
    };
    let begun = Arc::new(AtomicBool::new(false));
    let seen = begun.clone();
    oskit::spawn("wait", move || {
        std::thread::sleep(PATIENCE);
        // The caller is gone, or never was.
        if !seen.load(Relaxed) {
            std::process::exit(1);
        }
    });
    let _ = accept(&caller).and_then(|pipe| serve(pipe, &begun));
}

/// Wait for the caller, and for no one else, at the pipe.
fn accept(caller: &Caller) -> io::Result<File> {
    // Its user may read and write; a program with less trust than usual (a browser's sandbox)
    // may not, though it is the same user's.
    let rights = format!("D:P(A;;{PIPE_ACCESS:#x};;;{})S:(ML;;NW;;;ME)", caller.user);
    let rights = oskit::wide(rights);
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: a NUL-terminated string and a place for the answer, which is freed below.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let path = oskit::wide(pipe_path(&caller.pipe));
    // SAFETY: the path is NUL-terminated, and it, the attributes and the descriptor they point
    // to outlive the call. The first instance: a pipe someone else made by this name fails it.
    let pipe = owned(unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            1 << 20,
            1 << 16,
            0,
            &attributes,
        )
    });
    // SAFETY: made by the call above, and no longer used.
    unsafe { LocalFree(descriptor) };
    let pipe = pipe?;
    // SAFETY: an open pipe, waited on by this thread alone.
    if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) } == 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
            return Err(e);
        }
    }
    let mut who = 0;
    // SAFETY: an open pipe, and a place for the number.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut who) };
    if ok == 0 || who != caller.process {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(File::from(pipe))
}

/// The caller's end of the talk.
struct Pipe {
    file: File,
    /// Held for each message.
    writing: Mutex<()>,
}

impl Pipe {
    fn say(&self, r: &Reply) -> io::Result<()> {
        let _whole = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        mft::write_reply(&mut &self.file, r)
    }

    /// Whether the caller may list the folder with the reference `id` on the drive that `on` is
    /// an open file of: whether it opens with the caller's own rights. `None` if it does not
    /// open for another reason.
    fn may_list(&self, on: &OwnedHandle, id: u64) -> Option<bool> {
        // SAFETY: an open pipe, from which the request was read.
        if unsafe { ImpersonateNamedPipeClient(self.file.as_raw_handle()) } == 0 {
            return Some(false);
        }
        let got = open_by_id(on, id, FILE_LIST_DIRECTORY | SYNCHRONIZE);
        // SAFETY: a plain call.
        if unsafe { RevertToSelf() } == 0 {
            // Nothing that follows may run with rights it does not know.
            std::process::exit(1);
        }
        match got {
            Ok(_) => Some(true),
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => Some(false),
            Err(_) => None,
        }
    }
}

fn serve(mut pipe: File, begun: &AtomicBool) -> io::Result<()> {
    let asked = mft::read_request(&mut pipe)?;
    begun.store(true, Relaxed);
    let request = match asked {
        Asked::Read(r) => r,
        Asked::Lengthen(all) => {
            for l in &all {
                let done = lengthen(l).map_or_else(|e| Reply::Failed(e.to_string()), Reply::Read);
                mft::write_reply(&mut pipe, &done)?;
            }
            return pipe.sync_all();
        }
    };
    let pipe = Arc::new(Pipe {
        file: pipe,
        writing: Mutex::new(()),
    });
    // How far the drive being read is.
    let now = Arc::new(Mutex::new(Arc::new(Progress::default())));
    let (p, n) = (pipe.clone(), now.clone());
    oskit::spawn("tick", move || loop {
        std::thread::sleep(TICK);
        let at = n.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let r = Reply::Progress(at.done.load(Relaxed), at.total.load(Relaxed));
        // The caller is gone, or wants no more.
        if p.say(&r).is_err() {
            std::process::exit(0);
        }
    });
    for ask in &request.volumes {
        let progress = Arc::new(Progress::default());
        *now.lock().unwrap_or_else(PoisonError::into_inner) = progress.clone();
        pipe.say(&match read(ask, &request, &pipe, &progress) {
            Ok(entries) => Reply::Read(entries),
            Err(why) => Reply::Failed(why),
        })?;
    }
    // Until the caller has read it all: what is left in a pipe goes with it.
    pipe.file.sync_all()
}

/// Make the change journal of a drive larger, or make it one: how large it is now. Never smaller,
/// and never larger than `reach::most`, whatever is asked for.
fn lengthen(l: &Lengthen) -> io::Result<u64> {
    let path = volume_path(&l.volume);
    let drive = crate::Drive::at(Path::new(&format!(r"{path}\")));
    let drive = drive.ok_or_else(|| io::Error::other("it does not say how large it is"))?;
    let size = l.size.min(crate::reach::most(drive.total));
    let on = open(path, GENERIC_READ | GENERIC_WRITE, 0)?;
    let now = || -> io::Result<u64> {
        let j = crate::journal::state(on.as_handle())?;
        Ok(j.map_or(0, |j| j.size))
    };
    let before = now()?;
    if before >= size {
        return Ok(before);
    }
    let how = CREATE_USN_JOURNAL_DATA {
        MaximumSize: size,
        // What it grows by, and is cut by once it is full.
        AllocationDelta: (size / 8).clamp(1 << 20, 64 << 20),
    };
    let mut got = 0;
    // SAFETY: an open volume, a structure of the call's own type with its size, and no output;
    // not overlapped, so the call is done with both pointers when it returns.
    let ok = unsafe {
        DeviceIoControl(
            on.as_raw_handle(),
            FSCTL_CREATE_USN_JOURNAL,
            (&raw const how).cast(),
            size_of_val(&how) as u32,
            std::ptr::null_mut(),
            0,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    match now()? {
        after if after > before => Ok(after),
        _ => Err(io::Error::other(
            "Windows kept its record of changes as it was",
        )),
    }
}

/// Read the drive that `ask` is about and hand over what is asked of it: how many entries.
fn read(ask: &Ask, request: &Request, pipe: &Pipe, progress: &Progress) -> Result<u64, String> {
    let path = volume_path(&ask.volume);
    let at = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
    write_out(&path).map_err(at("writing out what waits for the drive"))?;
    let drive = Drive {
        path: path.clone(),
        spare: Mutex::default(),
    };
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let options = ScanOptions {
        readers: match crate::polite::windows::seek_penalty_of(&path) {
            Some(true) => 1,
            _ => cores.min(READERS),
        },
        want: request.want,
        limit: usize::try_from(request.limit).unwrap_or(usize::MAX),
    };
    let files = mft::scan(&drive, &options, progress).map_err(|e| e.to_string())?;
    let on = open(
        format!(r"{path}\"),
        FILE_READ_ATTRIBUTES,
        FILE_FLAG_BACKUP_SEMANTICS,
    )
    .map_err(at("opening the drive's root folder"))?;
    files
        .send(&ask.roots, &mut |id| pipe.may_list(&on, id), &mut |chunk| {
            pipe.say(&Reply::Folders(chunk))
        })
        .map_err(at("handing over the listings"))
}

/// Have the system write what it holds of the drive, so that its table is there as it is: a
/// file made just before the caller's watch began may be in no event and not on the disk yet.
fn write_out(path: &str) -> io::Result<()> {
    let flushed = open(path, GENERIC_READ | GENERIC_WRITE, 0)
        .map(File::from)
        .and_then(|f| f.sync_all());
    match flushed {
        // Nothing waits to be written there.
        Err(e) if e.raw_os_error() == Some(ERROR_WRITE_PROTECT as i32) => Ok(()),
        r => r,
    }
}

/// A drive, read past the system's cache: its table is read once and would push out what is
/// of use.
struct Drive {
    path: String,
    /// Open files of it that no thread reads from now. Windows does one read at a time on
    /// each.
    spare: Mutex<Vec<File>>,
}

impl ReadAt for Drive {
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let spare = || self.spare.lock().unwrap_or_else(PoisonError::into_inner);
        let free = spare().pop();
        let file = match free {
            Some(f) => f,
            None => File::from(open(&self.path, GENERIC_READ, FILE_FLAG_NO_BUFFERING)?),
        };
        let r = read_pages(&file, at, buf);
        spare().push(file);
        r
    }
}

/// Read `buf` from `at`, in the whole pages that a file opened past the cache takes.
fn read_pages(file: &File, at: u64, buf: &mut [u8]) -> io::Result<()> {
    let page = PAGE as u64;
    let aligned = |n: usize| n.is_multiple_of(PAGE);
    if at.is_multiple_of(page) && aligned(buf.len()) && aligned(buf.as_ptr().addr()) {
        return match fill(file, at, buf)? {
            n if n == buf.len() => Ok(()),
            _ => Err(io::ErrorKind::UnexpectedEof.into()),
        };
    }
    let before = (at % page) as usize;
    let len = (before + buf.len()).next_multiple_of(PAGE);
    let mut pages = Buffer::new(len);
    let pages = pages.get(len);
    let got = fill(file, at - before as u64, pages)?;
    let there = pages[..got].get(before..before + buf.len());
    buf.copy_from_slice(there.ok_or(io::ErrorKind::UnexpectedEof)?);
    Ok(())
}

/// Read as much of `buf` as there is, from `at`.
fn fill(file: &File, at: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        let n = file.seek_read(&mut buf[got..], at + got as u64)?;
        got += n;
        // The end.
        if n == 0 || !n.is_multiple_of(PAGE) {
            break;
        }
    }
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_line_that_is_not_the_apps_is_refused() {
        let of = |args: [&str; 3]| Caller::of(args.into_iter().map(OsString::from));
        let c = of(["dizzy-spell-0a1b", "12", "S-1-5-21-1-2-3-1001"]).unwrap();
        assert_eq!((c.pipe.as_str(), c.process), ("dizzy-spell-0a1b", 12));
        for bad in [
            ["", "12", "S-1-5-21"],
            [r"..\x", "12", "S-1-5-21"],
            ["a", "-1", "S-1-5-21"],
            ["a", "12", "WD"],
            ["a", "12", "S-1-1-0)(A;;GA;;;WD"],
        ] {
            assert!(of(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn any_part_of_a_file_reads_past_the_cache() {
        let d = testkit::TempDir::new();
        let path = d.path().join("f");
        let all: Vec<u8> = (0..3 * PAGE + 100).map(|i| (i / 7) as u8).collect();
        std::fs::write(&path, &all).unwrap();
        let drive = Drive {
            path: path.to_str().unwrap().into(),
            spare: Mutex::default(),
        };
        for (at, len) in [(0, 512), (1024, 1024), (5000, 6000), (3 * PAGE, 100)] {
            let mut buf = vec![0; len];
            drive.read_at(at as u64, &mut buf).unwrap();
            assert_eq!(buf, all[at..at + len], "{len} from {at}");
        }
        let mut pages = Buffer::new(2 * PAGE);
        drive.read_at(PAGE as u64, pages.get(2 * PAGE)).unwrap();
        assert_eq!(pages.get(2 * PAGE), &all[PAGE..3 * PAGE]);
        let past = drive.read_at(3 * PAGE as u64, &mut [0; 200]);
        assert_eq!(past.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }
}
