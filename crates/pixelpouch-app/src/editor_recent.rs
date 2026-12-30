//! The newest screenshots in the library, in a strip along the bottom of the
//! editor, to go to another one without going back to the library. Unlike
//! the grid, it shows them whatever is searched for or filtered there. They
//! can be selected and deleted there too.

use std::collections::HashSet;
use std::ops::Range;

use eframe::egui;
use pixelpouch_library::{Library, PageQuery, Screenshot};

use crate::editor_details::format_time;
use crate::icons::Icon;
use crate::library_actions::{self, Command};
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
    /// Those that the Delete key is for. Empty while that is for what is on
    /// the image.
    selected: HashSet<i64>,
    /// Where a Shift range starts, if not at the open one.
    anchor: Option<i64>,
}

/// What was done to a screenshot in the strip.
#[derive(Debug, Clone, Copy)]
enum CellAction {
    Click(egui::Modifiers),
    /// The context menu was opened on it.
    Menu,
    Delete,
}

impl std::fmt::Debug for Recent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recent")
            .field("screenshots", &self.screenshots.len())
            .field("read_at", &self.read_at)
            .field("open", &self.open)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl Recent {
    /// Reads the newest screenshots and videos again if the library changed since.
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
            Ok(page) => {
                self.screenshots = page.items;
                let there: HashSet<i64> = self.screenshots.iter().map(|s| s.id).collect();
                self.selected.retain(|id| there.contains(id));
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not read the newest screenshots");
            }
        }
    }

    /// Whether any are selected, so that Delete is for them.
    pub fn has_selection(&self) -> bool {
        !self.selected.is_empty()
    }

    /// Whether others than the open one are selected.
    pub fn has_others_selected(&self) -> bool {
        self.selected.iter().any(|id| Some(*id) != self.open)
    }

    /// Selects nothing.
    pub fn deselect(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    /// Asks to delete those that are selected.
    pub fn delete_selected(&self) -> Option<Command> {
        let selected: Vec<Screenshot> = self
            .screenshots
            .iter()
            .filter(|s| self.selected.contains(&s.id))
            .cloned()
            .collect();
        (!selected.is_empty()).then_some(Command::Delete(selected))
    }

    /// The one to open instead of `id` when those in `gone` are deleted: the
    /// next older one, or else the next newer one.
    pub fn beside(
        &mut self,
        library: &Library,
        revision: u64,
        id: i64,
        gone: &[i64],
    ) -> Option<i64> {
        self.read(library, revision);
        let at = self.screenshots.iter().position(|s| s.id == id)?;
        let (newer, older) = self.screenshots.split_at(at);
        older
            .iter()
            .chain(newer.iter().rev())
            .map(|s| s.id)
            .find(|id| !gone.contains(id))
    }

    /// Selects as a click on the one at `index` does. Returns whether to open
    /// it.
    fn click(&mut self, index: usize, modifiers: egui::Modifiers) -> bool {
        let id = self.screenshots[index].id;
        let index_of = |id| self.screenshots.iter().position(|s| Some(s.id) == id);
        let anchor = index_of(self.anchor).or_else(|| index_of(self.open));
        if modifiers.shift
            && let Some(anchor) = anchor
        {
            if !modifiers.command {
                self.selected.clear();
            }
            let range = anchor.min(index)..=anchor.max(index);
            self.selected
                .extend(self.screenshots[range].iter().map(|s| s.id));
            return false;
        }
        self.anchor = Some(id);
        if modifiers.command {
            if self.selected.is_empty() {
                // It looks selected, as it is open.
                self.selected.extend(anchor.map(|i| self.screenshots[i].id));
            }
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
            return false;
        }
        self.selected = HashSet::from([id]);
        self.open != Some(id)
    }

    /// Draws the strip at the bottom of `ui`, with the screenshot `open`
    /// marked. `revision` is the grid's. Returns what was asked: to open or
    /// delete some.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: &Library,
        revision: u64,
        thumbs: &mut Thumbnails,
        open: i64,
    ) -> Option<Command> {
        self.read(library, revision);
        let moved = self.open.replace(open) != Some(open);
        if moved {
            self.thumbnail = None;
            if self.has_others_selected() {
                // It wasn't opened by a click here.
                self.deselect();
            }
        }
        let panel = egui::Panel::bottom("editor-recent")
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
            });
        // Not in a menu or dialog, which may be about the selection.
        let pressed_elsewhere = ui
            .input(|i| {
                i.pointer
                    .interact_pos()
                    .filter(|_| i.pointer.primary_pressed())
            })
            .filter(|p| !panel.response.rect.contains(*p))
            .and_then(|p| ui.ctx().layer_id_at(p))
            .is_some_and(|layer| layer.order == egui::Order::Background);
        if pressed_elsewhere {
            self.deselect();
        }
        panel.inner
    }

    /// Draws those in `view`. The open one is scrolled into it if it
    /// `moved`, as another one was opened.
    fn cells(
        &mut self,
        ui: &mut egui::Ui,
        view: egui::Rect,
        thumbs: &mut Thumbnails,
        moved: bool,
    ) -> Option<Command> {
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
        let mut action = None;
        for i in in_view(view.x_range(), count) {
            let s = &self.screenshots[i];
            let is_open = self.open == Some(s.id);
            let is_selected = if self.has_selection() {
                self.selected.contains(&s.id)
            } else {
                is_open
            };
            let rect = cell(i);
            // Not focusable, as the keys are for what is on the image.
            let id = ui.scope_id().with(("recent", s.id));
            let response = ui.interact(rect, id, egui::Sense::CLICK);
            let visuals = ui.visuals();
            let background = if is_selected {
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
            if let Some(duration) = s.duration {
                library_grid::paint_video(ui.painter(), rect, duration);
            }
            if is_open {
                ui.painter().rect_stroke(
                    rect,
                    4.0,
                    egui::Stroke::new(2.0, visuals.selection.stroke.color),
                    egui::StrokeKind::Inside,
                );
            }
            if response.clicked() {
                action = Some((i, CellAction::Click(ui.input(|i| i.modifiers))));
            }
            if response.secondary_clicked() {
                action = Some((i, CellAction::Menu));
            }
            response.context_menu(|ui| {
                if library_actions::entry(ui, Icon::Trash2, "Delete…", "Del") {
                    action = Some((i, CellAction::Delete));
                }
            });
            response.on_hover_ui(|ui| {
                ui.label(format_time(s.captured_at));
                if let Some(title) = s.window_title.as_ref().or(s.source_app.as_ref()) {
                    ui.weak(title);
                }
            });
        }
        let (index, action) = action?;
        let id = self.screenshots[index].id;
        match action {
            CellAction::Click(modifiers) => {
                self.click(index, modifiers).then_some(Command::Open(id))
            }
            CellAction::Menu | CellAction::Delete => {
                // On one outside the selection it is for just that.
                if !self.selected.contains(&id) {
                    self.selected = HashSet::from([id]);
                    self.anchor = Some(id);
                }
                matches!(action, CellAction::Delete)
                    .then(|| self.delete_selected())
                    .flatten()
            }
        }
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
            duration: None,
        }
    }

    /// A strip of the newest of 60 screenshots, in a window of 1000 × 600.
    struct Strip {
        ctx: egui::Context,
        library: Library,
        /// Newest first.
        ids: Vec<i64>,
        thumbs: Thumbnails,
        recent: Recent,
        open: i64,
        _dir: tempfile::TempDir,
    }

    impl Strip {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("dir");
            let mut library = Library::open_in_memory(dir.path()).expect("library");
            let records: Vec<Record> = (0..60).map(record).collect();
            let mut ids = library.insert_batch(&records).expect("insert");
            ids.reverse();
            let ctx = egui::Context::default();
            let mut strip = Self {
                thumbs: Thumbnails::new(&ctx, dir.path(), 1024 * 1024),
                recent: Recent::default(),
                open: ids[0],
                ctx,
                library,
                ids,
                _dir: dir,
            };
            strip.settle();
            strip
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Option<Command> {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 600.0),
                )),
                events,
                ..egui::RawInput::default()
            };
            let mut asked = None;
            let (recent, library, thumbs) = (&mut self.recent, &self.library, &mut self.thumbs);
            let mut output = self.ctx.run_ui(input, |ui| {
                asked = recent
                    .show(ui, library, 0, thumbs, self.open)
                    .or(asked.take());
            });
            // Nothing is painted; egui panics if textures are dropped unnoticed.
            output.textures_delta.clear();
            asked
        }

        /// Lets it end up where it scrolls to.
        fn settle(&mut self) {
            for _ in 0..200 {
                self.frame(Vec::new());
            }
        }

        fn press(
            &mut self,
            pos: egui::Pos2,
            button: egui::PointerButton,
            modifiers: egui::Modifiers,
        ) -> Option<Command> {
            let event = |pressed| egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            };
            let mut asked = None;
            for event in [
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::PointerMoved(pos),
                event(true),
                event(false),
                egui::Event::PointerGone,
                egui::Event::ModifiersChanged(egui::Modifiers::NONE),
            ] {
                asked = self.frame(vec![event]).or(asked);
            }
            asked
        }

        /// Clicks on the cell so many from the left.
        fn click(&mut self, cell: u8, modifiers: egui::Modifiers) -> Option<Command> {
            self.press(at(cell), egui::PointerButton::Primary, modifiers)
        }

        /// Where those that are selected are, from the newest.
        fn selected(&self) -> Vec<usize> {
            let is_selected = |i: &usize| self.recent.selected.contains(&self.ids[*i]);
            (0..self.ids.len()).filter(is_selected).collect()
        }
    }

    /// The middle of the cell so many from the left.
    fn at(cell: u8) -> egui::Pos2 {
        egui::pos2(60.0 + f32::from(cell) * STEP, 550.0)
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
        let mut strip = Strip::new();
        strip.open = strip.ids[1];
        strip.settle();
        let newest = strip.ids[0];
        let none = egui::Modifiers::NONE;
        assert_eq!(strip.click(0, none), Some(Command::Open(newest)));
        // With the oldest open, it is at the right and others at the left.
        strip.open = strip.ids[59];
        strip.settle();
        let Some(Command::Open(clicked)) = strip.click(0, none) else {
            panic!("not opened");
        };
        let index = strip.ids.iter().position(|id| *id == clicked);
        assert!((50..55).contains(&index.expect("known")), "{index:?}");
    }

    #[test]
    fn several_can_be_selected() {
        let mut strip = Strip::new();
        let (none, ctrl, shift) = (
            egui::Modifiers::NONE,
            egui::Modifiers::COMMAND,
            egui::Modifiers::SHIFT,
        );
        assert_eq!(strip.recent.delete_selected(), None);

        // The open one looks selected, so it is one of them.
        assert_eq!(strip.click(2, ctrl), None);
        assert_eq!(strip.selected(), [0, 2]);
        strip.click(0, ctrl);
        assert_eq!(strip.selected(), [2]);
        strip.click(4, ctrl);
        strip.click(6, shift);
        assert_eq!(strip.selected(), [4, 5, 6]);
        strip.click(3, shift);
        assert_eq!(strip.selected(), [3, 4]);
        let Some(Command::Delete(asked)) = strip.recent.delete_selected() else {
            panic!("nothing to delete");
        };
        let asked: Vec<i64> = asked.iter().map(|s| s.id).collect();
        assert_eq!(asked, strip.ids[3..5]);

        // A press elsewhere is for what is there.
        let above = egui::pos2(500.0, 200.0);
        strip.press(above, egui::PointerButton::Primary, none);
        assert!(!strip.recent.has_selection());

        // Clicking one opens it, and that keeps it selected.
        let third = strip.ids[2];
        assert_eq!(strip.click(2, none), Some(Command::Open(third)));
        strip.open = third;
        strip.frame(Vec::new());
        assert_eq!(strip.selected(), [2]);
        assert!(!strip.recent.has_others_selected());
        // Opening another one some other way doesn't.
        strip.open = strip.ids[3];
        strip.frame(Vec::new());
        assert!(!strip.recent.has_selection());
    }

    #[test]
    fn the_menu_deletes_the_selection_or_the_one_it_is_on() {
        let mut strip = Strip::new();
        let secondary = egui::PointerButton::Secondary;
        let none = egui::Modifiers::NONE;
        // Its only entry is in the middle of it.
        let pick = |strip: &mut Strip, cell| {
            strip.press(at(cell), secondary, none);
            strip.settle();
            assert!(egui::Popup::is_any_open(&strip.ctx), "no menu");
            let in_menu: Vec<egui::Pos2> = (-20..=20_i8)
                .map(|step| at(cell) + egui::vec2(20.0, 2.0 * f32::from(step)))
                .filter(|pos| {
                    let layer = strip.ctx.layer_id_at(*pos);
                    layer.is_some_and(|l| l.order != egui::Order::Background)
                })
                .collect();
            let entry = in_menu[in_menu.len() / 2];
            let asked = strip.press(entry, egui::PointerButton::Primary, none);
            asked.expect("the entry was clicked")
        };
        let ids = |command| match command {
            Command::Delete(s) => s.iter().map(|s| s.id).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        strip.click(2, egui::Modifiers::COMMAND);
        let asked = ids(pick(&mut strip, 2));
        assert_eq!(asked, [strip.ids[0], strip.ids[2]]);
        let asked = ids(pick(&mut strip, 4));
        assert_eq!(asked, [strip.ids[4]]);
        assert_eq!(strip.selected(), [4]);
    }

    #[test]
    fn finds_the_one_beside_those_deleted() {
        let mut strip = Strip::new();
        let ids = strip.ids.clone();
        let mut beside = |id, gone: &[i64]| strip.recent.beside(&strip.library, 0, id, gone);
        assert_eq!(beside(ids[3], &ids[3..5]), Some(ids[5]));
        assert_eq!(beside(ids[59], &ids[57..]), Some(ids[56]));
        assert_eq!(beside(ids[3], &ids), None);
        assert_eq!(beside(-1, &[]), None);
    }
}
