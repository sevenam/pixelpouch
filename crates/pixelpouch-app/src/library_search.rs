//! The library's search box, with a menu of filters, a date-range picker,
//! and a chip for each filter in use.
//!
//! The text is all there is to a search: the menu, the picker and the
//! chips only write filters into it or take them out, so what is typed and
//! what is clicked can't disagree.

use std::ops::Range;

use eframe::egui;
use jiff::ToSpan as _;
use jiff::civil::Date;
use pixelpouch_library::search::{self, SearchFilter, Token, TokenKind};
use pixelpouch_library::{Kind, Library, Search};

use crate::icons::{self, Icon, icon};
use crate::library_grid;
use crate::library_labels::{self, Labels};

/// Side of a day in the date picker.
const DAY: f32 = 26.0;

/// The search box and what is in it. Not kept between sessions, so the
/// library never opens looking emptier than it is.
#[derive(Debug)]
pub struct SearchUi {
    text: String,
    /// `text`, read.
    search: Search,
    tokens: Vec<Token>,
    /// Sort by relevance while searching for words. Back on for each new
    /// search.
    pub by_relevance: bool,
    /// The month the date picker shows, by its first day.
    month: Option<Date>,
    /// A first day was picked; a click on a later one ends the range.
    picking_end: bool,
}

impl Default for SearchUi {
    fn default() -> Self {
        Self {
            text: String::new(),
            search: Search::default(),
            tokens: Vec::new(),
            by_relevance: true,
            month: None,
            picking_end: false,
        }
    }
}

/// `text` without the part at `span`, and without the gap it leaves.
fn without(text: &str, span: Range<usize>) -> String {
    let (before, after) = (text[..span.start].trim_end(), text[span.end..].trim_start());
    if before.is_empty() || after.is_empty() {
        format!("{before}{after}")
    } else {
        format!("{before} {after}")
    }
}

/// `text` without the filters `remove` picks.
fn without_filters(text: &str, remove: impl Fn(&SearchFilter) -> bool) -> String {
    let mut text = text.to_owned();
    // From the end, so the spans before stay right.
    for token in search::tokens(&text).into_iter().rev() {
        if matches!(&token.kind, TokenKind::Filter(f) if remove(f)) {
            text = without(&text, token.span);
        }
    }
    text
}

/// `text` with `filter` after it, ready to type on.
fn with(text: &str, filter: &SearchFilter) -> String {
    let text = text.trim_end();
    let gap = if text.is_empty() { "" } else { " " };
    format!("{text}{gap}{} ", filter.to_text())
}

/// `text` searching only the days `from` to `to`, both included.
fn with_days(text: &str, days: Option<(Date, Date)>) -> String {
    let text = without_filters(text, |f| {
        matches!(f, SearchFilter::Before(_) | SearchFilter::After(_))
    });
    let Some((from, to)) = days else {
        return text;
    };
    let text = with(&text, &SearchFilter::After(from));
    match to.tomorrow() {
        Ok(end) => with(&text, &SearchFilter::Before(end)),
        Err(_) => text,
    }
}

/// The first and last day the filters allow, where they set one.
fn days(filters: &[SearchFilter]) -> (Option<Date>, Option<Date>) {
    let from = filters.iter().filter_map(|f| match f {
        SearchFilter::After(d) => Some(*d),
        _ => None,
    });
    let to = filters.iter().filter_map(|f| match f {
        SearchFilter::Before(d) => d.yesterday().ok(),
        _ => None,
    });
    (from.max(), to.min())
}

fn long_date(date: Date) -> String {
    date.strftime("%-d %B %Y").to_string()
}

impl SearchUi {
    /// What to look for.
    pub fn search(&self) -> &Search {
        &self.search
    }

    /// Whether there are words to rank screenshots by.
    pub fn has_words(&self) -> bool {
        !self.search.words.is_empty()
    }

    fn set_text(&mut self, text: String) {
        self.text = text;
        self.read();
    }

    fn read(&mut self) {
        self.search = Search::parse(&self.text);
        self.tokens = search::tokens(&self.text);
        if !self.has_words() {
            self.by_relevance = true;
        }
    }

    /// Adds a filter, or takes it out if it is there.
    fn toggle(&mut self, filter: &SearchFilter) {
        self.set_text(if self.search.filters.contains(filter) {
            without_filters(&self.text, |f| f == filter)
        } else {
            with(&self.text, filter)
        });
    }

