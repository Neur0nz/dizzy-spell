//! What a crash leaves behind for the user to send.
//!
//! The Windows build has no console, so a panic's message went nowhere and the window just
//! vanished. Now every panic is written to `crash.log` beside the index (on Windows
//! `%LOCALAPPDATA%\dizzy-spell\crash.log`): when, which version, what the window was drawing
//! with, the message, where, and a backtrace. On Windows a crash that is no panic (an access
//! violation in a graphics driver, say) is written there too, with the module it happened in.
//!
//! Not every panic is a crash: iced catches the ones in its SVG renderer (resvg, drawing a
//! theme's icon) and draws on, and a worker's panic ends only its task. So a panic goes into
//! the log when it happens, and is a crash only once it ends the program: when it unwinds out
//! of the window's run ([`guard`]; winit carries a panic in its callbacks out of its event
//! loop on every platform) or aborts it (a panic where nothing can unwind, such as a window
//! procedure of our own). The next start says so in the status line, with the file's path.
//!
//! A crash in the graphics stack (a panic in wgpu, or a native crash in a Direct3D, Vulkan,
//! OpenGL or driver module on the window's thread or one the program did not name) also makes
//! later starts draw without the graphics card (`crate::renderer`). A native crash on one of
//! the program's own named workers (the preview's, which ask the shell for thumbnails) is only
//! logged: the shell's thumbnail handlers load graphics modules too, and the window drew fine.
//!
//! What is not caught: a process that ends without an exception or a panic reaching us, such
//! as `abort`, a `__fastfail` (a corrupted heap or a failed stack check on Windows) or a kill.
//! The release builds carry no symbols, so their backtraces are addresses: each frame's and,
//! on Windows, where the exe was loaded, which together give offsets into the build to look up
//! later. Writing the log after a native crash is best-effort: the heap or the disk may be in
//! no state for it.

use std::cell::Cell;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::renderer;

#[cfg(windows)]
mod windows;

/// The crash log, newest at the end.
const LOG: &str = "crash.log";
/// Present after a crash the user has not been told about yet: its one-line summary.
const NEW: &str = "crash.new";
/// The log is cut back to its newest half past this size.
const LOG_MAX: u64 = 1 << 20;

/// Where the crash files go: beside the index.
pub(crate) fn dir() -> Option<PathBuf> {
    // Tests leave the files of whoever runs them alone.
    if cfg!(test) {
        return None;
    }
    engine::default_index_dir().and_then(|d| d.parent().map(Path::to_path_buf))
}

/// Write panics and (on Windows) native crashes to the crash log. First thing in `main`, on
/// the thread that runs the window.
pub fn install() {
    WINDOW_THREAD.with(|w| w.set(true));
    let earlier = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_panic(info);
        earlier(info);
    }));
    #[cfg(windows)]
    windows::install();
}

/// Run the window, `run`, and make what ends it a crash the next start tells about: a panic
/// that unwinds out of it, or the error it returns when the renderer cannot start. The panic
/// goes on unwinding afterwards, as it would have.
pub fn guard(run: impl FnOnce() -> iced::Result) -> iced::Result {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(result) => result.inspect_err(|e| record_error(e)),
        Err(payload) => {
            let message = payload_message(&*payload);
            let last = LAST.try_with(Cell::take).ok().flatten();
            // winit and others hand a panic on with `resume_unwind`, which skips the hook; the
            // hook's record of it on this thread is the one to name, if it is this panic.
            let last = last.filter(|l| l.message == message).unwrap_or(Panic {
                message,
                at: "unknown".into(),
                graphical: false,
            });
            let mut entry = header("crash");
            entry.push_str(&format!(
                "thread: the window's\nended by the panic logged before: {}\n\n",
                last.summary()
            ));
            write_log(&entry);
            mark(&last.summary(), last.graphical.then_some("a panic in wgpu"));
            std::panic::resume_unwind(payload)
        }
    }
}

