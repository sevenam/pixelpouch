use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use pixelpouch_capture::{
    Capture, CaptureBackend, CaptureOptions, DisplayServer, FrozenDesktop, WindowPicker, geometry,
    portal,
};
use pixelpouch_core::settings::{Settings, SettingsStore};
use pixelpouch_library::{CaptureMode, Library, NewCapture, SaveResult, Screenshot, Writer};

use crate::clipboard::Clipboard;
use crate::events::{self, Event, EventSender, Request};
use crate::hotkeys::HotkeyService;
use crate::instance;
use crate::region_overlay::{Outcome, RegionOverlay};
use crate::settings_ui;
use crate::tray::Tray;
use crate::{autostart, settings_ui::SystemStatus};

/// How long to wait after hiding the main window before freezing the
/// screen, so the window is gone from the capture.
const HIDE_DELAY: Duration = Duration::from_millis(120);
/// The same on Wayland, where the window is minimized instead, which the
/// compositor animates.
const WAYLAND_HIDE_DELAY: Duration = Duration::from_millis(500);
/// How often to look for the desktop portal's answer.
const PORTAL_POLL: Duration = Duration::from_millis(50);

/// What kind of capture to take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureKind {
    /// Drag to select an area.
    Region,
    /// Click the window under the pointer, or drag to select an area.
    Window,
    /// Every monitor at once, without an overlay.
    FullScreen,
}

impl CaptureKind {
    /// Parses the name used on the command line.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "region" | "area" => Some(Self::Region),
            "window" => Some(Self::Window),
            "fullscreen" | "full-screen" | "screen" => Some(Self::FullScreen),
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
    /// A capture to take right away.
    pub capture: Option<CaptureKind>,
}

/// Where a capture is.
#[derive(Debug, Default)]
enum RegionCapture {
    #[default]
    Idle,
    /// Waiting for the main window to disappear.
    Hiding { since: Instant, kind: CaptureKind },
    /// Waiting for the desktop portal (Wayland), which may be showing its
    /// own screenshot UI.
    Portal(mpsc::Receiver<pixelpouch_core::Result<PortalOutcome>>),
    /// The overlay is up.
    Selecting(Box<RegionOverlay>),
    /// A full-screen capture is ready to be handed over.
    Done(Option<Capture>),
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
/// Wayland apps can't see other windows.
fn portal_capture(kind: CaptureKind) -> pixelpouch_core::Result<PortalOutcome> {
    let interactive = |mode| {
        Ok(PortalOutcome::Captured(portal::whole(portal::screenshot(
            mode,
        )?)))
    };
    match kind {
        CaptureKind::FullScreen => Ok(PortalOutcome::Captured(portal::whole(portal::screenshot(
            portal::Mode::Screen,
        )?))),
        CaptureKind::Window => interactive(portal::Mode::InteractiveWindow),
        CaptureKind::Region => {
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
struct LastCapture {
    capture: NewCapture,
    saved: Result<Screenshot, String>,
    texture: Option<egui::TextureHandle>,
}

impl std::fmt::Debug for LastCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastCapture")
            .field("capture", &self.capture)
            .field("saved", &self.saved)
            .finish_non_exhaustive()
    }
}

/// The open library: a background writer for new captures, and a
/// connection of its own on the UI thread for reading.
#[derive(Debug)]
struct LibraryState {
    writer: Option<Writer>,
    reader: Option<Library>,
    /// Why the library could not be opened.
    error: Option<String>,
    count: Option<u64>,
}

impl LibraryState {
    fn open(root: &Path, sender: &EventSender) -> Self {
        let mut errors = Vec::new();
        let reader = Library::open(root)
            .inspect_err(|e| {
                tracing::warn!(error = %e, root = %root.display(), "could not open the library");
                errors.push(e.to_string());
            })
            .ok();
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
            error: (!errors.is_empty()).then(|| errors.join("; ")),
            count: None,
        };
        state.refresh();
        state
    }

    fn refresh(&mut self) {
        self.count = self.reader.as_ref().and_then(|r| {
            r.count()
                .inspect_err(|e| tracing::warn!(error = %e, "could not count the library"))
                .ok()
        });
    }
}

/// How a finished capture was taken, as the library records it.
fn capture_mode(kind: CaptureKind, capture: &Capture) -> CaptureMode {
    if capture.window.is_some() {
        CaptureMode::Window
    } else if kind == CaptureKind::FullScreen {
        CaptureMode::FullScreen
    } else {
        CaptureMode::Region
    }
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

/// Top-level sections reachable from the navigation bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Library,
    Editor,
    Settings,
}

impl Section {
    const ALL: [Self; 3] = [Self::Library, Self::Editor, Self::Settings];

