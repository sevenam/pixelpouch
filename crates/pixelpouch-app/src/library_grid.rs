//! The library's thumbnail grid, in the order and groups the user chose.
//!
//! The grid holds the ids of every screenshot in the view, in order, as
//! the index gives them ([`Library::order`]), and reads the screenshots
//! themselves a chunk at a time as they come on screen. Only the rows on
//! screen are laid out and drawn, and their thumbnails are asked for from
//! [`Thumbnails`], which paints nothing until they arrive, so scrolling
//! never waits on a file. Groups have headers that fold them away.
//! Screenshots are selected with clicks (Ctrl to toggle, Shift for a range)
//! or the keyboard, and what the user asks of them comes back from
//! [`Grid::show`] as a [`Command`]. They can be dragged onto a category or
//! tag in the sidebar.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use eframe::egui;
use pixelpouch_library::{GroupBy, Library, Order, Screenshot, Search, ViewQuery};

use crate::icons::{self, Icon};
use crate::library_actions::{self, Command};
use crate::library_labels::{self, Dragged, Labels};
use crate::share::{SAVE_AS, Share};
use crate::thumbnails::Thumbnails;

const GAP: f32 = 8.0;
/// Inset of the thumbnail inside its cell.
const PAD: f32 = 4.0;
/// Screenshots read from the index at a time.
const CHUNK: usize = 200;
/// Cell height as a share of its width.
const ASPECT: f32 = 0.75;
/// Height of a group header.
const HEADER: f32 = 28.0;
/// Size of the favourite star in a cell's corner.
const STAR: f32 = 18.0;

/// Which screenshots are selected, by id, so a selection survives the grid
/// being reloaded or reordered.
#[derive(Debug, Default)]
struct Selection {
    ids: HashSet<i64>,
    /// Where the keyboard is; arrows move it.
    focus: Option<i64>,
    /// Where a Shift range starts.
    anchor: Option<i64>,
}

/// A row of the grid: a group's header, or screenshots `start..end` of the
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Header { group: usize, start: usize },
    Items { start: usize, end: usize },
}

impl Row {
    fn start(self) -> usize {
        match self {
            Self::Header { start, .. } | Self::Items { start, .. } => start,
        }
    }
}

/// Where the rows go for a number of columns and a cell height.
#[derive(Debug, Default)]
struct Layout {
    columns: usize,
    cell_height: f32,
    rows: Vec<Row>,
    /// Top of each row, from the top of the grid.
    tops: Vec<f32>,
    height: f32,
}

impl Layout {
    fn new(
        order: &Order,
        collapsed: &HashSet<Option<String>>,
        columns: usize,
        cell_height: f32,
    ) -> Self {
        let mut layout = Self {
            columns,
            cell_height,
            ..Self::default()
        };
        let add = |layout: &mut Self, row: Row| {
            let height = match row {
                Row::Header { .. } => HEADER,
                Row::Items { .. } => cell_height,
            };
            layout.rows.push(row);
            layout.tops.push(layout.height);
            layout.height += height + GAP;
        };
        let items = |layout: &mut Self, start: usize, end: usize| {
            for row_start in (start..end).step_by(columns) {
                add(
                    layout,
                    Row::Items {
                        start: row_start,
                        end: (row_start + columns).min(end),
                    },
                );
            }
        };
        if order.groups.is_empty() {
            items(&mut layout, 0, order.ids.len());
        } else {
            for (i, group) in order.groups.iter().enumerate() {
                add(
                    &mut layout,
                    Row::Header {
                        group: i,
                        start: group.start,
                    },
                );
                if !collapsed.contains(&group.key) {
                    items(&mut layout, group.start, group.start + group.len);
                }
            }
        }
        layout.height = (layout.height - GAP).max(0.0);
        layout
    }

    fn row_height(&self, row: usize) -> f32 {
        match self.rows[row] {
            Row::Header { .. } => HEADER,
            Row::Items { .. } => self.cell_height,
        }
    }

    /// The row that shows screenshot `index`; `None` if its group is
    /// folded away.
    fn row_of(&self, index: usize) -> Option<usize> {
        let row = self
            .rows
            .partition_point(|r| r.start() <= index)
            .checked_sub(1)?;
        match self.rows[row] {
            Row::Items { start, end } if (start..end).contains(&index) => Some(row),
            _ => None,
        }
    }

    /// The span of the screenshot row `row`.
    fn items(&self, row: usize) -> Option<(usize, usize)> {
        match self.rows.get(row)? {
            Row::Items { start, end } => Some((*start, *end)),
            Row::Header { .. } => None,
        }
    }

    /// The nearest screenshot row from `row` going `step` rows at a time
    /// (headers don't count), stopping at the last one there is.
    fn item_row(&self, row: usize, steps: usize, down: bool) -> usize {
        let mut found = row;
        let mut left = steps;
        let mut r = row;
        while left > 0 {
            let next = if down {
                r.checked_add(1).filter(|&n| n < self.rows.len())
            } else {
                r.checked_sub(1)
            };
            let Some(next) = next else { break };
            r = next;
            if self.items(r).is_some() {
                found = r;
                left -= 1;
            }
        }
        found
    }

    fn first_visible(&self) -> Option<usize> {
        (0..self.rows.len()).find_map(|r| self.items(r).map(|(s, _)| s))
    }

    fn last_visible(&self) -> Option<usize> {
        (0..self.rows.len())
            .rev()
            .find_map(|r| self.items(r).map(|(_, e)| e - 1))
    }

    /// The first screenshot on screen at or after `index`, else the last
    /// one before it.
    fn visible_near(&self, index: usize) -> Option<usize> {
        let row = self.rows.partition_point(|r| r.start() <= index);
        (row..self.rows.len())
            .find_map(|r| self.items(r).map(|(s, _)| s))
            .or_else(|| self.last_visible())
    }

