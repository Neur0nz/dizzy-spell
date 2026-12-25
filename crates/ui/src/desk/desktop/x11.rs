//! The hotkey on X11, with no wait. global-hotkey's X11 backend looks for key presses every
//! 50 ms, so a press waited 25 ms on average (32 ms measured from key to summon under Xvfb)
//! before the program heard of it. Here a thread blocks on the X connection instead, and a
//! press is passed on as the server sends it.
//!
//! The key is grabbed as global-hotkey grabs it, so a hotkey works, and fails, as it did: a
//! passive grab on the root window for each state of NumLock and CapsLock, and BadAccess when
//! another program holds the key. The table from key to keysym is global-hotkey's too.
//!
//! The connection is shared: grabbing, from the caller's thread, needs no message to the
//! listening thread, which only reads which key is held now. Only dropping the grabber sends
//! it something, an event to its own window, to stop it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, GrabMode, KeyButMask,
    Keycode, ModMask, Window, WindowClass,
};
use x11rb::protocol::{xkb, ErrorKind, Event};
use x11rb::rust_connection::RustConnection;
use xkeysym::RawKeysym;

/// A key with its modifiers, as the X server knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Grab {
    keycode: Keycode,
    mods: ModMask,
}

impl Grab {
    /// Whether a key event with `keycode` and `state` is this key, whatever NumLock, CapsLock
    /// and the mouse buttons are.
    fn matches(self, keycode: Keycode, state: KeyButMask) -> bool {
        keycode == self.keycode && u16::from(state & mods_that_count()) == u16::from(self.mods)
    }
}

/// The modifiers a hotkey is made of; the lock keys and mouse buttons are left out.
fn mods_that_count() -> KeyButMask {
    KeyButMask::CONTROL | KeyButMask::SHIFT | KeyButMask::MOD1 | KeyButMask::MOD4
}

/// The lock states a key is grabbed in as well: X11 matches a grab's modifiers exactly, and
/// counts NumLock (Mod2) and CapsLock as modifiers while they are on.
fn lock_states() -> [ModMask; 4] {
    [
        ModMask::default(),
        ModMask::M2,
        ModMask::LOCK,
        ModMask::M2 | ModMask::LOCK,
    ]
}

/// The hotkey listener on one X connection, alive while this is.
pub struct Grabber {
    conn: Arc<RustConnection>,
    root: Window,
    /// A window of this connection's own, never shown: an event sent to it wakes the thread.
    wake: Window,
    /// The key grabbed now, read by the thread on each key event.
    held: Arc<Mutex<Option<Grab>>>,
    stop: Arc<AtomicBool>,
}

