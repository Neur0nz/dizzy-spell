//! Which installed font draws a character, as Windows itself would pick it: DirectWrite's
//! system font fallback (`IDWriteFontFallback::MapCharacters`), the one browsers ask. Windows
//! answers from the font cache its own service keeps for every program, so nothing here reads
//! the fonts folder.

use std::path::PathBuf;

use windows::core::{implement, Interface, Result, PCWSTR};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory2, IDWriteFont, IDWriteFontCollection, IDWriteFontFallback,
    IDWriteLocalFontFileLoader, IDWriteNumberSubstitution, IDWriteTextAnalysisSource,
    IDWriteTextAnalysisSource_Impl, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_READING_DIRECTION, DWRITE_READING_DIRECTION_LEFT_TO_RIGHT,
};

/// DirectWrite's system fallback and font collection, made on the thread that asks.
pub struct Finder {
    fallback: IDWriteFontFallback,
    collection: IDWriteFontCollection,
    locale: Vec<u16>,
}

impl Finder {
    /// `locale` decides between the Chinese, Japanese and Korean forms of the same characters.
    pub fn new(locale: &str) -> Option<Finder> {
        // SAFETY: plain DirectWrite calls; every out pointer is a local that outlives the
        // call.
        unsafe {
            let factory: IDWriteFactory2 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let fallback = factory.GetSystemFontFallback().ok()?;
            let mut collection = None;
            factory
                .GetSystemFontCollection(&mut collection, false)
                .ok()?;
            Some(Finder {
                fallback,
                collection: collection?,
                locale: oskit::wide(locale),
            })
        }
    }

    /// The files of the fonts Windows draws `c` with, if any has it: in regular text, and in the
    /// semibold of a match where that is another file. Made bolder, the regular letters of some
    /// scripts hardly stand out (Chinese, whose strokes lie flat).
    pub fn files_for(&self, c: char) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();
        for weight in [DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD] {
            let file = self.file_for(c, weight);
            files.extend(file.filter(|f| !files.contains(f)));
        }
        files
    }

    fn file_for(&self, c: char, weight: DWRITE_FONT_WEIGHT) -> Option<PathBuf> {
        let mut text = [0u16; 2];
        let len = c.encode_utf16(&mut text).len() as u32;
        let source: IDWriteTextAnalysisSource = Source {
            text: text[..len as usize].to_vec(),
            locale: self.locale.clone(),
        }
        .into();
        let mut mapped = 0;
        let mut font: Option<IDWriteFont> = None;
        let mut scale = 1.0;
        // SAFETY: as in `new`; `source` lives across the call.
        unsafe {
            self.fallback
                .MapCharacters(
                    &source,
                    0,
                    len,
                    &self.collection,
                    PCWSTR::null(),
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    &mut mapped,
                    &mut font,
                    &mut scale,
                )
                .ok()?;
            // No font: the characters are mapped to none, and drawn as missing.
            path_of(&font?).ok().flatten()
        }
    }
}

/// The local file `font` is read from; None for a font that is not a plain file (one from
/// the Store, still downloading).
unsafe fn path_of(font: &IDWriteFont) -> Result<Option<PathBuf>> {
    unsafe {
        let face = font.CreateFontFace()?;
        let mut count = 0;
        face.GetFiles(&mut count, None)?;
        if count == 0 {
            return Ok(None);
        }
        let mut files = vec![None; count as usize];
        face.GetFiles(&mut count, Some(files.as_mut_ptr()))?;
        let Some(file) = files.into_iter().next().flatten() else {
            return Ok(None);
        };
        let Ok(loader) = file.GetLoader()?.cast::<IDWriteLocalFontFileLoader>() else {
            return Ok(None);
        };
        let mut key = std::ptr::null_mut();
        let mut key_size = 0;
        file.GetReferenceKey(&mut key, &mut key_size)?;
        let len = loader.GetFilePathLengthFromKey(key, key_size)?;
        let mut path = vec![0u16; len as usize + 1];
        loader.GetFilePathFromKey(key, key_size, &mut path)?;
        path.truncate(len as usize);
        Ok(Some(PathBuf::from(String::from_utf16_lossy(&path))))
    }
}

/// One character for DirectWrite to read, in the program's locale, left to right.
#[implement(IDWriteTextAnalysisSource)]
struct Source {
    text: Vec<u16>,
    /// Ends with a 0.
    locale: Vec<u16>,
}

impl IDWriteTextAnalysisSource_Impl for Source_Impl {
    fn GetTextAtPosition(&self, at: u32, text: *mut *mut u16, len: *mut u32) -> Result<()> {
        let at = (at as usize).min(self.text.len());
        // SAFETY: DirectWrite passes valid out pointers; the text lives as long as `self`,
        // which DirectWrite holds while it reads.
        unsafe {
            *text = self.text.as_ptr().add(at).cast_mut();
            *len = (self.text.len() - at) as u32;
        }
        Ok(())
    }

    fn GetTextBeforePosition(&self, at: u32, text: *mut *mut u16, len: *mut u32) -> Result<()> {
        let at = (at as usize).min(self.text.len());
        // SAFETY: as above.
        unsafe {
            *text = self.text.as_ptr().cast_mut();
            *len = at as u32;
        }
        Ok(())
    }

    fn GetParagraphReadingDirection(&self) -> DWRITE_READING_DIRECTION {
        DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
    }

    fn GetLocaleName(&self, at: u32, len: *mut u32, locale: *mut *mut u16) -> Result<()> {
        // SAFETY: as above.
        unsafe {
            *len = (self.text.len() as u32).saturating_sub(at);
            *locale = self.locale.as_ptr().cast_mut();
        }
        Ok(())
    }

    fn GetNumberSubstitution(
        &self,
        at: u32,
        len: *mut u32,
        substitution: windows::core::OutRef<IDWriteNumberSubstitution>,
    ) -> Result<()> {
        // SAFETY: as above.
        unsafe {
            *len = (self.text.len() as u32).saturating_sub(at);
        }
        substitution.write(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::graphics::text::cosmic_text as ct;

    /// A match in a Chinese name is drawn with the bold font of the family the rest of it is in.
    #[test]
    fn a_match_takes_the_familys_own_bold_letters() {
        let files = Finder::new("zh-CN").unwrap().files_for('报');
        let bold = std::path::Path::new(r"C:\Windows\Fonts\msyhbd.ttc");
        if !bold.exists() {
            return;
        }
        let mut db = ct::fontdb::Database::new();
        for file in files {
            db.load_font_file(file).unwrap();
        }
        let mut fonts = ct::FontSystem::new_with_locale_and_db("zh-CN".into(), db);
        for (asked, drawn) in [(400, 400), (450, 400), (600, 700), (700, 700)] {
            let attrs = ct::Attrs::new().weight(ct::Weight(asked));
            let attrs = ct::AttrsList::new(&attrs);
            let line = ct::ShapeLine::new(&mut fonts, "报告", &attrs, ct::Shaping::Advanced, 8);
            let glyphs = line.spans.iter().flat_map(|s| &s.words);
            for glyph in glyphs.flat_map(|w| &w.glyphs) {
                let face = fonts.db().face(glyph.font_id).unwrap();
                assert!(glyph.glyph_id != 0);
                assert_eq!(face.weight.0, drawn, "asked for {asked}");
            }
        }
    }
}
