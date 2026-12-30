//! The editor: one screenshot with its annotations, a toolbar, and saving
//! what was changed by itself. Videos open here too, and are played. It also steps to the other screenshots in the
//! library, and shows the details of this one at the right and the newest
//! ones at the bottom.
//!
//! What the pointer and keys do to the annotations is in
//! [`pixelpouch_editor::Editor`]; this hands it their input, and shows the
//! result.

use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use pixelpouch_core::settings::{AnnotationLooks, LibraryView, PlaybackOptions};
use pixelpouch_editor::document::BLOCKS;
use pixelpouch_editor::editor::main_color;
use pixelpouch_editor::render::flatten;
use pixelpouch_editor::text::SIZES;
use pixelpouch_editor::{
    Change, Color, Document, Editor, Ends, Handle, Head, Hover, Lettering, Look, Point, Rect,
    Shape, Step, Tool,
};
use pixelpouch_library::image::RgbaImage;
use pixelpouch_library::thumbs::{self, THUMB_SIZE};
use pixelpouch_library::{Library, Screenshot, annotations};

use crate::editor_canvas::Canvas;
use crate::editor_details::{self, COPY_TEXT, DetailsPanel};
use crate::editor_note::Note;
use crate::editor_recent::Recent;
use crate::editor_video::{self, Video};
use crate::icons::{self, Icon, icon};
use crate::image_loader::ImageLoader;
use crate::library_actions::{self, Command};
use crate::library_grid::Grid;
use crate::library_labels::Labels;
use crate::share::{CAN_DRAG, SAVE_AS, Share};
use crate::theme;
use crate::thumbnails::Thumbnails;
use crate::zoom::{Moves, View, ZOOM_STEP, Zoom};

/// Changes are saved once there were none for this long.
pub const SAVE_AFTER: Duration = Duration::from_millis(600);
/// How long to wait after saving failed before trying again.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);
/// Room around the image when it fits, for the handles at its edges.
const MARGIN: f32 = 12.0;
/// How close to something the pointer has to be, in points.
const REACH: f32 = 6.0;
/// How far the pointer moves at least to drag something, in points.
const SLOP: f32 = 3.0;
/// Half the side of a handle, in points.
const HANDLE: f32 = 4.0;
/// How many pixels the arrow keys move things with Shift.
const BIG_NUDGE: f32 = 10.0;

/// Each tool with its icon, its name, its key and what it does.
const TOOLS: [(Tool, Icon, &str, egui::Key, &str); 9] = [
    (
        Tool::Select,
        Icon::MousePointer2,
        "Select",
        egui::Key::V,
        "Select, move and resize",
    ),
    (
        Tool::Arrow,
        Icon::MoveUpRight,
        "Arrow",
        egui::Key::A,
        "Draw an arrow, from its tail to its tip; with Shift, in steps of 45°",
    ),
    (
        Tool::Box,
        Icon::Square,
        "Box",
        egui::Key::B,
        "Draw a box, from corner to corner; with Shift, a square",
    ),
    (
        Tool::Ellipse,
        Icon::Circle,
        "Ellipse",
        egui::Key::E,
        "Draw an ellipse; with Shift, a circle",
    ),
    (
        Tool::Freehand,
        Icon::LineSquiggle,
        "Draw",
        egui::Key::D,
        "Draw by hand; a click makes a dot",
    ),
    (
        Tool::Highlight,
        Icon::Highlighter,
        "Highlight",
        egui::Key::H,
        "Mark an area like a marker pen",
    ),
    (
        Tool::Text,
        Icon::Type,
        "Text",
        egui::Key::T,
        "Click to write there, or in text that is there already",
    ),
    (
        Tool::Pixelate,
        Icon::Grid3x3,
        "Pixelate",
        egui::Key::P,
        "Make an area unreadable. For passwords and the like, a filled box is safer: large \
         or simple text can sometimes be guessed from the squares.",
    ),
    (
        Tool::Crop,
        Icon::Crop,
        "Crop",
        egui::Key::C,
        "Show only a part of the screenshot; nothing is lost, and it can be changed or reset \
         at any time",
    ),
];

/// How round corners can be made, in pixels of the screenshot.
const CORNERS: std::ops::RangeInclusive<f32> = 0.0..=100.0;
/// How opaque a box's fill is at first.
const FILL_ALPHA: u8 = 0x40;
/// The keys that move the selection, and where to.
const ARROWS: [(egui::Key, f32, f32); 4] = [
    (egui::Key::ArrowLeft, -1.0, 0.0),
    (egui::Key::ArrowRight, 1.0, 0.0),
    (egui::Key::ArrowUp, 0.0, -1.0),
    (egui::Key::ArrowDown, 0.0, 1.0),
];
/// The line widths to choose from, in pixels of the screenshot.
const WIDTHS: std::ops::RangeInclusive<f32> = 1.0..=40.0;
/// Colours that stand out on most screenshots, one of them being that of
/// [`pixelpouch_editor::Style::for_size`].
const PALETTE: [(&str, [u8; 3]); 7] = [
    ("Red", [0xe5, 0x34, 0x3d]),
    ("Orange", [0xf5, 0x8a, 0x07]),
    ("Yellow", [0xfa, 0xd0, 0x2c]),
    ("Green", [0x2b, 0xa8, 0x4a]),
    ("Blue", [0x2f, 0x80, 0xed]),
    ("Black", [0x1a, 0x1a, 0x1a]),
    ("White", [0xff, 0xff, 0xff]),
];

const ACCENT: egui::Color32 = egui::Color32::from_rgb(0x2f, 0x80, 0xed);

/// The screenshot and its annotations, once they are read.
#[derive(Debug)]
struct Open {
    canvas: Canvas,
    editor: Editor,
    /// The part of the image that was shown last.
    shown: Rect,
    /// The annotations as they are on disk.
    saved: Document,
    /// Those last seen, and since when they are like that.
    seen: Document,
    since: Instant,
    /// Why they could not be saved, and when that was.
    failed: Option<(String, Instant)>,
}

#[derive(Debug)]
enum State {
    Loading,
    Open(Box<Open>),
    Video(Box<Video>),
    Failed(String),
}

/// The editor, on one screenshot.
#[derive(Debug)]
pub struct EditorPage {
    screenshot: Screenshot,
    state: State,
    zoom: Zoom,
    /// Go between fitting the view and actual size, about this point.
    toggle_zoom_at: Option<egui::Pos2>,
    /// Where the screenshot is in the grid's order, or was before it no
    /// longer matched the search and filters.
    index: usize,
    /// Play it once it is open, if it is a video.
    play: bool,
    details: DetailsPanel,
    note: Note,
    /// A text field or menu had the keyboard in the last frame. An Esc now
    /// is for that.
    keys_elsewhere: bool,
}

/// The library around the screenshot in the editor.
#[derive(Debug)]
pub struct Around<'a> {
    pub library: &'a Library,
    /// In the order of this, others are stepped to.
    pub grid: &'a mut Grid,
    pub labels: &'a Labels,
    pub thumbs: &'a mut Thumbnails,
    pub loader: &'a mut ImageLoader,
    pub recent: &'a mut Recent,
}

/// What is kept from one screenshot to the next, and changed here.
#[derive(Debug)]
pub struct Kept<'a> {
    /// Which panels to show.
    pub view: &'a mut LibraryView,
    /// How new annotations look.
    pub looks: &'a mut AnnotationLooks,
    /// What draws them.
    pub tool: &'a mut Tool,
    pub playback: &'a mut PlaybackOptions,
}

/// Where the screenshot is among the others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Place {
    /// `None` if it isn't among them, as it doesn't match the search.
    index: Option<usize>,
    count: usize,
    previous: Option<usize>,
    next: Option<usize>,
    first: Option<usize>,
    last: Option<usize>,
}

impl Place {
    /// `last` is where it was when it was last there.
    fn new(index: Option<usize>, last: usize, count: usize) -> Self {
        let at = index.unwrap_or(last).min(count);
        // What came after it is now in its place.
        let next = at + usize::from(index.is_some());
        Self {
            index,
            count,
            previous: at.checked_sub(1),
            next: (next < count).then_some(next),
            first: (count > 0).then_some(0),
            last: count.checked_sub(1),
        }
    }

    fn target(self, to: Go) -> Option<usize> {
        let target = match to {
            Go::Previous => self.previous,
            Go::Next => self.next,
            Go::First => self.first,
            Go::Last => self.last,
        };
        target.filter(|t| self.index != Some(*t))
    }
}

/// Another screenshot to go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Go {
    Previous,
    Next,
    First,
    Last,
}

impl Open {
    fn is_unsaved(&self) -> bool {
        *self.editor.document() != self.saved
    }

    /// Says whether everything is saved.
    fn status(&self, ui: &mut egui::Ui) {
        if let Some((error, _)) = &self.failed {
            ui.colored_label(ui.visuals().error_fg_color, "Not saved")
                .on_hover_text(format!("{error}. Trying again every few seconds."));
        } else if self.is_unsaved() {
            ui.weak("Saving…");
        } else if !self.saved.is_empty() {
            ui.weak("Saved")
                .on_hover_text("Kept next to the screenshot, which stays as it was taken");
        }
        if self.saved.has_unknown() {
            ui.colored_label(ui.visuals().warn_fg_color, "Some annotations aren't shown")
                .on_hover_text("They are from a newer PixelPouch, and are kept as they are.");
        }
    }
}

