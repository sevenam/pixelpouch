//! The single-image viewer: one screenshot at a time, with zoom and pan,
//! next and previous by arrow keys, and a panel with its details, where
//! its category and tags are changed.
//!
//! Images are decoded on a worker thread and arrive as textures; until then
//! the grid's thumbnail is shown stretched, so the viewer opens at once.
//! The neighbours are decoded ahead, so stepping through is instant too.
//! The GPU has no mipmaps here, so the worker also makes half and quarter
//! size copies, used when the image is shown that small, which keeps text
//! in a zoomed-out screenshot from shimmering.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use eframe::egui;
use pixelpouch_library::search::Field;
use pixelpouch_library::{Kind, Library, Screenshot, Search, thumbs};

use crate::library_actions::{self, Command};
use crate::library_grid::{self, Grid};
use crate::library_labels::{self, CategoryPick, Labels, TagEntry};
use crate::library_search::highlighted;
use crate::thumbnails::Thumbnails;

/// Zoom limits, as a multiple of the image's own size.
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 32.0;
/// Each zoom step (keys, buttons) multiplies or divides by this.
const ZOOM_STEP: f32 = 1.25;
/// How many points of mouse wheel scroll double the zoom.
const WHEEL_POINTS_PER_DOUBLING: f32 = 240.0;
/// How many smaller copies to make: 1/2, 1/4.
const LEVELS: u32 = 2;
/// Copies the text in the screenshot.
const COPY_TEXT: egui::KeyboardShortcut = egui::KeyboardShortcut::new(
    egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
    egui::Key::C,
);

/// A decoded image: the full size first, then smaller copies as they are
/// made, in order.
struct Decoded {
    levels: Vec<egui::TextureHandle>,
    /// The size of the image itself, which the largest texture may be
    /// smaller than if it was over the GPU's limit.
    size: egui::Vec2,
}

enum Slot {
    Loading,
    Ready(Decoded),
    Failed(String),
}

enum Done {
    Level {
        id: i64,
        texture: egui::TextureHandle,
        size: [u32; 2],
        elapsed: Duration,
    },
    Failed {
        id: i64,
        error: String,
    },
}

/// What the worker should decode, most wanted first.
#[derive(Default)]
struct Wanted {
    queue: Vec<(i64, PathBuf)>,
    stop: bool,
}

/// Decodes screenshots for the viewer on a thread of its own. It lives as
/// long as the library is open, so the grid can have the focused
/// screenshot decoded before the viewer opens on it.
pub struct Loader {
    wanted: Arc<(Mutex<Wanted>, Condvar)>,
    done: mpsc::Receiver<Done>,
    slots: HashMap<i64, Slot>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for Loader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loader")
            .field("images", &self.slots.len())
            .finish_non_exhaustive()
    }
}

impl Loader {
    pub fn new(ctx: &egui::Context) -> Self {
        let wanted = Arc::new((Mutex::new(Wanted::default()), Condvar::new()));
        let (tx, done) = mpsc::channel();
        let ctx = ctx.clone();
        let shared = Arc::clone(&wanted);
        let thread = std::thread::Builder::new()
            .name("viewer".into())
            .spawn(move || worker(&ctx, &shared, &tx))
            .inspect_err(|e| tracing::error!(error = %e, "could not start the viewer's worker"))
            .ok();
        Self {
            wanted,
            done,
            slots: HashMap::new(),
            thread,
        }
    }

    /// Forgets what was decoded, for when files changed.
    pub fn reset(&mut self) {
        self.slots.clear();
    }

    /// Asks for these screenshots, most wanted first, and forgets the
    /// decoded images of any others.
    pub fn want(&mut self, library: &Library, items: &[&Screenshot]) {
        self.slots.retain(|id, _| items.iter().any(|s| s.id == *id));
        let queue = items
            .iter()
            .filter(|s| !self.slots.contains_key(&s.id))
            .map(|s| (s.id, library.file_path(s)))
            .collect::<Vec<_>>();
        if queue.is_empty() {
            return;
        }
        for (id, _) in &queue {
            self.slots.insert(*id, Slot::Loading);
        }
        if self.thread.is_none() {
            for (id, _) in queue {
                self.slots
                    .insert(id, Slot::Failed("the viewer could not start".into()));
            }
            return;
        }
        let (lock, condvar) = &*self.wanted;
        let mut wanted = lock.lock().unwrap_or_else(PoisonError::into_inner);
        // What is no longer wanted is dropped, so it isn't decoded for nothing.
        wanted.queue = queue;
        condvar.notify_one();
    }

