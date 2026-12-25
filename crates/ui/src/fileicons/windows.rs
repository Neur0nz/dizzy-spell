//! File icons on Windows: the shell's small icons, as Explorer's details view shows them.
//!
//! By type, the shell is asked with `SHGFI_USEFILEATTRIBUTES`, which reads the registry and
//! never touches a file. By file (programs, shortcuts, icon files), it reads the file itself.
//! The shell's small icon is 16 px at 100 % and grows with the scale of the main display, the
//! one scale it knows, so there it is drawn pixel for pixel. A window on a display of another
//! scale asks for another size: the picture drawn for that size out of the icon's own file
//! ([`extracted`]), or a larger one of the shell's shrunk to it ([`listed`]).

use std::path::Path;

use iced::widget::image;
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::SHGetImageList;
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::UI::Shell::{
    SHDefExtractIconW, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_ICONLOCATION,
    SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHIL_EXTRALARGE, SHIL_LARGE,
    SHIL_SMALL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

use super::Native;

use crate::winshell::bits;
pub use crate::winshell::Com;

/// Make the process per-monitor DPI aware, as the window's toolkit does, and answer the
/// system DPI and the small icon's size in pixels. For the icon probe, which has no window.
pub fn dpi_aware() -> (u32, i32) {
    use windows_sys::Win32::UI::HiDpi::{
        GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    // SAFETY: plain calls with no pointers; failing to set the awareness only changes sizes.
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        (GetDpiForSystem(), GetSystemMetrics(SM_CXSMICON))
    }
}

/// The small icon's size on the main display, in pixels.
pub fn system_small() -> u32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    // SAFETY: plain query, no pointers.
    unsafe { GetSystemMetrics(SM_CXSMICON) }.max(1) as u32
}

pub fn folder(px: u32) -> Option<Native> {
    shell(
        "folder",
        FILE_ATTRIBUTE_DIRECTORY,
        SHGFI_USEFILEATTRIBUTES,
        px,
    )
}

pub fn by_ext(ext: &str, px: u32) -> Option<Native> {
    let name = if ext.is_empty() {
        "file".to_string()
    } else {
        format!("file.{ext}")
    };
    shell(&name, FILE_ATTRIBUTE_NORMAL, SHGFI_USEFILEATTRIBUTES, px)
}

pub fn of_file(path: &Path, px: u32) -> Option<Native> {
    let name = path.to_string_lossy();
    if name.starts_with(engine::apps::SHELL_APPS) {
        return of_shell_name(&name, px);
    }
    shell(&name, 0, 0, px)
}

/// The icon of a shell item named by its parsing name (`shell:AppsFolder\<AppID>`, an app
/// with no file), which `SHGetFileInfoW` takes only as an item ID list.
fn of_shell_name(name: &str, px: u32) -> Option<Native> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{SHParseDisplayName, SHGFI_PIDL};
    let wide = oskit::wide(name);
    let mut pidl = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated; no bind context or attributes are asked for.
    let hr = unsafe {
        SHParseDisplayName(
            wide.as_ptr(),
            std::ptr::null_mut(),
            &mut pidl,
            0,
            std::ptr::null_mut(),
        )
    };
    if hr < 0 || pidl.is_null() {
        return None;
    }
    // SHGFI_PIDL: the "path" is the item ID list.
    let icon = icon_of(pidl as *const u16, 0, SHGFI_PIDL, px);
    // SAFETY: the shell allocated the list with the COM allocator, for us to free.
    unsafe { CoTaskMemFree(pidl as *const core::ffi::c_void) };
    icon
}

fn shell(name: &str, attributes: u32, flags: u32, px: u32) -> Option<Native> {
    let wide = oskit::wide(name);
    icon_of(wide.as_ptr(), attributes, flags, px)
}

/// The icon of `name`, a NUL-terminated path or an item ID list with `SHGFI_PIDL`, `px`
/// pixels square, or the shell's small one when it cannot be had at that size.
fn icon_of(name: *const u16, attributes: u32, flags: u32, px: u32) -> Option<Native> {
    let other_size = (px != system_small())
        .then(|| {
            extracted(name, attributes, flags, px).or_else(|| listed(name, attributes, flags, px))
        })
        .flatten();
    let (w, h, rgba) = match other_size {
        Some(icon) => icon,
        None => pixels(info(name, attributes, SHGFI_ICON | SHGFI_SMALLICON | flags)?.hIcon)?,
    };
    Some(Native::Raster(image::Handle::from_rgba(w, h, rgba)))
}

