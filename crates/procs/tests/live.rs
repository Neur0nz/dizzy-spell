//! Real processes: this test's own program, started again by a test to do one thing.
#![cfg(any(windows, target_os = "linux"))]

use procs::{close, holders, kill, Id, No, Process, Reader};
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};
use testkit::TempDir;

/// What a child is to do, and with which file or window.
const DEED: &str = "PROCS_TEST_DEED";
const WITH: &str = "PROCS_TEST_WITH";

/// The bytes that a child takes more.
const GROWS: usize = 32 << 20;

/// The child's side: it says that it is ready, and what else its parent needs, and stays until
/// it is ended or its parent is gone. A test that passes when no test started it.
#[test]
fn child() {
    let Ok(deed) = std::env::var(DEED) else {
        return;
    };
    let with = std::env::var(WITH).unwrap_or_default();
    std::thread::spawn(|| {
        let _ = std::io::stdin().read(&mut [0]);
        std::process::exit(3);
    });
    let _held;
    match &*deed {
        "wait" => {}
        "open" => _held = std::fs::File::open(with).unwrap(),
        // Once that file is there.
        "grow" => {
            println!("\nready");
            soon(|| Path::new(&with).exists().then_some(()));
            let _more = std::hint::black_box(vec![1u8; GROWS]);
            loop {
                std::thread::park();
            }
        }
        "spin" => {
            println!("\nready");
            loop {
                std::hint::spin_loop();
            }
        }
        #[cfg(target_os = "linux")]
        "map" => map(&with),
        // A little memory, given back once that file is there.
        #[cfg(target_os = "linux")]
        "shrink" => {
            const TAKES: usize = 120 << 10;
            let (null, private) = (
                std::ptr::null_mut(),
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            );
            // SAFETY: a new piece of memory, which nothing else uses before it is given back.
            unsafe {
                let at = libc::mmap(null, TAKES, libc::PROT_WRITE, private, -1, 0);
                assert_ne!(at, libc::MAP_FAILED);
                at.write_bytes(1, TAKES);
                println!("\nready");
                soon(|| Path::new(&with).exists().then_some(()));
                libc::munmap(at, TAKES);
            }
            loop {
                std::thread::park();
            }
        }
        #[cfg(windows)]
        "window" | "owned" | "frame" | "core" => window::show(&deed, &with),
        deed => panic!("{deed}?"),
    }
    println!("\nready");
    loop {
        std::thread::park();
    }
}

