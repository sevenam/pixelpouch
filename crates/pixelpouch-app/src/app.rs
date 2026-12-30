use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use pixelpouch_capture::{
    Capture, CaptureBackend, CaptureOptions, CapturedWindow, DisplayServer, FrozenDesktop,
    WindowPicker, portal,
};
use pixelpouch_clipboard::Clipboard;
use pixelpouch_core::selection::{self, Select, Selected};
use pixelpouch_core::settings::{LibraryView, Settings, SettingsStore};
use pixelpouch_editor::Tool;
use pixelpouch_library::{
    CaptureMode, Deleted, Error, GroupBy, ImportReport, Kind, Library, NewCapture, NewVideo,
    PageQuery, RebuildReport, SaveResult, ScanReport, Screenshot, SortBy, ViewQuery, Writer,
    layout, move_to_trash,
};
use pixelpouch_record::{Shared, Sounds, Target};

use crate::countdown::Countdown;
use crate::editor_details;
use crate::editor_page::{Around, Asked, EditorPage, Kept};
use crate::editor_recent::Recent;
use crate::events::{self, Caller, Event, EventSender, Request};
use crate::gif_export::{self, Saver};
use crate::hotkeys::HotkeyService;
use crate::icons::{self, Icon, icon};
use crate::image_loader::ImageLoader;
use crate::instance;
use crate::last_region;
use crate::library_actions::{self, Command, LabelAction};
use crate::library_grid::{Grid, length};
use crate::library_labels::{Filter, LabelUi, Labels};
use crate::library_location::{Answer, MoveNews, Mover, Prompt};
use crate::library_search::SearchUi;
use crate::library_upkeep::{Activity, News, Upkeep};
use crate::recording::{self, Recording};
use crate::region_overlay::{Outcome, RegionOverlay};
use crate::screen_access::{self, ScreenAccess};
use crate::settings_ui::{self, LibraryRequest, LibraryStatus};
use crate::share::{self, Done, Item, Share};
use crate::text_reader::{self, TextReader};
use crate::theme;
use crate::thumbnails::{self, Thumbnails};
use crate::top_bar;
use crate::tray::Tray;
use crate::updates::{self, UpdateChecker};
use crate::video_trim::{self, Trimmer};
use crate::window_order::MainWindowHandle;
use crate::window_size;
use crate::{autostart, settings_ui::SystemStatus};

/// How long to wait after hiding the main window before freezing the
/// screen, so the window is gone from the capture.
const HIDE_DELAY: Duration = Duration::from_millis(120);
/// The same on Wayland, where the window is minimized instead, which the
/// compositor animates.
const WAYLAND_HIDE_DELAY: Duration = Duration::from_millis(500);
/// How often to look for the desktop portal's answer.
const PORTAL_POLL: Duration = Duration::from_millis(50);

/// How often to look whether the wait before a capture is over.
const COUNTDOWN_POLL: Duration = Duration::from_millis(100);

/// What kind of capture to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureKind {
    /// Drag to select an area.
    Region,
    /// Click the window under the pointer, or drag to select an area.
    Window,
    /// Every monitor at once, without an overlay.
    FullScreen,
    /// The area that was selected last, without an overlay. Where that isn't
    /// possible, the same as [`Self::Region`].
    LastRegion,
    /// Record a video rather than take a picture. While there is a recording,
    /// asking for any of these stops it.
    RecordRegion,
    RecordWindow,
    RecordFullScreen,
}

impl CaptureKind {
    /// Whether it is for a video.
    #[must_use]
    pub fn records(self) -> bool {
        self != self.of_picture()
    }

    /// The kind that takes a picture of the same area.
    fn of_picture(self) -> Self {
        match self {
            Self::RecordRegion => Self::Region,
            Self::RecordWindow => Self::Window,
            Self::RecordFullScreen => Self::FullScreen,
            _ => self,
        }
    }

    /// Parses the name used on the command line.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "region" | "area" => Some(Self::Region),
            "window" => Some(Self::Window),
            "fullscreen" | "full-screen" | "screen" => Some(Self::FullScreen),
            "last-region" => Some(Self::LastRegion),
            "record-region" => Some(Self::RecordRegion),
            "record-window" => Some(Self::RecordWindow),
            "record-fullscreen" => Some(Self::RecordFullScreen),
            _ => None,
        }
    }
}

/// How the app was launched.
#[derive(Debug)]
pub struct Startup {
    /// Set when this is the only running instance.
    pub instance: Option<instance::Primary>,
    /// The main window starts hidden (login launch, or a capture).
    pub hidden: bool,
    /// Started for a selection that another program will ask for.
    pub for_selection: bool,
    /// A capture to take right away.
    pub capture: Option<CaptureKind>,
}

/// Where a capture is.
#[derive(Debug, Default)]
enum RegionCapture {
    #[default]
    Idle,
    /// Counting down to the capture, with the main window hidden already.
    /// There is nothing to see of that on Wayland, where a window can't be
    /// kept from taking the focus.
    Waiting {
        until: Instant,
        kind: CaptureKind,
        countdown: Option<Countdown>,
    },
    /// Waiting for the main window, or the last capture's overlay, to
    /// disappear. That starts with the first frame that sees this, as it
    /// is when the windows are closed.
    Hiding {
        since: Option<Instant>,
        kind: CaptureKind,
    },
    /// Waiting for the desktop portal (Wayland), which may be showing its
    /// own screenshot UI.
    Portal(mpsc::Receiver<pixelpouch_core::Result<PortalOutcome>>),
    /// The overlay is up.
    Selecting(Box<RegionOverlay>),
    /// The desktop is to ask what to record (Wayland).
    Sharing(Shared),
    /// A capture without selecting is ready to be handed over, with the overlay
    /// to flash it on.
    Done(Option<Capture>, Option<Box<RegionOverlay>>),
    /// The capture is taken and handed over; the overlay is flashing it.
    Flashing(Box<RegionOverlay>),
}

/// What a capture through the desktop portal produced.
#[derive(Debug)]
enum PortalOutcome {
    /// A screenshot to run our own overlay on.
    Frozen(FrozenDesktop),
    /// The finished capture, picked in the desktop's UI or full screen.
    Captured(Capture),
}

/// Captures through the desktop portal; blocks until it answers.
///
/// Region captures run our overlay on a frozen screenshot where that can
/// work (see [`portal::overlay_fits`]) and otherwise let the desktop's
/// screenshot UI pick the area. Window captures always do, because
/// Wayland apps can't see other windows. For recording this only selects a
/// region.
fn portal_capture(kind: CaptureKind) -> pixelpouch_core::Result<PortalOutcome> {
    let interactive = |mode| {
        Ok(PortalOutcome::Captured(portal::whole(portal::screenshot(
            mode,
        )?)))
    };
    match kind.of_picture() {
        _ if kind.records() => {
            let monitors = portal::monitors();
            if !portal::overlay_fits(&monitors) {
                let why = if monitors.len() > 1 {
                    "with several monitors"
                } else {
                    "without XWayland, which tells how large the monitor is"
                };
                return Err(pixelpouch_core::Error::Recording(format!(
                    "a region can't be recorded on Wayland {why}; record a window or the full \
                     screen instead"
                )));
            }
            Ok(PortalOutcome::Frozen(portal::freeze(&monitors)?))
        }
        CaptureKind::FullScreen => Ok(PortalOutcome::Captured(portal::whole(portal::screenshot(
            portal::Mode::Screen,
        )?))),
        CaptureKind::Window => interactive(portal::Mode::InteractiveWindow),
        _ => {
            let monitors = portal::monitors();
            if portal::overlay_fits(&monitors) {
                Ok(PortalOutcome::Frozen(portal::freeze(&monitors)?))
            } else {
                tracing::debug!(
                    monitors = monitors.len(),
                    "using the desktop's screenshot UI for the region"
                );
                interactive(portal::Mode::Interactive)
            }
        }
    }
}

/// The most recent capture, and whether it made it into the library.
#[derive(Debug)]
struct LastCapture {
    capture: NewCapture,
    saved: Result<Screenshot, String>,
}

/// Screenshots about to be deleted.
#[derive(Debug)]
struct PendingDelete {
    items: Vec<Screenshot>,
    /// They can't go to the trash, for this reason, so they would be gone
    /// for good.
    no_trash: Option<String>,
}

/// Why there is no library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trouble {
    /// Its folder isn't there; it is opened when it is.
    Unavailable,
    /// Its index is broken, and can be made anew.
    BrokenIndex,
    Other,
}

/// The open library: a background writer for new captures, a connection
/// of its own on the UI thread for reading, and the grid's thumbnails.
#[derive(Debug)]
struct LibraryState {
    writer: Option<Writer>,
    reader: Option<Library>,
    /// Keeps the index in line with the files, or waits for the library to
    /// be there.
    upkeep: Option<Upkeep>,
    trouble: Option<Trouble>,
    /// Reads the text in screenshots; `None` when that is turned off.
    text_reader: Option<TextReader>,
    /// Text was read that the search in the grid now finds.
    search_outdated: bool,
    searched: Instant,
    /// Why the library could not be opened.
    error: Option<String>,
    count: Option<u64>,
    /// How many of those are videos.
    videos: u64,
    grid: Grid,
    /// The grid shows favourites only. Not kept between sessions, so the
    /// library never opens looking emptier than it is.
    favourites_only: bool,
    /// The category and tag picked in the sidebar; not kept either.
    filter: Filter,
    search: SearchUi,
    labels: Labels,
    label_ui: LabelUi,
    thumbs: Thumbnails,
    /// Full-size images for the editor.
    loader: ImageLoader,
    /// The newest screenshots, below the editor.
    recent: Recent,
    /// Screenshots waiting for the user to confirm deleting them.
    pending_delete: Option<PendingDelete>,
    /// What was deleted last, to undo that.
    deleted: Option<Deleted>,
    /// Asking whether to rebuild the index.
    confirm_rebuild: bool,
    /// The outcome of the last copy or delete, for a few seconds.
    notice: Option<Notice>,
}

/// The screenshot to open when none was picked: the one with the path
/// `last_viewed`, or the newest if that is gone.
fn to_open(library: &Library, last_viewed: Option<&str>) -> Option<i64> {
    let last = last_viewed.and_then(|path| {
        library
            .find(path)
            .inspect_err(|e| tracing::warn!(error = %e, "could not find what was viewed last"))
            .ok()
            .flatten()
    });
    let newest = || {
        let query = PageQuery {
            after: None,
            limit: 1,
        };
        let page = library
            .page(&query)
            .inspect_err(|e| tracing::warn!(error = %e, "could not find the newest screenshot"));
        page.ok()?.items.into_iter().next()
    };
    last.or_else(newest).map(|s| s.id)
}

/// How often search results change at most because of newly read text.
const SEARCH_INTERVAL: Duration = Duration::from_secs(2);

/// What the system calls where deleted files go.
const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "trash"
};

/// How long a notice stays up.
const NOTICE_TIME: Duration = Duration::from_secs(4);
/// The same for one that takes longer to read or act on.
const LONG_NOTICE_TIME: Duration = Duration::from_secs(10);

/// How long a screenshot is in the editor before the settings remember it, so
/// that they aren't written for each one stepped past.
const REMEMBER_AFTER: Duration = Duration::from_secs(1);

/// How many captures that could not be saved are kept to try again.
const MAX_UNSAVED: usize = 10;

#[derive(Debug)]
struct Notice {
    text: String,
    error: bool,
    /// Offers to undo the last delete.
    undo: bool,
    since: Instant,
}

impl Notice {
    fn new(text: impl Into<String>, error: bool) -> Self {
        Self {
            text: text.into(),
            error,
            undo: false,
            since: Instant::now(),
        }
    }

    fn time_left(&self) -> Duration {
        let time = if self.undo || self.error {
            LONG_NOTICE_TIME
        } else {
            NOTICE_TIME
        };
        time.saturating_sub(self.since.elapsed())
    }
}

/// "1 screenshot", "3 screenshots".
fn screenshots(n: usize) -> String {
    if n == 1 {
        "1 screenshot".to_owned()
    } else {
        format!("{n} screenshots")
    }
}

/// Asking how to turn a video into something else, and doing it.
#[derive(Debug, Default)]
struct VideoDialogs {
    gif_dialog: Option<gif_export::Dialog>,
    gif_saver: Option<Saver>,
    trim_dialog: Option<video_trim::Dialog>,
    trimmer: Option<Trimmer>,
}

impl VideoDialogs {
    fn is_open(&self) -> bool {
        self.gif_dialog.is_some()
            || self.gif_saver.is_some()
            || self.trim_dialog.is_some()
            || self.trimmer.is_some()
    }
}

/// What to call `n` of which so many are videos: "2 videos",
/// "3 screenshots and videos".
fn items(n: usize, videos: usize) -> String {
    match (n, videos) {
        (_, 0) => screenshots(n),
        (1, 1) => "1 video".to_owned(),
        _ if n == videos => format!("{n} videos"),
        _ => format!("{n} screenshots and videos"),
    }
}

/// [`items`], for these.
fn items_of(list: &[Screenshot]) -> String {
    items(list.len(), list.iter().filter(|s| s.is_video()).count())
}

/// "1 file", "3 files".
fn files(n: usize) -> String {
    if n == 1 {
        "1 file".to_owned()
    } else {
        format!("{n} files")
    }
}

