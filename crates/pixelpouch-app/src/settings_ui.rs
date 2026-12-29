//! The Settings screen.

use std::path::PathBuf;

use eframe::egui;
use pixelpouch_capture::DisplayServer;
use pixelpouch_core::settings::{
    CaptureOptions, Hotkeys, ImageFormat, Settings, Theme, default_library_dir,
};

use crate::hotkeys::{HotkeyService, Note, Slot, Status};
use crate::library_upkeep::{Activity, Work};
use crate::{library_actions, logging, logo, text_reader, updates};

/// How the parts of the app that talk to the OS are doing.
#[derive(Debug)]
pub struct SystemStatus<'a> {
    pub hotkeys: &'a HotkeyService,
    pub tray_error: Option<&'a str>,
    pub autostart_error: Option<&'a str>,
    /// `None` when reading text is turned off.
    pub text_reader: Option<text_reader::Status>,
    pub updates: &'a updates::Status,
    pub library: LibraryStatus,
}

/// What was asked for on the settings screen.
#[derive(Debug, Default)]
pub struct Asked {
    pub library: Option<LibraryRequest>,
    pub check_for_updates: bool,
}

/// How the library is doing.
#[derive(Debug)]
pub struct LibraryStatus {
    /// Whether it is open.
    pub open: bool,
    /// What is being done to it in the background.
    pub activity: Option<Activity>,
}

/// Something to be done with the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryRequest {
    /// Keep it in this folder from now on.
    Relocate(PathBuf),
    Rescan,
    /// Asks for confirmation first.
    Rebuild,
    /// Copy the images in this folder into it.
    Import(PathBuf),
    /// Stop what is being done to it.
    Cancel,
}

/// Draws the settings form, editing `settings` in place. Returns what was
/// asked for the library, whose folder isn't changed here.
pub fn show(ui: &mut egui::Ui, settings: &mut Settings, status: &SystemStatus<'_>) -> Asked {
    let mut asked = Asked::default();
    egui::ScrollArea::vertical().show(ui, |ui| {
        section(ui, "Appearance", |ui| appearance(ui, settings));
        section(ui, "Library", |ui| {
            asked.library = library(ui, settings, &status.library);
        });
        section(ui, "Text in screenshots", |ui| {
            text(ui, settings, status.text_reader.as_ref());
        });
        section(ui, "Captures", |ui| captures(ui, settings));
        section(ui, "Hotkeys", |ui| {
            hotkeys(ui, &mut settings.hotkeys, status.hotkeys);
        });
        section(ui, "System", |ui| system(ui, settings, status));
        section(ui, "About", |ui| {
            asked.check_for_updates = about(ui, settings, status.updates);
        });
    });
    asked
}

/// The version and whether there is a newer one. Returns whether to look for
/// one now.
fn about(ui: &mut egui::Ui, settings: &mut Settings, status: &updates::Status) -> bool {
    logo::full(ui);
    ui.horizontal(|ui| {
        ui.label(format!(
            "{} {}",
            pixelpouch_core::APP_NAME,
            pixelpouch_core::VERSION
        ));
        ui.hyperlink_to("Website", updates::REPOSITORY);
    });
    ui.checkbox(
        &mut settings.check_for_updates,
        "Look for a new version once a day",
    )
    .on_hover_text(
        "PixelPouch asks GitHub for the number of the latest version. It sends nothing about you \
         or your screenshots, and installs nothing by itself.",
    );
    let check = ui
        .horizontal(|ui| {
            let check = ui
                .add_enabled(
                    *status != updates::Status::Checking,
                    egui::Button::new("Check now"),
                )
                .clicked();
            match status {
                updates::Status::Unknown => {}
                updates::Status::Checking => {
                    ui.weak("Checking…");
                }
                updates::Status::UpToDate => {
                    ui.weak("This is the latest version.");
                }
                updates::Status::Available(version) => {
                    ui.hyperlink_to(
                        format!("Version {version} is available"),
                        updates::release_page(version),
                    );
                }
                updates::Status::Failed(e) => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Could not look for a new version: {e}"),
                    );
                }
            }
            check
        })
        .inner;
    log(ui);
    check
}