struct Child {
    process: std::process::Child,
    /// The child ends when this closes.
    _stdin: Option<ChildStdin>,
    /// What it said when it was ready: the number of its window.
    #[cfg_attr(not(windows), allow(dead_code))]
    said: String,
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Child {
    fn new(deed: &str, with: impl AsRef<std::ffi::OsStr>) -> Child {
        let mut this = Command::new(std::env::current_exe().unwrap());
        this.args(["--exact", "child", "--nocapture"]);
        Child::of(this.env(DEED, deed).env(WITH, with))
    }

    /// One that says it is ready.
    fn of(command: &mut Command) -> Child {
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut process = command.spawn().unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let said = lines.find_map(|l| Some(l.unwrap().strip_prefix("ready")?.trim().to_owned()));
        Child {
            _stdin: process.stdin.take(),
            said: said.expect("the child is ready"),
            process,
        }
    }

    /// It in a reading, if it is there.
    fn seen(&self, reader: &mut Reader) -> Option<Process> {
        let all = reader.read().unwrap().processes;
        let mut mine = all.into_iter().filter(|p| p.id.pid == self.process.id());
        let one = mine.next();
        assert!(mine.next().is_none());
        one
    }

    fn id(&self) -> Id {
        self.seen(&mut Reader::default()).unwrap().id
    }

    fn runs(&mut self) -> bool {
        self.process.try_wait().unwrap().is_none()
    }
}

/// `f`'s answer, once it has one.
fn soon<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(t) = f() {
            return t;
        }
        assert!(start.elapsed() < Duration::from_secs(40), "not in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_reading_has_what_a_process_is() {
    let child = Child::new("wait", "");
    let mut reader = Reader::default();
    let p = child.seen(&mut reader).unwrap();
    let this = std::env::current_exe().unwrap();
    // Longer than the 15 bytes that Linux keeps of a name.
    assert_eq!(&*p.name, this.file_name().unwrap().to_str().unwrap());
    let file = |p: &Path| p.canonicalize().unwrap();
    assert_eq!(file(p.exe.as_ref().unwrap()), file(&this));
    // Wine 9 does not tell it.
    if !wine() {
        let command = p.command.as_ref().unwrap();
        assert!(command.ends_with("--exact child --nocapture"), "{command}");
    }
    assert_eq!(p.parent, std::process::id());
    assert!(p.own);
    assert!((10_000..1 << 30).contains(&p.memory), "{}", p.memory);
    assert_eq!(p.cpu, None);
    // The same in the next reading, from what the first kept.
    let again = child.seen(&mut reader).unwrap();
    assert_eq!((again.id, &again.name), (p.id, &p.name));
    assert_eq!(again.command, p.command);

    let all = reader.read().unwrap();
    let (used, total) = all.memory;
    assert!(0 < used && used < total, "{used} of {total}");
    assert!(all.processes.iter().any(|p| p.id.pid == std::process::id()));
}

#[test]
fn a_reading_has_what_a_process_took_since_the_last() {
    let child = Child::new("spin", "");
    let mut reader = Reader::default();
    let cpu = |reader: &mut Reader| {
        let all = reader.read().unwrap();
        let p = all
            .processes
            .iter()
            .find(|p| p.id.pid == child.process.id());
        (p.unwrap().cpu, all.cpu)
    };
    assert_eq!(cpu(&mut reader), (None, None));
    let (its, whole) = soon(|| {
        let (its, whole) = cpu(&mut reader);
        Some((its.filter(|&c| c > 0)?, whole?))
    });
    assert!(its <= 1000 && whole <= 1000, "{its} of {whole}");
}

/// One that ends while it is read is left out, and the rest of the reading is as good.
#[cfg(target_os = "linux")]
#[test]
fn processes_come_and_go_during_a_reading() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let done = AtomicBool::new(false);
    let mut reader = Reader::default();
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                while !done.load(Relaxed) {
                    Command::new("true").status().unwrap();
                }
            });
        }
        let all_well = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..testkit::scaled(200) {
                let all = reader.read().unwrap().processes;
                let numbers: std::collections::HashSet<u32> =
                    all.iter().map(|p| p.id.pid).collect();
                assert_eq!(numbers.len(), all.len());
                assert!(numbers.contains(&std::process::id()));
                assert!(all.iter().all(|p| !p.name.is_empty()));
                holders(Path::new("/dev/null")).unwrap();
            }
        }));
        done.store(true, Relaxed);
        if let Err(e) = all_well {
            std::panic::resume_unwind(e);
        }
    });
}

/// Of a process that did nothing the reading before is repeated, so one that did must be told.
#[test]
fn a_process_that_takes_memory_is_read_again() {
    let dir = TempDir::new();
    let go = dir.path().join("go");
    let child = Child::new("grow", &go);
    let mut reader = Reader::default();
    let mut memory = || child.seen(&mut reader).unwrap().memory;
    let before = memory();
    assert!(before.abs_diff(memory()) < 1 << 20);
    std::fs::write(&go, "").unwrap();
    let after = before + GROWS as u64 - (1 << 20);
    soon(|| (memory() > after).then_some(()));
    // What it keeps from now on is what a reader that never saw it reads.
    let fresh = || child.seen(&mut Reader::default()).unwrap().memory;
    soon(|| (memory() == fresh()).then_some(()));
}

/// The count of pages that comes with the rest may miss as few as this.
#[cfg(target_os = "linux")]
#[test]
fn a_little_memory_given_back_is_noticed() {
    let dir = TempDir::new();
    let go = dir.path().join("go");
    let child = Child::new("shrink", &go);
    let mut reader = Reader::default();
    let mut memory = || child.seen(&mut reader).unwrap().memory;
    let before = memory();
    std::fs::write(&go, "").unwrap();
    soon(|| (memory() + (100 << 10) < before).then_some(()));
}

