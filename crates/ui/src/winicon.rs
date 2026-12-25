//! The window's icons on Windows, read from the exe's own icon (`build.rs` embeds it).
//!
//! iced hands winit one picture, which winit sets only as the small icon (the title bar's).
//! With no big icon and none on the window class, Alt+Tab and the taskbar stretch that one
//! picture or fall back to the generic program icon. Here both come from the exe's
//! multi-size icon, each at the size the window's screen asks for, so every place Windows
//! draws the program uses the sharp size drawn for it.

use std::sync::Mutex;

use iced::window::raw_window_handle::RawWindowHandle;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON,
    SM_CXSMICON, WM_SETICON,
};

/// The icon's resource id: winresource's `set_icon` names the program's icon 1.
const ICON_ID: u16 = 1;

/// The icons loaded so far, by size in pixels, as handles. Kept for the life of the program:
/// every summon window is a new window, and loading for each would leak a handle each time.
/// Not `LR_SHARED`, which Windows documents as wrong for the non-standard sizes a scaled
/// screen asks for.
static LOADED: Mutex<Vec<(i32, isize)>> = Mutex::new(Vec::new());

/// Give the window `w` the exe's icon, big and small. Does nothing when the exe has none
/// (a build whose resource compiler failed) or the window is not a Win32 one.
pub fn set(w: &dyn iced::window::Window) {
    let Ok(handle) = w.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return;
    };
    let hwnd = h.hwnd.get() as HWND;
    // SAFETY: `hwnd` is a live window of this thread: iced runs this on the event loop while
    // the window exists.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
        // SAFETY: plain query, no pointers.
        let px = unsafe { GetSystemMetricsForDpi(metric, dpi) };
        if let Some(icon) = loaded(px) {
            // SAFETY: as above; the icon outlives the window (it is never freed).
            unsafe { SendMessageW(hwnd, WM_SETICON, kind as usize, icon) };
        }
    }
}

/// The exe's icon at `px` pixels square, loaded once.
fn loaded(px: i32) -> Option<isize> {
    let mut all = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, icon)) = all.iter().find(|(p, _)| *p == px) {
        return Some(icon);
    }
    // SAFETY: a null module name is this exe. The resource name is an integer id
    // (MAKEINTRESOURCEW), which LoadImageW accepts in place of a string.
    let icon = unsafe {
        LoadImageW(
            GetModuleHandleW(std::ptr::null()),
            ICON_ID as usize as *const u16,
            IMAGE_ICON,
            px,
            px,
            LR_DEFAULTCOLOR,
        )
    };
    if icon.is_null() {
        return None;
    }
    all.push((px, icon as isize));
    Some(icon as isize)
}
