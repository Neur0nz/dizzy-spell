//! The keys of a keyboard's main block, by place (not by what they type), with their PC scan
//! codes: what the search reads a query typed on another layout by (`engine::layout`), and
//! what shortcuts on a non-Latin layout go by. Each toolkit maps its own key codes onto
//! `Code`.

use std::sync::Arc;

use engine::layout::{KeyId, Layout, Pair};

/// A key of the main block of a PC keyboard: the digit row, the three letter rows with their
/// punctuation, and the key beside left Shift on ISO keyboards. Named as in the W3C's
/// `KeyboardEvent.code` (as winit and iced name them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Code {
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    Digit0,
    Minus,
    Equal,
    KeyQ,
    KeyW,
    KeyE,
    KeyR,
    KeyT,
    KeyY,
    KeyU,
    KeyI,
    KeyO,
    KeyP,
    BracketLeft,
    BracketRight,
    KeyA,
    KeyS,
    KeyD,
    KeyF,
    KeyG,
    KeyH,
    KeyJ,
    KeyK,
    KeyL,
    Semicolon,
    Quote,
    Backquote,
    Backslash,
    KeyZ,
    KeyX,
    KeyC,
    KeyV,
    KeyB,
    KeyN,
    KeyM,
    Comma,
    Period,
    Slash,
    IntlBackslash,
}

impl Code {
    /// Every key, in the order of `KEYS`.
    pub const ALL: [Code; 48] = {
        use Code::*;
        [
            Digit1,
            Digit2,
            Digit3,
            Digit4,
            Digit5,
            Digit6,
            Digit7,
            Digit8,
            Digit9,
            Digit0,
            Minus,
            Equal,
            KeyQ,
            KeyW,
            KeyE,
            KeyR,
            KeyT,
            KeyY,
            KeyU,
            KeyI,
            KeyO,
            KeyP,
            BracketLeft,
            BracketRight,
            KeyA,
            KeyS,
            KeyD,
            KeyF,
            KeyG,
            KeyH,
            KeyJ,
            KeyK,
            KeyL,
            Semicolon,
            Quote,
            Backquote,
            Backslash,
            KeyZ,
            KeyX,
            KeyC,
            KeyV,
            KeyB,
            KeyN,
            KeyM,
            Comma,
            Period,
            Slash,
            IntlBackslash,
        ]
    };

    /// The key's scan code.
    pub const fn scan_code(self) -> KeyId {
        use Code::*;
        match self {
            Digit1 => 0x02,
            Digit2 => 0x03,
            Digit3 => 0x04,
            Digit4 => 0x05,
            Digit5 => 0x06,
            Digit6 => 0x07,
            Digit7 => 0x08,
            Digit8 => 0x09,
            Digit9 => 0x0a,
            Digit0 => 0x0b,
            Minus => 0x0c,
            Equal => 0x0d,
            KeyQ => 0x10,
            KeyW => 0x11,
            KeyE => 0x12,
            KeyR => 0x13,
            KeyT => 0x14,
            KeyY => 0x15,
            KeyU => 0x16,
            KeyI => 0x17,
            KeyO => 0x18,
            KeyP => 0x19,
            BracketLeft => 0x1a,
            BracketRight => 0x1b,
            KeyA => 0x1e,
            KeyS => 0x1f,
            KeyD => 0x20,
            KeyF => 0x21,
            KeyG => 0x22,
            KeyH => 0x23,
            KeyJ => 0x24,
            KeyK => 0x25,
            KeyL => 0x26,
            Semicolon => 0x27,
            Quote => 0x28,
            Backquote => 0x29,
            Backslash => 0x2b,
            KeyZ => 0x2c,
            KeyX => 0x2d,
            KeyC => 0x2e,
            KeyV => 0x2f,
            KeyB => 0x30,
            KeyN => 0x31,
            KeyM => 0x32,
            Comma => 0x33,
            Period => 0x34,
            Slash => 0x35,
            IntlBackslash => 0x56,
        }
    }
}

/// The keys read from each layout, as scan codes, in the order of `Code::ALL`.
pub const KEYS: [KeyId; 48] = {
    let mut out = [0; 48];
    let mut i = 0;
    while i < 48 {
        out[i] = Code::ALL[i].scan_code();
        i += 1;
    }
    out
};

/// The letter or sign `code` types without Shift on the first Latin layout of `layouts` (US,
/// French, German …), or None when there is none. For shortcuts: Ctrl+ל on Hebrew is Ctrl+K
/// on the person's own Latin layout.
pub fn latin_for(code: Code, layouts: &[Layout]) -> Option<char> {
    layouts
        .iter()
        .find(|l| l.latin())
        .and_then(|l| l.char_at(code.scan_code(), false))
}