    pub fn receive(&mut self) {
        while let Ok(done) = self.done.try_recv() {
            match done {
                Done::Level {
                    id,
                    texture,
                    size,
                    elapsed,
                } => match self.slots.get_mut(&id) {
                    Some(Slot::Ready(decoded)) => decoded.levels.push(texture),
                    Some(slot @ Slot::Loading) => {
                        tracing::debug!(id, ?elapsed, "viewer image decoded");
                        #[allow(clippy::cast_precision_loss)]
                        let size = egui::vec2(size[0] as f32, size[1] as f32);
                        *slot = Slot::Ready(Decoded {
                            levels: vec![texture],
                            size,
                        });
                    }
                    // No longer wanted.
                    _ => {}
                },
                Done::Failed { id, error } => {
                    if let Some(slot) = self.slots.get_mut(&id) {
                        *slot = Slot::Failed(error);
                    }
                }
            }
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.wanted;
        lock.lock().unwrap_or_else(PoisonError::into_inner).stop = true;
        condvar.notify_one();
        // Not joined: a decode in progress finishes on its own and its
        // result is dropped.
        drop(self.thread.take());
    }
}

fn worker(ctx: &egui::Context, wanted: &(Mutex<Wanted>, Condvar), tx: &mpsc::Sender<Done>) {
    let (lock, condvar) = wanted;
    loop {
        let (id, path) = {
            let mut w = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if w.stop {
                    return;
                }
                if !w.queue.is_empty() {
                    break w.queue.remove(0);
                }
                w = condvar.wait(w).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let start = Instant::now();
        let send = |done| {
            let sent = tx.send(done).is_ok();
            ctx.request_repaint();
            sent
        };
        let image = match thumbs::render_source(&path) {
            Ok(image) => image,
            Err(e) => {
                send(Done::Failed {
                    id,
                    error: e.to_string(),
                });
                continue;
            }
        };
        let size = [image.width(), image.height()];
        // Over the GPU's limit, the largest texture is scaled down to fit.
        let max_side = u32::try_from(ctx.input(|i| i.max_texture_side)).unwrap_or(u32::MAX);
        let mut level = if size[0] > max_side || size[1] > max_side {
            match thumbs::downscale(&image, max_side) {
                Ok(smaller) => smaller,
                Err(e) => {
                    send(Done::Failed {
                        id,
                        error: e.to_string(),
                    });
                    continue;
                }
            }
        } else {
            image
        };
        for n in 0..=LEVELS {
            let texture = upload(ctx, id, n, &level);
            if !send(Done::Level {
                id,
                texture,
                size,
                elapsed: start.elapsed(),
            }) {
                return;
            }
            let longest = level.width().max(level.height());
            if n == LEVELS || longest < 512 {
                break;
            }
            // Something else became more wanted meanwhile: do that first.
            if !lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .queue
                .is_empty()
            {
                break;
            }
            match thumbs::downscale(&level, longest / 2) {
                Ok(smaller) => level = smaller,
                Err(_) => break,
            }
        }
    }
}

fn upload(
    ctx: &egui::Context,
    id: i64,
    level: u32,
    image: &pixelpouch_library::image::RgbaImage,
) -> egui::TextureHandle {
    let size = [image.width() as usize, image.height() as usize];
    let raw = image.as_raw();
    // Screenshots are nearly always opaque, and then premultiplying changes
    // nothing; skipping it saves a third of the time on a 4K image.
    let color = if raw.chunks_exact(4).all(|p| p[3] == u8::MAX) {
        egui::ColorImage::from_rgba_premultiplied(size, raw)
    } else {
        egui::ColorImage::from_rgba_unmultiplied(size, raw)
    };
    // Pixels stay sharp when zoomed in; smooth when zoomed out.
    let options = egui::TextureOptions {
        magnification: egui::TextureFilter::Nearest,
        minification: egui::TextureFilter::Linear,
        ..egui::TextureOptions::LINEAR
    };
    ctx.load_texture(format!("viewer-{id}-{level}"), color, options)
}

/// How the image is placed in the view.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Zoom {
    /// As large as fits, but never larger than its own size.
    Fit,
    /// Screen pixels per image pixel, with the image's centre this far
    /// from the view's centre, in points.
    Scale { scale: f32, pan: egui::Vec2 },
}

impl Zoom {
    const ACTUAL: Self = Self::Scale {
        scale: 1.0,
        pan: egui::Vec2::ZERO,
    };
}

/// What the toolbar and keys asked for this frame.
#[derive(Debug, Default)]
struct Input {
    action: Option<ViewerAction>,
    /// Go to the screenshot at this index.
    target: Option<usize>,
    zoom_by: Option<f32>,
}

/// The library the viewer steps through.
#[derive(Debug)]
pub struct Browse<'a> {
    pub grid: &'a mut Grid,
    pub library: &'a Library,
    pub thumbs: &'a mut Thumbnails,
    pub loader: &'a mut Loader,
    pub labels: &'a Labels,
}