    /// Draws the search box, its menus and the chips. `keys` is whether it
    /// may take the keyboard (not while a dialog is open).
    pub fn show(&mut self, ui: &mut egui::Ui, labels: &Labels, library: &Library, keys: bool) {
        ui.horizontal(|ui| {
            ui.label(icon(Icon::Search));
            self.text_box(ui, keys);
            if !self.text.is_empty() && ui.button("Clear").clicked() {
                self.set_text(String::new());
            }
            ui.menu_button((icon(Icon::Funnel), "Filter"), |ui| {
                self.filter_menu(ui, labels, library);
            });
            // Picking a range takes several clicks.
            let stay = egui::containers::menu::MenuConfig::new()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
            let dates = egui::containers::menu::MenuButton::new((icon(Icon::Calendar), "Dates"))
                .config(stay)
                .ui(ui, |ui| self.date_picker(ui));
            if dates.1.is_none() {
                self.month = None;
                self.picking_end = false;
            }
        });
        self.chips(ui, labels);
        ui.add_space(2.0);
    }

    fn text_box(&mut self, ui: &mut egui::Ui, keys: bool) {
        use egui::{Key, Modifiers};
        let id = egui::Id::unique("library-search");
        if keys && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        // Down goes on to the results, where the grid takes the key.
        if ui.memory(|m| m.has_focus(id)) && ui.input(|i| i.key_pressed(Key::ArrowDown)) {
            ui.memory_mut(|m| m.surrender_focus(id));
        }
        let response = ui
            .add(
                egui::TextEdit::singleline(&mut self.text)
                    .id(id)
                    .hint_text("Search (Ctrl+F)")
                    .desired_width((ui.available_width() - 200.0).clamp(120.0, 420.0)),
            )
            .on_hover_text(
                "Finds words in tags, categories, apps, window titles and file names.\n\
                 \"In quotes\" finds a phrase.\n\
                 Filters: app:firefox  tag:\"to do\"  category:work  is:favourite  is:edited\n\
                 after:2026-11-01  before:2026-12",
            );
        if response.changed() {
            self.read();
        }
        if response.lost_focus() {
            // The key that left the box isn't for the grid too.
            ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.set_text(String::new());
            }
        }
    }

    fn filter_menu(&mut self, ui: &mut egui::Ui, labels: &Labels, library: &Library) {
        for (filter, name) in [
            (SearchFilter::Favourite, "Favourites"),
            (SearchFilter::Edited, "Edited"),
        ] {
            let mut on = self.search.filters.contains(&filter);
            if ui.checkbox(&mut on, name).clicked() {
                self.toggle(&filter);
                ui.close();
            }
        }
        ui.separator();
        ui.menu_button((icon(Icon::AppWindow), "App"), |ui| {
            let apps = library.source_apps().unwrap_or_else(|e| {
                tracing::warn!(error = %e, "could not list the apps");
                Vec::new()
            });
            self.values(ui, &apps, SearchFilter::App);
        });
        let names = |kind| -> Vec<String> {
            let labels = labels.list(kind).iter();
            labels.map(|l| l.name.clone()).collect()
        };
        ui.menu_button((icon(Icon::Folder), "Category"), |ui| {
            self.values(ui, &names(Kind::Category), SearchFilter::Category);
        });
        ui.menu_button((icon(Icon::Tag), "Tag"), |ui| {
            self.values(ui, &names(Kind::Tag), SearchFilter::Tag);
        });
    }

    /// A menu of the values a filter can have.
    fn values(&mut self, ui: &mut egui::Ui, values: &[String], make: fn(String) -> SearchFilter) {
        if values.is_empty() {
            ui.weak("None yet");
        }
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                for value in values {
                    let filter = make(value.clone());
                    let mut on = self.search.filters.contains(&filter);
                    if ui.checkbox(&mut on, value).clicked() {
                        self.toggle(&filter);
                        ui.close();
                    }
                }
            });
    }

    /// A calendar month to pick a day in, or a first and a last one, and
    /// some ranges that are often wanted.
    fn date_picker(&mut self, ui: &mut egui::Ui) {
        let today = library_grid::today();
        let (from, to) = days(&self.search.filters);
        let month = *self
            .month
            .get_or_insert_with(|| to.or(from).unwrap_or(today).first_of_month());
        let mut picked = None;
        ui.horizontal(|ui| {
            let ago = |days: i64| today.checked_sub(days.days()).unwrap_or(today);
            for (name, first) in [
                ("Today", today),
                ("Last 7 days", ago(6)),
                ("This month", today.first_of_month()),
                ("This year", today.first_of_year()),
            ] {
                if ui.small_button(name).clicked() {
                    picked = Some(Some((first, today)));
                }
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            let before = ui.button(icon(Icon::ChevronLeft));
            icons::name(&before, "Month before");
            if before.on_hover_text("Month before").clicked() {
                self.month = month.checked_sub(1.month()).ok();
            }
            ui.add_sized(
                [DAY * 7.0 - 40.0, 20.0],
                egui::Label::new(egui::RichText::new(month.strftime("%B %Y").to_string()).strong()),
            );
            let after = ui.button(icon(Icon::ChevronRight));
            icons::name(&after, "Month after");
            if after.on_hover_text("Month after").clicked() {
                self.month = month.checked_add(1.month()).ok();
            }
        });
        if let Some(day) = month_ui(ui, month, today, (from, to)) {
            // The first click picks a day, and a later day after it makes
            // it a range.
            let start = from.filter(|f| self.picking_end && *f <= day);
            picked = Some(Some((start.unwrap_or(day), day)));
            self.picking_end = start.is_none();
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.weak(match (from, to) {
                _ if self.picking_end => "Pick a last day to make it a range".to_owned(),
                (Some(a), Some(b)) if a == b => long_date(a),
                (Some(a), Some(b)) => format!("{} – {}", long_date(a), long_date(b)),
                (Some(a), None) => format!("From {}", long_date(a)),
                (None, Some(b)) => format!("Until {}", long_date(b)),
                (None, None) => "Pick a day, or a first and a last one".to_owned(),
            });
            if (from.is_some() || to.is_some()) && ui.small_button("Any time").clicked() {
                picked = Some(None);
                self.picking_end = false;
            }
        });
        if let Some(range) = picked {
            self.set_text(with_days(&self.text, range));
        }
    }

    /// The filters in use, each with a × to take it out.
    fn chips(&mut self, ui: &mut egui::Ui, labels: &Labels) {
        let mut remove = None;
        if self
            .tokens
            .iter()
            .any(|t| !matches!(t.kind, TokenKind::Word(_)))
        {
            ui.horizontal_wrapped(|ui| {
                for token in &self.tokens {
                    let filter = match &token.kind {
                        TokenKind::Word(_) => continue,
                        TokenKind::Invalid(expected) => {
                            ui.weak(format!(
                                "{} needs {expected}",
                                &self.text[token.span.clone()]
                            ));
                            continue;
                        }
                        TokenKind::Filter(f) => f,
                    };
                    let color = |kind, name: &str| {
                        labels
                            .list(kind)
                            .iter()
                            .find(|l| l.name.eq_ignore_ascii_case(name))
                            .map(|l| library_labels::color32(l.color))
                    };
                    let (text, color) = match filter {
                        SearchFilter::App(v) => (format!("App: {v}"), None),
                        SearchFilter::Tag(v) => (format!("Tag: {v}"), color(Kind::Tag, v)),
                        SearchFilter::Category(v) => {
                            (format!("Category: {v}"), color(Kind::Category, v))
                        }
                        SearchFilter::Favourite => {
                            ("Favourites".to_owned(), Some(library_grid::STAR_COLOR))
                        }
                        SearchFilter::Edited => ("Edited".to_owned(), None),
                        SearchFilter::Before(d) => (format!("Before {}", long_date(*d)), None),
                        SearchFilter::After(d) => (format!("From {}", long_date(*d)), None),
                    };
                    let color =
                        color.unwrap_or(ui.visuals().widgets.noninteractive.fg_stroke.color);
                    if library_labels::color_chip(ui, &text, text.as_str(), color, None, true) {
                        remove = Some(token.span.clone());
                    }
                }
            });
        }
        if let Some(span) = remove {
            self.set_text(without(&self.text, span));
        }
    }
}

