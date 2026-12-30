//! Cutting off the start and the end of a video (#154): asking where, and
//! doing it. The result is a new video in the library.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui;
use pixelpouch_core::Error;
use pixelpouch_library::{Library, Screenshot};

use crate::events::{Event, EventSender};
use crate::share;
use crate::video_part::{self, Part, time};

/// How often progress is shown anew.
const PROGRESS: Duration = Duration::from_millis(100);
/// To show what is near the end, a tenth of a second before it. Any closer
/// there is no picture in some videos.
const RATE: u32 = 10;

/// What came of trimming a video: the new one, or `None` if it was cancelled.
pub type Trimmed = Result<Option<Screenshot>, String>;

/// Asks which part of a video to keep.
#[derive(Debug)]
pub struct Dialog {
    /// Its file.
    file: PathBuf,
    video: Screenshot,
    part: Part,
}

/// The answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Save,
    Cancel,
}

impl Dialog {
    /// `None` if the video's file doesn't say how long it is.
    pub fn new(file: PathBuf, video: Screenshot) -> Option<Self> {
        let part = Part::of(&video)?;
        Some(Self { file, video, part })
    }

    /// Draws the dialog.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<Answer> {
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("trim-video")).show(ctx, |ui| {
            ui.set_width(video_part::width(ui));
            ui.heading("Trim video");
            ui.add_space(4.0);
            self.part.show(ui, &self.file, RATE);
            ui.add_space(8.0);
            let (start, end) = self.part.range();
            let length = end.saturating_sub(start).as_secs_f64();
            ui.label(format!("The new video is {} long.", time(length)));
            ui.weak("It is saved in the library. The original stays as it is.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let save = egui::Button::new("Save as new video");
                if ui
                    .add_enabled(!self.part.is_all(), save)
                    .on_disabled_hover_text("Choose where it should start or end first.")
                    .clicked()
                {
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

    /// Starts to make the new video, for the library at `root`.
    pub fn save(self, sender: &EventSender, root: PathBuf) -> std::io::Result<Trimmer> {
        let sender = sender.clone();
        let shared = Arc::new(Shared::default());
        let on_thread = Arc::clone(&shared);
        let range = self.part.range();
        let thread = std::thread::Builder::new()
            .name("trim-video".into())
            .spawn(move || {
                let trimmed = trim(&self.file, &self.video, range, &root, &on_thread);
                sender.send(Event::Trimmed(Box::new(trimmed)));
            })?;
        Ok(Trimmer {
            shared,
            thread: Some(thread),
        })
    }
}

#[derive(Debug, Default)]
struct Shared {
    cancel: AtomicBool,
    /// How much is done, from 0 to 1; the bits of an `f32`.
    done: AtomicU32,
}

/// A video being trimmed in the background. Dropping it cancels that.
#[derive(Debug)]
pub struct Trimmer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Trimmer {
    /// Shows how far it is, over everything else, with a way out.
    pub fn show(&self, ctx: &egui::Context) {
        egui::Modal::new(egui::Id::unique("trimming-video")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Trimming the video…");
            ui.add_space(8.0);
            let done = f32::from_bits(self.shared.done.load(Ordering::Relaxed));
            ui.add(egui::ProgressBar::new(done).show_percentage());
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

impl Drop for Trimmer {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("trimming a video panicked");
        }
    }
}

fn trim(
    file: &Path,
    video: &Screenshot,
    (start, end): (Duration, Duration),
    root: &Path,
    shared: &Shared,
) -> Trimmed {
    let started = std::time::Instant::now();
    // Not in the library, which would show it before it is complete.
    let folder = share::cache_folder().map_err(|e| e.to_string())?;
    let to = folder
        .join("trimmed")
        .with_extension(pixelpouch_video::trimmed_extension(file));
    let result = pixelpouch_video::trim(file, start, end, &to, &mut |done| {
        shared.done.store(done.to_bits(), Ordering::Relaxed);
        !shared.cancel.load(Ordering::Relaxed)
    })
    .and_then(|()| Library::open_existing(root)?.save_trimmed(&to, video.id, start));
    let _ = std::fs::remove_dir_all(&folder);
    match result {
        Ok(saved) => {
            tracing::info!(
                length = ?saved.duration, bytes = saved.file_size,
                elapsed = ?started.elapsed(), "trimmed a video"
            );
            Ok(Some(saved))
        }
        Err(Error::Cancelled) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