/// What the viewer asks of the app.
#[derive(Debug)]
pub enum ViewerAction {
    Close,
    Command(Command),
}

/// The parts of a screenshot's details that match the search.
#[derive(Debug, Default)]
struct Matches {
    app: Vec<Range<usize>>,
    title: Vec<Range<usize>>,
    path: Vec<Range<usize>>,
    category: Vec<Range<usize>>,
    /// Of each tag, in the order they are shown.
    tags: Vec<Vec<Range<usize>>>,
}

impl Matches {
    fn find(search: &Search, s: &Screenshot, labels: &Labels, tags: &[i64]) -> Self {
        // Only the file's name is searched, not its folder.
        let name_at = s.path.rfind('/').map_or(0, |i| i + 1);
        let category = s.category.and_then(|c| labels.get(Kind::Category, c));
        let mut texts = vec![
            (Field::App, s.source_app.as_deref().unwrap_or_default()),
            (Field::Other, s.window_title.as_deref().unwrap_or_default()),
            (Field::Other, &s.path[name_at..]),
            (Field::Category, category.map_or("", |c| &c.name)),
        ];
        texts.extend(shown_tags(labels, tags).map(|t| (Field::Tag, t.name.as_str())));
        let mut found = search
            .highlight(&texts)
            .inspect_err(|e| tracing::warn!(error = %e, "could not mark what matched"))
            .unwrap_or_default()
            .into_iter();
        let mut next = || found.next().unwrap_or_default();
        Self {
            app: next(),
            title: next(),
            path: next()
                .into_iter()
                .map(|r| r.start + name_at..r.end + name_at)
                .collect(),
            category: next(),
            tags: found.collect(),
        }
    }
}

/// The tags with these ids, as shown in the details panel.
fn shown_tags<'a>(
    labels: &'a Labels,
    tags: &'a [i64],
) -> impl Iterator<Item = &'a pixelpouch_library::Label> {
    tags.iter().filter_map(|t| labels.get(Kind::Tag, *t))
}

/// The tags of a screenshot and what in its details matches the search.
#[derive(Debug)]
struct Details {
    /// Whose, as of which reading of the labels.
    of: (i64, u64),
    search: Search,
    tags: Vec<i64>,
    matches: Matches,
    /// The text in it, if that was read.
    text: Option<String>,
}

/// The viewer, open on one screenshot.
pub struct Viewer {
    current: Screenshot,
    /// Where `current` is in the grid's order.
    index: usize,
    zoom: Zoom,
    /// When the screenshot shown was asked for, until it is on screen.
    asked: Option<Instant>,
    /// The rest of the details of the screenshot shown.
    details: Option<Details>,
    tag_entry: TagEntry,
}

impl std::fmt::Debug for Viewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Viewer")
            .field("current", &self.current.id)
            .field("index", &self.index)
            .field("zoom", &self.zoom)
            .finish_non_exhaustive()
    }
}

