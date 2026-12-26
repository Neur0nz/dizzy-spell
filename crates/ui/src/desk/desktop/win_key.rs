//! The Windows key, tapped on its own, as a hotkey (Settings; off unless turned on).
//!
//! Windows offers no hotkey that is a modifier alone, so a low-level keyboard hook watches for
//! the key going down and up again with nothing else in between. It takes no key from anyone:
//! every event is passed on, so Win+E, Win+L and the rest work as they do. For a tap it only puts
//! a press of a key with no meaning ([`MASK`]) before the release, and Windows then takes the two
//! for a combination and leaves the Start menu shut, as AutoHotkey's `A_MenuMaskKey` does it.
//!
//! Every key typed anywhere waits for the hook's answer, and Windows drops a hook that is slow
//! without a word. So it has a thread of its own that does nothing else, above the others in
//! priority, and it hands the tap over instead of acting on it.
//!
//! While a program running as administrator is in front, Windows shows the hook no keys (unless
//! Dizzy Spell runs so too), and the key opens the Start menu as ever.

/// Which presses of the Windows key are taps, from the key events in their order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Taps {
    /// The Windows key that is down, left or right, by its virtual key.
    held: Option<u32>,
    /// Whether nothing else was pressed with it so far.
    alone: bool,
}

impl Taps {
    /// The Windows key `vk` went down, or repeats while held. `was_down` is whether the system
    /// had it down before: a release that was not seen (Win+L locks the screen first) leaves
    /// `held` set, and the next press is a new one. `others` is whether a modifier, a mouse button
    /// or the other Windows key is down.
    fn win_down(self, vk: u32, was_down: bool, others: bool) -> Taps {
        if self.held == Some(vk) && was_down {
            return self;
        }
        Taps {
            held: Some(vk),
            alone: !others,
        }
    }

    /// Any other key went down.
    fn other_down(self) -> Taps {
        Taps {
            alone: false,
            ..self
        }
    }

    /// The Windows key `vk` is going up, after a mouse click with it or not: what is left, and
    /// whether this was a tap.
    fn win_up(self, vk: u32, clicked: bool) -> (Taps, bool) {
        let tap = self.held == Some(vk) && self.alone && !clicked;
        (Taps::default(), tap)
    }
}

#[cfg(windows)]
pub use hook::Hook;