/// What the editor leaves to the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// Copy the screenshot as it is now, or save a copy.
    Share(Share),
    /// Copy this text, which stands for so many annotations.
    CopyObjects(String, usize),
    /// Drag it into another app; the mouse button is down.
    DragOut,
    /// Something else done to a screenshot in the library.
    Command(Command),
}

/// Something chosen in the toolbar or by a key.
#[derive(Debug, Clone, PartialEq)]
enum Action {
    Ask(Asked),
    Go(Go),
    Favourite,
    ToggleDetails,
    ToggleRecent,
    CopyText,
    Tool(Tool),
    Undo,
    Redo,
    ZoomBy(f32),
    Zoom(Zoom),
    Delete,
    Copy,
    Paste(String),
    Duplicate,
    Forward,
    Backward,
    ToFront,
    ToBack,
    SelectAll,
    /// Crop to the frame, or type in the selected text.
    Confirm,
    Uncrop,
    Nudge(f32, f32),
    Cancel,
    Restyle(Change),
}

impl Action {
    /// Whether it is about what is on the image, or opens another one, so
    /// that the keys are no longer for the strip of recent screenshots.
    fn is_for_image(&self) -> bool {
        !matches!(
            self,
            Self::Ask(_)
                | Self::Favourite
                | Self::ToggleDetails
                | Self::ToggleRecent
                | Self::CopyText
                | Self::ZoomBy(_)
                | Self::Zoom(_)
        )
    }
}

const UNDO: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);
const REDO: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Y);
const REDO_TOO: egui::KeyboardShortcut = egui::KeyboardShortcut::new(
    egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
    egui::Key::Z,
);
const DUPLICATE: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::D);
const SELECT_ALL: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A);
const FORWARD: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::CloseBracket);
const BACKWARD: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::OpenBracket);

impl EditorPage {
    /// Opens a screenshot, which is read in the background once it is shown.
    pub fn open(screenshot: Screenshot) -> Self {
        Self {
            screenshot,
            state: State::Loading,
            zoom: Zoom::Fit,
            toggle_zoom_at: None,
            index: 0,
            play: false,
            details: DetailsPanel::default(),
            note: Note::default(),
            keys_elsewhere: false,
        }
    }

    pub fn screenshot(&self) -> &Screenshot {
        &self.screenshot
    }

    /// What the screenshot looks like now. `None` while it isn't open.
    pub fn flattened(&self) -> Option<RgbaImage> {
        let State::Open(open) = &self.state else {
            return None;
        };
        let mut image = open.canvas.base().clone();
        flatten(&mut image, open.editor.document());
        Some(image)
    }

    /// Why changes to it could not be saved, if there are any left to save.
    pub fn unsaved(&self) -> Option<&str> {
        match &self.state {
            State::Open(open) if open.is_unsaved() => {
                Some(open.failed.as_ref().map_or("", |(error, _)| error))
            }
            _ => self.note.unsaved(),
        }
    }

    /// The text in the screenshot with this id was read just now.
    pub fn text_read(&mut self, id: i64) {
        if self.screenshot.id == id {
            self.details.text_changed();
        }
    }

    /// Reads what is known about the screenshot again, after that may have
    /// changed.
    pub fn refresh(&mut self, library: &Library) {
        if let Ok(s) = library.get(self.screenshot.id)
            && s.content_hash == self.screenshot.content_hash
        {
            self.screenshot = s;
        }
    }

    /// Plays it if it is a video, once it is open.
    pub fn play(&mut self) {
        match &mut self.state {
            State::Video(video) => video.play(),
            _ => self.play = true,
        }
    }

    /// Pauses it if it is a video.
    pub fn pause(&mut self) {
        self.play = false;
        if let State::Video(video) = &mut self.state {
            video.pause();
        }
    }

    /// Closes the file of a video, so that it can be deleted or moved. It is
    /// opened again when it is shown.
    pub fn release_file(&mut self) {
        if matches!(self.state, State::Video(_))
            && let State::Video(video) = std::mem::replace(&mut self.state, State::Loading)
        {
            video.close();
        }
    }

    /// Whether there is anything on the screenshot, or it is cropped.
    pub fn is_annotated(&self) -> bool {
        matches!(&self.state, State::Open(open) if !open.editor.document().is_empty())
    }

    /// Opens it once its image is read, and has its neighbours read ahead.
    fn load(
        &mut self,
        ctx: &egui::Context,
        around: &mut Around<'_>,
        looks: &AnnotationLooks,
        tool: Tool,
    ) {
        let Around {
            library,
            grid,
            loader,
            ..
        } = around;
        if matches!(self.state, State::Loading) && self.screenshot.is_video() {
            let mut video = Video::open(ctx, library.file_path(&self.screenshot));
            if std::mem::take(&mut self.play) {
                video.play();
            }
            self.state = State::Video(Box::new(video));
        } else if matches!(self.state, State::Loading)
            && let Some(image) = loader.take(self.screenshot.id)
        {
            // The annotations are never read ahead, as they may change.
            let file = library.file_path(&self.screenshot);
            let read = image.and_then(|image| {
                let document = annotations::read(&file).map_err(|e| e.to_string())?;
                Ok((image, document))
            });
            self.state = match read {
                Err(e) => State::Failed(e),
                Ok((image, document)) => {
                    let (width, height) = image.dimensions();
                    let mut editor = Editor::new(document.clone(), width, height);
                    editor.set_looks(looks.clone());
                    editor.choose(tool);
                    State::Open(Box::new(Open {
                        canvas: Canvas::new(image, ctx.input(|i| i.max_texture_side)),
                        shown: editor.shown(),
                        editor,
                        saved: document.clone(),
                        seen: document,
                        since: Instant::now(),
                        failed: None,
                    }))
                }
            };
        }
        let place = self.place(grid, library);
        let neighbours: Vec<Screenshot> = [place.next, place.previous]
            .into_iter()
            .flatten()
            .filter_map(|i| grid.get(library, i).cloned())
            .collect();
        let mut wanted: Vec<&Screenshot> = neighbours.iter().filter(|s| !s.is_video()).collect();
        if matches!(self.state, State::Loading) {
            wanted.insert(0, &self.screenshot);
        }
        loader.want(library, &wanted);
    }

    /// Finds the screenshot in the grid's order.
    fn place(&mut self, grid: &mut Grid, library: &Library) -> Place {
        let count = grid.len(library);
        let index = grid.index_of(self.screenshot.id);
        self.index = index.unwrap_or(self.index);
        Place::new(index, self.index, count)
    }

    /// Saves changes if it is time to, or with `now` right away. Returns
    /// whether it saved any.
    pub fn save(
        &mut self,
        ctx: &egui::Context,
        mut library: Option<&mut Library>,
        now: bool,
    ) -> bool {
        let id = self.screenshot.id;
        let note = self.note.save(ctx, library.as_deref_mut(), id, now);
        self.save_annotations(ctx, library, now) || note
    }