    /// Where a key takes the focus from `index`, which is on screen.
    fn step(&self, index: usize, key: egui::Key, page_rows: usize) -> Option<usize> {
        use egui::Key;
        let row = self.row_of(index)?;
        let (start, end) = self.items(row)?;
        let column = index - start;
        let to_row = |r: usize| self.items(r).map(|(s, e)| (s + column).min(e - 1));
        Some(match key {
            Key::ArrowLeft if index > start => index - 1,
            Key::ArrowLeft => {
                let r = self.item_row(row, 1, false);
                self.items(r)
                    .map_or(index, |(_, e)| if r == row { index } else { e - 1 })
            }
            Key::ArrowRight if index + 1 < end => index + 1,
            Key::ArrowRight => {
                let r = self.item_row(row, 1, true);
                self.items(r)
                    .map_or(index, |(s, _)| if r == row { index } else { s })
            }
            Key::ArrowUp => to_row(self.item_row(row, 1, false))?,
            Key::ArrowDown => to_row(self.item_row(row, 1, true))?,
            Key::PageUp => to_row(self.item_row(row, page_rows.max(1), false))?,
            Key::PageDown => to_row(self.item_row(row, page_rows.max(1), true))?,
            Key::Home => self.first_visible()?,
            Key::End => self.last_visible()?,
            _ => return None,
        })
    }
}

/// Where the screenshot that had the focus was on screen before the order
/// changed, to put it back there.
#[derive(Debug, Clone, Copy)]
struct Anchor {
    id: i64,
    /// From the top of the view; `None` if it was off screen.
    screen_y: Option<f32>,
}

/// Where to scroll once a new order is laid out.
#[derive(Debug, Clone, Copy)]
enum Reanchor {
    /// Nothing had the focus, or it is a new search: start from the top.
    Top,
    /// Put the focused screenshot back where it was.
    Focus(Anchor),
}

/// The library as the grid shows it, and what is selected in it.
#[derive(Debug, Default)]
pub struct Grid {
    query: ViewQuery,
    /// How often the library changed, or the view.
    revision: u64,
    /// `None` until read, and again after the library changed.
    order: Option<Order>,
    /// Where each id is in the order.
    positions: HashMap<i64, usize>,
    /// The screenshots read so far, and which chunks of the order they
    /// came from.
    records: HashMap<i64, Screenshot>,
    chunks: HashSet<usize>,
    /// Groups folded away, by key, until the grouping changes.
    collapsed: HashSet<Option<String>>,
    layout: Option<Layout>,
    selection: Selection,
    /// The focus moved by keyboard; scroll it into view.
    reveal_focus: bool,
    /// The order changed; scroll to keep the focus where it was.
    reanchor: Option<Reanchor>,
    /// The scroll position and view height of the last frame, to scroll the
    /// focus into view before laying out.
    offset: f32,
    view_height: f32,
}

impl Grid {
    /// Shows the library as `query` says. Changing it rereads the order,
    /// keeping the selection and the focused screenshot where it was on
    /// screen; except for a new search, which starts from the top.
    pub fn set_view(&mut self, query: ViewQuery) {
        if query == self.query {
            return;
        }
        if query.group != self.query.group {
            self.collapsed.clear();
        }
        let screen_y = |id| {
            let layout = self.layout.as_ref()?;
            let row = layout.row_of(*self.positions.get(&id)?)?;
            let y = layout.tops[row] - self.offset;
            (y + layout.cell_height > 0.0 && y < self.view_height).then_some(y)
        };
        let focus = self.selection.focus;
        let kept = focus.filter(|_| query.search == self.query.search);
        self.reanchor = Some(kept.map_or(Reanchor::Top, |id| {
            Reanchor::Focus(Anchor {
                id,
                screen_y: screen_y(id),
            })
        }));
        self.query = query;
        self.reset();
    }

    /// The search the view is filtered by.
    pub fn search(&self) -> &Search {
        &self.query.search
    }

    /// Forgets what was read, for when the library changed. The selection
    /// is kept.
    pub fn reset(&mut self) {
        self.revision += 1;
        self.order = None;
        self.positions.clear();
        self.records.clear();
        self.chunks.clear();
        self.layout = None;
    }

    /// Goes up whenever the library may have changed, for others that keep
    /// what they read from it.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Selects nothing, for when the ids are no longer the same.
    pub fn clear_selection(&mut self) {
        self.selection = Selection::default();
    }

