//! Which part of which monitor goes where in the video.

use pixelpouch_capture::{MonitorInfo, Rect};

use crate::picture::video_size;

/// How a video is put together.
#[derive(Debug, PartialEq)]
pub struct Layout {
    /// The size of the video.
    pub video: (u32, u32),
    pub parts: Vec<Part>,
}

/// The part of the video that shows one monitor.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    /// The monitor's id.
    pub monitor: u32,
    /// What it shows: left, top, width and height in desktop units, from the
    /// monitor's top left corner.
    pub shows: [f64; 4],
    /// Where it is in the video. All even.
    pub place: Rect,
}

/// Puts together a video of `area`. Where there is no monitor it has no part.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn layout(monitors: &[MonitorInfo], area: Rect) -> Layout {
    let pieces: Vec<_> = monitors
        .iter()
        .filter_map(|m| Some((m, m.bounds.intersection(&area)?)))
        .collect();
    // As sharp as the sharpest monitor.
    let (dx, dy) = pieces.iter().fold((0.0_f64, 0.0_f64), |(dx, dy), (m, _)| {
        let (x, y) = m.pixel_density();
        (dx.max(x), dy.max(y))
    });
    let pixels = |length: u32, density: f64| (f64::from(length) * density).round() as u32;
    let (width, height) = (pixels(area.width, dx), pixels(area.height, dy));
    let video = video_size(width, height);
    // Pixels of the video in a desktop unit. It isn't stretched to lose the
    // last row of an odd number.
    let (dx, dy) = if width > video.0 + 1 || height > video.1 + 1 {
        (
            f64::from(video.0) / f64::from(area.width),
            f64::from(video.1) / f64::from(area.height),
        )
    } else {
        (dx, dy)
    };
    let parts = pieces
        .into_iter()
        .filter_map(|(m, piece)| {
            let (left, width, x, w) =
                span((piece.x, piece.width), (area.x, m.bounds.x), dx, video.0)?;
            let (top, height, y, h) =
                span((piece.y, piece.height), (area.y, m.bounds.y), dy, video.1)?;
            Some(Part {
                monitor: m.id.0,
                shows: [x, y, w, h],
                place: Rect::new(left, top, width, height),
            })
        })
        .collect();
    Layout { video, parts }
}

/// Along one axis: where the piece goes in the video and how long it is there,
/// and the same on the monitor, in units. `None` if nothing is left of it.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn span(
    (start, length): (i32, u32),
    (area, monitor): (i32, i32),
    density: f64,
    video: u32,
) -> Option<(i32, u32, f64, f64)> {
    let from = f64::from(start) - f64::from(area);
    // Within the piece, but for what gets lost in calculating.
    let first = ((from * density - 0.01) * 0.5).ceil().max(0.0) as u32 * 2;
    let end = (((from + f64::from(length)) * density + 0.01) * 0.5).floor() as u32 * 2;
    let length = end.min(video).checked_sub(first).filter(|l| *l > 0)?;
    let at = f64::from(first) / density + f64::from(area) - f64::from(monitor);
    Some((
        i32::try_from(first).ok()?,
        length,
        at.max(0.0),
        f64::from(length) / density,
    ))
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // whole numbers
mod tests {
    use pixelpouch_capture::{MonitorId, Size};

    use super::*;

    fn monitor(id: u32, bounds: Rect, scale: u32) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(id),
            name: String::new(),
            bounds,
            pixel_size: Size::new(bounds.width * scale, bounds.height * scale),
            scale_factor: 1.0,
            is_primary: id == 1,
        }
    }

    #[test]
    fn a_retina_screen_is_recorded_sharply() {
        let monitors = [monitor(1, Rect::new(0, 0, 1512, 982), 2)];
        let made = layout(&monitors, Rect::new(11, 20, 301, 200));
        assert_eq!(made.video, (602, 400));
        assert_eq!(
            made.parts,
            [Part {
                monitor: 1,
                shows: [11.0, 20.0, 301.0, 200.0],
                place: Rect::new(0, 0, 602, 400),
            }]
        );
    }

    #[test]
    fn odd_sizes_lose_a_pixel_and_small_ones_get_an_edge() {
        let monitors = [monitor(1, Rect::new(0, 0, 1920, 1080), 1)];
        let made = layout(&monitors, Rect::new(5, 5, 641, 21));
        assert_eq!(made.video, (640, 128));
        assert_eq!(made.parts[0].shows, [5.0, 5.0, 640.0, 20.0]);
        assert_eq!(made.parts[0].place, Rect::new(0, 0, 640, 20));
    }

    #[test]
    fn a_large_screen_fills_the_smaller_video() {
        let monitors = [monitor(1, Rect::new(0, 0, 2560, 1440), 2)];
        for area in [Rect::new(0, 0, 2560, 1440), Rect::new(3, 0, 2557, 1431)] {
            let made = layout(&monitors, area);
            let (w, h) = made.video;
            assert!(w.max(h) <= 4096 && w % 2 == 0 && h % 2 == 0);
            assert_eq!(made.parts[0].place, Rect::new(0, 0, w, h));
            let [x, _, width, height] = made.parts[0].shows;
            assert!((x - f64::from(area.x)).abs() < 1e-6);
            assert!((width - f64::from(area.width)).abs() < 1e-6);
            assert!((height - f64::from(area.height)).abs() < 1e-6);
        }
    }

    #[test]
    fn two_monitors_make_one_video() {
        let monitors = [
            monitor(1, Rect::new(0, 0, 1000, 800), 2),
            monitor(2, Rect::new(-1001, 100, 1001, 600), 1),
            monitor(3, Rect::new(1000, 0, 500, 500), 1),
        ];
        let made = layout(&monitors, Rect::new(-101, 0, 301, 200));
        assert_eq!(made.video, (602, 400));
        assert_eq!(
            made.parts,
            [
                Part {
                    monitor: 1,
                    shows: [0.0, 0.0, 200.0, 200.0],
                    place: Rect::new(202, 0, 400, 400),
                },
                Part {
                    monitor: 2,
                    shows: [900.0, 0.0, 101.0, 100.0],
                    place: Rect::new(0, 200, 202, 200),
                },
            ]
        );
    }

    #[test]
    fn there_may_be_nothing_there() {
        let monitors = [monitor(1, Rect::new(0, 0, 100, 100), 1)];
        assert!(
            layout(&monitors, Rect::new(500, 0, 50, 50))
                .parts
                .is_empty()
        );
    }
}