    /// [`Self::save`], for what is on the image.
    fn save_annotations(
        &mut self,
        ctx: &egui::Context,
        library: Option<&mut Library>,
        now: bool,
    ) -> bool {
        let State::Open(open) = &mut self.state else {
            return false;
        };
        if now {
            open.editor.finish();
        }
        if !open.is_unsaved() {
            return false;
        }
        let wait = if let Some((_, at)) = &open.failed {
            RETRY_AFTER.saturating_sub(at.elapsed())
        } else if now {
            Duration::ZERO
        } else if open.editor.is_unfinished() {
            // What finishes it wakes the app up.
            return false;
        } else {
            SAVE_AFTER.saturating_sub(open.since.elapsed())
        };
        if !wait.is_zero() {
            ctx.request_repaint_after(wait);
            return false;
        }
        let Some(library) = library else {
            // The app says so already, and saves them when it is back.
            return false;
        };
        let document = open.editor.document();
        match library.save_annotations(self.screenshot.id, document, SystemTime::now()) {
            Ok(screenshot) => {
                self.screenshot = screenshot;
                if open.saved.crop != document.crop {
                    self.details.text_changed();
                }
                open.saved = document.clone();
                open.failed = None;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, id = self.screenshot.id, "could not save annotations");
                open.failed = Some((e.to_string(), Instant::now()));
                ctx.request_repaint_after(RETRY_AFTER);
                false
            }
        }
    }

    /// Finds the screenshot in `library` again after that was opened anew,
    /// rebuilt or rescanned. `false` if it isn't there any more.
    pub fn follow(&mut self, library: &Library) -> bool {
        let known = &self.screenshot;
        // By its id if it was renamed; by its path if the ids changed.
        let same = |s: &Screenshot| s.content_hash == known.content_hash;
        let found = library.get(known.id).ok().filter(same).or_else(|| {
            library
                .find(&known.path)
                .inspect_err(|e| tracing::warn!(error = %e, "could not find what is edited"))
                .ok()
                .flatten()
        });
        let Some(found) = found else {
            return false;
        };
        self.note.reload();
        if same(&found) {
            self.screenshot = found;
            match &mut self.state {
                State::Open(open) => open.failed = None,
                // It may have been renamed or moved.
                State::Video(video) if video.path() != library.file_path(&self.screenshot) => {
                    self.release_file();
                }
                _ => {}
            }
        } else {
            // The file was replaced by another image.
            let note = std::mem::take(&mut self.note);
            *self = Self {
                note,
                ..Self::open(found)
            };
        }
        true
    }

    /// Draws the page. `around` is `None` while the library isn't there.
    /// `keys` is whether it may take keyboard input. Returns what was asked of
    /// the app.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        mut around: Option<Around<'_>>,
        keys: bool,
        kept: Kept<'_>,
    ) -> Option<Asked> {
        let Kept {
            view,
            looks,
            tool,
            playback,
        } = kept;
        let mut place = Place::default();
        if let Some(around) = &mut around {
            self.load(ui.ctx(), around, looks, *tool);
            place = self.place(around.grid, around.library);
            self.note.load(around.library, self.screenshot.id);
        }
        let mut actions = Vec::new();
        self.toolbar(ui, place, view, &mut actions);
        // What is typed on the image is not for the page.
        let is_typing = matches!(&self.state, State::Open(open) if open.editor.is_typing());
        let mut delete = None;
        if keys && !is_typing && !ui.ctx().egui_wants_keyboard_input() {
            if let Some(around) = &mut around {
                delete = recent_keyboard(ui, around.recent, self.keys_elsewhere);
            }
            page_keyboard(ui, self.screenshot.is_video(), &mut actions);
            // Left for the menu that it closes, if there is one.
            let escape = !self.keys_elsewhere
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            if let State::Video(video) = &mut self.state {
                video.press(&editor_video::Key::pressed(ui), playback);
                video_keyboard(ui, &self.screenshot, &mut actions);
            }
            if let State::Open(open) = &self.state {
                let editor = &open.editor;
                let movable = editor.has_selection() || editor.cropping().is_some();
                keyboard(ui, movable, &mut actions);
                if escape {
                    actions.push(Action::Cancel);
                }
            }
        }
        if actions.contains(&Action::ToggleDetails) {
            view.show_details = !view.show_details;
        }
        if actions.contains(&Action::ToggleRecent) {
            view.show_recent = !view.show_recent;
        }
        let mut asked = None;
        if let Some(around) = &mut around {
            if !view.show_recent || actions.iter().any(Action::is_for_image) {
                around.recent.deselect();
            }
            asked = self.asked_of_library(&actions, place, around);
            let Around {
                library,
                grid,
                labels,
                thumbs,
                recent,
                ..
            } = around;
            let s = &self.screenshot;
            if view.show_recent {
                let command = recent.show(ui, library, grid.revision(), thumbs, s.id);
                asked = command.or(delete).map(Asked::Command).or(asked);
                if let State::Open(open) = &mut self.state
                    && open.editor.is_typing()
                    && recent.has_selection()
                {
                    // The keys are for the strip now.
                    open.editor.finish();
                }
            }
            if view.show_details {
                let crop = match &self.state {
                    State::Open(open) => open.editor.crop(),
                    _ => None,
                };
                let search = grid.search();
                let note = &mut self.note;
                let command = self
                    .details
                    .show(ui, s, crop, library, labels, search, note);
                asked = command.map(Asked::Command).or(asked);
            }
        }
        let on_image = if matches!(self.state, State::Video(_)) {
            self.video(ui, around, &actions, playback)
        } else {
            self.image(ui, around, keys && is_typing, &actions, looks)
        };
        if let State::Open(open) = &self.state {
            // Another screenshot isn't cropped just because this one was.
            *tool = match open.editor.tool {
                Tool::Crop => Tool::Select,
                tool => tool,
            };
        }
        let ctx = ui.ctx();
        self.keys_elsewhere = ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx);
        on_image.or(asked)
    }

    /// The first of `actions` that is about the screenshot in the library.
    fn asked_of_library(
        &self,
        actions: &[Action],
        place: Place,
        around: &mut Around<'_>,
    ) -> Option<Asked> {
        let s = &self.screenshot;
        let command = actions.iter().find_map(|action| match action {
            Action::Go(to) => {
                let target = around.grid.get(around.library, place.target(*to)?)?;
                Some(Command::Open(target.id))
            }
            Action::Favourite => Some(Command::Favourite(vec![s.clone()], !s.favourite)),
            Action::CopyText => Some(Command::CopyText(s.id)),
            _ => None,
        });
        command.map(Asked::Command)
    }

    /// The video, filling the rest of `ui`, after doing `actions`.
    fn video(
        &mut self,
        ui: &mut egui::Ui,
        around: Option<Around<'_>>,
        actions: &[Action],
        playback: &mut PlaybackOptions,
    ) -> Option<Asked> {
        let State::Video(video) = &mut self.state else {
            return None;
        };
        let (mut asked, mut zoom_by) = (None, None);
        for action in actions {
            match action {
                Action::Ask(what) => asked = Some(what.clone()),
                Action::ZoomBy(by) => zoom_by = Some(*by),
                Action::Zoom(to) => self.zoom = *to,
                _ => {}
            }
        }
        let s = &self.screenshot;
        let elsewhere = video.show(ui, &mut self.zoom, zoom_by, playback, |ui, zoom| {
            preview(ui, s, around.map(|a| a.thumbs), zoom);
        });
        if elsewhere {
            asked = Some(Asked::Command(Command::PlayElsewhere(s.clone())));
        }
        asked
    }

    /// The image, filling the rest of `ui`, after doing `actions` to what is
    /// on it. `takes_typing` is whether what is typed goes there.
    #[allow(clippy::too_many_lines)] // one short part for each action
    fn image(
        &mut self,
        ui: &mut egui::Ui,
        around: Option<Around<'_>>,
        takes_typing: bool,
        actions: &[Action],
        looks: &mut AnnotationLooks,
    ) -> Option<Asked> {
        let Self {
            screenshot,
            state,
            zoom,
            toggle_zoom_at,
            ..
        } = self;
        let mut asked = actions.iter().find_map(|action| match action {
            Action::Ask(asked) => Some(asked.clone()),
            _ => None,
        });
        let open = match state {
            State::Open(open) => open,
            State::Loading => {
                preview(ui, screenshot, around.map(|a| a.thumbs), zoom);
                return asked;
            }
            // Drawn by `video`.
            State::Video(_) => return asked,
            State::Failed(error) => {
                ui.add_space(8.0);
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("{} can't be opened: {error}.", screenshot.path),
                );
                return asked;
            }
        };
        if takes_typing {
            typing(ui, &mut open.editor);
        }
        let mut zoom_by = None;
        let editor = &mut open.editor;
        for action in actions {
            match action {
                Action::Ask(_)
                | Action::Go(_)
                | Action::Favourite
                | Action::ToggleDetails
                | Action::ToggleRecent
                | Action::CopyText => {}
                // Nothing is selected then, and the crop goes on.
                Action::Delete
                | Action::Duplicate
                | Action::Forward
                | Action::Backward
                | Action::ToFront
                | Action::ToBack
                    if editor.cropping().is_some() => {}
                Action::Tool(tool) => {
                    if *tool == Tool::Crop && editor.cropping().is_none() {
                        // To see what there is to choose from.
                        *zoom = Zoom::Fit;
                    }
                    editor.choose(*tool);
                }
                Action::Undo if !editor.can_undo() => {
                    // Perhaps of deleting the screenshot before this one.
                    asked = Some(Asked::Command(Command::UndoDelete));
                }
                Action::Undo => editor.undo(),
                Action::Redo => editor.redo(),
                Action::ZoomBy(by) => zoom_by = Some(*by),
                Action::Zoom(to) => *zoom = *to,
                Action::Delete => editor.delete(),
                Action::Copy => {
                    asked = Some(match editor.copy() {
                        Some(text) => Asked::CopyObjects(text, editor.selection().count()),
                        None => Asked::Share(Share::Copy),
                    });
                }
                Action::Paste(text) => editor.paste(text),
                Action::Duplicate => editor.duplicate(),
                Action::Forward => editor.bring_forward(),
                Action::Backward => editor.send_backward(),
                Action::ToFront => editor.bring_to_front(),
                Action::ToBack => editor.send_to_back(),
                Action::SelectAll => editor.select_all(),
                Action::Confirm => editor.confirm(),
                Action::Uncrop => editor.uncrop(),
                Action::Nudge(x, y) => editor.nudge(*x, *y),
                Action::Cancel => {
                    editor.cancel();
                }
                Action::Restyle(change) => editor.restyle(*change),
            }
        }
        if editor.cropping().is_some() && matches!(asked, Some(Asked::Share(_) | Asked::DragOut)) {
            // What gets out is what is in the frame.
            editor.finish();
        }
        let held = ui.input(|i| {
            let arrow = |(key, ..): &(egui::Key, f32, f32)| i.key_down(*key);
            (i.pointer.any_down(), ARROWS.iter().any(arrow))
        });
        if held == (false, false) {
            editor.settle();
        }
        // Not all the while a slider is dragged, as they are saved then.
        if !held.0 && editor.looks() != looks {
            looks.clone_from(editor.looks());
        }
        canvas(ui, open, zoom, zoom_by, toggle_zoom_at);
        if *open.editor.document() != open.seen {
            open.seen = open.editor.document().clone();
            open.since = Instant::now();
        }
        asked
    }

    /// The buttons to go to other screenshots in the library, and for the
    /// screenshot as a whole.
    fn library_bar(
        &self,
        ui: &mut egui::Ui,
        place: Place,
        view: &LibraryView,
        actions: &mut Vec<Action>,
    ) {
        let mut button = tool_button(actions);
        let position = match place.index {
            Some(index) => format!("{} of {}", index + 1, place.count),
            None => format!("– of {}", place.count),
        };
        for (image, key, to) in [
            (Icon::ChevronLeft, "Page Up", Go::Previous),
            (Icon::ChevronRight, "Page Down", Go::Next),
        ] {
            let (name, arrow) = if to == Go::Previous {
                ("Previous", "Left")
            } else {
                ui.label(&position);
                ("Next", "Right")
            };
            let hint = if self.screenshot.is_video() {
                format!("{name} screenshot or video ({key})")
            } else {
                format!("{name} screenshot ({key}, or {arrow} arrow when nothing is selected)")
            };
            let there_is = place.target(to).is_some();
            let face = Face::Icon(image, name);
            button(ui, there_is, false, face, &hint, Action::Go(to));
        }
        ui.separator();
        drop(button);
        let star = editor_details::star_button(ui, self.screenshot.favourite);
        if star.clicked() {
            star.surrender_focus();
            actions.push(Action::Favourite);
        }
        let hint = if self.screenshot.is_video() {
            "Show details, category, tags and note (I)"
        } else {
            "Show details, category, tags, note and the text in it (I)"
        };
        let mut button = tool_button(actions);
        let details = view.show_details;
        let face = Face::Both(Icon::PanelRight, "Details");
        button(ui, true, details, face, hint, Action::ToggleDetails);
        let hint = "Show the newest screenshots at the bottom";
        let recent = view.show_recent;
        let face = Face::Both(Icon::PanelBottom, "Recent");
        button(ui, true, recent, face, hint, Action::ToggleRecent);
    }

    fn toolbar(
        &self,
        ui: &mut egui::Ui,
        place: Place,
        view: &LibraryView,
        actions: &mut Vec<Action>,
    ) {
        ui.horizontal_wrapped(|ui| {
            self.library_bar(ui, place, view, actions);
            let open = match &self.state {
                State::Open(open) => open,
                State::Video(_) => {
                    ui.separator();
                    zoom_bar(ui, self.zoom, actions);
                    ui.separator();
                    share_bar(ui, true, actions);
                    video_bar(ui, &self.screenshot, actions);
                    return;
                }
                _ => return,
            };
            let mut button = tool_button(actions);
            ui.separator();
            for (tool, image, label, key, hint) in TOOLS {
                let chosen = open.editor.tool == tool;
                let hint = format!("{label} ({}): {hint}", key.name());
                let face = Face::Icon(image, label);
                button(ui, true, chosen, face, &hint, Action::Tool(tool));
            }
            ui.separator();
            drop(button);
            change_bar(ui, &open.editor, actions);
            ui.separator();
            zoom_bar(ui, self.zoom, actions);
            ui.separator();
            share_bar(ui, false, actions);
        });
        if let State::Open(open) = &self.state {
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                match open.editor.cropping() {
                    Some(frame) => crop_bar(ui, &open.editor, &frame, actions),
                    None => style_bar(ui, &open.editor, actions),
                }
                // Not in the row above: where that is full, it would add a
                // row as it comes and goes, and move the image.
                ui.separator();
                open.status(ui);
            });
        }
        ui.add_space(4.0);
    }
}