    /// Selects these screenshots, with the focus on the first.
    pub fn select(&mut self, ids: &[i64]) {
        if let Some(first) = ids.first() {
            self.select_only(*first);
            self.selection.ids.extend(ids);
        }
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

    /// Reads the order if it isn't yet.
    fn load(&mut self, library: &Library) -> &Order {
        if self.order.is_none() {
            let start = std::time::Instant::now();
            let order = library.order(&self.query).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "could not read the library");
                Order::default()
            });
            self.positions = order
                .ids
                .iter()
                .enumerate()
                .map(|(i, id)| (*id, i))
                .collect();
            tracing::debug!(
                items = order.ids.len(),
                groups = order.groups.len(),
                elapsed = ?start.elapsed(),
                "grid order read"
            );
            self.order = Some(order);
        }
        self.order.get_or_insert_default()
    }

    /// Reads the screenshots `range` of the order, where not yet read.
    fn read(&mut self, library: &Library, range: std::ops::Range<usize>) {
        let len = self.load(library).ids.len();
        let end = range.end.min(len);
        if range.start >= end {
            return;
        }
        for chunk in range.start / CHUNK..=(end - 1) / CHUNK {
            if !self.chunks.insert(chunk) {
                continue;
            }
            let ids = self.order.as_ref().map_or(&[][..], |o| {
                &o.ids[chunk * CHUNK..((chunk + 1) * CHUNK).min(len)]
            });
            match library.get_many(ids) {
                Ok(found) => self.records.extend(found.into_iter().map(|s| (s.id, s))),
                Err(e) => tracing::warn!(error = %e, "could not read screenshots"),
            }
        }
    }

    /// How many screenshots the view holds.
    pub fn len(&mut self, library: &Library) -> usize {
        self.load(library).ids.len()
    }

    /// The screenshot at `index` in the view, reading it if needed.
    pub fn get(&mut self, library: &Library, index: usize) -> Option<&Screenshot> {
        self.read(library, index..index + 1);
        self.loaded(index)
    }

    /// The first screenshot from `index` on, or before `index` if not
    /// `forward`, that isn't a video.
    pub fn image_from(&mut self, library: &Library, index: usize, forward: bool) -> Option<usize> {
        let count = self.len(library);
        let mut is_image = |i: &usize| self.get(library, *i).is_some_and(|s| !s.is_video());
        if forward {
            (index..count).find(&mut is_image)
        } else {
            (0..index.min(count)).rev().find(&mut is_image)
        }
    }

    /// The screenshot at `index` if it has been read.
    pub fn loaded(&self, index: usize) -> Option<&Screenshot> {
        let id = self.order.as_ref()?.ids.get(index)?;
        self.records.get(id)
    }

    fn id_at(&self, index: usize) -> Option<i64> {
        self.order.as_ref()?.ids.get(index).copied()
    }

    /// Where the screenshot with this id is in the view.
    pub fn index_of(&self, id: i64) -> Option<usize> {
        self.positions.get(&id).copied()
    }

    /// Makes `id` the only selected screenshot, with the focus on it; for
    /// when the editor moves to it.
    pub fn select_only(&mut self, id: i64) {
        let s = &mut self.selection;
        s.ids.clear();
        s.ids.insert(id);
        s.focus = Some(id);
        s.anchor = Some(id);
        self.reveal_focus = true;
    }

    /// The ids of the selected screenshots, in view order.
    fn selected_ids(&mut self, library: &Library) -> Vec<i64> {
        if self.selection.ids.is_empty() {
            return Vec::new();
        }
        self.load(library);
        self.order.as_ref().map_or_else(Vec::new, |o| {
            o.ids
                .iter()
                .filter(|id| self.selection.ids.contains(id))
                .copied()
                .collect()
        })
    }

    /// The selected screenshots, in view order.
    fn selected(&mut self, library: &Library) -> Vec<Screenshot> {
        let ids = self.selected_ids(library);
        if ids.is_empty() {
            return Vec::new();
        }
        library.get_many(&ids).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "could not read the selection");
            Vec::new()
        })
    }

    /// Whether screenshot `index` is on screen rather than in a folded
    /// group.
    fn shown(&self, index: usize) -> bool {
        let Some(order) = &self.order else {
            return false;
        };
        let group = order
            .groups
            .partition_point(|g| g.start <= index)
            .checked_sub(1);
        group.is_none_or(|g| !self.collapsed.contains(&order.groups[g].key))
    }

    fn select_range(&mut self, from: usize, to: usize, add: bool) {
        let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
        if !add {
            self.selection.ids.clear();
        }
        for i in lo..=hi {
            if self.shown(i)
                && let Some(id) = self.id_at(i)
            {
                self.selection.ids.insert(id);
            }
        }
    }

    /// A click on the item at `index`.
    fn click(&mut self, index: usize, modifiers: egui::Modifiers) {
        let Some(id) = self.id_at(index) else {
            return;
        };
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
        let Some(id) = self.id_at(index) else {
            return;
        };
        if modifiers.shift {
            let anchor = self
                .selection
                .anchor
                .and_then(|a| self.index_of(a))
                .unwrap_or(index);
            self.selection.anchor = self.id_at(anchor);
            self.select_range(anchor, index, modifiers.command);
        } else if !modifiers.command {
            self.selection.ids.clear();
            self.selection.ids.insert(id);
            self.selection.anchor = Some(id);
        }
        self.selection.focus = Some(id);
        self.reveal_focus = true;
    }

    /// Folds a group away or opens it.
    fn toggle_group(&mut self, group: usize) {
        if let Some(key) = self
            .order
            .as_ref()
            .and_then(|o| o.groups.get(group))
            .map(|g| g.key.clone())
            && !self.collapsed.remove(&key)
        {
            self.collapsed.insert(key);
        }
        self.layout = None;
    }

    /// The favourite command for the selection: star them all, or unstar
    /// them if they all are already.
    fn favourite_command(&mut self, library: &Library) -> Option<Command> {
        let selected = self.selected(library);
        let star = !selected.iter().all(|s| s.favourite);
        (!selected.is_empty()).then_some(Command::Favourite(selected, star))
    }

    /// Grid keys: arrows, Page Up/Down, Home/End move the focus; Space
    /// toggles it; Enter opens it; F stars it; T tags it; Ctrl+A, Ctrl+C,
    /// Delete and Escape act on the selection; Ctrl+Z undoes a delete.
    fn keyboard(&mut self, ui: &egui::Ui, library: &Library, page_rows: usize) -> Option<Command> {
        use egui::Key;
        if ui.ctx().egui_wants_keyboard_input() {
            return None;
        }
        // Also when the last one was deleted.
        if ui.input_mut(|i| i.consume_shortcut(&library_actions::UNDO)) {
            return Some(Command::UndoDelete);
        }
        let count = self.len(library);
        if count == 0 {
            return None;
        }
        let modifiers = ui.input(|i| i.modifiers);
        let pressed = |key| ui.input_mut(|i| i.consume_key(modifiers, key));
        if modifiers.command && pressed(Key::A) {
            let ids = self.load(library).ids.clone();
            self.selection.ids = ids.into_iter().collect();
            return None;
        }
        if library_actions::copy_requested(ui) {
            let selected = self.selected(library);
            return (!selected.is_empty()).then_some(Command::Share(Share::Copy, selected));
        }
        if ui.input_mut(|i| i.consume_shortcut(&SAVE_AS)) {
            let selected = self.selected(library);
            return (!selected.is_empty()).then_some(Command::Share(Share::SaveAs, selected));
        }
        if pressed(Key::Delete) {
            let selected = self.selected(library);
            return (!selected.is_empty()).then_some(Command::Delete(selected));
        }
        if pressed(Key::F) {
            return self.favourite_command(library);
        }
        if pressed(Key::T) {
            let ids = self.selected_ids(library);
            return (!ids.is_empty()).then_some(Command::EditTags(ids));
        }
        if pressed(Key::Escape) {
            self.selection.ids.clear();
            return None;
        }
        let focus = self.selection.focus.and_then(|f| self.index_of(f));
        if pressed(Key::Enter) {
            return focus.and_then(|i| self.id_at(i)).map(Command::Open);
        }
        if pressed(Key::Space) {
            if let Some(id) = focus.and_then(|i| self.id_at(i)) {
                if !self.selection.ids.remove(&id) {
                    self.selection.ids.insert(id);
                }
                self.selection.anchor = Some(id);
            }
            return None;
        }
        let keys = [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowUp,
            Key::ArrowDown,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
        ];
        let key = keys.into_iter().find(|k| pressed(*k))?;
        let layout = self.layout.as_ref()?;
        let target = match focus {
            // The first key press only shows where the focus is; so does
            // one with the focus folded away.
            None => layout.first_visible(),
            Some(i) if layout.row_of(i).is_none() => layout.visible_near(i),
            Some(i) => layout.step(i, key, page_rows),
        };
        if let Some(target) = target {
            self.move_focus(target, modifiers);
        }
        None
    }

    /// The screenshot with the keyboard focus (the last one clicked), if
    /// it has been read.
    pub fn focused(&self) -> Option<&Screenshot> {
        self.records.get(&self.selection.focus?)
    }

    /// How many screenshots are selected.
    pub fn selected_count(&self) -> usize {
        self.selection.ids.len()
    }

    /// Where the scroll area should go this frame, if anywhere: back to
    /// where the focus was after a reorder, or to bring the focus into
    /// view after it moved.
    fn scroll_target(&mut self) -> Option<f32> {
        let reanchor = self.reanchor.take();
        let reveal = std::mem::take(&mut self.reveal_focus);
        let layout = self.layout.as_ref()?;
        let top_of = |id| {
            let row = layout.row_of(*self.positions.get(&id)?)?;
            Some(layout.tops[row])
        };
        let max = (layout.height - self.view_height).max(0.0);
        if let Some(anchor) = reanchor {
            let Reanchor::Focus(anchor) = anchor else {
                return Some(0.0);
            };
            let top = top_of(anchor.id).unwrap_or(0.0);
            let y = anchor
                .screen_y
                .unwrap_or((self.view_height - layout.cell_height) / 2.0);
            return Some((top - y).clamp(0.0, max));
        }
        if reveal {
            let top = top_of(self.selection.focus?)?;
            let bottom = top + layout.cell_height;
            if top < self.offset {
                return Some(top);
            } else if bottom > self.offset + self.view_height {
                return Some(bottom - self.view_height);
            }
        }
        None
    }

    /// Draws the grid, filling the rest of `ui`, with cells `cell_width`
    /// points wide. `keys` is whether it may take keyboard input (not
    /// while a dialog is open).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: &Library,
        cell_width: f32,
        thumbs: &mut Thumbnails,
        labels: &Labels,
        keys: bool,
    ) -> Option<Command> {
        let cell = egui::vec2(cell_width, (cell_width * ASPECT).round());
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let columns = (((ui.available_width() + GAP) / (cell.x + GAP)).floor() as usize).max(1);
        self.load(library);
        if self
            .layout
            .as_ref()
            .is_none_or(|l| l.columns != columns || (l.cell_height - cell.y).abs() > f32::EPSILON)
        {
            let order = self.order.as_ref().expect("loaded above");
            self.layout = Some(Layout::new(order, &self.collapsed, columns, cell.y));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let page_rows = (self.view_height / (cell.y + GAP)).floor() as usize;

        let mut command = if keys {
            self.keyboard(ui, library, page_rows)
        } else {
            None
        };
        if self.len(library) == 0 {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                let filtered = self.query.category.is_some() || self.query.tag.is_some();
                ui.weak(if !self.query.search.is_empty() {
                    "Nothing matches this search."
                } else if filtered && self.query.favourites_only {
                    "No favourites here."
                } else if filtered {
                    "Nothing here yet. Drag screenshots onto the sidebar to put them here."
                } else if self.query.favourites_only {
                    "No favourites yet. Star a screenshot (F) to find it here."
                } else {
                    "No screenshots yet. Take one and it shows up here."
                });
            });
            return command;
        }

        let mut area = egui::ScrollArea::vertical().auto_shrink(false);
        if let Some(offset) = self.scroll_target() {
            area = area.vertical_scroll_offset(offset);
        }

        let output = area.show_viewport(ui, |ui, viewport| {
            self.rows_ui(ui, viewport, library, cell, thumbs, labels)
        });
        self.offset = output.state.clamped_offset().y;
        self.view_height = output.inner_rect.height();

        match output.inner {
            Some(GridAction::Cell(index, action)) => match action {
                CellAction::Click(modifiers) => self.click(index, modifiers),
                CellAction::Open => command = self.id_at(index).map(Command::Open),
                CellAction::Star => {
                    command = self
                        .get(library, index)
                        .map(|s| Command::Favourite(vec![s.clone()], !s.favourite));
                }
                CellAction::Drag => {
                    // The selection, if this is in it; else just this.
                    let ids = match self.id_at(index) {
                        Some(id) if self.selection.ids.contains(&id) => self.selected_ids(library),
                        Some(id) => vec![id],
                        None => Vec::new(),
                    };
                    if !ids.is_empty() {
                        egui::DragAndDrop::set_payload(ui.ctx(), Dragged(ids));
                    }
                }
                CellAction::Menu(item) => {
                    // A right-click outside the selection selects just that.
                    if let Some(id) = self.id_at(index)
                        && !self.selection.ids.contains(&id)
                    {
                        self.click(index, egui::Modifiers::NONE);
                    }
                    if let Some(clicked) = self.get(library, index).cloned() {
                        command = Some(item.command(&clicked, self.selected(library)));
                    }
                }
            },
            Some(GridAction::Header(group)) => self.toggle_group(group),
            None => {}
        }
        drag_preview(ui.ctx());
        command
    }

    /// Draws the rows in `viewport`; returns what was clicked.
    fn rows_ui(
        &mut self,
        ui: &mut egui::Ui,
        viewport: egui::Rect,
        library: &Library,
        cell: egui::Vec2,
        thumbs: &mut Thumbnails,
        labels: &Labels,
    ) -> Option<GridAction> {
        let layout = self.layout.take()?;
        ui.set_height(layout.height);
        ui.spacing_mut().item_spacing = egui::vec2(GAP, GAP);
        let origin = ui.max_rect().min;
        let width = ui.max_rect().width();
        let first = layout
            .tops
            .partition_point(|&t| t <= viewport.min.y)
            .saturating_sub(1);
        let last = layout.tops.partition_point(|&t| t < viewport.max.y);
        let visible = first..last.max(first);
        // Read what is about to show, a screen ahead.
        if let (Some(a), Some(b)) = (
            layout.rows.get(visible.start),
            layout.rows.get(last.saturating_sub(1)),
        ) {
            let end = match *b {
                Row::Items { end, .. } => end,
                Row::Header { start, .. } => start,
            };
            self.read(library, a.start()..end + layout.columns * 4);
        }
        let mut action = None;
        for r in visible {
            let rect = egui::Rect::from_min_size(
                origin + egui::vec2(0.0, layout.tops[r]),
                egui::vec2(width, layout.row_height(r)),
            );
            match layout.rows[r] {
                Row::Header { group, .. } => {
                    if self.header_ui(ui, rect, group) {
                        action = Some(GridAction::Header(group));
                    }
                }
                Row::Items { start, end } => {
                    let builder = egui::UiBuilder::new()
                        .max_rect(rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Min));
                    ui.scope_builder(builder, |ui| {
                        for index in start..end {
                            let Some(item) = self.loaded(index) else {
                                // Gone since the order was read.
                                ui.allocate_exact_size(cell, egui::Sense::hover());
                                continue;
                            };
                            let state = CellState {
                                selected: self.selection.ids.contains(&item.id),
                                focused: self.selection.focus == Some(item.id),
                            };
                            if let Some(c) = cell_ui(ui, item, cell, state, thumbs, labels) {
                                action = Some(GridAction::Cell(index, c));
                            }
                        }
                    });
                }
            }
        }
        self.layout = Some(layout);
        action
    }

    /// A group's header: a fold arrow, its name and how many it holds.
    /// Returns whether it was clicked.
    fn header_ui(&self, ui: &mut egui::Ui, rect: egui::Rect, group: usize) -> bool {
        let Some(g) = self.order.as_ref().and_then(|o| o.groups.get(group)) else {
            return false;
        };
        let open = !self.collapsed.contains(&g.key);
        let id = ui.scope_id().with(("group", group));
        // Not focusable: the grid handles the keyboard itself.
        let response = ui.interact(rect, id, egui::Sense::CLICK);
        let visuals = ui.visuals();
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, 4.0, visuals.widgets.hovered.weak_bg_fill);
        }
        let color = visuals.strong_text_color();
        let centre = egui::pos2(rect.left() + 12.0, rect.center().y);
        let s = 4.5;
        let arrow = if open {
            vec![
                centre + egui::vec2(-s, -s / 2.0),
                centre + egui::vec2(s, -s / 2.0),
                centre + egui::vec2(0.0, s),
            ]
        } else {
            vec![
                centre + egui::vec2(-s / 2.0, -s),
                centre + egui::vec2(s, 0.0),
                centre + egui::vec2(-s / 2.0, s),
            ]
        };
        painter.add(egui::Shape::convex_polygon(
            arrow,
            color,
            egui::Stroke::NONE,
        ));
        let label = group_label(self.query.group, g.key.as_deref(), today());
        let text = painter.text(
            egui::pos2(rect.left() + 26.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(15.0),
            color,
        );
        painter.text(
            egui::pos2(text.right() + 10.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            g.len.to_string(),
            egui::FontId::proportional(13.0),
            visuals.weak_text_color(),
        );
        response
            .on_hover_text(if open {
                "Fold this group away"
            } else {
                "Show this group"
            })
            .clicked()
    }
}

