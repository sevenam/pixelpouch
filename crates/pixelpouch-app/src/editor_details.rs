//! What is known about the screenshot in the editor, in a panel at its
//! right: when and where it was taken, its category, tags and note, which can
//! be changed there, and what can be done with it and the text in it.

use std::ops::Range;

use eframe::egui;
use pixelpouch_editor::Crop;
use pixelpouch_library::search::Field;
use pixelpouch_library::{Kind, Library, Screenshot, Search};

use crate::editor_note::Note;
use crate::icons::{Icon, icon};
use crate::library_actions::Command;
use crate::library_grid;
use crate::library_labels::{self, CategoryPick, Labels, TagEntry};
use crate::library_search::highlighted;

/// Copies the text in the screenshot.
pub const COPY_TEXT: egui::KeyboardShortcut = egui::KeyboardShortcut::new(
    egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
    egui::Key::C,
);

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

/// The panel, and what it has read for the screenshot shown.
#[derive(Debug, Default)]
pub struct DetailsPanel {
    known: Option<Details>,
    tag_entry: TagEntry,
}

impl DetailsPanel {
    /// Reads the details again, as the text in the screenshot was read just
    /// now, or cropped.
    pub fn text_changed(&mut self) {
        self.known = None;
    }

    /// Draws the panel at the right of `ui`. What `search` matches is marked.
    /// `crop` is how the screenshot is cropped, if it is.
    #[allow(clippy::too_many_arguments)] // all are only passed on
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        s: &Screenshot,
        crop: Option<Crop>,
        library: &Library,
        labels: &Labels,
        search: &Search,
        note: &mut Note,
    ) -> Option<Command> {
        let of = (s.id, labels.generation);
        let known = self
            .known
            .take()
            .filter(|d| d.of == of && d.search == *search)
            .unwrap_or_else(|| Details::read(s, library, labels, search));
        let known = &*self.known.insert(known);
        let entry = &mut self.tag_entry;
        egui::Panel::right("editor-details")
            .resizable(true)
            .default_size(240.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .show(ui, |ui| details(ui, s, crop, labels, known, entry, note))
                    .inner
            })
            .inner
    }
}

impl Details {
    fn read(s: &Screenshot, library: &Library, labels: &Labels, search: &Search) -> Self {
        let tags = library
            .tags_of(&[s.id])
            .inspect_err(|e| tracing::warn!(error = %e, "could not read tags"))
            .unwrap_or_default()
            .remove(&s.id)
            .unwrap_or_default();
        let text = library
            .visible_text(s.id)
            .inspect_err(|e| tracing::warn!(error = %e, "could not read the text"))
            .unwrap_or_default();
        Self {
            of: (s.id, labels.generation),
            search: search.clone(),
            matches: Matches::find(search, s, labels, &tags),
            tags,
            text,
        }
    }
}

/// A button with a star, gold when `favourite`.
pub fn star_button(ui: &mut egui::Ui, favourite: bool) -> egui::Response {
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

/// The details panel: when, where from, how big, and its category, tags and
/// note, which can be changed here. What the search matched is marked.
fn details(
    ui: &mut egui::Ui,
    s: &Screenshot,
    crop: Option<Crop>,
    labels: &Labels,
    known: &Details,
    entry: &mut TagEntry,
    note: &mut Note,
) -> Option<Command> {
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
    egui::Grid::new("editor-details-grid")
        .num_columns(2)
        .spacing([8.0, 6.0])
        .striped(false)
        .show(ui, |ui| {
            row(ui, "Captured", &format_time(s.captured_at));
            let or_none = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".to_owned());
            marked_row(ui, "App", &or_none(&s.source_app), &matches.app);
            marked_row(ui, "Window", &or_none(&s.window_title), &matches.title);
            row(ui, "Size", &format_size(s, crop));
            if let Some(length) = s.duration.filter(|d| !d.is_zero()) {
                row(ui, "Length", &library_grid::length(length));
            }
            row(ui, "File size", &format_bytes(s.file_size));
            row(
                ui,
                "Taken as",
                match s.mode {
                    pixelpouch_library::CaptureMode::Region => "Region",
                    pixelpouch_library::CaptureMode::Window => "Window",
                    pixelpouch_library::CaptureMode::FullScreen => "Full screen",
                    pixelpouch_library::CaptureMode::Imported if s.is_video() => "Imported video",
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
    let response = egui::ComboBox::from_id_salt("editor-category")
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
    if let Some(name) = entry.show(ui, egui::Id::unique("editor-tag-entry"), &labels.tags, tags) {
        action = Some(Command::AddTag(vec![s.id], name));
    }
    ui.add_space(10.0);
    ui.strong("Note");
    note.show(ui, s.id, &known.search);
    ui.add_space(8.0);
    file_buttons(ui, s, known.text.as_deref()).or(action)
}

/// The buttons under the details, for the screenshot itself. `text` is what
/// was read in it, if that was done. The ways to copy the image are in the
/// editor's toolbar.
fn file_buttons(ui: &mut egui::Ui, s: &Screenshot, text: Option<&str>) -> Option<Command> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        // Text in videos isn't read.
        let copy_text = (!s.is_video()).then(|| {
            let has_text = text.is_some_and(|t| !t.is_empty());
            ui.add_enabled(
                has_text,
                egui::Button::new((icon(Icon::ScanText), "Copy text")),
            )
            .on_hover_text(format!(
                "Copy the text in the screenshot ({})",
                ui.ctx().format_shortcut(&COPY_TEXT)
            ))
            .on_disabled_hover_text(no_text(text.is_some()))
        });
        let show_file = ui.button((icon(Icon::FolderOpen), "Show file"));
        let delete = if s.is_video() {
            ui.button((icon(Icon::Trash2), "Delete video…"))
        } else {
            ui.button((icon(Icon::Trash2), "Delete screenshot…"))
                .on_hover_text("Delete the whole screenshot, not just what is selected on it")
        };
        for (button, command) in [
            (copy_text, Command::CopyText(s.id)),
            (Some(show_file), Command::Reveal(vec![s.clone()])),
            (Some(delete), Command::Delete(vec![s.clone()])),
        ] {
            if let Some(button) = button.filter(egui::Response::clicked) {
                // Or the keys would go to the button from now on.
                button.surrender_focus();
                action = Some(command);
            }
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

/// The size of a screenshot as it is shown, and that of the file if it is
/// cropped.
fn format_size(s: &Screenshot, crop: Option<Crop>) -> String {
    let (width, height) = (s.width, s.height);
    match crop {
        Some(c) => format!(
            "{} × {} px, cropped from {width} × {height} px",
            c.width, c.height
        ),
        None => format!("{width} × {height} px"),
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
