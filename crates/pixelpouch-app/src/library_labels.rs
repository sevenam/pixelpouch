//! Categories and tags in the library window: the sidebar that lists them
//! with their counts and filters the grid, the tag entry with
//! autocomplete, and the dialogs that name, delete and tag.
//!
//! Nothing here changes the library itself: what the user asks for comes
//! back as a [`Command`] for the app to carry out.

use std::collections::HashMap;

use eframe::egui;
use pixelpouch_library::{CategoryFilter, Kind, Label, Library, PALETTE, Rgb, Rule};

use crate::gif_export::above_dialog;
use crate::icons::{self, Icon, icon};
use crate::library_actions::{Command, LabelAction};

/// Height of a sidebar row.
const ROW: f32 = 22.0;
/// Most suggestions the tag entry offers.
const SUGGESTIONS: usize = 8;

/// The categories, tags and rules, as last read from the library.
#[derive(Debug, Default)]
pub struct Labels {
    pub categories: Vec<Label>,
    pub tags: Vec<Label>,
    pub uncategorised: u64,
    pub rules: Vec<Rule>,
    /// Goes up each time they are read, so what depends on them knows to
    /// read again.
    pub generation: u64,
}

impl Labels {
    /// Reads them again.
    pub fn reload(&mut self, library: &Library) {
        let warn = |e: pixelpouch_library::Error| {
            tracing::warn!(error = %e, "could not read categories and tags");
        };
        self.categories = library
            .labels(Kind::Category)
            .inspect_err(|e| warn(clone_error(e)))
            .unwrap_or_default();
        self.tags = library
            .labels(Kind::Tag)
            .inspect_err(|e| warn(clone_error(e)))
            .unwrap_or_default();
        self.uncategorised = library.uncategorised_count().unwrap_or_default();
        self.rules = library.rules().unwrap_or_default();
        self.generation += 1;
    }

    pub fn list(&self, kind: Kind) -> &[Label] {
        match kind {
            Kind::Category => &self.categories,
            Kind::Tag => &self.tags,
        }
    }

    pub fn get(&self, kind: Kind, id: i64) -> Option<&Label> {
        self.list(kind).iter().find(|l| l.id == id)
    }

    /// The tag called `name`, ignoring case.
    pub fn tag_named(&self, name: &str) -> Option<&Label> {
        let name = name.trim();
        self.tags.iter().find(|t| t.name.eq_ignore_ascii_case(name))
    }
}

/// Errors aren't `Clone`; for logging only.
fn clone_error(e: &pixelpouch_library::Error) -> pixelpouch_library::Error {
    pixelpouch_library::Error::Database(e.to_string())
}

/// A label's colour for egui.
pub fn color32(c: Rgb) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

/// "Category" or "Tag".
fn title(kind: Kind) -> &'static str {
    match kind {
        Kind::Category => "Category",
        Kind::Tag => "Tag",
    }
}

/// Screenshots being dragged from the grid, by id.
#[derive(Debug, Clone)]
pub struct Dragged(pub Vec<i64>);

/// What the category part of a menu picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoryPick {
    /// This category, or none.
    Set(Option<i64>),
    /// A new one, to be named.
    New,
}

/// A coloured dot.
pub fn paint_dot(painter: &egui::Painter, centre: egui::Pos2, radius: f32, color: Rgb) {
    painter.circle(
        centre,
        radius,
        color32(color),
        egui::Stroke::new(1.0, egui::Color32::from_black_alpha(90)),
    );
}

/// The entries of a "Category" menu: none, each category, and a new one;
/// `current` is ticked.
pub fn category_menu(
    ui: &mut egui::Ui,
    labels: &Labels,
    current: Option<i64>,
) -> Option<CategoryPick> {
    let mut picked = None;
    if ui.radio(current.is_none(), "None").clicked() {
        picked = Some(CategoryPick::Set(None));
    }
    for c in &labels.categories {
        let response = ui
            .horizontal(|ui| {
                let response = ui.radio(current == Some(c.id), &c.name);
                let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                paint_dot(ui.painter(), dot.center(), 4.0, c.color);
                response
            })
            .inner;
        if response.clicked() {
            picked = Some(CategoryPick::Set(Some(c.id)));
        }
    }
    ui.separator();
    if ui.button("New category…").clicked() {
        picked = Some(CategoryPick::New);
    }
    if picked.is_some() {
        ui.close();
    }
    picked
}

