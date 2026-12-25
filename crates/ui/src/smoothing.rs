//! How the edges of letters are smoothed: by shades of grey, or by the red, green and blue
//! stripes of an LCD's pixels (what Windows calls ClearType), which is sharper on a screen at
//! 100%; and how much thin strokes are strengthened. `iced_graphics`'s `text::glyph`
//! (vendor/README.md) draws them.

use iced::advanced::graphics::text::glyph::{self, Smoothing};

use crate::advanced::{self, TextSmoothing};

/// Choose for this run. Before the first window: its renderer is made for what this says.
pub fn choose() {
    let asked = std::env::var("DIZZY_TEXT_SMOOTHING").ok();
    let asked = asked.and_then(|v| TextSmoothing::named(&v.to_ascii_lowercase()));
    glyph::set_smoothing(match asked.unwrap_or(advanced::get().text_smoothing) {
        TextSmoothing::Auto => of_the_system(),
        TextSmoothing::Grey => Smoothing::Grey,
        TextSmoothing::Rgb => Smoothing::Rgb,
        TextSmoothing::Bgr => Smoothing::Bgr,
    });
    // Elsewhere as Windows does until its tuner is run. Asking takes DirectWrite about 3 ms.
    #[cfg(windows)]
    let _ = std::thread::Builder::new()
        .name("text-tone".into())
        .spawn(|| glyph::find_tone(|| tone_of_the_system().unwrap_or_default()));
}

/// The gamma and contrast DirectWrite draws text with on the main screen: Windows' own, or what
/// the person chose in the ClearType tuner.
#[cfg(windows)]
fn tone_of_the_system() -> Option<glyph::Tone> {
    use windows::core::Interface;
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, IDWriteRenderingParams1, DWRITE_FACTORY_TYPE_SHARED,
    };
    // SAFETY: plain DirectWrite calls that take no pointers of ours.
    unsafe {
        let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
        let params = factory.CreateRenderingParams().ok()?;
        let params: IDWriteRenderingParams1 = params.cast().ok()?;
        Some(glyph::Tone {
            gamma: params.GetGamma(),
            contrast: params.GetEnhancedContrast(),
            grey_contrast: params.GetGrayscaleEnhancedContrast(),
        })
    }
}

/// As Windows smooths text itself: the person may have turned ClearType off, or told its
/// tuner that the screen's stripes run the other way.
#[cfg(windows)]
fn of_the_system() -> Smoothing {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FE_FONTSMOOTHINGCLEARTYPE, FE_FONTSMOOTHINGORIENTATIONBGR, SPI_GETFONTSMOOTHING,
        SPI_GETFONTSMOOTHINGORIENTATION, SPI_GETFONTSMOOTHINGTYPE,
    };
    if crate::win::parameter(SPI_GETFONTSMOOTHING).unwrap_or(0) == 0
        || crate::win::parameter(SPI_GETFONTSMOOTHINGTYPE) != Some(FE_FONTSMOOTHINGCLEARTYPE)
    {
        return Smoothing::Grey;
    }
    match crate::win::parameter(SPI_GETFONTSMOOTHINGORIENTATION) {
        Some(FE_FONTSMOOTHINGORIENTATIONBGR) => Smoothing::Bgr,
        _ => Smoothing::Rgb,
    }
}

/// Elsewhere by shades of grey: what desktops on Linux do unless told otherwise, and phones
/// always, whose screens' stripes are not in a row and which turn.
#[cfg(not(windows))]
fn of_the_system() -> Smoothing {
    Smoothing::Grey
}