/// Today in the local time zone.
pub fn today() -> jiff::civil::Date {
    jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .date()
}

/// What a group header says: "Today", "Monday 14 December 2026",
/// "December 2026", or the app's name.
pub fn group_label(group: GroupBy, key: Option<&str>, today: jiff::civil::Date) -> String {
    let Some(key) = key else {
        return match group {
            GroupBy::SourceApp => "Unknown app".to_owned(),
            GroupBy::Category => "No category".to_owned(),
            _ => "Unknown date".to_owned(),
        };
    };
    match group {
        GroupBy::Day => match key.parse::<jiff::civil::Date>() {
            Ok(date) if date == today => "Today".to_owned(),
            Ok(date) if today.yesterday().is_ok_and(|y| y == date) => "Yesterday".to_owned(),
            Ok(date) => date.strftime("%A %-d %B %Y").to_string(),
            Err(_) => key.to_owned(),
        },
        GroupBy::Month => match format!("{key}-01").parse::<jiff::civil::Date>() {
            Ok(date) => date.strftime("%B %Y").to_string(),
            Err(_) => key.to_owned(),
        },
        GroupBy::SourceApp | GroupBy::Category | GroupBy::None => key.to_owned(),
    }
}

enum GridAction {
    Cell(usize, CellAction),
    Header(usize),
}