/// A tag as a small coloured chip, with a × to take it off when
/// `removable`. Returns whether the × was clicked.
pub fn chip(ui: &mut egui::Ui, label: &Label, note: Option<&str>, removable: bool) -> bool {
    let color = color32(label.color);
    color_chip(ui, &label.name, label.name.as_str(), color, note, removable)
}

/// A chip that says `text`, which may be styled; `name` is the same, plain.
pub fn color_chip(
    ui: &mut egui::Ui,
    name: &str,
    text: impl Into<egui::WidgetText>,
    color: egui::Color32,
    note: Option<&str>,
    removable: bool,
) -> bool {
    let mut removed = false;
    egui::Frame::new()
        .fill(color.gamma_multiply(0.25))
        .stroke(egui::Stroke::new(1.0, color))
        .corner_radius(9.0)
        .inner_margin(egui::Margin::symmetric(7, 1))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.horizontal(|ui| {
                ui.label(text);
                if let Some(note) = note {
                    ui.weak(note);
                }
                if removable
                    && ui
                        .add(egui::Button::new("×").frame(false).small())
                        .on_hover_text(format!("Remove \"{name}\""))
                        .clicked()
                {
                    removed = true;
                }
            });
        });
    removed
}

/// Text entry for a tag name, offering the tags that match what is typed.
/// Up and Down pick a suggestion, Tab completes it, Enter adds it (or
/// what was typed).
#[derive(Debug, Default)]
pub struct TagEntry {
    text: String,
    highlight: Option<usize>,
}

/// Tags whose name holds `text`, names that start with it first; ones in
/// `exclude` are left out.
pub fn suggestions<'a>(text: &str, tags: &'a [Label], exclude: &[i64]) -> Vec<&'a Label> {
    let text = text.trim().to_lowercase();
    if text.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(bool, &Label)> = tags
        .iter()
        .filter(|t| !exclude.contains(&t.id))
        .filter_map(|t| {
            let name = t.name.to_lowercase();
            name.contains(&text).then(|| (!name.starts_with(&text), t))
        })
        .collect();
    // Stable, so each half stays A to Z.
    found.sort_by_key(|(later, _)| *later);
    found
        .into_iter()
        .map(|(_, t)| t)
        .take(SUGGESTIONS)
        .collect()
}

impl TagEntry {
    /// Draws the entry; returns a tag name to add.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        id: egui::Id,
        tags: &[Label],
        exclude: &[i64],
    ) -> Option<String> {
        let found = suggestions(&self.text, tags, exclude);
        self.highlight = self.highlight.filter(|h| *h < found.len());
        if ui.memory(|m| m.has_focus(id)) && !found.is_empty() {
            let key = |k| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
            if key(egui::Key::ArrowDown) {
                self.highlight = Some(self.highlight.map_or(0, |h| (h + 1).min(found.len() - 1)));
            }
            if key(egui::Key::ArrowUp) {
                self.highlight = self.highlight.and_then(|h| h.checked_sub(1));
            }
            if key(egui::Key::Tab) {
                self.text
                    .clone_from(&found[self.highlight.unwrap_or(0)].name);
                self.highlight = None;
            }
        }
        let response = ui.add(
            egui::TextEdit::singleline(&mut self.text)
                .id(id)
                .hint_text("Add a tag…")
                .desired_width(f32::INFINITY),
        );
        if response.changed() {
            self.highlight = None;
        }
        let mut picked = None;
        if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            picked = self
                .highlight
                .and_then(|h| found.get(h))
                .map(|t| t.name.clone())
                .or_else(|| (!self.text.trim().is_empty()).then(|| self.text.trim().to_owned()));
            // Keep typing tags.
            response.request_focus();
        }
        if !self.text.trim().is_empty() {
            for (i, t) in found.iter().enumerate() {
                let r = ui.selectable_label(self.highlight == Some(i), &t.name);
                paint_dot(
                    ui.painter(),
                    egui::pos2(r.rect.right() + 8.0, r.rect.center().y),
                    4.0,
                    t.color,
                );
                if r.clicked() {
                    picked = Some(t.name.clone());
                }
            }
            let exact = tags
                .iter()
                .any(|t| t.name.eq_ignore_ascii_case(self.text.trim()));
            if !exact {
                ui.weak(format!("Enter adds a new tag \"{}\"", self.text.trim()));
            }
        }
        if picked.is_some() {
            self.text.clear();
            self.highlight = None;
        }
        picked
    }
}