/// What a rescan found.
fn scan_summary(report: &ScanReport) -> String {
    let parts: Vec<String> = [
        (report.added.len(), "added"),
        (report.removed.len(), "removed"),
        (report.renamed.len(), "renamed"),
        (report.changed.len(), "changed"),
        (report.unreadable.len(), "could not be read"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{n} {what}"))
    .collect();
    if parts.is_empty() {
        "The library is up to date.".to_owned()
    } else {
        format!("Rescanned the library: {}.", parts.join(", "))
    }
}

/// What an import did.
fn import_summary(report: &ImportReport) -> String {
    let mut text = if report.cancelled {
        format!("Stopped after importing {}.", files(report.added.len()))
    } else {
        format!("Imported {}.", files(report.added.len()))
    };
    if report.duplicates > 0 {
        let _ = write!(text, " {} already in the library.", report.duplicates);
    }
    if !report.failed.is_empty() {
        let _ = write!(text, " {} could not be read.", report.failed.len());
    }
    text
}

impl Drop for LibraryState {
    fn drop(&mut self) {
        // What was deleted last is only kept for undoing that.
        if self.deleted.is_some()
            && let Some(reader) = &self.reader
        {
            reader.clear_undo();
        }
    }
}

impl LibraryState {
    /// Opens the library at `root`. One that `existed` isn't made anew if
    /// its folder is gone.
    fn open(ctx: &egui::Context, root: &Path, existed: bool, sender: &EventSender) -> Self {
        let mut errors = Vec::new();
        let opened = if existed {
            Library::open_existing(root)
        } else {
            Library::open(root)
        };
        let trouble = opened.as_ref().err().map(|e| match e {
            Error::LibraryUnavailable(_) => Trouble::Unavailable,
            Error::Database(_) => Trouble::BrokenIndex,
            _ => Trouble::Other,
        });
        let reader = opened
            .inspect_err(|e| {
                tracing::warn!(error = %e, root = %root.display(), "could not open the library");
                errors.push(e.to_string());
            })
            .ok();
        if let Some(reader) = &reader {
            // From a run that didn't end well.
            reader.clear_undo();
        }
        let news = {
            let sender = sender.clone();
            move |news| sender.send(Event::Upkeep(news))
        };
        let upkeep = match trouble {
            None => Some(Upkeep::spawn(root, news)),
            Some(Trouble::Unavailable) => Some(Upkeep::wait_for(root, news)),
            Some(_) => None,
        };
        let sender = sender.clone();
        let writer = Writer::spawn(root, move |saved| {
            sender.send(Event::Saved(Box::new(saved)));
        })
        .inspect_err(|e| {
            tracing::error!(error = %e, "could not start the library writer");
            errors.push(format!("could not start saving: {e}"));
        })
        .ok();
        let mut state = Self {
            writer,
            reader,
            upkeep,
            trouble,
            text_reader: None,
            search_outdated: false,
            searched: Instant::now(),
            error: (!errors.is_empty()).then(|| errors.join("; ")),
            count: None,
            videos: 0,
            grid: Grid::default(),
            favourites_only: false,
            filter: Filter::default(),
            search: SearchUi::default(),
            labels: Labels::default(),
            label_ui: LabelUi::default(),
            thumbs: Thumbnails::new(ctx, root, thumbnails::DEFAULT_BUDGET),
            loader: ImageLoader::new(ctx),
            recent: Recent::default(),
            pending_delete: None,
            deleted: None,
            confirm_rebuild: false,
            notice: None,
        };
        state.refresh();
        state
    }

    /// Reads the library again after it changed: the grid, the count and
    /// the categories and tags.
    fn refresh(&mut self) {
        self.grid.reset();
        self.count = self.reader.as_ref().and_then(|r| {
            r.count()
                .inspect_err(|e| tracing::warn!(error = %e, "could not count the library"))
                .ok()
        });
        if let Some(reader) = &self.reader {
            self.videos = reader.count_videos().unwrap_or_default();
            self.labels.reload(reader);
        }
    }

    /// Says how much is in the library.
    fn contents(&self) -> String {
        let number = |n| usize::try_from(n).unwrap_or(usize::MAX);
        items(number(self.count.unwrap_or_default()), number(self.videos))
    }

    /// What to call the ones with these ids.
    fn items_with(&self, ids: &[i64]) -> String {
        let found = self.reader.as_ref().and_then(|r| r.get_many(ids).ok());
        found.map_or_else(|| screenshots(ids.len()), |found| items_of(&found))
    }

    /// Starts or stops reading the text in screenshots.
    fn read_text(&mut self, on: bool, root: &Path, sender: &EventSender) {
        self.text_reader = (on && self.reader.is_some()).then(|| {
            let sender = sender.clone();
            TextReader::spawn(root, move |id| sender.send(Event::TextRead(id)))
        });
    }

    /// The text in a screenshot was read.
    fn text_read(&mut self, id: i64) {
        if let Some(reader) = &self.reader {
            self.search_outdated |= reader
                .has_words_of(id, self.search.search())
                .inspect_err(|e| tracing::warn!(error = %e, "could not search new text"))
                .unwrap_or_default();
        }
    }

    /// Searches again if text was read that belongs in the results, but not
    /// for each screenshot while going through the library.
    fn update_search(&mut self, ctx: &egui::Context) {
        if !self.search_outdated {
            return;
        }
        let left = SEARCH_INTERVAL.saturating_sub(self.searched.elapsed());
        if left.is_zero() {
            self.grid.reset();
            self.search_outdated = false;
            self.searched = Instant::now();
        } else {
            ctx.request_repaint_after(left);
        }
    }

    /// Where to start: in the editor, unless there is nothing to open in it.
    fn main_section(&self) -> Section {
        if self.count.is_some_and(|n| n > 0) {
            Section::Editor
        } else {
            Section::Library
        }
    }

    /// Has the grid show what the settings, filters and search ask for.
    fn update_view(&mut self, view: &LibraryView) {
        self.grid.set_view(ViewQuery {
            sort: view.sort,
            descending: view.descending,
            group: view.group,
            favourites_only: self.favourites_only,
            category: self.filter.category,
            tag: self.filter.tag,
            search: self.search.search().clone(),
            by_relevance: self.search.by_relevance,
        });
    }

    fn activity(&self) -> Option<Activity> {
        self.upkeep.as_ref().and_then(Upkeep::activity)
    }

    /// Whether a dialog is open that takes the keyboard.
    fn has_dialog(&self) -> bool {
        self.pending_delete.is_some() || self.confirm_rebuild || self.label_ui.is_open()
    }

    /// Has the text in these screenshots read.
    fn read_text_of(&self, ids: &[i64]) {
        if let Some(text_reader) = &self.text_reader {
            text_reader.read_all(ids);
        }
    }

    /// The files were compared with the index.
    fn scanned(&mut self, result: Result<ScanReport, Error>, asked: bool) {
        match result {
            Ok(report) => {
                if !report.is_unchanged() {
                    self.read_text_of(&report.added);
                    self.read_text_of(&report.changed);
                    self.grid.forget(&report.removed);
                    if !report.changed.is_empty() {
                        self.loader.reset();
                    }
                    self.refresh();
                }
                if asked {
                    self.notice = Some(Notice::new(scan_summary(&report), false));
                }
            }
            Err(Error::Cancelled) => {}
            Err(e) => self.failed("Could not rescan the library", &e),
        }
    }

    /// The index was made anew, so every id is another one.
    fn rebuilt(&mut self, result: Result<RebuildReport, Error>) {
        match result {
            Ok(report) => {
                self.pending_delete = None;
                self.loader.reset();
                self.grid.clear_selection();
                self.recent.deselect();
                self.filter = Filter::default();
                self.refresh();
                let mut text = format!("Rebuilt the index with {}.", self.contents());
                if !report.unreadable.is_empty() {
                    let _ = write!(
                        text,
                        " {} could not be read.",
                        files(report.unreadable.len())
                    );
                }
                self.notice = Some(Notice::new(text, !report.unreadable.is_empty()));
            }
            Err(Error::Cancelled) => {
                self.notice = Some(Notice::new("The index was left as it was.", false));
            }
            Err(e) => self.failed("Could not rebuild the index", &e),
        }
    }

    fn imported(&mut self, result: Result<ImportReport, Error>) {
        // Also after an error, as some may have been added before it.
        self.refresh();
        match result {
            Ok(report) => {
                self.read_text_of(&report.added);
                self.grid.select(&report.added);
                self.notice = Some(Notice::new(
                    import_summary(&report),
                    !report.failed.is_empty(),
                ));
            }
            Err(e) => self.failed("Could not import the folder", &e),
        }
    }

    /// Reports a failed change to the library.
    fn failed(&mut self, what: &str, e: &pixelpouch_library::Error) {
        tracing::warn!(error = %e.without_names(), "{what}");
        tracing::debug!(error = %e, "in full");
        self.notice = Some(Notice::new(format!("{what}: {e}"), true));
    }
}

/// What the sort direction button says for an order.
fn direction_label(sort: SortBy, descending: bool) -> &'static str {
    match (sort, descending) {
        (SortBy::Captured | SortBy::Edited, true) => "Newest first",
        (SortBy::Captured | SortBy::Edited, false) => "Oldest first",
        (SortBy::FileSize, true) => "Largest first",
        (SortBy::FileSize, false) => "Smallest first",
        (SortBy::SourceApp | SortBy::Name | SortBy::Category, false) => "A to Z",
        (SortBy::SourceApp | SortBy::Name | SortBy::Category, true) => "Z to A",
    }
}

/// Sort, direction, grouping and the favourites filter, above the grid.
/// Sort and grouping are settings, so they are kept between sessions; a
/// search for words is sorted by relevance until another order is picked.
fn view_controls(
    ui: &mut egui::Ui,
    view: &mut LibraryView,
    favourites_only: &mut bool,
    search: &mut SearchUi,
) {
    ui.label("Sort by");
    let before = view.sort;
    let relevance = search.has_words() && search.by_relevance;
    egui::ComboBox::from_id_salt("library-sort")
        .selected_text(if relevance {
            "Relevance"
        } else {
            view.sort.label()
        })
        .show_ui(ui, |ui| {
            if search.has_words() && ui.selectable_label(relevance, "Relevance").clicked() {
                search.by_relevance = true;
            }
            for sort in SortBy::ALL {
                let on = !relevance && view.sort == sort;
                if ui.selectable_label(on, sort.label()).clicked() {
                    view.sort = sort;
                    if search.has_words() {
                        search.by_relevance = false;
                    }
                }
            }
        });
    // A new order starts in the direction it is usually wanted in.
    if view.sort != before {
        view.descending = view.sort.descending_by_default();
    }
    if relevance {
        ui.weak("Best match first");
    } else if ui
        .button(direction_label(view.sort, view.descending))
        .on_hover_text("Reverse the order")
        .clicked()
    {
        view.descending = !view.descending;
    }
    ui.separator();
    ui.label("Group by");
    egui::ComboBox::from_id_salt("library-group")
        .selected_text(view.group.label())
        .show_ui(ui, |ui| {
            for group in GroupBy::ALL {
                ui.selectable_value(&mut view.group, group, group.label());
            }
        });
    ui.separator();
    ui.toggle_value(favourites_only, (icon(Icon::Star), "Favourites only"))
        .on_hover_text("Show only starred screenshots");
}

/// The controls above the grid: order, grouping, favourites, thumbnail
/// size, and how many are selected.
fn grid_toolbar(
    ui: &mut egui::Ui,
    view: &mut LibraryView,
    favourites_only: &mut bool,
    search: &mut SearchUi,
    (found, selected): (usize, usize),
) {
    ui.horizontal_wrapped(|ui| {
        view_controls(ui, view, favourites_only, search);
        ui.separator();
        let mut size = view.thumbnail_size();
        ui.label("Thumbnail size");
        ui.add(
            egui::Slider::new(
                &mut size,
                pixelpouch_core::settings::LibraryView::THUMBNAIL_SIZES,
            )
            .show_value(false),
        )
        .on_hover_text("Ctrl + mouse wheel also changes it");
        // Ctrl + wheel (or a pinch) over the grid.
        let zoom = ui.input(egui::InputState::zoom_delta);
        if (zoom - 1.0).abs() > f32::EPSILON {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let zoomed = (size as f32 * zoom).round() as u32;
            size = zoomed;
        }
        view.thumbnail_size = size;
        view.thumbnail_size = view.thumbnail_size();
        if !search.search().is_empty() {
            ui.separator();
            ui.label(format!("{found} found"));
        }
        if selected > 0 {
            ui.separator();
            ui.label(format!("{selected} selected"));
        }
    });
}

/// Shows a recent notice at the bottom of the window, over what is there so
/// that nothing moves, and forgets it after a few seconds. Returns whether to
/// undo the last delete.
fn show_notice(ctx: &egui::Context, notice: &mut Option<Notice>) -> bool {
    let Some(n) = notice else {
        return false;
    };
    let left = n.time_left();
    if left.is_zero() {
        *notice = None;
        return false;
    }
    ctx.request_repaint_after(left);
    egui::Area::new(egui::Id::unique("library-notice"))
        .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -24.0])
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style())
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if n.error {
                            ui.colored_label(ui.visuals().error_fg_color, &n.text);
                        } else {
                            ui.label(&n.text);
                        }
                        n.undo
                            && ui
                                .button("Undo")
                                .on_hover_text("Ctrl+Z also undoes it")
                                .clicked()
                    })
                    .inner
                })
                .inner
        })
        .inner
}

/// Says that something was copied, or why not.
fn copied(result: Result<(), String>, what: &str) -> Notice {
    match result {
        Ok(()) => Notice::new(what, false),
        Err(e) => {
            tracing::warn!(error = %e, "could not copy");
            Notice::new(format!("Could not copy: {e}"), true)
        }
    }
}

/// How a finished capture was taken, as the library records it.
fn capture_mode(kind: CaptureKind, capture: &Capture) -> CaptureMode {
    if capture.window.is_some() {
        CaptureMode::Window
    } else if kind.of_picture() == CaptureKind::FullScreen {
        CaptureMode::FullScreen
    } else {
        CaptureMode::Region
    }
}

/// What is known about the window that was captured.
fn app_and_title(window: Option<CapturedWindow>) -> (Option<String>, Option<String>) {
    window.map_or((None, None), |w| {
        let non_empty = |s: String| (!s.is_empty()).then_some(s);
        (non_empty(w.app_name), non_empty(w.title))
    })
}

/// Snapshots the windows on screen right after freezing, so the overlay
/// outlines what the frozen image shows. Without a window list the overlay
/// still offers whole monitors and free selection.
fn list_windows(backend: &impl CaptureBackend, frozen: &FrozenDesktop) -> WindowPicker {
    let start = Instant::now();
    let windows = backend.windows().unwrap_or_else(|e| {
        tracing::warn!(error = %e, "could not list windows");
        Vec::new()
    });
    let monitors = frozen.monitors().iter().map(|m| m.info.clone()).collect();
    let picker = WindowPicker::new(windows, monitors, Some(std::process::id()));
    tracing::debug!(
        elapsed = ?start.elapsed(),
        windows = picker.windows().len(),
        "windows listed"
    );
    picker
}

/// Opens the library the settings name, and remembers that it was there.
fn open_library(
    ctx: &egui::Context,
    settings: &mut Settings,
    sender: &EventSender,
) -> LibraryState {
    let root = &settings.library_dir;
    let existed = settings.last_library.as_ref() == Some(root);
    let mut library = LibraryState::open(ctx, root, existed, sender);
    library.read_text(settings.recognize_text, root, sender);
    if library.reader.is_some() {
        settings.last_library = Some(root.clone());
    }
    library
}

/// Top-level sections reachable from the navigation bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Editor,
    Library,
    Settings,
}

impl Section {
    pub const ALL: [Self; 3] = [Self::Editor, Self::Library, Self::Settings];

    pub fn label(self) -> &'static str {
        match self {
            Self::Editor => "Editor",
            Self::Library => "Library",
            Self::Settings => "Settings",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Editor => Icon::Pencil,
            Self::Library => Icon::Images,
            Self::Settings => Icon::Settings,
        }
    }
}

#[derive(Debug)]
pub struct PixelPouchApp {
    section: Section,
    /// Live settings; every part of the app reads from here, so edits apply immediately.
    settings: Settings,
    /// What was last written to disk, to detect changes.
    saved: Settings,
    /// `None` when the platform has no config directory; settings then live in memory only.
    store: Option<SettingsStore>,
    /// Last save error, shown on the settings screen.
    save_error: Option<String>,
    region: RegionCapture,
    /// What the current (or last) capture is, and when the screen was
    /// taken; an area is picked on a frozen image, so that is the moment
    /// the capture shows.
    capture_kind: CaptureKind,
    /// How the current capture is taken.
    capture_options: CaptureOptions,
    captured_at: SystemTime,
    /// The program that waits for the current capture. It gets the capture
    /// instead of the library.
    caller: Option<Caller>,
    /// Another program that records what was selected.
    other_recording: Option<OtherRecording>,
    recording: Option<Recording>,
    /// How large the screenshot was that a region is selected on (Wayland).
    frozen_size: (u32, u32),
    window: MainWindow,
    library: LibraryState,
    /// The screenshot being edited, which stays open while other sections
    /// are shown.
    editor: Option<EditorPage>,
    /// The editor's tool, kept from one screenshot to the next.
    tool: Tool,
    /// When that was opened.
    opened: Instant,
    /// When the capture was taken that opens in the editor once it is saved.
    awaited: Option<SystemTime>,
    /// The section the last capture was started from, until it is known
    /// whether it was saved.
    captured_from: Option<Section>,
    last_capture: Option<LastCapture>,
    capture_error: Option<String>,
    /// Whether macOS lets PixelPouch capture the screen.
    screen_access: ScreenAccess,
    /// Captures that could not be saved, to be saved when the library is
    /// back.
    unsaved: Vec<NewCapture>,
    /// Asking about a new folder for the library.
    location_prompt: Option<Prompt>,
    /// The library is being moved.
    mover: Option<Mover>,
    /// What is asked or done about a video.
    video: VideoDialogs,
    /// Hotkeys, the tray, other instances and the library writer report here.
    events: mpsc::Receiver<Event>,
    sender: EventSender,
    /// `None` when the platform has no tray; closing the window then quits.
    tray: Option<Tray>,
    tray_error: Option<String>,
    hotkeys: HotkeyService,
    /// The last result of updating the start-at-login entry.
    autostart_error: Option<String>,
    updates: UpdateChecker,
    clipboard: Clipboard,
    /// Tell egui that the mouse button is up, after something was dragged
    /// into another app.
    release_pointer: bool,
    /// Quit was chosen, so a close request must not be turned into a hide.
    quitting: bool,
    /// Wayland: captures go through the desktop portal, and the window can
    /// only be minimized, not hidden.
    wayland: bool,
}

/// What the app keeps track of about its main window.
#[allow(clippy::struct_excessive_bools)] // independent facts
#[derive(Debug, Default)]
struct MainWindow {
    /// Whether it is shown, as far as we've asked for it.
    visible: bool,
    /// How it comes back after the current capture.
    after_capture: Return,
    /// The same for the current recording.
    after_recording: Return,
    handle: Option<MainWindowHandle>,
    /// It was hidden without winit knowing, to show it in the same place.
    #[cfg(windows)]
    hidden_in_place: bool,
    /// It was shown to go behind the other windows, which the window manager
    /// only does once it is there.
    #[cfg(target_os = "linux")]
    lower: bool,
    /// Where it was before it was hidden; some X11 window managers place it
    /// anew when it is shown again.
    pos: Option<egui::Pos2>,
    /// Whether it was maximized before it was hidden, or is to be at first.
    maximized: bool,
    /// It hasn't been shown yet since the start.
    just_started: bool,
    size: window_size::Watch,
    /// eframe shows the window after painting its first frame whatever the
    /// viewport builder said, so a hidden start hides it again afterwards.
    hide_after_first_frame: bool,
    leaving: Leaving,
}

/// How the main window comes back after a capture.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Return {
    /// It stays as it is: in the tray or minimized.
    #[default]
    No,
    /// It wasn't in use, so it comes back without the focus, behind other
    /// windows.
    Behind,
    /// It comes to the front.
    Front,
}

impl Return {
    /// For a window that is hidden for a capture.
    fn of(window: &egui::ViewportInfo) -> Self {
        if window.focused == Some(false) {
            Self::Behind
        } else {
            Self::Front
        }
    }
}

/// A recording by another program, which PixelPouch's windows stay away for.
#[derive(Debug)]
struct OtherRecording {
    /// Its [`Caller::id`].
    id: u64,
    /// What to tell it once the windows are gone.
    answer: Option<(Caller, selection::Answer)>,
}

/// Whether the main window at the start, or a capture's overlay, may still be
/// on the screen after it was done with.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Leaving {
    #[default]
    Gone,
    /// The overlay only closes in the next frame.
    NextFrame,
    /// It was told to go then, which takes a moment.
    Since(Instant),
}

