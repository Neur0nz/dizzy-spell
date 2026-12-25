//! The window's animations (`appcore::motion`), with Iced's colours and the system's
//! reduced-motion setting.

use iced::Color;

pub use appcore::motion::*;

use crate::tokens::Tokens;

/// The animations of one window, blending Iced's palettes.
pub type Motion = appcore::motion::Motion<Tokens>;

/// Mix two colours, `t` of the way from `a` to `b`.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

/// Ask the system once whether it wants reduced motion (Windows' "Animation effects",
/// GNOME's "enable-animations", Android's "Remove animations"); off the interface thread on Linux,
/// and until the answer comes, motion is on. Called at start; tests never ask.
#[cfg(windows)]
pub fn ask_system() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SPI_GETCLIENTAREAANIMATION;
    if crate::win::parameter(SPI_GETCLIENTAREAANIMATION) == Some(0) {
        appcore::motion::set_system_off();
    }
}

#[cfg(target_os = "linux")]
pub fn ask_system() {
    oskit::spawn("motion", || {
        let out = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "enable-animations"])
            .stderr(std::process::Stdio::null())
            .output();
        if let Ok(out) = out {
            if out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "false" {
                appcore::motion::set_system_off();
            }
        }
    });
}

#[cfg(target_os = "android")]
pub fn ask_system() {
    if !crate::system::animates() {
        appcore::motion::set_system_off();
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
pub fn ask_system() {}
