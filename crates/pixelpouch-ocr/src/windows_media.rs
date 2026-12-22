//! `Windows.Media.Ocr`, which comes with Windows 10 and later.

use image::{GrayImage, RgbaImage, imageops};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine as MediaOcr;
use windows::Storage::Streams::DataWriter;

use crate::{Error, OcrEngine, RecognizedText, RecognizedWord, Result};

#[derive(Debug)]
pub struct WindowsOcr {
    engine: MediaOcr,
    /// The longest side of an image it takes, in pixels.
    max_side: u32,
}

impl WindowsOcr {
    pub fn new() -> Result<Self> {
        // It recognises the first of the user's languages it can.
        let engine = MediaOcr::TryCreateFromUserProfileLanguages().map_err(|e| {
            tracing::debug!(error = %e, "no OCR engine for the user's languages");
            Error::NoOcrEngine(
                "Windows can't recognise text in any of your languages. Add a language with \
                 text recognition in Settings › Time & language › Language & region, then \
                 restart PixelPouch."
                    .to_owned(),
            )
        })?;
        let max_side = MediaOcr::MaxImageDimension().map_err(failed)?;
        Ok(Self { engine, max_side })
    }
}

#[allow(clippy::needless_pass_by_value)] // used as `map_err(failed)`
fn failed(e: windows::core::Error) -> Error {
    Error::Ocr(e.to_string())
}

impl OcrEngine for WindowsOcr {
    fn name(&self) -> &'static str {
        "Windows"
    }

    fn recognize(&self, image: &RgbaImage) -> Result<RecognizedText> {
        let gray = shrink_to(imageops::grayscale(image), self.max_side);
        let scale = f64::from(image.width()) / f64::from(gray.width().max(1));
        recognize(&self.engine, &gray, scale).map_err(failed)
    }
}

/// Scales an image down if a side is over `max`.
fn shrink_to(gray: GrayImage, max: u32) -> GrayImage {
    let longest = gray.width().max(gray.height());
    if longest <= max {
        return gray;
    }
    let side = |n: u32| {
        let scaled = u64::from(n) * u64::from(max) / u64::from(longest);
        u32::try_from(scaled).unwrap_or(max).max(1)
    };
    let (width, height) = (side(gray.width()), side(gray.height()));
    imageops::resize(&gray, width, height, imageops::FilterType::Triangle)
}

/// Runs the engine on `gray`, which is the screenshot shrunk `scale` times.
fn recognize(
    engine: &MediaOcr,
    gray: &GrayImage,
    scale: f64,
) -> windows::core::Result<RecognizedText> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(gray.as_raw())?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &writer.DetachBuffer()?,
        BitmapPixelFormat::Gray8,
        gray.width().cast_signed(),
        gray.height().cast_signed(),
    )?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0 by `as`
    let pixels = |v: f32| (f64::from(v) * scale).round() as u32;
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            let at = word.BoundingRect()?;
            words.push(RecognizedWord {
                text: word.Text()?.to_string(),
                left: pixels(at.X),
                top: pixels(at.Y),
                width: pixels(at.Width),
                height: pixels(at.Height),
            });
        }
        lines.push(words);
    }
    Ok(RecognizedText { lines })
}
