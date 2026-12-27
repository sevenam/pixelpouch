//! The screenshot being edited, on the GPU, with its annotations drawn in.
//!
//! What is shown is the flattened image itself, drawn tile by tile by
//! [`pixelpouch_editor::render`]; after a change only the tiles it touches
//! are drawn and uploaded again, and only those in view. A crop only limits
//! what of it is in view. Zoomed out, a half,
//! quarter or eighth size copy is used, which keeps text from shimmering.

use bytemuck::cast_slice_mut;
use eframe::egui::{self, Color32};
use pixelpouch_editor::render::{Scene, TILE, Tile, Tiles, changed, halve};
use pixelpouch_editor::{Object, Point, Rect};
use pixelpouch_library::image::RgbaImage;
use rayon::prelude::*;

use crate::zoom::View;

/// The smallest copy is 1/2^this of the size. Tiles stay whole at that.
const MAX_LEVEL: usize = 3;

/// A copy of a part of the image, at some size.
struct Level {
    texture: egui::TextureHandle,
    /// Whether each tile of the image has to be drawn again.
    stale: Vec<bool>,
}

/// A part of the image that fits in a texture. There is just one, unless
/// the image is larger than the GPU can take.
struct Part {
    /// Its place in the image, in pixels.
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    /// Made when first shown.
    levels: [Option<Level>; MAX_LEVEL + 1],
}

/// A screenshot with objects on it, ready to be shown.
pub struct Canvas {
    base: RgbaImage,
    tiles: Tiles,
    parts: Vec<Part>,
    /// The objects as they are drawn, but for stale tiles.
    drawn: Vec<Object>,
}

impl std::fmt::Debug for Canvas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Canvas")
            .field("size", &self.base.dimensions())
            .field("parts", &self.parts.len())
            .finish_non_exhaustive()
    }
}

/// Nearest when zoomed in, so pixels stay sharp.
const OPTIONS: egui::TextureOptions = egui::TextureOptions {
    magnification: egui::TextureFilter::Nearest,
    minification: egui::TextureFilter::Linear,
    ..egui::TextureOptions::LINEAR
};

impl Canvas {
    /// `max_side` is the largest texture the GPU takes.
    pub fn new(base: RgbaImage, max_side: usize) -> Self {
        let side = u32::try_from(max_side).unwrap_or(u32::MAX).max(TILE) / TILE * TILE;
        let (width, height) = base.dimensions();
        let mut parts = Vec::new();
        for y in (0..height).step_by(side as usize) {
            for x in (0..width).step_by(side as usize) {
                parts.push(Part {
                    x,
                    y,
                    width: side.min(width - x),
                    height: side.min(height - y),
                    levels: Default::default(),
                });
            }
        }
        Self {
            tiles: Tiles::new(width, height),
            base,
            parts,
            drawn: Vec::new(),
        }
    }

    /// The image's size, in pixels.
    #[allow(clippy::cast_precision_loss)]
    pub fn size(&self) -> egui::Vec2 {
        egui::vec2(self.base.width() as f32, self.base.height() as f32)
    }

    /// The image without any objects.
    pub fn base(&self) -> &RgbaImage {
        &self.base
    }

