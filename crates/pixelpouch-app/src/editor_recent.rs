//! The newest screenshots in the library, in a strip along the bottom of the
//! editor, to go to another one without going back to the library. Unlike
//! the grid, it shows them whatever is searched for or filtered there.

use std::ops::Range;

use eframe::egui;
use pixelpouch_library::{Library, PageQuery, Screenshot};

use crate::editor_details::format_time;
use crate::library_grid;
use crate::thumbnails::Thumbnails;

/// How many there are at most. Only those in view are drawn, so this hardly
/// matters for speed, but it bounds the memory for thumbnails once all were
/// scrolled past: about 33 MB for widescreen ones, a quarter of
/// [`crate::thumbnails::DEFAULT_BUDGET`]. With 250 it would be 83 MB, and
/// leave little of that for the library.
const COUNT: u32 = 100;
/// The size of a thumbnail with its border, in points.
const CELL: egui::Vec2 = egui::vec2(112.0, 76.0);
const GAP: f32 = 6.0;
/// Room below them for the scroll bar, so it covers none.
const BAR: f32 = 10.0;
/// From the left of one to the left of the next.
const STEP: f32 = CELL.x + GAP;
/// Inset of the thumbnail inside its cell.
const PAD: f32 = 4.0;

/// The strip, and what it has read.
#[derive(Default)]
pub struct Recent {
    /// Newest first.
    screenshots: Vec<Screenshot>,
    /// As of which [`library_grid::Grid::revision`] that is.
    read_at: Option<u64>,
    /// The open screenshot when it was last drawn.
    open: Option<i64>,
    /// The last thumbnail of that. Shown until there is a new one after each
    /// change to it, or it would blink all the while it is drawn on.
    thumbnail: Option<egui::TextureHandle>,
}

impl std::fmt::Debug for Recent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recent")
            .field("screenshots", &self.screenshots.len())
            .field("read_at", &self.read_at)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl Recent {
    /// Reads the newest screenshots again if the library changed since.
    fn read(&mut self, library: &Library, revision: u64) {
        if self.read_at == Some(revision) {
            return;
        }
        self.read_at = Some(revision);
        let query = PageQuery {
            after: None,
            limit: COUNT,
        };
        match library.page(&query) {
            Ok(page) => self.screenshots = page.items,
            Err(e) => {
                tracing::warn!(error = %e, "could not read the newest screenshots");
            }
        }
    }

    /// Draws the strip at the bottom of `ui`, with the screenshot `open`
    /// marked. `revision` is the grid's. Returns the id of one that was
    /// clicked.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: &Library,
        revision: u64,
        thumbs: &mut Thumbnails,
        open: i64,
    ) -> Option<i64> {
        self.read(library, revision);
        let moved = self.open.replace(open) != Some(open);
        if moved {
            self.thumbnail = None;
        }
        egui::Panel::bottom("editor-recent")
            .resizable(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                // The wheel scrolls it without Shift too.
                ui.style_mut().always_scroll_the_only_direction = true;
                egui::ScrollArea::horizontal()
                    .auto_shrink(false)
                    .max_height(CELL.y + BAR)
                    .show_viewport(ui, |ui, view| self.cells(ui, view, thumbs, moved))
                    .inner
            })
            .inner
    }

    /// Draws those in `view`. The open one is scrolled into it if it
    /// `moved`, as another one was opened.
    fn cells(
        &mut self,
        ui: &mut egui::Ui,
        view: egui::Rect,
        thumbs: &mut Thumbnails,
        moved: bool,
    ) -> Option<i64> {
        let count = self.screenshots.len();
        #[allow(clippy::cast_precision_loss)]
        let width = (count as f32 * STEP - GAP).max(0.0);
        let (strip, _) =
            ui.allocate_exact_size(egui::vec2(width, CELL.y + BAR), egui::Sense::hover());
        let cell = |i: usize| {
            #[allow(clippy::cast_precision_loss)]
            let x = i as f32 * STEP;
            egui::Rect::from_min_size(strip.min + egui::vec2(x, 0.0), CELL)
        };
        if moved
            && let Some(i) = self
                .screenshots
                .iter()
                .position(|s| Some(s.id) == self.open)
        {
            ui.scroll_to_rect(cell(i), None);
        }
        let mut clicked = None;
        for i in in_view(view.x_range(), count) {
            let s = &self.screenshots[i];
            let is_open = self.open == Some(s.id);
            let rect = cell(i);
            // Not focusable, as the keys are for what is on the image.
            let id = ui.scope_id().with(("recent", s.id));
            let response = ui.interact(rect, id, egui::Sense::CLICK);
            let visuals = ui.visuals();
            let background = if is_open {
                visuals.selection.bg_fill
            } else if response.hovered() {
                visuals.widgets.hovered.weak_bg_fill
            } else {
                visuals.faint_bg_color
            };
            ui.painter().rect_filled(rect, 4.0, background);
            let inner = rect.shrink(PAD);
            let last = if is_open {
                &mut self.thumbnail
            } else {
                &mut None
            };
            library_grid::paint_thumbnail(ui, inner, s, thumbs, last);
            if is_open {
                ui.painter().rect_stroke(
                    rect,
                    4.0,
                    egui::Stroke::new(2.0, visuals.selection.stroke.color),
                    egui::StrokeKind::Inside,
                );
            }
            if response.clicked() {
                clicked = Some(s.id);
            }
            response.on_hover_ui(|ui| {
                ui.label(format_time(s.captured_at));
                if let Some(title) = s.window_title.as_ref().or(s.source_app.as_ref()) {
                    ui.weak(title);
                }
            });
        }
        clicked
    }
}