/// What the grid is filtered to from the sidebar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Filter {
    pub category: Option<CategoryFilter>,
    pub tag: Option<i64>,
}

impl Filter {
    /// Forgets a category or tag that is gone, or follows it into the one
    /// it was merged into.
    pub fn replace(&mut self, kind: Kind, id: i64, by: Option<i64>) {
        match kind {
            Kind::Category if self.category == Some(CategoryFilter::Only(id)) => {
                self.category = by.map(CategoryFilter::Only);
            }
            Kind::Tag if self.tag == Some(id) => self.tag = by,
            _ => {}
        }
    }
}

/// Asking for a name: of a new category or tag, or a new name for one.
#[derive(Debug)]
struct NameDialog {
    kind: Kind,
    /// Renaming this one; `None` makes a new one.
    renaming: Option<i64>,
    /// A new one goes on these screenshots.
    assign: Vec<i64>,
    text: String,
    error: Option<String>,
    /// Focus the text on the first frame.
    fresh: bool,
}

/// The tag editor, open on some screenshots.
#[derive(Debug)]
struct TagDialog {
    ids: Vec<i64>,
    /// Each tag on any of them, with how many have it; read again when the
    /// labels change.
    present: Vec<(i64, usize)>,
    generation: u64,
    entry: TagEntry,
}

/// The rules editor.
#[derive(Debug, Default)]
struct RulesDialog {
    apps: Vec<String>,
    app: String,
    category: Option<i64>,
}

/// The sidebar's and dialogs' own state.
#[derive(Debug, Default)]
pub struct LabelUi {
    name: Option<NameDialog>,
    delete: Option<(Kind, i64)>,
    tags: Option<TagDialog>,
    rules: Option<RulesDialog>,
}

impl LabelUi {
    /// Whether a dialog is open, so the grid leaves the keyboard alone.
    pub fn is_open(&self) -> bool {
        self.name.is_some() || self.delete.is_some() || self.tags.is_some() || self.rules.is_some()
    }

    /// Asks for the name of a new category or tag for these screenshots.
    pub fn ask_new(&mut self, kind: Kind, assign: Vec<i64>) {
        self.name = Some(NameDialog {
            kind,
            renaming: None,
            assign,
            text: String::new(),
            error: None,
            fresh: true,
        });
    }

    fn ask_rename(&mut self, label: &Label, kind: Kind) {
        self.name = Some(NameDialog {
            kind,
            renaming: Some(label.id),
            assign: Vec::new(),
            text: label.name.clone(),
            error: None,
            fresh: true,
        });
    }

    /// Asks before deleting a category or tag.
    pub fn ask_delete(&mut self, kind: Kind, id: i64) {
        self.delete = Some((kind, id));
    }

    /// Opens the tag editor on these screenshots.
    pub fn edit_tags(&mut self, ids: Vec<i64>) {
        if !ids.is_empty() {
            self.tags = Some(TagDialog {
                ids,
                present: Vec::new(),
                generation: 0,
                entry: TagEntry::default(),
            });
        }
    }