    /// Shows the image with `objects` on it, placed as `view` says.
    pub fn paint(&mut self, painter: &egui::Painter, view: &View, objects: &[Object]) {
        for object in changed(&self.drawn, objects) {
            for tile in self.tiles.of(object) {
                let levels = self.parts.iter_mut().flat_map(|p| &mut p.levels);
                for level in levels.flatten() {
                    level.stale[tile] = true;
                }
            }
        }
        if self.drawn != objects {
            self.drawn = objects.to_vec();
        }

        // The smallest copy that still has a pixel per screen pixel.
        let level = (1..=MAX_LEVEL)
            .rev()
            .find(|l| view.scale * scale_of(*l) <= 1.0)
            .unwrap_or(0);
        let to_points = view.image.width() / self.size().x;
        let place = |x: f32, y: f32| view.image.min + egui::vec2(x, y) * to_points;
        let clip = painter.clip_rect();
        let seen = |p: egui::Pos2| {
            let p = (p - view.image.min) / to_points;
            Point::new(p.x, p.y)
        };
        // Smoothing looks at pixels just out of view.
        let visible =
            Rect::from_corners(seen(clip.min), seen(clip.max)).expand(2.0 * scale_of(level));

        for part in &mut self.parts {
            #[allow(clippy::cast_precision_loss)]
            let [x, y, w, h] = [part.x, part.y, part.width, part.height].map(|n| n as f32);
            let area = Rect::from_corners(Point::new(x, y), Point::new(x + w, y + h));
            if !area.meets(&visible) {
                continue;
            }
            let shown = Rect::from_corners(
                Point::new(x.max(visible.min.x), y.max(visible.min.y)),
                Point::new((x + w).min(visible.max.x), (y + h).min(visible.max.y)),
            );
            let texture = part.update(
                painter.ctx(),
                level,
                &self.base,
                self.tiles,
                &shown,
                objects,
            );
            // The last pixel of a copy may stand for fewer than others.
            let covered = texture.size_vec2() * scale_of(level);
            let uv = egui::Rect::from_min_max(
                egui::Pos2::ZERO,
                egui::pos2(w / covered.x, h / covered.y),
            );
            let rect = egui::Rect::from_min_max(place(x, y), place(x + w, y + h));
            painter.image(texture.id(), rect, uv, Color32::WHITE);
        }
    }
}

/// How many pixels of the image one of a copy stands for, along a side.
fn scale_of(level: usize) -> f32 {
    [1.0, 2.0, 4.0, 8.0][level]
}

impl Part {
    /// Draws what is stale in `shown`, and returns the texture for `level`.
    fn update(
        &mut self,
        ctx: &egui::Context,
        level: usize,
        base: &RgbaImage,
        tiles: Tiles,
        shown: &Rect,
        objects: &[Object],
    ) -> &egui::TextureHandle {
        let (left, top) = (self.x, self.y);
        let size = [self.width, self.height].map(|side| side.div_ceil(1 << level) as usize);
        let Level { texture, stale } = self.levels[level].get_or_insert_with(|| Level {
            texture: ctx.load_texture(
                format!("editor-{left}-{top}-{level}"),
                egui::ColorImage::filled(size, Color32::TRANSPARENT),
                OPTIONS,
            ),
            stale: vec![true; tiles.count()],
        });
        let wanted: Vec<usize> = tiles.within(shown).filter(|&i| stale[i]).collect();
        if !wanted.is_empty() {
            let scene = Scene::new(objects);
            let drawn: Vec<(Tile, egui::ColorImage)> = wanted
                .par_iter()
                .map(|&i| {
                    let tile = tiles.get(i);
                    (tile, draw(&scene, base, tile, level))
                })
                .collect();
            for (tile, image) in drawn {
                let at = [tile.x - left, tile.y - top].map(|n| (n >> level) as usize);
                texture.set_partial(at, image, OPTIONS);
            }
            for i in wanted {
                stale[i] = false;
            }
        }
        texture
    }
}

/// Draws a tile, at the size of `level`.
fn draw(scene: &Scene<'_>, base: &RgbaImage, tile: Tile, level: usize) -> egui::ColorImage {
    let (mut width, mut height) = (tile.width, tile.height);
    let mut pixels = vec![Color32::TRANSPARENT; width as usize * height as usize];
    // `Color32` is premultiplied RGBA too.
    scene.draw(base, tile, cast_slice_mut(&mut pixels));
    for _ in 0..level {
        let half = halve(bytemuck::cast_slice(&pixels), width);
        pixels = half
            .as_chunks()
            .0
            .iter()
            .map(|&[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a))
            .collect();
        (width, height) = (width.div_ceil(2), height.div_ceil(2));
    }
    egui::ColorImage::new([width as usize, height as usize], pixels)
}