thread_local! {
    /// Whether this thread runs the window (set by [`install`]). Constant-initialised and
    /// with nothing to drop, so it can be read at any time, even as the thread ends.
    static WINDOW_THREAD: Cell<bool> = const { Cell::new(false) };
    /// This thread's latest panic, for [`guard`] or the abort that may follow it.
    static LAST: Cell<Option<Panic>> = const { Cell::new(None) };
}

/// Whether the calling thread runs the window.
fn on_window_thread() -> bool {
    WINDOW_THREAD.try_with(Cell::get).unwrap_or(false)
}

/// A panic as the hook saw it.
struct Panic {
    /// The panic's message, whole.
    message: String,
    /// Where it was raised.
    at: String,
    /// Whether it came from the graphics stack.
    graphical: bool,
}

impl Panic {
    /// One line for the status line's notice: the message's first line, cut short, and where.
    fn summary(&self) -> String {
        let first = self.message.lines().next().unwrap_or("");
        let first: String = first.chars().take(120).collect();
        format!("{first} at {}", self.at)
    }
}

/// What the standard library says when a panic reaches a place it cannot unwind out of (a
/// callback from C or the system, or a destructor during unwinding) and it aborts the process.
const ABORTING: [&str; 2] = [
    "panic in a function that cannot unwind",
    "panic in a destructor during cleanup",
];

/// A panic payload's message: a `&str` or a `String`, as `panic!` makes them.
fn payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".into())
}

/// What to tell the user about a crash in an earlier run, once: `None` if there was none
/// since they were last told.
pub fn take_notice() -> Option<String> {
    static TOLD: AtomicBool = AtomicBool::new(false);
    if TOLD.swap(true, Ordering::Relaxed) {
        return None;
    }
    let d = dir()?;
    fs::remove_file(d.join(NEW)).ok()?;
    Some(notice(&d.join(LOG), renderer::spared_for_failing()))
}

/// The status line is narrow and cuts long text in the middle, so the path and a few words.
/// On Windows the path starts `%LOCALAPPDATA%`, which Explorer's address bar takes as it is.
fn notice(log: &Path, software: bool) -> String {
    let shown = if cfg!(windows) {
        oskit::dirs::data()
            .and_then(|base| log.strip_prefix(base).ok())
            .map(|rest| format!("%LOCALAPPDATA%\\{}", rest.display()))
    } else {
        None
    };
    let shown = shown.unwrap_or_else(|| log.display().to_string());
    if software {
        format!("Crashed last time, now drawing in software. Report: {shown}")
    } else {
        format!("Crashed last time. Report: {shown}")
    }
}

/// The panic `info`, into the log, and remembered on its thread for [`guard`]. It is a crash
/// only once it ends the program, so it is marked as one here only when the standard library
/// is about to abort over it. A backtrace is taken by force only on the window's thread:
/// workers' panics are mostly a decoder's, caught and harmless, and `RUST_BACKTRACE` asks for
/// theirs.
fn record_panic(info: &std::panic::PanicHookInfo<'_>) {
    let window = on_window_thread();
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("unnamed");
    let message = payload_message(info.payload());
    let file = info.location().map_or("", |l| l.file());
    let at = info
        .location()
        .map_or_else(|| "unknown".into(), |l| l.to_string());
    let backtrace = if window {
        std::backtrace::Backtrace::force_capture()
    } else {
        std::backtrace::Backtrace::capture()
    };
    let graphical = graphics_panic(file, &message);
    let mut entry = header("panic");
    // `#` prints every frame with its address, which is all a build without symbols has.
    entry.push_str(&format!(
        "thread: {name}\npanic: {message}\nat: {at}\nbacktrace:\n{backtrace:#}\n\n"
    ));
    write_log(&entry);
    if ABORTING.contains(&message.as_str()) {
        // The panic that led here, if this thread had one, is the one to name.
        let cause = LAST.try_with(Cell::take).ok().flatten();
        let summary = cause
            .as_ref()
            .map_or_else(|| message.clone(), Panic::summary);
        let graphical = cause.is_some_and(|c| c.graphical);
        mark(&summary, graphical.then_some("a panic in wgpu"));
    } else {
        let _ = LAST.try_with(|l| {
            l.set(Some(Panic {
                message,
                at,
                graphical,
            }))
        });
    }
}