#[test]
fn killing_ends_a_process() {
    let mut child = Child::new("wait", "");
    let id = child.id();
    kill(id).unwrap();
    // Before anyone asked how it ended.
    soon(|| child.seen(&mut Reader::default()).is_none().then_some(()));
    assert!(matches!(kill(id), Err(No::Gone)));
    assert!(!child.process.wait().unwrap().success());
    assert!(matches!(kill(id), Err(No::Gone)));
    assert!(matches!(close(id), Err(No::Gone)));
}

#[test]
fn a_process_with_the_number_of_another_is_left_alone() {
    let mut child = Child::new("wait", "");
    let id = child.id();
    for started in [0, id.started - 1, id.started + 1] {
        let other = Id { started, ..id };
        assert!(matches!(kill(other), Err(No::Gone)));
        assert!(matches!(close(other), Err(No::Gone)));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(child.runs());
    assert_eq!(child.id(), id);
}

#[test]
fn what_the_system_needs_is_not_ended() {
    for pid in [0, if cfg!(windows) { 4 } else { 1 }] {
        let id = Id { pid, started: 0 };
        assert!(matches!(kill(id), Err(No::Critical)));
        assert!(matches!(close(id), Err(No::Critical)));
    }
    // To Linux's kill(), all processes.
    let all = Id {
        pid: u32::MAX,
        started: 0,
    };
    assert!(matches!(kill(all), Err(No::Gone)));
}

#[test]
fn a_file_has_the_processes_that_have_it_open() {
    let dir = TempDir::new();
    let (file, other) = (dir.join("a file"), dir.join("other"));
    std::fs::write(&file, "x").unwrap();
    std::fs::write(&other, "x").unwrap();
    let child = Child::new("open", &file);
    let id = child.id();
    let found = holders(&file).unwrap();
    // Wine 9's Restart Manager finds nothing.
    if wine() {
        return;
    }
    assert!(found.contains(&id));
    assert!(!holders(&other).unwrap().contains(&id));
    // The program it runs is a file too.
    let this = std::env::current_exe().unwrap();
    assert!(holders(&this).unwrap().contains(&id));
    drop(child);
    assert!(!holders(&file).unwrap().contains(&id));
}

#[test]
fn a_folder_and_a_missing_file_have_no_holders() {
    let dir = TempDir::new();
    let kind = |p: &Path| holders(p).unwrap_err().kind();
    assert_eq!(kind(&dir), ErrorKind::IsADirectory);
    assert_eq!(kind(&dir.join("none")), ErrorKind::NotFound);
}

#[cfg(target_os = "linux")]
fn map(path: &str) {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open(path).unwrap();
    let (null, fd) = (std::ptr::null_mut(), file.as_raw_fd());
    // SAFETY: a new piece of memory, which nothing uses, of an open file.
    let at = unsafe { libc::mmap(null, 1, libc::PROT_READ, libc::MAP_PRIVATE, fd, 0) };
    assert_ne!(at, libc::MAP_FAILED);
}

#[cfg(target_os = "linux")]
#[test]
fn a_mapped_file_is_in_use() {
    let dir = TempDir::new();
    let file = dir.join("mapped é");
    std::fs::write(&file, "x").unwrap();
    let child = Child::new("map", &file);
    assert!(holders(&file).unwrap().contains(&child.id()));
}

#[cfg(target_os = "linux")]
#[test]
fn closing_sends_a_process_the_signal_to_end() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = Child::new("wait", "");
    close(child.id()).unwrap();
    assert_eq!(child.process.wait().unwrap().signal(), Some(libc::SIGTERM));
}

