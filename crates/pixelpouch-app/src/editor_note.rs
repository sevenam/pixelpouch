//! The note about the screenshot in the editor: a box in the details panel
//! that saves by itself, like what is drawn on the screenshot.

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use pixelpouch_library::search::Field;
use pixelpouch_library::{Library, Search};

use crate::editor_page::{RETRY_AFTER, SAVE_AFTER};
use crate::library_search::highlighted_job;

/// The box grows with the note up to this height, and then scrolls.
const MAX_HEIGHT: f32 = 160.0;

/// A note that was read.
#[derive(Debug)]
struct Open {
    text: String,
    /// As it is in the library.
    saved: String,
    /// When it was last changed.
    since: Instant,
    /// Why it could not be saved, and when that was.
    failed: Option<(String, Instant)>,
    /// Where `text`, as it was then, matches the search, as it was then.
    marks: Option<(String, Search, Vec<Range<usize>>)>,
}

impl Open {
    fn new(text: String) -> Self {
        Self {
            saved: text.clone(),
            text,
            since: Instant::now(),
            failed: None,
            marks: None,
        }
    }

    fn is_unsaved(&self) -> bool {
        self.text != self.saved
    }

    /// Finds what `search` matches, unless that is known.
    fn mark(&mut self, search: &Search) {
        if self
            .marks
            .as_ref()
            .is_some_and(|(text, by, _)| *text == self.text && by == search)
        {
            return;
        }
        let found = search
            .highlight(&[(Field::Other, &self.text)])
            .inspect_err(|e| tracing::warn!(error = %e, "could not mark what matched"))
            .unwrap_or_default()
            .pop()
            .unwrap_or_default();
        self.marks = Some((self.text.clone(), search.clone(), found));
    }
}

/// The note, once it is read.
#[derive(Debug, Default)]
pub struct Note {
    /// Or why it could not be read; then it can't be changed, as that would
    /// replace it.
    state: Option<Result<Open, String>>,
}

impl Note {
    /// Reads the note about the screenshot with this id, if that wasn't done.
    pub fn load(&mut self, library: &Library, id: i64) {
        self.state.get_or_insert_with(|| {
            library
                .note(id)
                .map(|note| Open::new(note.unwrap_or_default()))
                .map_err(|e| {
                    tracing::warn!(error = %e, id, "could not read a note");
                    e.to_string()
                })
        });
    }

    /// Has it read again, as the library was changed or opened anew, or if it
    /// has unsaved changes, saves those soon.
    pub fn reload(&mut self) {
        match &mut self.state {
            Some(Ok(open)) if open.is_unsaved() => open.failed = None,
            state => *state = None,
        }
    }

    /// Why changes to it could not be saved, if there are any left to save.
    pub fn unsaved(&self) -> Option<&str> {
        match &self.state {
            Some(Ok(open)) if open.is_unsaved() => {
                Some(open.failed.as_ref().map_or("", |(error, _)| error))
            }
            _ => None,
        }
    }

    /// Saves changes if it is time to, or with `now` right away. Returns
    /// whether it saved any.
    pub fn save(
        &mut self,
        ctx: &egui::Context,
        library: Option<&mut Library>,
        id: i64,
        now: bool,
    ) -> bool {
        let Some(Ok(open)) = &mut self.state else {
            return false;
        };
        if !open.is_unsaved() {
            open.failed = None;
            return false;
        }
        let wait = if let Some((_, at)) = &open.failed {
            RETRY_AFTER.saturating_sub(at.elapsed())
        } else if now {
            Duration::ZERO
        } else {
            SAVE_AFTER.saturating_sub(open.since.elapsed())
        };
        if !wait.is_zero() {
            ctx.request_repaint_after(wait);
            return false;
        }
        let Some(library) = library else {
            // The app says so already, and saves it when it is back.
            return false;
        };
        match library.set_note(id, &open.text) {
            Ok(()) => {
                open.saved.clone_from(&open.text);
                open.failed = None;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, id, "could not save a note");
                open.failed = Some((e.to_string(), Instant::now()));
                ctx.request_repaint_after(RETRY_AFTER);
                false
            }
        }
    }

    /// Draws the box, for the screenshot with this id. What `search` matches
    /// is marked.
    pub fn show(&mut self, ui: &mut egui::Ui, id: i64, search: &Search) {
        let open = match &mut self.state {
            None => return,
            Some(Err(error)) => {
                ui.colored_label(ui.visuals().error_fg_color, "The note could not be read")
                    .on_hover_text(error.as_str());
                return;
            }
            Some(Ok(open)) => open,
        };
        open.mark(search);
        let Open {
            text, since, marks, ..
        } = open;
        let mut layout = |ui: &egui::Ui, buffer: &dyn egui::TextBuffer, width: f32| {
            let text = buffer.as_str();
            // While it is being changed, the marks are of what it was.
            let ranges = marks
                .as_ref()
                .filter(|(of, ..)| of == text)
                .map_or(&[][..], |(.., ranges)| ranges);
            let mut job = highlighted_job(ui, text, ranges);
            job.wrap.max_width = width;
            ui.fonts_mut(|f| f.layout_job(job)) as Arc<egui::Galley>
        };
        egui::ScrollArea::vertical()
            .id_salt("editor-note-scroll")
            .max_height(MAX_HEIGHT)
            .show(ui, |ui| {
                // Each has its own id, or Ctrl+Z could bring back the text of
                // another screenshot's note.
                let response = ui.add(
                    egui::TextEdit::multiline(text)
                        .id(egui::Id::unique(("editor-note", id)))
                        .hint_text("Add a note")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY)
                        .layouter(&mut layout),
                );
                if response.changed() {
                    *since = Instant::now();
                }
            });
        if let Some((error, _)) = &open.failed {
            ui.colored_label(ui.visuals().error_fg_color, "Not saved")
                .on_hover_text(format!("{error}. Trying again every few seconds."));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_saved_once_typing_stops_or_when_asked() {
        let dir = tempfile::tempdir().expect("dir");
        let mut library = Library::open(dir.path()).expect("open");
        let capture = pixelpouch_library::NewCapture {
            image: image::RgbaImage::new(2, 2),
            captured_at: std::time::SystemTime::now(),
            mode: pixelpouch_library::CaptureMode::Region,
            source_app: None,
            window_title: None,
        };
        let format = pixelpouch_core::settings::ImageFormat::Png;
        let id = library.save(&capture, format).expect("save").id;
        let ctx = egui::Context::default();

        let mut note = Note::default();
        note.load(&library, id);
        assert!(!note.save(&ctx, Some(&mut library), id, true), "no change");
        let Some(Ok(open)) = &mut note.state else {
            panic!("not read");
        };
        open.text = "mine".into();
        open.since = Instant::now();
        assert!(!note.save(&ctx, Some(&mut library), id, false), "too soon");
        assert_eq!(note.unsaved(), Some(""));

        // The library may be away or opened anew; the change stays.
        assert!(!note.save(&ctx, None, id, true));
        note.reload();
        note.load(&library, id);
        assert_eq!(note.unsaved(), Some(""));

        assert!(note.save(&ctx, Some(&mut library), id, true));
        assert_eq!(note.unsaved(), None);
        assert_eq!(library.note(id).expect("note").as_deref(), Some("mine"));
    }
}
