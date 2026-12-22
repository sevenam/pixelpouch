//! Draws annotations onto a screenshot.
//!
//! The image is drawn in tiles of [`TILE`] pixels, for the screen as well as
//! for flattening it, so what the editor shows at 100% is the flattened
//! image, pixel for pixel. A change only needs the tiles it touches, which
//! [`changed`] and [`Tiles::of`] find.

use image::RgbaImage;
use rayon::prelude::*;
use tiny_skia::{FillRule, Paint, Path, PathBuilder, PixmapMut, Transform};

use crate::document::{Color, Object, Shape};
use crate::geometry::{Point, Rect};

/// Side of a tile, in pixels.
pub const TILE: u32 = 256;

/// The outer and inner edge of a box's line. The line covers whole pixels
/// where `rect` and `width` are whole numbers, so it is sharp.
pub(crate) fn outline(rect: &Rect, width: f32) -> (Rect, Rect) {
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
    (outer, inner)
}

/// How long an arrow's head is, and how far it reaches to each side.
fn head_size(width: f32) -> (f32, f32) {
    (width * 3.5 + 4.0, width * 1.75 + 2.0)
}

/// How far an arrow reaches from the line between its ends.
pub(crate) fn arrow_reach(width: f32) -> f32 {
    head_size(width).1
}

/// The corners of an arrow, starting and ending at its tail; the middle
/// three are its head. `None` if it has no length.
fn arrow_corners(from: Point, to: Point, width: f32) -> Option<[Point; 7]> {
    let length = from.distance(to);
    if length < 0.5 {
        return None;
    }
    let along = (to - from) * (1.0 / length);
    let aside = Point::new(-along.y, along.x);
    let (head, reach) = head_size(width);
    // A short arrow is all head, and that gets smaller with it.
    let scale = (length / head).min(1.0);
    let (head, reach) = (head * scale, reach * scale);
    let half = (width / 2.0).min(reach);
    let neck = to - along * head;
    Some([
        from + aside * half,
        neck + aside * half,
        neck + aside * reach,
        to,
        neck - aside * reach,
        neck - aside * half,
        from - aside * half,
    ])
}

/// Whether `p` is in the head of an arrow.
pub(crate) fn in_arrow_head(p: Point, from: Point, to: Point, width: f32) -> bool {
    let Some([_, _, a, b, c, _, _]) = arrow_corners(from, to, width) else {
        return false;
    };
    let side = |a: Point, b: Point| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
    let sides = [side(a, b), side(b, c), side(c, a)];
    sides.iter().all(|s| *s >= 0.0) || sides.iter().all(|s| *s <= 0.0)
}

fn push_rect(path: &mut PathBuilder, r: &Rect) {
    path.move_to(r.min.x, r.min.y);
    path.line_to(r.max.x, r.min.y);
    path.line_to(r.max.x, r.max.y);
    path.line_to(r.min.x, r.max.y);
    path.close();
}

/// The area an object fills, by the even-odd rule.
fn path(object: &Object) -> Option<Path> {
    let mut path = PathBuilder::new();
    match &object.shape {
        Shape::Arrow { from, to } => {
            // One outline, so that a see-through arrow has no darker parts
            // where its line and head would overlap.
            let [tail, corners @ ..] = arrow_corners(*from, *to, object.style.width)?;
            path.move_to(tail.x, tail.y);
            for c in corners {
                path.line_to(c.x, c.y);
            }
            path.close();
        }
        Shape::Box { rect } => {
            let (outer, inner) = outline(rect, object.style.width);
            push_rect(&mut path, &outer);
            if inner.width() > 0.0 && inner.height() > 0.0 {
                push_rect(&mut path, &inner);
            }
        }
        Shape::Unknown => return None,
    }
    path.finish()
}

/// How an image is divided into tiles, numbered row by row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tiles {
    width: u32,
    height: u32,
}

/// A tile's place in the image, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    pub x: u32,
    pub y: u32,
    /// Less than [`TILE`] at the right edge of the image.
    pub width: u32,
    pub height: u32,
}

impl Tile {
    #[allow(clippy::cast_precision_loss)] // images are far smaller
    fn rect(&self) -> Rect {
        let min = Point::new(self.x as f32, self.y as f32);
        Rect {
            min,
            max: min + Point::new(self.width as f32, self.height as f32),
        }
    }
}