    fn label(self) -> &'static str {
        match self {
            Self::Library => "Library",
            Self::Editor => "Editor",
            Self::Settings => "Settings",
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
    captured_at: SystemTime,
    window: MainWindow,
    library: LibraryState,
    last_capture: Option<LastCapture>,
    capture_error: Option<String>,
    /// Hotkeys, the tray, other instances and the library writer report here.
    events: mpsc::Receiver<Event>,
    sender: EventSender,
    /// `None` when the platform has no tray; closing the window then quits.
    tray: Option<Tray>,
    tray_error: Option<String>,
    hotkeys: HotkeyService,
    /// The last result of updating the start-at-login entry.
    autostart_error: Option<String>,
    clipboard: Clipboard,
    /// Quit was chosen, so a close request must not be turned into a hide.
    quitting: bool,
    /// Wayland: captures go through the desktop portal, and the window can
    /// only be minimized, not hidden.
    wayland: bool,
}

/// What the app keeps track of about its main window.
#[derive(Debug, Default)]
struct MainWindow {
    /// Whether it is shown, as far as we've asked for it.
    visible: bool,
    /// Whether it was hidden for the current capture and should come back
    /// afterwards.
    restore_after_capture: bool,
    /// Where it was before it was hidden; some X11 window managers place it
    /// anew when it is shown again.
    pos: Option<egui::Pos2>,
    /// eframe shows the window after painting its first frame whatever the
    /// viewport builder said, so a hidden start hides it again afterwards.
    hide_after_first_frame: bool,
}

impl PixelPouchApp {
    /// Sets up the app and its tray icon, hotkeys and single-instance
    /// listener. Runs on the main thread with the event loop running, as
    /// the tray and hotkeys require on macOS and Windows.
    pub fn new(ctx: &egui::Context, store: Option<SettingsStore>, startup: Startup) -> Self {
        let settings = store
            .as_ref()
            .map_or_else(Settings::default, SettingsStore::load_or_default);
        tracing::info!(library = %settings.library_dir.display(), "settings loaded");

        let (sender, events) = events::channel(ctx);
        events::forward_system_events(&sender);
        if let Some(primary) = startup.instance {
            primary.serve(sender.clone());
        }
        let (tray, tray_error) = match Tray::create() {
            Ok(tray) => (Some(tray), None),
            Err(e) => {
                tracing::warn!(error = %e, "no tray icon");
                (None, Some(e))
            }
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
        if startup.hidden && tray.is_none() && startup.capture.is_none() {
            // Without a tray icon there'd be no way to reach a hidden window.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            window_visible = true;
        }
        let mut region = RegionCapture::Idle;
        if let Some(kind) = startup.capture {
            if wayland {
                // The window can't start hidden on Wayland; it is minimized
                // after its first frame, so wait for that to finish.
                region = RegionCapture::Hiding {
                    since: Instant::now(),
                    kind,
                };
            } else {
                sender.send(Event::Request(Request::Capture(kind)));
            }
        }

        let library = LibraryState::open(&settings.library_dir, &sender);

        Self {
            section: Section::default(),
            saved: settings.clone(),
            settings,
            store,
            save_error: None,
            region,
            capture_kind: startup.capture.unwrap_or(CaptureKind::Region),
            captured_at: SystemTime::now(),
            window: MainWindow {
                visible: window_visible,
                hide_after_first_frame: !window_visible,
                ..MainWindow::default()
            },
            library,
            last_capture: None,
            capture_error: None,
            events,
            sender,
            tray,
            tray_error,
            hotkeys,
            autostart_error,
            clipboard: Clipboard::default(),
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
            };
            if let Some(request) = request {
                tracing::debug!(?request, "handling request");
                self.handle_request(ctx, request);
            }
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
            Request::Show => self.show_main_window(ctx),
            Request::Open(section) => {
                self.section = section;
                self.show_main_window(ctx);
            }
            Request::Quit => {
                tracing::info!("quitting");
                self.quitting = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        ctx.request_repaint();
    }

    fn show_main_window(&mut self, ctx: &egui::Context) {
        if !matches!(self.region, RegionCapture::Idle) {
            // The window comes back by itself when the capture ends.
            self.window.restore_after_capture = true;
            return;
        }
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
        if !self.window.visible {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            if let Some(pos) = self.window.pos.take() {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            }
            self.window.visible = true;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn hide_main_window(&mut self, ctx: &egui::Context) {
        if let Some(rect) = ctx.input(|i| i.viewport().outer_rect) {
            self.window.pos = Some(rect.min);
        }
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

    /// Starts a region or window capture. With `hide_main_window` the main
    /// window is hidden first and shown again afterwards; without it (e.g.
    /// from a global hotkey while the app is in the tray) the screen is
    /// frozen straight away.
    pub fn start_capture(
        &mut self,
        ctx: &egui::Context,
        kind: CaptureKind,
        hide_main_window: bool,
    ) {
        if !matches!(self.region, RegionCapture::Idle) {
            return;
        }
        self.capture_error = None;
        self.window.restore_after_capture = hide_main_window;
        if hide_main_window {
            self.hide_main_window(ctx);
            self.region = RegionCapture::Hiding {
                since: Instant::now(),
                kind,
            };
        } else {
            self.freeze_desktop(kind);
        }
        ctx.request_repaint();
    }

    fn freeze_desktop(&mut self, kind: CaptureKind) {
        self.capture_kind = kind;
        self.captured_at = SystemTime::now();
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
                    RegionCapture::Done(None)
                }
            };
            return;
        }
        let start = Instant::now();
        let backend = pixelpouch_capture::default_backend();
        let options = CaptureOptions {
            include_cursor: false,
        };
        match FrozenDesktop::capture(&backend, &options) {
            Ok(frozen) if kind == CaptureKind::FullScreen => {
                let monitors: Vec<_> = frozen.monitors().iter().map(|m| m.info.clone()).collect();
                match frozen.crop(geometry::virtual_desktop(&monitors)) {
                    Ok(capture) => self.region = RegionCapture::Done(Some(capture)),
                    Err(e) => {
                        tracing::warn!(error = %e, "could not capture the screen");
                        self.capture_error = Some(e.to_string());
                        self.region = RegionCapture::Done(None);
                    }
                }
            }
            Ok(frozen) => {
                tracing::debug!(elapsed = ?start.elapsed(), "desktop frozen");
                let picker = (kind == CaptureKind::Window).then(|| list_windows(&backend, &frozen));
                self.region = RegionCapture::Selecting(Box::new(RegionOverlay::new(
                    frozen,
                    picker,
                    self.settings.capture.confirm_on_release,
                )));
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not freeze the desktop");
                self.capture_error = Some(e.to_string());
                self.region = RegionCapture::Done(None);
            }
        }
    }

    /// Advances the region capture; runs every frame, also while the main
    /// window is hidden.
    fn drive_region_capture(&mut self, ctx: &egui::Context) {
        match &mut self.region {
            RegionCapture::Idle => return,
            RegionCapture::Hiding { since, kind } => {
                let delay = if self.wayland {
                    WAYLAND_HIDE_DELAY
                } else {
                    HIDE_DELAY
                };
                let remaining = delay.saturating_sub(since.elapsed());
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
                    self.finish_region_capture(ctx, None);
                }
                Ok(Ok(PortalOutcome::Captured(capture))) => {
                    self.finish_region_capture(ctx, Some(capture));
                }
                Ok(Ok(PortalOutcome::Frozen(frozen))) => {
                    self.region = RegionCapture::Selecting(Box::new(RegionOverlay::new(
                        frozen,
                        None,
                        self.settings.capture.confirm_on_release,
                    )));
                }
                Ok(Err(pixelpouch_core::Error::Cancelled)) => {
                    self.finish_region_capture(ctx, None);
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "portal capture failed");
                    self.capture_error = Some(e.to_string());
                    self.finish_region_capture(ctx, None);
                }
            },
            RegionCapture::Selecting(overlay) => {
                let result = match overlay.show(ctx) {
                    Outcome::Pending => None,
                    Outcome::Cancelled => Some(None),
                    Outcome::Captured(c) => Some(Some(c)),
                };
                if let Some(capture) = result {
                    self.finish_region_capture(ctx, capture);
                }
            }
            RegionCapture::Done(capture) => {
                let capture = capture.take();
                self.finish_region_capture(ctx, capture);
            }
        }
        // The overlay windows hang off the main window, whose UI must keep
        // running while it is hidden.
        if !matches!(self.region, RegionCapture::Idle) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint();
        }
    }