/// What `SHGetFileInfoW` says of `name` (see `icon_of`) for `flags`.
fn info(name: *const u16, attributes: u32, flags: u32) -> Option<SHFILEINFOW> {
    // SAFETY: SHFILEINFOW is plain data; all zeros is a valid value.
    let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
    // SAFETY: the callers pass a NUL-terminated path or a live item ID list, as `flags`
    // says, and `info` is as large as told.
    let ok = unsafe {
        SHGetFileInfoW(
            name,
            attributes,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    (ok != 0).then_some(info)
}

/// The icon out of the file that holds it, at exactly `px`: the picture drawn for that size
/// where the file has one, as Explorer shows on a display of that scale. `None` for the
/// types whose icon has no such file (a packaged app's, one its program makes).
fn extracted(name: *const u16, attributes: u32, flags: u32, px: u32) -> Option<Pixels> {
    let at = info(name, attributes, SHGFI_ICONLOCATION | flags)?;
    if at.szDisplayName[0] == 0 {
        return None;
    }
    let mut icon: HICON = std::ptr::null_mut();
    // SAFETY: the shell NUL-terminates `szDisplayName`; one icon is asked for, into `icon`,
    // at the size in the low word.
    let hr = unsafe {
        SHDefExtractIconW(
            at.szDisplayName.as_ptr(),
            at.iIcon,
            0,
            &mut icon,
            std::ptr::null_mut(),
            px & 0xffff,
        )
    };
    // S_FALSE: the file is there and the icon is not.
    if hr != 0 {
        return None;
    }
    pixels(icon)
}

/// The icon from the shell's own lists, which hold every icon it knows at the main display's
/// small, large and extra large sizes: the first at least `px`, shrunk to it.
fn listed(name: *const u16, attributes: u32, flags: u32, px: u32) -> Option<Pixels> {
    let index = info(name, attributes, SHGFI_SYSICONINDEX | flags)?.iIcon;
    [SHIL_SMALL, SHIL_LARGE, SHIL_EXTRALARGE]
        .into_iter()
        .filter_map(|list| pixels(from_list(list, index)?))
        .find(|(w, _, _)| *w >= px)
        .map(|(w, h, rgba)| crate::pictures::decode::fit_rgba(w, h, rgba, px))
}

/// Icon `index` of one of the shell's image lists, for the caller to destroy.
fn from_list(list: u32, index: i32) -> Option<HICON> {
    // SAFETY: plain calls; the list is let go of as `images` is dropped.
    let icon = unsafe {
        let images: IImageList = SHGetImageList(list as i32).ok()?;
        images.GetIcon(index, ILD_TRANSPARENT.0).ok()?
    };
    Some(icon.0)
}

/// Width, height and straight RGBA, top row first.
type Pixels = (u32, u32, Vec<u8>);

/// The pixels of `icon`, which is ours to destroy.
fn pixels(icon: HICON) -> Option<Pixels> {
    if icon.is_null() {
        return None;
    }
    let out = rgba(icon);
    // SAFETY: the callers got this icon from a call that hands it over.
    unsafe { DestroyIcon(icon) };
    out
}

/// The icon's pixels as straight RGBA, top row first.
fn rgba(icon: HICON) -> Option<Pixels> {
    // SAFETY: ICONINFO is plain data.
    let mut ii: ICONINFO = unsafe { std::mem::zeroed() };
    // SAFETY: `icon` is a live icon; GetIconInfo makes two bitmaps that we delete below.
    if unsafe { GetIconInfo(icon, &mut ii) } == 0 {
        return None;
    }
    let out = (|| {
        if ii.hbmColor.is_null() {
            return None; // a black and white icon: rare, and the placeholder does
        }
        let color = bits(ii.hbmColor)?;
        let (w, h, mut px) = color;
        // BGRA to RGBA.
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        // Icons without alpha (old ones) take it from the mask: set bits are transparent.
        if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            let (mw, mh, mask) = bits(ii.hbmMask)?;
            if (mw, mh) != (w, h) {
                return None;
            }
            for (p, m) in px
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(mask.as_chunks::<4>().0)
            {
                p[3] = if m[0] == 0 { 255 } else { 0 };
            }
        }
        Some((w, h, px))
    })();
    // SAFETY: both bitmaps came from GetIconInfo and are ours to delete.
    unsafe {
        if !ii.hbmColor.is_null() {
            DeleteObject(ii.hbmColor as HGDIOBJ);
        }
        if !ii.hbmMask.is_null() {
            DeleteObject(ii.hbmMask as HGDIOBJ);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folders_icon_comes_at_the_size_asked_for_from_its_file_and_from_the_lists() {
        let _com = Com::init();
        let name = oskit::wide("folder");
        let (attributes, flags) = (FILE_ATTRIBUTE_DIRECTORY, SHGFI_USEFILEATTRIBUTES);
        for px in [20, 24, 32] {
            for read in [extracted, listed] {
                let (w, h, rgba) = read(name.as_ptr(), attributes, flags, px).unwrap();
                assert_eq!((w, h, rgba.len()), (px, px, (px * px * 4) as usize));
                let clear = |a: u8| rgba.as_chunks::<4>().0.iter().any(|p| p[3] == a);
                assert!(clear(0) && clear(255), "{px}: a shape on nothing");
            }
        }
    }
}
