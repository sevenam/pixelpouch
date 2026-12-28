//! Draws annotations onto a screenshot.
//!
//! The image is drawn in tiles of [`TILE`] pixels, for the screen as well as
//! for flattening it, so what the editor shows at 100% is the flattened
//! image, pixel for pixel. A change only needs the tiles it touches, which
//! [`changed`] and [`Tiles::of`] find.

use image::RgbaImage;
use rayon::prelude::*;
use tiny_skia::{FillRule, Paint, Path, PathBuilder, PixmapMut, PixmapPaint, Transform};

use crate::crop::Crop;
use crate::document::{Color, Document, Ends, Head, Look, Object, Shape, Style};
use crate::frame::Frame;
use crate::geometry::{Point, Rect};
use crate::text::Text;

/// Side of a tile, in pixels.
pub const TILE: u32 = 256;

/// How long an arrow's head is, and how far it reaches to each side. An open
/// one is wider, or its lines would run into that of the arrow.
fn head_size(width: f32, head: Head) -> (f32, f32) {
    let reach = match head {
        Head::Filled => width * 1.75 + 2.0,
        Head::Open => width * 2.75 + 3.0,
    };
    (width * 3.5 + 4.0, reach)
}

/// How far an arrow reaches from the line between its ends.
pub(crate) fn arrow_reach(width: f32, ends: Ends) -> f32 {
    head_size(width, ends.head).1
}

/// An arrow, measured for drawing.
struct Arrow {
    from: Point,
    to: Point,
    /// One pixel from its tail towards its tip, and across that.
    along: Point,
    aside: Point,
    /// Half the width of its line.
    half: f32,
    /// How long its heads are, and how far they reach to each side.
    head: f32,
    reach: f32,
    /// How much smaller they are than they would be on a longer arrow.
    scale: f32,
}

impl Arrow {
    /// `None` if it has no length.
    fn new(from: Point, to: Point, width: f32, ends: Ends) -> Option<Self> {
        let length = from.distance(to);
        if length < 0.5 {
            return None;
        }
        let along = (to - from) * (1.0 / length);
        let (head, reach) = head_size(width, ends.head);
        // A short arrow is all head, and that gets smaller with it.
        let room = if ends.double { length / 2.0 } else { length };
        let scale = (room / head).min(1.0);
        Some(Self {
            from,
            to,
            along,
            aside: Point::new(-along.y, along.x),
            half: (width / 2.0).min(reach * scale),
            head: head * scale,
            reach: reach * scale,
            scale,
        })
    }

    /// The tips it has, each with the direction it points in.
    fn tips(&self, ends: Ends) -> impl Iterator<Item = (Point, Point)> {
        let tail = ends.double.then_some((self.from, self.along * -1.0));
        std::iter::once((self.to, self.along)).chain(tail)
    }

    /// The corners of the triangle a head fills or spans.
    fn triangle(&self, (tip, out): (Point, Point)) -> [Point; 3] {
        let neck = tip - out * self.head;
        let aside = Point::new(-out.y, out.x) * self.reach;
        [neck + aside, tip, neck - aside]
    }

    /// The corners of an open head: two lines of this width that meet in
    /// the tip.
    fn chevron(&self, tip: (Point, Point), width: f32) -> [Point; 6] {
        let [left, point, right] = self.triangle(tip);
        let side = self.head.hypot(self.reach);
        let (sin, cos) = (self.reach / side, self.head / side);
        let (_, out) = tip;
        let aside = Point::new(-out.y, out.x);
        // From the outer edge of a line to its inner one.
        let inner = |sign: f32| (aside * (-cos * sign) - out * sin) * width;
        [
            left,
            point,
            right,
            right + inner(-1.0),
            point - out * (width / sin),
            left + inner(1.0),
        ]
    }

