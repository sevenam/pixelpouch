//! Getting pictures of the screen into the shape that encoders take.

use std::borrow::Cow;

use fast_image_resize as fir;
use image::{RgbaImage, imageops};
use pixelpouch_capture::Rect;
use rayon::prelude::*;

/// The largest video Windows can encode as H.264, lying down or upright.
const MAX_LONG: u32 = 4096;
const MAX_SHORT: u32 = 2304;
/// Encoders refuse videos that are very small. These get a black edge.
const MIN: u32 = 128;

/// The size of the video for a recording of `width` × `height` pixels: the
/// same if possible, and always even, as colours are stored for two by two
/// pixels.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn video_size(width: u32, height: u32) -> (u32, u32) {
    let (max_w, max_h) = if width >= height {
        (MAX_LONG, MAX_SHORT)
    } else {
        (MAX_SHORT, MAX_LONG)
    };
    let scale = (f64::from(max_w) / f64::from(width.max(1)))
        .min(f64::from(max_h) / f64::from(height.max(1)))
        .min(1.0);
    let fit = |length: u32| (((f64::from(length) * scale).round() as u32) & !1).max(MIN);
    (fit(width), fit(height))
}

/// Makes `image` as large as the video. One that is a pixel too large loses
/// that, and one that is too small gets a black edge.
fn fitted(image: &RgbaImage, width: u32, height: u32) -> Cow<'_, RgbaImage> {
    let (w, h) = image.dimensions();
    if w > width + 1 || h > height + 1 {
        let scale = (f64::from(width) / f64::from(w)).min(f64::from(height) / f64::from(h));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let fit = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
        let mut smaller = RgbaImage::new(fit(w), fit(h));
        let options = fir::ResizeOptions::new()
            .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Bilinear))
            .use_alpha(false);
        if fir::Resizer::new()
            .resize(image, &mut smaller, &options)
            .is_err()
        {
            smaller = imageops::resize(image, fit(w), fit(h), imageops::FilterType::Nearest);
        }
        return Cow::Owned(padded(&smaller, width, height).unwrap_or(smaller));
    }
    padded(image, width, height).map_or(Cow::Borrowed(image), Cow::Owned)
}

fn padded(image: &RgbaImage, width: u32, height: u32) -> Option<RgbaImage> {
    let (w, h) = image.dimensions();
    (w < width || h < height).then(|| {
        let mut larger = RgbaImage::new(width.max(w), height.max(h));
        imageops::replace(&mut larger, image, 0, 0);
        larger
    })
}

/// Turns `image` into NV12 of `width` × `height` pixels, which are even: all
/// the brightnesses, then the colours of each two by two pixels. As BT.709
/// says, in the limited range.
pub fn to_nv12(image: &RgbaImage, width: u32, height: u32, out: &mut Vec<u8>) {
    let image = fitted(image, width, height);
    let row = image.width() as usize * 4;
    let (columns, rows) = (width as usize, height as usize);
    let pixels = image.as_raw();
    out.resize(columns * rows * 3 / 2, 0);
    let (luma, chroma) = out.split_at_mut(columns * rows);
    luma.par_chunks_exact_mut(columns * 2)
        .zip(chroma.par_chunks_exact_mut(columns))
        .enumerate()
        .for_each(|(i, (luma, chroma))| {
            let top = &pixels[2 * i * row..][..columns * 4];
            let bottom = &pixels[(2 * i + 1) * row..][..columns * 4];
            let (luma_top, luma_bottom) = luma.split_at_mut(columns);
            for (y, p) in luma_top.iter_mut().zip(top.chunks_exact(4)) {
                *y = brightness(p);
            }
            for (y, p) in luma_bottom.iter_mut().zip(bottom.chunks_exact(4)) {
                *y = brightness(p);
            }
            for ((uv, above), below) in chroma
                .chunks_exact_mut(2)
                .zip(top.chunks_exact(8))
                .zip(bottom.chunks_exact(8))
            {
                let sum = |c: usize| {
                    [above[c], above[c + 4], below[c], below[c + 4]]
                        .into_iter()
                        .map(i32::from)
                        .sum::<i32>()
                };
                let (r, g, b) = (sum(0), sum(1), sum(2));
                uv[0] = color(-26 * r - 86 * g + 112 * b);
                uv[1] = color(112 * r - 102 * g - 10 * b);
            }
        });
}

/// Between 16 and 235.
#[allow(clippy::cast_possible_truncation)]
fn brightness(p: &[u8]) -> u8 {
    let (r, g, b) = (u32::from(p[0]), u32::from(p[1]), u32::from(p[2]));
    (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8
}

/// Between 16 and 240, from 1024 times the difference.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn color(difference: i32) -> u8 {
    (((difference + 512) >> 10) + 128) as u8
}

/// How a monitor is turned: its pictures come as if it weren't. Only Windows
/// leaves turning them back to the app.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    None,
    /// Clockwise.
    Quarter,
    Half,
    ThreeQuarters,
}

impl Turn {
    /// Where `part` of a monitor of `width` × `height` pixels, as the user
    /// sees it, is in its unturned picture.
    #[allow(clippy::cast_possible_truncation)] // it lies within the monitor
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub fn unturned(self, part: Rect, width: u32, height: u32) -> Rect {
        let to_right = (i64::from(width) - part.right()) as i32;
        let to_bottom = (i64::from(height) - part.bottom()) as i32;
        match self {
            Self::None => part,
            Self::Quarter => Rect::new(part.y, to_right, part.height, part.width),
            Self::Half => Rect::new(to_right, to_bottom, part.width, part.height),
            Self::ThreeQuarters => Rect::new(to_bottom, part.x, part.height, part.width),
        }
    }
}

