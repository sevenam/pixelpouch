//! Lines drawn by hand.

use std::sync::Arc;

use tiny_skia::{LineCap, LineJoin, Path, PathBuilder, Stroke};

use crate::geometry::{Point, Rect};

/// Positions are kept to this fraction of a pixel.
const STEPS: f32 = 10.0;
/// The curve is taken for straight lines of about this many pixels to find
/// what is near it.
const STEP: f32 = 3.0;

/// A line through the places the pointer was at, smoothed: it bends at each
/// of them, but goes only near those between its ends.
#[derive(Debug, Clone)]
pub struct Freehand {
    /// Never empty; just one is a dot. Shared, as it is copied for each step
    /// that can be undone.
    points: Arc<Vec<Point>>,
}

impl PartialEq for Freehand {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.points, &other.points) || self.points == other.points
    }
}

/// A part of the curve: it starts at the first point towards the second, and
/// ends at the third coming from there.
type Bend = [Point; 3];

impl Freehand {
    /// A dot, to be drawn on from.
    pub(crate) fn new(start: Point) -> Self {
        Self {
            points: Arc::new(vec![to_step(start)]),
        }
    }

    /// `None` if there are no points.
    pub(crate) fn from_points(points: Vec<Point>) -> Option<Self> {
        (!points.is_empty()).then(|| Self {
            points: Arc::new(points),
        })
    }

    /// Its points as `x,y`, with spaces between them. There can be many, and
    /// a list in JSON would take a line for each number.
    pub(crate) fn to_text(&self) -> String {
        let points: Vec<String> = self
            .points
            .iter()
            .map(|p| format!("{},{}", p.x, p.y))
            .collect();
        points.join(" ")
    }

    /// Reads [`Self::to_text`]'s output. `limit` is how large numbers can be.
    pub(crate) fn from_text(text: &str, limit: f32) -> Option<Self> {
        let number = |n: &str| n.parse().ok().filter(|n: &f32| n.abs() <= limit);
        let points = text.split_ascii_whitespace().map(|point| {
            let (x, y) = point.split_once(',')?;
            Some(Point::new(number(x)?, number(y)?))
        });
        Self::from_points(points.collect::<Option<_>>()?)
    }

    /// Where the pointer was, from one end to the other.
    #[must_use]
    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// Draws on to `p`. The last point only stays if it is at least `spacing`
    /// from the one before it, which evens out the unsteadiness of a hand
    /// and the steps a mouse moves in.
    pub(crate) fn draw_to(&mut self, p: Point, spacing: f32) {
        let p = to_step(p);
        let points = Arc::make_mut(&mut self.points);
        if let [.., before, last] = points.as_mut_slice()
            && before.distance(*last) < spacing
        {
            *last = p;
        } else if points.last() != Some(&p) {
            points.push(p);
        }
    }

    /// The area its points are in. The line reaches half its width further.
    #[must_use]
    pub fn frame(&self) -> Rect {
        let first = Rect::from_corners(self.points[0], self.points[0]);
        self.points.iter().fold(first, |area, p| Rect {
            min: Point::new(area.min.x.min(p.x), area.min.y.min(p.y)),
            max: Point::new(area.max.x.max(p.x), area.max.y.max(p.y)),
        })
    }

    pub(crate) fn translate(&mut self, by: Point) {
        for p in Arc::make_mut(&mut self.points) {
            *p = to_step(*p + by);
        }
    }

    /// Stretches it by this much in each direction, about `center`.
    pub(crate) fn scale(&mut self, center: Point, by: Point) {
        for p in Arc::make_mut(&mut self.points) {
            let from = *p - center;
            *p = to_step(center + Point::new(from.x * by.x, from.y * by.y));
        }
    }

    /// The curve, from one end to the other. Between its ends it goes
    /// through the middle between each two points.
    fn bends(&self) -> impl Iterator<Item = Bend> {
        let points = &self.points[..];
        let last = points.len() - 1;
        // With two points or one, it is straight.
        let straight = (last < 2).then(|| [points[0], points[0], points[last]]);
        let bends = (1..last).map(move |i| {
            let middle = |a: Point, b: Point| (a + b) * 0.5;
            let start = if i == 1 {
                points[0]
            } else {
                middle(points[i - 1], points[i])
            };
            let end = if i + 1 == last {
                points[last]
            } else {
                middle(points[i], points[i + 1])
            };
            [start, points[i], end]
        });
        straight.into_iter().chain(bends)
    }