impl Tiles {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    fn columns(self) -> u32 {
        self.width.div_ceil(TILE)
    }

    /// How many there are.
    #[must_use]
    pub fn count(&self) -> usize {
        self.columns() as usize * self.height.div_ceil(TILE) as usize
    }

    /// Tile number `index`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // it is below `count`
    pub fn get(&self, index: usize) -> Tile {
        let index = index as u32;
        let x = index % self.columns() * TILE;
        let y = index / self.columns() * TILE;
        Tile {
            x,
            y,
            width: TILE.min(self.width - x),
            height: TILE.min(self.height - y),
        }
    }

    /// Those with any of `area` in them.
    pub fn within(&self, area: &Rect) -> impl Iterator<Item = usize> + use<> {
        // Negative and too large numbers end up at the edges.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let range = |min: f32, max: f32, size: u32| {
            let end = (max.max(0.0).ceil() as u32).min(size).div_ceil(TILE);
            min.max(0.0) as u32 / TILE..end
        };
        let columns = self.columns();
        let across = range(area.min.x, area.max.x, self.width);
        range(area.min.y, area.max.y, self.height)
            .flat_map(move |row| across.clone().map(move |c| (row * columns + c) as usize))
    }

    /// Those that `object` may be drawn in.
    pub fn of(&self, object: &Object) -> impl Iterator<Item = usize> {
        let area = object.bounds().map(|b| b.expand(1.0));
        area.into_iter()
            .flat_map(|area| self.within(&area))
            .filter(|&i| object.may_draw_in(&self.get(i).rect()))
    }
}

/// The objects to redraw to get from `before` to `after`, both as they were
/// and as they are now.
#[must_use]
pub fn changed<'a>(before: &'a [Object], after: &'a [Object]) -> Vec<&'a Object> {
    // Most changes are to a few objects next to each other in the order.
    let same = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let (before, after) = (&before[same..], &after[same..]);
    let same = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let before = &before[..before.len() - same];
    let after = &after[..after.len() - same];
    if before.len() == after.len() {
        before
            .iter()
            .zip(after)
            .filter(|(a, b)| a != b)
            .flat_map(|(a, b)| [a, b])
            .collect()
    } else {
        before.iter().chain(after).collect()
    }
}

struct Part<'a> {
    object: &'a Object,
    path: Path,
}

/// Objects ready to be drawn.
pub struct Scene<'a> {
    parts: Vec<Part<'a>>,
}

impl std::fmt::Debug for Scene<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scene")
            .field("parts", &self.parts.len())
            .finish()
    }
}

impl<'a> Scene<'a> {
    #[must_use]
    pub fn new(objects: &'a [Object]) -> Self {
        let parts = objects
            .iter()
            .filter_map(|object| path(object).map(|path| Part { object, path }))
            .collect();
        Self { parts }
    }

    /// Draws a tile of `base` with the objects on it into `out`, as
    /// premultiplied RGBA. `out` has room for exactly the tile.
    pub fn draw(&self, base: &RgbaImage, tile: Tile, out: &mut [u8]) {
        copy_premultiplied(base, tile, out);
        let area = tile.rect();
        let Some(mut pixels) = PixmapMut::from_bytes(out, tile.width, tile.height) else {
            debug_assert!(false, "a tile has pixels, and `out` has its size");
            return;
        };
        let place = Transform::from_translate(-area.min.x, -area.min.y);
        for part in &self.parts {
            if part.object.may_draw_in(&area) {
                let Color { r, g, b, a } = part.object.style.color;
                let mut paint = Paint::default();
                paint.set_color_rgba8(r, g, b, a);
                pixels.fill_path(&part.path, &paint, FillRule::EvenOdd, place, None);
            }
        }
    }
}

fn copy_premultiplied(base: &RgbaImage, tile: Tile, out: &mut [u8]) {
    let stride = base.width() as usize * 4;
    let row = tile.width as usize * 4;
    let start = tile.y as usize * stride + tile.x as usize * 4;
    let rows = base.as_raw()[start..].chunks(stride);
    for (from, to) in rows.zip(out.chunks_exact_mut(row)) {
        let from = &from[..row];
        to.copy_from_slice(from);
        if from.chunks_exact(4).any(|p| p[3] != u8::MAX) {
            for p in to.as_chunks_mut().0 {
                *p = premultiply(*p);
            }
        }
    }
}