impl PixelPouchApp {
    /// Sets up the app and its tray icon, hotkeys and single-instance
    /// listener. Runs on the main thread with the event loop running, as
    /// the tray and hotkeys require on macOS and Windows.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        store: Option<SettingsStore>,
        mut settings: Settings,
        startup: Startup,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        icons::install(ctx);
        theme::install(ctx);
        tracing::info!(library = %settings.library_dir.display(), "settings loaded");
        theme::apply(ctx, settings.theme);

        let (sender, events) = events::channel(ctx);
        events::forward_system_events(&sender);
        if let Some(primary) = startup.instance {
            primary.serve(sender.clone());
        }
        let tray = Tray::create(settings.capture.delay)
            .inspect_err(|e| tracing::warn!(error = %e, "no tray icon"));
        let (tray, tray_error) = match tray {
            Ok(tray) => (Some(tray), None),
            Err(e) => (None, Some(e)),
        };
        let wayland = DisplayServer::current().is_wayland();
        if wayland {
            tracing::info!("Wayland session; capturing through the desktop portal");
        }
        let mut hotkeys = HotkeyService::new(&settings.hotkeys, &sender);
        hotkeys.apply(&settings.hotkeys);
        let autostart_error = autostart::set(settings.start_with_os).err();
        if let Some(e) = &autostart_error {
            tracing::warn!(error = %e, "could not update start at login");
        }

        let mut window_visible = !startup.hidden;
        if startup.hidden && tray.is_none() && startup.capture.is_none() && !startup.for_selection {
            // Without a tray icon there'd be no way to reach a hidden window.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            window_visible = true;
        }
        let mut region = RegionCapture::Idle;
        if let Some(kind) = startup.capture {
            if wayland {
                // The window can't start hidden on Wayland; it is minimized
                // after its first frame, so wait for that to finish.
                region = match settings.capture.delay {
                    0 => RegionCapture::Hiding { since: None, kind },
                    delay => RegionCapture::Waiting {
                        until: Instant::now() + Duration::from_secs(delay.into()),
                        kind,
                        countdown: None,
                    },
                };
            } else {
                sender.send(Event::Request(Request::Capture(kind)));
            }
        }

        let screen_access = ScreenAccess::new(&sender);
        share::clean_up();
        let updates = UpdateChecker::new(settings.check_for_updates, &sender);
        let saved = settings.clone();
        let maximized = settings.window.maximized;
        let library = open_library(ctx, &mut settings, &sender);

