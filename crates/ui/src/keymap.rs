//! What a key press means: the window's shortcuts under any keyboard layout, and typing with no
//! field focused.

use crate::*;
use iced::keyboard::key::Named;

/// The window events the app follows: its keys, its size and the request to close.
///
/// Up, Down, Page keys, Enter and F12 reach here even while a field has focus: neither iced
/// 0.14's text input nor the query field (`field`) takes them (Enter only with `on_submit`,
/// which no field has). Both take Esc, to drop focus; Esc still acts, and gives focus back.
/// Ctrl+C acts only when no widget took it, so it never copies the path over a copy of
/// selected query text (the query field leaves Ctrl+C uncaptured when nothing is selected).
pub(crate) fn on_event(
    event: Event,
    status: event::Status,
    _window: window::Id,
) -> Option<Message> {
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            physical_key,
            modifiers,
            text,
            repeat,
            ..
        }) => {
            // Held down, Enter would answer the menu or the question that it has just opened.
            // And Delete would take one file after another.
            if repeat && matches!(key, Key::Named(Named::Enter | Named::Delete)) {
                return None;
            }
            let ctrl = modifiers.control();
            if let Some(typed) = typed_ahead(&key, text.as_deref(), modifiers, status) {
                return Some(Message::TypeAhead(typed));
            }
            let press = match key.as_ref() {
                // Held down, it opens one file and runs one command, not one after another.
                Key::Named(Named::Enter) if repeat => return None,
                Key::Named(Named::ArrowDown) => Press::Down,
                Key::Named(Named::ArrowUp) => Press::Up,
                Key::Named(Named::PageDown) => Press::PageDown,
                Key::Named(Named::PageUp) => Press::PageUp,
                Key::Named(Named::Home) if ctrl => Press::CtrlHome,
                Key::Named(Named::End) if ctrl => Press::CtrlEnd,
                // Android's Back key goes back as Esc does.
                Key::Named(Named::Escape | Named::BrowserBack | Named::GoBack) => Press::Esc,
                Key::Named(Named::F12) => Press::F12,
                Key::Named(Named::F3) if modifiers.shift() => Press::ShiftF3,
                Key::Named(Named::F3) => Press::F3,
                Key::Named(Named::ContextMenu) => Press::Menu,
                Key::Named(Named::F10) if modifiers.shift() => Press::Menu,
                Key::Named(Named::Enter) if ctrl && modifiers.shift() => Press::CtrlShiftEnter,
                Key::Named(Named::Enter) if ctrl => Press::CtrlEnter,
                Key::Named(Named::Enter) if modifiers.shift() => Press::ShiftEnter,
                Key::Named(Named::Enter) => Press::Enter,
                Key::Named(Named::Tab) if !ctrl && !modifiers.shift() => Press::Tab,
                Key::Named(Named::Tab) if !ctrl => Press::ShiftTab,
                // A field with the focus takes these itself.
                Key::Named(Named::ArrowLeft) if status == event::Status::Ignored => Press::Left,
                Key::Named(Named::ArrowRight) if status == event::Status::Ignored => Press::Right,
                Key::Named(Named::Delete) if status == event::Status::Ignored => {
                    match modifiers.shift() {
                        true => Press::ShiftDelete,
                        false => Press::Delete,
                    }
                }
                Key::Named(Named::Backspace) if status == event::Status::Ignored => {
                    Press::Backspace
                }
                Key::Character(_) if ctrl => match latin(&key, physical_key) {
                    Some('k') => Press::CtrlK,
                    Some('s') => Press::CtrlS,
                    Some('f') => Press::CtrlF,
                    Some('i') => Press::CtrlI,
                    Some(',') => Press::CtrlComma,
                    Some('o') => Press::CtrlO,
                    Some('d') if modifiers.shift() => Press::CtrlShiftD,
                    Some('p') if modifiers.shift() => Press::CtrlShiftP,
                    Some('c') if modifiers.shift() => Press::CtrlShiftC,
                    Some('c') if status == event::Status::Ignored => Press::CtrlC,
                    _ => return None,
                },
                _ => return None,
            };
            Some(Message::Key(press))
        }
        // The window can open at another size than it asked for (a tiling window manager,
        // a small screen), and no `Resized` follows then.
        Event::Window(window::Event::Opened { size, .. } | window::Event::Resized(size)) => {
            Some(Message::Resized(size))
        }
        Event::Window(window::Event::CloseRequested) => Some(Message::Shell(ForShell::Quit)),
        _ => None,
    }
}