    /// How a create or rename went: closes the name dialog, or keeps it
    /// open with the error.
    pub fn named(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.name = None,
            Err(e) => {
                if let Some(d) = &mut self.name {
                    // Errors read "there is already…".
                    let mut chars = e.chars();
                    d.error = chars
                        .next()
                        .map(|first| first.to_uppercase().chain(chars).collect());
                    d.fresh = true;
                }
            }
        }
    }

    /// The sidebar: everything, each category and tag with how many
    /// screenshots have it. A click filters the grid to one (again shows
    /// all), a right-click changes it, and screenshots dropped on one are
    /// put in it.
    pub fn sidebar(
        &mut self,
        ui: &mut egui::Ui,
        labels: &Labels,
        total: u64,
        filter: &mut Filter,
    ) -> Option<Command> {
        let mut command = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.add_space(6.0);
                let all = filter.category.is_none() && filter.tag.is_none();
                if row(ui, None, "All screenshots", total, all).clicked() {
                    *filter = Filter::default();
                }
                ui.add_space(8.0);
                if section(ui, "Categories", "New category") {
                    self.ask_new(Kind::Category, Vec::new());
                }
                for c in &labels.categories {
                    let on = filter.category == Some(CategoryFilter::Only(c.id));
                    let response = row(ui, Some(c.color), &c.name, c.count, on);
                    if let Some(c) = self.label_row(&response, c, Kind::Category, labels, filter) {
                        command = Some(c);
                    }
                }
                let on = filter.category == Some(CategoryFilter::Uncategorised);
                let response = row(ui, None, "No category", labels.uncategorised, on);
                if let Some(dropped) = response.dnd_release_payload::<Dragged>() {
                    command = Some(Command::SetCategory(dropped.0.clone(), None));
                }
                if response
                    .on_hover_text(
                        "Screenshots in no category; drop some here to take them out of theirs",
                    )
                    .clicked()
                {
                    filter.category = (!on).then_some(CategoryFilter::Uncategorised);
                }
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    let rules = match labels.rules.len() {
                        0 => "Rules…".to_owned(),
                        n => format!("Rules ({n})…"),
                    };
                    if ui
                        .small_button(rules)
                        .on_hover_text("Put captures from an app into a category automatically")
                        .clicked()
                    {
                        self.rules = Some(RulesDialog::default());
                    }
                });
                ui.add_space(8.0);
                if section(ui, "Tags", "New tag") {
                    self.ask_new(Kind::Tag, Vec::new());
                }
                if labels.tags.is_empty() {
                    ui.weak("  No tags yet. Select screenshots and press T.");
                }
                for t in &labels.tags {
                    let on = filter.tag == Some(t.id);
                    let response = row(ui, Some(t.color), &t.name, t.count, on);
                    if let Some(c) = self.label_row(&response, t, Kind::Tag, labels, filter) {
                        command = Some(c);
                    }
                }
            });
        command
    }

    /// Clicks, drops and the menu of one category's or tag's row.
    fn label_row(
        &mut self,
        response: &egui::Response,
        label: &Label,
        kind: Kind,
        labels: &Labels,
        filter: &mut Filter,
    ) -> Option<Command> {
        let mut command = None;
        if let Some(dropped) = response.dnd_release_payload::<Dragged>() {
            command = Some(match kind {
                Kind::Category => Command::SetCategory(dropped.0.clone(), Some(label.id)),
                Kind::Tag => Command::AddTag(dropped.0.clone(), label.name.clone()),
            });
        }
        if response.clicked() {
            match kind {
                Kind::Category => {
                    let this = Some(CategoryFilter::Only(label.id));
                    filter.category = if filter.category == this { None } else { this };
                }
                Kind::Tag => {
                    filter.tag = if filter.tag == Some(label.id) {
                        None
                    } else {
                        Some(label.id)
                    };
                }
            }
        }
        response.context_menu(|ui| {
            if ui.button("Rename…").clicked() {
                self.ask_rename(label, kind);
                ui.close();
            }
            ui.label("Colour");
            ui.horizontal(|ui| {
                for color in PALETTE {
                    let (rect, r) =
                        ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
                    paint_dot(
                        ui.painter(),
                        rect.center(),
                        if r.hovered() { 8.0 } else { 7.0 },
                        color,
                    );
                    if color == label.color {
                        ui.painter().circle_stroke(
                            rect.center(),
                            9.0,
                            ui.visuals().widgets.active.fg_stroke,
                        );
                    }
                    if r.clicked() {
                        command = Some(Command::Label(LabelAction::Recolor(kind, label.id, color)));
                        ui.close();
                    }
                }
            });
            let others: Vec<&Label> = labels
                .list(kind)
                .iter()
                .filter(|o| o.id != label.id)
                .collect();
            ui.add_enabled_ui(!others.is_empty(), |ui| {
                ui.menu_button("Merge into", |ui| {
                    for other in others {
                        if ui.button(&other.name).clicked() {
                            command =
                                Some(Command::Label(LabelAction::Merge(kind, label.id, other.id)));
                            ui.close();
                        }
                    }
                });
            });
            ui.separator();
            if ui.button("Delete…").clicked() {
                command = Some(Command::Label(LabelAction::AskDelete(kind, label.id)));
                ui.close();
            }
        });
        command
    }

    /// The open dialog, if any.
    pub fn dialogs(
        &mut self,
        ctx: &egui::Context,
        labels: &Labels,
        library: &Library,
    ) -> Option<Command> {
        if self.name.is_some() {
            return self.name_dialog(ctx);
        }
        if self.delete.is_some() {
            return self.delete_dialog(ctx, labels);
        }
        if self.tags.is_some() {
            return self.tag_dialog(ctx, labels, library);
        }
        if self.rules.is_some() {
            return self.rules_dialog(ctx, labels, library);
        }
        None
    }

    fn name_dialog(&mut self, ctx: &egui::Context) -> Option<Command> {
        let d = self.name.as_mut()?;
        let mut command = None;
        let mut cancelled = false;
        let modal = egui::Modal::new(egui::Id::unique("label-name")).show(ctx, |ui| {
            ui.set_width(320.0);
            let noun = d.kind.noun();
            ui.heading(match (d.renaming, d.assign.len()) {
                (Some(_), _) => format!("Rename {noun}"),
                (None, 0) => format!("New {noun}"),
                (None, 1) => format!("New {noun} for 1 screenshot"),
                (None, n) => format!("New {noun} for {n} screenshots"),
            });
            ui.add_space(6.0);
            let response = ui.add(
                egui::TextEdit::singleline(&mut d.text)
                    .hint_text(format!("{} name", title(d.kind)))
                    .desired_width(f32::INFINITY),
            );
            if std::mem::take(&mut d.fresh) {
                response.request_focus();
            }
            if response.changed() {
                d.error = None;
            }
            if let Some(e) = &d.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            ui.add_space(8.0);
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                let label = if d.renaming.is_some() {
                    "Rename"
                } else {
                    "Create"
                };
                if ui.button(label).clicked() || enter {
                    command = Some(Command::Label(match d.renaming {
                        Some(id) => LabelAction::Rename(d.kind, id, d.text.clone()),
                        None => LabelAction::Create {
                            kind: d.kind,
                            name: d.text.clone(),
                            assign: d.assign.clone(),
                        },
                    }));
                }
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
            });
        });
        if modal.should_close() || cancelled {
            self.name = None;
        }
        command
    }

    fn delete_dialog(&mut self, ctx: &egui::Context, labels: &Labels) -> Option<Command> {
        let (kind, id) = self.delete?;
        let Some(label) = labels.get(kind, id) else {
            self.delete = None;
            return None;
        };
        let mut command = None;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("label-delete")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            ui.heading(format!("Delete the {} \"{}\"?", kind.noun(), label.name));
            ui.add_space(4.0);
            ui.label(match (kind, label.count) {
                (Kind::Category, 0) => "No screenshots are in it.".to_owned(),
                (Kind::Category, n) => format!(
                    "{} will be in no category. The screenshots themselves are kept.",
                    count(n)
                ),
                (Kind::Tag, 0) => "No screenshots have it.".to_owned(),
                (Kind::Tag, n) => format!(
                    "It comes off {}. The screenshots themselves are kept.",
                    count(n).to_lowercase()
                ),
            });
            if kind == Kind::Category && labels.rules.iter().any(|r| r.category == id) {
                ui.label("Its rules are deleted too.");
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() {
                    command = Some(Command::Label(LabelAction::Delete(kind, id)));
                    close = true;
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });
        if modal.should_close() || close {
            self.delete = None;
        }
        command
    }

    fn tag_dialog(
        &mut self,
        ctx: &egui::Context,
        labels: &Labels,
        library: &Library,
    ) -> Option<Command> {
        let d = self.tags.as_mut()?;
        if d.generation != labels.generation {
            d.generation = labels.generation;
            let mut counts: HashMap<i64, usize> = HashMap::new();
            match library.tags_of(&d.ids) {
                Ok(tags) => {
                    for t in tags.values().flatten() {
                        *counts.entry(*t).or_default() += 1;
                    }
                }
                Err(e) => tracing::warn!(error = %e, "could not read tags"),
            }
            d.present = labels
                .tags
                .iter()
                .filter_map(|t| counts.get(&t.id).map(|n| (t.id, *n)))
                .collect();
        }
        let n = d.ids.len();
        let mut command = None;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("tag-editor")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading(if n == 1 {
                "Tags".to_owned()
            } else {
                format!("Tags of {n} screenshots")
            });
            ui.add_space(6.0);
            if d.present.is_empty() {
                ui.weak(if n == 1 {
                    "No tags yet."
                } else {
                    "None of them has a tag yet."
                });
            }
            ui.horizontal_wrapped(|ui| {
                for (id, k) in &d.present {
                    let Some(tag) = labels.get(Kind::Tag, *id) else {
                        continue;
                    };
                    let note = (n > 1).then(|| {
                        if *k == n {
                            "all".to_owned()
                        } else {
                            format!("{k} of {n}")
                        }
                    });
                    if chip(ui, tag, note.as_deref(), true) {
                        command = Some(Command::RemoveTag(d.ids.clone(), *id));
                    }
                }
            });
            ui.add_space(8.0);
            // Tags all of them have already aren't offered.
            let on_all: Vec<i64> = d
                .present
                .iter()
                .filter(|(_, k)| *k == n)
                .map(|(t, _)| *t)
                .collect();
            let id = egui::Id::unique("tag-editor-entry");
            if d.generation == labels.generation && !ui.memory(|m| m.focused().is_some()) {
                ui.memory_mut(|m| m.request_focus(id));
            }
            if let Some(name) = d.entry.show(ui, id, &labels.tags, &on_all) {
                command = Some(Command::AddTag(d.ids.clone(), name));
            }
            ui.add_space(8.0);
            if ui.button("Done").clicked() {
                close = true;
            }
        });
        if modal.should_close() || close {
            self.tags = None;
        }
        command
    }

    fn rules_dialog(
        &mut self,
        ctx: &egui::Context,
        labels: &Labels,
        library: &Library,
    ) -> Option<Command> {
        let d = self.rules.as_mut()?;
        if d.apps.is_empty() {
            d.apps = library.source_apps().unwrap_or_default();
        }
        let mut command = None;
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("category-rules")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("Rules");
            ui.label("New captures from an app go into a category. Screenshots already in the library stay where they are.");
            ui.add_space(8.0);
            if labels.rules.is_empty() {
                ui.weak("No rules yet.");
            }
            egui::Grid::new("rules-grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                for rule in &labels.rules {
                    ui.label(format!("From {}", rule.source_app));
                    let name = labels
                        .get(Kind::Category, rule.category)
                        .map_or("?", |c| c.name.as_str());
                    ui.label(format!("into {name}"));
                    if ui.small_button("Remove").clicked() {
                        command = Some(Command::Label(LabelAction::RemoveRule(rule.source_app.clone())));
                    }
                    ui.end_row();
                }
            });
            ui.add_space(8.0);
            ui.separator();
            if labels.categories.is_empty() {
                ui.weak("Make a category first, with + next to Categories.");
            } else {
                ui.horizontal(|ui| {
                    ui.label("From");
                    let apps = egui::ComboBox::from_id_salt("rule-app")
                        .width(140.0)
                        .selected_text(if d.app.is_empty() { "an app" } else { d.app.as_str() })
                        .show_ui(ui, |ui| {
                            above_dialog(ui);
                            for app in &d.apps {
                                ui.selectable_value(&mut d.app, app.clone(), app);
                            }
                        });
                    apps.response.on_hover_text("Apps you have taken screenshots of");
                    ui.label("into");
                    let selected = d
                        .category
                        .and_then(|c| labels.get(Kind::Category, c))
                        .map_or("a category", |c| c.name.as_str());
                    egui::ComboBox::from_id_salt("rule-category")
                        .width(120.0)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            above_dialog(ui);
                            for c in &labels.categories {
                                ui.selectable_value(&mut d.category, Some(c.id), &c.name);
                            }
                        });
                    let ready = !d.app.trim().is_empty() && d.category.is_some();
                    if ui.add_enabled(ready, egui::Button::new("Add")).clicked()
                        && let Some(c) = d.category
                    {
                        command = Some(Command::Label(LabelAction::SetRule(d.app.trim().to_owned(), c)));
                        d.app.clear();
                    }
                });
                ui.horizontal(|ui| {
                    ui.weak("Or type an app's name:");
                    ui.add(egui::TextEdit::singleline(&mut d.app).desired_width(140.0));
                });
            }
            ui.add_space(8.0);
            if ui.button("Done").clicked() {
                close = true;
            }
        });
        if modal.should_close() || close {
            self.rules = None;
        }
        command
    }
}