/// A shell that becomes another program stays the same process.
#[cfg(target_os = "linux")]
#[test]
fn a_process_that_runs_another_program_is_read_again() {
    use std::io::Write;
    let script = "echo ready; read x; exec sleep 1000";
    let mut child = Child::of(Command::new("sh").args(["-c", script]));
    let mut reader = Reader::default();
    let shell = child.seen(&mut reader).unwrap();
    assert!(shell.command.unwrap().contains("read x"));
    child._stdin.as_ref().unwrap().write_all(b"\n").unwrap();
    // `sleep` may be one of many programs in one file.
    let sleep = soon(|| {
        let p = child.seen(&mut reader)?;
        (p.command.as_deref() == Some("sleep 1000")).then_some(p)
    });
    assert_eq!(sleep.id, shell.id);
    assert_ne!(sleep.name, shell.name);
    assert!(child.runs());
}

#[cfg(not(windows))]
fn wine() -> bool {
    false
}

#[cfg(windows)]
fn wine() -> bool {
    Path::new(r"C:\windows\system32\winecfg.exe").exists()
}

/// Windows' own "About Windows": a program with a title and a window.
#[cfg(windows)]
#[test]
fn a_program_of_the_system_s_has_a_title_and_closes() {
    let mut child = Child {
        process: Command::new("winver").spawn().unwrap(),
        _stdin: None,
        said: String::new(),
    };
    let mut reader = Reader::default();
    let p = soon(|| child.seen(&mut reader).filter(|p| p.title.is_some()));
    assert_eq!(p.name.to_lowercase(), "winver.exe");
    // Its window may not be there yet.
    soon(|| match close(p.id) {
        Err(No::NoWindow) => None,
        said => {
            said.unwrap();
            Some(())
        }
    });
    soon(|| (!child.runs()).then_some(()));
}

#[cfg(windows)]
mod window {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    /// Show a window, say its number and stay until it is closed; the child then ends with 7.
    pub fn show(deed: &str, with: &str) {
        let class = match deed {
            "frame" => register("ApplicationFrameWindow"),
            "core" => register("Windows.UI.Core.CoreWindow"),
            _ => oskit::wide("STATIC"),
        };
        let parent = with.parse::<usize>().unwrap_or(0) as HWND;
        let style = match deed {
            "core" => WS_CHILD | WS_VISIBLE,
            _ => WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        };
        // SAFETY: NUL-ended names; the window is this thread's, which handles its messages.
        unsafe {
            let make = |parent, style| {
                let (class, title) = (class.as_ptr(), class.as_ptr());
                let (at, size) = (CW_USEDEFAULT, 200);
                let none = null_mut();
                CreateWindowExW(
                    0,
                    class,
                    title,
                    style,
                    at,
                    at,
                    size,
                    size,
                    parent,
                    none,
                    none,
                    null(),
                )
            };
            let window = make(parent, style);
            assert!(!window.is_null(), "{}", std::io::Error::last_os_error());
            if deed == "owned" {
                // It has only this one to show, which is the other's.
                assert!(!make(window, style).is_null());
                ShowWindow(window, SW_HIDE);
            }
            println!("\nready {}", window as usize);
            let mut message = MSG::default();
            while IsWindow(window) != 0 && GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                DispatchMessageW(&message);
            }
        }
        std::process::exit(7);
    }

    fn register(name: &str) -> Vec<u16> {
        let name = oskit::wide(name);
        let class = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        // SAFETY: a NUL-ended name, which the call copies, and a procedure of the system's.
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        name
    }

    #[test]
    fn closing_closes_the_window() {
        let mut child = Child::new("window", "");
        close(child.id()).unwrap();
        assert_eq!(child.process.wait().unwrap().code(), Some(7));
    }

    #[test]
    fn a_program_without_a_window_of_its_own_cannot_be_asked() {
        for deed in ["wait", "owned"] {
            let mut child = Child::new(deed, "");
            let said = close(child.id());
            assert!(matches!(said, Err(No::NoWindow)), "{deed}: {said:?}");
            assert!(child.runs());
        }
    }

    /// A Store app's window is within one of another process.
    #[test]
    fn closing_a_store_app_closes_its_frame() {
        let mut frame = Child::new("frame", "");
        let app = Child::new("core", &frame.said);
        close(app.id()).unwrap();
        assert_eq!(frame.process.wait().unwrap().code(), Some(7));
    }
}
