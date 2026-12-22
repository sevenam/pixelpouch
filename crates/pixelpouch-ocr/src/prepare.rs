//! Making a screenshot look like the scanned page Tesseract expects: dark
//! text on white, large enough.
//!
//! Tesseract picks one brightness for a whole image that separates text from
//! background, which loses text on coloured or dark areas of a screenshot.
//! So each part of the image is compared with its own background first.

use image::imageops::{self, FilterType};
use image::{GrayImage, RgbaImage};

/// Side of the squares that are taken to have one background, in pixels.
const TILE: u32 = 32;
/// Differences in brightness up to this are not stretched to black, so
/// noise and gradients stay faint.
const MIN_CONTRAST: u8 = 60;
/// Screenshots of up to this many pixels are doubled in size: their text is
/// usually smaller than Tesseract reads well. Larger ones mostly come from
/// high-density screens, and would take too long.
const MAX_DOUBLED: u64 = 2560 * 1440;

/// The image to give to Tesseract, and how many times larger it is.
pub fn prepare(image: &RgbaImage) -> (GrayImage, u32) {
    let mut gray = flatten(&to_gray(image));
    let pixels = u64::from(gray.width()) * u64::from(gray.height());
    if pixels > MAX_DOUBLED {
        return (gray, 1);
    }
    gray = imageops::resize(
        &gray,
        gray.width() * 2,
        gray.height() * 2,
        FilterType::CatmullRom,
    );
    (gray, 2)
}

/// Brightness, with anything transparent on white.
fn to_gray(image: &RgbaImage) -> GrayImage {
    GrayImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, a] = image.get_pixel(x, y).0.map(u32::from);
        let luma = (r * 299 + g * 587 + b * 114) / 1000;
        #[allow(clippy::cast_possible_truncation)] // a mean of two bytes
        let on_white = ((luma * a + 255 * (255 - a)) / 255) as u8;
        image::Luma([on_white])
    })
}

/// Turns each pixel into how much it differs from the background around it:
/// white for not at all, black for as much as anything there.
fn flatten(gray: &GrayImage) -> GrayImage {
    let (width, height) = gray.dimensions();
    let mut out = GrayImage::new(width, height);
    for top in (0..height).step_by(TILE as usize) {
        for left in (0..width).step_by(TILE as usize) {
            let xs = left..(left + TILE).min(width);
            let ys = top..(top + TILE).min(height);
            let tile = || ys.clone().flat_map(|y| xs.clone().map(move |x| (x, y)));
            let mut histogram = [0_u32; 256];
            for (x, y) in tile() {
                histogram[usize::from(gray.get_pixel(x, y).0[0])] += 1;
            }
            let background = median(&histogram);
            let contrast = tile()
                .map(|(x, y)| gray.get_pixel(x, y).0[0].abs_diff(background))
                .max()
                .unwrap_or_default()
                .max(MIN_CONTRAST);
            for (x, y) in tile() {
                let difference = gray.get_pixel(x, y).0[0].abs_diff(background);
                #[allow(clippy::cast_possible_truncation)] // difference <= contrast
                let ink = (u32::from(difference) * 255 / u32::from(contrast)) as u8;
                out.put_pixel(x, y, image::Luma([255 - ink]));
            }
        }
    }
    out
}

/// The median brightness: most of any part of a screenshot is background.
fn median(histogram: &[u32; 256]) -> u8 {
    let half = histogram.iter().sum::<u32>() / 2;
    let mut seen = 0;
    for (value, count) in (0_u8..=255).zip(histogram) {
        seen += count;
        if seen > half {
            return value;
        }
    }
    u8::MAX
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    /// A background with a few strokes on it.
    fn strokes(background: [u8; 4], ink: [u8; 4]) -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, _| {
            Rgba(if x % 8 == 0 { ink } else { background })
        })
    }

    #[test]
    fn text_becomes_dark_on_white_whatever_its_colours() {
        for (background, ink) in [
            ([255, 255, 255, 255], [0, 0, 0, 255]),
            ([30, 30, 30, 255], [212, 212, 212, 255]),
            ([168, 66, 194, 255], [255, 255, 255, 255]),
            ([0, 0, 0, 0], [0, 0, 0, 255]),
        ] {
            let flat = flatten(&to_gray(&strokes(background, ink)));
            assert_eq!(flat.get_pixel(0, 5).0[0], 0, "{ink:?} on {background:?}");
            assert_eq!(flat.get_pixel(4, 5).0[0], 255, "{ink:?} on {background:?}");
        }
    }

    #[test]
    fn faint_noise_stays_faint() {
        let noisy = strokes([100, 100, 100, 255], [103, 103, 103, 255]);
        let flat = flatten(&to_gray(&noisy));
        assert!(flat.pixels().all(|p| p.0[0] > 230));
    }

    #[test]
    fn only_smaller_screenshots_are_doubled() {
        let (small, scale) = prepare(&RgbaImage::new(50, 33));
        assert_eq!((small.dimensions(), scale), ((100, 66), 2));
        let (large, scale) = prepare(&RgbaImage::new(3840, 1080));
        assert_eq!((large.dimensions(), scale), ((3840, 1080), 1));
    }
}
