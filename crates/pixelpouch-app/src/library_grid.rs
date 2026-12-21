//! The library's thumbnail grid, newest first.
//!
//! Only the rows on screen are laid out and drawn, and their thumbnails are
//! asked for from [`Thumbnails`], which paints nothing until they arrive, so
//! scrolling never waits on a file. Screenshots are selected with clicks
//! (Ctrl to toggle, Shift for a range) or the keyboard, and what the user
//! asks of them comes back from [`Grid::show`] as a [`Command`].

use std::collections::HashSet;

use eframe::egui;
use pixelpouch_library::{Cursor, Library, PageQuery, Screenshot};

use crate::library_actions::{self, Command};
use crate::thumbnails::Thumbnails;

const GAP: f32 = 8.0;
/// Inset of the thumbnail inside its cell.
const PAD: f32 = 4.0;
/// Rows fetched from the index at a time.
const PAGE: u32 = 500;
/// Cell height as a share of its width.
const ASPECT: f32 = 0.75;

/// Which screenshots are selected, by id, so a selection survives the grid
/// being reloaded when a capture comes in.
#[derive(Debug, Default)]
struct Selection {
    ids: HashSet<i64>,
    /// Where the keyboard is; arrows move it.
    focus: Option<i64>,
    /// Where a Shift range starts.
    anchor: Option<i64>,
}

/// The part of the library loaded so far, from the newest screenshot down,
/// and what is selected in it.
#[derive(Debug, Default)]
pub struct Grid {
    items: Vec<Screenshot>,
    next: Option<Cursor>,
    /// The last page has been read (or reading failed).
    exhausted: bool,
    selection: Selection,
    /// The focus moved by keyboard; scroll it into view.
    reveal_focus: bool,
    /// The scroll position and view height of the last frame, to scroll the
    /// focus into view before laying out.
    offset: f32,
    view_height: f32,
}

impl Grid {
    /// Forgets what was loaded, for when the library changed. The selection
    /// is kept.
    pub fn reset(&mut self) {
        self.items.clear();
        self.next = None;
        self.exhausted = false;
    }

    /// Unselects screenshots that are gone.
    pub fn forget(&mut self, ids: &[i64]) {
        let s = &mut self.selection;
        for id in ids {
            s.ids.remove(id);
            if s.focus == Some(*id) {
                s.focus = None;
            }
            if s.anchor == Some(*id) {
                s.anchor = None;
            }
        }
    }

