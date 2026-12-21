use std::time::{Duration, Instant};

use eframe::egui;
use pixelpouch_capture::{Capture, CaptureBackend, CaptureOptions, FrozenDesktop, WindowPicker};
use pixelpouch_core::settings::{Settings, SettingsStore};

use crate::region_overlay::{Outcome, RegionOverlay};
use crate::settings_ui;

/// How long to wait after hiding the main window before freezing the
/// screen, so the window is gone from the capture.
const HIDE_DELAY: Duration = Duration::from_millis(120);

/// What the capture overlay starts out selecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureKind {
    /// Drag to select an area.
    Region,
    /// Click the window under the pointer, or drag to select an area.
    Window,
}

/// Where a region or window capture is.
#[derive(Debug, Default)]
enum RegionCapture {
    #[default]
    Idle,
    /// Waiting for the main window to disappear.
    Hiding { since: Instant, kind: CaptureKind },
    /// The overlay is up.
    Selecting(Box<RegionOverlay>),
}

/// The most recent capture, until the library (#11) takes over.
struct LastCapture {
    capture: Capture,
    texture: Option<egui::TextureHandle>,
}

impl std::fmt::Debug for LastCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastCapture")
            .field("bounds", &self.capture.bounds)
            .finish_non_exhaustive()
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
    /// Whether the main window was hidden for the current capture and
    /// should come back afterwards.
    restore_main_window: bool,
    /// Where the main window was before it was hidden; some X11 window
    /// managers place it anew when it is shown again.
    main_window_pos: Option<egui::Pos2>,
    last_capture: Option<LastCapture>,
    capture_error: Option<String>,
}

impl PixelPouchApp {
    pub fn new(store: Option<SettingsStore>) -> Self {
        let settings = store
            .as_ref()
            .map_or_else(Settings::default, SettingsStore::load_or_default);
        tracing::info!(library = %settings.library_dir.display(), "settings loaded");
        Self {
            section: Section::default(),
            saved: settings.clone(),
            settings,
            store,
            save_error: None,
            region: RegionCapture::Idle,
            restore_main_window: false,
            main_window_pos: None,
            last_capture: None,
            capture_error: None,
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
        self.restore_main_window = hide_main_window;
        if hide_main_window {
            self.main_window_pos = ctx.input(|i| i.viewport().outer_rect).map(|r| r.min);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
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
        let start = Instant::now();
        let backend = pixelpouch_capture::default_backend();
        let options = CaptureOptions {
            include_cursor: false,
        };
        match FrozenDesktop::capture(&backend, &options) {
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
                self.region = RegionCapture::Idle;
            }
        }
    }

    /// Advances the region capture; runs every frame, also while the main
    /// window is hidden.
    fn drive_region_capture(&mut self, ctx: &egui::Context) {
        match &mut self.region {
            RegionCapture::Idle => return,
            RegionCapture::Hiding { since, kind } => {
                let remaining = HIDE_DELAY.saturating_sub(since.elapsed());
                if remaining.is_zero() {
                    let kind = *kind;
                    self.freeze_desktop(kind);
                } else {
                    ctx.request_repaint_after(remaining);
                }
            }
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
        }
        // The overlay windows hang off the main window, whose UI must keep
        // running while it is hidden.
        if !matches!(self.region, RegionCapture::Idle) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint();
        }
    }

    /// Closes the overlay (by no longer showing it), drops the frozen
    /// desktop and brings back whatever had focus before.
    fn finish_region_capture(&mut self, ctx: &egui::Context, capture: Option<Capture>) {
        self.region = RegionCapture::Idle;
        if let Some(capture) = capture {
            tracing::info!(
                bounds = ?capture.bounds,
                size = ?capture.image.dimensions(),
                window = ?capture.window,
                "captured"
            );
            // Hand-off point for the library (#11).
            self.last_capture = Some(LastCapture {
                capture,
                texture: None,
            });
            self.section = Section::Library;
        } else {
            tracing::debug!("region capture cancelled");
        }
        if std::mem::take(&mut self.restore_main_window) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            if let Some(pos) = self.main_window_pos.take() {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        ctx.request_repaint();
    }

    /// Persists settings if they changed and applies side effects of the change.
    fn apply_changes(&mut self) {
        if self.settings == self.saved {
            return;
        }
        if self.settings.library_dir != self.saved.library_dir {
            tracing::info!(library = %self.settings.library_dir.display(), "library location changed");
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
        });
        if let Some(err) = &self.capture_error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Could not capture the screen: {err}"),
            );
        }
        ui.add_space(8.0);
        let Some(last) = &mut self.last_capture else {
            ui.label("Saving captures to the library is coming soon.");
            return;
        };
        let (w, h) = last.capture.image.dimensions();
        let source = last.capture.window.as_ref().map_or_else(String::new, |w| {
            match (w.app_name.as_str(), w.title.as_str()) {
                ("", title) | (title, "") => format!("{title}, "),
                (app, title) => format!("{app} — {title}, "),
            }
        });
        ui.label(format!(
            "Last capture: {source}{w} × {h} px (not saved yet; saving to the library is coming soon)"
        ));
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
        settings_ui::show(ui, &mut self.settings);
    }
}

impl eframe::App for PixelPouchApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Runs instead of `ui` when the hidden main window is skipped. The
        // capture is driven from `ui` because the overlay windows need a UI
        // pass, so ask for one.
        if !matches!(self.region, RegionCapture::Idle) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drive_region_capture(ui.ctx());

        egui::Panel::left("nav")
            .resizable(false)
            .exact_size(140.0)
            .show(ui, |ui| {
                ui.add_space(8.0);
                ui.heading(pixelpouch_core::APP_NAME);
                ui.separator();
                for section in Section::ALL {
                    ui.selectable_value(&mut self.section, section, section.label());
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