/// Copies an unturned picture (BGRA, with `pitch` bytes to a row) to `to` in
/// `image`, turned. `to` lies within `image`.
pub fn copy_turned(bgra: &[u8], pitch: usize, turn: Turn, image: &mut RgbaImage, to: Rect) {
    let row = image.width() as usize * 4;
    let (left, top) = (
        usize::try_from(to.x).unwrap_or(0),
        usize::try_from(to.y).unwrap_or(0),
    );
    let (w, h) = (to.width as usize, to.height as usize);
    image
        .par_chunks_exact_mut(row)
        .skip(top)
        .take(h)
        .enumerate()
        .for_each(|(y, out)| {
            let out = &mut out[left * 4..][..w * 4];
            if turn == Turn::None {
                let from = &bgra[y * pitch..][..w * 4];
                for (to, from) in out.chunks_exact_mut(4).zip(from.chunks_exact(4)) {
                    to.copy_from_slice(&[from[2], from[1], from[0], 255]);
                }
                return;
            }
            for (x, to) in out.chunks_exact_mut(4).enumerate() {
                let (from_x, from_y) = match turn {
                    Turn::None => (x, y),
                    Turn::Quarter => (y, w - 1 - x),
                    Turn::Half => (w - 1 - x, h - 1 - y),
                    Turn::ThreeQuarters => (h - 1 - y, x),
                };
                let from = &bgra[from_y * pitch + from_x * 4..][..4];
                to.copy_from_slice(&[from[2], from[1], from[0], 255]);
            }
        });
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
mod tests {
    use image::Rgba;

    use super::*;

    #[test]
    fn videos_are_as_large_as_the_recording_if_possible() {
        assert_eq!(video_size(1920, 1080), (1920, 1080));
        assert_eq!(video_size(1921, 1081), (1920, 1080));
        assert_eq!(video_size(2160, 3840), (2160, 3840));
        assert_eq!(video_size(10, 501), (128, 500));
        // Two 4K monitors side by side.
        assert_eq!(video_size(7680, 2160), (4096, 1152));
        assert_eq!(video_size(5120, 2880), (4096, 2304));
    }

    #[test]
    fn colors_are_those_of_bt709() {
        let nv12 = |color: [u8; 3]| {
            let [r, g, b] = color;
            let mut out = Vec::new();
            let image = RgbaImage::from_pixel(4, 2, Rgba([r, g, b, 255]));
            to_nv12(&image, 4, 2, &mut out);
            assert_eq!(out.len(), 12);
            assert!(out[..8].iter().all(|y| *y == out[0]));
            assert_eq!(out[8..10], out[10..12]);
            [out[0], out[8], out[9]]
        };
        assert_eq!(nv12([0, 0, 0]), [16, 128, 128]);
        assert_eq!(nv12([255, 255, 255]), [235, 128, 128]);
        assert_eq!(nv12([255, 0, 0]), [63, 102, 240]);
        assert_eq!(nv12([0, 0, 255]), [32, 240, 118]);
        for (value, expected) in nv12([0, 255, 0]).into_iter().zip([173, 42, 26]) {
            assert!(value.abs_diff(expected) <= 1, "{value} {expected}");
        }
    }

    #[test]
    fn odd_ones_are_cut_and_small_ones_get_an_edge() {
        let white = |w, h| RgbaImage::from_pixel(w, h, Rgba([255; 4]));
        let mut out = Vec::new();
        to_nv12(&white(5, 3), 4, 2, &mut out);
        assert_eq!(out[..8], [235; 8]);
        to_nv12(&white(3, 2), 4, 4, &mut out);
        assert_eq!(out[..8], [235, 235, 235, 16, 235, 235, 235, 16]);
        assert_eq!(out[8..16], [16; 8]);
        // Too wide: smaller, with an edge below.
        to_nv12(&white(16, 8), 4, 4, &mut out);
        assert_eq!(out[..8], [235; 8]);
        assert_eq!(out[8..16], [16; 8]);
    }

    #[test]
    fn turned_monitors_are_turned_back() {
        // What the user sees: 3 × 2 pixels, each with its place as colour.
        let seen = RgbaImage::from_fn(3, 2, |x, y| Rgba([x as u8 * 10, y as u8 * 10, 7, 255]));
        for (turn, unturned) in [
            (Turn::None, seen.clone()),
            (Turn::Quarter, imageops::rotate270(&seen)),
            (Turn::Half, imageops::rotate180(&seen)),
            (Turn::ThreeQuarters, imageops::rotate90(&seen)),
        ] {
            let part = Rect::new(1, 0, 2, 2);
            let at = turn.unturned(part, 3, 2);
            let cut = imageops::crop_imm(&unturned, at.x as u32, at.y as u32, at.width, at.height)
                .to_image();
            // With some bytes between the rows.
            let pitch = at.width as usize * 4 + 8;
            let mut bgra = vec![99; pitch * at.height as usize];
            for (x, y, p) in cut.enumerate_pixels() {
                bgra[y as usize * pitch + x as usize * 4..][..4]
                    .copy_from_slice(&[p[2], p[1], p[0], 0]);
            }
            let mut image = RgbaImage::new(4, 3);
            copy_turned(&bgra, pitch, turn, &mut image, Rect::new(2, 1, 2, 2));
            for (x, y, p) in image.enumerate_pixels() {
                let expected = if x >= 2 && y >= 1 {
                    *seen.get_pixel(x - 1, y - 1)
                } else {
                    Rgba([0; 4])
                };
                assert_eq!(*p, expected, "{turn:?} at {x}, {y}");
            }
        }
    }
}
