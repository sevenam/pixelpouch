//! The bar along the top, with the sections on the left and the **Capture**
//! button on the right.

use eframe::egui::{self, RichText};
use pixelpouch_core::settings::CaptureOptions;
use semver::Version;

use crate::app::{CaptureKind, Section};
use crate::icons::{self, Icon, icon};
use crate::{library_actions, logo, settings_ui, updates};

/// What the menu beside **Capture** has.
fn menu_name() -> &'static str {
    if pixelpouch_record::is_supported() {
        "More captures, recording and the delay"
    } else {
        "More captures and the delay"
    }
}
const ICON_SIZE: f32 = 18.0;
const TEXT_SIZE: f32 = 15.0;
/// Between **Capture** and the arrow beside it.
const ARROW_GAP: f32 = 2.0;
/// Beside the arrow, which is narrower than the other buttons.
const ARROW_PADDING: f32 = 6.0;

/// What the bar shows besides the buttons themselves.
#[derive(Debug)]
pub struct Status<'a> {
    /// Some hotkeys don't work, which the settings explain.
    pub hotkey_problems: bool,
    /// A newer version than this one.
    pub new_version: Option<&'a Version>,
    /// The screen is being recorded.
    pub recording: bool,
}

/// What there is room for, from everything to the least.
#[derive(Debug, Clone, Copy)]
struct Room {
    logo: bool,
    section_names: bool,
    capture_name: bool,
}

impl Room {
    const ALL: [Self; 4] = [
        Self::new(true, true, true),
        Self::new(false, true, true),
        Self::new(false, false, true),
        Self::new(false, false, false),
    ];

    const fn new(logo: bool, section_names: bool, capture_name: bool) -> Self {
        Self {
            logo,
            section_names,
            capture_name,
        }
    }
}

/// Shows the bar, which switches `section` and changes `options`. Returns the
/// capture that was asked for.
pub fn show(
    ui: &mut egui::Ui,
    section: &mut Section,
    options: &mut CaptureOptions,
    status: &Status<'_>,
) -> Option<CaptureKind> {
    let mut asked = None;
    ui.add_space(4.0);
    // The menu doesn't get the large buttons of the bar.
    let menu_style = ui.style().clone();
    // The row starts as tall as its buttons, so the logo is centred too.
    ui.spacing_mut().interact_size.y = 32.0;
    ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
    ui.horizontal(|ui| {
        let room = room(ui, options.delay, status);
        if room.logo {
            logo::small(ui);
            ui.separator();
        }
        for choice in Section::ALL {
            section_button(ui, section, choice, room, status);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let name = capture_name(options.delay, room);
            asked = capture_buttons(ui, &name, options, status.recording, &menu_style);
            if let Some(version) = status.new_version {
                version_link(ui, version);
            }
        });
    });
    ui.add_space(4.0);
    asked
}

fn section_name(section: Section, status: &Status<'_>) -> String {
    let mark = if flagged(section, status) { " (!)" } else { "" };
    format!("{}{mark}", section.label())
}

fn flagged(section: Section, status: &Status<'_>) -> bool {
    status.hotkey_problems && section == Section::Settings
}

fn section_button(
    ui: &mut egui::Ui,
    section: &mut Section,
    choice: Section,
    room: Room,
    status: &Status<'_>,
) {
    let flagged = flagged(choice, status);
    let mut icon = icon(choice.icon()).size(ICON_SIZE);
    let mut name = RichText::new(section_name(choice, status)).size(TEXT_SIZE);
    if flagged {
        let color = ui.visuals().warn_fg_color;
        icon = icon.color(color);
        name = name.color(color);
    }
    let mut response = if room.section_names {
        ui.selectable_value(section, choice, (icon, name))
    } else {
        let response = ui.selectable_value(section, choice, icon);
        icons::name(&response, choice.label());
        response.on_hover_text(choice.label())
    };
    if flagged {
        response = response.on_hover_text("Some hotkeys are not working");
    }
    drop(response);
}

/// What **Capture** says, with the delay so that it isn't forgotten.
fn capture_name(delay: u32, room: Room) -> String {
    match (room.capture_name, delay) {
        (true, 0) => "Capture".to_owned(),
        (true, _) => format!("Capture ({delay} s)"),
        (false, 0) => String::new(),
        (false, _) => format!("{delay} s"),
    }
}

