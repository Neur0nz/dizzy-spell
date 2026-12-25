//! The keyboard layouts installed on this computer, read from the system: on Windows the
//! layouts in the language bar (each key read with `ToUnicodeEx`), on Linux the XKB layouts
//! of the X server (each key read with libxkbcommon from the system's own layout files).
//! Elsewhere, or when the system says nothing, there are none.
//!
//! The search reads queries on two of them (`engine::layout`), and shortcuts find the Latin
//! letter under a key whatever layout is on (`latin_for`).

use std::sync::Mutex;

use appcore::keys;
use engine::layout::Layout;
use iced::keyboard::key::Code;

/// The layouts installed now, read again from the system.
pub fn installed() -> Vec<Layout> {
    let layouts = read();
    *READ.lock().unwrap() = Some(layouts.clone());
    layouts
}

/// The layouts read last; `None` until [`installed`] has read them once.
pub fn known() -> Option<Vec<Layout>> {
    READ.lock().unwrap().clone()
}

static READ: Mutex<Option<Vec<Layout>>> = Mutex::new(None);

/// The letter or sign `code` types without Shift on the first installed Latin layout
/// (`appcore::keys::latin_for`), or None when there is no such layout or the key is not in
/// the main block.
pub fn latin_for(code: Code) -> Option<char> {
    let read = READ.lock().unwrap();
    keys::latin_for(key(code)?, read.as_deref()?)
}

/// Iced's key code as the core's, for a key in the main block.
pub fn key(code: Code) -> Option<keys::Code> {
    use Code::*;
    Some(match code {
        Digit1 => keys::Code::Digit1,
        Digit2 => keys::Code::Digit2,
        Digit3 => keys::Code::Digit3,
        Digit4 => keys::Code::Digit4,
        Digit5 => keys::Code::Digit5,
        Digit6 => keys::Code::Digit6,
        Digit7 => keys::Code::Digit7,
        Digit8 => keys::Code::Digit8,
        Digit9 => keys::Code::Digit9,
        Digit0 => keys::Code::Digit0,
        Minus => keys::Code::Minus,
        Equal => keys::Code::Equal,
        KeyQ => keys::Code::KeyQ,
        KeyW => keys::Code::KeyW,
        KeyE => keys::Code::KeyE,
        KeyR => keys::Code::KeyR,
        KeyT => keys::Code::KeyT,
        KeyY => keys::Code::KeyY,
        KeyU => keys::Code::KeyU,
        KeyI => keys::Code::KeyI,
        KeyO => keys::Code::KeyO,
        KeyP => keys::Code::KeyP,
        BracketLeft => keys::Code::BracketLeft,
        BracketRight => keys::Code::BracketRight,
        KeyA => keys::Code::KeyA,
        KeyS => keys::Code::KeyS,
        KeyD => keys::Code::KeyD,
        KeyF => keys::Code::KeyF,
        KeyG => keys::Code::KeyG,
        KeyH => keys::Code::KeyH,
        KeyJ => keys::Code::KeyJ,
        KeyK => keys::Code::KeyK,
        KeyL => keys::Code::KeyL,
        Semicolon => keys::Code::Semicolon,
        Quote => keys::Code::Quote,
        Backquote => keys::Code::Backquote,
        Backslash => keys::Code::Backslash,
        KeyZ => keys::Code::KeyZ,
        KeyX => keys::Code::KeyX,
        KeyC => keys::Code::KeyC,
        KeyV => keys::Code::KeyV,
        KeyB => keys::Code::KeyB,
        KeyN => keys::Code::KeyN,
        KeyM => keys::Code::KeyM,
        Comma => keys::Code::Comma,
        Period => keys::Code::Period,
        Slash => keys::Code::Slash,
        IntlBackslash => keys::Code::IntlBackslash,
        _ => return None,
    })
}

/// A short tag from a language name or code: "Hebrew" or "he" is "HE".
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
fn short(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphabetic)
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase()
}

#[cfg(windows)]
fn read() -> Vec<Layout> {
    windows::read()
}