        Self {
            section: library.main_section(),
            saved,
            settings,
            store,
            save_error: None,
            region,
            capture_kind: startup.capture.unwrap_or(CaptureKind::Region),
            capture_options: CaptureOptions::default(),
            captured_at: SystemTime::now(),
            caller: None,
            other_recording: None,
            recording: None,
            frozen_size: (0, 0),
            window: MainWindow {
                visible: window_visible,
                hide_after_first_frame: !window_visible,
                handle: MainWindowHandle::new(cc),
                maximized,
                just_started: true,
                ..MainWindow::default()
            },
            library,
            editor: None,
            tool: Tool::default(),
            opened: Instant::now(),
            awaited: None,
            captured_from: None,
            last_capture: None,
            capture_error: None,
            screen_access,
            unsaved: Vec::new(),
            location_prompt: None,
            mover: None,
            video: VideoDialogs::default(),
            events,
            sender,
            tray,
            tray_error,
            hotkeys,
            autostart_error,
            updates,
            clipboard: Clipboard::default(),
            release_pointer: false,
            quitting: false,
            wayland,
        }
    }

    /// Acts on queued hotkey presses, tray clicks and requests from other
    /// instances.
    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.events.try_recv() {
            let request = match event {
                Event::Request(request) => Some(request),
                Event::Select(request, caller) => {
                    self.select_for(ctx, request, caller);
                    None
                }
                Event::CallerGone(id) => {
                    self.caller_gone(ctx, id);
                    None
                }
                Event::Hotkey(id) => self.hotkeys.capture_for(id).map(Request::Capture),
                Event::Menu(id) => self.tray.as_ref().and_then(|t| t.request_for(&id)),
                Event::ShortcutsChanged => {
                    self.hotkeys.refresh();
                    ctx.request_repaint();
                    None
                }
                Event::Saved(saved) => {
                    self.capture_saved(ctx, *saved);
                    None
                }
                Event::RecordingEnded => {
                    if let Some(recording) = &mut self.recording {
                        recording.save(&self.settings.library_dir, &self.sender);
                    }
                    None
                }
                Event::RecordingSaved(saved) => {
                    self.recording_saved(ctx, *saved);
                    None
                }
                Event::Upkeep(news) => {
                    self.upkeep_news(ctx, news);
                    ctx.request_repaint();
                    None
                }
                Event::Shared(done) => {
                    self.shared(done);
                    ctx.request_repaint();
                    None
                }
                Event::GifSaved(saved) => {
                    self.gif_saved(saved);
                    ctx.request_repaint();
                    None
                }
                Event::Trimmed(trimmed) => {
                    self.video_trimmed(ctx, *trimmed);
                    ctx.request_repaint();
                    None
                }
                Event::Updates(status) => {
                    self.updates.set_status(status);
                    ctx.request_repaint();
                    None
                }
                Event::ScreenAllowed => {
                    self.screen_access.was_allowed();
                    ctx.request_repaint();
                    None
                }
                Event::Move(news) => {
                    self.move_news(ctx, *news);
                    ctx.request_repaint();
                    None
                }
                Event::TextRead(id) => {
                    if let Some(id) = id {
                        self.library.text_read(id);
                        if let Some(editor) = &mut self.editor {
                            editor.text_read(id);
                        }
                    }
                    ctx.request_repaint();
                    None
                }
            };
            if let Some(request) = request {
                tracing::debug!(?request, "handling request");
                self.handle_request(ctx, request);
            }
        }
    }

    fn upkeep_news(&mut self, ctx: &egui::Context, news: News) {
        match news {
            News::Progress => {}
            News::Scanned { result, asked } => {
                let changes = result.as_ref().is_ok_and(|r| !r.is_unchanged());
                self.library.scanned(result, asked);
                if changes {
                    self.follow_edited();
                }
            }
            News::Rebuilt(result) => {
                let done = result.is_ok();
                self.library.rebuilt(result);
                if done {
                    self.follow_edited();
                    self.library.read_text(
                        self.settings.recognize_text,
                        &self.settings.library_dir,
                        &self.sender,
                    );
                }
            }
            News::Imported(result) => self.library.imported(result),
            News::Gone | News::Back => self.reopen_library(ctx),
        }
    }

    /// Opens the library again, after its folder went away or came back.
    fn reopen_library(&mut self, ctx: &egui::Context) {
        self.save_edited(ctx, true);
        // Its id may be another screenshot's in this library.
        self.awaited = None;
        self.library = open_library(ctx, &mut self.settings, &self.sender);
        self.save_unsaved();
        self.follow_edited();
    }

    /// Saves what was changed in the editor, if it is time to or with `now`
    /// right away.
    fn save_edited(&mut self, ctx: &egui::Context, now: bool) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        if editor.save(ctx, self.library.reader.as_mut(), now) {
            self.library.grid.reset();
            ctx.request_repaint();
        }
    }

    /// Keeps the editor on its screenshot after the library changed, or
    /// closes it if that is gone.
    fn follow_edited(&mut self) {
        // Without a library, it waits for that to come back.
        let (Some(editor), Some(reader)) = (&mut self.editor, &self.library.reader) else {
            return;
        };
        if !editor.follow(reader) {
            tracing::info!(id = editor.screenshot().id, "what was edited is gone");
            self.editor = None;
        }
    }

    /// Tries again to save captures that could not be saved.
    fn save_unsaved(&mut self) {
        if self.library.reader.is_none() {
            return;
        }
        if let Some(writer) = &self.library.writer {
            for capture in std::mem::take(&mut self.unsaved) {
                writer.save(capture, self.settings.image_format);
            }
            self.capture_error = None;
        }
    }

    /// Does what was asked for the library in the settings.
    fn library_request(&mut self, request: LibraryRequest) {
        let upkeep = self.library.upkeep.as_ref();
        match request {
            LibraryRequest::Relocate(picked) => {
                if picked == self.settings.library_dir {
                } else if self.library.count.is_some_and(|n| n > 0) {
                    self.location_prompt = Some(Prompt::new(picked));
                } else {
                    // There is nothing to move.
                    self.settings.library_dir = picked;
                }
            }
            LibraryRequest::Rebuild => self.library.confirm_rebuild = true,
            LibraryRequest::Rescan => {
                if let Some(upkeep) = upkeep {
                    upkeep.scan();
                }
                self.section = Section::Library;
            }
            LibraryRequest::Import(from) => {
                if let Some(upkeep) = upkeep {
                    upkeep.import(from);
                }
                self.section = Section::Library;
            }
            LibraryRequest::Cancel => {
                if let Some(upkeep) = upkeep {
                    upkeep.cancel();
                }
            }
        }
    }

    /// The dialogs about where the library is, over any section.
    fn location_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(mover) = &self.mover {
            mover.show(ctx);
        }
        self.rebuild_dialog(ctx);
        let Some(prompt) = &self.location_prompt else {
            return;
        };
        let current = &self.settings.library_dir;
        let Some(answer) = prompt.show(ctx, current, &self.library.contents()) else {
            return;
        };
        self.location_prompt = None;
        match answer {
            Answer::Cancel => {}
            Answer::Switch(to) => self.settings.library_dir = to,
            Answer::Move(to) => self.move_library(to),
        }
    }

    fn move_library(&mut self, to: PathBuf) {
        let sender = self.sender.clone();
        let from = self.settings.library_dir.clone();
        tracing::info!(from = %from.display(), to = %to.display(), "moving the library");
        if let Some(editor) = &mut self.editor {
            editor.release_file();
        }
        // What it stored in the old index from now on would be lost.
        self.library.text_reader = None;
        match Mover::copy(from, to, move |news| {
            sender.send(Event::Move(Box::new(news)));
        }) {
            Ok(mover) => self.mover = Some(mover),
            Err(e) => self.move_failed(&e.into()),
        }
    }

    /// The library stays where it is.
    fn move_failed(&mut self, e: &Error) {
        self.library.read_text(
            self.settings.recognize_text,
            &self.settings.library_dir,
            &self.sender,
        );
        self.section = Section::Library;
        if matches!(e, Error::Cancelled) {
            self.library.notice = Some(Notice::new("The library was not moved.", false));
        } else {
            self.library.failed("The library was not moved", e);
        }
    }

    fn move_news(&mut self, ctx: &egui::Context, news: MoveNews) {
        match news {
            MoveNews::Progress => {}
            MoveNews::Copied(Err(e)) => {
                self.mover = None;
                self.move_failed(&e);
            }
            MoveNews::Copied(Ok(relocation)) => {
                self.mover = None;
                // Written before anything is removed, or a crash would leave
                // the settings pointing at a library that is gone. Dropping
                // `relocation` removes the copy.
                let mut settings = self.settings.clone();
                settings.library_dir = relocation.target().to_path_buf();
                settings.last_library = Some(settings.library_dir.clone());
                if let Some(store) = &self.store
                    && let Err(e) = store.save(&settings)
                {
                    self.move_failed(&e);
                    return;
                }
                let before = std::mem::replace(&mut self.settings, settings);
                // Opens the new library; the old one's writer finishes first.
                self.apply_changes(ctx);
                if let Some(e) = self.library.error.clone()
                    && self.library.reader.is_none()
                {
                    self.settings = before;
                    self.apply_changes(ctx);
                    self.move_failed(&Error::BadFolder(e));
                    return;
                }
                let sender = self.sender.clone();
                let finishing = Mover::finish(relocation, move |news| {
                    sender.send(Event::Move(Box::new(news)));
                });
                self.section = Section::Library;
                match finishing {
                    Ok(mover) => self.mover = Some(mover),
                    Err(e) => self
                        .library
                        .failed("The old library was not removed", &e.into()),
                }
            }
            MoveNews::Finished(report) => {
                self.mover = None;
                if report.late > 0
                    && let Some(upkeep) = &self.library.upkeep
                {
                    upkeep.scan();
                }
                let to = self.settings.library_dir.display();
                self.library.notice = Some(if report.left > 0 {
                    Notice::new(
                        format!(
                            "Moved the library to {to}. {} could not be removed from the old \
                             folder.",
                            files(report.left)
                        ),
                        true,
                    )
                } else {
                    Notice::new(format!("Moved the library to {to}."), false)
                });
            }
        }
    }

    /// Whether a dialog is open that takes the keyboard.
    fn has_dialog(&self) -> bool {
        self.library.has_dialog()
            || self.location_prompt.is_some()
            || self.mover.is_some()
            || self.video.is_open()
            || self.screen_access.guide.is_some()
    }

    /// The dialog about the permission to record the screen, over any section.
    fn screen_access_dialog(&mut self, ctx: &egui::Context) {
        let asked = &mut self.settings.screen_access_asked;
        let guide = self.screen_access.guide.as_mut();
        match guide.and_then(|g| g.show(ctx, asked)) {
            None => {}
            Some(screen_access::Answer::NotNow) => self.screen_access.guide = None,
            Some(screen_access::Answer::Restart) => match screen_access::start_again_after_exit() {
                Ok(()) => self.handle_request(ctx, Request::Quit),
                Err(e) => {
                    tracing::warn!(error = %e, "could not restart");
                    self.screen_access.guide = None;
                    self.section = Section::Library;
                    self.library.notice = Some(Notice::new(
                        format!("Could not restart, please quit and open PixelPouch again: {e}"),
                        true,
                    ));
                }
            },
        }
    }

    /// Asks before rebuilding the index.
    fn rebuild_dialog(&mut self, ctx: &egui::Context) {
        if !self.library.confirm_rebuild {
            return;
        }
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("rebuild-index")).show(ctx, |ui| {
            ui.set_max_width(400.0);
            ui.heading("Rebuild the index?");
            ui.add_space(4.0);
            ui.label(
                "PixelPouch reads every screenshot again to make a new index. Your screenshots, \
                 categories, tags and favourites are kept.",
            );
            if self.settings.recognize_text {
                ui.label("The text in them is read again afterwards, which can take a while.");
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Rebuild").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() {
            answer.get_or_insert(false);
        }
        if let Some(rebuild) = answer {
            self.library.confirm_rebuild = false;
            if rebuild && let Some(upkeep) = &self.library.upkeep {
                upkeep.rebuild();
                self.section = Section::Library;
            }
        }
    }

    /// What to show instead of a library that isn't open.
    fn no_library_ui(&mut self, ui: &mut egui::Ui) {
        let Some(trouble) = self.library.trouble else {
            return;
        };
        let folder = self.settings.library_dir.display().to_string();
        let error = self.library.error.clone().unwrap_or_default();
        let mut reopen = false;
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.heading(if trouble == Trouble::Unavailable {
                "The library isn't available"
            } else {
                "The library could not be opened"
            });
            ui.add_space(4.0);
            ui.monospace(&folder);
            ui.add_space(4.0);
            match trouble {
                Trouble::Unavailable => {
                    ui.label(
                        "This folder is missing or empty. If it is on a drive or network that \
                         isn't connected, connect it: the library opens by itself.",
                    );
                }
                Trouble::BrokenIndex => {
                    ui.colored_label(ui.visuals().error_fg_color, &error);
                    ui.label(
                        "Its index can be made anew from the files. Your screenshots, \
                         categories, tags and favourites are kept.",
                    );
                }
                Trouble::Other => {
                    ui.colored_label(ui.visuals().error_fg_color, &error);
                }
            }
            if !self.unsaved.is_empty() {
                ui.label(format!(
                    "{} waiting to be saved when it opens. Don't quit PixelPouch before then.",
                    screenshots(self.unsaved.len())
                ));
            }
            ui.add_space(12.0);
            if ui.button("Try again").clicked() {
                reopen = true;
            }
            if trouble == Trouble::BrokenIndex && ui.button("Make a new index").clicked() {
                // Nothing else has it open, as it can't be opened.
                match Library::set_index_aside(&self.settings.library_dir) {
                    Ok(()) => reopen = true,
                    Err(e) => self.library.error = Some(e.to_string()),
                }
            }
            if trouble == Trouble::Unavailable
                && ui
                    .button("Start an empty library there")
                    .on_hover_text("For when the old one is gone for good.")
                    .clicked()
            {
                self.settings.last_library = None;
                reopen = true;
            }
            if ui.button("Use another folder…").clicked() {
                self.section = Section::Settings;
            }
        });
        if reopen {
            self.reopen_library(ui.ctx());
        }
    }

    fn handle_request(&mut self, ctx: &egui::Context, request: Request) {
        match request {
            Request::Capture(kind) => {
                // A visible window would be in the picture; a hidden one
                // (in the tray) can be captured over straight away.
                let hide = self.window.visible;
                self.start_capture(ctx, kind, hide);
            }
            Request::Delay(seconds) => {
                self.settings.capture.delay = seconds;
                self.apply_changes(ctx);
                // Also if it was the same, which unchecked it.
                if let Some(tray) = &self.tray {
                    tray.set_delay(seconds);
                }
            }
            Request::Show => {
                self.stop_waiting(ctx);
                if !self.window.visible {
                    self.section = self.library.main_section();
                }
                self.show_main_window(ctx);
            }
            Request::Open(section) => {
                self.stop_waiting(ctx);
                self.section = section;
                self.show_main_window(ctx);
            }
            Request::Saved(id) => {
                // A rescan finds nothing new, as it is in the index already.
                self.library.read_text_of(&[id]);
                self.library.refresh();
            }
            Request::Quit => {
                tracing::info!("quitting");
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        ctx.request_repaint();
    }

    /// Has the user select something for another program.
    fn select_for(&mut self, ctx: &egui::Context, request: selection::Request, caller: Caller) {
        let kind = match (request.what, request.to_record) {
            (Select::Region, false) => CaptureKind::Region,
            (Select::Window, false) => CaptureKind::Window,
            (Select::Region, true) => CaptureKind::RecordRegion,
            (Select::Window, true) => CaptureKind::RecordWindow,
        };
        if request.to_record && self.recording.is_some() {
            caller.answer(selection::Answer::Failed(
                "PixelPouch is recording already".to_owned(),
            ));
            return;
        }
        if self.wayland && kind == CaptureKind::RecordWindow {
            caller.answer(selection::Answer::Failed(
                "on Wayland, the desktop has you select the window to record".to_owned(),
            ));
            return;
        }
        let cursor = request
            .cursor
            .unwrap_or(self.settings.capture.include_cursor);
        if self.start_capture_with(ctx, kind, self.window.visible, cursor, 0) {
            self.caller = Some(caller);
        } else if self.screen_access.allowed {
            caller.answer(selection::Answer::Failed(
                "PixelPouch is taking another screenshot".to_owned(),
            ));
        } else {
            caller.answer(selection::Answer::Failed(
                "PixelPouch isn't allowed to record the screen yet; its window explains how to allow it"
                    .to_owned(),
            ));
        }
    }

    /// Stops the current capture if it was for the program with this id, or
    /// comes back after its recording.
    fn caller_gone(&mut self, ctx: &egui::Context, id: u64) {
        if self.caller.take_if(|c| c.id() == id).is_some() {
            tracing::info!("nobody waits for the selection any more");
            self.capture_error = None;
            self.finish_region_capture(ctx, None, None);
        } else if self.other_recording.take_if(|r| r.id == id).is_some() {
            tracing::info!("the recording by another program is over");
            if self.recording.is_none() {
                self.recording_over(ctx, false);
            }
        }
    }

    fn show_main_window(&mut self, ctx: &egui::Context) {
        if !matches!(self.region, RegionCapture::Idle) {
            // The window comes back by itself when the capture ends.
            self.window.after_capture = Return::Front;
            return;
        }
        self.window.after_capture = Return::No;
        // Also when it is asked for before the first frame.
        self.window.hide_after_first_frame = false;
        if self.wayland {
            // Wayland apps can't unminimize or raise themselves; asking for
            // attention lets the desktop offer to bring the window up.
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
            self.window.visible = true;
            return;
        }
        #[cfg(windows)]
        self.show_in_place();
        #[cfg(target_os = "linux")]
        {
            self.window.lower = false;
            if let Some(handle) = self.window.handle.filter(|_| !self.window.visible) {
                handle.focus_when_shown(true);
            }
        }
        if !self.window.visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.put_back(ctx);
            self.window.visible = true;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Shows the main window again after a capture if it is to come back
    /// without the focus and behind the windows that were in front of it, once
    /// the overlay is gone.
    fn show_main_window_behind(&mut self, ctx: &egui::Context) {
        if self.window.after_capture != Return::Behind
            || !matches!(self.region, RegionCapture::Idle)
        {
            return;
        }
        if let Leaving::Since(at) = self.window.leaving {
            let remaining = self.hide_delay().saturating_sub(at.elapsed());
            if !remaining.is_zero() {
                ctx.request_repaint_after(remaining);
                return;
            }
        } else {
            return;
        }
        self.window.after_capture = Return::No;
        self.window.visible = true;
        if self.wayland {
            // It stays minimized, see `show_main_window`.
            return;
        }
        #[cfg(windows)]
        self.show_in_place();
        #[cfg(target_os = "macos")]
        if let Some(handle) = self.window.handle {
            handle.show_at_back();
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(handle) = self.window.handle {
                handle.focus_when_shown(false);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            self.put_back(ctx);
            self.window.lower = true;
        }
        ctx.request_repaint();
    }

    /// Puts the window, which was just shown, where it was before it was hidden.
    fn put_back(&mut self, ctx: &egui::Context) {
        let pos = self.window.pos.take();
        // Elsewhere it still is maximized, and moving it would end that.
        if self.window.maximized && !cfg!(target_os = "linux") {
            return;
        }
        if let Some(pos) = pos {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        }
        if self.window.maximized {
            // X11 window managers forget it when a window is hidden.
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
    }

    /// Maximizes the window after it was shown for the first time, if it is to
    /// be, or is too large for the monitor it is on.
    fn maximize_at_start(&mut self, ctx: &egui::Context) {
        if !self.window.just_started || !self.window.visible {
            return;
        }
        if ctx.cumulative_frame_nr() == 0 {
            // It is only shown once this frame is painted, and X11 window
            // managers don't maximize hidden windows.
            ctx.request_repaint();
            return;
        }
        self.window.just_started = false;
        let size = self.settings.window;
        let fits = ctx.input(|i| window_size::fits(size, i.viewport()));
        if !fits || (size.maximized && cfg!(target_os = "linux")) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
    }

    /// Has the settings remember how large the window is, once it has kept
    /// that size for a moment.
    fn remember_size(&mut self, ctx: &egui::Context) {
        if self.window.visible
            && !self.window.just_started
            && let Some(size) = window_size::current(ctx, self.settings.window)
        {
            self.window.size.see(size, self.settings.window);
        }
        if let Some(size) = self.window.size.settled(false) {
            self.settings.window = size;
        } else if let Some(wait) = self.window.size.wait() {
            ctx.request_repaint_after(wait);
        }
    }

    #[cfg(windows)]
    fn show_in_place(&mut self) {
        if std::mem::take(&mut self.window.hidden_in_place)
            && let Some(handle) = self.window.handle
        {
            handle.show_in_place();
        }
    }

    /// Hides the main window for a capture, after which it comes back the way
    /// it was. Returns whether it had to: a minimized window isn't in the
    /// picture, and stays minimized.
    fn hide_for_capture(&mut self, ctx: &egui::Context) -> bool {
        let (minimized, after) = ctx.input(|i| {
            let window = i.viewport();
            (window.minimized == Some(true), Return::of(window))
        });
        // egui doesn't tell on macOS.
        #[cfg(target_os = "macos")]
        let minimized = minimized || crate::macos::is_minimized(pixelpouch_core::APP_NAME);
        if minimized {
            return false;
        }
        self.window.after_capture = after;
        #[cfg(windows)]
        if self.window.after_capture == Return::Behind
            && let Some(handle) = self.window.handle
        {
            handle.hide_in_place();
            self.window.hidden_in_place = true;
            self.window.visible = false;
            return true;
        }
        self.hide_main_window(ctx);
        true
    }

    fn hide_main_window(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            let window = i.viewport();
            if let Some(rect) = window.outer_rect {
                self.window.pos = Some(rect.min);
            }
            self.window.maximized = window.maximized == Some(true);
        });
        // Wayland ignores hiding a window; minimizing gets it off the screen.
        let command = if self.wayland {
            egui::ViewportCommand::Minimized(true)
        } else {
            egui::ViewportCommand::Visible(false)
        };
        ctx.send_viewport_cmd(command);
        self.window.visible = false;
    }

    /// Turns closing the window into hiding it in the tray.
    fn close_to_tray(&mut self, ctx: &egui::Context) {
        if self.quitting || self.tray.is_none() {
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            tracing::debug!("window closed; staying in the tray");
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_main_window(ctx);
        }
    }

    /// Starts a capture, after the delay in the settings. Asking for the same
    /// one again meanwhile cancels it, and for another one starts that instead.
    ///
    /// With `hide_main_window` the main
    /// window is hidden first and comes back afterwards the way it was, unless
    /// it is minimized; without it (e.g.
    /// from a global hotkey while the app is in the tray) the screen is
    /// frozen straight away. Returns whether it started.
    pub fn start_capture(
        &mut self,
        ctx: &egui::Context,
        kind: CaptureKind,
        hide_main_window: bool,
    ) -> bool {
        if kind.records() && self.recording.is_some() {
            self.stop_recording(ctx);
            return false;
        }
        if let RegionCapture::Waiting { kind: waiting, .. } = self.region {
            if waiting == kind {
                self.stop_waiting(ctx);
                return false;
            }
            self.region = RegionCapture::Idle;
        }
        let options = &self.settings.capture;
        let (cursor, delay) = (options.include_cursor, options.delay);
        self.start_capture_with(ctx, kind, hide_main_window, cursor, delay)
    }

    /// Like [`Self::start_capture`], with or without the mouse cursor
    /// and after `delay` seconds, whatever the settings say.
    fn start_capture_with(
        &mut self,
        ctx: &egui::Context,
        kind: CaptureKind,
        hide_main_window: bool,
        cursor: bool,
        delay: u32,
    ) -> bool {
        // The last capture's flash would be in the picture, so it is cut
        // short and given time to disappear.
        let flashing = matches!(self.region, RegionCapture::Flashing(_));
        if !flashing && !matches!(self.region, RegionCapture::Idle) {
            return false;
        }
        self.capture_options.include_cursor = cursor;
        self.capture_error = None;
        if kind.records() && !pixelpouch_record::is_supported() {
            self.capture_error = Some("recording isn't possible on this system yet".to_owned());
            self.show_main_window(ctx);
            return false;
        }
        // Without the permission macOS would leave every window out of the
        // picture.
        if !self.screen_access.check(&self.sender) {
            tracing::info!("not capturing, as recording the screen isn't allowed");
            self.show_main_window(ctx);
            ctx.request_repaint();
            return false;
        }
        // A window that still had to come back after the last capture does so
        // after this one.
        let hiding = hide_main_window && self.hide_for_capture(ctx);
        if delay > 0 {
            // The last overlay goes first, as only one can be cloaked.
            self.region = RegionCapture::Idle;
            let until = Instant::now() + Duration::from_secs(delay.into());
            self.region = RegionCapture::Waiting {
                until,
                kind,
                countdown: (!self.wayland).then(|| Countdown::new(until)),
            };
            ctx.request_repaint();
            return true;
        }
        // Started in the tray just now, or right after another capture.
        let settling = match self.window.leaving {
            Leaving::Gone => false,
            Leaving::NextFrame => true,
            Leaving::Since(at) => at.elapsed() < self.hide_delay(),
        };
        if hiding || flashing || settling {
            self.region = RegionCapture::Hiding { since: None, kind };
        } else {
            self.freeze_desktop(kind);
        }
        ctx.request_repaint();
        true
    }

    /// Cancels the capture if it is still counting down.
    fn stop_waiting(&mut self, ctx: &egui::Context) {
        if matches!(self.region, RegionCapture::Waiting { .. }) {
            self.finish_region_capture(ctx, None, None);
        }
    }

    /// How long the main window takes to disappear.
    fn hide_delay(&self) -> Duration {
        if self.wayland {
            WAYLAND_HIDE_DELAY
        } else {
            HIDE_DELAY
        }
    }

    fn freeze_desktop(&mut self, kind: CaptureKind) {
        self.capture_kind = kind;
        self.captured_at = SystemTime::now();
        if self.wayland && kind == CaptureKind::RecordWindow {
            self.region = RegionCapture::Sharing(Shared::Window);
            return;
        }
        if self.wayland && kind == CaptureKind::RecordFullScreen {
            self.region = RegionCapture::Sharing(Shared::Monitor);
            return;
        }
        if self.wayland {
            let (tx, rx) = mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("portal-capture".into())
                .spawn(move || {
                    // The app may have quit while the dialog was up.
                    let _ = tx.send(portal_capture(kind));
                });
            self.region = match spawned {
                Ok(_) => RegionCapture::Portal(rx),
                Err(e) => {
                    self.capture_error = Some(format!("could not start the capture: {e}"));
                    RegionCapture::Done(None, None)
                }
            };
            return;
        }
        let start = Instant::now();
        let backend = pixelpouch_capture::default_backend();
        match FrozenDesktop::capture(&backend, &self.capture_options) {
            Ok(frozen) => {
                tracing::debug!(elapsed = ?start.elapsed(), "desktop frozen");
                let picker = (kind.of_picture() == CaptureKind::Window)
                    .then(|| list_windows(&backend, &frozen));
                self.capture_or_select(frozen, picker);
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not freeze the desktop");
                self.capture_error = Some(e.to_string());
                self.region = RegionCapture::Done(None, None);
            }
        }
    }

    /// Captures what the current kind of capture asks for, or shows the
    /// overlay if that has to be selected first.
    fn capture_or_select(&mut self, frozen: FrozenDesktop, picker: Option<WindowPicker>) {
        let area = match self.capture_kind.of_picture() {
            CaptureKind::FullScreen => Some(frozen.bounds()),
            CaptureKind::LastRegion => {
                let monitors = frozen.monitors().iter().map(|m| &m.info);
                let last = self.settings.last_region.as_ref();
                let area = last.and_then(|last| last_region::find(last, monitors));
                if area.is_none() {
                    tracing::info!(?last, "no last region to capture again; selecting one");
                }
                area
            }
            _ => None,
        };
        let Some(area) = area else {
            self.region = RegionCapture::Selecting(Box::new(RegionOverlay::new(
                frozen,
                picker,
                self.settings.capture.confirm_on_release,
                self.capture_kind.records(),
            )));
            return;
        };
        self.region = match frozen.crop(area) {
            Ok(capture) => {
                let flash = (self.settings.capture.flash && !self.capture_kind.records())
                    .then(|| Box::new(RegionOverlay::flash_only(frozen, capture.bounds)));
                RegionCapture::Done(Some(capture), flash)
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not capture the screen");
                self.capture_error = Some(e.to_string());
                RegionCapture::Done(None, None)
            }
        };
    }

    /// Advances the region capture; runs every frame, also while the main
    /// window is hidden.
    fn drive_region_capture(&mut self, ctx: &egui::Context) {
        if self.window.leaving == Leaving::NextFrame {
            self.window.leaving = Leaving::Since(Instant::now());
        }
        let delay = self.hide_delay();
        match &mut self.region {
            RegionCapture::Idle => return,
            RegionCapture::Waiting { .. } => {
                self.wait_for_capture(ctx);
                return;
            }
            RegionCapture::Hiding { since, kind } => {
                let remaining =
                    delay.saturating_sub(since.get_or_insert_with(Instant::now).elapsed());
                if remaining.is_zero() {
                    let kind = *kind;
                    self.freeze_desktop(kind);
                } else {
                    ctx.request_repaint_after(remaining);
                }
            }
            RegionCapture::Portal(rx) => match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(PORTAL_POLL),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.capture_error = Some("the capture stopped unexpectedly".to_owned());
                    self.finish_region_capture(ctx, None, None);
                }
                Ok(Ok(PortalOutcome::Captured(capture))) => {
                    self.finish_region_capture(ctx, Some(capture), None);
                }
                Ok(Ok(PortalOutcome::Frozen(frozen))) => {
                    self.frozen_size = (frozen.bounds().width, frozen.bounds().height);
                    self.capture_or_select(frozen, None);
                }
                Ok(Err(pixelpouch_core::Error::Cancelled)) => {
                    self.finish_region_capture(ctx, None, None);
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "portal capture failed");
                    self.capture_error = Some(e.to_string());
                    self.finish_region_capture(ctx, None, None);
                }
            },
            RegionCapture::Selecting(overlay) => {
                let result = match overlay.show(ctx) {
                    Outcome::Pending => None,
                    Outcome::Cancelled => Some(None),
                    Outcome::Captured(c, area) => {
                        if area.is_some() {
                            self.settings.last_region = area;
                        }
                        Some(Some(c))
                    }
                };
                if let Some(capture) = result {
                    let region = std::mem::take(&mut self.region);
                    let flash = match (&capture, region) {
                        (Some(c), RegionCapture::Selecting(overlay))
                            if self.settings.capture.flash && !self.capture_kind.records() =>
                        {
                            overlay.start_flash(c.bounds);
                            Some(overlay)
                        }
                        _ => None,
                    };
                    self.finish_region_capture(ctx, capture, flash);
                }
            }
            RegionCapture::Sharing(shared) => {
                let target = Target::Shared(*shared);
                self.region = RegionCapture::Idle;
                self.window.leaving = Leaving::NextFrame;
                self.stay_away_for_recording();
                let mode = if self.capture_kind == CaptureKind::RecordWindow {
                    CaptureMode::Window
                } else {
                    CaptureMode::FullScreen
                };
                self.begin_recording(target, mode, None);
                self.bring_back(ctx);
                ctx.request_repaint();
            }
            RegionCapture::Done(capture, flash) => {
                let (capture, flash) = (capture.take(), flash.take());
                self.finish_region_capture(ctx, capture, flash);
            }
            RegionCapture::Flashing(overlay) => {
                if !overlay.show_flash(ctx) {
                    self.region = RegionCapture::Idle;
                    self.window.leaving = Leaving::NextFrame;
                    self.bring_back(ctx);
                    // The text reader is let go on in the next frame.
                    ctx.request_repaint();
                }
            }
        }
        // The overlay windows hang off the main window, whose UI must keep
        // running while it is hidden.
        if !matches!(self.region, RegionCapture::Idle) {
            self.paint_while_hidden(ctx);
            ctx.request_repaint();
        }
    }

    /// Shows the countdown, until it is time to have it disappear.
    fn wait_for_capture(&mut self, ctx: &egui::Context) {
        let RegionCapture::Waiting {
            until,
            kind,
            countdown,
        } = &self.region
        else {
            return;
        };
        let remaining = until
            .saturating_duration_since(Instant::now())
            .saturating_sub(self.hide_delay());
        self.paint_while_hidden(ctx);
        if remaining.is_zero() {
            self.region = RegionCapture::Hiding {
                since: None,
                kind: *kind,
            };
            if self.window.visible {
                // It was minimized, and may have been opened since.
                self.hide_for_capture(ctx);
            }
            ctx.request_repaint();
        } else if countdown.as_ref().is_some_and(|c| c.show(ctx)) {
            self.stop_waiting(ctx);
        } else {
            ctx.request_repaint_after(remaining.min(COUNTDOWN_POLL));
        }
    }

    /// Closes the overlay (by no longer showing it) and drops the frozen
    /// desktop, unless the overlay is still to `flash` the capture. Does what
    /// the settings ask for after a capture, and brings back whatever had
    /// focus before; the main window waits for the flash to end.
    fn finish_region_capture(
        &mut self,
        ctx: &egui::Context,
        mut capture: Option<Capture>,
        flash: Option<Box<RegionOverlay>>,
    ) {
        let mut to_front = false;
        let records = self.capture_kind.records();
        if flash.is_none() {
            self.window.leaving = Leaving::NextFrame;
        }
        self.region = flash.map_or(RegionCapture::Idle, RegionCapture::Flashing);
        if let Some(caller) = self.caller.take() {
            match (capture, self.capture_error.take()) {
                (Some(capture), _) if records => {
                    self.stay_away_for_recording();
                    let answer = selection::Answer::Captured(self.selected(capture));
                    self.other_recording = Some(OtherRecording {
                        id: caller.id(),
                        answer: Some((caller, answer)),
                    });
                }
                (Some(capture), _) => {
                    caller.answer(selection::Answer::Captured(self.selected(capture)));
                }
                (None, Some(e)) => caller.answer(selection::Answer::Failed(e)),
                (None, None) => caller.answer(selection::Answer::Cancelled),
            }
        } else if let Some(capture) = capture.take_if(|_| records) {
            self.stay_away_for_recording();
            self.record_selected(capture);
        } else if let Some(capture) = capture {
            tracing::info!(
                bounds = ?capture.bounds,
                size = ?capture.image.dimensions(),
                of_window = capture.window.is_some(),
                "captured"
            );
            tracing::debug!(window = ?capture.window, "captured from");
            let options = &self.settings.capture;
            let mut copy_failed = false;
            if options.copy_to_clipboard {
                match self.clipboard.copy_image(&capture.image) {
                    Ok(()) => {}
                    Err(e) => {
                        copy_failed = true;
                        tracing::warn!(error = %e, "could not copy the capture");
                        self.capture_error = Some(format!(
                            "The capture could not be copied to the clipboard: {e}"
                        ));
                    }
                }
            }
            // Of several captures in a row, the newest ends up open.
            self.awaited = options.open_editor.then_some(self.captured_at);
            self.captured_from = Some(self.section);
            self.section = if options.open_editor {
                Section::Editor
            } else {
                Section::Library
            };
            // The capture is safe in the library, so the window only comes
            // up for the editor or to explain a problem; a failed save
            // brings it up when the writer reports back.
            to_front = options.open_editor || copy_failed;
            self.save_capture(ctx, capture);
        } else {
            tracing::debug!("capture cancelled");
            to_front = self.capture_error.is_some();
        }
        if to_front {
            self.window.after_capture = Return::Front;
        }
        if matches!(self.region, RegionCapture::Idle) {
            self.bring_back(ctx);
        }
        ctx.request_repaint();
    }

    /// Has the main window come back only after the recording.
    fn stay_away_for_recording(&mut self) {
        let back = std::mem::take(&mut self.window.after_capture);
        // Otherwise another recording may still keep it away.
        if back != Return::No {
            self.window.after_recording = back;
        }
    }

    /// Records what `selected` shows.
    fn record_selected(&mut self, selected: Capture) {
        let mode = capture_mode(self.capture_kind, &selected);
        if self.wayland {
            let shared = Shared::Part {
                area: selected.bounds,
                of: self.frozen_size,
            };
            self.begin_recording(Target::Shared(shared), mode, None);
            return;
        }
        // A window can stick out of the screen.
        let monitors = pixelpouch_capture::default_backend().monitors();
        let screen = monitors
            .unwrap_or_default()
            .iter()
            .map(|m| m.bounds)
            .reduce(|a, b| a.union(&b));
        let area = screen.and_then(|s| s.intersection(&selected.bounds));
        let target = Target::Area(area.unwrap_or(selected.bounds));
        self.begin_recording(target, mode, selected.window);
    }

    /// Records `target`, once PixelPouch's windows are gone.
    fn begin_recording(
        &mut self,
        target: Target,
        mode: CaptureMode,
        window: Option<CapturedWindow>,
    ) {
        let (app, title) = app_and_title(window);
        let video = NewVideo {
            file: PathBuf::new(),
            captured_at: self.captured_at,
            mode,
            source_app: app,
            window_title: title,
        };
        self.recording = Some(Recording::new(
            target,
            self.capture_options.include_cursor,
            Sounds {
                computer: self.settings.capture.record_sound,
                microphone: self.settings.capture.record_microphone,
            },
            video,
            self.tray.as_ref().is_some_and(Tray::is_shown),
        ));
        if let Some(tray) = &self.tray {
            tray.set_recording(true);
        }
    }

    /// Advances the recording; runs every frame, also while the main window is
    /// hidden.
    fn drive_recording(&mut self, ctx: &egui::Context) {
        let clear = matches!(self.region, RegionCapture::Idle)
            && match self.window.leaving {
                Leaving::Gone => true,
                Leaving::NextFrame => false,
                Leaving::Since(at) => at.elapsed() >= self.hide_delay(),
            };
        if clear
            && let Some(other) = &mut self.other_recording
            && let Some((caller, answer)) = other.answer.take()
        {
            caller.answer(answer);
        }
        let Some(recording) = &mut self.recording else {
            return;
        };
        match recording.show(ctx, clear, &self.sender) {
            Ok(true) => self.stop_recording(ctx),
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %e, "could not record");
                self.capture_error = Some(e);
                self.recording_over(ctx, true);
            }
        }
    }

    fn stop_recording(&mut self, ctx: &egui::Context) {
        if self.recording.as_ref().is_some_and(Recording::stop) {
            self.recording_over(ctx, false);
        }
        ctx.request_repaint();
    }

    /// The recording is in the library, or failed.
    fn recording_saved(&mut self, ctx: &egui::Context, saved: recording::Saved) {
        let mut to_front = self.settings.capture.open_editor;
        match saved.result {
            Ok(None) => {
                self.recording_over(ctx, false);
                return;
            }
            Ok(Some(video)) => {
                self.library.refresh();
                let time = length(video.duration.unwrap_or_default());
                self.library.notice = Some(Notice::new(format!("Recorded {time}."), false));
                self.capture_error = saved.cut_short.map(|e| {
                    format!("the recording ended early, but what there is was saved: {e}")
                });
            }
            Err(e) => self.capture_error = Some(e),
        }
        to_front |= self.capture_error.is_some();
        if !self.window.visible {
            // The only section with videos.
            self.section = Section::Library;
        }
        self.recording_over(ctx, to_front);
    }

    /// Closes the recording's window and has the main window come back.
    fn recording_over(&mut self, ctx: &egui::Context, to_front: bool) {
        self.recording = None;
        if let Some(tray) = &self.tray {
            tray.set_recording(false);
        }
        let mut back = std::mem::take(&mut self.window.after_recording);
        if self.window.visible {
            // The user opened it meanwhile.
            back = Return::No;
        }
        if to_front {
            back = Return::Front;
            self.section = Section::Library;
        }
        if back != Return::No {
            self.window.after_capture = back;
        }
        if matches!(self.region, RegionCapture::Idle) {
            self.window.leaving = Leaving::NextFrame;
            self.bring_back(ctx);
        }
        self.paint_while_hidden(ctx);
        ctx.request_repaint();
    }

    /// Has `ui` run for the next frame, also if the main window isn't seen.
    #[cfg_attr(not(target_os = "linux"), allow(clippy::unused_self))]
    fn paint_while_hidden(&self, ctx: &egui::Context) {
        #[cfg(target_os = "linux")]
        if self.wayland {
            crate::frames::request(ctx);
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
    }

    /// Has the main window come back after a capture, if it is to.
    fn bring_back(&mut self, ctx: &egui::Context) {
        match std::mem::take(&mut self.window.after_capture) {
            Return::No => {}
            Return::Behind => {
                // Not before the overlay is gone: the focus would go to this
                // window then, rather than to the one that had it.
                self.window.after_capture = Return::Behind;
                ctx.request_repaint();
            }
            Return::Front => self.show_main_window(ctx),
        }
    }

    /// A capture as other programs get it.
    fn selected(&self, capture: Capture) -> Selected {
        let b = capture.bounds;
        Selected {
            width: capture.image.width(),
            height: capture.image.height(),
            bounds: (b.x, b.y, b.width, b.height),
            of: self.wayland.then_some(self.frozen_size),
            window: capture.window.map(|w| (w.app_name, w.title)),
            captured_at: self.captured_at,
            pixels: capture.image.into_raw(),
        }
    }

    /// Hands a capture to the library writer.
    fn save_capture(&mut self, ctx: &egui::Context, capture: Capture) {
        let mode = capture_mode(self.capture_kind, &capture);
        let (source_app, window_title) = app_and_title(capture.window);
        let new = NewCapture {
            image: capture.image,
            captured_at: self.captured_at,
            mode,
            source_app,
            window_title,
        };
        if let Some(writer) = &self.library.writer {
            writer.save(new, self.settings.image_format);
        } else {
            // No writer thread: keep the capture on screen at least.
            self.capture_saved_result(
                ctx,
                new,
                Err(self
                    .library
                    .error
                    .clone()
                    .unwrap_or_else(|| "the library is not available".to_owned())),
            );
        }
    }

    /// The writer finished a save.
    fn capture_saved(&mut self, ctx: &egui::Context, saved: SaveResult) {
        tracing::debug!(elapsed = ?saved.elapsed, "save reported");
        if let (Ok(screenshot), Some(thumbnail)) = (&saved.result, &saved.thumbnail) {
            self.library.thumbs.insert_image(ctx, screenshot, thumbnail);
        }
        if let (Ok(screenshot), Some(text_reader)) = (&saved.result, &self.library.text_reader) {
            text_reader.read(screenshot.id);
        }
        let result = saved.result.map_err(|e| e.to_string());
        let failed = self.capture_saved_result(ctx, saved.capture, result);
        if failed {
            self.show_main_window(ctx);
        }
        ctx.request_repaint();
    }

    /// Records where the last capture went, and opens it in the editor if it
    /// is to; returns whether saving failed.
    fn capture_saved_result(
        &mut self,
        ctx: &egui::Context,
        capture: NewCapture,
        saved: Result<Screenshot, String>,
    ) -> bool {
        let awaited = self
            .awaited
            .take_if(|at| *at == capture.captured_at)
            .is_some();
        // Another capture may have been taken since.
        let newest = capture.captured_at == self.captured_at;
        let from = self.captured_from.take_if(|_| newest);
        let failed = if let Err(e) = &saved {
            if self.unsaved.len() < MAX_UNSAVED {
                self.unsaved.push(capture.clone());
            }
            self.capture_error = Some(format!(
                "The capture could not be saved to the library: {e}"
            ));
            // Back to where it was started, unless the user went elsewhere.
            let opened = if awaited {
                Section::Editor
            } else {
                Section::Library
            };
            if let Some(from) = from
                && self.section == opened
            {
                self.section = from;
            }
            true
        } else {
            self.library.refresh();
            false
        };
        if awaited && let Ok(screenshot) = &saved {
            // Whoever went to another section meanwhile stays there.
            let section = self.section;
            self.open_in_editor(ctx, screenshot.id);
            self.section = section;
        }
        self.last_capture = Some(LastCapture { capture, saved });
        failed
    }

    /// Persists settings if they changed and applies side effects of the change.
    fn apply_changes(&mut self, ctx: &egui::Context) {
        if self.settings == self.saved {
            return;
        }
        if self.settings.library_dir != self.saved.library_dir {
            tracing::info!(library = %self.settings.library_dir.display(), "library location changed");
            // Saves still queued for the old library finish first.
            self.reopen_library(ctx);
        } else if self.settings.recognize_text != self.saved.recognize_text {
            self.library.read_text(
                self.settings.recognize_text,
                &self.settings.library_dir,
                &self.sender,
            );
        }
        if self.settings.capture.delay != self.saved.capture.delay
            && let Some(tray) = &self.tray
        {
            tray.set_delay(self.settings.capture.delay);
        }
        if self.settings.theme != self.saved.theme {
            theme::apply(ctx, self.settings.theme);
        }
        self.hotkeys.apply(&self.settings.hotkeys);
        if self.settings.start_with_os != self.saved.start_with_os {
            self.autostart_error = autostart::set(self.settings.start_with_os).err();
        }
        self.updates.set_automatic(self.settings.check_for_updates);
        let Some(store) = &self.store else {
            self.saved = self.settings.clone();
            return;
        };
        match store.save(&self.settings) {
            Ok(()) => {
                self.saved = self.settings.clone();
                self.save_error = None;
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to save settings");
                self.save_error = Some(e.to_string());
                // Don't retry every frame; the next edit will try again.
                self.saved = self.settings.clone();
            }
        }
    }

    /// The bar along the top.
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let status = top_bar::Status {
            hotkey_problems: self.hotkeys.has_problems(),
            new_version: match self.updates.status() {
                updates::Status::Available(version) => Some(version),
                _ => None,
            },
            recording: self.recording.is_some(),
        };
        let options = &mut self.settings.capture;
        if let Some(kind) = top_bar::show(ui, &mut self.section, options, &status) {
            self.start_capture(ui.ctx(), kind, true);
        }
    }

    /// What keeps captures from being taken, what went wrong with one, and
    /// what isn't saved yet, above every section.
    fn capture_messages(&mut self, ui: &mut egui::Ui) {
        if !self.screen_access.allowed {
            ui.horizontal(|ui| {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "PixelPouch can't take screenshots until you allow it to record the screen.",
                );
                if ui.button("Allow…").clicked() {
                    self.screen_access.check(&self.sender);
                }
            });
        }
        let mut dismissed = false;
        if let Some(err) = &self.capture_error {
            ui.horizontal(|ui| {
                let dismiss = ui.button(icon(Icon::X)).on_hover_text("Dismiss");
                icons::name(&dismiss, "Dismiss");
                dismissed = dismiss.clicked();
                let text = egui::RichText::new(format!("Capture failed: {err}"))
                    .color(ui.visuals().error_fg_color);
                ui.add(egui::Label::new(text).wrap());
            });
        }
        if dismissed {
            self.capture_error = None;
        }
        if !self.unsaved.is_empty() && self.library.reader.is_some() {
            ui.horizontal(|ui| {
                ui.label(format!(
                    "{} could not be saved and will be lost if you quit.",
                    screenshots(self.unsaved.len())
                ));
                if ui.button("Try again").clicked() {
                    self.save_unsaved();
                }
            });
        }
    }

    fn library_ui(&mut self, ui: &mut egui::Ui) {
        self.library.update_search(ui.ctx());
        self.library_header(ui);
        if self.library.reader.is_none() {
            self.no_library_ui(ui);
            return;
        }
        if let Some(err) = &self.library.error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        let keys = !self.has_dialog();
        let LibraryState {
            reader: Some(reader),
            filter,
            search,
            labels,
            label_ui,
            count,
            ..
        } = &mut self.library
        else {
            return;
        };
        let mut command = None;
        egui::Panel::left("library-sidebar")
            .resizable(true)
            .default_size(190.0)
            .size_range(140.0..=360.0)
            .show(ui, |ui| {
                command = label_ui.sidebar(ui, labels, count.unwrap_or_default(), filter);
            });
        search.show(ui, labels, reader, keys);
        self.library.update_view(&self.settings.library);
        let view = &mut self.settings.library;
        let LibraryState {
            reader: Some(reader),
            grid,
            favourites_only,
            search,
            labels,
            thumbs,
            loader,
            ..
        } = &mut self.library
        else {
            return;
        };
        thumbs.begin_frame();
        let counts = (grid.len(reader), grid.selected_count());
        grid_toolbar(ui, view, favourites_only, search, counts);
        ui.add_space(4.0);
        #[allow(clippy::cast_precision_loss)]
        let cell = view.thumbnail_size() as f32;
        let in_grid = grid.show(ui, reader, cell, thumbs, labels, keys);
        // Read the focused screenshot ahead, so the editor opens on it at
        // once, unless it is open there already.
        let edited = self.editor.as_ref().map(|e| e.screenshot().id);
        if let Some(focused) = grid
            .focused()
            .filter(|s| Some(s.id) != edited && !s.is_video())
        {
            loader.want(reader, &[focused]);
        }
        thumbs.end_frame();
        self.library_dialogs(ui.ctx(), in_grid.or(command));
    }

    /// The dialogs about screenshots, categories and tags, and the notice of
    /// what was done, over the library or the editor. Carries out `command`,
    /// or what was chosen there.
    fn library_dialogs(&mut self, ctx: &egui::Context, command: Option<Command>) {
        let state = &mut self.library;
        let command = command.or_else(|| {
            let reader = state.reader.as_ref()?;
            state.label_ui.dialogs(ctx, &state.labels, reader)
        });
        let command = if show_notice(ctx, &mut state.notice) {
            Some(Command::UndoDelete)
        } else {
            command
        };
        if let Some(command) = command {
            self.run_library_command(ctx, command);
        }
        self.delete_dialog(ctx);
    }

    /// The folder, what is in it and the last capture, above the grid.
    fn library_header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Library folder:");
            ui.monospace(self.settings.library_dir.display().to_string());
        });
        ui.horizontal(|ui| {
            if self.library.count.is_some() {
                ui.label(format!("{} in the library.", self.library.contents()));
            }
            // A new capture alone is done before anyone could read this.
            if let Some(text_reader::Status::Ready {
                progress: Some(progress @ (_, 2..)),
                ..
            }) = self.library.text_reader.as_ref().map(TextReader::status)
            {
                ui.separator();
                settings_ui::text_progress(ui, progress);
            }
        });
        if let Some(activity) = self.library.activity()
            && settings_ui::library_progress(ui, activity)
        {
            self.library_request(LibraryRequest::Cancel);
        }
        if let Some(last) = &self.last_capture {
            let (w, h) = last.capture.image.dimensions();
            let source = match (
                last.capture.source_app.as_deref(),
                last.capture.window_title.as_deref(),
            ) {
                (Some(app), Some(title)) => format!("{app} — {title}, "),
                (Some(one), None) | (None, Some(one)) => format!("{one}, "),
                (None, None) => String::new(),
            };
            ui.horizontal(|ui| {
                ui.label(format!("Last capture: {source}{w} × {h} px."));
                match &last.saved {
                    Ok(saved) => {
                        ui.weak(format!("Saved as {}", saved.path));
                    }
                    Err(_) => {
                        ui.colored_label(ui.visuals().warn_fg_color, "Not saved.");
                    }
                }
            });
        }
        ui.add_space(4.0);
    }

    /// Carries out what was asked of screenshots in the grid or editor.
    fn run_library_command(&mut self, ctx: &egui::Context, command: Command) {
        let Some(reader) = &self.library.reader else {
            return;
        };
        match command {
            Command::Open(id) => {
                // Not when stepping from one to the next.
                let play = self.section == Section::Library;
                self.awaited = None;
                self.open_in_editor(ctx, id);
                if let Some(editor) = self.editor.as_mut().filter(|e| e.screenshot().id == id)
                    && play
                {
                    editor.play();
                }
            }
            Command::PlayElsewhere(video) => {
                let sender = self.sender.clone();
                library_actions::play(reader.file_path(&video), move |error| {
                    let error = format!("Could not open the video: {error}");
                    sender.send(Event::Shared(Done::Failed(error)));
                });
                self.pause_video();
            }
            Command::Share(share, items) => {
                let items = items.iter().map(|s| Item::new(reader, s)).collect();
                self.share(share, items, Instant::now());
            }
            Command::Trim(video) => {
                let file = reader.file_path(&video);
                self.video.trim_dialog = video_trim::Dialog::new(file, video);
                if self.video.trim_dialog.is_none() {
                    let text =
                        "This video can't be trimmed, as its file doesn't say how long it is.";
                    self.library.notice = Some(Notice::new(text, true));
                }
                self.pause_video();
            }
            Command::SaveGif(video) => {
                let file = reader.file_path(&video);
                self.video.gif_dialog = Some(gif_export::Dialog::new(file, &video));
                self.pause_video();
            }
            Command::CopyText(id) => {
                let notice = match reader.visible_text(id) {
                    Ok(Some(text)) if !text.is_empty() => match self.clipboard.copy_text(text) {
                        Ok(()) => Notice::new("Copied the text.", false),
                        Err(e) => Notice::new(format!("Could not copy: {e}"), true),
                    },
                    Ok(read) => Notice::new(editor_details::no_text(read.is_some()), false),
                    Err(e) => Notice::new(format!("Could not copy: {e}"), true),
                };
                self.library.notice = Some(notice);
            }
            Command::Reveal(items) => {
                library_actions::reveal(items.iter().map(|s| reader.file_path(s)).collect());
            }
            Command::Delete(items) => {
                self.library.pending_delete = Some(PendingDelete {
                    items,
                    no_trash: None,
                });
                self.pause_video();
            }
            Command::UndoDelete => self.undo_delete(),
            Command::Favourite(items, star) => {
                let ids: Vec<i64> = items.iter().map(|s| s.id).collect();
                if let Some(reader) = &mut self.library.reader {
                    let result = reader.set_favourites(&ids, star);
                    // Also if only a sidecar could not be written.
                    self.library.grid.reset();
                    if let Err(e) = result {
                        self.library.failed("Could not change favourites", &e);
                    }
                }
            }
            Command::NewCategory(ids) => self.library.label_ui.ask_new(Kind::Category, ids),
            Command::EditTags(ids) => self.library.label_ui.edit_tags(ids),
            Command::SetCategory(ids, category) => self.set_category(&ids, category),
            Command::AddTag(ids, name) => self.add_tag(&ids, &name),
            Command::RemoveTag(ids, tag) => {
                let result = self
                    .library
                    .reader
                    .as_mut()
                    .map(|r| r.remove_tags(&ids, &[tag]));
                self.library.refresh();
                if let Some(Err(e)) = result {
                    self.library.failed("Could not remove the tag", &e);
                }
            }
            Command::Label(action) => self.label_action(action),
        }
        if let (Some(editor), Some(reader)) = (&mut self.editor, &self.library.reader) {
            editor.refresh(reader);
        }
        ctx.request_repaint();
    }

    /// Pauses the video in the editor, if there is one.
    fn pause_video(&mut self) {
        if let Some(editor) = &mut self.editor {
            editor.pause();
        }
    }

    /// Has the settings remember what is in the editor, once it was there for
    /// a moment or with `now` right away.
    fn remember_viewed(&mut self, ctx: &egui::Context, now: bool) {
        let Some(editor) = &self.editor else {
            return;
        };
        let path = &editor.screenshot().path;
        if self.settings.last_viewed.as_ref() == Some(path) {
            return;
        }
        let left = REMEMBER_AFTER.saturating_sub(self.opened.elapsed());
        if now || left.is_zero() {
            self.settings.last_viewed = Some(path.clone());
        } else {
            ctx.request_repaint_after(left);
        }
    }

    /// Goes to the editor with the screenshot with this id, instead of the
    /// one it has now.
    fn open_in_editor(&mut self, ctx: &egui::Context, id: i64) {
        let open = self.editor.as_ref().map(|e| e.screenshot().id);
        if open != Some(id) {
            self.save_edited(ctx, true);
            if let Some(error) = self.editor.as_ref().and_then(EditorPage::unsaved) {
                let text = format!(
                    "Can't open another screenshot, as the changes to this one could not be \
                     saved: {error}"
                );
                self.library.notice = Some(Notice::new(text, true));
                self.section = Section::Editor;
                return;
            }
            let Some(reader) = &self.library.reader else {
                return;
            };
            match reader.get(id) {
                Ok(screenshot) => {
                    self.editor = Some(EditorPage::open(screenshot));
                    self.opened = Instant::now();
                }
                Err(e) => {
                    self.library.failed("Could not open the screenshot", &e);
                    return;
                }
            }
        }
        self.library.grid.select_only(id);
        self.section = Section::Editor;
    }

    /// Copies screenshots, or saves copies, as `asked` for then.
    fn share(&mut self, share: Share, items: Vec<Item>, asked: Instant) {
        match (share, items.as_slice()) {
            (Share::Copy, [one]) if !one.is_video() => {
                let result = one
                    .render()
                    .and_then(|image| self.clipboard.copy_image(&image));
                tracing::debug!(elapsed = ?asked.elapsed(), "copied an image");
                self.library.notice = Some(copied(result, "Copied the image."));
            }
            (Share::Copy | Share::CopyFile, _) => share::prepare_files(&self.sender, items, false),
            (Share::CopyPath, _) => share::prepare_files(&self.sender, items, true),
            (Share::SaveAs, _) => {
                share::save_as(&self.sender, items, self.settings.image_format);
            }
        }
    }

    /// Something shared in the background is ready.
    fn shared(&mut self, done: Done) {
        self.library.notice = Some(match done {
            Done::Files {
                files,
                videos,
                as_text,
            } => {
                let count = files.len();
                if as_text {
                    let paths: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
                    let result = self.clipboard.copy_text(paths.join("\n"));
                    copied(
                        result,
                        if count == 1 {
                            "Copied the path."
                        } else {
                            "Copied the paths."
                        },
                    )
                } else {
                    let result = self.clipboard.copy_files(&files);
                    let what = if count == 1 { "a file" } else { "files" };
                    copied(
                        result,
                        &format!("Copied {} as {what}.", items(count, videos)),
                    )
                }
            }
            Done::Saved {
                count: 1, first, ..
            } => Notice::new(format!("Saved {}.", first.display()), false),
            Done::Saved {
                count,
                videos,
                first,
            } => {
                let folder = first.parent().unwrap_or(&first).display();
                Notice::new(
                    format!("Saved {} in {folder}.", items(count, videos)),
                    false,
                )
            }
            Done::Failed(error) => {
                tracing::warn!("could not share");
                tracing::debug!(error, "in full");
                Notice::new(error, true)
            }
        });
    }

    /// The dialogs about saving a video as a GIF.
    fn gif_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(saver) = &self.video.gif_saver {
            saver.show(ctx);
        }
        let Some(dialog) = &mut self.video.gif_dialog else {
            return;
        };
        match dialog.show(ctx, &mut self.settings.gif) {
            None => {}
            Some(gif_export::Answer::Cancel) => self.video.gif_dialog = None,
            Some(gif_export::Answer::Save) => {
                // Stays if no file was picked.
                if let Some(started) = dialog.save(&self.sender, self.settings.gif) {
                    self.video.gif_dialog = None;
                    match started {
                        Ok(saver) => self.video.gif_saver = Some(saver),
                        Err(e) => self.gif_saved(Err(e.to_string())),
                    }
                }
            }
        }
    }

    fn gif_saved(&mut self, saved: gif_export::Saved) {
        self.video.gif_saver = None;
        self.library.notice = Some(match saved {
            Ok(Some((path, bytes))) => {
                let size = gif_export::megabytes(bytes);
                Notice::new(format!("Saved {}, {size}.", path.display()), false)
            }
            Ok(None) => Notice::new("The GIF was not saved.", false),
            Err(error) => {
                tracing::warn!("could not save a GIF");
                tracing::debug!(error, "in full");
                Notice::new(format!("Could not save the GIF: {error}"), true)
            }
        });
    }

    /// The dialogs about trimming a video.
    fn trim_dialogs(&mut self, ctx: &egui::Context) {
        if let Some(trimmer) = &self.video.trimmer {
            trimmer.show(ctx);
        }
        let answer = self.video.trim_dialog.as_mut().and_then(|d| d.show(ctx));
        let Some(dialog) = answer.and_then(|_| self.video.trim_dialog.take()) else {
            return;
        };
        if answer == Some(video_trim::Answer::Save) {
            match dialog.save(&self.sender, self.settings.library_dir.clone()) {
                Ok(trimmer) => self.video.trimmer = Some(trimmer),
                Err(e) => self.video_trimmed(ctx, Err(e.to_string())),
            }
        }
    }

    fn video_trimmed(&mut self, ctx: &egui::Context, trimmed: video_trim::Trimmed) {
        self.video.trimmer = None;
        let notice = match trimmed {
            Ok(Some(video)) => {
                self.library.refresh();
                if self.section == Section::Editor {
                    self.open_in_editor(ctx, video.id);
                }
                let time = length(video.duration.unwrap_or_default());
                Notice::new(format!("Saved the trimmed video ({time})."), false)
            }
            Ok(None) => Notice::new("The video was not trimmed.", false),
            Err(error) => {
                tracing::warn!("could not trim a video");
                tracing::debug!(error, "in full");
                Notice::new(format!("Could not trim the video: {error}"), true)
            }
        };
        self.library.notice = Some(notice);
    }

    /// The screenshot in the editor as it is now, saved or not.
    fn edited_item(&self) -> Option<Item> {
        let editor = self.editor.as_ref()?;
        let path = &editor.screenshot().path;
        let file = layout::absolute(&self.settings.library_dir, path);
        if editor.screenshot().is_video() {
            return Some(Item::unedited(file));
        }
        let image = editor.flattened()?;
        Some(Item::edited(file, editor.is_annotated(), image))
    }

    /// Lets the user drop what is in the editor in another app.
    fn drag_out(&mut self, frame: &eframe::Frame) {
        let Some(item) = self.edited_item() else {
            return;
        };
        if let Err(e) = share::drag(frame, &item) {
            tracing::warn!("could not drag");
            tracing::debug!(error = %e, "in full");
            self.library.notice = Some(Notice::new(format!("Could not drag it: {e}"), true));
        }
        // The system took over the mouse, so egui never hears of this.
        self.release_pointer = true;
    }

    /// Puts screenshots in a category, or none.
    fn set_category(&mut self, ids: &[i64], category: Option<i64>) {
        let Some(reader) = &mut self.library.reader else {
            return;
        };
        let result = reader.set_category(ids, category);
        self.library.refresh();
        match result {
            Ok(()) if ids.len() > 1 => {
                let name = category
                    .and_then(|c| self.library.labels.get(Kind::Category, c))
                    .map(|c| c.name.clone());
                let what = self.library.items_with(ids);
                self.library.notice = Some(Notice::new(
                    match name {
                        Some(name) => format!("Put {what} in {name}."),
                        None => format!("Took {what} out of their categories."),
                    },
                    false,
                ));
            }
            Ok(()) => {}
            Err(e) => self.library.failed("Could not change the category", &e),
        }
    }

    /// Tags screenshots, making the tag first if none has this name.
    fn add_tag(&mut self, ids: &[i64], name: &str) {
        let Some(reader) = &mut self.library.reader else {
            return;
        };
        let tag = match self.library.labels.tag_named(name) {
            Some(t) => Ok(t.id),
            None => reader.create_label(Kind::Tag, name, None),
        };
        let start = Instant::now();
        let result = tag.and_then(|t| reader.add_tags(ids, &[t]));
        tracing::debug!(items = ids.len(), elapsed = ?start.elapsed(), "tagged");
        self.library.refresh();
        match result {
            Ok(()) if ids.len() > 1 => {
                let what = self.library.items_with(ids);
                self.library.notice = Some(Notice::new(
                    format!("Tagged {what} \"{}\".", name.trim()),
                    false,
                ));
            }
            Ok(()) => {}
            Err(e) => self.library.failed("Could not add the tag", &e),
        }
    }

    /// Changes a category or tag itself, or the rules.
    fn label_action(&mut self, action: LabelAction) {
        let state = &mut self.library;
        let Some(reader) = &mut state.reader else {
            return;
        };
        match action {
            LabelAction::Create { kind, name, assign } => {
                let result = reader.create_label(kind, &name, None).and_then(|id| {
                    if assign.is_empty() {
                        Ok(())
                    } else if kind == Kind::Category {
                        reader.set_category(&assign, Some(id))
                    } else {
                        reader.add_tags(&assign, &[id])
                    }
                });
                state.label_ui.named(result.map_err(|e| e.to_string()));
            }
            LabelAction::Rename(kind, id, name) => {
                let result = reader.rename_label(kind, id, &name);
                state.label_ui.named(result.map_err(|e| e.to_string()));
            }
            LabelAction::Recolor(kind, id, color) => {
                if let Err(e) = reader.recolor_label(kind, id, color) {
                    state.failed("Could not change the colour", &e);
                }
            }
            LabelAction::Merge(kind, from, into) => {
                let names = (state.labels.get(kind, from), state.labels.get(kind, into));
                let note = if let (Some(a), Some(b)) = names {
                    format!("Merged \"{}\" into \"{}\".", a.name, b.name)
                } else {
                    "Merged.".to_owned()
                };
                match reader.merge_labels(kind, from, into) {
                    Ok(()) => {
                        state.filter.replace(kind, from, Some(into));
                        state.notice = Some(Notice::new(note, false));
                    }
                    Err(e) => state.failed("Could not merge", &e),
                }
            }
            LabelAction::AskDelete(kind, id) => state.label_ui.ask_delete(kind, id),
            LabelAction::Delete(kind, id) => match reader.delete_label(kind, id) {
                Ok(()) => state.filter.replace(kind, id, None),
                Err(e) => state.failed(&format!("Could not delete the {}", kind.noun()), &e),
            },
            LabelAction::SetRule(app, category) => {
                if let Err(e) = reader.set_rule(&app, category) {
                    state.failed("Could not add the rule", &e);
                }
            }
            LabelAction::RemoveRule(app) => {
                if let Err(e) = reader.remove_rule(&app) {
                    state.failed("Could not remove the rule", &e);
                }
            }
        }
        state.refresh();
    }

    /// Asks before deleting, and deletes.
    fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.library.pending_delete else {
            return;
        };
        let n = pending.items.len();
        let mut confirmed = false;
        let mut cancelled = false;
        let modal = egui::Modal::new(egui::Id::unique("delete-screenshots")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            let for_good = if pending.no_trash.is_some() {
                " for good"
            } else {
                ""
            };
            ui.heading(if n == 1 {
                let what = if pending.items[0].is_video() {
                    "video"
                } else {
                    "screenshot"
                };
                format!("Delete this {what}{for_good}?")
            } else {
                format!("Delete {}{for_good}?", items_of(&pending.items))
            });
            ui.add_space(4.0);
            // Which one, as another may be open in the editor.
            let name = match pending.items.as_slice() {
                [one] => one.path.rsplit('/').next(),
                _ => None,
            };
            if let Some(why) = &pending.no_trash {
                let what = name.unwrap_or("them");
                ui.label(format!(
                    "It wasn't possible to move {what} to the {TRASH}: {why}. Deleting for good can't \
                     be undone."
                ));
            } else if let Some(name) = name {
                ui.label(format!("{name} goes to the {TRASH}."));
            } else {
                ui.label(format!("The files go to the {TRASH}."));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() {
                    confirmed = true;
                }
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
            });
            // Not for what can't be undone.
            if pending.no_trash.is_none()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
            {
                confirmed = true;
            }
        });
        if modal.should_close() {
            cancelled = true;
        }
        if confirmed {
            if let Some(pending) = self.library.pending_delete.take() {
                self.delete_screenshots(ctx, pending);
            }
        } else if cancelled {
            self.library.pending_delete = None;
        }
    }

    fn delete_screenshots(&mut self, ctx: &egui::Context, pending: PendingDelete) {
        // So that undoing it brings back everything on the screenshot too.
        self.save_edited(ctx, true);
        let PendingDelete { items, no_trash } = pending;
        let Some(reader) = &mut self.library.reader else {
            return;
        };
        let ids: Vec<i64> = items.iter().map(|s| s.id).collect();
        let video_ids: Vec<i64> = items
            .iter()
            .filter(|s| s.is_video())
            .map(|s| s.id)
            .collect();
        let edited = self
            .editor
            .as_ref()
            .filter(|_| self.section == Section::Editor)
            .map(|e| e.screenshot().id);
        // The selection moves to what takes the first one's place, or that of
        // the one in the editor.
        let grid = &mut self.library.grid;
        // Reads where they are, if saving made it forget that.
        grid.len(reader);
        let places: Vec<usize> = ids.iter().filter_map(|id| grid.index_of(*id)).collect();
        let place = match edited {
            Some(id) if ids.contains(&id) => grid.index_of(id),
            _ => places.iter().min().copied(),
        }
        .map(|at| at - places.iter().filter(|p| **p < at).count());
        // The library may be filtered by something else than what is edited.
        let beside = edited.filter(|_| place.is_none()).and_then(|id| {
            let revision = self.library.grid.revision();
            self.library.recent.beside(reader, revision, id, &ids)
        });
        if let Some(editor) = &mut self.editor
            && ids.contains(&editor.screenshot().id)
        {
            editor.release_file();
        }
        let mut gone = Vec::new();
        let mut errors = Vec::new();
        if no_trash.is_some() {
            for s in &items {
                match reader.delete(s.id) {
                    Ok(()) => gone.push(s.id),
                    Err(e) => {
                        tracing::warn!(error = %e, id = s.id, "could not delete");
                        errors.push(e.to_string());
                    }
                }
            }
        } else {
            match reader.trash(&ids, &move_to_trash) {
                Ok(deleted) => {
                    gone.clone_from(&deleted.ids);
                    if !deleted.failed.is_empty() {
                        // Ask again, about those that are left.
                        self.library.pending_delete = Some(PendingDelete {
                            items: items
                                .into_iter()
                                .filter(|s| deleted.failed.contains(&s.id))
                                .collect(),
                            no_trash: Some(deleted.error.clone().unwrap_or_default()),
                        });
                    }
                    self.library.deleted = Some(deleted).filter(Deleted::can_undo);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "could not delete");
                    errors.push(e.to_string());
                }
            }
        }
        self.library.grid.forget(&gone);
        self.library.refresh();
        if self
            .editor
            .as_ref()
            .is_some_and(|e| gone.contains(&e.screenshot().id))
        {
            self.editor = None;
        }
        if self.section == Section::Editor && self.editor.is_some() {
            // It stays open, and selected in the library.
            self.library.recent.deselect();
        } else {
            self.go_beside_deleted(ctx, place, beside);
        }
        if let Some(first) = errors.first() {
            self.library.notice = Some(Notice::new(
                format!("Could not delete {}: {first}", files(errors.len())),
                true,
            ));
        } else if !gone.is_empty() {
            let text = format!(
                "Deleted {}.",
                self::items(
                    gone.len(),
                    gone.iter().filter(|id| video_ids.contains(id)).count()
                )
            );
            self.library.notice = Some(Notice {
                undo: no_trash.is_none() && self.library.deleted.is_some(),
                ..Notice::new(text, false)
            });
        }
    }

    /// Selects what is at `place` in the grid now that others are deleted, and
    /// opens it, or else `beside`, if the one in the editor is among those.
    fn go_beside_deleted(
        &mut self,
        ctx: &egui::Context,
        place: Option<usize>,
        beside: Option<i64>,
    ) {
        let mut next = beside;
        if let (Some(index), Some(reader)) = (place, &self.library.reader) {
            let grid = &mut self.library.grid;
            let index = grid.len(reader).checked_sub(1).map(|last| index.min(last));
            if let Some(id) = index.and_then(|i| grid.get(reader, i)).map(|s| s.id) {
                grid.select_only(id);
                next = Some(id);
            }
        }
        if self.section == Section::Editor {
            match next {
                Some(id) => self.open_in_editor(ctx, id),
                None => self.section = Section::Library,
            }
        }
    }

    /// Brings back what was deleted last.
    fn undo_delete(&mut self) {
        let state = &mut self.library;
        let (Some(deleted), Some(reader)) = (state.deleted.take(), &mut state.reader) else {
            return;
        };
        let (ids, result) = reader.undo_delete(deleted);
        state.read_text_of(&ids);
        state.refresh();
        state.grid.select(&ids);
        match result {
            Ok(()) => {
                state.notice = Some(Notice::new(
                    format!("Brought back {}.", state.items_with(&ids)),
                    false,
                ));
            }
            Err(e) => state.failed("Could not bring everything back", &e),
        }
    }

    fn editor_ui(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let keys = !self.has_dialog();
        self.library.update_view(&self.settings.library);
        if self.awaited.is_some() {
            // Another screenshot would look like the new one.
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Saving the screenshot…");
            });
            self.library_dialogs(ui.ctx(), None);
            return;
        }
        if self.editor.is_none()
            && let Some(reader) = &self.library.reader
            && let Some(id) = to_open(reader, self.settings.last_viewed.as_deref())
        {
            self.open_in_editor(ui.ctx(), id);
        }
        let Some(editor) = &mut self.editor else {
            ui.label("There is no screenshot to open.");
            ui.weak("Take one, and it can be edited here.");
            ui.add_space(4.0);
            if ui.button("Go to the library").clicked() {
                self.section = Section::Library;
            }
            return;
        };
        if self.library.reader.is_none() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "The library isn't available. Changes are saved when it is back.",
            );
        }
        let LibraryState {
            reader,
            grid,
            labels,
            thumbs,
            loader,
            recent,
            ..
        } = &mut self.library;
        thumbs.begin_frame();
        let around = reader.as_ref().map(|library| Around {
            library,
            grid,
            labels,
            thumbs,
            loader,
            recent,
        });
        let asked = editor.show(
            ui,
            around,
            keys,
            Kept {
                view: &mut self.settings.library,
                looks: &mut self.settings.annotations,
                tool: &mut self.tool,
                playback: &mut self.settings.playback,
            },
        );
        self.library.thumbs.end_frame();
        let mut command = None;
        match asked {
            None => {}
            Some(Asked::Share(share)) => {
                let start = Instant::now();
                if let Some(item) = self.edited_item() {
                    self.share(share, vec![item], start);
                }
            }
            Some(Asked::CopyObjects(text, count)) => {
                let what = match count {
                    1 => "Copied the annotation.".to_owned(),
                    _ => format!("Copied {count} annotations."),
                };
                self.library.notice = Some(copied(self.clipboard.copy_text(text), &what));
            }
            Some(Asked::DragOut) => self.drag_out(frame),
            // Only while it says that something was deleted: here, Ctrl+Z is
            // mostly for what is on the screenshot.
            Some(Asked::Command(Command::UndoDelete))
                if !self.library.notice.as_ref().is_some_and(|n| n.undo) => {}
            Some(Asked::Command(c)) => command = Some(c),
        }
        self.library_dialogs(ui.ctx(), command);
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(store) = &self.store {
            ui.weak(format!("Saved to {}", store.path().display()));
        } else {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "No configuration folder is available; settings will not be kept after you quit.",
            );
        }
        if let Some(err) = &self.save_error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Could not save settings: {err}"),
            );
        }
        let status = SystemStatus {
            hotkeys: &self.hotkeys,
            tray_error: self.tray_error.as_deref(),
            autostart_error: self.autostart_error.as_deref(),
            text_reader: self.library.text_reader.as_ref().map(TextReader::status),
            updates: self.updates.status(),
            library: LibraryStatus {
                open: self.library.reader.is_some(),
                activity: self.library.activity(),
            },
        };
        let asked = settings_ui::show(ui, &mut self.settings, &status);
        if asked.check_for_updates {
            self.updates.check_now();
        }
        if let Some(request) = asked.library {
            self.library_request(request);
        }
    }
}