fn premultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    let color = tiny_skia::ColorU8::from_rgba(r, g, b, a).premultiply();
    [color.red(), color.green(), color.blue(), color.alpha()]
}

fn demultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    tiny_skia::PremultipliedColorU8::from_rgba(r, g, b, a).map_or([0; 4], |color| {
        let color = color.demultiply();
        [color.red(), color.green(), color.blue(), color.alpha()]
    })
}

/// Half as large a copy of a premultiplied RGBA image, `width` pixels wide,
/// for showing it zoomed out. An odd last row or column is doubled.
#[must_use]
pub fn halve(pixels: &[u8], width: u32) -> Vec<u8> {
    let stride = width as usize * 4;
    let mut out = Vec::with_capacity(pixels.len() / 4 + stride);
    for rows in pixels.chunks(stride * 2) {
        let (top, bottom) = rows.split_at(stride);
        let bottom = if bottom.is_empty() { top } else { bottom };
        for (t, b) in top.chunks(8).zip(bottom.chunks(8)) {
            for c in 0..4 {
                let right = if t.len() == 8 { c + 4 } else { c };
                let sum = [t[c], t[right], b[c], b[right]].map(u16::from);
                #[allow(clippy::cast_possible_truncation)] // the mean of bytes
                out.push(((sum.iter().sum::<u16>() + 2) / 4) as u8);
            }
        }
    }
    out
}