/// The button that captures a region and the arrow with the other captures,
/// from right to left.
fn capture_buttons(
    ui: &mut egui::Ui,
    name: &str,
    options: &mut CaptureOptions,
    recording: bool,
    menu_style: &egui::Style,
) -> Option<CaptureKind> {
    let mut asked = None;
    let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, ARROW_GAP);
    let padding = std::mem::replace(&mut ui.spacing_mut().button_padding.x, ARROW_PADDING);
    // The switches in it can be changed one after another.
    let stays = egui::containers::menu::MenuConfig::new()
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let (arrow, _) = egui::containers::menu::MenuButton::new(icon(Icon::ChevronDown))
        .config(stays)
        .ui(ui, |ui| {
            let mut style = menu_style.clone();
            egui::containers::menu::menu_style(&mut style);
            ui.set_style(style);
            asked = capture_menu(ui, options, recording);
        });
    icons::name(&arrow, menu_name());
    arrow.on_hover_text(menu_name());
    ui.spacing_mut().button_padding.x = padding;

    let image = icon(Icon::SquareDashed).size(ICON_SIZE);
    let capture = if name.is_empty() {
        ui.button(image)
    } else {
        ui.button((image, RichText::new(name).size(TEXT_SIZE)))
    };
    icons::name(&capture, "Capture a region");
    let capture = capture.on_hover_text("Capture a region");
    if capture.clicked() {
        // Or the keys would go to the button from now on.
        capture.surrender_focus();
        asked = Some(CaptureKind::Region);
    }
    ui.spacing_mut().item_spacing.x = spacing;
    asked
}

fn capture_menu(
    ui: &mut egui::Ui,
    options: &mut CaptureOptions,
    recording: bool,
) -> Option<CaptureKind> {
    let mut asked = None;
    for (image, label, kind) in [
        (Icon::AppWindow, "Capture window", CaptureKind::Window),
        (
            Icon::Monitor,
            "Capture full screen",
            CaptureKind::FullScreen,
        ),
        (
            Icon::History,
            "Capture last region",
            CaptureKind::LastRegion,
        ),
    ] {
        if library_actions::entry(ui, image, label, "") {
            asked = Some(kind);
        }
    }
    if pixelpouch_record::is_supported() {
        ui.separator();
        asked = asked.or(recording_entries(ui, options, recording));
    }
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(icon(Icon::Timer));
        ui.label("Wait before a capture")
            .on_hover_text("To open a menu, for example.");
    });
    for seconds in CaptureOptions::DELAYS {
        let label = CaptureOptions::delay_label(seconds);
        if ui.radio_value(&mut options.delay, seconds, label).clicked() {
            ui.close();
        }
    }
    if asked.is_some() {
        ui.close();
    }
    asked
}

/// What starts a recording or stops the one there is, for which it is asked
/// once more.
fn recording_entries(
    ui: &mut egui::Ui,
    options: &mut CaptureOptions,
    recording: bool,
) -> Option<CaptureKind> {
    if recording {
        return library_actions::entry(ui, Icon::CircleStop, "Stop recording", "")
            .then_some(CaptureKind::RecordRegion);
    }
    let mut asked = None;
    for (label, kind) in [
        ("Record region", CaptureKind::RecordRegion),
        ("Record window", CaptureKind::RecordWindow),
        ("Record full screen", CaptureKind::RecordFullScreen),
    ] {
        if library_actions::entry(ui, Icon::Video, label, "") {
            asked = Some(kind);
        }
    }
    settings_ui::recorded_sound(ui, options);
    asked
}

/// Says that there is a newer version, as far as there is room. The settings
/// say so too.
fn version_link(ui: &mut egui::Ui, version: &Version) {
    let long = format!("Version {version} is available");
    let gap = ui.spacing().item_spacing.x;
    ui.add_space(gap);
    let room = ui.available_width() - gap;
    for text in [long.as_str(), "New version"] {
        if text_width(ui, RichText::new(text)) <= room {
            ui.hyperlink_to(text, updates::release_page(version))
                .on_hover_text(format!("{long}. Opens the download page."));
            return;
        }
    }
}