/// Whether a key pressed with these held types its character, rather than being a shortcut.
/// AltGr types, and Windows reports it as Ctrl+Alt; so does Option on a Mac.
pub fn types(modifiers: keyboard::Modifiers) -> bool {
    let (control, alt) = (modifiers.control(), modifiers.alt());
    !modifiers.logo() && (control == alt || cfg!(target_os = "macos") && !control)
}

/// The text a key typed that no widget took, for type-to-search (`App::type_ahead`): a
/// character or a space, pressed with no modifier but Shift (or AltGr, which Windows reports
/// as Ctrl+Alt). Arrows, Enter, Tab, Esc and shortcuts with Ctrl, Alt or the logo key stay
/// shortcuts. A key a focused field typed was taken by it, so it is not typed twice.
fn typed_ahead(
    key: &Key,
    text: Option<&str>,
    modifiers: keyboard::Modifiers,
    status: event::Status,
) -> Option<String> {
    if status != event::Status::Ignored || !types(modifiers) {
        return None;
    }
    if !matches!(key.as_ref(), Key::Character(_) | Key::Named(Named::Space)) {
        return None;
    }
    let text = text?;
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_string())
}

/// The Latin key a press stands for in a shortcut, whatever keyboard layout is on.
///
/// A layout that types Latin keeps its own keys (Ctrl+Z is where the Z is on a German
/// keyboard). A layout that does not, such as Hebrew or Russian, types "ל" with Ctrl+K. Then
/// the key counts as what it types on the person's own Latin layout, read from the system
/// (`layouts::latin_for`), so Hebrew with Dvorak works too. With no Latin layout installed,
/// the key's place on a US keyboard counts: iced's `Key::to_latin` for letters and digits,
/// and the punctuation keys here, for Ctrl+, (Hebrew types "ת" there).
pub fn latin(key: &Key, physical: keyboard::key::Physical) -> Option<char> {
    use keyboard::key::{Code, Physical};
    if let Key::Character(s) = key {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if c < '\u{370}' {
                return c.to_lowercase().next();
            }
        }
    }
    let Physical::Code(code) = physical else {
        return None;
    };
    if let Some(c) = layouts::latin_for(code) {
        return c.to_lowercase().next();
    }
    if let Some(c) = key.to_latin(physical) {
        return Some(c.to_ascii_lowercase());
    }
    Some(match code {
        Code::Comma => ',',
        Code::Period => '.',
        Code::Slash => '/',
        Code::Semicolon => ';',
        Code::Quote => '\'',
        Code::BracketLeft => '[',
        Code::BracketRight => ']',
        Code::Backslash => '\\',
        Code::Minus => '-',
        Code::Equal => '=',
        Code::Backquote => '`',
        _ => return None,
    })
}