/// An entry's first lines: what, when, the version, the system and the renderer.
pub fn header(what: &str) -> String {
    let (backend, adapter) = renderer::graphics()
        .map(|(b, a)| (b.as_str(), a.as_str()))
        .unwrap_or(("not made yet", ""));
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let h = format!(
        "=== {what} {} ===\nversion and drivers: {}\nsystem: {} {}\ngraphics: {backend} {adapter}\n\
         environment: ICED_BACKEND={} WGPU_BACKEND={} ICED_PRESENT_MODE={} DIZZY_RENDERER={}\n",
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
        renderer::setup(),
        std::env::consts::OS,
        std::env::consts::ARCH,
        env("ICED_BACKEND"),
        env("WGPU_BACKEND"),
        env("ICED_PRESENT_MODE"),
        env("DIZZY_RENDERER"),
    );
    // A backtrace's addresses less this are offsets into the exe, which its build's symbols
    // can name later.
    #[cfg(windows)]
    let h = h + &format!("exe loaded at: {:#x}\n", windows::exe_base());
    h
}

/// The renderer could not start at all: iced returns the error from `run`, and the window
/// never shows. Into the log, and the next start tells.
fn record_error(error: &dyn std::fmt::Display) {
    let mut entry = header("error");
    entry.push_str(&format!("error: {error}\n\n"));
    write_log(&entry);
    mark(&format!("{error}"), None);
}

/// Tell the next start about a crash summed up as `summary`; when it was the graphics
/// stack's (`graphical` says how), draw in software from then on (`renderer::crashed`).
fn mark(summary: &str, graphical: Option<&str>) {
    let Some(d) = dir() else {
        return;
    };
    let _ = fs::create_dir_all(&d);
    let _ = fs::write(d.join(NEW), summary);
    if let Some(why) = graphical {
        renderer::crashed(why);
    }
}

/// Append `entry` to the crash log.
fn write_log(entry: &str) {
    write(LOG, LOG_MAX, entry);
}

/// Append `entry` to the log named `log`, cutting it back to its newest half once it is past
/// `max` bytes.
pub fn write(log: &str, max: u64, entry: &str) {
    let Some(d) = dir() else {
        return;
    };
    let _ = fs::create_dir_all(&d);
    let path = d.join(log);
    if fs::metadata(&path).is_ok_and(|m| m.len() > max) {
        if let Ok(old) = fs::read(&path) {
            let _ = fs::write(&path, newest_half(&old));
        }
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(entry.as_bytes());
    }
}

/// The newest half of a log, from the first entry that starts in it.
fn newest_half(log: &[u8]) -> &[u8] {
    let half = &log[log.len() / 2..];
    half.windows(4)
        .position(|w| w == b"=== ")
        .map_or(half, |i| &half[i..])
}

/// Whether a panic at `file` saying `message` came from the graphics stack.
fn graphics_panic(file: &str, message: &str) -> bool {
    message.starts_with("wgpu error")
        || file.split(['/', '\\']).any(|c| {
            ["wgpu-", "wgpu_", "iced_wgpu", "naga-", "cryoglyph"]
                .iter()
                .any(|p| c.starts_with(p))
        })
}

/// Whether the thread named `name` starts the graphics card (iced_wgpu's `prepare` names them),
/// or is one nobody named: a driver's own.
#[cfg_attr(not(windows), allow(dead_code))]
fn starts_graphics(name: Option<&str>) -> bool {
    name.is_none_or(|n| n.starts_with("wgpu-"))
}