impl Viewer {
    /// Opens the viewer on the screenshot with this id, if the grid has it.
    pub fn open(grid: &Grid, id: i64) -> Option<Self> {
        let index = grid.index_of(id)?;
        Some(Self {
            current: grid.loaded(index)?.clone(),
            index,
            zoom: Zoom::Fit,
            asked: Some(Instant::now()),
            details: None,
            tag_entry: TagEntry::default(),
        })
    }

    /// Follows the grid after it was reloaded: the same screenshot if it is
    /// still there, else the one that took its place. `false` if the
    /// library is now empty.
    fn sync(&mut self, grid: &mut Grid, library: &Library, count: usize) -> bool {
        if count == 0 {
            return false;
        }
        if let Some(index) = grid.index_of(self.current.id) {
            self.index = index;
            // Changes such as a star come with the reread grid.
            if let Some(s) = grid.get(library, index)
                && *s != self.current
            {
                self.current = s.clone();
            }
            return true;
        }
        // Deleted: show what is now in its place.
        self.index = self.index.min(count - 1);
        match grid.get(library, self.index) {
            Some(s) => {
                self.current = s.clone();
                self.zoom = Zoom::Fit;
                true
            }
            None => false,
        }
    }

    /// The text in this screenshot was read just now.
    pub fn text_read(&mut self, id: i64) {
        if self.current.id == id {
            self.details = None;
        }
    }

    fn go(&mut self, grid: &mut Grid, library: &Library, index: usize) {
        if index == self.index {
            return;
        }
        if let Some(s) = grid.get(library, index) {
            self.current = s.clone();
            self.index = index;
            self.zoom = Zoom::Fit;
            self.asked = Some(Instant::now());
            grid.select_only(self.current.id);
        }
    }