/// The buttons to zoom.
fn zoom_bar(ui: &mut egui::Ui, zoom: Zoom, actions: &mut Vec<Action>) {
    let mut button = tool_button(actions);
    let fit = zoom == Zoom::Fit;
    for (chosen, face, hint, action) in [
        (
            false,
            Face::Icon(Icon::ZoomOut, "Zoom out"),
            "Zoom out (-)",
            Action::ZoomBy(1.0 / ZOOM_STEP),
        ),
        (
            false,
            Face::Icon(Icon::ZoomIn, "Zoom in"),
            "Zoom in (+)",
            Action::ZoomBy(ZOOM_STEP),
        ),
        (
            fit,
            Face::Text("Fit"),
            "Fit to the window (0)",
            Action::Zoom(Zoom::Fit),
        ),
        (
            false,
            Face::Text("1:1"),
            "Actual size (1)",
            Action::Zoom(Zoom::ACTUAL),
        ),
    ] {
        button(ui, true, chosen, face, hint, action);
    }
}

/// What else can be done with a video.
fn video_bar(ui: &mut egui::Ui, video: &Screenshot, actions: &mut Vec<Action>) {
    let mut button = tool_button(actions);
    for (image, text, hint, command) in [
        (
            Icon::Scissors,
            "Trim…",
            "Cut off its start and end, and save that as a new video",
            Command::Trim(video.clone()),
        ),
        (
            Icon::Film,
            "Save as GIF…",
            "Save it or a part of it as a GIF, for places that don't take videos",
            Command::SaveGif(video.clone()),
        ),
        (
            Icon::ExternalLink,
            library_actions::PLAY_ELSEWHERE,
            "Open it in the player that the system has for videos",
            Command::PlayElsewhere(video.clone()),
        ),
    ] {
        let action = Action::Ask(Asked::Command(command));
        button(ui, true, false, Face::Both(image, text), hint, action);
    }
}

