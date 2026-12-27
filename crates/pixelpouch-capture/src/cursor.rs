//! Drawing the mouse cursor into captures, which come without it.

use image::{RgbImage, RgbaImage, imageops};
use pixelpouch_cursor::Cursor;

use crate::backend::{CaptureBackend, CaptureOptions};
use crate::geometry::Rect;

/// The cursor, if `options` ask for it. A capture without it is better than
/// none, so failing to read it isn't an error.
pub(crate) fn wanted(
    backend: &(impl CaptureBackend + ?Sized),
    options: CaptureOptions,
) -> Option<Cursor> {
    if !options.include_cursor {
        return None;
    }
    backend.cursor().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "capturing without the mouse cursor");
        None
    })
}

/// Draws `cursor` into `image`, which shows the part `shown` of the desktop.
/// What is transparent there stays so.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
pub(crate) fn draw(cursor: &Cursor, image: &mut RgbaImage, shown: Rect) {
    if shown.is_empty() {
        return;
    }
    let dx = f64::from(image.width()) / f64::from(shown.width);
    let dy = f64::from(image.height()) / f64::from(shown.height);
    let left = ((cursor.x - f64::from(shown.x)) * dx).round() as i64;
    let top = ((cursor.y - f64::from(shown.y)) * dy).round() as i64;
    let width = (cursor.width * dx).round() as u32;
    let height = (cursor.height * dy).round() as u32;
    let (on_black, on_white) = (
        resized(&cursor.on_black, width, height),
        resized(&cursor.on_white, width, height),
    );
    for (x, y, black) in on_black.enumerate_pixels() {
        let (Ok(to_x), Ok(to_y)) = (
            u32::try_from(left + i64::from(x)),
            u32::try_from(top + i64::from(y)),
        ) else {
            continue;
        };
        let Some(pixel) = image.get_pixel_mut_checked(to_x, to_y) else {
            continue;
        };
        let white = on_white.get_pixel(x, y);
        for c in 0..3 {
            pixel[c] = between(black[c], white[c], pixel[c]);
        }
    }
}

/// What something looks like on `background`, given how it does on black and
/// on white.
fn between(on_black: u8, on_white: u8, background: u8) -> u8 {
    let (black, white, by) = (
        u32::from(on_black),
        u32::from(on_white),
        u32::from(background),
    );
    #[allow(clippy::cast_possible_truncation)] // at most 255
    let color = ((black * (255 - by) + white * by + 127) / 255) as u8;
    color
}

fn resized(image: &RgbImage, width: u32, height: u32) -> RgbImage {
    if image.dimensions() == (width, height) {
        return image.clone();
    }
    // Averages, which keeps fine lines sharper.
    if width < image.width() {
        return imageops::thumbnail(image, width.max(1), height.max(1));
    }
    imageops::resize(image, width, height, imageops::FilterType::Triangle)
}

#[cfg(test)]
mod tests {
    use image::{Rgb, Rgba};

    use super::*;

    /// Two pixels: a red one, and one that inverts what is below.
    fn cursor(x: f64, y: f64) -> Cursor {
        let picture =
            |second| RgbImage::from_fn(2, 1, |x, _| Rgb(if x == 0 { [200, 0, 0] } else { second }));
        Cursor {
            x,
            y,
            width: 2.0,
            height: 1.0,
            on_black: picture([255; 3]),
            on_white: picture([0; 3]),
        }
    }

    const GREY: Rgba<u8> = Rgba([10, 20, 30, 255]);
    const RED: Rgba<u8> = Rgba([200, 0, 0, 255]);
    const INVERTED: Rgba<u8> = Rgba([245, 235, 225, 255]);

    #[test]
    fn it_is_drawn_where_it_was() {
        let mut image = RgbaImage::from_pixel(4, 3, GREY);
        draw(&cursor(-9.0, 6.0), &mut image, Rect::new(-10, 5, 4, 3));
        for (x, y, pixel) in image.enumerate_pixels() {
            let expected = match (x, y) {
                (1, 1) => RED,
                (2, 1) => INVERTED,
                _ => GREY,
            };
            assert_eq!(*pixel, expected, "{x}, {y}");
        }
    }

    #[test]
    fn it_grows_with_the_density() {
        let mut image = RgbaImage::from_pixel(8, 6, GREY);
        draw(&cursor(1.0, 1.0), &mut image, Rect::new(0, 0, 4, 3));
        assert_eq!(*image.get_pixel(2, 2), RED);
        assert_eq!(*image.get_pixel(2, 3), RED);
        assert_eq!(*image.get_pixel(5, 3), INVERTED);
        assert_eq!(*image.get_pixel(1, 2), GREY);
        assert_eq!(*image.get_pixel(6, 2), GREY);
        assert_eq!(*image.get_pixel(2, 4), GREY);
    }

    #[test]
    fn what_is_outside_is_left_out() {
        let shown = Rect::new(0, 0, 2, 2);
        let mut image = RgbaImage::from_pixel(2, 2, GREY);
        draw(&cursor(-1.0, 0.0), &mut image, shown);
        assert_eq!(*image.get_pixel(0, 0), INVERTED);
        let mut image = RgbaImage::from_pixel(2, 2, GREY);
        for (x, y) in [(2.0, 0.0), (0.0, 2.0), (-2.0, 0.0), (0.0, -1.0)] {
            draw(&cursor(x, y), &mut image, shown);
        }
        assert!(image.pixels().all(|p| *p == GREY));
    }

    #[test]
    fn transparent_parts_stay_transparent() {
        let mut image = RgbaImage::new(2, 1);
        draw(&cursor(0.0, 0.0), &mut image, Rect::new(0, 0, 2, 1));
        assert!(image.pixels().all(|p| p[3] == 0));
    }
}