#[cfg(target_os = "linux")]
fn read() -> Vec<Layout> {
    linux::read()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read() -> Vec<Layout> {
    Vec::new()
}

#[cfg(windows)]
mod windows {
    use super::short;
    use appcore::keys::KEYS;
    use engine::layout::Layout;
    use windows_sys::Win32::Globalization::{
        GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SISO639LANGNAME, LOCALE_SLOCALIZEDDISPLAYNAME,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayoutList, MapVirtualKeyExW, ToUnicodeEx, HKL, MAPVK_VSC_TO_VK,
    };

    /// `ToUnicodeEx` leaves the keyboard state alone (Windows 10 1607 and later), so reading a
    /// dead key here never changes what the person types next.
    const KEEP_STATE: u32 = 0x4;
    const VK_SHIFT: usize = 0x10;

    pub fn read() -> Vec<Layout> {
        // SAFETY: the buffer holds as many handles as the first call says there are.
        let hkls: Vec<HKL> = unsafe {
            let n = GetKeyboardLayoutList(0, std::ptr::null_mut());
            if n <= 0 {
                return Vec::new();
            }
            let mut v = vec![std::ptr::null_mut(); n as usize];
            let got = GetKeyboardLayoutList(n, v.as_mut_ptr());
            v.truncate(got.max(0) as usize);
            v
        };
        hkls.into_iter().map(layout).collect()
    }

    fn layout(hkl: HKL) -> Layout {
        let lang = (hkl as usize & 0xffff) as u32;
        let locale = locale_name(lang);
        let info = |kind| locale.as_ref().and_then(|l| locale_info(l, kind));
        let name = info(LOCALE_SLOCALIZEDDISPLAYNAME).unwrap_or_else(|| format!("{lang:04x}"));
        let tag = info(LOCALE_SISO639LANGNAME).unwrap_or_else(|| name.clone());
        let keys = KEYS
            .iter()
            .filter_map(|&sc| {
                let typed = [type_key(hkl, sc, false), type_key(hkl, sc, true)];
                typed.iter().any(Option::is_some).then_some((sc, typed))
            })
            .collect();
        Layout {
            id: format!("{:x}", hkl as usize),
            short: short(&tag),
            name,
            keys,
        }
    }

    /// The one character key `sc` types on `hkl`, or None (nothing, a dead key, or more
    /// than one character).
    fn type_key(hkl: HKL, sc: u16, shift: bool) -> Option<char> {
        let mut state = [0u8; 256];
        if shift {
            state[VK_SHIFT] = 0x80;
        }
        let mut buf = [0u16; 8];
        // SAFETY: the state is 256 bytes and the buffer's length is passed with it.
        let n = unsafe {
            let vk = MapVirtualKeyExW(u32::from(sc), MAPVK_VSC_TO_VK, hkl);
            if vk == 0 {
                return None;
            }
            ToUnicodeEx(
                vk,
                u32::from(sc),
                state.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as i32,
                KEEP_STATE,
                hkl,
            )
        };
        if n != 1 {
            return None;
        }
        char::from_u32(u32::from(buf[0])).filter(|c| !c.is_control())
    }

    fn locale_name(lang: u32) -> Option<Vec<u16>> {
        let mut buf = [0u16; 85];
        // SAFETY: the buffer's length is passed with it.
        let n = unsafe { LCIDToLocaleName(lang, buf.as_mut_ptr(), buf.len() as i32, 0) };
        (n > 0).then(|| buf[..n as usize].to_vec())
    }

    /// One fact about a locale, named by its zero-ended name.
    fn locale_info(locale: &[u16], kind: u32) -> Option<String> {
        let mut buf = [0u16; 128];
        // SAFETY: `locale` ends with its zero, as `LCIDToLocaleName` wrote it; the buffer's
        // length is passed with it.
        let n = unsafe { GetLocaleInfoEx(locale.as_ptr(), kind, buf.as_mut_ptr(), 128) };
        (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::short;
    use appcore::keys::KEYS;
    use engine::layout::Layout;
    use std::ffi::CString;
    use xkbcommon_dl::{
        xkb_context_flags, xkb_keymap_compile_flags, xkb_rule_names, xkbcommon_option,
    };

    /// The layouts libxkbcommon's own `XKB_DEFAULT_LAYOUT` names, or else the X server's
    /// (`setxkbmap -query` shows them), each read from the system's XKB files. A desktop
    /// with neither, or without libxkbcommon, has none here.
    pub fn read() -> Vec<Layout> {
        let Some(names) = env_layouts().or_else(server_layouts) else {
            return Vec::new();
        };
        let described = descriptions();
        names
            .into_iter()
            .filter_map(|(layout, variant)| {
                let mut l = keymap(&layout, &variant)?;
                let name = described_name(&described, &layout, &variant);
                l.short = short(&name);
                l.name = name;
                Some(l)
            })
            .collect()
    }

    /// The name a person reads for `layout` with `variant`, from `descriptions`: the
    /// variant's own ("Hebrew (phonetic)") when listed, else the layout's ("Hebrew"), else
    /// the layout's code.
    pub(super) fn described_name(
        described: &[(String, String)],
        layout: &str,
        variant: &str,
    ) -> String {
        let name = |code: &str| {
            described
                .iter()
                .find(|(c, _)| c == code)
                .map(|(_, d)| d.clone())
        };
        let exact = (!variant.is_empty())
            .then(|| name(&format!("{layout}({variant})")))
            .flatten();
        exact
            .or_else(|| name(layout))
            .unwrap_or_else(|| layout.to_string())
    }

    /// `XKB_DEFAULT_LAYOUT` ("us,il") with `XKB_DEFAULT_VARIANT`, when set.
    fn env_layouts() -> Option<Vec<(String, String)>> {
        let layouts = std::env::var("XKB_DEFAULT_LAYOUT").ok()?;
        let variants = std::env::var("XKB_DEFAULT_VARIANT").unwrap_or_default();
        Some(pairs(&layouts, &variants))
    }

    /// Layouts and variants as XKB lists them, comma-separated and in step.
    fn pairs(layouts: &str, variants: &str) -> Vec<(String, String)> {
        let variants: Vec<&str> = variants.split(',').collect();
        layouts
            .split(',')
            .enumerate()
            .filter(|(_, l)| !l.is_empty())
            .map(|(i, l)| {
                (
                    l.trim().to_string(),
                    variants.get(i).copied().unwrap_or("").trim().to_string(),
                )
            })
            .collect()
    }

    /// The layouts the X server was set up with, each with its variant: the root window's
    /// `_XKB_RULES_NAMES` ("evdev", "pc105", "us,il", ",", options).
    fn server_layouts() -> Option<Vec<(String, String)>> {
        use x11rb::connection::Connection;
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt};
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let atom = conn
            .intern_atom(true, b"_XKB_RULES_NAMES")
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == 0 {
            return None;
        }
        let prop = conn
            .get_property(false, root, atom, AtomEnum::ANY, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        let parts: Vec<String> = prop
            .value
            .split(|&b| b == 0)
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        Some(pairs(
            parts.get(2)?,
            parts.get(3).map_or("", String::as_str),
        ))
    }

    /// Each layout's code and the name a person reads, from the XKB rules list
    /// ("il  Hebrew"); variants as "il(phonetic)".
    fn descriptions() -> Vec<(String, String)> {
        let Ok(text) = std::fs::read_to_string("/usr/share/X11/xkb/rules/evdev.lst") else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut section = "";
        for line in text.lines() {
            if let Some(s) = line.strip_prefix("! ") {
                section = s.trim();
                continue;
            }
            let line = line.trim();
            let Some((code, rest)) = line.split_once(char::is_whitespace) else {
                continue;
            };
            match section {
                "layout" => out.push((code.to_string(), rest.trim().to_string())),
                // "phonetic        il: Hebrew (phonetic)"
                "variant" => {
                    if let Some((base, name)) = rest.trim().split_once(':') {
                        out.push((format!("{}({code})", base.trim()), name.trim().to_string()));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// One layout's keys, from a keymap libxkbcommon builds for it alone.
    pub(super) fn keymap(layout: &str, variant: &str) -> Option<Layout> {
        let xkb = xkbcommon_option()?;
        let rules = CString::new("evdev").ok()?;
        let layout_c = CString::new(layout).ok()?;
        let variant_c = CString::new(variant).ok()?;
        let names = xkb_rule_names {
            rules: rules.as_ptr(),
            model: std::ptr::null(),
            layout: layout_c.as_ptr(),
            variant: variant_c.as_ptr(),
            options: std::ptr::null(),
        };
        // SAFETY: every pointer handed over lives until the keymap is built; the context and
        // the keymap are released before returning, and the symbols read are copied out
        // while the keymap lives.
        unsafe {
            let ctx = (xkb.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS);
            if ctx.is_null() {
                return None;
            }
            let map = (xkb.xkb_keymap_new_from_names)(
                ctx,
                &names,
                xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
            );
            (xkb.xkb_context_unref)(ctx);
            if map.is_null() {
                return None;
            }
            let read = |key: u16, level: u32| -> Option<char> {
                let mut syms: *const u32 = std::ptr::null();
                // An evdev key code is the scan code; XKB numbers keys 8 higher.
                let n = (xkb.xkb_keymap_key_get_syms_by_level)(
                    map,
                    u32::from(key) + 8,
                    0,
                    level,
                    &mut syms,
                );
                if n != 1 || syms.is_null() {
                    return None;
                }
                char::from_u32((xkb.xkb_keysym_to_utf32)(*syms))
                    .filter(|c| *c != '\0' && !c.is_control())
            };
            let keys = KEYS
                .iter()
                .filter_map(|&k| {
                    let typed = [read(k, 0), read(k, 1)];
                    typed.iter().any(Option::is_some).then_some((k, typed))
                })
                .collect();
            (xkb.xkb_keymap_unref)(map);
            let id = if variant.is_empty() {
                layout.to_string()
            } else {
                format!("{layout}({variant})")
            };
            Some(Layout {
                id,
                name: String::new(),
                short: String::new(),
                keys,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::keys::KEYS;

    fn scan_code(code: Code) -> Option<engine::layout::KeyId> {
        key(code).map(keys::Code::scan_code)
    }

    #[test]
    fn every_main_key_has_a_scan_code_once() {
        let codes = [
            Code::KeyA,
            Code::KeyK,
            Code::KeyZ,
            Code::Digit0,
            Code::Comma,
            Code::Period,
            Code::Slash,
            Code::Semicolon,
            Code::Quote,
            Code::IntlBackslash,
        ];
        for c in codes {
            let sc = scan_code(c).unwrap();
            assert!(KEYS.contains(&sc), "{c:?}");
        }
        assert_eq!(scan_code(Code::KeyK), Some(0x25));
        assert_eq!(scan_code(Code::F1), None);
    }

    #[test]
    fn tags_come_from_the_language() {
        assert_eq!(short("Hebrew"), "HE");
        assert_eq!(short("he"), "HE");
        assert_eq!(short("English (US)"), "EN");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_variant_is_named_as_itself_before_its_layout() {
        let described: Vec<(String, String)> =
            [("il", "Hebrew"), ("il(phonetic)", "Hebrew (phonetic)")]
                .into_iter()
                .map(|(c, d)| (c.to_string(), d.to_string()))
                .collect();
        let name = |l, v| linux::described_name(&described, l, v);
        assert_eq!(name("il", "phonetic"), "Hebrew (phonetic)");
        assert_eq!(name("il", ""), "Hebrew");
        assert_eq!(name("il", "biblical"), "Hebrew");
        assert_eq!(name("xx", ""), "xx");
    }

    /// Reads the XKB layout files this machine has, without an X server.
    #[cfg(target_os = "linux")]
    #[test]
    fn xkb_reads_hebrew_keys_where_the_files_are_installed() {
        if !std::path::Path::new("/usr/share/X11/xkb/symbols/il").exists()
            || xkbcommon_dl::xkbcommon_option().is_none()
        {
            eprintln!("no XKB files or libxkbcommon here; skipped");
            return;
        }
        let he = linux_keymap("il");
        let us = linux_keymap("us");
        assert_eq!(us.char_at(0x25, false), Some('k'));
        assert_eq!(he.char_at(0x25, false), Some('ל'));
        assert_eq!(he.char_at(0x12, false), Some('ק'));
        assert!(us.latin());
        assert!(!he.latin());
        let pair = engine::layout::Pair::new(us, he);
        assert_eq!(pair.flip("ןמהםןבק"), Some((0, "invoice".to_string())));
        // The same answers as the fixed tables the engine tests with.
        let fixed = engine::layout::tables::hebrew();
        for (k, [c, _]) in &fixed.keys {
            if c.is_some_and(|c| ('\u{5d0}'..='\u{5ea}').contains(&c)) {
                assert_eq!(pair.layouts()[1].char_at(*k, false), *c, "key {k:#x}");
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn linux_keymap(layout: &str) -> Layout {
        linux::keymap(layout, "").unwrap()
    }
}