/// What is on a button of the toolbar.
#[derive(Debug, Clone, Copy)]
enum Face<'a> {
    /// An icon, and what it is called. The hint should say that too.
    Icon(Icon, &'a str),
    Both(Icon, &'a str),
    Text(&'a str),
}

/// Draws buttons of the toolbar, which add an action when clicked.
fn tool_button(
    actions: &mut Vec<Action>,
) -> impl FnMut(&mut egui::Ui, bool, bool, Face<'_>, &str, Action) {
    |ui, enabled, chosen, face, hint, action| {
        let button = match face {
            Face::Icon(image, _) => egui::Button::selectable(chosen, icon(image)),
            Face::Both(image, text) => egui::Button::selectable(chosen, (icon(image), text)),
            Face::Text(text) => egui::Button::selectable(chosen, text),
        };
        let response = ui.add_enabled(enabled, button.frame(true));
        if let Face::Icon(_, name) = face {
            icons::name(&response, name);
        }
        let response = response.on_hover_text(hint);
        if response.clicked() {
            // Or the keys would go to the button from now on.
            response.surrender_focus();
            actions.push(action);
        }
    }
}

/// The buttons to undo and redo, and to do something with the selection.
fn change_bar(ui: &mut egui::Ui, editor: &Editor, actions: &mut Vec<Action>) {
    let mut button = tool_button(actions);
    let ctx = ui.ctx().clone();
    let shortcut = |s| ctx.format_shortcut(s);
    let (undo, redo) = (
        format!("Undo the last change ({})", shortcut(&UNDO)),
        format!(
            "Redo what was undone ({} or {})",
            shortcut(&REDO),
            shortcut(&REDO_TOO)
        ),
    );
    let (can_undo, can_redo) = (editor.can_undo(), editor.can_redo());
    let face = Face::Icon(Icon::Undo2, "Undo");
    button(ui, can_undo, false, face, &undo, Action::Undo);
    let face = Face::Icon(Icon::Redo2, "Redo");
    button(ui, can_redo, false, face, &redo, Action::Redo);
    ui.separator();
    let any = editor.has_selection();
    let (duplicate, forward, backward) = (
        format!("Duplicate the selection ({})", shortcut(&DUPLICATE)),
        format!(
            "Move the selection up one place ({}); with Shift, above everything",
            shortcut(&FORWARD)
        ),
        format!(
            "Move the selection down one place ({}); with Shift, below everything",
            shortcut(&BACKWARD)
        ),
    );
    let shift = ui.input(|i| i.modifiers.shift);
    for (face, hint, action) in [
        (
            Face::Icon(Icon::CopyPlus, "Duplicate"),
            duplicate.as_str(),
            Action::Duplicate,
        ),
        (
            Face::Both(Icon::BringToFront, "Forward"),
            &forward,
            if shift {
                Action::ToFront
            } else {
                Action::Forward
            },
        ),
        (
            Face::Both(Icon::SendToBack, "Backward"),
            &backward,
            if shift {
                Action::ToBack
            } else {
                Action::Backward
            },
        ),
        (
            Face::Icon(Icon::Trash2, "Delete"),
            "Delete the selection (Del)",
            Action::Delete,
        ),
    ] {
        button(ui, any, false, face, hint, action);
    }
}

/// How large to show a screenshot of this `size` by its thumbnail: that is
/// smaller, and of another shape if the screenshot is cropped.
fn preview_size(size: [u32; 2], thumb: Option<[usize; 2]>) -> egui::Vec2 {
    #[allow(clippy::cast_precision_loss)]
    let whole = egui::vec2(size[0] as f32, size[1] as f32);
    let (width, height) = thumbs::fit(size[0], size[1], THUMB_SIZE);
    match thumb {
        Some([w, h]) if [w, h] != [width as usize, height as usize] => {
            #[allow(clippy::cast_precision_loss)]
            let part = egui::vec2(w as f32, h as f32);
            if w.max(h) < THUMB_SIZE as usize {
                // It wasn't made smaller.
                part
            } else {
                // How much isn't known before the image is read.
                part * (whole / part).min_elem()
            }
        }
        _ => whole,
    }
}

/// The thumbnail in place of the image, until that is read.
fn preview(
    ui: &mut egui::Ui,
    screenshot: &Screenshot,
    thumbs: Option<&mut Thumbnails>,
    zoom: &mut Zoom,
) {
    let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, theme::canvas(ui.visuals()));
    if rect.width() <= 2.0 * MARGIN || rect.height() <= 2.0 * MARGIN {
        return;
    }
    let thumb = thumbs.and_then(|t| t.get(screenshot).ok().flatten());
    let size = [screenshot.width.max(1), screenshot.height.max(1)];
    let size = preview_size(size, thumb.map(egui::TextureHandle::size));
    let view = zoom.update(ui, rect.shrink(MARGIN), size, &Moves::default());
    if let Some(thumb) = thumb {
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        painter.image(thumb.id(), view.image, uv, egui::Color32::WHITE);
    } else {
        painter.rect_filled(view.image, 0.0, ui.visuals().faint_bg_color);
    }
    painter.text(
        rect.right_bottom() - egui::vec2(8.0, 8.0),
        egui::Align2::RIGHT_BOTTOM,
        "Loading…",
        egui::FontId::proportional(12.0),
        ui.visuals().weak_text_color(),
    );
}

/// The ways to get the screenshot or video out.
fn share_bar(ui: &mut egui::Ui, is_video: bool, actions: &mut Vec<Action>) {
    let copy = ui
        .button((icon(Share::Copy.icon()), "Copy"))
        .on_hover_text(if is_video {
            "Copy the video, to paste into a folder or an app that takes files (Ctrl+C)"
        } else {
            "Copy the screenshot with everything on it (Ctrl+C, when nothing or all is selected)"
        });
    if copy.clicked() {
        // Or the keys would go to the button from now on.
        copy.surrender_focus();
        actions.push(Action::Ask(Asked::Share(Share::Copy)));
    }
    let save_shortcut = ui.ctx().format_shortcut(&SAVE_AS);
    ui.menu_button((icon(Icon::Download), "Export"), |ui| {
        for (label, shortcut, hint, share) in [
            (
                "Save as…",
                save_shortcut.as_str(),
                if is_video {
                    "Save a copy"
                } else {
                    "Save a copy as PNG, JPEG or WebP"
                },
                Share::SaveAs,
            ),
            (
                "Copy as file",
                "",
                "To paste into a folder or an app that takes files",
                Share::CopyFile,
            ),
            ("Copy path", "", "Copy where that file is", Share::CopyPath),
        ] {
            // Copying a video does that already.
            if is_video && share == Share::CopyFile {
                continue;
            }
            let entry = egui::Button::new((icon(share.icon()), label)).shortcut_text(shortcut);
            if ui.add(entry).on_hover_text(hint).clicked() {
                actions.push(Action::Ask(Asked::Share(share)));
            }
        }
    });
    if CAN_DRAG {
        drag_button(ui, actions);
    }
}

/// Something to take hold of the screenshot by: dragging on it draws.
fn drag_button(ui: &mut egui::Ui, actions: &mut Vec<Action>) {
    let button = egui::Button::new((icon(Icon::HandGrab), "Drag out")).sense(egui::Sense::DRAG);
    let response = ui
        .add(button)
        .on_hover_cursor(egui::CursorIcon::Grab)
        .on_hover_text("Drag from here into another app or a folder");
    if response.drag_started_by(egui::PointerButton::Primary) {
        actions.push(Action::Ask(Asked::DragOut));
    }
}

/// The size of the frame being chosen, and what to do with it.
fn crop_bar(ui: &mut egui::Ui, editor: &Editor, frame: &Rect, actions: &mut Vec<Action>) {
    ui.label(format!("{} × {} px", frame.width(), frame.height()));
    ui.separator();
    let mut button = tool_button(actions);
    for (enabled, face, hint, action) in [
        (
            true,
            Face::Both(Icon::Check, "Crop"),
            "Show only what is in the frame (Enter)",
            Action::Confirm,
        ),
        (
            true,
            Face::Both(Icon::X, "Cancel"),
            "Leave it as it was (Esc)",
            Action::Cancel,
        ),
        (
            !editor.is_uncropped(),
            Face::Both(Icon::Maximize, "Whole screenshot"),
            "Show all of the screenshot again (Ctrl+A)",
            Action::Uncrop,
        ),
    ] {
        button(ui, enabled, false, face, hint, action);
    }
}

/// How the selection looks, or what is drawn next.
fn style_bar(ui: &mut egui::Ui, editor: &Editor, actions: &mut Vec<Action>) {
    let subject = editor.subject();
    let mut change = None;
    let (color, style) = match &subject {
        Some(object) => (main_color(object), object.style),
        None => (Some(editor.style().color), editor.style()),
    };
    if let Some(color) = color {
        change = color_picker(ui, color).map(Change::Color);
        ui.separator();
    }
    let shape = subject.as_ref().map(|o| &o.shape);
    let has_line = match shape {
        Some(Shape::Box { look, .. }) => look.outline,
        Some(Shape::Pixelate { .. } | Shape::Text(_)) => false,
        _ => true,
    };
    if has_line {
        change = slider(ui, "Width", style.width, WIDTHS)
            .map(Change::Width)
            .or(change);
    }
    match shape {
        Some(Shape::Arrow { ends, .. }) => {
            ui.separator();
            change = arrow_bar(ui, *ends).map(Change::Ends).or(change);
        }
        Some(Shape::Box { look, .. }) => {
            if has_line {
                ui.separator();
            }
            change = box_bar(ui, look, style.color, editor.has_selection()).or(change);
        }
        Some(Shape::Pixelate { block, .. }) => {
            change = slider(ui, "Squares", *block, BLOCKS)
                .map(Change::Block)
                .or(change);
        }
        Some(Shape::Text(text)) => {
            change = text_bar(ui, &text.look(), style.color).or(change);
        }
        Some(Shape::Freehand(_) | Shape::Unknown) | None => {}
    }
    actions.extend(change.map(Action::Restyle));
}

/// Returns the colour picked, if any.
fn color_picker(ui: &mut egui::Ui, current: Color) -> Option<Color> {
    let mut picked = None;
    for (name, [r, g, b]) in PALETTE {
        // Keeps how see-through it is.
        let color = Color { r, g, b, ..current };
        if swatch(ui, name, color, color == current).clicked() {
            picked = Some(color);
        }
    }
    custom_color(ui, current, "Any colour, and how see-through it is").or(picked)
}

/// A button that opens a picker for any colour.
fn custom_color(ui: &mut egui::Ui, current: Color, hint: &str) -> Option<Color> {
    let mut custom = [current.r, current.g, current.b, current.a];
    let response = ui
        .color_edit_button_srgba_unmultiplied(&mut custom)
        .on_hover_text(hint);
    let [r, g, b, a] = custom;
    response.changed().then_some(Color { r, g, b, a })
}

fn slider(
    ui: &mut egui::Ui,
    label: &str,
    mut value: f32,
    range: std::ops::RangeInclusive<f32>,
) -> Option<f32> {
    ui.label(label);
    let slider = ui.add(egui::Slider::new(&mut value, range).integer().suffix(" px"));
    if slider.drag_stopped() {
        // Or the arrow keys would go to it from now on.
        slider.surrender_focus();
    }
    slider.changed().then_some(value)
}

/// A button that is on or off; returns whether it was clicked.
fn toggle(ui: &mut egui::Ui, on: bool, label: &str, hint: &str) -> bool {
    let response = ui.selectable_label(on, label).on_hover_text(hint);
    if response.clicked() {
        response.surrender_focus();
    }
    response.clicked()
}

fn arrow_bar(ui: &mut egui::Ui, ends: Ends) -> Option<Ends> {
    let mut new = None;
    ui.label("Head");
    for (head, label, hint) in [
        (Head::Filled, "Filled", "A solid arrowhead"),
        (Head::Open, "Open", "An arrowhead of two lines"),
    ] {
        if toggle(ui, ends.head == head, label, hint) {
            new = Some(Ends { head, ..ends });
        }
    }
    if toggle(
        ui,
        ends.double,
        "Both ends",
        "An arrowhead at the tail as well",
    ) {
        new = Some(Ends {
            double: !ends.double,
            ..ends
        });
    }
    new
}

/// `line` is the colour of the line around the box, and `selected` whether
/// it is one that exists already.
fn box_bar(ui: &mut egui::Ui, look: &Look, line: Color, selected: bool) -> Option<Change> {
    let mut change = None;
    if look.outline {
        if toggle(ui, look.fill.is_some(), "Fill", "Fill it with a colour") {
            let fill = Color {
                a: FILL_ALPHA,
                ..line
            };
            change = Some(Change::Fill(look.fill.is_none().then_some(fill)));
        }
        if let Some(fill) = look.fill {
            let hint = "The colour of the fill, and how see-through it is";
            change = custom_color(ui, fill, hint)
                .map(|c| Change::Fill(Some(c)))
                .or(change);
        }
    }
    if selected
        && look.fill.is_some()
        && toggle(ui, look.outline, "Outline", "Draw a line around it")
    {
        change = Some(Change::Outline(!look.outline));
    }
    if !look.ellipse {
        ui.separator();
        change = slider(ui, "Corners", look.corner, CORNERS)
            .map(Change::Corner)
            .or(change);
    }
    change
}

/// `color` is that of the letters.
fn text_bar(ui: &mut egui::Ui, look: &Lettering, color: Color) -> Option<Change> {
    let mut change = slider(ui, "Size", look.size, SIZES).map(Change::Size);
    if toggle(ui, look.bold, "Bold", "Thicker letters") {
        change = Some(Change::Bold(!look.bold));
    }
    for (current, label, hint, make) in [
        (
            look.outline,
            "Outline",
            "Draw a line around the letters, so they stand out",
            Change::TextOutline as fn(_) -> _,
        ),
        (
            look.background,
            "Background",
            "Put a box behind the text, so it stands out",
            Change::Background,
        ),
    ] {
        ui.separator();
        if toggle(ui, current.is_some(), label, hint) {
            change = Some(make(current.is_none().then(|| contrast(color))));
        }
        if let Some(current) = current {
            let hint = "Its colour, and how see-through it is";
            change = custom_color(ui, current, hint)
                .map(|c| make(Some(c)))
                .or(change);
        }
    }
    change
}

/// White or nearly black, whichever is easier to tell from `color`.
fn contrast(color: Color) -> Color {
    let [r, g, b] = [color.r, color.g, color.b].map(u32::from);
    let is_bright = r * 299 + g * 587 + b * 114 > 150 * 1000;
    let c = if is_bright { 0x1a } else { 0xff };
    Color {
        r: c,
        g: c,
        b: c,
        a: u8::MAX,
    }
}

/// A button to pick a colour; `chosen` marks the current one.
fn swatch(ui: &mut egui::Ui, name: &str, color: Color, chosen: bool) -> egui::Response {
    let size = egui::Vec2::splat(ui.spacing().interact_size.y);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, chosen, name));
    let line = if chosen {
        egui::Stroke::new(2.0, ui.visuals().strong_text_color())
    } else if response.hovered() || response.has_focus() {
        egui::Stroke::new(1.0, ui.visuals().strong_text_color())
    } else {
        egui::Stroke::new(1.0, ui.visuals().weak_text_color())
    };
    ui.painter().rect(
        rect.shrink(1.0),
        3.0,
        egui::Color32::from_rgb(color.r, color.g, color.b),
        line,
        egui::StrokeKind::Inside,
    );
    if response.clicked() {
        response.surrender_focus();
    }
    response.on_hover_text(name)
}

