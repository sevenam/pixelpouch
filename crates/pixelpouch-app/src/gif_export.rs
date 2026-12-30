//! Saving a video as a GIF (#155), for places that don't take videos: asking
//! which part of it, how large and how smooth, and doing it.

use std::fs;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui;
use pixelpouch_core::Error;
use pixelpouch_core::settings::GifOptions;
use pixelpouch_library::Screenshot;
use pixelpouch_video::{Cut, Progress};

use crate::events::{Event, EventSender};
use crate::share;
use crate::video_part::{self, Part};

/// How often progress is shown anew.
const PROGRESS: Duration = Duration::from_millis(100);
/// From how many pixels on, in all pictures together, to warn that the GIF
/// may become large. Without much going on that is about 2 MB, for example
/// 28 seconds of 800 × 450 at 10 pictures a second.
const MANY_PIXELS: u64 = 100_000_000;
/// How many pixels there are to a byte if everything moves all the time.
const PIXELS_PER_BYTE: u64 = 2;

/// What came of saving a GIF: where it is and how large, or `None` if it was
/// cancelled.
pub type Saved = Result<Option<(PathBuf, u64)>, String>;

/// Asks what the GIF should be like.
pub struct Dialog {
    video: PathBuf,
    size: (u32, u32),
    /// `None` if its file doesn't say how long it is.
    part: Option<Part>,
}

impl std::fmt::Debug for Dialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dialog")
            .field("size", &self.size)
            .field("part", &self.part)
            .finish_non_exhaustive()
    }
}

/// The answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Save,
    Cancel,
}

impl Dialog {
    pub fn new(video: PathBuf, screenshot: &Screenshot) -> Self {
        Self {
            video,
            size: (screenshot.width.max(1), screenshot.height.max(1)),
            part: Part::of(screenshot),
        }
    }

    /// What was chosen.
    fn cut(&self, options: GifOptions) -> Cut {
        let part = self.part.as_ref().map(Part::range);
        Cut {
            start: part.map_or(Duration::ZERO, |(start, _)| start),
            end: part.map(|(_, end)| end),
            rate: options.rate(),
            size: options.size(self.size),
        }
    }

    /// Draws the dialog.
    pub fn show(&mut self, ctx: &egui::Context, options: &mut GifOptions) -> Option<Answer> {
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("save-as-gif")).show(ctx, |ui| {
            ui.set_width(video_part::width(ui));
            ui.heading("Save as GIF");
            ui.add_space(4.0);
            if let Some(part) = &mut self.part {
                part.show(ui, &self.video, options.rate());
                ui.add_space(8.0);
            }
            ui.horizontal(|ui| {
                ui.label("Size:");
                size_ui(ui, options, self.size);
                ui.add_space(12.0);
                ui.label("Pictures a second:");
                egui::ComboBox::from_id_salt("gif-rate")
                    .selected_text(options.rate().to_string())
                    .show_ui(ui, |ui| {
                        above_dialog(ui);
                        for rate in GifOptions::RATES {
                            ui.selectable_value(&mut options.rate, rate, rate.to_string());
                        }
                    })
                    .response
                    .on_hover_text("More make movements smoother and the file larger.");
            });
            ui.add_space(4.0);
            let cut = self.cut(*options);
            ui.weak(summary(&cut));
            if let Some(warning) = warning(&cut) {
                ui.colored_label(ui.visuals().warn_fg_color, warning);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Save…").clicked() {
                    answer = Some(Answer::Save);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(Answer::Cancel);
                }
            });
        });
        if modal.should_close() {
            answer.get_or_insert(Answer::Cancel);
        }
        answer
    }

    /// Asks where to save the GIF, and starts to. `None` if that was
    /// cancelled.
    pub fn save(&self, sender: &EventSender, options: GifOptions) -> Option<io::Result<Saver>> {
        let stem = self.video.file_stem().unwrap_or_default();
        let path = rfd::FileDialog::new()
            .set_title("Save as GIF")
            .set_file_name(format!("{}.gif", stem.to_string_lossy()))
            .add_filter("GIF", &["gif"])
            .save_file()?;
        let is_gif = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gif"));
        let path = if is_gif {
            path
        } else {
            share::with_extension(&path, "gif")
        };
        let sender = sender.clone();
        let saver = Saver::start(self.video.clone(), path, self.cut(options), move |saved| {
            sender.send(Event::GifSaved(saved));
        });
        Some(saver)
    }
}

/// Keeps an open list, whose `ui` this is, in front of the dialog it belongs
/// to. A click in the dialog moves that above lists that were open before.
pub fn above_dialog(ui: &egui::Ui) {
    ui.ctx().move_to_top(ui.layer_id());
}

fn size_ui(ui: &mut egui::Ui, options: &mut GifOptions, own: (u32, u32)) {
    let label = |(width, height)| format!("{width} × {height}");
    let chosen = options.size(own);
    egui::ComboBox::from_id_salt("gif-size")
        .selected_text(label(chosen))
        .show_ui(ui, |ui| {
            above_dialog(ui);
            let smaller = GifOptions::WIDTHS.into_iter().filter(|w| *w < own.0);
            for width in std::iter::once(0).chain(smaller) {
                let size = GifOptions { width, ..*options }.size(own);
                if ui.selectable_label(size == chosen, label(size)).clicked() {
                    options.width = width;
                }
            }
        });
}

fn summary(cut: &Cut) -> String {
    match (cut.end, cut.count()) {
        (Some(end), Some(count)) => {
            let seconds = end.saturating_sub(cut.start).as_secs_f64();
            let pictures = if count == 1 { "picture" } else { "pictures" };
            format!("{seconds:.1} seconds, {count} {pictures}")
        }
        _ => "The whole video, as its file doesn't say how long it is.".to_owned(),
    }
}