    /// Closes the overlay (by no longer showing it), drops the frozen
    /// desktop, does what the settings ask for after a capture, and brings
    /// back whatever had focus before.
    fn finish_region_capture(&mut self, ctx: &egui::Context, capture: Option<Capture>) {
        self.region = RegionCapture::Idle;
        let mut show_window = std::mem::take(&mut self.window.restore_after_capture);
        if let Some(capture) = capture {
            tracing::info!(
                bounds = ?capture.bounds,
                size = ?capture.image.dimensions(),
                window = ?capture.window,
                "captured"
            );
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
            self.section = if options.open_editor {
                Section::Editor
            } else {
                Section::Library
            };
            // The capture is safe in the library, so the window only comes
            // up for the editor or to explain a problem; a failed save
            // brings it up when the writer reports back.
            show_window |= options.open_editor || copy_failed;
            self.save_capture(capture);
        } else {
            tracing::debug!("capture cancelled");
            show_window |= self.capture_error.is_some();
        }
        if show_window {
            self.show_main_window(ctx);
        }
        ctx.request_repaint();
    }

    /// Hands a capture to the library writer.
    fn save_capture(&mut self, capture: Capture) {
        let mode = capture_mode(self.capture_kind, &capture);
        let (source_app, window_title) = capture.window.map_or((None, None), |w| {
            let non_empty = |s: String| (!s.is_empty()).then_some(s);
            (non_empty(w.app_name), non_empty(w.title))
        });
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
        let failed =
            self.capture_saved_result(saved.capture, saved.result.map_err(|e| e.to_string()));
        if failed {
            self.show_main_window(ctx);
        }
        ctx.request_repaint();
    }