/// What has the keyboard while text is typed on the image.
fn typing_id() -> egui::Id {
    egui::Id::unique("editor-typing")
}

/// Hands the editor what is typed, while no other widget has the keyboard.
fn typing(ui: &egui::Ui, editor: &mut Editor) {
    let id = typing_id();
    let filter = egui::EventFilter {
        tab: true,
        horizontal_arrows: true,
        vertical_arrows: true,
        escape: true,
    };
    let has_focus = ui.memory_mut(|m| {
        // Buttons and sliders give it back by letting go of it.
        if m.focused().is_none() {
            m.request_focus(id);
        }
        m.set_focus_lock_filter(id, filter);
        m.has_focus(id)
    });
    if !has_focus {
        return;
    }
    let is_mac = ui.ctx().os().is_mac();
    for event in ui.input(|i| i.filtered_events(&filter)) {
        match event {
            egui::Event::Text(text) => editor.insert(&text),
            egui::Event::Paste(text) => editor.paste(&text),
            egui::Event::Copy | egui::Event::Cut => {
                let selected = editor.selected_text();
                if !selected.is_empty() {
                    ui.copy_text(selected.to_owned());
                    if event == egui::Event::Cut {
                        editor.insert("");
                    }
                }
            }
            egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => editor.compose(&text),
            egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                // Shown first, as an empty one may only end what is composed.
                editor.compose(&text);
                if !text.is_empty() {
                    editor.insert(&text);
                }
            }
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => typing_key(editor, key, modifiers, is_mac),
            _ => {}
        }
        if !editor.is_typing() {
            // The rest is not for the text.
            ui.memory_mut(|m| m.surrender_focus(id));
            break;
        }
    }
}

fn typing_key(editor: &mut Editor, key: egui::Key, modifiers: egui::Modifiers, is_mac: bool) {
    use egui::Key;
    let command = modifiers.command;
    let word = if is_mac { modifiers.alt } else { command };
    // On a Mac, Cmd with an arrow goes as far as it can.
    let far = is_mac && command;
    let step = match key {
        Key::ArrowLeft if far => Step::LineStart,
        Key::ArrowRight if far => Step::LineEnd,
        Key::ArrowUp if far => Step::Start,
        Key::ArrowDown if far => Step::End,
        Key::ArrowLeft if word => Step::WordLeft,
        Key::ArrowRight if word => Step::WordRight,
        Key::ArrowLeft => Step::Left,
        Key::ArrowRight => Step::Right,
        Key::ArrowUp => Step::Up,
        Key::ArrowDown => Step::Down,
        Key::Home if command => Step::Start,
        Key::End if command => Step::End,
        Key::Home => Step::LineStart,
        Key::End => Step::LineEnd,
        Key::Backspace if far => return editor.erase(Step::LineStart),
        Key::Backspace if word => return editor.erase(Step::PreviousWord),
        Key::Backspace => return editor.erase(Step::Previous),
        Key::Delete if word => return editor.erase(Step::NextWord),
        Key::Delete => return editor.erase(Step::Next),
        Key::Enter if command => return editor.finish(),
        Key::Enter => return editor.insert("\n"),
        Key::A if command => return editor.select_all_text(),
        Key::Z if command && modifiers.shift => return editor.redo(),
        Key::Z if command => return editor.undo(),
        Key::Y if command => return editor.redo(),
        Key::Escape => {
            editor.cancel();
            return;
        }
        _ => return,
    };
    editor.go(step, modifiers.shift);
}

/// The keys for what is selected in the strip of recent screenshots, before
/// they are for the image: Delete asks to delete those, which is returned, and
/// Escape deselects them, unless it is for something `elsewhere`.
fn recent_keyboard(ui: &egui::Ui, recent: &mut Recent, elsewhere: bool) -> Option<Command> {
    use egui::{Key, Modifiers};
    if !recent.has_selection() {
        return None;
    }
    let pressed = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
    if pressed(Key::Delete) || pressed(Key::Backspace) {
        // It may have been pressed because the menu says so.
        egui::Popup::close_all(ui.ctx());
        return recent.delete_selected();
    }
    // With only the open one selected there is nothing to see of that.
    if !elsewhere && recent.has_others_selected() && pressed(Key::Escape) {
        recent.deselect();
    }
    None
}

/// The keys for the screenshot as a whole: Page Up and Down, Home and End go
/// to others; F stars it, I shows its details, Ctrl+Shift+C copies its text,
/// which isn't read in videos.
fn page_keyboard(ui: &egui::Ui, is_video: bool, actions: &mut Vec<Action>) {
    use egui::Key;
    ui.input_mut(|i| {
        if i.consume_shortcut(&COPY_TEXT) {
            // It may count as copying the image as well.
            i.events.retain(|e| !matches!(e, egui::Event::Copy));
            if !is_video {
                actions.push(Action::CopyText);
            }
        }
        for (key, action) in [
            (Key::PageUp, Action::Go(Go::Previous)),
            (Key::PageDown, Action::Go(Go::Next)),
            (Key::Home, Action::Go(Go::First)),
            (Key::End, Action::Go(Go::Last)),
            (Key::F, Action::Favourite),
            (Key::I, Action::ToggleDetails),
        ] {
            if i.consume_key(egui::Modifiers::NONE, key) {
                actions.push(action);
            }
        }
    });
}

/// The keys for a video that don't play it: to copy, save or delete it, to
/// undo that, and to zoom.
fn video_keyboard(ui: &egui::Ui, video: &Screenshot, actions: &mut Vec<Action>) {
    use egui::{Key, Modifiers};
    if library_actions::copy_requested(ui) {
        actions.push(Action::Ask(Asked::Share(Share::Copy)));
    }
    let undo = Asked::Command(Command::UndoDelete);
    let delete = Asked::Command(Command::Delete(vec![video.clone()]));
    ui.input_mut(|i| {
        for (shortcut, asked) in [(SAVE_AS, Asked::Share(Share::SaveAs)), (UNDO, undo)] {
            if i.consume_shortcut(&shortcut) {
                actions.push(Action::Ask(asked));
            }
        }
        for key in [Key::Delete, Key::Backspace] {
            if i.consume_key(Modifiers::NONE, key) {
                actions.push(Action::Ask(delete.clone()));
            }
        }
    });
    zoom_keyboard(ui, actions);
}