/// Where to find the log.
fn log(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        let folder = logging::folder();
        if ui
            .add_enabled(folder.is_some(), egui::Button::new("Open log folder"))
            .on_hover_text(
                "The log helps to find out what went wrong, also after a crash. It has no window \
                 titles or text from your screenshots, and isn't sent anywhere.",
            )
            .clicked()
            && let Some(folder) = folder
        {
            library_actions::open_folder(folder);
        }
        if let Some(e) = logging::problem() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("No log is written: {e}"),
            );
        }
    });
}

fn system(ui: &mut egui::Ui, settings: &mut Settings, status: &SystemStatus<'_>) {
    ui.checkbox(
        &mut settings.start_with_os,
        "Start PixelPouch when I log in",
    )
    .on_hover_text("PixelPouch then starts in the tray, without opening this window.");
    if let Some(e) = status.autostart_error {
        error(ui, &format!("Could not update the login item: {e}"));
    }
    match status.tray_error {
        None => {
            ui.weak("Closing this window keeps PixelPouch running in the tray. Quit from the tray menu.");
        }
        Some(e) => {
            error(
                ui,
                &format!("No tray icon ({e}); closing this window quits PixelPouch."),
            );
        }
    }
}

fn error(ui: &mut egui::Ui, text: &str) {
    ui.colored_label(ui.visuals().error_fg_color, text);
}

fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(8.0);
    ui.strong(title);
    ui.add_space(4.0);
    ui.indent(title, body);
    ui.add_space(4.0);
    ui.separator();
}

fn library(
    ui: &mut egui::Ui,
    settings: &Settings,
    status: &LibraryStatus,
) -> Option<LibraryRequest> {
    let mut request = None;
    let pick = |title: &str| {
        rfd::FileDialog::new()
            .set_title(title)
            .set_directory(&settings.library_dir)
            .pick_folder()
    };
    ui.label("Screenshots are saved in:");
    ui.horizontal(|ui| {
        ui.monospace(settings.library_dir.display().to_string());
    });
    let idle = status.activity.is_none_or(|a| a.work == Work::Scan);
    ui.add_enabled_ui(idle, |ui| {
        ui.horizontal(|ui| {
            if ui
                .button("Change folder…")
                .on_hover_text("Move the library, or switch to another one.")
                .clicked()
            {
                request = pick("Choose library folder").map(LibraryRequest::Relocate);
            }
            let default_dir = default_library_dir();
            if ui
                .add_enabled(
                    settings.library_dir != default_dir,
                    egui::Button::new("Reset to default"),
                )
                .clicked()
            {
                request = Some(LibraryRequest::Relocate(default_dir));
            }
        });
    });
    ui.add_space(4.0);
    ui.add_enabled_ui(idle && status.open, |ui| {
        ui.horizontal(|ui| {
            if ui
                .button("Import folder…")
                .on_hover_text(
                    "Copies the images and videos in a folder, and in the folders in it, into the \
                     library.",
                )
                .clicked()
            {
                request = pick("Choose a folder to import").map(LibraryRequest::Import);
            }
            if ui
                .button("Rescan")
                .on_hover_text(
                    "Looks for files that were added, renamed or removed outside PixelPouch. \
                     This happens by itself too, except on some network drives.",
                )
                .clicked()
            {
                request = Some(LibraryRequest::Rescan);
            }
            if ui
                .button("Rebuild index…")
                .on_hover_text("For when the library shows something that isn't right.")
                .clicked()
            {
                request = Some(LibraryRequest::Rebuild);
            }
        });
    });
    if let Some(activity) = status.activity
        && library_progress(ui, activity)
    {
        request = Some(LibraryRequest::Cancel);
    }
    request
}