impl eframe::App for PixelPouchApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(target_os = "linux")]
        if std::mem::take(&mut self.window.lower)
            && let Some(handle) = self.window.handle
        {
            handle.lower();
        }
        self.handle_events(ctx);
        self.show_main_window_behind(ctx);
        theme::keep_title_bar(ctx);
        let editing = self.section == Section::Editor && self.window.visible;
        self.save_edited(ctx, !editing);
        if !editing || !matches!(self.region, RegionCapture::Idle) {
            // Nobody sees it.
            self.pause_video();
        }
        if let Some(text_reader) = &self.library.text_reader {
            let idle = matches!(self.region, RegionCapture::Idle)
                && self.recording.is_none()
                && self.other_recording.is_none();
            text_reader.set_paused(!idle);
        }
        // Also runs instead of `ui` when the hidden main window is skipped.
        // The capture is driven from `ui` because the overlay windows need a
        // UI pass, so ask for one. They also need one to close.
        let waiting = matches!(self.region, RegionCapture::Waiting { .. })
            || (matches!(self.region, RegionCapture::Idle)
                && (self
                    .recording
                    .as_ref()
                    .is_some_and(Recording::needs_attention)
                    || self
                        .other_recording
                        .as_ref()
                        .is_some_and(|r| r.answer.is_some())));
        if waiting && self.window.leaving != Leaving::NextFrame {
            // For as long as ten seconds, so not all the time.
            self.paint_while_hidden(ctx);
            ctx.request_repaint_after(COUNTDOWN_POLL);
        } else if !matches!(self.region, RegionCapture::Idle)
            || self.window.leaving == Leaving::NextFrame
        {
            self.paint_while_hidden(ctx);
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(target_os = "linux")]
        if self.wayland {
            crate::frames::keep_going(ui.ctx());
        }
        if std::mem::take(&mut self.window.hide_after_first_frame) {
            let command = if self.wayland {
                egui::ViewportCommand::Minimized(true)
            } else {
                egui::ViewportCommand::Visible(false)
            };
            ui.ctx().send_viewport_cmd(command);
            self.window.leaving = Leaving::Since(Instant::now());
        }
        self.maximize_at_start(ui.ctx());
        self.remember_size(ui.ctx());
        self.close_to_tray(ui.ctx());
        self.drive_region_capture(ui.ctx());
        self.drive_recording(ui.ctx());

        egui::Panel::top("nav")
            .resizable(false)
            .show(ui, |ui| self.top_bar(ui));

        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(4.0);
            self.capture_messages(ui);
            match self.section {
                Section::Library => self.library_ui(ui),
                Section::Editor => self.editor_ui(ui, frame),
                Section::Settings => self.settings_ui(ui),
            }
        });

        self.location_dialogs(ui.ctx());
        self.gif_dialogs(ui.ctx());
        self.trim_dialogs(ui.ctx());
        self.screen_access_dialog(ui.ctx());
        self.remember_viewed(ui.ctx(), false);
        self.apply_changes(ui.ctx());
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if std::mem::take(&mut self.release_pointer) {
            let pos = ctx.input(|i| i.pointer.latest_pos()).unwrap_or_default();
            raw_input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
    }

    fn on_exit(&mut self) {
        if let Some(recording) = self.recording.take() {
            recording.finish(&self.settings.library_dir);
        }
        let ctx = egui::Context::default();
        self.save_edited(&ctx, true);
        self.remember_viewed(&ctx, true);
        if let Some(size) = self.window.size.settled(true) {
            self.settings.window = size;
        }
        if (self.settings.last_viewed != self.saved.last_viewed
            || self.settings.window != self.saved.window)
            && let Some(store) = &self.store
            && let Err(e) = store.save(&self.settings)
        {
            tracing::warn!(error = %e, "could not remember what was viewed last and how large the window is");
        }
    }
}