#[derive(Debug, Clone, Copy)]
struct CellState {
    selected: bool,
    focused: bool,
}

enum CellAction {
    Click(egui::Modifiers),
    Open,
    Star,
    /// Dragging started on the cell.
    Drag,
    Menu(library_actions::MenuItem),
}

/// Says how many screenshots are being dragged, next to the pointer.
fn drag_preview(ctx: &egui::Context) {
    let Some(dragged) = egui::DragAndDrop::payload::<Dragged>(ctx) else {
        return;
    };
    let Some(pointer) = ctx.pointer_interact_pos() else {
        return;
    };
    let n = dragged.0.len();
    egui::Area::new(egui::Id::unique("grid-drag-preview"))
        .order(egui::Order::Tooltip)
        .fixed_pos(pointer + egui::vec2(14.0, 10.0))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.label(if n == 1 {
                    "1 item".to_owned()
                } else {
                    format!("{n} items")
                });
                ui.weak("Drop on a category or tag");
            });
        });
}

/// A five-pointed star centred in `rect`, filled or as an outline.
pub fn paint_star(
    painter: &egui::Painter,
    rect: egui::Rect,
    fill: Option<egui::Color32>,
    stroke: egui::Stroke,
) {
    let centre = rect.center();
    let outer = rect.width().min(rect.height()) / 2.0;
    let inner = outer * 0.42;
    let point = |i: usize, r: f32| {
        #[allow(clippy::cast_precision_loss)]
        let a = std::f32::consts::PI * (i as f32) / 5.0 - std::f32::consts::FRAC_PI_2;
        centre + r * egui::vec2(a.cos(), a.sin())
    };
    let outline: Vec<egui::Pos2> = (0..10)
        .map(|i| point(i, if i % 2 == 0 { outer } else { inner }))
        .collect();
    if let Some(fill) = fill {
        // The star isn't convex: fill its middle and each point apart.
        let middle: Vec<_> = (0..5).map(|i| outline[i * 2 + 1]).collect();
        painter.add(egui::Shape::convex_polygon(
            middle,
            fill,
            egui::Stroke::NONE,
        ));
        for i in 0..5 {
            let tip = vec![
                outline[(i * 2 + 9) % 10],
                outline[i * 2],
                outline[i * 2 + 1],
            ];
            painter.add(egui::Shape::convex_polygon(tip, fill, egui::Stroke::NONE));
        }
    }
    if stroke.width > 0.0 {
        painter.add(egui::Shape::closed_line(outline, stroke));
    }
}