/// What to say if the GIF may become large.
fn warning(cut: &Cut) -> Option<String> {
    let make_smaller = "A shorter part, a smaller size or fewer pictures make it smaller.";
    let Some(count) = cut.count() else {
        return Some(format!("This may become a large file. {make_smaller}"));
    };
    let pixels = u64::from(cut.size.0) * u64::from(cut.size.1) * u64::from(count);
    (pixels > MANY_PIXELS).then(|| {
        format!(
            "This may become a large file: up to about {} if a lot moves, but much less if \
             little does. {make_smaller}",
            megabytes(pixels / PIXELS_PER_BYTE)
        )
    })
}

/// A file size, such as `3.4 MB` or `120 MB`.
pub fn megabytes(bytes: u64) -> String {
    if bytes < 9_950_000 {
        let tenths = bytes.div_ceil(100_000);
        format!("{}.{} MB", tenths / 10, tenths % 10)
    } else {
        format!("{} MB", (bytes + 500_000) / 1_000_000)
    }
}

#[derive(Debug, Default)]
struct Shared {
    cancel: AtomicBool,
    progress: Mutex<Progress>,
}

/// A GIF being made in the background. Dropping it cancels that.
#[derive(Debug)]
pub struct Saver {
    shared: Arc<Shared>,
    count: Option<u32>,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    fn start(
        video: PathBuf,
        to: PathBuf,
        cut: Cut,
        on_saved: impl FnOnce(Saved) + Send + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let on_thread = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("save-gif".into())
            .spawn(move || on_saved(save(&video, to, &cut, &on_thread)))?;
        Ok(Self {
            shared,
            count: cut.count(),
            thread: Some(thread),
        })
    }

    /// Shows how far it is, over everything else, with a way out.
    pub fn show(&self, ctx: &egui::Context) {
        egui::Modal::new(egui::Id::unique("saving-gif")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Saving the GIF…");
            ui.add_space(8.0);
            let progress = *self
                .shared
                .progress
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let size = megabytes(progress.bytes);
            if let Some(count) = self.count {
                #[allow(clippy::cast_precision_loss)]
                let part = progress.pictures as f32 / count.max(1) as f32;
                ui.add(egui::ProgressBar::new(part));
                ui.weak(format!(
                    "{} of {count} pictures, {size} so far",
                    progress.pictures.min(count)
                ));
            } else {
                ui.weak(format!("{} pictures, {size} so far", progress.pictures));
            }
            ui.add_space(8.0);
            let cancelled = self.shared.cancel.load(Ordering::Relaxed);
            let label = if cancelled { "Cancelling…" } else { "Cancel" };
            if ui
                .add_enabled(!cancelled, egui::Button::new(label))
                .clicked()
            {
                self.shared.cancel.store(true, Ordering::Relaxed);
            }
        });
        ctx.request_repaint_after(PROGRESS);
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("saving a GIF panicked");
        }
    }
}

fn save(video: &Path, to: PathBuf, cut: &Cut, shared: &Shared) -> Saved {
    let start = std::time::Instant::now();
    let mut cancelled = false;
    let written = share::write_with(&to, |part| {
        let file = BufWriter::new(fs::File::create(part)?);
        pixelpouch_video::save_gif(video, cut, file, &mut |progress| {
            *shared
                .progress
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = progress;
            !shared.cancel.load(Ordering::Relaxed)
        })
        .map_err(|e| match e {
            Error::Io(e) => e,
            Error::Cancelled => {
                cancelled = true;
                io::Error::from(io::ErrorKind::Interrupted)
            }
            e => io::Error::other(e.to_string()),
        })
    });
    match written {
        Ok(()) => {
            let bytes = fs::metadata(&to).map_or(0, |m| m.len());
            tracing::info!(
                size = ?cut.size, rate = cut.rate, pictures = cut.count(), bytes,
                elapsed = ?start.elapsed(), "saved a GIF"
            );
            Ok(Some((to, bytes)))
        }
        Err(_) if cancelled => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_easy_to_read() {
        assert_eq!(megabytes(0), "0.0 MB");
        assert_eq!(megabytes(1), "0.1 MB");
        assert_eq!(megabytes(3_400_000), "3.4 MB");
        assert_eq!(megabytes(120_300_000), "120 MB");
    }

    #[test]
    fn large_ones_get_a_warning() {
        let cut = |seconds: u64, size| Cut {
            start: Duration::from_secs(5),
            end: Some(Duration::from_secs(5 + seconds)),
            rate: 10,
            size,
        };
        assert_eq!(warning(&cut(10, (800, 450))), None);
        assert_eq!(summary(&cut(10, (800, 450))), "10.0 seconds, 100 pictures");
        let large = warning(&cut(60, (1280, 720))).expect("a warning");
        assert!(large.contains("276 MB"), "{large}");
        let mut unknown = cut(1, (100, 100));
        unknown.end = None;
        assert!(warning(&unknown).is_some());
    }

    #[test]
    fn a_failure_leaves_no_file() {
        let dir = tempfile::tempdir().expect("a folder");
        let video = dir.path().join("a.mp4");
        fs::write(&video, "no video").expect("write");
        let to = dir.path().join("out").join("a.gif");
        let cut = Cut {
            start: Duration::ZERO,
            end: None,
            rate: 10,
            size: (10, 10),
        };
        assert!(save(&video, to.clone(), &cut, &Shared::default()).is_err());
        let left = fs::read_dir(to.parent().expect("a folder")).expect("read");
        assert_eq!(left.count(), 0);
    }
}