#[cfg(windows)]
mod hook {
    use super::Taps;
    use std::cell::Cell;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::thread::JoinHandle;

    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN, VK_SHIFT,
        VK_XBUTTON1, VK_XBUTTON2,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
        UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_UP, MSG, PM_NOREMOVE,
        WH_KEYBOARD_LL, WM_APP, WM_QUIT,
    };

    /// A virtual key that Windows documents as unassigned, and the one AutoHotkey recommends for
    /// this.
    const MASK: u16 = 0xE8;

    /// Marks the key events this program sends, for the hook to let by.
    const OURS: usize = 0x4449_5A5A;

    /// To the hook's thread: the key was tapped.
    const TAPPED: u32 = WM_APP;

    const BUTTONS: [u16; 5] = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2];

    thread_local! {
        static TAPS: Cell<Taps> = const { Cell::new(Taps { held: None, alone: false }) };
    }

    /// The hook, there while this is.
    pub struct Hook {
        thread: u32,
        runs: Option<JoinHandle<()>>,
    }

    impl Hook {
        /// Watch the key, and call `tapped` for each tap; or why that cannot be.
        pub fn start(tapped: fn()) -> Result<Hook, String> {
            let (tx, rx) = mpsc::channel();
            let runs = std::thread::Builder::new()
                .name("dizzy-win-key".into())
                .spawn(move || run(tapped, &tx))
                .map_err(|e| e.to_string())?;
            let thread = rx.recv().map_err(|e| e.to_string())??;
            Ok(Hook {
                thread,
                runs: Some(runs),
            })
        }
    }

    impl Drop for Hook {
        fn drop(&mut self) {
            // SAFETY: takes plain values. The thread has a message queue, made before `start`
            // returned.
            let asked = unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) } != 0;
            // Waited for, so that turned off and on again there are never two.
            if let Some(runs) = self.runs.take().filter(|_| asked) {
                let _ = runs.join();
            }
        }
    }

    /// The hook's thread, until it is told to quit. Says its id, or why there is no hook.
    fn run(tapped: fn(), tx: &mpsc::Sender<Result<u32, String>>) {
        // SAFETY: all zero is a valid MSG, and the pointers are to it or null where that is
        // allowed. `heard` stays valid for as long as the program, and the hook is taken away on
        // the thread that set it.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            // Makes the thread's message queue, for `drop` and `heard` to post to.
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            let program = GetModuleHandleW(std::ptr::null());
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(heard), program, 0);
            if hook.is_null() {
                let _ = tx.send(Err(std::io::Error::last_os_error().to_string()));
                return;
            }
            let _ = tx.send(Ok(GetCurrentThreadId()));
            // Windows calls the hook from in here.
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == TAPPED {
                    tapped();
                }
            }
            UnhookWindowsHookEx(hook);
        }
    }

    /// Every key event there is, before anyone else has it.
    unsafe extern "system" fn heard(code: i32, what: WPARAM, event: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            // SAFETY: for this code Windows passes a KBDLLHOOKSTRUCT, valid during the call.
            let key = unsafe { &*(event as *const KBDLLHOOKSTRUCT) };
            // The press sent here comes back through this function before `mask` returns.
            if key.dwExtraInfo != OURS && ends_a_tap(key) && mask() {
                // Once the release is through: this returns first.
                // SAFETY: takes plain values.
                unsafe { PostThreadMessageW(GetCurrentThreadId(), TAPPED, 0, 0) };
            }
        }
        // SAFETY: what Windows passed, passed on.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, what, event) }
    }

    /// Count `key` in, and say whether it is the release that makes a tap.
    fn ends_a_tap(key: &KBDLLHOOKSTRUCT) -> bool {
        let (vk, up) = (key.vkCode, key.flags & LLKHF_UP != 0);
        let taps = TAPS.get();
        let win = [VK_LWIN, VK_RWIN].map(u32::from).contains(&vk);
        if !win {
            if !up {
                TAPS.set(taps.other_down());
            }
            return false;
        }
        if up {
            // A copy that is stopping shows no window: the Start menu opens again. The buttons
            // also say whether they were pressed since they were last asked about, which another
            // program's asking can hide.
            let clicked = BUTTONS.iter().fold(false, |c, b| state(*b) != 0 || c);
            let (taps, tap) = taps.win_up(vk, clicked);
            TAPS.set(taps);
            return tap && !crate::desk::STOPPING.load(Ordering::SeqCst);
        }
        let was_down = state(vk as u16) < 0;
        let other_win = if vk == u32::from(VK_LWIN) {
            VK_RWIN
        } else {
            VK_LWIN
        };
        let mut others = [VK_SHIFT, VK_CONTROL, VK_MENU, other_win]
            .iter()
            .any(|k| state(*k) < 0);
        if !was_down {
            // Every one is asked, for `clicked` to be about what comes after this.
            others = BUTTONS.iter().fold(others, |o, b| state(*b) < 0 || o);
        }
        TAPS.set(taps.win_down(vk, was_down, others));
        false
    }

    /// The key's or button's state before the event the hook is called for: negative while it is
    /// down.
    fn state(vk: u16) -> i16 {
        // SAFETY: takes a plain value.
        unsafe { GetAsyncKeyState(vk.into()) }
    }

    /// Press and release [`MASK`]. Whether both went in.
    fn mask() -> bool {
        send(&[(MASK, false), (MASK, true)], OURS)
    }

    /// Press (or, with true, release) these keys, marked `mark`. Whether all went in.
    pub(super) fn send(keys: &[(u16, bool)], mark: usize) -> bool {
        let inputs: Vec<INPUT> = keys
            .iter()
            .map(|&(vk, up)| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                        time: 0,
                        dwExtraInfo: mark,
                    },
                },
            })
            .collect();
        let (n, size) = (inputs.len() as u32, std::mem::size_of::<INPUT>() as i32);
        // SAFETY: the pointer is to `n` of them, `size` bytes each.
        unsafe { SendInput(n, inputs.as_ptr(), size) == n }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: u32 = 0x5B;
    const RIGHT: u32 = 0x5C;

    /// The key pressed with nothing else down.
    fn pressed(vk: u32) -> Taps {
        Taps::default().win_down(vk, false, false)
    }

    #[test]
    fn a_press_and_release_with_nothing_between_is_a_tap() {
        for vk in [LEFT, RIGHT] {
            assert_eq!(pressed(vk).win_up(vk, false), (Taps::default(), true));
            // Held for a while, it repeats.
            let held = pressed(vk).win_down(vk, true, false);
            assert!(held.win_up(vk, false).1);
        }
    }

    #[test]
    fn a_combination_or_a_click_with_it_is_no_tap() {
        assert!(!pressed(LEFT).other_down().win_up(LEFT, false).1, "Win+E");
        assert!(!pressed(LEFT).win_up(LEFT, true).1, "a click");
        let after = Taps::default().win_down(LEFT, false, true);
        assert!(!after.win_up(LEFT, false).1, "Ctrl was down first");
        let repeats = pressed(LEFT).other_down().win_down(LEFT, true, false);
        assert!(!repeats.win_up(LEFT, false).1, "still the same press");
    }

    #[test]
    fn both_windows_keys_together_are_no_tap() {
        let both = pressed(LEFT).win_down(RIGHT, false, true);
        let (left, first) = both.win_up(LEFT, false);
        assert!(!first && !left.win_up(RIGHT, false).1);
    }

    #[test]
    fn keys_typed_before_it_do_not_count_and_a_release_alone_is_nothing() {
        let typed = Taps::default().other_down();
        assert!(typed.win_down(LEFT, false, false).win_up(LEFT, false).1);
        assert!(!Taps::default().win_up(LEFT, false).1);
    }

    #[test]
    fn after_a_release_that_was_not_seen_the_next_press_is_a_new_one() {
        // Win+L: the screen is locked before the key is let go.
        let locked = pressed(LEFT).other_down();
        assert!(locked.win_down(LEFT, false, false).win_up(LEFT, false).1);
    }

    /// Presses real keys, for the whole desktop: run it alone, with nobody typing.
    #[cfg(windows)]
    #[test]
    #[ignore = "presses the Windows key"]
    fn the_hook_hears_taps_and_no_combinations() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        use std::time::Duration;
        static HEARD: AtomicU32 = AtomicU32::new(0);
        let win = LEFT as u16;
        // The key that means nothing, here not marked as the hook's own.
        let other = 0xE8;
        let after = |keys: &[(u16, bool)]| {
            HEARD.store(0, SeqCst);
            for key in keys {
                assert!(hook::send(&[*key], 0));
            }
            std::thread::sleep(Duration::from_millis(200));
            HEARD.load(SeqCst)
        };
        let tap = [(win, false), (win, true)];
        let hook = hook::Hook::start(|| {
            HEARD.fetch_add(1, SeqCst);
        })
        .unwrap();
        assert_eq!(after(&tap), 1);
        assert_eq!(after(&[tap, tap].concat()), 2);
        let combination = [(win, false), (other, false), (other, true), (win, true)];
        assert_eq!(after(&combination), 0);
        let shift = 0x10;
        let shifted = [(shift, false), (win, false), (win, true), (shift, true)];
        assert_eq!(after(&shifted), 0);
        drop(hook);
        // The last two open the Start menu, and shut it.
        assert_eq!(after(&[tap, tap].concat()), 0);
    }
}