#[cfg(test)]
mod tests {
    use pixelpouch_capture::{FrozenMonitor, MonitorId, MonitorInfo, Rect};

    use super::*;

    #[test]
    fn opens_what_was_viewed_last_or_else_the_newest() {
        let dir = tempfile::tempdir().expect("temp dir");
        let library = Library::open(dir.path().join("library")).expect("open");
        assert_eq!(to_open(&library, None), None);
        assert_eq!(to_open(&library, Some("gone.png")), None);

        let save = |secs| {
            let capture = NewCapture {
                image: pixelpouch_library::image::RgbaImage::new(2, 2),
                captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(secs),
                mode: CaptureMode::Region,
                source_app: None,
                window_title: None,
            };
            let format = pixelpouch_core::settings::ImageFormat::Png;
            library.save(&capture, format).expect("save")
        };
        let newest = save(1_790_000_200);
        let older = save(1_790_000_100);
        assert_eq!(to_open(&library, Some(&older.path)), Some(older.id));
        assert_eq!(to_open(&library, None), Some(newest.id));
        assert_eq!(to_open(&library, Some("gone.png")), Some(newest.id));
    }

    /// An app with an empty library in `dir` that opens captures in the
    /// editor, without anything that reaches into the system.
    fn app(ctx: &egui::Context, dir: &Path) -> PixelPouchApp {
        let mut settings = Settings {
            library_dir: dir.join("library"),
            recognize_text: false,
            check_for_updates: false,
            ..Settings::default()
        };
        settings.capture.open_editor = true;
        settings.capture.copy_to_clipboard = false;
        let (sender, events) = events::channel(ctx);
        let library = open_library(ctx, &mut settings, &sender);
        PixelPouchApp {
            section: Section::Library,
            saved: settings.clone(),
            store: None,
            save_error: None,
            region: RegionCapture::Idle,
            capture_kind: CaptureKind::Region,
            capture_options: CaptureOptions::default(),
            captured_at: SystemTime::UNIX_EPOCH,
            caller: None,
            other_recording: None,
            recording: None,
            frozen_size: (0, 0),
            window: MainWindow::default(),
            library,
            editor: None,
            tool: Tool::default(),
            opened: Instant::now(),
            awaited: None,
            captured_from: None,
            last_capture: None,
            capture_error: None,
            screen_access: ScreenAccess::new(&sender),
            unsaved: Vec::new(),
            location_prompt: None,
            mover: None,
            video: VideoDialogs::default(),
            events,
            tray: None,
            tray_error: None,
            hotkeys: HotkeyService::unconnected(),
            autostart_error: None,
            updates: UpdateChecker::new(false, &sender),
            sender,
            clipboard: Clipboard::default(),
            release_pointer: false,
            quitting: false,
            wayland: false,
            settings,
        }
    }