    /// Draws the viewer into `ui`. `keys` is whether it may take keyboard
    /// input (not while a dialog is open).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        library: Browse<'_>,
        show_details: &mut bool,
        keys: bool,
    ) -> Option<ViewerAction> {
        let Browse {
            grid,
            library,
            thumbs,
            loader,
            labels,
        } = library;
        let count = grid.len(library);
        if !self.sync(grid, library, count) {
            return Some(ViewerAction::Close);
        }

        // The one shown first, then the next older and newer.
        let neighbours: Vec<Screenshot> = [self.index + 1, self.index.wrapping_sub(1)]
            .into_iter()
            .filter(|&i| i < count)
            .filter_map(|i| grid.get(library, i).cloned())
            .collect();
        let mut wanted = vec![&self.current];
        wanted.extend(neighbours.iter());
        loader.want(library, &wanted);
        loader.receive();

        let mut input = self.toolbar(ui, count, show_details);
        if keys && !ui.ctx().egui_wants_keyboard_input() {
            self.keyboard(ui, count, show_details, &mut input);
        }
        if let Some(index) = input.target {
            self.go(grid, library, index);
        }
        if *show_details {
            let of = (self.current.id, labels.generation);
            let known = self
                .details
                .take()
                .filter(|d| d.of == of && d.search == *grid.search());
            let known = known.unwrap_or_else(|| {
                let tags = library
                    .tags_of(&[self.current.id])
                    .inspect_err(|e| tracing::warn!(error = %e, "could not read tags"))
                    .unwrap_or_default()
                    .remove(&self.current.id)
                    .unwrap_or_default();
                let search = grid.search().clone();
                let matches = Matches::find(&search, &self.current, labels, &tags);
                let text = library
                    .recognized_text(self.current.id)
                    .inspect_err(|e| tracing::warn!(error = %e, "could not read the text"))
                    .unwrap_or_default()
                    .map(|t| t.text());
                Details {
                    of,
                    search,
                    tags,
                    matches,
                    text,
                }
            });
            let known = &*self.details.insert(known);
            let entry = &mut self.tag_entry;
            egui::Panel::right("viewer-details")
                .resizable(true)
                .default_size(240.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if let Some(a) = details(ui, &self.current, labels, known, entry) {
                            input.action = Some(a);
                        }
                    });
                });
        }
        self.canvas(ui, thumbs, loader, input.zoom_by);
        input.action
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, count: usize, show_details: &mut bool) -> Input {
        let mut input = Input::default();
        ui.horizontal(|ui| {
            if ui
                .button("‹ Library")
                .on_hover_text("Back to the grid (Esc)")
                .clicked()
            {
                input.action = Some(ViewerAction::Close);
            }
            ui.separator();
            if ui
                .add_enabled(self.index > 0, egui::Button::new("‹"))
                .on_hover_text("Previous (Left arrow)")
                .clicked()
            {
                input.target = Some(self.index - 1);
            }
            ui.label(format!("{} of {count}", self.index + 1));
            if ui
                .add_enabled(self.index + 1 < count, egui::Button::new("›"))
                .on_hover_text("Next (Right arrow)")
                .clicked()
            {
                input.target = Some(self.index + 1);
            }
            ui.separator();
            if ui.button("−").on_hover_text("Zoom out (-)").clicked() {
                input.zoom_by = Some(1.0 / ZOOM_STEP);
            }
            if ui.button("+").on_hover_text("Zoom in (+)").clicked() {
                input.zoom_by = Some(ZOOM_STEP);
            }
            if ui
                .selectable_label(self.zoom == Zoom::Fit, "Fit")
                .on_hover_text("Fit to the window (0)")
                .clicked()
            {
                self.zoom = Zoom::Fit;
            }
            if ui.button("1:1").on_hover_text("Actual size (1)").clicked() {
                self.zoom = Zoom::ACTUAL;
            }
            ui.separator();
            if star_button(ui, self.current.favourite).clicked() {
                input.action = Some(ViewerAction::Command(Command::Favourite(
                    vec![self.current.clone()],
                    !self.current.favourite,
                )));
            }
            ui.toggle_value(show_details, "Details")
                .on_hover_text("Show the details panel (I)");
        });
        input
    }

    /// Esc closes; arrows, Page Up/Down, Space, Home and End move; + - 0 1
    /// zoom; I toggles the details; Ctrl+C, Ctrl+Shift+C (copy the text),
    /// Delete, F and T act on the image.
    fn keyboard(
        &mut self,
        ui: &egui::Ui,
        count: usize,
        show_details: &mut bool,
        input: &mut Input,
    ) {
        use egui::Key;
        let pressed = |key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let shift_pressed = |key| ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, key));
        if pressed(Key::Escape) {
            input.action = Some(ViewerAction::Close);
        }
        if pressed(Key::ArrowLeft) || pressed(Key::PageUp) {
            input.target = self.index.checked_sub(1);
        }
        if pressed(Key::ArrowRight) || pressed(Key::PageDown) || pressed(Key::Space) {
            input.target = Some((self.index + 1).min(count - 1));
        }
        if pressed(Key::Home) {
            input.target = Some(0);
        }
        if pressed(Key::End) {
            input.target = Some(count - 1);
        }
        if pressed(Key::Plus) || pressed(Key::Equals) || shift_pressed(Key::Equals) {
            input.zoom_by = Some(ZOOM_STEP);
        }
        if pressed(Key::Minus) {
            input.zoom_by = Some(1.0 / ZOOM_STEP);
        }
        if pressed(Key::Num0) {
            self.zoom = Zoom::Fit;
        }
        if pressed(Key::Num1) {
            self.zoom = Zoom::ACTUAL;
        }
        if pressed(Key::I) {
            *show_details = !*show_details;
        }
        if ui.input_mut(|i| i.consume_shortcut(&library_actions::UNDO)) {
            input.action = Some(ViewerAction::Command(Command::UndoDelete));
        }
        let current = || vec![self.current.clone()];
        if library_actions::copy_requested(ui) {
            input.action = Some(ViewerAction::Command(Command::Copy(current())));
        }
        if ui.input_mut(|i| i.consume_shortcut(&COPY_TEXT)) {
            input.action = Some(ViewerAction::Command(Command::CopyText(self.current.id)));
        }
        if pressed(Key::Delete) {
            input.action = Some(ViewerAction::Command(Command::Delete(current())));
        }
        if pressed(Key::F) {
            input.action = Some(ViewerAction::Command(Command::Favourite(
                current(),
                !self.current.favourite,
            )));
        }
        if pressed(Key::T) {
            input.action = Some(ViewerAction::Command(Command::EditTags(vec![
                self.current.id,
            ])));
        }
    }

    /// The image itself, filling the rest of `ui`.
    fn canvas(
        &mut self,
        ui: &mut egui::Ui,
        thumbs: &mut Thumbnails,
        loader: &Loader,
        zoom_by: Option<f32>,
    ) {
        // Not focusable, so the viewer's keys keep working after a click.
        let (rect, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::CLICK | egui::Sense::DRAG);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);

        let ppp = ui.ctx().pixels_per_point();
        let decoded = match loader.slots.get(&self.current.id) {
            Some(Slot::Ready(decoded)) => Some(decoded),
            Some(Slot::Failed(error)) => {
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("This screenshot can't be shown: {error}"),
                    egui::FontId::proportional(14.0),
                    ui.visuals().error_fg_color,
                );
                return;
            }
            _ => None,
        };
        #[allow(clippy::cast_precision_loss)]
        let size = decoded.map_or_else(
            || {
                egui::vec2(
                    self.current.width.max(1) as f32,
                    self.current.height.max(1) as f32,
                )
            },
            |d| d.size,
        );

        // Image pixels to points: 1:1 means one image pixel per screen pixel.
        let fit_scale = (rect.width() / size.x)
            .min(rect.height() / size.y)
            .min(1.0 / ppp)
            * ppp;
        let (scale, pan) = Self::interact(
            &mut self.zoom,
            ui,
            &response,
            rect,
            size,
            fit_scale,
            zoom_by,
        );
        let slack = ((size * (scale / ppp) - rect.size()) * 0.5).max(egui::Vec2::ZERO);
        let shown = size * (scale / ppp);
        if response.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if response.hovered() && slack != egui::Vec2::ZERO {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }

        let image_rect = egui::Rect::from_center_size(rect.center() + pan, shown);
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        let texture = decoded.map(|d| {
            // The smallest copy that still has a texel per screen pixel.
            let wanted = shown.x * ppp;
            d.levels
                .iter()
                .rev()
                .find(|t| t.size_vec2().x >= wanted)
                .unwrap_or(&d.levels[0])
        });
        if let Some(texture) = texture {
            painter.image(texture.id(), image_rect, uv, egui::Color32::WHITE);
            if let Some(asked) = self.asked.take() {
                tracing::debug!(id = self.current.id, elapsed = ?asked.elapsed(), "viewer image shown");
            }
        } else if let Ok(Some(thumb)) = thumbs.get(&self.current) {
            // Still decoding: the thumbnail, stretched.
            painter.image(thumb.id(), image_rect, uv, egui::Color32::WHITE);
        } else {
            painter.rect_filled(image_rect, 0.0, ui.visuals().faint_bg_color);
        }
        if decoded.is_none() {
            painter.text(
                rect.right_bottom() - egui::vec2(8.0, 8.0),
                egui::Align2::RIGHT_BOTTOM,
                "Loading…",
                egui::FontId::proportional(12.0),
                ui.visuals().weak_text_color(),
            );
        }
        painter.text(
            rect.left_bottom() + egui::vec2(8.0, -8.0),
            egui::Align2::LEFT_BOTTOM,
            format!("{:.0}%", scale * 100.0),
            egui::FontId::proportional(12.0),
            ui.visuals().weak_text_color(),
        );
    }

    /// Zooming and panning with the mouse; returns the scale (screen pixels
    /// per image pixel) and pan to draw with.
    fn interact(
        zoom: &mut Zoom,
        ui: &egui::Ui,
        response: &egui::Response,
        rect: egui::Rect,
        size: egui::Vec2,
        fit_scale: f32,
        zoom_by: Option<f32>,
    ) -> (f32, egui::Vec2) {
        let ppp = ui.ctx().pixels_per_point();
        let (mut scale, mut pan) = match *zoom {
            Zoom::Fit => (fit_scale, egui::Vec2::ZERO),
            Zoom::Scale { scale, pan } => (scale, pan),
        };
        // Zoom about the pointer (or the centre for keys and buttons).
        let wheel = if response.hovered() {
            ui.input(|i| {
                i.zoom_delta() * (i.smooth_scroll_delta.y / WHEEL_POINTS_PER_DOUBLING).exp2()
            })
        } else {
            1.0
        };
        let factor = zoom_by.unwrap_or(1.0) * wheel;
        let mut about = None;
        if (factor - 1.0).abs() > f32::EPSILON {
            about = Some(if zoom_by.is_some() {
                rect.center()
            } else {
                response.hover_pos().unwrap_or(rect.center())
            });
        }
        if response.double_clicked() {
            // Between fitting and actual size, about the pointer.
            let target = if (scale - 1.0).abs() < 1e-3 {
                fit_scale
            } else {
                1.0
            };
            about = response.interact_pointer_pos();
            if let Some(p) = about {
                let image_point = (p - rect.center() - pan) / (scale / ppp);
                scale = target;
                pan = p - rect.center() - image_point * (scale / ppp);
            }
            about = None;
            *zoom = Zoom::Scale { scale, pan };
        }
        if let Some(p) = about {
            let new_scale = (scale * factor).clamp(MIN_ZOOM, MAX_ZOOM);
            let image_point = (p - rect.center() - pan) / (scale / ppp);
            pan = p - rect.center() - image_point * (new_scale / ppp);
            scale = new_scale;
            *zoom = Zoom::Scale { scale, pan };
        }
        if response.dragged() {
            pan += response.drag_delta();
            *zoom = Zoom::Scale { scale, pan };
        }
        // Keep the image in view: centred along an axis it fits in, and
        // with no gap at the edges along one it doesn't.
        let shown = size * (scale / ppp);
        let slack = ((shown - rect.size()) * 0.5).max(egui::Vec2::ZERO);
        pan = pan.clamp(-slack, slack);
        if let Zoom::Scale { pan: p, .. } = zoom {
            *p = pan;
        }
        (scale, pan)
    }
}

