//! Pictures for systems that show the screen without the mouse cursor, and in
//! RGB: draws the cursor and converts them.

use image::{RgbaImage, imageops};
use pixelpouch_capture::{Rect, draw_cursor};
use pixelpouch_cursor::Cursor;

use crate::Result;
use crate::picture::to_nv12;
use crate::run::Source;

/// Where the pictures come from.
pub trait Screen {
    /// Updates `image`, which shows the recorded area without the mouse
    /// cursor. Returns whether it changed.
    fn update(&mut self, image: &mut RgbaImage) -> Result<bool>;

    /// See [`Source::was_stopped`].
    fn was_stopped(&self) -> bool {
        false
    }
}

/// The pictures of a [`Screen`], with the cursor.
pub struct Painted<S, C> {
    screen: S,
    /// Gives the cursor as it is now.
    cursor: C,
    area: Rect,
    video: (u32, u32),
    image: RgbaImage,
    last_cursor: Option<Cursor>,
    nv12: Vec<u8>,
}

impl<S: Screen, C: FnMut() -> Option<Cursor>> Painted<S, C> {
    /// `screen` gives pictures of `pixels`, which show `area` of the desktop.
    pub fn new(screen: S, cursor: C, area: Rect, pixels: (u32, u32), video: (u32, u32)) -> Self {
        Self {
            screen,
            cursor,
            area,
            video,
            image: RgbaImage::new(pixels.0, pixels.1),
            last_cursor: None,
            nv12: Vec::new(),
        }
    }
}

impl<S: Screen, C: FnMut() -> Option<Cursor>> Source for Painted<S, C> {
    fn next(&mut self) -> Result<Option<&[u8]>> {
        let is_first = self.nv12.is_empty();
        let changed = self.screen.update(&mut self.image)?;
        let cursor = (self.cursor)();
        let changed = changed || is_first || cursor != self.last_cursor;
        if changed {
            let below = cursor
                .as_ref()
                .and_then(|c| draw(c, &mut self.image, self.area));
            to_nv12(&self.image, self.video.0, self.video.1, &mut self.nv12);
            if let Some((x, y, below)) = below {
                imageops::replace(&mut self.image, &below, x.into(), y.into());
            }
        }
        self.last_cursor = cursor;
        Ok(changed.then_some(&self.nv12))
    }

    fn was_stopped(&self) -> bool {
        self.screen.was_stopped()
    }
}

/// Draws the cursor, and returns what was there before and where.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn draw(cursor: &Cursor, image: &mut RgbaImage, area: Rect) -> Option<(u32, u32, RgbaImage)> {
    let (w, h) = image.dimensions();
    let dx = f64::from(w) / f64::from(area.width.max(1));
    let dy = f64::from(h) / f64::from(area.height.max(1));
    // With a pixel to spare for rounding.
    let edge = |at: f64, max: u32| at.clamp(0.0, f64::from(max)) as u32;
    let (x, y) = (cursor.x - f64::from(area.x), cursor.y - f64::from(area.y));
    let left = edge((x * dx).floor() - 1.0, w);
    let top = edge((y * dy).floor() - 1.0, h);
    let right = edge(((x + cursor.width) * dx).ceil() + 1.0, w);
    let bottom = edge(((y + cursor.height) * dy).ceil() + 1.0, h);
    if left >= right || top >= bottom {
        return None;
    }
    let below = imageops::crop_imm(image, left, top, right - left, bottom - top).to_image();
    draw_cursor(cursor, image, area);
    Some((left, top, below))
}

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage, Rgba};

    use super::*;

    /// Grey, and brighter with each change.
    struct Fake(Vec<bool>);

    impl Screen for Fake {
        fn update(&mut self, image: &mut RgbaImage) -> Result<bool> {
            let changed = self.0.remove(0);
            if changed {
                let brighter = image.as_raw()[0] + 10;
                image.fill(brighter);
            }
            Ok(changed)
        }
    }

    const AREA: Rect = Rect::new(100, 50, 8, 8);

    fn cursor(x: f64) -> Cursor {
        Cursor {
            x,
            y: 50.0,
            width: 1.0,
            height: 1.0,
            on_black: RgbImage::from_pixel(1, 1, Rgb([255; 3])),
            on_white: RgbImage::from_pixel(1, 1, Rgb([255; 3])),
        }
    }

    fn painted(changes: &[bool], cursors: [Option<f64>; 4]) -> impl Source {
        let mut cursors = cursors.into_iter();
        Painted::new(
            Fake(changes.to_vec()),
            move || cursors.next().flatten().map(cursor),
            AREA,
            (8, 8),
            (8, 8),
        )
    }

    #[test]
    fn only_changes_are_converted() {
        let mut painted = painted(&[false, false, true, false], [None; 4]);
        let mut changed = || painted.next().expect("picture").is_some();
        assert_eq!(
            [changed(), changed(), changed(), changed()],
            [true, false, true, false]
        );
    }

    #[test]
    fn the_cursor_moves_without_leaving_a_trace() {
        let mut painted = painted(
            &[true, false, false, false],
            [Some(101.0), Some(103.0), None, None],
        );
        let mut bright = || -> Option<Vec<usize>> {
            let picture = painted.next().expect("picture")?;
            Some((0..64).filter(|p| picture[*p] == 235).collect())
        };
        assert_eq!(bright(), Some(vec![1]));
        assert_eq!(bright(), Some(vec![3]));
        assert_eq!(bright(), Some(vec![]));
        assert_eq!(bright(), None);
    }

    #[test]
    fn a_cursor_outside_is_not_drawn() {
        let mut image = RgbaImage::from_pixel(8, 8, Rgba([1, 2, 3, 255]));
        let before = image.clone();
        assert!(draw(&cursor(300.0), &mut image, AREA).is_none());
        assert_eq!(image, before);
    }
}