    /// Records where the last capture went; returns whether saving failed.
    fn capture_saved_result(
        &mut self,
        capture: NewCapture,
        saved: Result<Screenshot, String>,
    ) -> bool {
        let failed = if let Err(e) = &saved {
            self.capture_error = Some(format!(
                "The capture could not be saved to the library: {e}"
            ));
            true
        } else {
            self.library.refresh();
            false
        };
        self.last_capture = Some(LastCapture {
            capture,
            saved,
            texture: None,
        });
        failed
    }

    /// Persists settings if they changed and applies side effects of the change.
    fn apply_changes(&mut self) {
        if self.settings == self.saved {
            return;
        }
        if self.settings.library_dir != self.saved.library_dir {
            tracing::info!(library = %self.settings.library_dir.display(), "library location changed");
            // Saves still queued for the old library finish first.
            self.library = LibraryState::open(&self.settings.library_dir, &self.sender);
        }
        self.hotkeys.apply(&self.settings.hotkeys);
        if self.settings.start_with_os != self.saved.start_with_os {
            self.autostart_error = autostart::set(self.settings.start_with_os).err();
        }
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

    fn library_ui(&mut self, ui: &mut egui::Ui) {
        ui.label("Library folder:");
        ui.monospace(self.settings.library_dir.display().to_string());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Capture region").clicked() {
                self.start_capture(ui.ctx(), CaptureKind::Region, true);
            }
            if ui.button("Capture window").clicked() {
                self.start_capture(ui.ctx(), CaptureKind::Window, true);
            }
            if ui.button("Capture full screen").clicked() {
                self.start_capture(ui.ctx(), CaptureKind::FullScreen, true);
            }
        });
        if let Some(err) = &self.capture_error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Capture failed: {err}"),
            );
        }
        if let Some(err) = &self.library.error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("The library could not be opened: {err}"),
            );
        }
        if let Some(count) = self.library.count {
            ui.label(match count {
                1 => "1 screenshot in the library.".to_owned(),
                n => format!("{n} screenshots in the library."),
            });
        }
        ui.add_space(8.0);
        let Some(last) = &mut self.last_capture else {
            return;
        };
        let (w, h) = last.capture.image.dimensions();
        let source = match (
            last.capture.source_app.as_deref(),
            last.capture.window_title.as_deref(),
        ) {
            (Some(app), Some(title)) => format!("{app} — {title}, "),
            (Some(one), None) | (None, Some(one)) => format!("{one}, "),
            (None, None) => String::new(),
        };
        ui.label(format!("Last capture: {source}{w} × {h} px"));
        match &last.saved {
            Ok(saved) => {
                ui.weak(format!("Saved as {}", saved.path));
            }
            Err(_) => {
                ui.colored_label(ui.visuals().warn_fg_color, "Not saved.");
            }
        }
        let texture = last.texture.get_or_insert_with(|| {
            let image = &last.capture.image;
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [image.width() as usize, image.height() as usize],
                image.as_raw(),
            );
            ui.ctx()
                .load_texture("last-capture", color, egui::TextureOptions::NEAREST)
        });
        egui::ScrollArea::both().show(ui, |ui| {
            ui.add(egui::Image::new((
                texture.id(),
                texture.size_vec2() / ui.ctx().pixels_per_point(),
            )));
        });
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
        };
        settings_ui::show(ui, &mut self.settings, &status);
    }
}