/// What fits in this row, leaving the link to a newer version out of account.
fn room(ui: &egui::Ui, delay: u32, status: &Status<'_>) -> Room {
    let fits = |room: &Room| needed(ui, *room, delay, status) <= ui.available_width();
    let least = Room::ALL[Room::ALL.len() - 1];
    Room::ALL.into_iter().find(fits).unwrap_or(least)
}

fn needed(ui: &egui::Ui, room: Room, delay: u32, status: &Status<'_>) -> f32 {
    let spacing = ui.spacing();
    let gap = spacing.item_spacing.x;
    let button = |image: Icon, name: &str| {
        let mut width =
            text_width(ui, icon(image).size(ICON_SIZE)) + 2.0 * spacing.button_padding.x;
        if !name.is_empty() {
            width += spacing.icon_spacing + text_width(ui, RichText::new(name).size(TEXT_SIZE));
        }
        width
    };
    let arrow = text_width(ui, icon(Icon::ChevronDown)) + 2.0 * ARROW_PADDING;
    let name = capture_name(delay, room);
    let mut width = button(Icon::SquareDashed, &name) + ARROW_GAP + arrow;
    for section in Section::ALL {
        let name = if room.section_names {
            section_name(section, status)
        } else {
            String::new()
        };
        width += button(section.icon(), &name) + gap;
    }
    if room.logo {
        // The separator is 6 points wide.
        width += logo::SMALL_SIZE.x + 6.0 + 2.0 * gap;
    }
    width
}

fn text_width(ui: &egui::Ui, text: RichText) -> f32 {
    egui::WidgetText::from(text)
        .into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Button,
        )
        .size()
        .x
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts in a bar this wide, and where they are.
    fn texts(width: f32, delay: u32, status: &Status<'_>) -> Vec<(String, egui::Rect)> {
        let ctx = egui::Context::default();
        icons::install(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 300.0),
            )),
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::Panel::top("nav").show(ui, |ui| {
                let mut section = Section::Editor;
                let mut options = CaptureOptions {
                    delay,
                    ..CaptureOptions::default()
                };
                assert_eq!(show(ui, &mut section, &mut options, status), None);
            });
        });
        output.textures_delta.clear();
        let shapes = output.shapes.into_iter();
        shapes
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => {
                    // Text aligned to the right is left of its position.
                    let rect = t.galley.rect.translate(t.pos.to_vec2());
                    Some((t.galley.text().to_owned(), rect))
                }
                _ => None,
            })
            .collect()
    }

    fn has(texts: &[(String, egui::Rect)], text: &str) -> bool {
        texts.iter().any(|(t, _)| t == text)
    }

    #[test]
    fn nothing_overlaps_in_a_narrow_window() {
        let version = Version::new(10, 20, 30);
        for hotkey_problems in [false, true] {
            for new_version in [None, Some(&version)] {
                let status = Status {
                    hotkey_problems,
                    new_version,
                    recording: false,
                };
                for delay in [0, 10] {
                    for width in (265_u16..1100).step_by(7).map(f32::from) {
                        let mut texts = texts(width, delay, &status);
                        texts.sort_by(|a, b| a.1.min.x.total_cmp(&b.1.min.x));
                        for pair in texts.windows(2) {
                            assert!(
                                pair[0].1.max.x < pair[1].1.min.x,
                                "{pair:?} overlap at {width}"
                            );
                        }
                        let arrow = Icon::ChevronDown.unicode().to_string();
                        let (last, rect) = texts.last().expect("texts");
                        assert_eq!(*last, arrow, "at {width}");
                        assert!(rect.max.x < width, "{rect:?} is outside {width}");
                        let image = Icon::SquareDashed.unicode().to_string();
                        assert!(has(&texts, &image), "no Capture at {width}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_version_gives_way_first() {
        let version = Version::new(1, 2, 3);
        let status = Status {
            hotkey_problems: false,
            new_version: Some(&version),
            recording: false,
        };
        let long = "Version 1.2.3 is available";
        let wide = texts(1000.0, 0, &status);
        assert!(has(&wide, long) && has(&wide, "Capture") && has(&wide, "Library"));

        // The smallest window.
        let small = texts(crate::window_size::MIN.x, 0, &status);
        assert!(!has(&small, long));
        assert!(has(&small, "Capture") && has(&small, "Library"));
        let small = texts(crate::window_size::MIN.x, 10, &status);
        assert!(has(&small, "Capture (10 s)"));
    }
}