/// How far the work on the library is. Returns whether to stop it.
pub fn library_progress(ui: &mut egui::Ui, activity: Activity) -> bool {
    let mut cancel = false;
    ui.horizontal(|ui| {
        #[allow(clippy::cast_precision_loss)]
        let part = activity.done as f32 / activity.total.max(1) as f32;
        ui.add(egui::ProgressBar::new(part).desired_width(120.0));
        ui.weak(format!(
            "{}: {} of {}",
            activity.label(),
            activity.done,
            activity.total
        ));
        cancel = activity.work != Work::Scan && ui.small_button("Cancel").clicked();
    });
    cancel
}

fn text(ui: &mut egui::Ui, settings: &mut Settings, status: Option<&text_reader::Status>) {
    ui.checkbox(
        &mut settings.recognize_text,
        "Find screenshots by the text in them",
    )
    .on_hover_text(
        "PixelPouch reads the text in the background, on this computer. Text that was already \
         read can still be found when this is off.",
    );
    match status {
        None | Some(text_reader::Status::Starting) => {}
        Some(text_reader::Status::Ready {
            progress: Some(progress),
            ..
        }) => text_progress(ui, *progress),
        Some(text_reader::Status::Ready { engine, .. }) => {
            ui.weak(format!("Up to date. Text recognition by {engine}."));
        }
        Some(text_reader::Status::Stopped(why)) => {
            ui.colored_label(ui.visuals().warn_fg_color, why);
        }
    }
}

/// How far reading the text in the library is.
pub fn text_progress(ui: &mut egui::Ui, (done, total): (usize, usize)) {
    ui.horizontal(|ui| {
        #[allow(clippy::cast_precision_loss)]
        let part = done as f32 / total.max(1) as f32;
        ui.add(egui::ProgressBar::new(part).desired_width(120.0));
        ui.weak(format!("Reading text in screenshots: {done} of {total}"));
    });
}

fn appearance(ui: &mut egui::Ui, settings: &mut Settings) {
    ui.horizontal(|ui| {
        ui.label("Theme:");
        egui::ComboBox::from_id_salt("theme")
            .selected_text(settings.theme.label())
            .show_ui(ui, |ui| {
                for theme in Theme::ALL {
                    ui.selectable_value(&mut settings.theme, theme, theme.label());
                }
            });
    });
    if settings.theme == Theme::System && ui.ctx().system_theme().is_none() {
        ui.weak("This system doesn't tell PixelPouch its theme, so it is dark.");
    }
}

/// Lets the user choose how long to wait before a capture.
pub fn delay(ui: &mut egui::Ui, id: &str, seconds: &mut u32) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(CaptureOptions::delay_label(*seconds))
        .show_ui(ui, |ui| {
            for choice in CaptureOptions::DELAYS {
                ui.selectable_value(seconds, choice, CaptureOptions::delay_label(choice));
            }
        })
        .response
        .on_hover_text("How long to wait before a capture, to open a menu for example.");
}

fn captures(ui: &mut egui::Ui, settings: &mut Settings) {
    ui.horizontal(|ui| {
        ui.label("Image format:");
        egui::ComboBox::from_id_salt("image_format")
            .selected_text(settings.image_format.label())
            .show_ui(ui, |ui| {
                for format in ImageFormat::ALL {
                    ui.selectable_value(&mut settings.image_format, format, format.label());
                }
            });
    });
    let capture = &mut settings.capture;
    ui.horizontal(|ui| {
        ui.label("Wait before a capture:");
        delay(ui, "capture_delay", &mut capture.delay);
    });
    // The desktop portal takes the pictures there, always without it.
    let wayland = DisplayServer::current().is_wayland();
    ui.add_enabled_ui(!wayland, |ui| {
        ui.checkbox(&mut capture.include_cursor, "Include the mouse cursor")
            .on_disabled_hover_text("Not possible on Wayland.");
    });
    ui.checkbox(
        &mut capture.copy_to_clipboard,
        "Copy to clipboard after capture",
    );
    ui.checkbox(&mut capture.open_editor, "Open in editor after capture");
    ui.checkbox(
        &mut capture.confirm_on_release,
        "Region capture: capture as soon as I release the mouse",
    )
    .on_hover_text(
        "When off, the selection can still be moved and resized; press Enter or double-click to capture.",
    );
    ui.checkbox(
        &mut capture.flash,
        "Flash the captured area when a screenshot is taken",
    );
    if pixelpouch_record::is_supported() {
        ui.add_space(4.0);
        ui.label("Record with:");
        ui.indent("recorded_sound", |ui| recorded_sound(ui, capture));
    }
}

