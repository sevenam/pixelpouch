//! The geometry of boxes and ellipses.

use tiny_skia::PathBuilder;

use crate::document::Look;
use crate::geometry::{Point, Rect};

/// How far the control points of a cubic curve are from its ends, as a part
/// of the radius, for it to look like a quarter of a circle.
const ROUND: f32 = 0.552_284_8;

/// A rectangle with rounded corners, or an ellipse if they are as large as
/// they can be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Round {
    pub rect: Rect,
    /// The size of the corners.
    radius: Point,
}

/// The edges of a box: of its line, and of its fill if it has one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Frame {
    /// Around all that is drawn.
    pub outer: Round,
    /// The inner edge of the line; nothing is in it if the line is wider
    /// than the box is.
    pub inner: Round,
    /// What is filled: up to the middle of the line.
    pub middle: Round,
}

impl Frame {
    /// The line covers whole pixels where `rect` and `width` are whole
    /// numbers, so it is sharp.
    pub fn new(rect: &Rect, width: f32, look: &Look) -> Self {
        let width = if look.outline { width } else { 0.0 };
        let before = (width / 2.0).floor();
        let after = width - before;
        let by = |d: f32| Point::new(d, d);
        let outer = Rect {
            min: rect.min - by(before),
            max: rect.max + by(after),
        };
        let inner = Rect {
            min: rect.min + by(after),
            max: rect.max - by(before),
        };
        let corner = look
            .corner
            .min(rect.width() / 2.0)
            .min(rect.height() / 2.0)
            .max(0.0);
        let round = |rect: Rect, larger: f32| Round {
            rect,
            radius: if look.ellipse {
                Point::new(rect.width() / 2.0, rect.height() / 2.0)
            } else if corner > 0.0 {
                by((corner + larger).max(0.0))
            } else {
                Point::default()
            },
        };
        Self {
            outer: round(outer, width / 2.0),
            inner: round(inner, -width / 2.0),
            middle: round(*rect, 0.0),
        }
    }
}

impl Round {
    /// Whether it has any inside.
    pub fn is_empty(&self) -> bool {
        self.rect.width() <= 0.0 || self.rect.height() <= 0.0
    }

    /// Whether they share any point.
    pub fn meets(&self, area: &Rect) -> bool {
        if !self.rect.meets(area) {
            return false;
        }
        let Point { x: rx, y: ry } = self.radius;
        if rx <= 0.0 || ry <= 0.0 {
            return true;
        }
        // How far `area` is beyond the centre of the nearest corner, if it
        // is all on the outer side of that.
        let beyond = |min: f32, max: f32, low: f32, high: f32| {
            if max < low {
                low - max
            } else {
                (min - high).max(0.0)
            }
        };
        let r = &self.rect;
        let x = beyond(area.min.x, area.max.x, r.min.x + rx, r.max.x - rx);
        let y = beyond(area.min.y, area.max.y, r.min.y + ry, r.max.y - ry);
        (x / rx).hypot(y / ry) <= 1.0
    }

    pub fn contains(&self, p: Point) -> bool {
        self.meets(&Rect { min: p, max: p })
    }

    /// Whether all of `area` is in it.
    pub fn contains_rect(&self, area: &Rect) -> bool {
        // It has no dents, so its corners will do.
        self.contains(area.min)
            && self.contains(area.max)
            && self.contains(Point::new(area.min.x, area.max.y))
            && self.contains(Point::new(area.max.x, area.min.y))
    }

    /// This, larger by `by` on every side.
    pub fn expand(&self, by: f32) -> Self {
        let grow = |r: f32| if r > 0.0 { (r + by).max(0.0) } else { 0.0 };
        Self {
            rect: self.rect.expand(by),
            radius: Point::new(grow(self.radius.x), grow(self.radius.y)),
        }
    }

    pub fn push(&self, path: &mut PathBuilder) {
        let Rect { min, max } = self.rect;
        let Point { x: rx, y: ry } = self.radius;
        if rx <= 0.0 || ry <= 0.0 {
            path.move_to(min.x, min.y);
            path.line_to(max.x, min.y);
            path.line_to(max.x, max.y);
            path.line_to(min.x, max.y);
            path.close();
            return;
        }
        // From a corner's outside to the control points of its curve.
        let (cx, cy) = (rx * (1.0 - ROUND), ry * (1.0 - ROUND));
        path.move_to(min.x + rx, min.y);
        path.line_to(max.x - rx, min.y);
        path.cubic_to(max.x - cx, min.y, max.x, min.y + cy, max.x, min.y + ry);
        path.line_to(max.x, max.y - ry);
        path.cubic_to(max.x, max.y - cy, max.x - cx, max.y, max.x - rx, max.y);
        path.line_to(min.x + rx, max.y);
        path.cubic_to(min.x + cx, max.y, min.x, max.y - cy, min.x, max.y - ry);
        path.line_to(min.x, min.y + ry);
        path.cubic_to(min.x, min.y + cy, min.x + cx, min.y, min.x + rx, min.y);
        path.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: f32, y: f32, w: f32, h: f32) -> Rect {
        let min = Point::new(x, y);
        Rect::from_corners(min, min + Point::new(w, h))
    }

    #[test]
    fn what_is_in_an_ellipse() {
        let look = Look {
            ellipse: true,
            ..Look::default()
        };
        let frame = Frame::new(&area(0.0, 0.0, 200.0, 100.0), 4.0, &look);
        assert!(frame.outer.contains(Point::new(100.0, 101.0)));
        assert!(frame.outer.contains(Point::new(160.0, 88.0)));
        assert!(!frame.outer.contains(Point::new(190.0, 90.0)));
        // At its corner, and through its middle.
        assert!(!frame.outer.meets(&area(180.0, 85.0, 40.0, 40.0)));
        assert!(frame.outer.meets(&area(90.0, -50.0, 20.0, 60.0)));
        assert!(frame.inner.contains_rect(&area(50.0, 25.0, 100.0, 50.0)));
        assert!(!frame.inner.contains_rect(&area(10.0, 10.0, 180.0, 80.0)));
    }

    #[test]
    fn corners_are_no_larger_than_the_box() {
        let look = Look {
            corner: 500.0,
            ..Look::default()
        };
        let frame = Frame::new(&area(0.0, 0.0, 60.0, 20.0), 4.0, &look);
        assert_eq!(frame.middle.radius, Point::new(10.0, 10.0));
        assert_eq!(frame.outer.radius, Point::new(12.0, 12.0));
        assert_eq!(frame.inner.radius, Point::new(8.0, 8.0));
    }
}