/// A button with a star, gold when `favourite`.
fn star_button(ui: &mut egui::Ui, favourite: bool) -> egui::Response {
    let size = egui::vec2(ui.spacing().interact_size.y, ui.spacing().interact_size.y);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let visuals = ui.style().interact(&response);
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, visuals.corner_radius, visuals.weak_bg_fill);
    }
    let star = rect.shrink(3.0);
    if favourite {
        library_grid::paint_star(
            ui.painter(),
            star,
            Some(library_grid::STAR_COLOR),
            egui::Stroke::NONE,
        );
    } else {
        library_grid::paint_star(ui.painter(), star, None, visuals.fg_stroke);
    }
    response.on_hover_text(if favourite {
        "Remove from favourites (F)"
    } else {
        "Add to favourites (F)"
    })
}

/// The details panel: when, where from, how big, and its category and
/// tags, which can be changed here. What the search matched is marked.
fn details(
    ui: &mut egui::Ui,
    s: &Screenshot,
    labels: &Labels,
    known: &Details,
    entry: &mut TagEntry,
) -> Option<ViewerAction> {
    let mut action = None;
    ui.add_space(4.0);
    ui.strong("Details");
    ui.add_space(4.0);
    let Details { tags, matches, .. } = known;
    let marked_row = |ui: &mut egui::Ui, name: &str, value: &str, marks: &[Range<usize>]| {
        ui.label(egui::RichText::new(name).weak());
        ui.add(egui::Label::new(highlighted(ui, value, marks)).wrap());
        ui.end_row();
    };
    let row = |ui: &mut egui::Ui, name: &str, value: &str| marked_row(ui, name, value, &[]);
    egui::Grid::new("viewer-details-grid")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .striped(false)
        .show(ui, |ui| {
            row(ui, "Captured", &format_time(s.captured_at));
            let or_none = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".to_owned());
            marked_row(ui, "App", &or_none(&s.source_app), &matches.app);
            marked_row(ui, "Window", &or_none(&s.window_title), &matches.title);
            row(ui, "Size", &format!("{} × {} px", s.width, s.height));
            row(ui, "File size", &format_bytes(s.file_size));
            row(
                ui,
                "Taken as",
                match s.mode {
                    pixelpouch_library::CaptureMode::Region => "Region",
                    pixelpouch_library::CaptureMode::Window => "Window",
                    pixelpouch_library::CaptureMode::FullScreen => "Full screen",
                    pixelpouch_library::CaptureMode::Imported => "Imported image",
                },
            );
            row(ui, "Favourite", if s.favourite { "Yes" } else { "No" });
            if let Some(edited) = s.edited_at {
                row(ui, "Edited", &format_time(edited));
            }
            marked_row(ui, "File", &s.path, &matches.path);
        });
    ui.add_space(10.0);
    ui.strong("Category");
    let category = s.category.and_then(|c| labels.get(Kind::Category, c));
    let response = egui::ComboBox::from_id_salt("viewer-category")
        .width(ui.available_width() - 8.0)
        .selected_text(category.map_or("None".into(), |c| {
            highlighted(ui, &c.name, &matches.category)
        }))
        .show_ui(ui, |ui| {
            library_labels::category_menu(ui, labels, s.category)
        });
    if let Some(c) = category {
        let r = response.response.rect;
        library_labels::paint_dot(
            ui.painter(),
            egui::pos2(r.right() - 30.0, r.center().y),
            5.0,
            c.color,
        );
    }
    match response.inner.flatten() {
        Some(CategoryPick::Set(c)) => action = Some(Command::SetCategory(vec![s.id], c)),
        Some(CategoryPick::New) => action = Some(Command::NewCategory(vec![s.id])),
        None => {}
    }
    ui.add_space(10.0);
    ui.strong("Tags");
    ui.horizontal_wrapped(|ui| {
        for (i, t) in shown_tags(labels, tags).enumerate() {
            let marks = matches.tags.get(i).map_or(&[][..], Vec::as_slice);
            let name = highlighted(ui, &t.name, marks);
            let color = library_labels::color32(t.color);
            if library_labels::color_chip(ui, &t.name, name, color, None, true) {
                action = Some(Command::RemoveTag(vec![s.id], t.id));
            }
        }
    });
    if let Some(name) = entry.show(ui, egui::Id::unique("viewer-tag-entry"), &labels.tags, tags) {
        action = Some(Command::AddTag(vec![s.id], name));
    }
    ui.add_space(8.0);
    action = file_buttons(ui, s, known.text.as_deref()).or(action);
    action.map(ViewerAction::Command)
}

