//! Copying screenshots to the system clipboard.

#[cfg(target_os = "linux")]
mod hold;

use image::RgbaImage;

#[cfg(target_os = "linux")]
pub use hold::hold;

/// The clipboard. Keep it for as long as what is on it should stay there: on
/// Linux its owner has to stay around to hand it out (see `hold` too).
#[derive(Default)]
pub struct Clipboard {
    inner: Option<arboard::Clipboard>,
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clipboard")
            .field("open", &self.inner.is_some())
            .finish()
    }
}

impl Clipboard {
    fn open(&mut self) -> Result<&mut arboard::Clipboard, String> {
        Ok(match &mut self.inner {
            Some(c) => c,
            slot @ None => slot.insert(arboard::Clipboard::new().map_err(|e| e.to_string())?),
        })
    }

    /// Puts files on the clipboard, to paste into a file manager or an app
    /// that takes files.
    pub fn copy_files(&mut self, files: &[std::path::PathBuf]) -> Result<(), String> {
        self.open()?
            .set()
            .file_list(files)
            .map_err(|e| e.to_string())
    }

    pub fn copy_text(&mut self, text: String) -> Result<(), String> {
        self.open()?.set_text(text).map_err(|e| e.to_string())
    }

    /// Puts an image on the clipboard, as pixels and as a PNG: some apps
    /// only take the one, and others lose what is see-through with it.
    #[cfg(windows)]
    #[allow(clippy::unused_self)] // it is on other systems
    pub fn copy_image(&mut self, image: &RgbaImage) -> Result<(), String> {
        // Not with `arboard`, which takes several times as long for the PNG.
        // One after the other, as each uses all cores.
        let png = pixelpouch_library::png::encode_fast(image).map_err(|e| e.to_string())?;
        windows::set(&png, &bitmap(image)?)
    }

    #[cfg(not(windows))]
    pub fn copy_image(&mut self, image: &RgbaImage) -> Result<(), String> {
        self.open()?
            .set_image(arboard::ImageData {
                width: image.width() as usize,
                height: image.height() as usize,
                bytes: image.as_raw().into(),
            })
            .map_err(|e| e.to_string())
    }
}

/// How long the header of a [`bitmap`] is.
#[cfg(any(windows, test))]
const HEADER: usize = 124;

/// The image as Windows has it on the clipboard as `CF_DIBV5`: a
/// `BITMAPV5HEADER` and the pixels as BGRA, from the bottom row up, as Word
/// can't paste them the other way around.
#[cfg(any(windows, test))]
fn bitmap(image: &RgbaImage) -> Result<Vec<u8>, String> {
    use rayon::prelude::*;

    let too_large = || "it is too large".to_owned();
    let (width, height) = image.dimensions();
    let size = u32::try_from(image.as_raw().len()).map_err(|_| too_large())?;
    if width == 0 || height == 0 {
        return Err("it is empty".to_owned());
    }
    let mut out = vec![0; HEADER + image.as_raw().len()];
    let (header, pixels) = out.split_at_mut(HEADER);
    let mut put = |at: usize, value: u32| {
        header[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    put(0, 124);
    put(
        4,
        i32::try_from(width)
            .map_err(|_| too_large())?
            .cast_unsigned(),
    );
    put(
        8,
        i32::try_from(height)
            .map_err(|_| too_large())?
            .cast_unsigned(),
    );
    // One plane, of 32 bits per pixel, placed as the masks say.
    put(12, 1 | 32 << 16);
    put(16, 3); // BI_BITFIELDS
    put(20, size);
    // Where red, green, blue and alpha are.
    put(40, 0x00ff_0000);
    put(44, 0x0000_ff00);
    put(48, 0x0000_00ff);
    put(52, 0xff00_0000);
    put(56, 0x7352_4742); // LCS_sRGB
    put(108, 4); // LCS_GM_IMAGES

    let stride = width as usize * 4;
    pixels
        .par_chunks_exact_mut(stride)
        .zip(image.as_raw().par_chunks_exact(stride).rev())
        .for_each(|(to, from)| {
            for (to, &[r, g, b, a]) in to.as_chunks_mut().0.iter_mut().zip(from.as_chunks().0) {
                *to = [b, g, r, a];
            }
        });
    Ok(out)
}

#[cfg(windows)]
mod windows {
    use std::time::Duration;

    use clipboard_win::{Clipboard, formats, raw, register_format};

    /// How often to try to open the clipboard, which only one app can have
    /// open at a time, and how long to wait in between.
    const ATTEMPTS: u32 = 10;
    const WAIT: Duration = Duration::from_millis(5);

    /// Puts an image on the clipboard in both formats.
    pub fn set(png: &[u8], bitmap: &[u8]) -> Result<(), String> {
        let png_format = register_format("PNG").ok_or("there is no PNG format")?;
        let mut attempt = 1;
        let _open = loop {
            match Clipboard::new() {
                Ok(open) => break open,
                Err(e) if attempt == ATTEMPTS => {
                    return Err(format!("another app is using the clipboard ({e})"));
                }
                Err(_) => std::thread::sleep(WAIT),
            }
            attempt += 1;
        };
        raw::empty().map_err(|e| e.to_string())?;
        // Some apps take the first they know, and the PNG is the better one.
        raw::set_without_clear(png_format.get(), png).map_err(|e| e.to_string())?;
        // Windows makes the older kinds of bitmap from this one.
        raw::set_without_clear(formats::CF_DIBV5, bitmap).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bitmap_is_upside_down_and_bgra() {
        let image = RgbaImage::from_raw(1, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]).expect("an image");
        let bitmap = bitmap(&image).expect("a bitmap");
        assert_eq!(bitmap[HEADER..], [7, 6, 5, 8, 3, 2, 1, 4]);
        // Its size, width, height, planes and bits per pixel.
        assert_eq!(bitmap[..4], [124, 0, 0, 0]);
        assert_eq!(bitmap[4..16], [1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 32, 0]);
    }

    #[test]
    fn an_empty_image_is_not_a_bitmap() {
        assert!(bitmap(&RgbaImage::new(0, 0)).is_err());
    }
}