/// Gold, for favourites.
pub const STAR_COLOR: egui::Color32 = egui::Color32::from_rgb(0xf2, 0xb8, 0x22);

/// A selected cell's border, and the focus ring.
fn paint_outline(
    painter: &egui::Painter,
    visuals: &egui::Visuals,
    rect: egui::Rect,
    state: CellState,
) {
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
}

/// The favourite star in a cell's corner: always shown on a favourite,
/// only offered on hover otherwise.
fn paint_cell_star(
    painter: &egui::Painter,
    star_rect: egui::Rect,
    favourite: bool,
    cell_hovered: bool,
    star_hovered: bool,
) {
    let dark = egui::Stroke::new(1.5, egui::Color32::from_black_alpha(160));
    if favourite {
        paint_star(painter, star_rect, Some(STAR_COLOR), dark);
    } else if cell_hovered || star_hovered {
        let fill = star_hovered.then_some(STAR_COLOR.gamma_multiply(0.6));
        paint_star(
            painter,
            star_rect,
            fill,
            egui::Stroke::new(1.5, egui::Color32::WHITE),
        );
        paint_star(painter, star_rect.shrink(1.5), None, dark);
    }
}

/// A screenshot's category, as a dot in its cell's corner.
fn paint_category(painter: &egui::Painter, cell: egui::Rect, category: &pixelpouch_library::Label) {
    let centre = egui::pos2(cell.left() + 12.0, cell.bottom() - 12.0);
    painter.circle_filled(centre, 7.0, egui::Color32::from_black_alpha(90));
    library_labels::paint_dot(painter, centre, 5.5, category.color);
}

/// A screenshot's thumbnail, as large as fits in `rect`. While there is none
/// yet it paints `last` instead, or a placeholder; `last` is then what was
/// painted, if that was a thumbnail.
pub fn paint_thumbnail(
    ui: &egui::Ui,
    rect: egui::Rect,
    item: &Screenshot,
    thumbs: &mut Thumbnails,
    last: &mut Option<egui::TextureHandle>,
) {
    let (painter, visuals) = (ui.painter(), ui.visuals());
    // Fitted to the screenshot's shape, so the placeholder is where the
    // thumbnail will be.
    let fit = |size: egui::Vec2| {
        let scale = (rect.width() / size.x).min(rect.height() / size.y);
        egui::Rect::from_center_size(rect.center(), size * scale)
    };
    match thumbs.get(item) {
        Ok(Some(texture)) => *last = Some(texture.clone()),
        Ok(None) => {}
        // There may be nothing on this system that can decode it.
        Err(()) if item.is_video() => {
            *last = None;
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                Icon::Film.unicode(),
                icons::font(rect.height() * 0.4),
                visuals.weak_text_color(),
            );
            return;
        }
        Err(()) => {
            *last = None;
            let galley = painter.layout(
                "Can't show this file".to_owned(),
                egui::FontId::proportional(12.0),
                visuals.weak_text_color(),
                rect.width(),
            );
            let at = rect.center() - galley.size() / 2.0;
            painter.galley(at, galley, visuals.weak_text_color());
            return;
        }
    }
    if let Some(texture) = last {
        painter.image(
            texture.id(),
            fit(texture.size_vec2()),
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        // Placeholder: the thumbnail is on its way.
        #[allow(clippy::cast_precision_loss)]
        let shape = egui::vec2(item.width.max(1) as f32, item.height.max(1) as f32);
        painter.rect_filled(fit(shape), 2.0, visuals.extreme_bg_color);
    }
}

