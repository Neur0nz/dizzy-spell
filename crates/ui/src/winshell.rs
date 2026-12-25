//! The Windows shell calls the window shares: COM on a worker thread, bitmaps to RGBA, and
//! Explorer's pictures of a file, through `IShellItemImageFactory::GetImage`: the thumbnail
//! cache's photo, video poster frame, PDF or Office page, or the file's icon at any size.
//!
//! Thumbnail extraction for a file the cache has not seen runs the format's thumbnail
//! provider, which Windows hosts in its own surrogate process for most third-party codecs, so
//! a broken video does not take us down. A first try with `SIIGBF_INCACHEONLY` never
//! extracts.

use std::cell::RefCell;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_INCACHEONLY,
    SIIGBF_THUMBNAILONLY,
};
use windows_sys::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

use crate::pictures::Rgba;

/// COM, which the shell needs, for the life of the thread that made it.
pub struct Com(bool);

impl Com {
    pub fn init() -> Com {
        // SAFETY: paired with `CoUninitialize` on drop; keep a `Com` on the thread that made
        // it (here, in a thread local).
        let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        Com(hr >= 0)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() }
        }
    }
}

thread_local! {
    static COM: RefCell<Option<Com>> = const { RefCell::new(None) };
}

/// Make sure COM is up on this thread, once.
pub(crate) fn com() {
    COM.with(|c| {
        c.borrow_mut().get_or_insert_with(Com::init);
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Only a thumbnail already in the cache; never runs a thumbnail provider.
    CacheOnly,
    /// A thumbnail, extracted now if the cache has none.
    Thumbnail,
}

/// The shell's picture of `path` at about `px` pixels on its long side (the shell may give a
/// larger one; the caller scales it).
pub fn thumbnail(path: &Path, px: u32, mode: Mode) -> Option<Rgba> {
    com();
    let wide = oskit::wide(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.ok()?;
    let flags = SIIGBF_BIGGERSIZEOK
        | match mode {
            Mode::CacheOnly => SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY,
            Mode::Thumbnail => SIIGBF_THUMBNAILONLY,
        };
    let side = px.clamp(16, 2560) as i32;
    // SAFETY: a plain call; the bitmap it makes is deleted below.
    let bitmap = unsafe { factory.GetImage(SIZE { cx: side, cy: side }, flags) }.ok()?;
    let bitmap: HBITMAP = bitmap.0;
    let out = bits(bitmap).map(|(width, height, mut px)| {
        straighten(&mut px);
        Rgba {
            width,
            height,
            rgba: px,
        }
    });
    // SAFETY: GetImage handed us this bitmap to delete.
    unsafe { DeleteObject(bitmap as HGDIOBJ) };
    out
}

/// BGRA with premultiplied alpha (or no alpha at all, all zeros) to straight RGBA.
pub fn straighten(px: &mut [u8]) {
    let no_alpha = px.as_chunks::<4>().0.iter().all(|p| p[3] == 0);
    for p in px.as_chunks_mut::<4>().0.iter_mut() {
        p.swap(0, 2);
        if no_alpha {
            p[3] = 255;
        } else if p[3] != 255 && p[3] != 0 {
            let a = u32::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

/// A bitmap's pixels as 32-bit BGRA, top row first: (width, height, pixels).
pub fn bits(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: BITMAP is plain data, and GetObjectW writes at most its size.
    let mut bm: BITMAP = unsafe { std::mem::zeroed() };
    let got = unsafe {
        GetObjectW(
            bitmap as HGDIOBJ,
            std::mem::size_of::<BITMAP>() as i32,
            (&mut bm as *mut BITMAP).cast(),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 4096 || bm.bmHeight > 4096 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    // SAFETY: BITMAPINFO is plain data.
    let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h, // top row first
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    let mut px = vec![0u8; w as usize * h as usize * 4];
    // SAFETY: the screen DC is released below; `px` holds w * h 32-bit pixels, as asked.
    let rows = unsafe {
        let dc = GetDC(std::ptr::null_mut());
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            h as u32,
            px.as_mut_ptr().cast(),
            &mut bi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(std::ptr::null_mut(), dc);
        rows
    };
    (rows == h).then_some((w as u32, h as u32, px))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straighten_swaps_and_unpremultiplies() {
        let mut px = vec![10, 20, 30, 0, 40, 50, 60, 0];
        straighten(&mut px);
        assert_eq!(px, vec![30, 20, 10, 255, 60, 50, 40, 255]);
        let mut px = vec![0, 0, 64, 128, 1, 2, 3, 255];
        straighten(&mut px);
        assert_eq!(px, vec![128, 0, 0, 128, 3, 2, 1, 255]);
    }
}