impl eframe::App for PixelPouchApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events(ctx);
        // Also runs instead of `ui` when the hidden main window is skipped.
        // The capture is driven from `ui` because the overlay windows need a
        // UI pass, so ask for one.
        if !matches!(self.region, RegionCapture::Idle) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if std::mem::take(&mut self.window.hide_after_first_frame) {
            let command = if self.wayland {
                egui::ViewportCommand::Minimized(true)
            } else {
                egui::ViewportCommand::Visible(false)
            };
            ui.ctx().send_viewport_cmd(command);
        }
        self.close_to_tray(ui.ctx());
        self.drive_region_capture(ui.ctx());

        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(140.0)
            .show(ui, |ui| {
                ui.add_space(8.0);
                ui.heading(pixelpouch_core::APP_NAME);
                ui.separator();
                let problems = self.hotkeys.has_problems();
                for section in Section::ALL {
                    let flagged = problems && section == Section::Settings;
                    let label = if flagged {
                        egui::RichText::new(format!("{} (!)", section.label()))
                            .color(ui.visuals().warn_fg_color)
                    } else {
                        egui::RichText::new(section.label())
                    };
                    let response = ui.selectable_value(&mut self.section, section, label);
                    if flagged {
                        response.on_hover_text("Some hotkeys are not working");
                    }
                }
            });

        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading(self.section.label());
            match self.section {
                Section::Library => self.library_ui(ui),
                Section::Editor => {
                    ui.label("Coming soon.");
                }
                Section::Settings => self.settings_ui(ui),
            }
        });

        self.apply_changes();
    }
}