/// The days of a month in weeks from Monday, with the days between `range`
/// marked; returns the one clicked.
fn month_ui(
    ui: &mut egui::Ui,
    month: Date,
    today: Date,
    (from, to): (Option<Date>, Option<Date>),
) -> Option<Date> {
    let mut clicked = None;
    egui::Grid::new("date-picker")
        .spacing([0.0, 2.0])
        .min_col_width(DAY)
        .show(ui, |ui| {
            for name in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
                ui.vertical_centered(|ui| ui.weak(name));
            }
            ui.end_row();
            let blank = month.weekday().to_monday_zero_offset();
            for _ in 0..blank {
                ui.label("");
            }
            for n in 1..=month.days_in_month() {
                let Ok(day) = Date::new(month.year(), month.month(), n) else {
                    break;
                };
                let marked = (from.is_some() || to.is_some())
                    && from.is_none_or(|f| f <= day)
                    && to.is_none_or(|t| day <= t);
                let mut text = egui::RichText::new(n.to_string());
                if day == today {
                    text = text.strong().underline();
                }
                let button = egui::Button::selectable(marked, text)
                    .min_size(egui::vec2(DAY, 22.0))
                    .corner_radius(0.0);
                if ui.add(button).clicked() {
                    clicked = Some(day);
                }
                if (blank + n) % 7 == 0 {
                    ui.end_row();
                }
            }
        });
    clicked
}