    /// Loads pages until there are at least `n` items, or no more.
    pub fn ensure(&mut self, library: &Library, n: usize) {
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

    /// The screenshot at `index`, newest first, loading it if needed.
    pub fn get(&mut self, library: &Library, index: usize) -> Option<&Screenshot> {
        self.ensure(library, index.saturating_add(1));
        self.items.get(index)
    }

    /// The screenshot at `index` if it is loaded.
    pub fn loaded(&self, index: usize) -> Option<&Screenshot> {
        self.items.get(index)
    }

    /// Where the screenshot with this id is among those loaded.
    pub fn index_of(&self, id: i64) -> Option<usize> {
        self.items.iter().position(|s| s.id == id)
    }

    /// Makes `id` the only selected screenshot, with the focus on it; for
    /// when the viewer moves to it.
    pub fn select_only(&mut self, id: i64) {
        let s = &mut self.selection;
        s.ids.clear();
        s.ids.insert(id);
        s.focus = Some(id);
        s.anchor = Some(id);
        self.reveal_focus = true;
    }

    /// The selected screenshots, in grid order.
    fn selected(&mut self, library: &Library, count: usize) -> Vec<Screenshot> {
        if self.selection.ids.is_empty() {
            return Vec::new();
        }
        // A selection can reach past what is loaded (Ctrl+A).
        if self.selection.ids.len() > self.items.len() {
            self.ensure(library, count);
        }
        self.items
            .iter()
            .filter(|s| self.selection.ids.contains(&s.id))
            .cloned()
            .collect()
    }

    fn select_range(&mut self, from: usize, to: usize, add: bool) {
        let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
        let s = &mut self.selection;
        if !add {
            s.ids.clear();
        }
        s.ids.extend(self.items[lo..=hi].iter().map(|i| i.id));
    }

    /// A click on the item at `index`.
    fn click(&mut self, index: usize, modifiers: egui::Modifiers) {
        let id = self.items[index].id;
        let anchor = self
            .selection
            .anchor
            .and_then(|a| self.index_of(a))
            .filter(|_| modifiers.shift);
        if let Some(anchor) = anchor {
            self.select_range(anchor, index, modifiers.command);
        } else if modifiers.command {
            if !self.selection.ids.remove(&id) {
                self.selection.ids.insert(id);
            }
            self.selection.anchor = Some(id);
        } else {
            self.selection.ids.clear();
            self.selection.ids.insert(id);
            self.selection.anchor = Some(id);
        }
        self.selection.focus = Some(id);
    }

    /// Moves the focus to `index`, selecting as the modifiers say: Shift
    /// extends the range from the anchor, Ctrl moves without selecting.
    fn move_focus(&mut self, index: usize, modifiers: egui::Modifiers) {
        let id = self.items[index].id;
        if modifiers.shift {
            let anchor = self
                .selection
                .anchor
                .and_then(|a| self.index_of(a))
                .unwrap_or(index);
            self.selection.anchor = Some(self.items[anchor].id);
            self.select_range(anchor, index, modifiers.command);
        } else if !modifiers.command {
            self.selection.ids.clear();
            self.selection.ids.insert(id);
            self.selection.anchor = Some(id);
        }
        self.selection.focus = Some(id);
        self.reveal_focus = true;
    }

    /// Grid keys: arrows, Page Up/Down, Home/End move the focus; Space
    /// toggles it; Enter opens it; Ctrl+A, Ctrl+C, Delete and Escape act on
    /// the selection.
    fn keyboard(
        &mut self,
        ui: &egui::Ui,
        library: &Library,
        count: usize,
        columns: usize,
        page_rows: usize,
    ) -> Option<Command> {
        use egui::Key;
        if count == 0 || ui.ctx().egui_wants_keyboard_input() {
            return None;
        }
        let modifiers = ui.input(|i| i.modifiers);
        let pressed = |key| ui.input_mut(|i| i.consume_key(modifiers, key));
        if modifiers.command && pressed(Key::A) {
            self.ensure(library, count);
            let s = &mut self.selection;
            s.ids = self.items.iter().map(|i| i.id).collect();
            return None;
        }
        if library_actions::copy_requested(ui) {
            let selected = self.selected(library, count);
            return (!selected.is_empty()).then_some(Command::Copy(selected));
        }
        if pressed(Key::Delete) {
            let selected = self.selected(library, count);
            return (!selected.is_empty()).then_some(Command::Delete(selected));
        }
        if pressed(Key::Escape) {
            self.selection.ids.clear();
            return None;
        }
        let focus = self.selection.focus.and_then(|f| self.index_of(f));
        if pressed(Key::Enter) {
            return focus.map(|i| Command::View(self.items[i].id));
        }
        if pressed(Key::Space) {
            if let Some(i) = focus {
                let id = self.items[i].id;
                if !self.selection.ids.remove(&id) {
                    self.selection.ids.insert(id);
                }
                self.selection.anchor = Some(id);
            }
            return None;
        }
        let last = count - 1;
        let page = columns * page_rows.max(1);
        let target = match focus {
            // The first key press only shows where the focus is.
            None if [
                Key::ArrowLeft,
                Key::ArrowRight,
                Key::ArrowUp,
                Key::ArrowDown,
                Key::Home,
                Key::End,
                Key::PageUp,
                Key::PageDown,
            ]
            .into_iter()
            .any(pressed) =>
            {
                Some(0)
            }
            None => None,
            Some(i) => {
                if pressed(Key::ArrowLeft) {
                    Some(i.saturating_sub(1))
                } else if pressed(Key::ArrowRight) {
                    Some((i + 1).min(last))
                } else if pressed(Key::ArrowUp) {
                    Some(i.checked_sub(columns).unwrap_or(i))
                } else if pressed(Key::ArrowDown) {
                    // To the last item when the row below is short of it.
                    Some(if i / columns < last / columns {
                        (i + columns).min(last)
                    } else {
                        i
                    })
                } else if pressed(Key::PageUp) {
                    Some(i.saturating_sub(page))
                } else if pressed(Key::PageDown) {
                    Some((i + page).min(last))
                } else if pressed(Key::Home) {
                    Some(0)
                } else if pressed(Key::End) {
                    Some(last)
                } else {
                    None
                }
            }
        };
        if let Some(target) = target {
            self.ensure(library, target + 1);
            if target < self.items.len() {
                self.move_focus(target, modifiers);
            }
        }
        None
    }

    /// The screenshot with the keyboard focus (the last one clicked).
    pub fn focused(&self) -> Option<&Screenshot> {
        let id = self.selection.focus?;
        self.items.iter().find(|s| s.id == id)
    }

    /// How many screenshots are selected.
    pub fn selected_count(&self) -> usize {
        self.selection.ids.len()
    }

    /// Draws the grid for a library of `count` screenshots, filling the
    /// rest of `ui`, with cells `cell_width` points wide. `keys` is whether
    /// it may take keyboard input (not while a dialog is open).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: &Library,
        count: u64,
        cell_width: f32,
        thumbs: &mut Thumbnails,
        keys: bool,
    ) -> Option<Command> {
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        let cell = egui::vec2(cell_width, (cell_width * ASPECT).round());
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let columns = (((ui.available_width() + GAP) / (cell.x + GAP)).floor() as usize).max(1);
        let rows = count.div_ceil(columns);
        let row_height = cell.y + GAP;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let page_rows = (self.view_height / row_height).floor() as usize;

        let mut command = if keys {
            self.keyboard(ui, library, count, columns, page_rows)
        } else {
            None
        };

        let mut area = egui::ScrollArea::vertical().auto_shrink(false);
        if std::mem::take(&mut self.reveal_focus)
            && let Some(index) = self.selection.focus.and_then(|f| self.index_of(f))
        {
            #[allow(clippy::cast_precision_loss)]
            let top = (index / columns) as f32 * row_height;
            let bottom = top + cell.y;
            if top < self.offset {
                area = area.vertical_scroll_offset(top);
            } else if bottom > self.offset + self.view_height {
                area = area.vertical_scroll_offset(bottom - self.view_height);
            }
        }

        ui.spacing_mut().item_spacing = egui::vec2(GAP, GAP);
        let output = area.show_rows(ui, cell.y, rows, |ui, visible| {
            self.ensure(library, visible.end.saturating_mul(columns));
            let mut clicked = None;
            for row in visible {
                ui.horizontal(|ui| {
                    for column in 0..columns {
                        let index = row * columns + column;
                        let Some(item) = self.items.get(index) else {
                            break;
                        };
                        let state = CellState {
                            selected: self.selection.ids.contains(&item.id),
                            focused: self.selection.focus == Some(item.id),
                        };
                        if let Some(c) = cell_ui(ui, item, cell, state, thumbs) {
                            clicked = Some((index, c));
                        }
                    }
                });
            }
            clicked
        });
        self.offset = output.state.clamped_offset().y;
        self.view_height = output.inner_rect.height();

        if let Some((index, action)) = output.inner {
            match action {
                CellAction::Click(modifiers) => self.click(index, modifiers),
                CellAction::Open => command = Some(Command::View(self.items[index].id)),
                CellAction::Menu(item) => {
                    // A right-click outside the selection selects just that.
                    let id = self.items[index].id;
                    if !self.selection.ids.contains(&id) {
                        self.click(index, egui::Modifiers::NONE);
                    }
                    let clicked = self.items[index].clone();
                    command = Some(item.command(&clicked, self.selected(library, count)));
                }
            }
        }
        command
    }
}