    /// The corners of its line, which ends where its sides meet those of
    /// the heads.
    fn line(&self, ends: Ends) -> [Point; 4] {
        let inset = self.along * (self.half * self.head / self.reach);
        let end = self.to - inset;
        let start = if ends.double {
            self.from + inset
        } else {
            self.from
        };
        let aside = self.aside * self.half;
        // The same way around as the heads.
        [start + aside, end + aside, end - aside, start - aside]
    }
}

/// Whether `p` is in a head of an arrow, or between the lines of an open one.
pub(crate) fn in_arrow_head(p: Point, from: Point, to: Point, width: f32, ends: Ends) -> bool {
    let Some(arrow) = Arrow::new(from, to, width, ends) else {
        return false;
    };
    arrow.tips(ends).any(|tip| {
        let [a, b, c] = arrow.triangle(tip);
        let side = |a: Point, b: Point| (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        let sides = [side(a, b), side(b, c), side(c, a)];
        sides.iter().all(|s| *s >= 0.0) || sides.iter().all(|s| *s <= 0.0)
    })
}

fn push_polygon(path: &mut PathBuilder, corners: &[Point]) {
    let [first, others @ ..] = corners else {
        return;
    };
    path.move_to(first.x, first.y);
    for c in others {
        path.line_to(c.x, c.y);
    }
    path.close();
}

/// Something to do to the pixels of a tile.
enum Layer {
    /// Fill an area with a colour.
    Fill(Path, FillRule, Color),
    /// Show the coloured glyphs of a text, this opaque.
    Pictures(Text, f32),
    /// Show the screenshot in squares of this size, in this area.
    Pixelate(Rect, f32),
}

/// What it takes to draw an object, in order.
fn layers(object: &Object) -> Vec<Layer> {
    let mut path = PathBuilder::new();
    let Style { color, width } = object.style;
    match &object.shape {
        Shape::Arrow { from, to, ends } => {
            let Some(arrow) = Arrow::new(*from, *to, width, *ends) else {
                return Vec::new();
            };
            // All one path, whose parts go around the same way, so that a
            // see-through arrow isn't darker where they overlap.
            push_polygon(&mut path, &arrow.line(*ends));
            for tip in arrow.tips(*ends) {
                match ends.head {
                    Head::Filled => push_polygon(&mut path, &arrow.triangle(tip)),
                    Head::Open => {
                        push_polygon(&mut path, &arrow.chevron(tip, width * arrow.scale));
                    }
                }
            }
            let path = path.finish();
            path.map(|path| Layer::Fill(path, FillRule::Winding, color))
                .into_iter()
                .collect()
        }
        Shape::Box { rect, look } => {
            let frame = Frame::new(rect, width, look);
            let fill = look.fill.filter(|_| !frame.middle.is_empty());
            let fill = fill.and_then(|color| {
                let mut path = PathBuilder::new();
                frame.middle.push(&mut path);
                Some(Layer::Fill(path.finish()?, FillRule::Winding, color))
            });
            let line = look.outline.then(|| {
                frame.outer.push(&mut path);
                if !frame.inner.is_empty() {
                    frame.inner.push(&mut path);
                }
                Some(Layer::Fill(path.finish()?, FillRule::EvenOdd, color))
            });
            fill.into_iter().chain(line.flatten()).collect()
        }
        Shape::Pixelate { rect, block } => vec![Layer::Pixelate(*rect, *block)],
        Shape::Text(text) => text_layers(text, color),
        Shape::Freehand(line) => line
            .outline(width)
            .map(|path| Layer::Fill(path, FillRule::Winding, color))
            .into_iter()
            .collect(),
        Shape::Unknown => Vec::new(),
    }
}

fn text_layers(text: &Text, color: Color) -> Vec<Layer> {
    let (laid, look) = (text.laid(), text.look());
    let background = look.background.and_then(|color| {
        let corners = Look {
            outline: false,
            corner: look.corner(),
            ..Look::default()
        };
        let mut path = PathBuilder::new();
        Frame::new(&text.frame(), 0.0, &corners)
            .middle
            .push(&mut path);
        Some(Layer::Fill(path.finish()?, FillRule::Winding, color))
    });
    let place = Transform::from_translate(text.at().x, text.at().y);
    let fill = |path: &Option<Path>, color| {
        let path = path.clone()?.transform(place)?;
        Some(Layer::Fill(path, FillRule::Winding, color))
    };
    let outline = look.outline.and_then(|color| fill(&laid.outline, color));
    let pictures = (!laid.pictures.is_empty())
        .then(|| Layer::Pictures(text.clone(), f32::from(color.a) / 255.0));
    [background, outline, fill(&laid.letters, color), pictures]
        .into_iter()
        .flatten()
        .collect()
}

/// Replaces what is in `area` of a tile by `base` in squares of `block`
/// pixels, each the mean of what is there. The squares are the same wherever
/// `area` starts, so they don't flicker while it is moved.
fn pixelate(base: &RgbaImage, tile: Tile, area: &Rect, block: f32, out: &mut [u8]) {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pixel =
        |n: f32, start: u32, size: u32| (n.round().max(0.0) as u32).clamp(start, start + size);
    let (left, right) = (
        pixel(area.min.x, tile.x, tile.width),
        pixel(area.max.x, tile.x, tile.width),
    );
    let (top, bottom) = (
        pixel(area.min.y, tile.y, tile.height),
        pixel(area.max.y, tile.y, tile.height),
    );
    let block = pixel(block, 1, u32::MAX - 1);
    if left == right || top == bottom {
        return;
    }
    let row = tile.width as usize * 4;
    for by in top / block..bottom.div_ceil(block) {
        for bx in left / block..right.div_ceil(block) {
            let mean = mean(base, bx * block, by * block, block);
            let from = (left.max(bx * block) - tile.x) as usize * 4;
            let to = (right.min((bx + 1) * block) - tile.x) as usize * 4;
            for y in top.max(by * block)..bottom.min((by + 1) * block) {
                let start = (y - tile.y) as usize * row;
                for p in out[start + from..start + to].as_chunks_mut().0 {
                    *p = mean;
                }
            }
        }
    }
}

/// The mean of a square of an image, premultiplied.
fn mean(image: &RgbaImage, x: u32, y: u32, side: u32) -> [u8; 4] {
    let right = (x + side).min(image.width()) as usize * 4;
    let stride = image.width() as usize * 4;
    let mut sum = [0_u64; 4];
    let mut count = 0;
    for y in y..(y + side).min(image.height()) {
        let start = y as usize * stride;
        for p in image.as_raw()[start + x as usize * 4..start + right]
            .as_chunks::<4>()
            .0
        {
            let alpha = u64::from(p[3]);
            for (sum, c) in sum.iter_mut().zip([p[0], p[1], p[2], u8::MAX]) {
                *sum += u64::from(c) * alpha;
            }
            count += 1;
        }
    }
    let whole = (count * u64::from(u8::MAX)).max(1);
    #[allow(clippy::cast_possible_truncation)] // the mean of bytes
    sum.map(|s| ((s + whole / 2) / whole) as u8)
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
    layers: Vec<Layer>,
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
            .map(|object| Part {
                object,
                layers: layers(object),
            })
            .collect();
        Self { parts }
    }

    /// Draws a tile of `base` with the objects on it into `out`, as
    /// premultiplied RGBA. `out` has room for exactly the tile.
    pub fn draw(&self, base: &RgbaImage, tile: Tile, out: &mut [u8]) {
        copy_premultiplied(base, tile, out);
        let area = tile.rect();
        let place = Transform::from_translate(-area.min.x, -area.min.y);
        let parts = self.parts.iter().filter(|p| p.object.may_draw_in(&area));
        for layer in parts.flat_map(|p| &p.layers) {
            match layer {
                Layer::Fill(path, rule, Color { r, g, b, a }) => {
                    let mut paint = Paint::default();
                    paint.set_color_rgba8(*r, *g, *b, *a);
                    if let Some(mut pixels) = PixmapMut::from_bytes(out, tile.width, tile.height) {
                        pixels.fill_path(path, &paint, *rule, place, None);
                    }
                }
                Layer::Pictures(text, opacity) => {
                    let Some(mut pixels) = PixmapMut::from_bytes(out, tile.width, tile.height)
                    else {
                        continue;
                    };
                    let paint = PixmapPaint {
                        opacity: *opacity,
                        ..PixmapPaint::default()
                    };
                    let place = place.pre_translate(text.at().x, text.at().y);
                    for p in &text.laid().pictures {
                        pixels.draw_pixmap(p.x, p.y, p.pixels.as_ref(), &paint, place, None);
                    }
                }
                Layer::Pixelate(area, block) => pixelate(base, tile, area, *block, out),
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

pub(crate) fn premultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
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

/// Makes `image`, a screenshot, look as `document` says: draws the objects
/// into it for good, and cuts off what isn't in the crop.
pub fn flatten(image: &mut RgbaImage, document: &Document) {
    let crop = document.crop;
    let crop = crop.and_then(|c| c.on(image.width(), image.height()));
    draw_onto(image, &document.objects, crop);
    if let Some(Crop {
        x,
        y,
        width,
        height,
    }) = crop
    {
        *image = image::imageops::crop_imm(image, x, y, width, height).to_image();
    }
}

/// Draws the objects into `image`, or only the part of them in `crop`.
fn draw_onto(image: &mut RgbaImage, objects: &[Object], crop: Option<Crop>) {
    let tiles = Tiles::new(image.width(), image.height());
    let mut touched: Vec<usize> = objects.iter().flat_map(|o| tiles.of(o)).collect();
    if let Some(crop) = crop {
        let shown: Vec<usize> = tiles.within(&crop.rect()).collect();
        touched.retain(|i| shown.contains(i));
    }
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
    use crate::document::Look;
    use crate::freehand::Freehand;
    use crate::text::Lettering;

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
        let look = Look::default();
        Object::new(Shape::Box { rect, look }, style(width))
    }

    fn arrow(from: (f32, f32), to: (f32, f32)) -> Object {
        let shape = Shape::Arrow {
            from: Point::new(from.0, from.1),
            to: Point::new(to.0, to.1),
            ends: Ends::default(),
        };
        Object::new(shape, style(5.0))
    }

    /// Black arrows on white, half see-through.
    fn drawn(from: (f32, f32), to: (f32, f32), ends: Ends) -> RgbaImage {
        let mut object = arrow(from, to);
        if let Shape::Arrow { ends: e, .. } = &mut object.shape {
            *e = ends;
        }
        drawn_black(object)
    }

    /// An object on white, black and half see-through.
    fn drawn_black(mut object: Object) -> RgbaImage {
        object.style.color = Color {
            r: 0,
            g: 0,
            b: 0,
            a: 0x80,
        };
        let mut image = RgbaImage::from_pixel(200, 200, Rgba([255; 4]));
        draw_onto(&mut image, &[object.clone()], None);
        // Nothing is drawn outside of what is redrawn when it changes.
        let bounds = object.bounds().expect("bounds").expand(1.0);
        for (x, y, p) in image.enumerate_pixels() {
            let [x, y] = [x, y].map(|n| f32::from(byte(n)));
            assert!(p.0 == [255; 4] || bounds.contains(Point::new(x, y)));
        }
        image
    }

    #[test]
    fn arrows_are_evenly_see_through() {
        for head in [Head::Filled, Head::Open] {
            for double in [false, true] {
                for to in [(160.0, 100.0), (150.0, 170.0), (30.0, 60.0), (108.0, 100.0)] {
                    let image = drawn((100.0, 100.0), to, Ends { head, double });
                    let darkest = image.pixels().map(|p| p.0[0]).min();
                    assert!(darkest >= Some(127), "{head:?} {double} {to:?}");
                    // The short one is too small to cover any pixel fully.
                    assert!(darkest == Some(127) || to == (108.0, 100.0));
                }
            }
        }
    }

    #[test]
    fn a_crop_cuts_the_whole_image_with_all_on_it() {
        let base = RgbaImage::from_fn(700, 600, |x, y| Rgba([byte(x / 3), byte(y / 3), 7, 255]));
        let mut document = Document::default();
        document.objects = vec![
            boxed(50.0, 50.0, 500.0, 400.0, 5.0),
            arrow((10.0, 10.0), (690.0, 590.0)),
        ];
        let mut whole = base.clone();
        flatten(&mut whole, &document);
        assert_eq!(whole.dimensions(), (700, 600));
        for (x, y, width, height) in [(40, 30, 300, 280), (300, 290, 400, 310), (600, 0, 9, 9)] {
            document.crop = Some(Crop {
                x,
                y,
                width,
                height,
            });
            let mut image = base.clone();
            flatten(&mut image, &document);
            let expected = image::imageops::crop_imm(&whole, x, y, width, height).to_image();
            assert!(image == expected, "{x} {y}");
        }
    }

    fn freehand(points: &str, width: f32) -> Object {
        let line = Freehand::from_text(points, 1e4).expect("points");
        Object::new(Shape::Freehand(line), style(width))
    }

    #[test]
    fn freehand_lines_are_evenly_see_through() {
        // Across itself both ways, back on itself, and turning on the spot.
        for points in [
            "20,20 180,180 180,20 20,180",
            "20,100 180,100 100,100 100,20 100,180 60,60",
            "100,100 103,101 101,104 99,101 102,99 100,103",
            "50,50 60,55",
            "100,100",
        ] {
            for width in [3.0, 12.0, 40.0] {
                let image = drawn_black(freehand(points, width));
                let darkest = image.pixels().map(|p| p.0[0]).min();
                assert_eq!(darkest, Some(127), "{points} at width {width}");
            }
        }
    }

    #[test]
    fn a_dot_is_round() {
        let image = drawn_black(freehand("100,100", 20.0));
        let at = |x, y| image.get_pixel(x, y).0[0] < 255;
        assert!(at(100, 91) && at(91, 100) && at(108, 100) && at(100, 108));
        assert!(!at(92, 92) && !at(107, 107) && !at(100, 88));
    }

    #[test]
    fn heads_are_where_they_should_be() {
        let at = |ends, x, y| drawn((20.0, 100.0), (180.0, 100.0), ends).get_pixel(x, y).0[0] < 255;
        let one = Ends::default();
        let open = Ends {
            head: Head::Open,
            double: true,
        };
        // Beside the line, in the head at its tip and at its tail.
        assert!(at(one, 163, 107) && !at(one, 36, 107) && !at(one, 100, 107));
        assert!(at(open, 163, 107) && at(open, 36, 107) && !at(open, 100, 107));
        // Behind the lines of an open head.
        assert!(at(one, 162, 103) && !at(open, 162, 103));
    }

    fn byte(n: u32) -> u8 {
        u8::try_from(n % 256).expect("small")
    }

    fn look(object: &mut Object) -> &mut Look {
        match &mut object.shape {
            Shape::Box { look, .. } => look,
            _ => panic!("not a box"),
        }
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
            draw_onto(&mut image, &[boxed(200.0, 200.0, 80.0, 70.0, width)], None);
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
            let mut round = a.clone();
            look(&mut round).corner = 40.0;
            let mut ellipse = a.clone();
            look(&mut ellipse).ellipse = true;
            let mut filled = ellipse.clone();
            look(&mut filled).fill = Some(Color {
                r: 9,
                g: 99,
                b: 200,
                a: 90,
            });
            let hidden = |x: f32, block| {
                let min = Point::new(x, 200.0);
                let rect = Rect::from_corners(min, min + Point::new(333.0, 222.0));
                Object::new(Shape::Pixelate { rect, block }, style(4.0))
            };
            vec![
                vec![a.clone()],
                vec![a.clone(), b.clone()],
                vec![a.clone(), b.clone(), c.clone()],
                vec![a.clone(), moved.clone(), c.clone()],
                vec![c.clone(), moved.clone(), a.clone()],
                vec![c.clone(), a],
                vec![round, b.clone()],
                vec![ellipse, b.clone(), hidden(100.0, 20.0)],
                vec![filled.clone(), hidden(107.0, 20.0), b.clone()],
                vec![hidden(107.0, 33.0), filled, b],
                vec![freehand("10,10 500,30 250,600 900,640", 9.0)],
                vec![freehand("10,10 500,30 250,600 900,640 990,300", 9.0)],
                vec![freehand("700,600", 40.0)],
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
            draw_onto(&mut flat, &after, None);
            assert!(shown == flat, "step {n}");
            before = after;
        }
        assert!(shown == base);
    }

    #[test]
    fn a_highlight_is_only_filled() {
        let mut image = RgbaImage::from_pixel(100, 100, Rgba([100, 100, 100, 255]));
        let mut b = boxed(20.0, 20.0, 40.0, 30.0, 6.0);
        *look(&mut b) = Look {
            outline: false,
            fill: Some(Color {
                r: 255,
                g: 255,
                b: 0,
                a: 0x80,
            }),
            ..Look::default()
        };
        draw_onto(&mut image, &[b], None);
        let changed = image.pixels().filter(|p| p.0[0] != 100).count();
        assert_eq!(changed, 40 * 30);
        assert_eq!(*image.get_pixel(20, 49), Rgba([178, 178, 50, 255]));
    }

    #[test]
    fn round_corners_are_cut_off() {
        let base = RgbaImage::from_pixel(200, 200, Rgba([255; 4]));
        let mut b = boxed(20.0, 20.0, 160.0, 100.0, 4.0);
        let drawn = |b: &Object| {
            let mut image = base.clone();
            draw_onto(&mut image, std::slice::from_ref(b), None);
            move |x, y| *image.get_pixel(x, y) == RED
        };
        look(&mut b).corner = 30.0;
        let round = drawn(&b);
        assert!(!round(20, 20) && round(100, 20) && round(20, 70));
        // On the arc, 30 from the centre of the corner.
        assert!(round(28, 28));
        look(&mut b).ellipse = true;
        let ellipse = drawn(&b);
        assert!(ellipse(100, 20) && ellipse(20, 70) && !ellipse(60, 20) && !ellipse(28, 28));
    }

    #[test]
    fn pixelating_leaves_no_detail_and_hides_what_is_below() {
        let base = noise(600, 400);
        let rect = Rect::from_corners(Point::new(250.0, 101.0), Point::new(300.0, 200.0));
        let hide = Object::new(Shape::Pixelate { rect, block: 20.0 }, style(4.0));
        let mut image = base.clone();
        let below = boxed(240.0, 150.0, 100.0, 10.0, 6.0);
        draw_onto(&mut image, &[below.clone(), hide.clone()], None);
        let mut without = base.clone();
        draw_onto(&mut without, &[hide], None);
        for y in 101..200 {
            for x in 250..300 {
                let p = image.get_pixel(x, y);
                assert_eq!(p, without.get_pixel(x, y));
                // The same all over its square, also across tiles.
                let (left, top) = ((x / 20 * 20).max(250), (y / 20 * 20).max(101));
                assert_eq!(p, image.get_pixel(left, top));
            }
        }
        assert_eq!(without.get_pixel(249, 150), base.get_pixel(249, 150));
        assert_eq!(without.get_pixel(300, 150), base.get_pixel(300, 150));
        assert_eq!(without.get_pixel(270, 200), base.get_pixel(270, 200));
    }

    #[test]
    fn see_through_images_stay_as_they_are_elsewhere() {
        let base = RgbaImage::from_fn(64, 64, |x, y| Rgba([200, 3, byte(y * 4), byte(x * 4)]));
        let mut image = base.clone();
        draw_onto(&mut image, &[boxed(20.0, 20.0, 20.0, 20.0, 2.0)], None);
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

    fn text(at: (f32, f32), text: &str, change: impl FnOnce(&mut Lettering)) -> Object {
        let mut look = Lettering {
            size: 30.0,
            bold: false,
            outline: None,
            background: None,
        };
        change(&mut look);
        let at = Point::new(at.0, at.1);
        let shape = Shape::Text(Text::new(at, text, look, None));
        Object::new(shape, style(4.0))
    }

    const WHITE: Color = Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    #[test]
    fn text_stays_within_its_bounds() {
        let base = noise(600, 400);
        for object in [
            text((200.0, 200.0), "Ägypten jq\nÅ", |_| {}),
            text((200.0, 200.0), "Ägypten jq\nÅ", |l| {
                l.bold = true;
                l.outline = Some(WHITE);
            }),
            text((200.0, 200.0), "Ägypten jq\nÅ", |l| {
                l.background = Some(WHITE);
            }),
            // From the system's fonts, if it has them.
            text((200.0, 200.0), "漢字 שלום 🎉", |l| {
                l.outline = Some(WHITE);
            }),
        ] {
            let mut image = base.clone();
            draw_onto(&mut image, std::slice::from_ref(&object), None);
            let bounds = object.bounds().expect("bounds").expand(1.0);
            let mut drawn = 0;
            for (x, y, p) in image.enumerate_pixels() {
                if p != base.get_pixel(x, y) {
                    drawn += 1;
                    #[allow(clippy::cast_precision_loss)]
                    let at = Point::new(x as f32, y as f32);
                    assert!(bounds.contains(at), "{x},{y} {object:?}");
                }
            }
            assert!(drawn > 500, "{drawn}");
        }
    }

    #[test]
    fn text_looks_the_same_wherever_it_is() {
        let draw = |x: f32, y: f32| {
            let mut image = RgbaImage::from_pixel(600, 600, Rgba([255; 4]));
            let object = text((x, y), "Same", |l| l.outline = Some(RED_LINE));
            draw_onto(&mut image, &[object], None);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            image::imageops::crop_imm(&image, x as u32 - 5, y as u32 - 5, 120, 60).to_image()
        };
        // The second is across tiles. Where it is cut, a pixel of a smooth
        // edge may come out a little different.
        let (one, other) = (draw(10.0, 10.0), draw(220.0, 240.0));
        let apart = one.as_raw().iter().zip(other.as_raw());
        let most = apart.map(|(a, b)| a.abs_diff(*b)).max();
        assert!(most <= Some(64), "{most:?}");
    }

    const RED_LINE: Color = Color {
        r: 200,
        g: 0,
        b: 0,
        a: 255,
    };

    #[test]
    fn typing_redraws_all_that_changes() {
        let base = noise(600, 300);
        let tiles = Tiles::new(600, 300);
        let mut shown = base.clone();
        let mut before: Vec<Object> = Vec::new();
        for (words, background) in [
            ("Q", None),
            ("Qu\nij", Some(WHITE)),
            ("Qui", None),
            ("", None),
        ] {
            let after = vec![text((240.0, 230.0), words, |l| {
                l.outline = Some(RED_LINE);
                l.background = background;
            })];
            let scene = Scene::new(&after);
            for i in changed(&before, &after).iter().flat_map(|o| tiles.of(o)) {
                let tile = tiles.get(i);
                let mut out = vec![0; (tile.width * tile.height * 4) as usize];
                scene.draw(&base, tile, &mut out);
                let out = RgbaImage::from_raw(tile.width, tile.height, out).expect("size");
                image::imageops::replace(&mut shown, &out, tile.x.into(), tile.y.into());
            }
            let mut flat = base.clone();
            draw_onto(&mut flat, &after, None);
            assert!(shown == flat, "{words:?}");
            before = after;
        }
        assert!(shown == base);
    }
}
