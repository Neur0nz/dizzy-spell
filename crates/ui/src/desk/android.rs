//! Android's part of [`super`]. The system starts one copy of the app and brings it back to the
//! front itself, and there is no global hotkey or tray icon, so all of this is empty.

use super::{Hotkey, Shortcut};

/// What starting found: on Android always the one copy.
pub enum Instance {
    #[allow(dead_code)]
    /// Never on Android; here so that the shell's start reads the same everywhere.
    Handed,
    First,
}

/// Android starts one copy; nothing listens for others.
#[allow(dead_code)]
pub fn listening() -> bool {
    false
}

/// Become the one running copy: Android already made it so.
pub fn claim(_cmd: super::Cmd) -> Instance {
    Instance::First
}

/// No hotkeys and no tray icon.
pub struct Desk {
    hotkeys: [Hotkey; 2],
    pub tray: bool,
}

const NO_HOTKEY: &str = "No hotkeys on Android";

impl Desk {
    pub fn start(search: &str, _processes: Option<&str>) -> Desk {
        let search = Hotkey {
            words: search.to_string(),
            trouble: None,
        };
        Desk {
            hotkeys: [search, Hotkey::default()],
            tray: false,
        }
    }

    pub fn none() -> Desk {
        Desk::start(super::DEFAULT_HOTKEY, None)
    }

    pub fn set_hotkey(&mut self, _: Shortcut, _: Option<&str>) -> Result<String, String> {
        Err(NO_HOTKEY.into())
    }

    pub fn set_win_key(&mut self, on: bool) -> Result<(), String> {
        if on {
            return Err(NO_HOTKEY.into());
        }
        Ok(())
    }

    pub fn hotkey(&self, which: Shortcut) -> &Hotkey {
        &self.hotkeys[which as usize]
    }

    pub fn hotkey_shown(&self, which: Shortcut) -> Hotkey {
        Hotkey {
            trouble: Some(NO_HOTKEY.into()),
            ..self.hotkey(which).clone()
        }
    }
}
