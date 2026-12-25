//! Saving as the program ends, however it is told to: Quit, the system ending the session (the
//! user signs out, or the computer shuts down or restarts), or a signal.
//!
//! The program is made to run all day behind its tray icon, so on most days it is the system
//! that ends it. Ended without a word, the next start, at sign-in, finds changes in the log: it
//! checks the whole index before it replays them, and writes it anew, all before the first
//! search (1M entries, cloud: 260 ms instead of 80 until the index is open, in proportion to
//! its size). Nothing is lost either way; saved here, that start has nothing to replay.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use engine::Engine;

/// How long the save may take. Cut short it costs no change, as after a crash, only the time to
/// replay the log. Less than a later copy waits for this one to be gone (`desk`).
const SAVE_WAIT: Duration = Duration::from_secs(8);

/// How long running opens get, so that their history is written, and other changes on disk
/// (`crate::finishing`, `inside::finish`), the time of the save included.
const FINISH_WAIT: Duration = Duration::from_secs(5);

/// Save the index and let what changes the disk finish, for a moment. Off the window's thread.
/// A save that waits on a drive or a share that no longer answers is left behind: the program
/// would otherwise stay, unseen, and hold the index's folder from the next copy.
pub fn save(engine: &Engine) {
    save_within(engine, SAVE_WAIT, FINISH_WAIT);
}

fn save_within(engine: &Engine, save: Duration, finish: Duration) {
    let began = Instant::now();
    crate::inside::finish();
    let saving = engine.clone();
    oskit::done_within(save, "save", move || saving.shutdown());
    crate::wait_for_running(finish.saturating_sub(began.elapsed()));
}

/// Set once the system ends the session.
static SESSION_ENDS: AtomicBool = AtomicBool::new(false);

/// Whether the program ends because the session does. Nothing is started then: a downloaded
/// update waits for the next start, as the updater would be ended while it replaces files.
pub fn session_ends() -> bool {
    SESSION_ENDS.load(Ordering::SeqCst)
}

/// Quit, or save, when the system says so, from now on.
pub fn listen(engine: &Engine) {
    #[cfg(target_os = "linux")]
    signals::listen();
    #[cfg(windows)]
    session::listen(engine.clone());
    #[cfg(not(windows))]
    let _ = engine;
}

/// SIGTERM (a session or service manager ending the program), SIGINT and SIGHUP (the terminal it
/// was started from) quit as the tray menu does. A second SIGTERM or SIGINT ends the program at
/// once. SIGHUP does not: as a terminal closes, its shell sends one and the system another.
#[cfg(target_os = "linux")]
mod signals {
    use std::io::{PipeReader, Read as _};
    use std::os::fd::IntoRawFd as _;
    use std::sync::atomic::{AtomicI32, Ordering};

    /// The end of the pipe the handler writes to.
    static TOLD: AtomicI32 = AtomicI32::new(-1);

    pub fn listen() {
        let Ok((rx, tx)) = std::io::pipe() else {
            return;
        };
        // Kept open for the life of the program, as a signal may come at any time.
        TOLD.store(tx.into_raw_fd(), Ordering::Release);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            catch(signal);
        }
        oskit::spawn("signals", move || wait(rx));
    }

    fn wait(mut rx: PipeReader) {
        let mut one = [0u8];
        if rx.read_exact(&mut one).is_ok() {
            crate::desk::ask_to_quit();
        }
    }

    /// Have `told` called for `signal`, and all but SIGHUP only once: then it does what it does
    /// by default. One that whoever started the program had it ignore (`nohup`) stays ignored.
    fn catch(signal: libc::c_int) {
        // SAFETY: `sigaction` reads and writes the structs it is given, which live across the
        // calls; all zero is a valid one, with no flags and nothing masked.
        unsafe {
            let mut now: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(signal, std::ptr::null(), &mut now) != 0
                || now.sa_sigaction == libc::SIG_IGN
            {
                return;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = told as extern "C" fn(libc::c_int) as libc::sighandler_t;
            new.sa_flags = libc::SA_RESTART;
            if signal != libc::SIGHUP {
                new.sa_flags |= libc::SA_RESETHAND;
            }
            libc::sigaction(signal, &new, std::ptr::null_mut());
        }
    }

    /// In a signal handler only a few calls are allowed; `write` is one.
    extern "C" fn told(_: libc::c_int) {
        // SAFETY: the errno of the code interrupted is put back; one byte from a live array goes
        // to a pipe that is never closed.
        unsafe {
            let errno = libc::__errno_location();
            let was = *errno;
            libc::write(TOLD.load(Ordering::Acquire), [1u8].as_ptr().cast(), 1);
            *errno = was;
        }
    }
}

/// Windows ends a session by telling each program's windows (`WM_QUERYENDSESSION`, then
/// `WM_ENDSESSION`), and then ends the program, as soon as they answered. winit answers for its
/// windows at once, and with only the tray icon there may be none. So a hidden window of our own,
/// on a thread of its own, answers the second message once the index is saved.
#[cfg(windows)]
mod session {
    use std::cell::RefCell;
    use std::time::Duration;

    use engine::Engine;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW, MSG,
        WM_ENDSESSION, WNDCLASSW, WS_POPUP,
    };

    /// Windows gives a program 5 seconds (`HungAppTimeout`) before it shows the user a list of
    /// what holds up the shutdown.
    const SAVE_WAIT: Duration = Duration::from_millis(4000);
    const FINISH_WAIT: Duration = Duration::from_millis(2000);

    thread_local! {
        /// What to save, on the window's thread.
        static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    }

    pub fn listen(engine: Engine) {
        oskit::spawn("session", move || {
            ENGINE.set(Some(engine));
            let class = oskit::wide("DizzySpellSession");
            // SAFETY: a class with our procedure, and a popup of it that is never shown; all
            // zero is a valid WNDCLASSW and MSG. A window for messages only (`HWND_MESSAGE`)
            // would not be told of the session. The loop ends with the program.
            unsafe {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    lpszClassName: class.as_ptr(),
                    ..std::mem::zeroed()
                };
                RegisterClassW(&wc);
                let none = std::ptr::null_mut();
                let window = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    class.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    none,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                );
                if window.is_null() {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&msg);
                }
            }
        });
    }

    unsafe extern "system" fn proc(w: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // `wp` is 0 when the session goes on after all: another program refused.
        if m == WM_ENDSESSION && wp != 0 {
            if let Some(engine) = ENGINE.take() {
                super::SESSION_ENDS.store(true, super::Ordering::SeqCst);
                crate::desk::stopping();
                super::save_within(&engine, SAVE_WAIT, FINISH_WAIT);
                // Asked to close for an update of its files, nothing ends the program but itself.
                crate::desk::ask_to_quit();
            }
            return 0;
        }
        // SAFETY: the message as Windows handed it over.
        unsafe { DefWindowProcW(w, m, wp, lp) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_stops_the_engine() {
        let engine = Engine::new(Vec::new());
        save(&engine);
        assert!(engine.is_shut_down());
    }
}