/// How long a video is: `0:07`, `12:34` or `1:02:03`.
pub fn length(duration: Duration) -> String {
    let seconds = duration.as_millis().div_ceil(1000);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Marks a video in its cell's corner, with its length if that is known.
fn paint_video(painter: &egui::Painter, cell: egui::Rect, duration: Duration) {
    let color = egui::Color32::WHITE;
    let play = painter.layout_no_wrap(Icon::Play.unicode().into(), icons::font(11.0), color);
    let text = if duration.is_zero() {
        String::new()
    } else {
        length(duration)
    };
    let text = painter.layout_no_wrap(text, egui::FontId::proportional(12.0), color);
    let gap = if duration.is_zero() { 0.0 } else { 4.0 };
    let size = egui::vec2(
        play.size().x + gap + text.size().x + 10.0,
        play.size().y.max(text.size().y) + 4.0,
    );
    let corner = cell.max - egui::vec2(8.0, 8.0);
    let rect = egui::Rect::from_min_max(corner - size, corner);
    painter.rect_filled(rect, 4.0, egui::Color32::from_black_alpha(170));
    let middle = |height: f32| rect.center().y - height / 2.0;
    let at = egui::pos2(rect.left() + 5.0, middle(play.size().y));
    let after = at.x + play.size().x + gap;
    painter.galley(at, play, color);
    painter.galley(egui::pos2(after, middle(text.size().y)), text, color);
}

fn cell_ui(
    ui: &mut egui::Ui,
    item: &Screenshot,
    size: egui::Vec2,
    state: CellState,
    thumbs: &mut Thumbnails,
    labels: &Labels,
) -> Option<CellAction> {
    // Not focusable: the grid handles the keyboard itself. Dragged onto
    // the sidebar.
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::CLICK | egui::Sense::DRAG);
    let star_rect = egui::Rect::from_min_size(
        egui::pos2(rect.right() - STAR - 6.0, rect.top() + 6.0),
        egui::vec2(STAR, STAR),
    );
    // Over the cell, so it takes the click.
    let star = ui.interact(star_rect, response.id.with("star"), egui::Sense::CLICK);
    let visuals = ui.visuals();
    let painter = ui.painter();
    let background = if state.selected {
        visuals.selection.bg_fill
    } else if response.hovered() || star.hovered() {
        visuals.widgets.hovered.weak_bg_fill
    } else {
        visuals.faint_bg_color
    };
    painter.rect_filled(rect, 4.0, background);
    paint_thumbnail(ui, rect.shrink(PAD), item, thumbs, &mut None);
    paint_outline(painter, visuals, rect, state);
    paint_cell_star(
        painter,
        star_rect,
        item.favourite,
        response.hovered(),
        star.hovered(),
    );
    let category = item
        .category
        .and_then(|c| labels.get(pixelpouch_library::Kind::Category, c));
    if let Some(c) = category {
        paint_category(painter, rect, c);
    }
    if let Some(duration) = item.duration {
        paint_video(painter, rect, duration);
    }

    let mut action = None;
    if response.drag_started() {
        action = Some(CellAction::Drag);
    } else if star.clicked() {
        action = Some(CellAction::Star);
    } else if response.double_clicked() {
        action = Some(CellAction::Open);
    } else if response.clicked() {
        action = Some(CellAction::Click(ui.input(|i| i.modifiers)));
    }
    response.context_menu(|ui| {
        if let Some(item) = library_actions::menu(ui, item, labels) {
            action = Some(CellAction::Menu(item));
        }
    });
    star.on_hover_text(if item.favourite {
        "Remove from favourites (F)"
    } else {
        "Add to favourites (F)"
    });
    if egui::DragAndDrop::payload::<Dragged>(ui.ctx()).is_none() {
        let category = category.map_or(String::new(), |c| format!("\nCategory: {}", c.name));
        let long = item.duration.filter(|d| !d.is_zero());
        let long = long.map_or(String::new(), |d| format!(", {}", length(d)));
        response.on_hover_text_at_pointer(format!(
            "{}\n{} × {} px{long}{category}",
            item.path, item.width, item.height
        ));
    }
    action
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use pixelpouch_library::{CaptureMode, Record, SortBy};

    use super::*;

    fn record(i: u64, day: u64) -> Record {
        Record {
            path: format!("{i}.png"),
            // Noon UTC, so the local day is the same almost everywhere.
            captured_at: SystemTime::UNIX_EPOCH
                + Duration::from_secs(1_767_225_600 + 43_200 + day * 86_400 + i),
            width: 10,
            height: 10,
            file_size: 1000 - i,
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

    /// A library of `n` screenshots; the grid shows them newest first, so
    /// index `i` holds the one with id `n - i`.
    fn library(n: u64) -> (tempfile::TempDir, Library, Grid) {
        let records: Vec<Record> = (0..n).map(|i| record(i, 0)).collect();
        with(&records)
    }

    fn with(records: &[Record]) -> (tempfile::TempDir, Library, Grid) {
        let dir = tempfile::tempdir().expect("dir");
        let mut library = Library::open_in_memory(dir.path()).expect("open");
        library.insert_batch(records).expect("insert");
        let mut grid = Grid::default();
        grid.load(&library);
        (dir, library, grid)
    }

    fn layout(grid: &mut Grid, columns: usize) {
        let order = grid.order.as_ref().expect("loaded");
        grid.layout = Some(Layout::new(order, &grid.collapsed, columns, 100.0));
    }

    fn selected_indices(grid: &mut Grid, library: &Library) -> Vec<usize> {
        grid.selected(library)
            .iter()
            .map(|s| grid.index_of(s.id).expect("in view"))
            .collect()
    }

    #[test]
    fn lengths_are_easy_to_read() {
        let of = |ms| length(Duration::from_millis(ms));
        assert_eq!(of(400), "0:01");
        assert_eq!(of(7000), "0:07");
        assert_eq!(of(754_000), "12:34");
        assert_eq!(of(3_723_000), "1:02:03");
    }

    #[test]
    fn videos_are_passed_over_for_the_editor() {
        // Newest first: a video, two images, a video.
        let mut records: Vec<Record> = (0..4).map(|i| record(i, 0)).collect();
        for i in [0, 3] {
            records[i].duration = Some(Duration::from_secs(1));
        }
        let (_dir, library, mut grid) = with(&records);
        let mut from = |index, forward| grid.image_from(&library, index, forward);
        assert_eq!(from(0, true), Some(1));
        assert_eq!(from(2, true), Some(2));
        assert_eq!(from(3, true), None);
        assert_eq!(from(4, false), Some(2));
        assert_eq!(from(9, false), Some(2));
        assert_eq!(from(1, false), None);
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
        assert_eq!(grid.selection.focus, grid.id_at(8));
        grid.move_focus(9, egui::Modifiers::NONE);
        assert_eq!(selected_indices(&mut grid, &library), [9]);
    }

    #[test]
    fn selection_survives_a_reload_and_forgets_deleted() {
        let (_dir, library, mut grid) = library(10);
        grid.click(1, egui::Modifiers::NONE);
        grid.click(3, SHIFT);
        let ids: Vec<i64> = (1..=3).filter_map(|i| grid.id_at(i)).collect();
        grid.reset();
        assert_eq!(grid.selected(&library).len(), 3, "reloads to find them");
        grid.forget(&ids[..1]);
        assert_eq!(selected_indices(&mut grid, &library), [2, 3]);
    }

    #[test]
    fn selection_and_focus_follow_a_new_order() {
        let (_dir, library, mut grid) = library(10);
        grid.click(1, egui::Modifiers::NONE);
        grid.click(3, SHIFT);
        let focus = grid.selection.focus;
        let selected: HashSet<i64> = grid.selection.ids.clone();
        // File sizes shrink as ids grow, so largest first is oldest first.
        grid.set_view(ViewQuery {
            sort: SortBy::FileSize,
            descending: true,
            ..ViewQuery::default()
        });
        assert_eq!(grid.len(&library), 10);
        assert_eq!(grid.selection.ids, selected);
        assert_eq!(grid.selection.focus, focus);
        assert_eq!(selected_indices(&mut grid, &library), [6, 7, 8]);
        assert!(grid.reanchor.is_some(), "scrolls back to the focus");
    }

    #[test]
    fn reads_screenshots_a_chunk_at_a_time() {
        let (_dir, library, mut grid) = library(450);
        assert!(grid.loaded(0).is_none());
        assert_eq!(grid.get(&library, 250).map(|s| s.id), Some(200));
        assert!(grid.loaded(CHUNK).is_some());
        assert!(grid.loaded(CHUNK - 1).is_none());
        assert!(grid.loaded(2 * CHUNK).is_none());
        assert!(grid.get(&library, 450).is_none());
    }

    /// Three days: 2 screenshots on the first, 5 on the second, 1 on the
    /// third; shown newest day first.
    fn days() -> (tempfile::TempDir, Library, Grid) {
        let records: Vec<Record> = [0, 0, 1, 1, 1, 1, 1, 2]
            .iter()
            .enumerate()
            .map(|(i, day)| record(i as u64, *day))
            .collect();
        let (dir, library, mut grid) = with(&records);
        grid.set_view(ViewQuery {
            group: GroupBy::Day,
            ..ViewQuery::default()
        });
        grid.load(&library);
        layout(&mut grid, 3);
        (dir, library, grid)
    }

    #[test]
    fn groups_get_headers_and_fold_away() {
        let (_dir, _library, mut grid) = days();
        let rows = &grid.layout.as_ref().expect("layout").rows;
        assert_eq!(
            rows,
            &[
                Row::Header { group: 0, start: 0 },
                Row::Items { start: 0, end: 1 },
                Row::Header { group: 1, start: 1 },
                Row::Items { start: 1, end: 4 },
                Row::Items { start: 4, end: 6 },
                Row::Header { group: 2, start: 6 },
                Row::Items { start: 6, end: 8 },
            ]
        );
        grid.toggle_group(1);
        layout(&mut grid, 3);
        let l = grid.layout.as_ref().expect("layout");
        assert_eq!(l.rows.len(), 5);
        assert_eq!(l.row_of(2), None, "folded away");
        assert_eq!(l.row_of(7), Some(4));
        assert!(!grid.shown(3));
        assert!(grid.shown(6));
    }

    #[test]
    fn arrows_move_through_groups() {
        use egui::Key;
        let (_dir, _library, mut grid) = days();
        let l = grid.layout.as_ref().expect("layout");
        // Down from the lone first group into the next, keeping the column.
        assert_eq!(l.step(0, Key::ArrowDown, 1), Some(1));
        assert_eq!(l.step(2, Key::ArrowDown, 1), Some(5), "short row: its last");
        assert_eq!(l.step(5, Key::ArrowDown, 1), Some(7));
        assert_eq!(l.step(7, Key::ArrowUp, 1), Some(5));
        assert_eq!(l.step(1, Key::ArrowUp, 1), Some(0));
        // Left and right go on into the next row.
        assert_eq!(l.step(0, Key::ArrowRight, 1), Some(1));
        assert_eq!(l.step(3, Key::ArrowRight, 1), Some(4));
        assert_eq!(l.step(4, Key::ArrowLeft, 1), Some(3));
        assert_eq!(l.step(7, Key::ArrowRight, 1), Some(7), "the end");
        assert_eq!(l.step(4, Key::End, 1), Some(7));
        assert_eq!(
            l.step(4, Key::PageDown, 9),
            Some(6),
            "last row, same column"
        );
        grid.toggle_group(1);
        layout(&mut grid, 3);
        let l = grid.layout.as_ref().expect("layout");
        // A folded group is stepped over.
        assert_eq!(l.step(0, Key::ArrowDown, 1), Some(6));
        assert_eq!(l.step(6, Key::ArrowLeft, 1), Some(0));
        assert_eq!(l.visible_near(3), Some(6));
    }

    #[test]
    fn shift_ranges_skip_folded_groups() {
        let (_dir, library, mut grid) = days();
        grid.toggle_group(1);
        grid.click(0, egui::Modifiers::NONE);
        grid.click(6, SHIFT);
        assert_eq!(selected_indices(&mut grid, &library), [0, 6]);
    }

    #[test]
    fn headers_read_naturally() {
        let today: jiff::civil::Date = "2026-12-21".parse().expect("date");
        let label = |g, k| group_label(g, k, today);
        assert_eq!(label(GroupBy::Day, Some("2026-12-21")), "Today");
        assert_eq!(label(GroupBy::Day, Some("2026-12-20")), "Yesterday");
        assert_eq!(
            label(GroupBy::Day, Some("2026-12-14")),
            "Monday 14 December 2026"
        );
        assert_eq!(label(GroupBy::Month, Some("2026-03")), "March 2026");
        assert_eq!(label(GroupBy::SourceApp, Some("Firefox")), "Firefox");
        assert_eq!(label(GroupBy::SourceApp, None), "Unknown app");
    }
}