fn zoom_keyboard(ui: &egui::Ui, actions: &mut Vec<Action>) {
    use egui::Key;
    ui.input_mut(|i| {
        for (key, action) in [
            (Key::Plus, Action::ZoomBy(ZOOM_STEP)),
            (Key::Equals, Action::ZoomBy(ZOOM_STEP)),
            (Key::Minus, Action::ZoomBy(1.0 / ZOOM_STEP)),
            (Key::Num0, Action::Zoom(Zoom::Fit)),
            (Key::Num1, Action::Zoom(Zoom::ACTUAL)),
        ] {
            if i.consume_key(egui::Modifiers::NONE, key) {
                actions.push(action);
            }
        }
    });
}

/// The keys for what is on the image. Unless there is something
/// `movable`, Left and Right go to other screenshots.
fn keyboard(ui: &egui::Ui, movable: bool, actions: &mut Vec<Action>) {
    use egui::{Key, Modifiers};
    if !movable {
        ui.input_mut(|i| {
            for (key, to) in [(Key::ArrowLeft, Go::Previous), (Key::ArrowRight, Go::Next)] {
                if i.consume_key(Modifiers::NONE, key) {
                    actions.push(Action::Go(to));
                }
            }
        });
    }
    if library_actions::copy_requested(ui) {
        actions.push(Action::Copy);
    }
    ui.input(|i| {
        for event in &i.events {
            if let egui::Event::Paste(text) = event {
                actions.push(Action::Paste(text.clone()));
            }
        }
    });
    // Shift makes other keys of the brackets.
    let bracket = |i: &mut egui::InputState, shortcut: egui::KeyboardShortcut, shifted| {
        let shift = Modifiers::COMMAND | Modifiers::SHIFT;
        i.consume_key(shift, shifted) || i.consume_key(shift, shortcut.logical_key)
    };
    ui.input_mut(|i| {
        if bracket(i, FORWARD, Key::CloseCurlyBracket) {
            actions.push(Action::ToFront);
        }
        if bracket(i, BACKWARD, Key::OpenCurlyBracket) {
            actions.push(Action::ToBack);
        }
        for (shortcut, action) in [
            // Before the one without Shift.
            (REDO_TOO, Action::Redo),
            (REDO, Action::Redo),
            (UNDO, Action::Undo),
            (FORWARD, Action::Forward),
            (BACKWARD, Action::Backward),
            (DUPLICATE, Action::Duplicate),
            (SELECT_ALL, Action::SelectAll),
            (SAVE_AS, Action::Ask(Asked::Share(Share::SaveAs))),
        ] {
            if i.consume_shortcut(&shortcut) {
                actions.push(action);
            }
        }
        for (tool, _, _, key, _) in TOOLS {
            if i.consume_key(Modifiers::NONE, key) {
                actions.push(Action::Tool(tool));
            }
        }
        for (key, x, y) in ARROWS {
            for (modifiers, by) in [(Modifiers::SHIFT, BIG_NUDGE), (Modifiers::NONE, 1.0)] {
                // Held down, or pressed fast, it may count several times.
                #[allow(clippy::cast_precision_loss)]
                let times = i.count_and_consume_key(modifiers, key) as f32;
                if times > 0.0 {
                    actions.push(Action::Nudge(x * by * times, y * by * times));
                }
            }
        }
        for (key, action) in [
            (Key::Delete, Action::Delete),
            (Key::Backspace, Action::Delete),
            (Key::Enter, Action::Confirm),
        ] {
            if i.consume_key(Modifiers::NONE, key) {
                actions.push(action);
            }
        }
    });
    zoom_keyboard(ui, actions);
}

/// The image with its annotations and what is selected, filling `ui`.
/// A double click where nothing is sets `toggle_zoom_at`, for the next frame.
fn canvas(
    ui: &mut egui::Ui,
    open: &mut Open,
    zoom: &mut Zoom,
    zoom_by: Option<f32>,
    toggle_zoom_at: &mut Option<egui::Pos2>,
) {
    // Not focusable, so the keys keep working after a click.
    let (rect, response) =
        ui.allocate_exact_size(ui.available_size(), egui::Sense::CLICK | egui::Sense::DRAG);
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, theme::canvas(ui.visuals()));
    if rect.width() <= 2.0 * MARGIN || rect.height() <= 2.0 * MARGIN {
        return;
    }

    // Dragging with the middle button, or while Space is down, pans.
    let space = !open.editor.is_typing() && ui.input(|i| i.key_down(egui::Key::Space));
    let pans = response.dragged_by(egui::PointerButton::Middle)
        || (space && !open.editor.is_busy() && response.dragged());
    let shown = open.editor.shown();
    if shown != open.shown {
        // What is seen stays where it is, unless it is fitted to the view.
        let before = std::mem::replace(&mut open.shown, shown);
        let by = shown.center() - before.center();
        if let Zoom::Scale { scale, pan } = zoom {
            *pan += egui::vec2(by.x, by.y) * (*scale / ui.ctx().pixels_per_point());
        }
    }
    let view = zoom.update(
        ui,
        rect.shrink(MARGIN),
        egui::vec2(shown.width(), shown.height()),
        &Moves {
            hover: response.hover_pos(),
            zoom_by,
            toggle_at: toggle_zoom_at.take(),
            pan_by: if pans {
                response.drag_delta()
            } else {
                egui::Vec2::ZERO
            },
        },
    );
    let per_point = shown.width() / view.image.width();
    // From here on, `view` is of the whole image.
    let view = whole_view(&view, &shown, open.canvas.size());
    *toggle_zoom_at = pointer(ui, &response, &mut open.editor, &view, per_point, space);
    if toggle_zoom_at.is_some() {
        ui.ctx().request_repaint();
    }
    if pans {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if space && view.can_pan && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }

    // Letting go of the frame has just cropped to it, if it isn't `shown` any
    // more. Then that is seen where it is now, and fitted to the view next.
    let kept = open.editor.shown();
    if kept != shown {
        ui.ctx().request_repaint();
    }
    let part = on_screen(&kept, &view, per_point);
    let within = painter.with_clip_rect(painter.clip_rect().intersect(part));
    open.canvas.paint(&within, &view, open.editor.objects());
    if open.editor.is_whole_selected() {
        dashed_border(&painter, part);
    }
    if let Some(frame) = open.editor.cropping() {
        crop_frame(&painter, &frame, &view, per_point);
    }
    selection(&painter, &open.editor, &view, per_point);
    typed(ui, &painter, &open.editor, &view, per_point);
    painter.text(
        rect.left_bottom() + egui::vec2(8.0, -8.0),
        egui::Align2::LEFT_BOTTOM,
        format!("{:.0}%", view.scale * 100.0),
        egui::FontId::proportional(12.0),
        ui.visuals().weak_text_color(),
    );
}

/// Where all of an image of `size` pixels is, if `view` is of the part of it
/// that is `shown`.
fn whole_view(view: &View, shown: &Rect, size: egui::Vec2) -> View {
    let per_pixel = view.image.width() / shown.width();
    let corner = view.image.min - egui::vec2(shown.min.x, shown.min.y) * per_pixel;
    View {
        image: egui::Rect::from_min_size(corner, size * per_pixel),
        ..*view
    }
}

/// Where `rect` of the image is, if `view` is of all of it.
fn on_screen(rect: &Rect, view: &View, per_point: f32) -> egui::Rect {
    let to_screen = |p: Point| view.image.min + egui::vec2(p.x, p.y) / per_point;
    egui::Rect::from_min_max(to_screen(rect.min), to_screen(rect.max))
}

/// Darkens what is outside the frame of the crop being chosen.
fn crop_frame(painter: &egui::Painter, frame: &Rect, view: &View, per_point: f32) {
    let (all, frame) = (view.image, on_screen(frame, view, per_point));
    for outside in [
        all.with_max_y(frame.top()),
        all.with_min_y(frame.bottom()),
        frame.with_min_x(all.left()).with_max_x(frame.left()),
        frame.with_min_x(frame.right()).with_max_x(all.right()),
    ] {
        painter.rect_filled(outside, 0.0, egui::Color32::from_black_alpha(150));
    }
    let line = |color| egui::Stroke::new(1.0, color);
    // Seen on any screenshot.
    let outer = line(egui::Color32::WHITE);
    painter.rect_stroke(frame.expand(1.0), 0.0, outer, egui::StrokeKind::Outside);
    painter.rect_stroke(frame, 0.0, line(ACCENT), egui::StrokeKind::Outside);
}

