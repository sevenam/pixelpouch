//! Points and rectangles.

use std::ops::{Add, Mul, Sub};

/// A position, or the distance between two.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    /// The nearest whole pixel.
    #[must_use]
    pub fn round(self) -> Self {
        Self::new(self.x.round(), self.y.round())
    }

    #[must_use]
    pub fn length(self) -> f32 {
        self.x.hypot(self.y)
    }

    #[must_use]
    pub fn distance(self, other: Self) -> f32 {
        (self - other).length()
    }

    fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y
    }

    /// How far this is from the line between `a` and `b`.
    #[must_use]
    pub fn distance_to_segment(self, a: Self, b: Self) -> f32 {
        let along = b - a;
        let squared = along.dot(along);
        if squared <= f32::EPSILON {
            return self.distance(a);
        }
        let t = ((self - a).dot(along) / squared).clamp(0.0, 1.0);
        self.distance(a + along * t)
    }
}

impl Add for Point {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }
}

impl Sub for Point {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }
}

impl Mul<f32> for Point {
    type Output = Self;
    fn mul(self, by: f32) -> Self {
        Self::new(self.x * by, self.y * by)
    }
}

/// An upright rectangle; `min` is its top left corner.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub min: Point,
    pub max: Point,
}

impl Rect {
    /// The rectangle between two opposite corners, whichever they are.
    #[must_use]
    pub fn from_corners(a: Point, b: Point) -> Self {
        Self {
            min: Point::new(a.x.min(b.x), a.y.min(b.y)),
            max: Point::new(a.x.max(b.x), a.y.max(b.y)),
        }
    }

    #[must_use]
    pub fn width(&self) -> f32 {
        self.max.x - self.min.x
    }

    #[must_use]
    pub fn height(&self) -> f32 {
        self.max.y - self.min.y
    }

    #[must_use]
    pub fn center(&self) -> Point {
        (self.min + self.max) * 0.5
    }

    /// This, larger by `by` on every side. Shrinking it by more than there
    /// is leaves `max` before `min`, which contains nothing.
    #[must_use]
    pub fn expand(&self, by: f32) -> Self {
        let by = Point::new(by, by);
        Self {
            min: self.min - by,
            max: self.max + by,
        }
    }

    #[must_use]
    pub fn translate(&self, by: Point) -> Self {
        Self {
            min: self.min + by,
            max: self.max + by,
        }
    }

    /// What is in both; `None` if they don't even touch.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Option<Self> {
        self.meets(other).then(|| Self {
            min: Point::new(self.min.x.max(other.min.x), self.min.y.max(other.min.y)),
            max: Point::new(self.max.x.min(other.max.x), self.max.y.min(other.max.y)),
        })
    }

    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            min: Point::new(self.min.x.min(other.min.x), self.min.y.min(other.min.y)),
            max: Point::new(self.max.x.max(other.max.x), self.max.y.max(other.max.y)),
        }
    }

    #[must_use]
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.min.x && p.x <= self.max.x && p.y >= self.min.y && p.y <= self.max.y
    }

    #[must_use]
    pub fn contains_rect(&self, other: &Self) -> bool {
        self.contains(other.min) && self.contains(other.max)
    }

    /// Whether they share any point, if only on their edges.
    #[must_use]
    pub fn meets(&self, other: &Self) -> bool {
        self.min.x <= other.max.x
            && other.min.x <= self.max.x
            && self.min.y <= other.max.y
            && other.min.y <= self.max.y
    }

    /// Whether any of the line between `a` and `b` is in this.
    #[must_use]
    pub fn meets_segment(&self, a: Point, b: Point) -> bool {
        // Cuts the line down to the part between each pair of sides.
        let along = b - a;
        let (mut start, mut end) = (0.0_f32, 1.0_f32);
        for (from, step, min, max) in [
            (a.x, along.x, self.min.x, self.max.x),
            (a.y, along.y, self.min.y, self.max.y),
        ] {
            if step.abs() <= f32::EPSILON {
                if from < min || from > max {
                    return false;
                }
            } else {
                let (t1, t2) = ((min - from) / step, (max - from) / step);
                start = start.max(t1.min(t2));
                end = end.min(t1.max(t2));
            }
        }
        start <= end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn distance_to_a_segment_stops_at_its_ends() {
        let near = |q: Point| q.distance_to_segment(p(0.0, 0.0), p(10.0, 0.0));
        assert!((near(p(5.0, 3.0)) - 3.0).abs() < 1e-6);
        assert!((near(p(13.0, 4.0)) - 5.0).abs() < 1e-6);
        assert!((p(3.0, 4.0).distance_to_segment(p(0.0, 0.0), p(0.0, 0.0)) - 5.0).abs() < 1e-6);
    }

    #[test]
    fn segments_meet_rects_they_cross() {
        let r = Rect::from_corners(p(10.0, 10.0), p(20.0, 20.0));
        assert!(r.meets_segment(p(0.0, 15.0), p(30.0, 15.0)));
        assert!(r.meets_segment(p(12.0, 12.0), p(13.0, 13.0)));
        assert!(!r.meets_segment(p(0.0, 15.0), p(5.0, 15.0)));
        // Passes the corner; the bounds of the two overlap.
        assert!(!r.meets_segment(p(0.0, 18.0), p(18.0, 36.0)));
    }
}
