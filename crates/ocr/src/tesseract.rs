//! Tesseract, by way of `native/shim.cpp`.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;

extern "C" {
    fn dizzy_ocr_open(models: *const c_char, names: *const c_char) -> *mut c_void;
    fn dizzy_ocr_read(
        engine: *mut c_void,
        grey: *const u8,
        width: c_int,
        height: c_int,
        dpi: c_int,
    ) -> *mut c_char;
    fn dizzy_ocr_free_text(text: *mut c_char);
    fn dizzy_ocr_close(engine: *mut c_void);
}

/// Tesseract with some models.
pub struct Tesseract(*mut c_void);

// SAFETY: it holds nothing of the thread that made it, and one thread at a time uses it, as
// reading takes it by `&mut`.
unsafe impl Send for Tesseract {}

/// The most pixels a side that Tesseract takes.
const MOST: u32 = i16::MAX as u32;

impl Tesseract {
    /// With the models `<name>.traineddata` in the folder `models`, for `names` such as "eng" or
    /// "rus+eng": the first is the one tried first, and its settings hold. `None` where one of
    /// them cannot be read.
    pub fn open(models: &Path, names: &str) -> Option<Tesseract> {
        let models = CString::new(models.to_str()?).ok()?;
        let names = CString::new(names).ok()?;
        // SAFETY: both end in a zero, and are read only during the call.
        let engine = unsafe { dizzy_ocr_open(models.as_ptr(), names.as_ptr()) };
        (!engine.is_null()).then_some(Tesseract(engine))
    }

    /// The text of a page. `grey` has a byte for each pixel, row by row, 0 for black. `None` where
    /// it has not, or reading fails.
    pub fn read(&mut self, grey: &[u8], width: u32, height: u32, dpi: u32) -> Option<String> {
        let sized = (1..MOST).contains(&width) && (1..MOST).contains(&height);
        if !sized || grey.len() != width as usize * height as usize {
            return None;
        }
        let (w, h) = (width as c_int, height as c_int);
        // SAFETY: the engine is open, and `grey` has as many pixels as the sizes say.
        let text = unsafe { dizzy_ocr_read(self.0, grey.as_ptr(), w, h, dpi as c_int) };
        if text.is_null() {
            return None;
        }
        // SAFETY: Tesseract ends the text with a zero. It is freed once, and not used after.
        unsafe {
            let read = CStr::from_ptr(text).to_string_lossy().into_owned();
            dizzy_ocr_free_text(text);
            Some(read)
        }
    }
}

impl Drop for Tesseract {
    fn drop(&mut self) {
        // SAFETY: it is open, and closed here alone.
        unsafe { dizzy_ocr_close(self.0) }
    }
}