/// A key combination in the words the shortcut takes ("Ctrl+Shift+K", "Alt+Space"): the
/// modifiers held, then the key. `None` for a modifier pressed alone, or a key without one
/// (a shortcut taken from every program needs a modifier).
pub fn combo(
    key: &Key,
    physical: keyboard::key::Physical,
    mods: keyboard::Modifiers,
) -> Option<String> {
    let name = match key.as_ref() {
        Key::Named(Named::Space) => "Space".to_string(),
        Key::Named(Named::Enter) => "Enter".to_string(),
        Key::Named(Named::Tab) => "Tab".to_string(),
        Key::Named(Named::Backspace) => "Backspace".to_string(),
        Key::Named(Named::Delete) => "Delete".to_string(),
        Key::Named(Named::Insert) => "Insert".to_string(),
        Key::Named(Named::Home) => "Home".to_string(),
        Key::Named(Named::End) => "End".to_string(),
        Key::Named(Named::PageUp) => "PageUp".to_string(),
        Key::Named(Named::PageDown) => "PageDown".to_string(),
        Key::Named(Named::ArrowUp) => "ArrowUp".to_string(),
        Key::Named(Named::ArrowDown) => "ArrowDown".to_string(),
        Key::Named(Named::ArrowLeft) => "ArrowLeft".to_string(),
        Key::Named(Named::ArrowRight) => "ArrowRight".to_string(),
        Key::Named(n) => {
            let f = format!("{n:?}");
            // F1 to F24.
            if f.len() > 1 && f.starts_with('F') && f[1..].chars().all(|c| c.is_ascii_digit()) {
                f
            } else {
                return None;
            }
        }
        Key::Character(_) => latin(key, physical)?.to_uppercase().collect(),
        Key::Unidentified => return None,
    };
    let mut parts = Vec::new();
    if mods.control() {
        parts.push("Ctrl");
    }
    if mods.alt() {
        parts.push("Alt");
    }
    if mods.shift() {
        parts.push("Shift");
    }
    if mods.logo() {
        parts.push("Super");
    }
    if parts.is_empty() || (parts == ["Shift"] && name.chars().count() == 1) {
        return None;
    }
    Some(format!("{}+{name}", parts.join("+")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The recorder writes the combination in the words the shortcut takes.
    #[test]
    fn a_pressed_combination_reads_as_shortcut_words() {
        use keyboard::key::{Code, Physical};
        use keyboard::Modifiers as M;
        let ch = |c: &str| Key::Character(c.into());
        let code = Physical::Code;
        assert_eq!(
            combo(&Key::Named(Named::Space), code(Code::Space), M::ALT).as_deref(),
            Some("Alt+Space")
        );
        assert_eq!(
            combo(&ch("k"), code(Code::KeyK), M::CTRL | M::SHIFT).as_deref(),
            Some("Ctrl+Shift+K")
        );
        // On a Hebrew layout the key keeps its Latin name.
        assert_eq!(
            combo(&ch("ל"), code(Code::KeyK), M::CTRL).as_deref(),
            Some("Ctrl+K")
        );
        assert_eq!(
            combo(&Key::Named(Named::F5), code(Code::F5), M::LOGO).as_deref(),
            Some("Super+F5")
        );
        // A key alone, Shift with a letter, and a modifier alone are not shortcuts.
        assert_eq!(combo(&ch("k"), code(Code::KeyK), M::empty()), None);
        assert_eq!(combo(&ch("K"), code(Code::KeyK), M::SHIFT), None);
        assert_eq!(
            combo(
                &Key::Named(Named::Control),
                code(Code::ControlLeft),
                M::CTRL
            ),
            None
        );
    }

    /// A key press as winit reports it: `typed` is what the layout types for the key.
    fn press(typed: &str, code: keyboard::key::Code, modifiers: keyboard::Modifiers) -> Event {
        let key = Key::Character(typed.into());
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Code(code),
            location: keyboard::Location::Standard,
            modifiers,
            text: None,
            repeat: false,
        })
    }

    fn key_of(event: Event) -> Option<Press> {
        match on_event(event, event::Status::Ignored, window::Id::unique()) {
            Some(Message::Key(p)) => Some(p),
            _ => None,
        }
    }

    /// A key press that types `typed`.
    fn typing(key: Key, typed: &str, mods: keyboard::Modifiers) -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::KeyA),
            location: keyboard::Location::Standard,
            modifiers: mods,
            text: Some(typed.into()),
            repeat: false,
        })
    }

    #[test]
    fn enter_held_down_counts_once() {
        let mut enter = typing(Key::Named(Named::Enter), "\r", keyboard::Modifiers::empty());
        assert_eq!(key_of(enter.clone()), Some(Press::Enter));
        if let Event::Keyboard(keyboard::Event::KeyPressed { repeat, .. }) = &mut enter {
            *repeat = true;
        }
        assert_eq!(key_of(enter), None);
    }

    fn typed_of(event: Event, status: event::Status) -> Option<String> {
        match on_event(event, status, window::Id::unique()) {
            Some(Message::TypeAhead(t)) => Some(t),
            _ => None,
        }
    }

    #[test]
    fn keys_no_field_took_are_typed_ahead_and_shortcuts_stay_shortcuts() {
        use keyboard::Modifiers as M;
        let free = event::Status::Ignored;
        let ch = |s: &str| Key::Character(s.into());
        let t = |k, s, m| typed_of(typing(k, s, m), free);
        assert_eq!(t(ch("a"), "a", M::empty()).as_deref(), Some("a"));
        assert_eq!(t(ch("A"), "A", M::SHIFT).as_deref(), Some("A"));
        assert_eq!(t(ch("ש"), "ש", M::empty()).as_deref(), Some("ש"));
        assert_eq!(
            t(Key::Named(Named::Space), " ", M::empty()).as_deref(),
            Some(" ")
        );
        // AltGr, which Windows reports as Ctrl+Alt, types "@" on a German keyboard.
        assert_eq!(t(ch("@"), "@", M::CTRL | M::ALT).as_deref(), Some("@"));
        // Shortcuts are not typed.
        assert_eq!(t(ch("k"), "k", M::CTRL), None);
        assert_eq!(t(ch("k"), "k", M::ALT), None);
        assert_eq!(t(ch("k"), "k", M::LOGO), None);
        // The disk space window's keys, unless a field takes them.
        let right = || typing(Key::Named(Named::ArrowRight), "", M::empty());
        assert_eq!(key_of(right()), Some(Press::Right));
        let taken = on_event(right(), event::Status::Captured, window::Id::unique());
        assert!(!matches!(taken, Some(Message::Key(_))));
        assert_eq!(
            key_of(typing(Key::Named(Named::Enter), "\r", M::empty())),
            Some(Press::Enter)
        );
        // Held down it acts once.
        let mut held = typing(Key::Named(Named::Enter), "\r", M::empty());
        if let Event::Keyboard(keyboard::Event::KeyPressed { repeat, .. }) = &mut held {
            *repeat = true;
        }
        assert_eq!(key_of(held), None);
        for (held, press) in [
            (M::CTRL, Press::CtrlEnter),
            (M::CTRL | M::SHIFT, Press::CtrlShiftEnter),
        ] {
            let enter = typing(Key::Named(Named::Enter), "\r", held);
            assert_eq!(key_of(enter), Some(press));
        }
        assert_eq!(
            key_of(typing(Key::Named(Named::Tab), "\t", M::empty())),
            Some(Press::Tab)
        );
        // A key a focused field typed is not typed again.
        let took = event::Status::Captured;
        assert_eq!(typed_of(typing(ch("a"), "a", M::empty()), took), None);
    }

    #[test]
    fn shortcuts_work_under_a_layout_that_types_no_latin() {
        use keyboard::key::Code;
        let ctrl = keyboard::Modifiers::CTRL;
        let ctrl_shift = ctrl | keyboard::Modifiers::SHIFT;
        // Hebrew (SI-1452): what each key types, and Shift+C types "C".
        assert_eq!(key_of(press("ל", Code::KeyK, ctrl)), Some(Press::CtrlK));
        assert_eq!(key_of(press("ד", Code::KeyS, ctrl)), Some(Press::CtrlS));
        assert_eq!(key_of(press("ן", Code::KeyI, ctrl)), Some(Press::CtrlI));
        assert_eq!(
            key_of(press("ת", Code::Comma, ctrl)),
            Some(Press::CtrlComma)
        );
        assert_eq!(key_of(press("ב", Code::KeyC, ctrl)), Some(Press::CtrlC));
        assert_eq!(
            key_of(press("C", Code::KeyC, ctrl_shift)),
            Some(Press::CtrlShiftC)
        );
        // Russian.
        assert_eq!(key_of(press("л", Code::KeyK, ctrl)), Some(Press::CtrlK));
        // Without Ctrl a letter is typing, not a shortcut.
        assert_eq!(
            key_of(press("ל", Code::KeyK, keyboard::Modifiers::empty())),
            None
        );
    }

    #[test]
    fn a_latin_layout_keeps_its_own_keys() {
        use keyboard::key::Code;
        let ctrl = keyboard::Modifiers::CTRL;
        // US.
        assert_eq!(key_of(press("k", Code::KeyK, ctrl)), Some(Press::CtrlK));
        assert_eq!(
            key_of(press(",", Code::Comma, ctrl)),
            Some(Press::CtrlComma)
        );
        // AZERTY: the key at the US M's place types ",", and the one at the US A's types "q".
        assert_eq!(key_of(press(",", Code::KeyM, ctrl)), Some(Press::CtrlComma));
        assert_eq!(key_of(press("q", Code::KeyA, ctrl)), None);
        // Dvorak: the key at the US V's place types "k".
        assert_eq!(key_of(press("k", Code::KeyV, ctrl)), Some(Press::CtrlK));
    }
}
