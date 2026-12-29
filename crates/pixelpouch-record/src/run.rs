//! The recording itself: takes pictures at a steady pace until told to stop.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use image::{RgbaImage, imageops};
use pixelpouch_capture::{Rect, draw_cursor};
use pixelpouch_cursor::Cursor;

use crate::picture::to_nv12;
use crate::{Error, Result, Signals};

/// Pictures in a second.
pub const RATE: u32 = 30;

/// Where the pictures come from.
pub trait Screen {
    /// Updates `image`, which shows the recorded area without the mouse
    /// cursor. Returns whether it changed.
    fn update(&mut self, image: &mut RgbaImage) -> Result<bool>;
}

/// What makes a video of them.
pub trait Encoder {
    /// Hands over the next picture, in the format of [`to_nv12`], or `None` to
    /// have the last one again. It is shown from picture `number` on, counted at
    /// [`RATE`].
    fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()>;
}

/// Records until it is stopped. Returns how long the video is, and why it ended
/// if that was for another reason; fails if there is nothing in it.
pub fn run(
    screen: &mut impl Screen,
    encoder: &mut impl Encoder,
    mut cursor: impl FnMut() -> Option<Cursor>,
    area: Rect,
    (pixels, video): ((u32, u32), (u32, u32)),
    signals: &Signals,
) -> Result<(Duration, Option<Error>)> {
    let mut image = RgbaImage::new(pixels.0, pixels.1);
    let mut nv12 = Vec::new();
    let mut last_cursor = None;
    screen.update(&mut image)?;
    let started = Instant::now();
    let mut number = 0;
    let mut spent = Spent::default();
    loop {
        let result = (|| {
            let mut time = Instant::now();
            let mut lap = |spent: &mut Duration| {
                let now = Instant::now();
                *spent += now - std::mem::replace(&mut time, now);
            };
            let changed = number == 0 || screen.update(&mut image)?;
            lap(&mut spent.reading);
            let cursor = cursor();
            lap(&mut spent.cursor);
            let changed = changed || cursor != last_cursor;
            if changed {
                let below = cursor.as_ref().and_then(|c| draw(c, &mut image, area));
                to_nv12(&image, video.0, video.1, &mut nv12);
                if let Some((x, y, below)) = below {
                    imageops::replace(&mut image, &below, x.into(), y.into());
                }
            }
            last_cursor = cursor;
            lap(&mut spent.converting);
            encoder.write(changed.then_some(&nv12), number)?;
            lap(&mut spent.encoding);
            spent.pictures += 1;
            spent.changed += u32::from(changed);
            Ok(())
        })();
        match result {
            Ok(()) => {}
            Err(e) if number == 0 => return Err(e),
            Err(e) => {
                tracing::info!(?spent, "stopped recording early");
                return Ok((time_of(number), Some(e)));
            }
        }
        // Only now, so that the time shown isn't more than there is.
        signals.started.get_or_init(|| started);
        // Pictures there was no time for are left out: the one before is
        // shown for longer.
        number = (number + 1).max(number_at(started.elapsed()));
        while let wait = (started + time_of(number)).saturating_duration_since(Instant::now())
            && !wait.is_zero()
            && !signals.stop.load(Ordering::Relaxed)
        {
            std::thread::sleep(wait);
        }
        if signals.stop.load(Ordering::Relaxed) {
            tracing::info!(?spent, of = number, "stopped recording");
            return Ok((time_of(number), None));
        }
    }
}

/// Where the time went, for the log: there are 33 ms for each picture.
#[derive(Debug, Default)]
#[allow(dead_code)] // for `Debug`
struct Spent {
    pictures: u32,
    changed: u32,
    reading: Duration,
    cursor: Duration,
    converting: Duration,
    encoding: Duration,
}

/// When picture `number` is due.
pub fn time_of(number: u64) -> Duration {
    Duration::from_nanos(number * 1_000_000_000 / u64::from(RATE))
}