/// Draws the objects into `image` for good.
pub fn flatten(image: &mut RgbaImage, objects: &[Object]) {
    let tiles = Tiles::new(image.width(), image.height());
    let mut touched: Vec<usize> = objects.iter().flat_map(|o| tiles.of(o)).collect();
    touched.sort_unstable();
    touched.dedup();
    let scene = Scene::new(objects);
    let base = &*image;
    let drawn: Vec<(Tile, Vec<u8>)> = touched
        .into_par_iter()
        .map(|i| {
            let tile = tiles.get(i);
            let mut out = vec![0; tile.width as usize * tile.height as usize * 4];
            scene.draw(base, tile, &mut out);
            (tile, out)
        })
        .collect();
    let stride = image.width() as usize * 4;
    for (tile, pixels) in drawn {
        let row = tile.width as usize * 4;
        for (y, from) in pixels.chunks_exact(row).enumerate() {
            let start = (tile.y as usize + y) * stride + tile.x as usize * 4;
            let to = &mut image.as_flat_samples_mut().samples[start..start + row];
            for (from, to) in from.as_chunks().0.iter().zip(to.as_chunks_mut().0) {
                if from[3] == u8::MAX {
                    *to = *from;
                } else if *from != premultiply(*to) {
                    // Others stay exactly as they were.
                    *to = demultiply(*from);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;
    use crate::document::Style;

    const RED: Rgba<u8> = Rgba([0xe5, 0x34, 0x3d, 0xff]);

    fn style(width: f32) -> Style {
        Style {
            width,
            ..Style::for_size(100, 100)
        }
    }

    fn boxed(x: f32, y: f32, w: f32, h: f32, width: f32) -> Object {
        let min = Point::new(x, y);
        let rect = Rect::from_corners(min, min + Point::new(w, h));
        Object::new(Shape::Box { rect }, style(width))
    }

    fn arrow(from: (f32, f32), to: (f32, f32)) -> Object {
        let shape = Shape::Arrow {
            from: Point::new(from.0, from.1),
            to: Point::new(to.0, to.1),
        };
        Object::new(shape, style(5.0))
    }

    fn byte(n: u32) -> u8 {
        u8::try_from(n % 256).expect("small")
    }

    fn noise(width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            let n = x.wrapping_mul(31).wrapping_add(y.wrapping_mul(17)) % 251;
            Rgba([byte(n), byte(x), 9, 255])
        })
    }

    #[test]
    fn box_lines_cover_whole_pixels() {
        for width in [1.0, 2.0, 3.0, 4.0, 5.0] {
            let base = noise(300, 300);
            let mut image = base.clone();
            // Across the edge between tiles.
            flatten(&mut image, &[boxed(200.0, 200.0, 80.0, 70.0, width)]);
            let mut red = 0;
            for (x, y, p) in image.enumerate_pixels() {
                if *p == RED {
                    red += 1;
                } else {
                    assert_eq!(p, base.get_pixel(x, y), "{x},{y} at width {width}");
                }
            }
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let w = width as u32;
            assert_eq!(red, (80 + w) * (70 + w) - (80 - w) * (70 - w));
        }
    }

    #[test]
    fn redrawing_what_changed_gives_the_flattened_image() {
        let base = noise(1000, 700);
        let steps: Vec<Vec<Object>> = {
            let (a, b, c) = (
                boxed(30.0, 30.0, 900.0, 600.0, 6.0),
                arrow((900.0, 20.0), (100.0, 650.0)),
                boxed(250.0, 250.0, 12.0, 12.0, 3.0),
            );
            let mut moved = b.clone();
            moved.translate(Point::new(7.0, -13.0));
            vec![
                vec![a.clone()],
                vec![a.clone(), b.clone()],
                vec![a.clone(), b.clone(), c.clone()],
                vec![a.clone(), moved.clone(), c.clone()],
                vec![c.clone(), moved.clone(), a.clone()],
                vec![c, a],
                vec![],
            ]
        };
        let tiles = Tiles::new(1000, 700);
        let mut shown = base.clone();
        let mut before: Vec<Object> = Vec::new();
        for (n, after) in steps.into_iter().enumerate() {
            let scene = Scene::new(&after);
            for i in changed(&before, &after).iter().flat_map(|o| tiles.of(o)) {
                let tile = tiles.get(i);
                let mut out = vec![0; (tile.width * tile.height * 4) as usize];
                scene.draw(&base, tile, &mut out);
                let out = RgbaImage::from_raw(tile.width, tile.height, out).expect("size");
                image::imageops::replace(&mut shown, &out, tile.x.into(), tile.y.into());
            }
            let mut flat = base.clone();
            flatten(&mut flat, &after);
            assert!(shown == flat, "step {n}");
            before = after;
        }
        assert!(shown == base);
    }

    #[test]
    fn see_through_images_stay_as_they_are_elsewhere() {
        let base = RgbaImage::from_fn(64, 64, |x, y| Rgba([200, 3, byte(y * 4), byte(x * 4)]));
        let mut image = base.clone();
        flatten(&mut image, &[boxed(20.0, 20.0, 20.0, 20.0, 2.0)]);
        assert_eq!(*image.get_pixel(20, 30), RED);
        assert_eq!(image.get_pixel(5, 5), base.get_pixel(5, 5));
        assert_eq!(image.get_pixel(30, 30), base.get_pixel(30, 30));
    }

    #[test]
    fn a_box_leaves_the_tiles_inside_it_alone() {
        let tiles = Tiles::new(3840, 2160);
        assert_eq!(tiles.count(), 15 * 9);
        let big = boxed(10.0, 10.0, 3800.0, 2100.0, 4.0);
        assert_eq!(tiles.of(&big).count(), 2 * 15 + 2 * 7);
        // Outside the image there is nothing to draw.
        assert_eq!(tiles.of(&boxed(-90.0, 5.0, 40.0, 40.0, 4.0)).count(), 0);
        assert_eq!(tiles.of(&boxed(9e5, 9e5, 40.0, 40.0, 4.0)).count(), 0);
    }

    #[test]
    fn halving_takes_the_mean() {
        let px = |v: u8| [v, v, v, 255];
        let image = [px(0), px(10), px(7), px(20), px(30), px(9)].concat();
        assert_eq!(halve(&image, 3), [px(15), px(8)].concat());
        assert_eq!(halve(&px(3), 1), px(3));
    }

    #[test]
    fn only_what_changed_is_redrawn() {
        let all: Vec<Object> = (0..5_u8)
            .map(|i| boxed(f32::from(i) * 10.0, 0.0, 5.0, 5.0, 1.0))
            .collect();
        assert!(changed(&all, &all).is_empty());
        let mut less = all.clone();
        less.remove(2);
        assert_eq!(changed(&all, &less), [&all[2]]);
        assert_eq!(changed(&less, &all), [&all[2]]);
        let mut moved = all.clone();
        moved[0].translate(Point::new(1.0, 0.0));
        moved[4].translate(Point::new(1.0, 0.0));
        assert_eq!(
            changed(&all, &moved),
            [&all[0], &moved[0], &all[4], &moved[4]]
        );
    }
}