    /// Takes a capture, `secs` after the first one could be, but leaves the
    /// report of its save in the queue.
    fn capture(app: &mut PixelPouchApp, ctx: &egui::Context, secs: u64) {
        app.captured_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000 + secs);
        let image = pixelpouch_library::image::RgbaImage::new(2, 2);
        let bounds = Rect::new(0, 0, 2, 2);
        let capture = Capture {
            image,
            bounds,
            window: None,
        };
        app.finish_region_capture(ctx, Some(capture), None);
    }

    /// Two monitors next to each other, on which every pixel is different.
    fn frozen() -> FrozenDesktop {
        let monitor = |id: u8, x| {
            let bounds = Rect::new(x, 0, 100, 80);
            FrozenMonitor {
                info: MonitorInfo {
                    id: MonitorId(id.into()),
                    name: format!("monitor {id}"),
                    bounds,
                    pixel_size: bounds.size(),
                    scale_factor: 1.0,
                    is_primary: x == 0,
                },
                image: pixelpouch_library::image::RgbaImage::from_fn(100, 80, |x, y| {
                    let [x, y] = [x, y].map(|v| u8::try_from(v).expect("small"));
                    pixelpouch_library::image::Rgba([x, y, id, 255])
                }),
            }
        };
        FrozenDesktop::from_monitors(vec![monitor(1, 0), monitor(2, -100)])
    }

    #[test]
    fn the_last_region_is_captured_without_selecting() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        app.capture_kind = CaptureKind::LastRegion;

        app.capture_or_select(frozen(), None);
        assert!(
            matches!(app.region, RegionCapture::Selecting(_)),
            "there is none yet"
        );

        let area = Rect::new(-70, 20, 30, 40);
        let frozen = frozen();
        let monitors = || frozen.monitors().iter().map(|m| &m.info);
        app.settings.last_region = Some(last_region::remember(area, monitors()));
        app.capture_or_select(frozen.clone(), None);
        let RegionCapture::Done(Some(capture), flash) = &app.region else {
            panic!("not captured: {:?}", app.region);
        };
        assert_eq!(capture.bounds, area);
        assert_eq!(capture.image, frozen.crop(area).expect("crop").image);
        assert_eq!(capture.image.get_pixel(0, 0).0, [30, 20, 2, 255]);
        assert!(flash.is_some());
        assert_eq!(capture_mode(app.capture_kind, capture), CaptureMode::Region);

        let one_only = FrozenDesktop::from_monitors(vec![frozen.monitors()[0].clone()]);
        app.capture_or_select(one_only, None);
        assert!(
            matches!(app.region, RegionCapture::Selecting(_)),
            "its monitor is gone"
        );
    }

    /// Runs `f` with the main window in this state, and returns what it asks
    /// of the window.
    fn asked_of_window(
        ctx: &egui::Context,
        window: egui::ViewportInfo,
        f: impl FnOnce(&egui::Context),
    ) -> Vec<egui::ViewportCommand> {
        let input = egui::RawInput {
            viewports: std::iter::once((egui::ViewportId::ROOT, window)).collect(),
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_logic(&input, f);
        output
            .viewport_commands
            .remove(&egui::ViewportId::ROOT)
            .unwrap_or_default()
    }

    #[test]
    fn a_cancelled_capture_leaves_the_window_as_it_was() {
        use egui::ViewportCommand::{Focus, Minimized};

        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        let mut cancel_in = |visible, focused, minimized| {
            let window = egui::ViewportInfo {
                focused: Some(focused),
                minimized: Some(minimized),
                ..egui::ViewportInfo::default()
            };
            app.window.visible = visible;
            let mut hidden = false;
            let asked = asked_of_window(&ctx, window, |ctx| {
                hidden = visible && app.hide_for_capture(ctx);
                app.finish_region_capture(ctx, None, None);
                app.show_main_window_behind(ctx);
                assert!(!app.window.visible || focused || minimized, "too early");
                app.window.leaving = Leaving::Since(Instant::now());
                std::thread::sleep(app.hide_delay());
                app.show_main_window_behind(ctx);
            });
            assert_eq!(app.window.visible, visible);
            let raised = asked.contains(&Focus) || asked.contains(&Minimized(false));
            (hidden, raised)
        };
        assert_eq!(cancel_in(true, true, false), (true, true), "in use");
        assert_eq!(cancel_in(true, false, false), (true, false), "behind");
        assert_eq!(cancel_in(true, false, true), (false, false), "minimized");
        assert_eq!(
            cancel_in(false, false, false),
            (false, false),
            "in the tray"
        );
    }

    #[test]
    fn a_delayed_capture_can_be_cancelled_or_replaced() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        if !app.screen_access.allowed {
            return;
        }
        // Without a countdown to see, which needs a screen.
        app.wayland = true;
        app.handle_request(&ctx, Request::Delay(10));
        assert_eq!(app.saved.capture.delay, 10);
        let waiting = |app: &PixelPouchApp| match app.region {
            RegionCapture::Waiting { kind, until, .. } => {
                assert!(until > Instant::now() + Duration::from_secs(5));
                Some(kind)
            }
            RegionCapture::Idle => None,
            _ => panic!("neither waiting nor idle: {:?}", app.region),
        };
        let capture = |kind| Request::Capture(kind);
        for (request, expected) in [
            (capture(CaptureKind::Region), Some(CaptureKind::Region)),
            (capture(CaptureKind::Window), Some(CaptureKind::Window)),
            (capture(CaptureKind::Window), None),
            (
                capture(CaptureKind::FullScreen),
                Some(CaptureKind::FullScreen),
            ),
            (Request::Open(Section::Settings), None),
        ] {
            app.handle_request(&ctx, request);
            assert_eq!(waiting(&app), expected, "after {request:?}");
        }
    }

    #[test]
    fn a_capture_for_the_editor_brings_the_window_to_the_front() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        app.window.visible = true;
        let window = egui::ViewportInfo {
            focused: Some(false),
            ..egui::ViewportInfo::default()
        };
        let asked = asked_of_window(&ctx, window, |ctx| {
            assert!(app.hide_for_capture(ctx));
            capture(&mut app, ctx, 0);
        });
        assert!(asked.contains(&egui::ViewportCommand::Focus));
        wait_for_saves(&mut app, &ctx, 1);
    }

    /// Selects an area to record in an app whose window is `visible`.
    fn record(app: &mut PixelPouchApp, ctx: &egui::Context, visible: bool) {
        let window = egui::ViewportInfo {
            focused: Some(true),
            ..egui::ViewportInfo::default()
        };
        app.window.visible = visible;
        app.capture_kind = CaptureKind::RecordRegion;
        asked_of_window(ctx, window, |ctx| {
            assert_eq!(visible && app.hide_for_capture(ctx), visible);
            capture(app, ctx, 0);
        });
        assert!(app.recording.is_some() && !app.window.visible);
        assert!(app.awaited.is_none(), "saved as a screenshot");
    }

    #[test]
    fn a_recording_keeps_the_window_away_until_it_ends() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        for visible in [true, false] {
            record(&mut app, &ctx, visible);
            // Any other kind stops it as well.
            app.handle_request(&ctx, Request::Capture(CaptureKind::RecordFullScreen));
            assert!(app.recording.is_none());
            assert_eq!(app.window.visible, visible);
        }
    }

    #[test]
    fn the_window_stays_away_while_another_program_records() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        for visible in [true, false] {
            let window = egui::ViewportInfo {
                focused: Some(true),
                ..egui::ViewportInfo::default()
            };
            let (caller, answers) = Caller::new();
            let id = caller.id();
            app.caller = Some(caller);
            app.window.visible = visible;
            app.capture_kind = CaptureKind::RecordRegion;
            asked_of_window(&ctx, window, |ctx| {
                assert_eq!(visible && app.hide_for_capture(ctx), visible);
                capture(&mut app, ctx, 0);
                app.drive_recording(ctx);
                assert!(answers.try_recv().is_err(), "the overlay is still there");
                app.window.leaving = Leaving::Gone;
                app.drive_recording(ctx);
            });
            let answer = answers.try_recv().expect("answer");
            assert!(matches!(answer, selection::Answer::Captured(_)));
            assert!(app.recording.is_none() && app.awaited.is_none());
            assert!(!app.window.visible);
            app.caller_gone(&ctx, id);
            assert!(app.other_recording.is_none());
            assert_eq!(app.window.visible, visible);
        }
    }

    #[test]
    fn a_finished_recording_shows_up_or_says_why_not() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        app.settings.capture.open_editor = false;
        let video = a_video();
        let saved = |result, cut_short: Option<&str>| recording::Saved {
            result,
            cut_short: cut_short.map(str::to_owned),
        };
        record(&mut app, &ctx, false);
        app.section = Section::Editor;
        app.recording_saved(&ctx, saved(Ok(Some(video.clone())), None));
        assert!(app.recording.is_none() && !app.window.visible);
        assert_eq!(app.section, Section::Library);
        let notice = app.library.notice.take().expect("notice");
        assert_eq!(notice.text, "Recorded 0:12.");

        record(&mut app, &ctx, false);
        app.recording_saved(&ctx, saved(Ok(Some(video)), Some("the disk is full")));
        assert!(app.window.visible);
        let error = app.capture_error.take().expect("error");
        assert!(error.contains("the disk is full"), "{error}");

        record(&mut app, &ctx, false);
        app.recording_saved(&ctx, saved(Err("no library".to_owned()), None));
        assert!(app.window.visible);
        assert_eq!(app.capture_error.as_deref(), Some("no library"));
    }

    fn a_video() -> Screenshot {
        Screenshot {
            id: 1,
            record: pixelpouch_library::Record {
                path: "2026/12/a.mp4".to_owned(),
                captured_at: SystemTime::UNIX_EPOCH,
                width: 2,
                height: 2,
                file_size: 1,
                source_app: None,
                window_title: None,
                mode: CaptureMode::Region,
                content_hash: String::new(),
                favourite: false,
                edited_at: None,
                category: None,
                duration: Some(Duration::from_secs(12)),
            },
        }
    }

    /// Handles events until the writer has reported `count` more saves.
    fn wait_for_saves(app: &mut PixelPouchApp, ctx: &egui::Context, count: usize) {
        for _ in 0..count {
            loop {
                let event = app.events.recv_timeout(Duration::from_secs(30));
                if let Event::Saved(saved) = event.expect("a save is reported") {
                    app.capture_saved(ctx, *saved);
                    break;
                }
            }
        }
    }

    fn opened(app: &PixelPouchApp) -> Option<i64> {
        app.editor.as_ref().map(|e| e.screenshot().id)
    }

    fn last_saved(app: &PixelPouchApp) -> i64 {
        let last = app.last_capture.as_ref().expect("a capture");
        last.saved.as_ref().expect("saved").id
    }

    #[test]
    fn a_new_capture_opens_in_the_editor() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());

        // With the editor empty.
        capture(&mut app, &ctx, 0);
        assert!(app.awaited.is_some());
        wait_for_saves(&mut app, &ctx, 1);
        let first = last_saved(&app);
        assert_eq!(opened(&app), Some(first));
        assert_eq!(app.section, Section::Editor);
        assert!(app.awaited.is_none());

        // With another one open, which was also viewed last.
        app.remember_viewed(&ctx, true);
        capture(&mut app, &ctx, 1);
        wait_for_saves(&mut app, &ctx, 1);
        let second = last_saved(&app);
        assert_ne!(first, second);
        assert_eq!(opened(&app), Some(second));

        // Of several at once, only the newest is opened.
        capture(&mut app, &ctx, 2);
        capture(&mut app, &ctx, 3);
        wait_for_saves(&mut app, &ctx, 1);
        assert_eq!(opened(&app), Some(second));
        assert!(app.awaited.is_some());
        wait_for_saves(&mut app, &ctx, 1);
        assert_eq!(opened(&app), Some(last_saved(&app)));

        // Going elsewhere before it is saved isn't undone.
        capture(&mut app, &ctx, 4);
        app.section = Section::Settings;
        wait_for_saves(&mut app, &ctx, 1);
        assert_eq!(opened(&app), Some(last_saved(&app)));
        assert_eq!(app.section, Section::Settings);
    }

    #[test]
    fn deleting_the_open_one_opens_the_one_beside_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        for secs in 0..6 {
            capture(&mut app, &ctx, secs);
            wait_for_saves(&mut app, &ctx, 1);
        }
        let reader = app.library.reader.as_ref().expect("a library");
        let query = PageQuery {
            after: None,
            limit: 10,
        };
        let all = reader.page(&query).expect("page").items;
        // For good, to leave the trash alone.
        let delete = |app: &mut PixelPouchApp, which: &[usize]| {
            let pending = PendingDelete {
                items: which.iter().map(|i| all[*i].clone()).collect(),
                no_trash: Some(String::new()),
            };
            app.delete_screenshots(&ctx, pending);
        };

        app.open_in_editor(&ctx, all[2].id);
        delete(&mut app, &[0]);
        assert_eq!(opened(&app), Some(all[2].id), "another one was deleted");
        delete(&mut app, &[1, 2]);
        assert_eq!(opened(&app), Some(all[3].id));

        // The library shows none of them.
        app.library.favourites_only = true;
        app.library.update_view(&app.settings.library);
        delete(&mut app, &[3]);
        assert_eq!(opened(&app), Some(all[4].id));
        app.open_in_editor(&ctx, all[5].id);
        delete(&mut app, &[5]);
        assert_eq!(opened(&app), Some(all[4].id), "it was the oldest");
        assert_eq!(app.section, Section::Editor);
        delete(&mut app, &[4]);
        assert_eq!(opened(&app), None);
        assert_eq!(app.section, Section::Library);
    }

    /// Adds a video of 2 seconds with sound, newer than the captures.
    fn add_video(app: &mut PixelPouchApp) -> Screenshot {
        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../pixelpouch-video/tests/files/beep.mp4");
        let folder = &app.settings.library_dir;
        std::fs::copy(file, folder.join("talk.mp4")).expect("copy");
        let reader = app.library.reader.as_mut().expect("a library");
        reader.scan(&pixelpouch_library::Task::QUIET).expect("scan");
        let video = reader.find("talk.mp4").expect("find").expect("a video");
        app.library.refresh();
        video
    }

    #[test]
    fn videos_open_in_the_editor_too() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        capture(&mut app, &ctx, 0);
        wait_for_saves(&mut app, &ctx, 1);
        let reader = app.library.reader.as_ref().expect("a library");
        let image = reader.get(last_saved(&app)).expect("get");
        let video = add_video(&mut app);
        let reader = app.library.reader.as_ref().expect("a library");
        assert_eq!(to_open(reader, None), Some(video.id), "it is newer");
        assert_eq!(app.library.contents(), "2 screenshots and videos");

        app.open_in_editor(&ctx, image.id);
        let delete = |app: &mut PixelPouchApp, item: &Screenshot| {
            let pending = PendingDelete {
                items: vec![item.clone()],
                no_trash: Some(String::new()),
            };
            app.delete_screenshots(&ctx, pending);
        };
        delete(&mut app, &image);
        assert_eq!(opened(&app), Some(video.id));
        assert_eq!(app.section, Section::Editor);
        assert!(app.edited_item().is_some_and(|item| item.is_video()));
        delete(&mut app, &video);
        assert_eq!(opened(&app), None);
        assert_eq!(app.section, Section::Library);
    }

    #[test]
    fn a_trimmed_video_opens_where_the_original_was() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        let video = add_video(&mut app);
        app.open_in_editor(&ctx, video.id);
        app.run_library_command(&ctx, Command::Trim(video.clone()));
        assert!(app.video.trim_dialog.is_some() && app.has_dialog());
        app.video.trim_dialog = None;

        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../pixelpouch-video/tests/files/beep.mp4");
        let trim = |app: &mut PixelPouchApp| {
            let reader = app.library.reader.as_mut().expect("a library");
            let start = Duration::from_secs(1);
            let trimmed = reader.save_trimmed(&file, video.id, start).expect("save");
            app.video_trimmed(&ctx, Ok(Some(trimmed.clone())));
            trimmed.id
        };
        let first = trim(&mut app);
        assert_eq!(opened(&app), Some(first));
        // From the library it stays there.
        app.section = Section::Library;
        trim(&mut app);
        assert_eq!(opened(&app), Some(first));
        assert_eq!(app.section, Section::Library);
        let notice = app.library.notice.take().expect("notice");
        assert_eq!(notice.text, "Saved the trimmed video (0:02).");

        app.video_trimmed(&ctx, Err("no codec".to_owned()));
        let notice = app.library.notice.take().expect("notice");
        assert!(notice.text.contains("no codec"));

        let mut unknown = video.clone();
        unknown.record.duration = Some(Duration::ZERO);
        app.run_library_command(&ctx, Command::Trim(unknown));
        assert!(app.video.trim_dialog.is_none() && app.library.notice.is_some());
    }

    #[test]
    fn a_new_capture_stays_out_of_the_editor_if_that_is_off() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        app.settings.capture.open_editor = false;
        capture(&mut app, &ctx, 0);
        wait_for_saves(&mut app, &ctx, 1);
        last_saved(&app);
        assert_eq!(opened(&app), None);
        assert_eq!(app.section, Section::Library);
        assert!(!app.window.visible);
    }

    #[test]
    fn a_capture_that_cannot_be_saved_shows_why() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ctx = egui::Context::default();
        let mut app = app(&ctx, dir.path());
        capture(&mut app, &ctx, 0);
        wait_for_saves(&mut app, &ctx, 1);
        let first = opened(&app);
        app.library.writer = None;
        capture(&mut app, &ctx, 1);
        assert_eq!(opened(&app), first);
        assert_eq!(app.section, Section::Editor);
        assert!(app.awaited.is_none());
        assert!(app.capture_error.is_some());
        assert_eq!(app.unsaved.len(), 1);

        // Whether or not it would have opened in the editor.
        for open_editor in [true, false] {
            app.settings.capture.open_editor = open_editor;
            app.section = Section::Settings;
            capture(&mut app, &ctx, 2);
            assert_eq!(app.section, Section::Settings);
        }
    }
}