/// "1 screenshot", "3 screenshots".
fn count(n: u64) -> String {
    if n == 1 {
        "1 screenshot".to_owned()
    } else {
        format!("{n} screenshots")
    }
}

/// A sidebar section's heading, with a + button; returns whether it was
/// clicked.
fn section(ui: &mut egui::Ui, heading: &str, add: &str) -> bool {
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        ui.strong(heading);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let button = ui.add(egui::Button::new(icon(Icon::Plus)).small());
            icons::name(&button, add);
            button.on_hover_text(add).clicked()
        })
        .inner
    })
    .inner
}

/// One row of the sidebar: a dot, a name and a count, highlighted when
/// `on`, and when screenshots are dragged over it.
fn row(ui: &mut egui::Ui, color: Option<Rgb>, name: &str, n: u64, on: bool) -> egui::Response {
    let width = ui.available_width();
    // Not focusable: it is clicked, not typed into.
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, ROW), egui::Sense::CLICK);
    let visuals = ui.visuals();
    let painter = ui.painter();
    let dropping = response.dnd_hover_payload::<Dragged>().is_some();
    if dropping {
        painter.rect(
            rect,
            4.0,
            visuals.selection.bg_fill.gamma_multiply(0.6),
            visuals.selection.stroke,
            egui::StrokeKind::Inside,
        );
    } else if on {
        painter.rect_filled(rect, 4.0, visuals.selection.bg_fill);
    } else if response.hovered() {
        painter.rect_filled(rect, 4.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let text_color = if on {
        visuals.selection.stroke.color
    } else {
        visuals.text_color()
    };
    let mut x = rect.left() + 8.0;
    if let Some(c) = color {
        paint_dot(painter, egui::pos2(x + 4.0, rect.center().y), 5.0, c);
        x += 16.0;
    }
    let count = painter.text(
        egui::pos2(rect.right() - 8.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        n.to_string(),
        egui::FontId::proportional(12.0),
        if on {
            text_color
        } else {
            visuals.weak_text_color()
        },
    );
    // Long names are cut short of the count.
    let galley = painter.layout(
        name.to_owned(),
        egui::FontId::proportional(14.0),
        text_color,
        (count.left() - 6.0 - x).max(0.0),
    );
    let galley = if galley.rows.len() > 1 {
        let mut job = egui::text::LayoutJob::simple_singleline(
            name.to_owned(),
            egui::FontId::proportional(14.0),
            text_color,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width((count.left() - 6.0 - x).max(0.0));
        painter.layout_job(job)
    } else {
        galley
    };
    painter.galley(
        egui::pos2(x, rect.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(id: i64, name: &str) -> Label {
        Label {
            id,
            uid: id.to_string(),
            name: name.to_owned(),
            color: PALETTE[0],
            count: 0,
        }
    }

    fn names(found: Vec<&Label>) -> Vec<&str> {
        found.into_iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn suggestions_put_prefixes_first() {
        let tags = [
            tag(1, "Debug"),
            tag(2, "bug"),
            tag(3, "bugfix"),
            tag(4, "ui"),
        ];
        assert_eq!(
            names(suggestions(" BU", &tags, &[])),
            ["bug", "bugfix", "Debug"]
        );
        assert_eq!(names(suggestions("bug", &tags, &[2])), ["bugfix", "Debug"]);
        assert!(suggestions("  ", &tags, &[]).is_empty());
    }

    #[test]
    fn filters_follow_merges_and_forget_deletes() {
        let mut f = Filter {
            category: Some(CategoryFilter::Only(3)),
            tag: Some(7),
        };
        f.replace(Kind::Category, 3, Some(4));
        assert_eq!(f.category, Some(CategoryFilter::Only(4)));
        f.replace(Kind::Tag, 8, None);
        assert_eq!(f.tag, Some(7));
        f.replace(Kind::Tag, 7, None);
        assert_eq!(f.tag, None);
    }
}