impl Grabber {
    /// Connect to the X server named by `DISPLAY` and start a thread that calls `pressed` each
    /// time the key set with [`Grabber::set`] goes down (not again while it is held).
    pub fn start(pressed: impl Fn() + Send + 'static) -> Result<Grabber, String> {
        let (conn, screen) = RustConnection::connect(None).map_err(|e| format!("No X11: {e}"))?;
        let conn = Arc::new(conn);
        let root = conn.setup().roots[screen].root;
        // A key held down comes as presses and one release, not as press-release pairs, so
        // that holding the hotkey summons once.
        xkb::ConnectionExt::xkb_use_extension(&*conn, 1, 0)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| format!("No XKB: {e}"))?;
        xkb::ConnectionExt::xkb_per_client_flags(
            &*conn,
            xkb::ID::USE_CORE_KBD.into(),
            xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
            xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| format!("No XKB: {e}"))?;
        let wake = conn.generate_id().map_err(|e| e.to_string())?;
        conn.create_window(
            0,
            wake,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())?;
        let held = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (c, h, s) = (conn.clone(), held.clone(), stop.clone());
        std::thread::Builder::new()
            .name("dizzy-hotkey".into())
            .spawn(move || listen(&c, &h, &s, pressed))
            .map_err(|e| e.to_string())?;
        Ok(Grabber {
            conn,
            root,
            wake,
            held,
            stop,
        })
    }

    /// Make `key` the hotkey, in place of the one held; or why it cannot be, and then the one
    /// held stays.
    pub fn set(&self, key: HotKey) -> Result<(), String> {
        let grab = self.grab_for(key)?;
        let old = *self.held.lock().unwrap();
        if old == Some(grab) {
            return Ok(());
        }
        for m in lock_states() {
            let checked = self
                .conn
                .grab_key(
                    false,
                    self.root,
                    grab.mods | m,
                    grab.keycode,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .map_err(|e| e.to_string())
                .and_then(|cookie| match cookie.check() {
                    Ok(()) => Ok(()),
                    Err(ReplyError::X11Error(e)) if e.error_kind == ErrorKind::Access => {
                        Err("X11 BadAccess: another client grabbed it".to_string())
                    }
                    Err(e) => Err(e.to_string()),
                });
            if let Err(why) = checked {
                // Leave none of it grabbed: a key that works only with NumLock on is worse.
                self.ungrab(grab);
                return Err(why);
            }
        }
        *self.held.lock().unwrap() = Some(grab);
        if let Some(old) = old {
            self.ungrab(old);
        }
        Ok(())
    }

    fn ungrab(&self, grab: Grab) {
        for m in lock_states() {
            if let Ok(cookie) = self.conn.ungrab_key(grab.keycode, self.root, grab.mods | m) {
                // Waits for the server, so that the key is free once this returns.
                let _ = cookie.check();
            }
        }
    }

    /// `key` as the server knows it, on its keyboard now.
    fn grab_for(&self, key: HotKey) -> Result<Grab, String> {
        let sym = keysym(key.key).ok_or_else(|| format!("No X11 key for {}", key.key))?;
        let setup = self.conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let map = self
            .conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        let keycode = keycode_of(min, map.keysyms_per_keycode, &map.keysyms, sym)
            .ok_or_else(|| format!("No key on this keyboard for {}", key.key))?;
        Ok(Grab {
            keycode,
            mods: x11_mods(key.mods),
        })
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        let held = self.held.lock().unwrap().take();
        if let Some(grab) = held {
            self.ungrab(grab);
        }
        self.stop.store(true, Ordering::SeqCst);
        // With no event mask, the event goes to the client that made the window: this one.
        let wake = ClientMessageEvent::new(32, self.wake, AtomEnum::NONE, [0u32; 5]);
        if let Ok(cookie) = self
            .conn
            .send_event(false, self.wake, EventMask::NO_EVENT, wake)
        {
            cookie.ignore_error();
        }
        let _ = self.conn.flush();
    }
}

/// Wait for key events and call `pressed` for each press of the key held, until stopped or
/// the connection is lost.
fn listen(
    conn: &RustConnection,
    held: &Mutex<Option<Grab>>,
    stop: &AtomicBool,
    pressed: impl Fn(),
) {
    // Whether the key is down: a held key's repeats do not summon again.
    let mut down = false;
    while let Ok(event) = conn.wait_for_event() {
        match event {
            Event::KeyPress(e) => {
                let now = *held.lock().unwrap();
                if now.is_some_and(|g| g.matches(e.detail, e.state)) && !down {
                    down = true;
                    pressed();
                }
            }
            Event::KeyRelease(_) => down = false,
            Event::ClientMessage(_) if stop.load(Ordering::SeqCst) => return,
            _ => {}
        }
    }
}

/// The X11 modifiers for `mods`. Super and Meta are both Mod4, as global-hotkey has them.
fn x11_mods(mods: Modifiers) -> ModMask {
    let mut out = ModMask::default();
    if mods.contains(Modifiers::SHIFT) {
        out |= ModMask::SHIFT;
    }
    #[allow(deprecated)]
    if mods.intersects(Modifiers::SUPER | Modifiers::META) {
        out |= ModMask::M4;
    }
    if mods.contains(Modifiers::ALT) {
        out |= ModMask::M1;
    }
    if mods.contains(Modifiers::CONTROL) {
        out |= ModMask::CONTROL;
    }
    out
}