/// The buttons under the details, for the screenshot itself. `text` is what
/// was read in it, if that was done.
fn file_buttons(ui: &mut egui::Ui, s: &Screenshot, text: Option<&str>) -> Option<Command> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if ui.button("Copy").clicked() {
            action = Some(Command::Copy(vec![s.clone()]));
        }
        let has_text = text.is_some_and(|t| !t.is_empty());
        if ui
            .add_enabled(has_text, egui::Button::new("Copy text"))
            .on_hover_text(format!(
                "Copy the text in the screenshot ({})",
                ui.ctx().format_shortcut(&COPY_TEXT)
            ))
            .on_disabled_hover_text(no_text(text.is_some()))
            .clicked()
        {
            action = Some(Command::CopyText(s.id));
        }
        if ui.button("Show file").clicked() {
            action = Some(Command::Reveal(vec![s.clone()]));
        }
        if ui.button("Delete…").clicked() {
            action = Some(Command::Delete(vec![s.clone()]));
        }
    });
    action
}

/// Why there is no text to copy from a screenshot, which was `read` or not.
pub fn no_text(read: bool) -> &'static str {
    if read {
        "No text was found in this screenshot."
    } else {
        "The text in this screenshot hasn't been read yet."
    }
}

/// A capture time in the local time zone, e.g. "2026-12-21 14:53:07".
pub fn format_time(t: std::time::SystemTime) -> String {
    jiff::Timestamp::try_from(t).map_or_else(
        |_| "unknown".to_owned(),
        |ts| {
            ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        },
    )
}

/// A file size for people: "834 KB", "3.2 MB".
pub fn format_bytes(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    if bytes < 1000 {
        format!("{bytes} B")
    } else if b < 1e6 {
        format!("{:.0} KB", b / 1e3)
    } else if b < 1e9 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.1} GB", b / 1e9)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(format_bytes(12), "12 B");
        assert_eq!(format_bytes(834_000), "834 KB");
        assert_eq!(format_bytes(3_240_000), "3.2 MB");
    }
}