/// The picture that is shown at this time.
#[allow(clippy::cast_possible_truncation)] // 19 years
fn number_at(time: Duration) -> u64 {
    (time.as_micros() * u128::from(RATE) / 1_000_000) as u64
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

    /// Grey, and brighter with each change; fails after some.
    struct Fake {
        changes: Vec<bool>,
        asked: usize,
    }

    impl Screen for Fake {
        fn update(&mut self, image: &mut RgbaImage) -> Result<bool> {
            let changed = *self
                .changes
                .get(self.asked)
                .ok_or_else(|| Error::Recording("gone".to_owned()))?;
            self.asked += 1;
            if changed {
                let grey = u8::try_from(self.asked * 10).expect("few");
                image.fill(grey);
            }
            Ok(changed)
        }
    }

    #[derive(Default)]
    struct Written(Vec<(u64, Option<Vec<u8>>)>);

    impl Encoder for Written {
        fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()> {
            self.0.push((number, nv12.map(<[u8]>::to_vec)));
            Ok(())
        }
    }

    const AREA: Rect = Rect::new(100, 50, 8, 8);
    const SIZES: ((u32, u32), (u32, u32)) = ((8, 8), (8, 8));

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

    #[test]
    fn only_changes_are_converted() {
        let mut screen = Fake {
            changes: vec![true, false, true, false],
            asked: 0,
        };
        let mut written = Written::default();
        let signals = Signals::default();
        let (length, why) =
            run(&mut screen, &mut written, || None, AREA, SIZES, &signals).expect("run");
        let changed: Vec<bool> = written.0.iter().map(|(_, p)| p.is_some()).collect();
        assert_eq!(changed, [true, false, true, false]);
        assert!(written.0.is_sorted_by_key(|(n, _)| *n));
        assert!(length >= time_of(4));
        assert!(matches!(why, Some(Error::Recording(_))));
        assert!(signals.started.get().is_some());
    }

    #[test]
    fn the_cursor_moves_without_leaving_a_trace() {
        let mut screen = Fake {
            changes: vec![true, false, false, false],
            asked: 0,
        };
        let mut written = Written::default();
        let mut places = [Some(101.0), Some(103.0), None, None].into_iter();
        run(
            &mut screen,
            &mut written,
            || places.next().flatten().map(cursor),
            AREA,
            SIZES,
            &Signals::default(),
        )
        .expect("run");
        let bright = |i: usize| -> Option<Vec<usize>> {
            let picture = written.0[i].1.as_ref()?;
            Some((0..64).filter(|p| picture[*p] == 235).collect())
        };
        assert_eq!(bright(0), Some(vec![1]));
        assert_eq!(bright(1), Some(vec![3]));
        assert_eq!(bright(2), Some(vec![]));
        assert_eq!(bright(3), None);
    }

    #[test]
    fn it_stops_when_told() {
        let mut screen = Fake {
            changes: vec![true; 25],
            asked: 0,
        };
        let signals = Signals::default();
        signals.stop.store(true, Ordering::Relaxed);
        let mut written = Written::default();
        let (length, why) =
            run(&mut screen, &mut written, || None, AREA, SIZES, &signals).expect("run");
        assert_eq!(written.0.len(), 1);
        assert_eq!(length, time_of(1));
        assert!(why.is_none());
    }

    #[test]
    fn a_failure_at_the_start_is_one() {
        let mut screen = Fake {
            changes: vec![],
            asked: 0,
        };
        let signals = Signals::default();
        let result = run(
            &mut screen,
            &mut Written::default(),
            || None,
            AREA,
            SIZES,
            &signals,
        );
        assert!(result.is_err());
        assert!(signals.started.get().is_none());
    }

    #[test]
    fn a_cursor_outside_is_not_drawn() {
        let mut image = RgbaImage::from_pixel(8, 8, Rgba([1, 2, 3, 255]));
        let before = image.clone();
        assert!(draw(&cursor(300.0), &mut image, AREA).is_none());
        assert_eq!(image, before);
    }
}