/// Which of `count` cells are at least partly in `view`.
fn in_view(view: egui::Rangef, count: usize) -> Range<usize> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let at = |x: f32| (x.max(0.0) / STEP) as usize;
    let end = (at(view.max) + 1).min(count);
    at(view.min).min(end)..end
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use pixelpouch_library::{CaptureMode, Record};

    use super::*;

    fn record(i: u32) -> Record {
        Record {
            path: format!("{i}.png"),
            captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(i.into()),
            width: 10,
            height: 10,
            file_size: 1,
            source_app: None,
            window_title: None,
            mode: CaptureMode::Region,
            content_hash: format!("{i:08x}"),
            favourite: false,
            edited_at: None,
            category: None,
        }
    }

    /// Draws a frame of 1000 × 600 with `events`.
    fn frame(
        ctx: &egui::Context,
        (recent, library, thumbs): (&mut Recent, &Library, &mut Thumbnails),
        open: i64,
        events: Vec<egui::Event>,
    ) -> Option<i64> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 600.0),
            )),
            events,
            ..egui::RawInput::default()
        };
        let mut clicked = None;
        let mut output = ctx.run_ui(input, |ui| {
            clicked = recent.show(ui, library, 0, thumbs, open).or(clicked);
        });
        // Nothing is painted; egui panics if textures are dropped unnoticed.
        output.textures_delta.clear();
        clicked
    }

    #[test]
    fn reads_the_newest_again_only_after_a_change() {
        let dir = tempfile::tempdir().expect("dir");
        let mut library = Library::open_in_memory(dir.path()).expect("library");
        let records: Vec<Record> = (0..COUNT + 20).map(record).collect();
        let ids = library.insert_batch(&records).expect("insert");
        let mut recent = Recent::default();
        recent.read(&library, 0);
        let shown = |r: &Recent| r.screenshots.iter().map(|s| s.id).collect::<Vec<_>>();
        let newest: Vec<i64> = ids.iter().rev().take(COUNT as usize).copied().collect();
        assert_eq!(shown(&recent), newest);

        let new = library.insert(&record(1000)).expect("insert");
        recent.read(&library, 0);
        assert_eq!(shown(&recent), newest);
        recent.read(&library, 1);
        assert_eq!(shown(&recent)[..2], [new, newest[0]]);
        assert_eq!(recent.screenshots.len(), COUNT as usize);
    }

    #[test]
    fn only_those_in_view_are_drawn() {
        let view = |from: f32, to: f32| egui::Rangef::new(from * STEP, to * STEP);
        assert_eq!(in_view(view(0.0, 8.5), 100), 0..9);
        assert_eq!(in_view(view(2.5, 4.5), 100), 2..5);
        // Scrolled past either end, as while it bounces.
        assert_eq!(in_view(view(-1.0, 1.5), 100), 0..2);
        assert_eq!(in_view(view(98.5, 110.0), 100), 98..100);
        assert_eq!(in_view(view(0.0, 8.5), 3), 0..3);
        assert_eq!(in_view(view(5.0, 8.0), 0), 0..0);
    }

    #[test]
    fn clicking_one_opens_it_and_the_open_one_is_scrolled_to() {
        let dir = tempfile::tempdir().expect("dir");
        let mut library = Library::open_in_memory(dir.path()).expect("library");
        let records: Vec<Record> = (0..60).map(record).collect();
        let mut ids = library.insert_batch(&records).expect("insert");
        ids.reverse();
        let ctx = egui::Context::default();
        let mut thumbs = Thumbnails::new(&ctx, dir.path(), 1024 * 1024);
        let mut recent = Recent::default();
        let mut click = |recent: &mut Recent, open| {
            // Lets it settle where it scrolls to first.
            for _ in 0..200 {
                frame(&ctx, (recent, &library, &mut thumbs), open, Vec::new());
            }
            let pos = egui::pos2(60.0, 550.0);
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let mut clicked = None;
            for event in [
                egui::Event::PointerMoved(pos),
                button(true),
                button(false),
                egui::Event::PointerGone,
            ] {
                let parts = (&mut *recent, &library, &mut thumbs);
                clicked = frame(&ctx, parts, open, vec![event]).or(clicked);
            }
            clicked
        };
        assert_eq!(click(&mut recent, ids[1]), Some(ids[0]));
        // With the oldest open, it is at the right and others at the left.
        let clicked = click(&mut recent, ids[59]).expect("clicked");
        let index = ids.iter().position(|id| *id == clicked).expect("known");
        assert!((50..55).contains(&index), "{index}");
    }
}