/// Lets the user choose which sound recordings have.
pub fn recorded_sound(ui: &mut egui::Ui, capture: &mut CaptureOptions) {
    ui.checkbox(&mut capture.record_sound, "Computer sound")
        .on_hover_text("Recordings have what the computer plays.");
    ui.checkbox(&mut capture.record_microphone, "Microphone")
        .on_hover_text("Recordings have what the microphone hears.");
}

fn hotkeys(ui: &mut egui::Ui, keys: &mut Hotkeys, service: &HotkeyService) {
    match service.note() {
        Some(Note::Warning(note)) => {
            ui.colored_label(ui.visuals().warn_fg_color, note);
            ui.add_space(4.0);
        }
        Some(Note::Info(note)) => {
            ui.label(note);
            ui.add_space(4.0);
        }
        None => {}
    }
    let editable = !service.managed_by_desktop();
    egui::Grid::new("hotkeys")
        .num_columns(3)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            for (slot, value) in [
                (Slot::Region, &mut keys.capture_region),
                (Slot::Window, &mut keys.capture_window),
                (Slot::FullScreen, &mut keys.capture_fullscreen),
                (Slot::LastRegion, &mut keys.capture_last_region),
                (Slot::RecordRegion, &mut keys.record_region),
                (Slot::RecordWindow, &mut keys.record_window),
                (Slot::RecordFullScreen, &mut keys.record_fullscreen),
            ] {
                if !slot.is_supported() {
                    continue;
                }
                ui.label(slot.label());
                ui.add_enabled_ui(editable, |ui| binding_field(ui, slot, value));
                status_cell(ui, service.status(slot));
                ui.end_row();
            }
        });
    if editable {
        ui.weak("Use a combination like Ctrl+Shift+4, then press Enter. Leave empty to disable.");
        if pixelpouch_record::is_supported() {
            ui.weak("While the screen is recorded, the keys for recording stop it.");
        }
    }
    if cfg!(windows) {
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut keys.print_screen,
                "Use the Print Screen key for region capture",
            )
            .on_hover_text(
                "If Windows opens the Snipping Tool instead, turn off \"Use the Print screen key \
                 to open screen capture\" in Settings › Accessibility › Keyboard.",
            );
            if keys.print_screen {
                status_cell(ui, service.status(Slot::PrintScreen));
            }
        });
    }
}

/// A text field that only commits on Enter or when it loses focus, so a
/// half-typed binding such as `Ctrl+S` (on the way to `Ctrl+Shift+4`) is
/// never grabbed from other apps.
fn binding_field(ui: &mut egui::Ui, slot: Slot, value: &mut String) {
    let id = ui.make_persistent_id(("hotkey-draft", slot.label()));
    let mut draft = ui
        .data_mut(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| value.clone());
    let response = ui.add_sized(
        [160.0, ui.spacing().interact_size.y],
        egui::TextEdit::singleline(&mut draft).hint_text("Unbound"),
    );
    if response.lost_focus() {
        draft.trim().clone_into(value);
        ui.data_mut(|d| d.remove::<String>(id));
    } else if response.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, draft));
    }
}

fn status_cell(ui: &mut egui::Ui, status: &Status) {
    match status.problem() {
        Some(problem) => error(ui, &problem),
        None => match status {
            Status::Active => {
                ui.weak("Active");
            }
            Status::Pending => {
                ui.weak("Waiting for the desktop…");
            }
            Status::Desktop(trigger) => {
                ui.weak(format!("Active: {trigger}"));
            }
            _ => {
                ui.label("");
            }
        },
    }
}