/// Whether a native crash in the module named `name` (a DLL's file name) is the graphics
/// stack's: Direct3D, DXGI, DirectComposition, WARP, Vulkan, OpenGL, or an NVIDIA, AMD or
/// Intel driver.
#[cfg_attr(not(windows), allow(dead_code))]
fn graphics_module(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "d3d",
        "dxgi",
        "dcomp",
        "dxcore",
        "dxil",
        "dxcompiler",
        "vulkan",
        "opengl32",
        "nvwgf",
        "nvogl",
        "nvldumd",
        "nvd3dum",
        "nvgpucomp",
        "nvoptix",
        "amdxc",
        "amdvlk",
        "atiu",
        "atidxx",
        "aticfx",
        "atio",
        "igd",
        "igxe",
        "igc",
        "intelocl",
        "ig9icd",
        "ig11icd",
        "ig12icd",
    ]
    .iter()
    .any(|p| n.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_in_wgpu_is_the_graphics_stacks() {
        let reg = "C:\\Users\\a\\.cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f";
        assert!(graphics_panic(
            &format!("{reg}\\wgpu-27.0.1\\src\\backend\\wgpu_core.rs"),
            "x"
        ));
        assert!(graphics_panic(
            &format!("{reg}/iced_wgpu-0.14.0/src/quad.rs"),
            "x"
        ));
        assert!(graphics_panic(
            "/r/naga-27.0.0/src/back/hlsl/writer.rs",
            "x"
        ));
        assert!(graphics_panic("src/x.rs", "wgpu error: Validation Error"));
        assert!(!graphics_panic(
            "crates/ui/src/tip.rs",
            "index out of bounds"
        ));
        assert!(!graphics_panic(
            &format!("{reg}/iced_tiny_skia-0.14.1/src/engine.rs"),
            "x"
        ));
    }

    #[test]
    fn a_driver_crash_while_it_starts_switches_to_software() {
        assert!(starts_graphics(Some("wgpu-instance")));
        assert!(starts_graphics(Some("wgpu-start")));
        assert!(starts_graphics(None));
        assert!(!starts_graphics(Some("dizzy-preview")));
    }

    #[test]
    fn a_crash_in_a_driver_module_is_the_graphics_stacks() {
        for m in [
            "d3d12.dll",
            "D3D12Core.dll",
            "d3d10warp.dll",
            "nvwgf2umx.dll",
            "igd12umd64.dll",
            "amdxc64.dll",
            "vulkan-1.dll",
            "DXGI.dll",
            "dcomp.dll",
        ] {
            assert!(graphics_module(m), "{m}");
        }
        for m in [
            "ntdll.dll",
            "KERNELBASE.dll",
            "dizzy-spell.exe",
            "user32.dll",
            "comctl32.dll",
        ] {
            assert!(!graphics_module(m), "{m}");
        }
    }

    #[test]
    fn a_long_log_keeps_its_newest_whole_entries() {
        let log = b"=== crash 1 ===\naaaaaaaaaaaaaaaaaaaaaaaa\n=== crash 2 ===\nbbbb\n=== crash 3 ===\nc\n";
        let kept = newest_half(log);
        assert!(
            kept.starts_with(b"=== crash"),
            "{}",
            String::from_utf8_lossy(kept)
        );
        assert!(kept.ends_with(b"c\n"));
        assert!(kept.len() <= log.len() / 2 + 1);
    }

    #[test]
    fn a_crash_is_summed_up_in_one_short_line() {
        let p = Panic {
            message: format!("{}\nsecond line", "x".repeat(300)),
            at: "crates/ui/src/tip.rs:12:5".into(),
            graphical: false,
        };
        let s = p.summary();
        assert!(!s.contains('\n'), "{s}");
        assert!(s.ends_with(" at crates/ui/src/tip.rs:12:5"), "{s}");
        assert_eq!(s.chars().filter(|&c| c == 'x').count(), 120);
    }

    #[test]
    fn a_panic_message_is_read_from_either_kind_of_payload() {
        let s: Box<dyn std::any::Any + Send> = Box::new("static");
        assert_eq!(payload_message(&*s), "static");
        let s: Box<dyn std::any::Any + Send> = Box::new(String::from("formatted 1"));
        assert_eq!(payload_message(&*s), "formatted 1");
        let s: Box<dyn std::any::Any + Send> = Box::new(7u8);
        assert_eq!(payload_message(&*s), "(no message)");
    }

    #[test]
    fn the_notice_names_the_log() {
        let n = notice(Path::new("/d/crash.log"), true);
        assert!(n.ends_with("/d/crash.log"), "{n}");
        assert!(n.contains("software"));
    }
}