/// Hands the editor what the pointer does. `per_point` is how many pixels of
/// the image are in a point on screen. Returns where it double-clicked, if
/// nothing was there.
fn pointer(
    ui: &egui::Ui,
    response: &egui::Response,
    editor: &mut Editor,
    view: &View,
    per_point: f32,
    pans: bool,
) -> Option<egui::Pos2> {
    let to_image = |p: egui::Pos2| {
        let p = (p - view.image.min) * per_point;
        Point::new(p.x, p.y)
    };
    let (reach, slop) = (REACH * per_point, SLOP * per_point);
    let (pressed, down, at, shift, add) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.interact_pos(),
            i.modifiers.shift,
            i.modifiers.shift || i.modifiers.command,
        )
    });
    if pressed
        && !pans
        && response.contains_pointer()
        && let Some(p) = ui.input(|i| i.pointer.press_origin()).or(at)
    {
        // What is typed goes to the canvas now, not to the toolbar.
        ui.memory_mut(|m| {
            if let Some(focused) = m.focused() {
                m.surrender_focus(focused);
            }
        });
        editor.pointer_down(to_image(p), add, reach, slop);
    }
    if editor.is_busy() {
        if editor.tool == Tool::Freehand {
            // Not only where it is now, or quick curves would have corners.
            for p in ui.input(|i| passed(&i.events)) {
                editor.pointer_move(to_image(p), shift);
            }
        } else if let Some(p) = at {
            // Also in the frame it comes up in, which may have moved it.
            editor.pointer_move(to_image(p), shift);
        }
        if !down {
            editor.pointer_up();
        }
    }
    let mut on_nothing = None;
    if response.double_clicked()
        && !pans
        && let Some(p) = at
    {
        if editor.tool == Tool::Select
            && !editor.is_typing()
            && editor.hover(to_image(p), reach) == Hover::Nothing
        {
            on_nothing = Some(p);
        }
        editor.double_click(to_image(p), reach);
    }
    if let Some(p) = response.hover_pos() {
        let icon = match editor.hover(to_image(p), reach) {
            Hover::Text => egui::CursorIcon::Text,
            Hover::Handle(Handle::From | Handle::To) => egui::CursorIcon::Crosshair,
            Hover::Handle(Handle::Side(0, _)) => egui::CursorIcon::ResizeVertical,
            Hover::Handle(Handle::Side(_, 0)) => egui::CursorIcon::ResizeHorizontal,
            Hover::Handle(Handle::Side(h, v)) if h == v => egui::CursorIcon::ResizeNwSe,
            Hover::Handle(Handle::Side(..)) => egui::CursorIcon::ResizeNeSw,
            Hover::Object => egui::CursorIcon::Move,
            _ if editor.tool != Tool::Select => egui::CursorIcon::Crosshair,
            Hover::Nothing => egui::CursorIcon::Default,
        };
        ui.ctx().set_cursor_icon(icon);
    }
    on_nothing
}

/// Where the pointer went in these events while its main button was down. If
/// that went down or came up in them, what was before or after doesn't count.
fn passed(events: &[egui::Event]) -> Vec<egui::Pos2> {
    let mut places = Vec::new();
    let mut is_up = false;
    for event in events {
        match event {
            egui::Event::PointerMoved(p) if !is_up => places.push(*p),
            egui::Event::PointerButton {
                button: egui::PointerButton::Primary,
                pressed,
                pos,
                ..
            } => {
                if *pressed {
                    places.clear();
                }
                if !is_up || *pressed {
                    places.push(*pos);
                }
                is_up = !pressed;
            }
            _ => {}
        }
    }
    places
}

/// Shows the cursor and what is selected in the text being typed, and tells
/// input methods where that is.
fn typed(ui: &egui::Ui, painter: &egui::Painter, editor: &Editor, view: &View, per_point: f32) {
    let Some(caret) = editor.caret() else {
        return;
    };
    let to_screen = |p: Point| view.image.min + egui::vec2(p.x, p.y) / per_point;
    let to_rect = |r: Rect| egui::Rect::from_min_max(to_screen(r.min), to_screen(r.max));
    for part in editor.selected_text_boxes() {
        painter.rect_filled(to_rect(part), 0.0, ACCENT.gamma_multiply(0.35));
    }
    for part in editor.composing_boxes() {
        let part = to_rect(part);
        let line = egui::Stroke::new(1.5, ACCENT);
        painter.hline(part.x_range(), part.bottom(), line);
    }
    let caret = to_rect(caret);
    // Seen on any screenshot. It doesn't blink, so nothing is redrawn while
    // nothing happens.
    painter.rect_filled(
        caret.expand2(egui::vec2(2.0, 1.0)),
        1.0,
        egui::Color32::WHITE,
    );
    painter.rect_filled(caret.expand2(egui::vec2(1.0, 0.0)), 0.0, ACCENT);

    // Keeps the keyboard for the next frame, if it has it.
    let id = typing_id();
    let area = ui.interact(caret, id, egui::Sense::focusable_noninteractive());
    if area.has_focus() {
        ui.output_mut(|o| {
            o.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Normal,
                rect: painter.clip_rect(),
                cursor_rect: caret,
                should_interrupt_composition: false,
            });
        });
    }
}

/// A dashed line around the image, seen on any background.
fn dashed_border(painter: &egui::Painter, image: egui::Rect) {
    // Zoomed in, only what is near the view is worth cutting into dashes.
    let rect = image.expand(1.0).intersect(painter.clip_rect().expand(8.0));
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ];
    painter.line(
        corners.to_vec(),
        egui::Stroke::new(2.0, egui::Color32::WHITE),
    );
    let line = egui::Stroke::new(2.0, ACCENT);
    painter.extend(egui::Shape::dashed_line(&corners, line, 6.0, 5.0));
}

/// Marks what is selected.
fn selection(painter: &egui::Painter, editor: &Editor, view: &View, per_point: f32) {
    let to_screen = |p: Point| view.image.min + egui::vec2(p.x, p.y) / per_point;
    let to_rect = |r: Rect| egui::Rect::from_min_max(to_screen(r.min), to_screen(r.max));
    let line = egui::Stroke::new(1.0, ACCENT);
    let handles = editor.handles();
    // One object has its handles; several get a frame each.
    if handles.is_empty() {
        for bounds in editor
            .selection()
            .filter_map(pixelpouch_editor::Object::bounds)
        {
            painter.rect_stroke(
                to_rect(bounds).expand(2.0),
                0.0,
                line,
                egui::StrokeKind::Outside,
            );
        }
    }
    for (_, at) in handles {
        let square = egui::Rect::from_center_size(to_screen(at), egui::Vec2::splat(2.0 * HANDLE));
        painter.rect(
            square,
            1.0,
            egui::Color32::WHITE,
            egui::Stroke::new(1.5, ACCENT),
            egui::StrokeKind::Inside,
        );
    }
    if let Some(area) = editor.marquee() {
        painter.rect(
            to_rect(area),
            0.0,
            ACCENT.gamma_multiply(0.15),
            line,
            egui::StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_through_the_library() {
        let first = Place::new(Some(0), 0, 3);
        assert_eq!(first.target(Go::Previous), None);
        assert_eq!(first.target(Go::First), None);
        assert_eq!(first.target(Go::Next), Some(1));
        assert_eq!(first.target(Go::Last), Some(2));
        let last = Place::new(Some(2), 2, 3);
        assert_eq!(last.target(Go::Previous), Some(1));
        assert_eq!(last.target(Go::Next), None);
        assert_eq!(last.target(Go::Last), None);
    }

    #[test]
    fn a_cropped_thumbnail_keeps_its_shape() {
        let size = |thumb| preview_size([1920, 1080], thumb);
        assert_eq!(size(None), egui::vec2(1920.0, 1080.0));
        assert_eq!(size(Some([384, 216])), egui::vec2(1920.0, 1080.0));
        assert_eq!(size(Some([200, 90])), egui::vec2(200.0, 90.0));
        assert_eq!(size(Some([384, 384])), egui::vec2(1080.0, 1080.0));
    }

    #[test]
    fn the_whole_image_is_around_what_is_shown() {
        let shown = Rect::from_corners(Point::new(100.0, 50.0), Point::new(300.0, 150.0));
        let view = View {
            scale: 2.0,
            image: egui::Rect::from_min_size(egui::pos2(500.0, 400.0), egui::vec2(400.0, 200.0)),
            can_pan: false,
        };
        let whole = whole_view(&view, &shown, egui::vec2(600.0, 500.0)).image;
        assert_eq!(whole.min, egui::pos2(300.0, 300.0));
        assert_eq!(whole.size(), egui::vec2(1200.0, 1000.0));
    }

    #[test]
    fn drawing_goes_where_the_pointer_was_while_down() {
        let at = |x: f32| egui::pos2(x, 0.0);
        let moved = |x| egui::Event::PointerMoved(at(x));
        let button = |x, pressed| egui::Event::PointerButton {
            pos: at(x),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(passed(&[moved(1.0), moved(2.0)]), [at(1.0), at(2.0)]);
        let all = [moved(1.0), button(2.0, true), moved(3.0)];
        assert_eq!(passed(&all), [at(2.0), at(3.0)]);
        let all = [moved(1.0), button(2.0, false), moved(3.0)];
        assert_eq!(passed(&all), [at(1.0), at(2.0)]);
        assert_eq!(passed(&[]), []);
    }

    #[test]
    fn steps_on_from_one_that_no_longer_matches() {
        // It was the second; what was the third is that now.
        let gone = Place::new(None, 1, 3);
        assert_eq!(gone.target(Go::Previous), Some(0));
        assert_eq!(gone.target(Go::Next), Some(1));
        // It was the last.
        let gone = Place::new(None, 3, 3);
        assert_eq!(gone.target(Go::Previous), Some(2));
        assert_eq!(gone.target(Go::Next), None);
        let empty = Place::new(None, 5, 0);
        for to in [Go::Previous, Go::Next, Go::First, Go::Last] {
            assert_eq!(empty.target(to), None);
        }
    }
}