    /// Straight lines that are nearly the curve.
    fn segments(&self) -> impl Iterator<Item = (Point, Point)> {
        self.bends().flat_map(|[a, b, c]| {
            let length = a.distance(b) + b.distance(c);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let count = (length / STEP).ceil().clamp(1.0, 64.0) as u8;
            let at = move |i: u8| {
                let t = f32::from(i) / f32::from(count);
                let (ab, bc) = (a + (b - a) * t, b + (c - b) * t);
                ab + (bc - ab) * t
            };
            (0..count).map(move |i| (at(i), at(i + 1)))
        })
    }

    /// Whether `p` is no more than `reach` away from it.
    pub(crate) fn is_near(&self, p: Point, reach: f32) -> bool {
        self.frame().expand(reach).contains(p)
            && self
                .segments()
                .any(|(a, b)| p.distance_to_segment(a, b) <= reach)
    }

    /// Whether any of it is in `area`.
    pub(crate) fn meets(&self, area: &Rect) -> bool {
        self.segments().any(|(a, b)| area.meets_segment(a, b))
    }

    /// The same, but quicker, and at times yes when it is only close.
    pub(crate) fn may_meet(&self, area: &Rect) -> bool {
        self.bends().any(|[a, b, c]| {
            // A curve stays between its ends and what it bends towards.
            let within = Rect::from_corners(a, c).union(&Rect::from_corners(b, b));
            within.meets(area)
        })
    }

    /// The outline of a line of this width along it, with round ends.
    /// It goes around the same way everywhere, so where it crosses itself it
    /// is filled just once.
    pub(crate) fn outline(&self, width: f32) -> Option<Path> {
        let start = self.points[0];
        if self.points.iter().all(|p| *p == start) {
            return PathBuilder::from_circle(start.x, start.y, width / 2.0);
        }
        let mut path = PathBuilder::new();
        path.move_to(start.x, start.y);
        for [_, b, c] in self.bends() {
            path.quad_to(b.x, b.y, c.x, c.y);
        }
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        path.finish()?.stroke(&stroke, 1.0)
    }
}

fn to_step(p: Point) -> Point {
    let p = (p * STEPS).round();
    // Dividing gives the number nearest to the decimal one, which is short
    // when written.
    Point::new(p.x / STEPS, p.y / STEPS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    fn line(points: &[(f32, f32)]) -> Freehand {
        Freehand::from_points(points.iter().map(|(x, y)| p(*x, *y)).collect()).expect("points")
    }

    #[test]
    fn small_moves_are_gathered() {
        let mut drawn = Freehand::new(p(0.0, 0.0));
        for x in 1..=20_u8 {
            drawn.draw_to(p(f32::from(x), f32::from(x % 2)), 4.0);
        }
        assert!(drawn.points().len() <= 6, "{:?}", drawn.points());
        // It still ends where the pointer is.
        assert_eq!(drawn.points().first(), Some(&p(0.0, 0.0)));
        assert_eq!(drawn.points().last(), Some(&p(20.0, 0.0)));
        let before = drawn.clone();
        drawn.draw_to(p(20.0, 0.0), 0.0);
        assert_eq!(drawn, before);
    }

    #[test]
    fn it_is_hit_along_the_curve() {
        let corner = line(&[(0.0, 0.0), (100.0, 0.0), (100.0, 100.0)]);
        assert!(corner.is_near(p(0.0, 2.0), 3.0) && corner.is_near(p(100.0, 100.0), 0.1));
        // It passes inside of the corner.
        assert!(corner.is_near(p(75.0, 25.0), 1.0) && !corner.is_near(p(100.0, 0.0), 20.0));
        let around = |x, y| Rect::from_corners(p(x, y), p(x, y)).expand(5.0);
        assert!(corner.meets(&around(75.0, 25.0)) && corner.may_meet(&around(75.0, 25.0)));
        assert!(!corner.meets(&around(20.0, 80.0)));
        let dot = line(&[(5.0, 5.0)]);
        assert!(dot.is_near(p(6.0, 5.0), 1.0) && !dot.is_near(p(8.0, 5.0), 1.0));
        assert!(dot.meets(&around(5.0, 5.0)) && dot.may_meet(&around(5.0, 5.0)));
    }
}