#[derive(Debug, Clone, Copy)]
struct CellState {
    selected: bool,
    focused: bool,
}

enum CellAction {
    Click(egui::Modifiers),
    Open,
    Menu(library_actions::MenuItem),
}

fn cell_ui(
    ui: &mut egui::Ui,
    item: &Screenshot,
    size: egui::Vec2,
    state: CellState,
    thumbs: &mut Thumbnails,
) -> Option<CellAction> {
    // Not focusable: the grid handles the keyboard itself.
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::CLICK);
    let visuals = ui.visuals();
    let painter = ui.painter();
    let background = if state.selected {
        visuals.selection.bg_fill
    } else if response.hovered() {
        visuals.widgets.hovered.weak_bg_fill
    } else {
        visuals.faint_bg_color
    };
    painter.rect_filled(rect, 4.0, background);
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
    if state.selected {
        painter.rect_stroke(
            rect,
            4.0,
            egui::Stroke::new(2.0, visuals.selection.stroke.color),
            egui::StrokeKind::Inside,
        );
    }
    if state.focused {
        painter.rect_stroke(
            rect.expand(2.0),
            5.0,
            visuals.widgets.active.fg_stroke,
            egui::StrokeKind::Outside,
        );
    }

    let mut action = None;
    if response.double_clicked() {
        action = Some(CellAction::Open);
    } else if response.clicked() {
        action = Some(CellAction::Click(ui.input(|i| i.modifiers)));
    }
    response.context_menu(|ui| {
        if let Some(item) = library_actions::menu(ui) {
            action = Some(CellAction::Menu(item));
        }
    });
    response.on_hover_text_at_pointer(format!(
        "{}\n{} × {} px",
        item.path, item.width, item.height
    ));
    action
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use pixelpouch_library::{CaptureMode, Record};

    use super::*;

    /// A library of `n` screenshots; the grid shows them newest first, so
    /// index `i` holds the one with id `n - i`.
    fn library(n: u64) -> (tempfile::TempDir, Library, Grid) {
        let dir = tempfile::tempdir().expect("dir");
        let mut library = Library::open_in_memory(dir.path()).expect("open");
        let records: Vec<Record> = (0..n)
            .map(|i| Record {
                path: format!("{i}.png"),
                captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(i),
                width: 10,
                height: 10,
                file_size: 1,
                source_app: None,
                window_title: None,
                mode: CaptureMode::Region,
                content_hash: format!("{i:08x}"),
                favourite: false,
                edited_at: None,
            })
            .collect();
        library.insert_batch(&records).expect("insert");
        let mut grid = Grid::default();
        grid.ensure(&library, usize::try_from(n).expect("n"));
        (dir, library, grid)
    }

    fn selected_indices(grid: &mut Grid, library: &Library) -> Vec<usize> {
        grid.selected(library, usize::MAX)
            .iter()
            .map(|s| grid.index_of(s.id).expect("loaded"))
            .collect()
    }

    const CTRL: egui::Modifiers = egui::Modifiers::COMMAND;
    const SHIFT: egui::Modifiers = egui::Modifiers::SHIFT;

    #[test]
    fn clicks_select_toggle_and_extend() {
        let (_dir, library, mut grid) = library(10);
        grid.click(2, egui::Modifiers::NONE);
        assert_eq!(selected_indices(&mut grid, &library), [2]);
        grid.click(5, CTRL);
        assert_eq!(selected_indices(&mut grid, &library), [2, 5]);
        // Shift extends from the last click, replacing the selection…
        grid.click(7, SHIFT);
        assert_eq!(selected_indices(&mut grid, &library), [5, 6, 7]);
        // …and with Ctrl adds to it.
        grid.click(0, CTRL);
        grid.click(1, CTRL | SHIFT);
        assert_eq!(selected_indices(&mut grid, &library), [0, 1, 5, 6, 7]);
        // Ctrl on a selected one takes it out.
        grid.click(6, CTRL);
        assert_eq!(selected_indices(&mut grid, &library), [0, 1, 5, 7]);
        // A plain click starts over.
        grid.click(3, egui::Modifiers::NONE);
        assert_eq!(selected_indices(&mut grid, &library), [3]);
    }

    #[test]
    fn keyboard_focus_moves_and_extends() {
        let (_dir, library, mut grid) = library(10);
        grid.click(4, egui::Modifiers::NONE);
        grid.move_focus(5, SHIFT);
        grid.move_focus(6, SHIFT);
        assert_eq!(selected_indices(&mut grid, &library), [4, 5, 6]);
        // Back past the anchor flips the range.
        grid.move_focus(2, SHIFT);
        assert_eq!(selected_indices(&mut grid, &library), [2, 3, 4]);
        // Ctrl moves the focus alone.
        grid.move_focus(8, CTRL);
        assert_eq!(selected_indices(&mut grid, &library), [2, 3, 4]);
        assert_eq!(grid.selection.focus, Some(grid.items[8].id));
        grid.move_focus(9, egui::Modifiers::NONE);
        assert_eq!(selected_indices(&mut grid, &library), [9]);
    }

    #[test]
    fn selection_survives_a_reload_and_forgets_deleted() {
        let (_dir, library, mut grid) = library(10);
        grid.click(1, egui::Modifiers::NONE);
        grid.click(3, SHIFT);
        let ids: Vec<i64> = grid.items[1..=3].iter().map(|s| s.id).collect();
        grid.reset();
        assert_eq!(grid.selected(&library, 10).len(), 3, "reloads to find them");
        grid.forget(&ids[..1]);
        assert_eq!(selected_indices(&mut grid, &library), [2, 3]);
    }
}