/// `text` with the parts at `ranges` marked as matching the search.
pub fn highlighted(ui: &egui::Ui, text: &str, ranges: &[Range<usize>]) -> egui::WidgetText {
    if ranges.is_empty() {
        return text.into();
    }
    highlighted_job(ui, text, ranges).into()
}

/// [`highlighted`], for a text that is laid out by the caller.
pub fn highlighted_job(
    ui: &egui::Ui,
    text: &str,
    ranges: &[Range<usize>],
) -> egui::text::LayoutJob {
    let visuals = ui.visuals();
    let plain = egui::TextFormat {
        font_id: egui::TextStyle::Body.resolve(ui.style()),
        color: visuals.text_color(),
        ..egui::TextFormat::default()
    };
    let marked = egui::TextFormat {
        color: visuals.selection.stroke.color,
        background: visuals.selection.bg_fill,
        ..plain.clone()
    };
    let mut job = egui::text::LayoutJob::default();
    let mut at = 0;
    for range in ranges {
        job.append(&text[at..range.start], 0.0, plain.clone());
        job.append(&text[range.clone()], 0.0, marked.clone());
        at = range.end;
    }
    job.append(&text[at..], 0.0, plain);
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(text: &str) -> Date {
        text.parse().expect("date")
    }

    fn typed(text: &str) -> SearchUi {
        let mut ui = SearchUi::default();
        ui.set_text(text.to_owned());
        ui
    }

    #[test]
    fn filters_toggle_in_the_text() {
        let mut ui = typed("crash");
        let tag = SearchFilter::Tag("to do".into());
        ui.toggle(&tag);
        assert_eq!(ui.text, "crash tag:\"to do\" ");
        ui.toggle(&SearchFilter::Favourite);
        assert_eq!(ui.text, "crash tag:\"to do\" is:favourite ");
        ui.toggle(&tag);
        assert_eq!(ui.text, "crash is:favourite ");
        assert_eq!(ui.search.filters, [SearchFilter::Favourite]);
        ui.toggle(&SearchFilter::Favourite);
        assert_eq!(ui.text, "crash");
    }

    #[test]
    fn a_date_range_replaces_the_one_before() {
        let text = with_days(
            "a after:2026-01-01 b before:2026-02",
            Some((date("2026-11-30"), date("2026-12-31"))),
        );
        assert_eq!(text, "a b after:2026-11-30 before:2027-01-01 ");
        assert_eq!(
            days(&Search::parse(&text).filters),
            (Some(date("2026-11-30")), Some(date("2026-12-31"))),
            "both days are included"
        );
        assert_eq!(with_days(&text, None), "a b");
        // The last day there is has none after it.
        let text = with_days("", Some((Date::MAX, Date::MAX)));
        assert_eq!(text, "after:9999-12-31 ");
    }

    #[test]
    fn relevance_is_back_for_the_next_search() {
        let mut ui = typed("crash");
        ui.by_relevance = false;
        ui.set_text("crash report".to_owned());
        assert!(!ui.by_relevance, "kept while searching");
        ui.set_text(String::new());
        assert!(ui.by_relevance);
    }
}