/// The first keycode whose keysyms include `sym`, in a keyboard mapping that starts at
/// keycode `min` with `per` keysyms for each keycode.
fn keycode_of(min: Keycode, per: u8, keysyms: &[u32], sym: RawKeysym) -> Option<Keycode> {
    if per == 0 {
        return None;
    }
    let at = keysyms
        .chunks(per as usize)
        .position(|k| k.contains(&sym))?;
    Keycode::try_from(usize::from(min) + at).ok()
}

/// The keysym of `key`: global-hotkey's table.
fn keysym(key: Code) -> Option<RawKeysym> {
    use xkeysym::key as k;
    Some(match key {
        Code::KeyA => k::A,
        Code::KeyB => k::B,
        Code::KeyC => k::C,
        Code::KeyD => k::D,
        Code::KeyE => k::E,
        Code::KeyF => k::F,
        Code::KeyG => k::G,
        Code::KeyH => k::H,
        Code::KeyI => k::I,
        Code::KeyJ => k::J,
        Code::KeyK => k::K,
        Code::KeyL => k::L,
        Code::KeyM => k::M,
        Code::KeyN => k::N,
        Code::KeyO => k::O,
        Code::KeyP => k::P,
        Code::KeyQ => k::Q,
        Code::KeyR => k::R,
        Code::KeyS => k::S,
        Code::KeyT => k::T,
        Code::KeyU => k::U,
        Code::KeyV => k::V,
        Code::KeyW => k::W,
        Code::KeyX => k::X,
        Code::KeyY => k::Y,
        Code::KeyZ => k::Z,
        Code::Backslash => k::backslash,
        Code::IntlBackslash => k::backslash,
        Code::IntlRo => k::kana_RO,
        Code::IntlYen => k::yen,
        Code::BracketLeft => k::bracketleft,
        Code::BracketRight => k::bracketright,
        Code::Backquote => k::quoteleft,
        Code::Comma => k::comma,
        Code::Digit0 => k::_0,
        Code::Digit1 => k::_1,
        Code::Digit2 => k::_2,
        Code::Digit3 => k::_3,
        Code::Digit4 => k::_4,
        Code::Digit5 => k::_5,
        Code::Digit6 => k::_6,
        Code::Digit7 => k::_7,
        Code::Digit8 => k::_8,
        Code::Digit9 => k::_9,
        Code::Equal => k::equal,
        Code::Minus => k::minus,
        Code::Period => k::period,
        Code::Quote => k::apostrophe,
        Code::Semicolon => k::semicolon,
        Code::Slash => k::slash,
        Code::Backspace => k::BackSpace,
        Code::CapsLock => k::Caps_Lock,
        Code::ContextMenu => k::Menu,
        Code::Enter => k::Return,
        Code::Space => k::space,
        Code::Tab => k::Tab,
        Code::Convert => k::Henkan,
        Code::KanaMode => k::Hiragana_Katakana,
        Code::Lang1 => k::Hangul,
        Code::Lang2 => k::Hangul_Hanja,
        Code::Lang3 => k::Katakana,
        Code::Lang4 => k::Hiragana,
        Code::Lang5 => k::Zenkaku_Hankaku,
        Code::NonConvert => k::Muhenkan,
        Code::Delete => k::Delete,
        Code::End => k::End,
        Code::Help => k::Help,
        Code::Home => k::Home,
        Code::Insert => k::Insert,
        Code::PageDown => k::Page_Down,
        Code::PageUp => k::Page_Up,
        Code::ArrowDown => k::Down,
        Code::ArrowLeft => k::Left,
        Code::ArrowRight => k::Right,
        Code::ArrowUp => k::Up,
        Code::Numpad0 => k::KP_0,
        Code::Numpad1 => k::KP_1,
        Code::Numpad2 => k::KP_2,
        Code::Numpad3 => k::KP_3,
        Code::Numpad4 => k::KP_4,
        Code::Numpad5 => k::KP_5,
        Code::Numpad6 => k::KP_6,
        Code::Numpad7 => k::KP_7,
        Code::Numpad8 => k::KP_8,
        Code::Numpad9 => k::KP_9,
        Code::NumpadAdd => k::KP_Add,
        Code::NumpadClear => k::KP_Begin,
        Code::NumpadComma => k::KP_Separator,
        Code::NumpadDecimal => k::KP_Decimal,
        Code::NumpadDivide => k::KP_Divide,
        Code::NumpadEnter => k::KP_Enter,
        Code::NumpadEqual => k::KP_Equal,
        Code::NumpadMultiply => k::KP_Multiply,
        Code::NumpadSubtract => k::KP_Subtract,
        Code::Escape => k::Escape,
        Code::PrintScreen => k::Print,
        Code::ScrollLock => k::Scroll_Lock,
        Code::NumLock => k::Num_Lock,
        Code::F1 => k::F1,
        Code::F2 => k::F2,
        Code::F3 => k::F3,
        Code::F4 => k::F4,
        Code::F5 => k::F5,
        Code::F6 => k::F6,
        Code::F7 => k::F7,
        Code::F8 => k::F8,
        Code::F9 => k::F9,
        Code::F10 => k::F10,
        Code::F11 => k::F11,
        Code::F12 => k::F12,
        Code::F13 => k::F13,
        Code::F14 => k::F14,
        Code::F15 => k::F15,
        Code::F16 => k::F16,
        Code::F17 => k::F17,
        Code::F18 => k::F18,
        Code::F19 => k::F19,
        Code::F20 => k::F20,
        Code::F21 => k::F21,
        Code::F22 => k::F22,
        Code::F23 => k::F23,
        Code::F24 => k::F24,
        Code::F25 => k::F25,
        Code::F26 => k::F26,
        Code::F27 => k::F27,
        Code::F28 => k::F28,
        Code::F29 => k::F29,
        Code::F30 => k::F30,
        Code::F31 => k::F31,
        Code::F32 => k::F32,
        Code::F33 => k::F33,
        Code::F34 => k::F34,
        Code::F35 => k::F35,
        Code::BrowserBack => k::XF86_Back,
        Code::BrowserFavorites => k::XF86_Favorites,
        Code::BrowserForward => k::XF86_Forward,
        Code::BrowserHome => k::XF86_HomePage,
        Code::BrowserRefresh => k::XF86_Refresh,
        Code::BrowserSearch => k::XF86_Search,
        Code::BrowserStop => k::XF86_Stop,
        Code::Eject => k::XF86_Eject,
        Code::LaunchApp1 => k::XF86_MyComputer,
        Code::LaunchApp2 => k::XF86_Calculator,
        Code::LaunchMail => k::XF86_Mail,
        Code::MediaSelect => k::XF86_AudioMedia,
        Code::Power => k::XF86_PowerOff,
        Code::Sleep => k::XF86_Sleep,
        Code::WakeUp => k::XF86_WakeUp,
        Code::Again => k::Redo,
        Code::Find => k::Find,
        Code::Undo => k::Undo,
        Code::Hiragana => k::Hiragana,
        Code::Katakana => k::Katakana,
        Code::AudioVolumeDown => k::XF86_AudioLowerVolume,
        Code::AudioVolumeMute => k::XF86_AudioMute,
        Code::AudioVolumeUp => k::XF86_AudioRaiseVolume,
        Code::MediaPlay => k::XF86_AudioPlay,
        Code::MediaPause => k::XF86_AudioPause,
        Code::MediaStop => k::XF86_AudioStop,
        Code::MediaTrackNext => k::XF86_AudioNext,
        Code::MediaTrackPrevious => k::XF86_AudioPrev,
        Code::Pause => k::Pause,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn modifiers_map_to_x11_modifiers() {
        assert_eq!(x11_mods(Modifiers::ALT), ModMask::M1);
        assert_eq!(
            x11_mods(Modifiers::CONTROL | Modifiers::SHIFT),
            ModMask::CONTROL | ModMask::SHIFT
        );
        assert_eq!(x11_mods(Modifiers::META), ModMask::M4);
        #[allow(deprecated)]
        let legacy_super = x11_mods(Modifiers::SUPER);
        assert_eq!(legacy_super, ModMask::M4);
        assert_eq!(x11_mods(Modifiers::empty()), ModMask::default());
    }

    #[test]
    fn the_hotkeys_words_reach_their_keysyms() {
        let (key, _) = super::super::parse_hotkey(super::super::DEFAULT_HOTKEY).unwrap();
        assert_eq!(keysym(key.key), Some(0x20));
        assert_eq!(x11_mods(key.mods), ModMask::M1);
        let (key, _) = super::super::parse_hotkey("ctrl+shift+k").unwrap();
        assert_eq!(keysym(key.key), Some(u32::from(b'K')));
        assert_eq!(x11_mods(key.mods), ModMask::CONTROL | ModMask::SHIFT);
        assert_eq!(keysym(Code::F5), Some(0xffc2));
        assert_eq!(keysym(Code::Digit1), Some(u32::from(b'1')));
        assert_eq!(keysym(Code::Fn), None);
    }

    #[test]
    fn a_keycode_is_found_in_the_keyboard_mapping() {
        // Keycodes from 8, two keysyms each: 8 is a/A, 9 is space, 10 is k/K.
        let map = [0x61, 0x41, 0x20, 0x20, 0x6b, 0x4b];
        assert_eq!(keycode_of(8, 2, &map, 0x20), Some(9));
        assert_eq!(keycode_of(8, 2, &map, 0x4b), Some(10));
        assert_eq!(keycode_of(8, 2, &map, 0xffc2), None);
        assert_eq!(keycode_of(8, 0, &map, 0x20), None);
    }

    #[test]
    fn a_press_matches_whatever_the_lock_keys_and_buttons_are() {
        let g = Grab {
            keycode: 65,
            mods: ModMask::M1,
        };
        assert!(g.matches(65, KeyButMask::MOD1));
        assert!(g.matches(65, KeyButMask::MOD1 | KeyButMask::MOD2));
        assert!(g.matches(
            65,
            KeyButMask::MOD1 | KeyButMask::LOCK | KeyButMask::BUTTON1
        ));
        assert!(!g.matches(65, KeyButMask::MOD1 | KeyButMask::SHIFT));
        assert!(!g.matches(65, KeyButMask::default()));
        assert!(!g.matches(66, KeyButMask::MOD1));
        // Each lock state is grabbed, and the plain one first.
        assert_eq!(lock_states()[0], ModMask::default());
        assert_eq!(lock_states().len(), 4);
    }

    /// With an X server (`DISPLAY` set, as under xvfb-run): a key one grabber holds is refused
    /// to another, and free again once the first lets it go or moves to another key.
    #[test]
    fn a_key_held_by_another_client_is_refused() {
        if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
            return;
        }
        let key = |w: &str| super::super::parse_hotkey(w).unwrap().0;
        let (tx, rx) = mpsc::channel::<()>();
        let first = Grabber::start(move || {
            let _ = tx.send(());
        })
        .unwrap();
        let second = Grabber::start(|| {}).unwrap();
        first.set(key("Ctrl+Alt+F7")).unwrap();
        let why = second.set(key("Ctrl+Alt+F7")).unwrap_err();
        assert!(why.contains("BadAccess"), "{why}");
        // Setting the same key again is no change.
        first.set(key("Ctrl+Alt+F7")).unwrap();
        // Moving to another key lets the first go.
        first.set(key("Ctrl+Alt+F8")).unwrap();
        second.set(key("Ctrl+Alt+F7")).unwrap();
        assert!(second.set(key("Ctrl+Alt+F8")).is_err());
        drop(first);
        second.set(key("Ctrl+Alt+F8")).unwrap();
        // The first's thread stopped with it, dropping its `pressed`, and with it the sender.
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
