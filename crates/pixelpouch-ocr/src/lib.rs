//! Recognising the text in screenshots.
//!
//! [`system_engine`] gives the engine of the platform: `Windows.Media.Ocr`,
//! Apple's Vision framework, or on Linux the Tesseract command-line program
//! if it is installed. All of them work on this computer alone; no image
//! leaves it.
//!
//! Recognition takes from a tenth of a second to several seconds, so it
//! belongs on a background thread.

use image::RgbaImage;
pub use pixelpouch_core::ocr::{RecognizedText, RecognizedWord};
pub use pixelpouch_core::{Error, Result};

#[cfg(not(any(windows, target_os = "macos")))]
mod prepare;
#[cfg(not(any(windows, target_os = "macos")))]
mod tesseract;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod vision;
#[cfg(windows)]
mod windows_media;

/// Something that recognises text in images.
///
/// Not `Send`: make it on the thread that uses it.
pub trait OcrEngine {
    /// What it is called, for people.
    fn name(&self) -> &str;

    /// The text in `image`, with words placed in its pixels. An image
    /// without text is not an error.
    fn recognize(&self, image: &RgbaImage) -> Result<RecognizedText>;
}

/// The text recognition of this system, or [`Error::NoOcrEngine`] with what
/// to install if it has none.
pub fn system_engine() -> Result<Box<dyn OcrEngine>> {
    #[cfg(windows)]
    let engine = windows_media::WindowsOcr::new()?;
    #[cfg(target_os = "macos")]
    let engine = vision::Vision;
    #[cfg(not(any(windows, target_os = "macos")))]
    let engine = tesseract::Tesseract::find()?;
    Ok(Box::new(engine))
}
