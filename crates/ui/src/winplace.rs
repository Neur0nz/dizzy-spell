//! Where the summon window shows on Windows: in the middle of the display in use. It is one
//! window, made once and hidden between summons, so it would stay on the display it was made on.

use iced::window::raw_window_handle::RawWindowHandle;
use iced::Size;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
};

/// Move the window `w` to the display the pointer is on, where a window of `design` logical
/// pixels is centred. Does nothing when it is on that display already.
pub fn center(w: &dyn iced::window::Window, design: Size) {
    let Ok(handle) = w.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return;
    };
    let hwnd = h.hwnd.get() as HWND;
    let mut pointer = POINT { x: 0, y: 0 };
    // SAFETY: MONITORINFO is plain data; all zeros is a valid value.
    let mut display: MONITORINFO = unsafe { std::mem::zeroed() };
    display.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: `hwnd` is a live window of this thread (iced runs this on the event loop while
    // the window exists); the pointers are to locals of the types asked for.
    unsafe {
        if GetCursorPos(&mut pointer) == 0 {
            return;
        }
        let to = MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST);
        if to == MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
            || GetMonitorInfoW(to, &mut display) == 0
        {
            return;
        }
    }
    // Twice: on a display of another scale Windows tells the window as the first move lands,
    // and it takes its size there (winit, `WM_DPICHANGED`).
    for _ in 0..2 {
        let mut at = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: as above.
        unsafe {
            if GetWindowRect(hwnd, &mut at) == 0 {
                return;
            }
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            // Its height follows what it shows, downwards from where the design's top is.
            let tall = design.height * crate::system::ui_scale() * scale;
            let (x, y) = middle(&display.rcMonitor, at.right - at.left, tall as i32);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// The top left corner of a box of `w` by `h` in the middle of `r`, kept inside its top left.
fn middle(r: &RECT, w: i32, h: i32) -> (i32, i32) {
    (
        r.left + ((r.right - r.left - w) / 2).max(0),
        r.top + ((r.bottom - r.top - h) / 2).max(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_middle_of_a_display_beside_the_main_one() {
        let r = RECT {
            left: -2560,
            top: 100,
            right: 0,
            bottom: 1540,
        };
        assert_eq!(middle(&r, 1080, 690), (-1820, 475));
        assert_eq!(middle(&r, 3000, 2000), (-2560, 100));
    }
}
