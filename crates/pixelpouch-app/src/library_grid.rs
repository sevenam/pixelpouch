//! The library's thumbnail grid, newest first.
//!
//! Only the rows on screen are laid out and drawn, and their thumbnails are
//! asked for from [`Thumbnails`], which paints nothing until they arrive, so
//! scrolling never waits on a file. This is the plain grid the thumbnail
//! cache needs; selection, the viewer and a size slider are #13.

use eframe::egui;
use pixelpouch_library::{Cursor, Library, PageQuery, Screenshot};

use crate::thumbnails::Thumbnails;

/// One grid cell, in points.
const CELL: egui::Vec2 = egui::vec2(176.0, 132.0);
const GAP: f32 = 8.0;
/// Inset of the thumbnail inside its cell.
const PAD: f32 = 4.0;
/// Rows fetched from the index at a time.
const PAGE: u32 = 500;

/// The part of the library loaded so far, from the newest screenshot down.
#[derive(Debug, Default)]
pub struct Grid {
    items: Vec<Screenshot>,
    next: Option<Cursor>,
    /// The last page has been read (or reading failed).
    exhausted: bool,
}

impl Grid {
    /// Forgets what was loaded, for when the library changed.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Loads pages until there are at least `n` items, or no more.
    fn ensure(&mut self, library: &Library, n: usize) {
        if self.items.len() >= n || self.exhausted {
            return;
        }
        let start = std::time::Instant::now();
        while self.items.len() < n && !self.exhausted {
            let page = library.page(&PageQuery {
                after: self.next,
                limit: PAGE,
            });
            match page {
                Ok(page) => {
                    self.items.extend(page.items);
                    self.next = page.next;
                    self.exhausted = page.next.is_none();
                }
                Err(e) => {
                    tracing::warn!(error = %e, "could not read the library");
                    self.exhausted = true;
                }
            }
        }
        tracing::debug!(items = self.items.len(), elapsed = ?start.elapsed(), "grid loaded");
    }

    /// Draws the grid for a library of `count` screenshots, filling the
    /// rest of `ui`.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: &Library,
        count: u64,
        thumbs: &mut Thumbnails,
    ) {
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let columns = (((ui.available_width() + GAP) / (CELL.x + GAP)).floor() as usize).max(1);
        let rows = count.div_ceil(columns);
        ui.spacing_mut().item_spacing = egui::vec2(GAP, GAP);
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(
            ui,
            CELL.y,
            rows,
            |ui, visible| {
                self.ensure(library, visible.end.saturating_mul(columns));
                for row in visible {
                    ui.horizontal(|ui| {
                        for column in 0..columns {
                            let Some(item) = self.items.get(row * columns + column) else {
                                break;
                            };
                            cell(ui, item, thumbs);
                        }
                    });
                }
            },
        );
    }
}

fn cell(ui: &mut egui::Ui, item: &Screenshot, thumbs: &mut Thumbnails) {
    let (rect, response) = ui.allocate_exact_size(CELL, egui::Sense::hover());
    let visuals = ui.visuals();
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, visuals.faint_bg_color);
    let inner = rect.shrink(PAD);
    // Fitted to the screenshot's shape, so the placeholder is where the
    // thumbnail will be.
    let fit = |size: egui::Vec2| {
        let scale = (inner.width() / size.x).min(inner.height() / size.y);
        egui::Rect::from_center_size(inner.center(), size * scale)
    };
    #[allow(clippy::cast_precision_loss)]
    let shape = egui::vec2(item.width.max(1) as f32, item.height.max(1) as f32);
    match thumbs.get(item) {
        Ok(Some(texture)) => {
            painter.image(
                texture.id(),
                fit(texture.size_vec2()),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        // Placeholder: the thumbnail is on its way.
        Ok(None) => {
            painter.rect_filled(fit(shape), 2.0, visuals.extreme_bg_color);
        }
        Err(()) => {
            painter.text(
                inner.center(),
                egui::Align2::CENTER_CENTER,
                "Can't show this file",
                egui::FontId::proportional(12.0),
                visuals.weak_text_color(),
            );
        }
    }
    response.on_hover_text(format!(
        "{}\n{} × {} px",
        item.path, item.width, item.height
    ));
}
