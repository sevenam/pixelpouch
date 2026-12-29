//! Changing where the library is: asking what to do with the screenshots,
//! and moving them.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use pixelpouch_library::relocate::{self, MoveReport, Relocation};
use pixelpouch_library::{Library, Result, Task};

/// How often progress is shown anew.
const PROGRESS: Duration = Duration::from_millis(100);

/// The question what to do about a folder that was picked for the library.
#[derive(Debug)]
pub struct Prompt {
    picked: PathBuf,
    /// Where the screenshots would be moved to; `None` if there is a
    /// library in that folder already.
    target: Option<PathBuf>,
}

/// The answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Move the screenshots to this folder.
    Move(PathBuf),
    /// Use this folder and leave the screenshots where they are.
    Switch(PathBuf),
    Cancel,
}

impl Prompt {
    pub fn new(picked: PathBuf) -> Self {
        let target = (!relocate::is_library(&picked)).then(|| relocate::target_in(&picked));
        Self { picked, target }
    }

    /// Draws the dialog; `current` is the library in use, with `count`
    /// screenshots.
    pub fn show(&self, ctx: &egui::Context, current: &Path, count: &str) -> Option<Answer> {
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("library-location")).show(ctx, |ui| {
            ui.set_max_width(460.0);
            if let Some(target) = &self.target {
                ui.heading("Move the library?");
                ui.add_space(4.0);
                ui.label(format!("Move {count} to this folder:"));
                ui.monospace(target.display().to_string());
                ui.add_space(4.0);
                ui.weak(
                    "The originals are removed once everything is in the new folder. Until then \
                     you can cancel. Files that aren't screenshots stay where they are.",
                );
            } else {
                ui.heading("Switch to this library?");
                ui.add_space(4.0);
                ui.label("There is a library in this folder already:");
                ui.monospace(self.picked.display().to_string());
                ui.add_space(4.0);
                ui.weak(format!(
                    "PixelPouch will use it from now on. Your current screenshots stay in {}.",
                    current.display()
                ));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if let Some(target) = &self.target {
                    if ui.button("Move").clicked() {
                        answer = Some(Answer::Move(target.clone()));
                    }
                    if ui
                        .button("Switch without moving")
                        .on_hover_text(format!(
                            "Use {} as the library from now on, with any images and videos in it. Your \
                             current screenshots stay where they are.",
                            self.picked.display()
                        ))
                        .clicked()
                    {
                        answer = Some(Answer::Switch(self.picked.clone()));
                    }
                } else if ui.button("Switch").clicked() {
                    answer = Some(Answer::Switch(self.picked.clone()));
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
}

/// What the mover has to report.
#[derive(Debug)]
pub enum MoveNews {
    Progress,
    /// The copy is complete, and nothing uses it yet; or it failed.
    Copied(Result<Relocation>),
    /// The old library was removed.
    Finished(MoveReport),
}

#[derive(Debug, Default)]
struct Shared {
    cancel: AtomicBool,
    progress: Mutex<(usize, usize)>,
}

/// A library being moved in the background. Dropping it cancels the
/// copying, or waits for the old library to be removed.
#[derive(Debug)]
pub struct Mover {
    shared: Arc<Shared>,
    /// Still copying, so it can be cancelled.
    pub copying: bool,
    thread: Option<JoinHandle<()>>,
}

impl Mover {
    /// Starts copying the library at `from` to `to`.
    pub fn copy(
        from: PathBuf,
        to: PathBuf,
        on_news: impl Fn(MoveNews) + Send + 'static,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let on_thread = Arc::clone(&shared);
        Self::start(shared, true, move || {
            let last = std::cell::Cell::new(None::<Instant>);
            let progress = |done, total| {
                *on_thread
                    .progress
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = (done, total);
                if last.get().is_none_or(|t| t.elapsed() >= PROGRESS) {
                    last.set(Some(Instant::now()));
                    on_news(MoveNews::Progress);
                }
            };
            let task = Task {
                progress: &progress,
                cancelled: &|| on_thread.cancel.load(Ordering::Relaxed),
            };
            let copy = || relocate::copy(&Library::open_existing(from)?, &to, &task);
            on_news(MoveNews::Copied(copy()));
        })
    }

    /// Removes the old library, now that the new one is in use.
    pub fn finish(
        relocation: Relocation,
        on_news: impl Fn(MoveNews) + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::start(Arc::default(), false, move || {
            on_news(MoveNews::Finished(relocation.finish()));
        })
    }

    fn start(
        shared: Arc<Shared>,
        copying: bool,
        run: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let thread = std::thread::Builder::new()
            .name("library-mover".into())
            .spawn(run)?;
        Ok(Self {
            shared,
            copying,
            thread: Some(thread),
        })
    }

    /// Shows how far the copying is, over everything else, with a way out.
    pub fn show(&self, ctx: &egui::Context) {
        if !self.copying {
            return;
        }
        egui::Modal::new(egui::Id::unique("library-moving")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Moving the library…");
            ui.add_space(8.0);
            let (done, total) = *self
                .shared
                .progress
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            #[allow(clippy::cast_precision_loss)]
            let part = done as f32 / total.max(1) as f32;
            ui.add(egui::ProgressBar::new(part));
            ui.weak(format!("{done} of {total} screenshots"));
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
    }
}

impl Drop for Mover {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("the library mover panicked");
        }
    }
}