/// The keys the window acts on, whatever has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Up,
    Down,
    PageUp,
    PageDown,
    Enter,
    /// Shift+Enter: as Enter, but in the preview's find line, where it goes to the match before.
    ShiftEnter,
    CtrlEnter,
    /// Ctrl+Shift+Enter: start the selected app as administrator (Windows).
    CtrlShiftEnter,
    Esc,
    /// Ctrl+K: the Actions menu, of what the window does.
    CtrlK,
    /// Shift+F10 or the Menu key: the selected entry's menu.
    Menu,
    CtrlI,
    CtrlC,
    CtrlShiftC,
    CtrlS,
    /// Ctrl+F: the Filter menu.
    CtrlF,
    /// Ctrl+, : the indexing settings.
    CtrlComma,
    /// Ctrl+O: in the summon window, open the full window with the same search.
    CtrlO,
    Tab,
    ShiftTab,
    /// F3 and Shift+F3: find words in the preview, and go to the next match or the one before.
    F3,
    ShiftF3,
    F12,
    /// Ctrl+Home and Ctrl+End: the first and the last result. (Home and End alone move in the
    /// query field.)
    CtrlHome,
    CtrlEnd,
    /// Left, Right and Backspace while no text field takes them: in the disk space window,
    /// close and open a folder in the list, and go up a folder.
    Left,
    Right,
    Backspace,
    /// Ctrl+Shift+D: the disk space window.
    CtrlShiftD,
    /// Ctrl+Shift+P: the running programs.
    CtrlShiftP,
    /// Delete and Shift+Delete while no text field takes them: in the disk space window, set
    /// aside to delete, and delete what is set aside for good.
    Delete,
    ShiftDelete,
}

impl Press {
    /// Where this key takes the highlight of a short list of `n` lines from line `at`; none
    /// for a key that moves nothing. The list shows whole, so a page is all of it.
    pub fn moves(self, at: usize, n: usize) -> Option<usize> {
        let last = n.saturating_sub(1);
        Some(match self {
            Press::Up => at.saturating_sub(1),
            Press::Down => (at + 1).min(last),
            Press::PageUp | Press::CtrlHome => 0,
            Press::PageDown | Press::CtrlEnd => last,
            _ => return None,
        })
    }
}

/// The keyboard layouts installed, the "search in two layouts" setting, and the pairs of
/// layouts that come of them.
#[derive(Debug, Clone, Default)]
pub struct Keyboards {
    /// The keyboard layouts installed, as read last.
    pub layouts: Vec<Layout>,
    /// The setting's switch, as saved.
    pub two_layouts: bool,
    /// The two layouts chosen, by `Layout::id`.
    pub layout_ids: Vec<String>,
    /// Search in two keyboard layouts: the two layouts, while the setting is on and two are
    /// chosen.
    pub pair: Option<Arc<Pair>>,
    /// The two layouts filter words are read on (`קסא:` is `ext:`): the chosen pair when one
    /// of them is Latin and the other is not, or else the first Latin and the first other
    /// layout installed.
    pub filter_pair: Option<Arc<Pair>>,
}

impl Keyboards {
    /// Choose the layout pairs from the installed layouts, the setting and the chosen ids.
    /// With two chosen ids that are installed, they make the pair; otherwise the first Latin
    /// layout and the first other one do, as the setting's default. Filter words read on the
    /// chosen pair only when one of them is Latin and the other is not, and on the default
    /// otherwise. Returns whether the pair the search uses changed.
    pub fn set_pairs(&mut self) -> bool {
        let installed = &self.layouts;
        let find = |id: &String| installed.iter().find(|l| &l.id == id).cloned();
        let chosen: Vec<_> = self.layout_ids.iter().filter_map(find).collect();
        let chosen = match chosen.as_slice() {
            [a, b, ..] => Some(Arc::new(Pair::new(a.clone(), b.clone()))),
            _ => None,
        };
        let default = || {
            let latin = installed.iter().find(|l| l.latin())?;
            let other = installed.iter().find(|l| !l.latin())?;
            Some(Arc::new(Pair::new(latin.clone(), other.clone())))
        };
        self.filter_pair = match &chosen {
            Some(p) if p.reads_latin() => chosen.clone(),
            _ => default(),
        };
        let before = self.pair_ids();
        self.pair = chosen.or_else(default).filter(|_| self.two_layouts);
        self.pair_ids() != before
    }

    /// The layout that choosing a layout not in the pair would push out: the one chosen
    /// longer ago.
    pub fn replaced_next(&self) -> Option<String> {
        let kept: Vec<&String> = self
            .layout_ids
            .iter()
            .filter(|kept| self.layouts.iter().any(|l| &l.id == *kept))
            .collect();
        if kept.len() >= 2 {
            kept.first().map(|k| (*k).clone())
        } else {
            self.pair_ids().into_iter().next()
        }
    }

    /// The ids of the two layouts the search uses, in order; none while it uses one.
    pub fn pair_ids(&self) -> Vec<String> {
        self.pair
            .iter()
            .flat_map(|p| p.layouts().iter().map(|l| l.id.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_its_own_scan_code() {
        for (i, a) in KEYS.iter().enumerate() {
            assert!(!KEYS[..i].contains(a), "{a:#x} twice");
        }
        assert_eq!(Code::KeyK.scan_code(), 0x25);
        assert_eq!(Code::IntlBackslash.scan_code(), 0x56);
    }
}
