//! Showing only a part of a screenshot, and choosing which.

use crate::geometry::{Point, Rect};

/// The smallest side a crop can be dragged to, in pixels.
const LEAST: f32 = 8.0;

/// The part of a screenshot that is shown, in whole pixels of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    /// As much of it as is on an image of this size. `None` if that is
    /// nothing or all of the image.
    #[must_use]
    pub fn on(self, width: u32, height: u32) -> Option<Self> {
        let crop = Self {
            width: self.width.min(width.saturating_sub(self.x)),
            height: self.height.min(height.saturating_sub(self.y)),
            ..self
        };
        let is_empty = crop.width == 0 || crop.height == 0;
        (!is_empty && (crop.width, crop.height) != (width, height)).then_some(crop)
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)] // images are far smaller
    pub fn rect(self) -> Rect {
        let min = Point::new(self.x as f32, self.y as f32);
        Rect {
            min,
            max: min + Point::new(self.width as f32, self.height as f32),
        }
    }

    /// The crop that shows `rect`, which is on the screenshot.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(crate) fn from_rect(rect: &Rect) -> Self {
        let [x, y, width, height] =
            [rect.min.x, rect.min.y, rect.width(), rect.height()].map(|n| n.round() as u32);
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// What a frame is taken hold of by: for each direction the side at its
/// start (-1) or end (1), or neither; all of it if both are 0.
pub(crate) type Grip = (i8, i8);

/// What pressing at `p` takes hold of, if it is in `frame` or no more than
/// `reach` beside it. The sides can be dragged anywhere, not only by the
/// handles.
pub(crate) fn grip_at(frame: &Rect, p: Point, reach: f32) -> Option<Grip> {
    if !frame.expand(reach).contains(p) {
        return None;
    }
    let side = |p: f32, min: f32, max: f32| {
        let (from_min, from_max) = ((p - min).abs(), (max - p).abs());
        if from_min.min(from_max) > reach {
            0
        } else if from_min < from_max {
            -1
        } else {
            1
        }
    };
    let (min, max) = (frame.min, frame.max);
    Some((side(p.x, min.x, max.x), side(p.y, min.y, max.y)))
}

/// `frame` after what it is held by was dragged by `by`. It stays in `area`,
/// and doesn't turn over.
pub(crate) fn drag(frame: &Rect, (h, v): Grip, by: Point, area: &Rect) -> Rect {
    if (h, v) == (0, 0) {
        let along = |by: f32, min: f32, max: f32, from: f32, to: f32| {
            by.round().min(to - max).max(from - min)
        };
        return frame.translate(Point::new(
            along(by.x, frame.min.x, frame.max.x, area.min.x, area.max.x),
            along(by.y, frame.min.y, frame.max.y, area.min.y, area.max.y),
        ));
    }
    let along = |side: i8, by: f32, min: f32, max: f32, from: f32, to: f32| match side {
        -1 => ((min + by).round().min(max - LEAST).max(from), max),
        1 => (min, (max + by).round().max(min + LEAST).min(to)),
        _ => (min, max),
    };
    let (left, right) = along(h, by.x, frame.min.x, frame.max.x, area.min.x, area.max.x);
    let (top, bottom) = along(v, by.y, frame.min.y, frame.max.y, area.min.y, area.max.y);
    Rect {
        min: Point::new(left, top),
        max: Point::new(right, bottom),
    }
}

/// A new frame in `area`, drawn from corner to corner.
pub(crate) fn draw(a: Point, b: Point, area: &Rect) -> Rect {
    let along = |a: f32, b: f32, from: f32, to: f32| {
        let [a, b] = [a, b].map(|n| n.round().max(from).min(to));
        let max = a.max(b).max(a.min(b) + LEAST).min(to);
        (a.min(b).min(max - LEAST).max(from), max)
    };
    let (left, right) = along(a.x, b.x, area.min.x, area.max.x);
    let (top, bottom) = along(a.y, b.y, area.min.y, area.max.y);
    Rect {
        min: Point::new(left, top),
        max: Point::new(right, bottom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect {
            min: Point::new(left, top),
            max: Point::new(right, bottom),
        }
    }

    const AREA: Rect = Rect {
        min: Point::new(0.0, 0.0),
        max: Point::new(300.0, 200.0),
    };

    #[test]
    fn only_what_is_on_the_image_counts() {
        let crop = Crop {
            x: 10,
            y: 20,
            width: 30,
            height: 40,
        };
        assert_eq!(crop.on(100, 100), Some(crop));
        assert_eq!(Crop::from_rect(&crop.rect()), crop);
        let less = Crop { width: 5, ..crop };
        assert_eq!(crop.on(15, 100), Some(less));
        assert_eq!(crop.on(10, 100), None);
        let all = Crop { x: 0, y: 0, ..crop };
        assert_eq!(all.on(30, 40), None);
        assert_eq!(all.on(20, 20), None);
        let far = Crop {
            x: u32::MAX,
            width: u32::MAX,
            ..crop
        };
        assert_eq!(far.on(100, 100), None);
    }

    #[test]
    fn a_frame_is_held_by_its_sides_or_whole() {
        let frame = rect(50.0, 50.0, 150.0, 100.0);
        let at = |x, y| grip_at(&frame, Point::new(x, y), 5.0);
        assert_eq!(at(48.0, 103.0), Some((-1, 1)));
        assert_eq!(at(152.0, 70.0), Some((1, 0)));
        assert_eq!(at(80.0, 52.0), Some((0, -1)));
        assert_eq!(at(80.0, 75.0), Some((0, 0)));
        assert_eq!(at(80.0, 110.0), None);
    }

    #[test]
    fn a_frame_stays_on_the_screenshot() {
        let frame = rect(50.0, 50.0, 150.0, 100.0);
        let by = |grip, x, y| drag(&frame, grip, Point::new(x, y), &AREA);
        assert_eq!(by((0, 0), 10.4, -5.0), rect(60.0, 45.0, 160.0, 95.0));
        assert_eq!(by((0, 0), 999.0, 999.0), rect(200.0, 150.0, 300.0, 200.0));
        assert_eq!(by((0, 0), -999.0, 0.0), rect(0.0, 50.0, 100.0, 100.0));
        assert_eq!(by((-1, 1), -999.0, 999.0), rect(0.0, 50.0, 150.0, 200.0));
        // Not past the opposite side.
        assert_eq!(by((1, 0), -999.0, 30.0), rect(50.0, 50.0, 58.0, 100.0));
        assert_eq!(by((0, -1), 0.0, 999.0), rect(50.0, 92.0, 150.0, 100.0));
    }

    #[test]
    fn a_frame_is_drawn_from_any_corner() {
        let drawn = |a: (f32, f32), b: (f32, f32), area: &Rect| {
            draw(Point::new(a.0, a.1), Point::new(b.0, b.1), area)
        };
        let expected = rect(20.0, 30.0, 100.0, 90.0);
        assert_eq!(drawn((100.0, 30.0), (20.2, 90.0), &AREA), expected);
        assert_eq!(drawn((-50.0, -50.0), (999.0, 999.0), &AREA), AREA);
        // Beside the screenshot, it still has some of it.
        let corner = rect(292.0, 192.0, 300.0, 200.0);
        assert_eq!(drawn((400.0, 400.0), (500.0, 500.0), &AREA), corner);
        let tiny = rect(0.0, 0.0, 3.0, 2.0);
        assert_eq!(drawn((1.0, 1.0), (2.0, 2.0), &tiny), tiny);
    }
}
