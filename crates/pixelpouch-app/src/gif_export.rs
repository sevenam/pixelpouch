//! Saving a video as a GIF (#155), for places that don't take videos: asking
//! which part of it, how large and how smooth, and doing it.

use std::fs;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui;
use pixelpouch_core::Error;
use pixelpouch_core::settings::GifOptions;
use pixelpouch_library::{Screenshot, thumbs};
use pixelpouch_video::{Cut, Progress};

use crate::events::{Event, EventSender};
use crate::share;

/// How often progress is shown anew.
const PROGRESS: Duration = Duration::from_millis(100);
/// The shortest part that can be chosen, in seconds.
const SHORTEST: f64 = 0.1;
/// The area for the picture of where the part starts or ends, in points.
const PREVIEW: egui::Vec2 = egui::vec2(240.0, 150.0);
/// The longest side of that picture, in pixels.
const PREVIEW_PIXELS: u32 = 480;
/// From how many pixels on, in all pictures together, to warn that the GIF
/// may become large. Without much going on that is about 2 MB, for example
/// 28 seconds of 800 × 450 at 10 pictures a second.
const MANY_PIXELS: u64 = 100_000_000;
/// How many pixels there are to a byte if everything moves all the time.
const PIXELS_PER_BYTE: u64 = 2;

/// What came of saving a GIF: where it is and how large, or `None` if it was
/// cancelled.
pub type Saved = Result<Option<(PathBuf, u64)>, String>;

/// The start or the end of the part, and what the video shows there.
struct Edge {
    /// The time it is for, once there is something to show or it failed.
    at: Option<Duration>,
    picture: Option<egui::TextureHandle>,
    loading: Option<mpsc::Receiver<Option<egui::TextureHandle>>>,
}

impl Edge {
    const fn new() -> Self {
        Self {
            at: None,
            picture: None,
            loading: None,
        }
    }

    /// Shows the picture at `at`, or the last one until that is there.
    fn show(&mut self, ui: &mut egui::Ui, video: &Path, at: Duration) {
        if let Some(loading) = &self.loading {
            match loading.try_recv() {
                Ok(picture) => {
                    self.picture = picture;
                    self.loading = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.loading = None,
            }
        }
        // One at a time, so while dragging it skips what it can't keep up with.
        if self.loading.is_none() && self.at != Some(at) {
            self.at = Some(at);
            self.loading = load(ui.ctx(), video.to_path_buf(), at);
        }
        let (rect, _) = ui.allocate_exact_size(PREVIEW, egui::Sense::empty());
        ui.painter()
            .rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
        if let Some(picture) = &self.picture {
            egui::Image::new(picture)
                .max_size(PREVIEW)
                .paint_at(ui, fitted(picture.size_vec2(), rect));
        } else if self.loading.is_none() {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "No picture",
                egui::TextStyle::Body.resolve(ui.style()),
                ui.visuals().weak_text_color(),
            );
        }
    }
}

/// Something of this size in the middle of `rect`, as large as fits.
fn fitted(size: egui::Vec2, rect: egui::Rect) -> egui::Rect {
    let scale = (rect.size() / size).min_elem();
    egui::Rect::from_center_size(rect.center(), size * scale)
}

fn load(
    ctx: &egui::Context,
    video: PathBuf,
    at: Duration,
) -> Option<mpsc::Receiver<Option<egui::TextureHandle>>> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::Builder::new()
        .name("gif-preview".into())
        .spawn(move || {
            let picture = pixelpouch_video::frame_at(&video, at)
                .and_then(|picture| thumbs::downscale(&picture, PREVIEW_PIXELS))
                .inspect_err(|e| tracing::debug!(error = %e, "no picture of a video"))
                .ok()
                .map(|picture| {
                    let size = [picture.width() as usize, picture.height() as usize];
                    let color = egui::ColorImage::from_rgba_unmultiplied(size, picture.as_raw());
                    ctx.load_texture("gif-preview", color, egui::TextureOptions::LINEAR)
                });
            // The dialog may be closed by now.
            let _ = tx.send(picture);
            ctx.request_repaint();
        })
        .inspect_err(|e| tracing::warn!(error = %e, "could not read a video"))
        .ok()?;
    Some(rx)
}

/// Asks what the GIF should be like.
pub struct Dialog {
    video: PathBuf,
    size: (u32, u32),
    /// How long the video is, in seconds; `None` if its file doesn't say.
    length: Option<f64>,
    /// The part of it, in seconds.
    part: (f64, f64),
    edges: [Edge; 2],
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
        let length = screenshot
            .duration
            .map(|d| d.as_secs_f64())
            .filter(|d| *d > 0.0);
        Self {
            video,
            size: (screenshot.width.max(1), screenshot.height.max(1)),
            length,
            part: (0.0, length.unwrap_or_default()),
            edges: [Edge::new(), Edge::new()],
        }
    }

    /// What was chosen.
    fn cut(&self, options: GifOptions) -> Cut {
        let (start, end) = self.part;
        let seconds = |s: f64| Duration::try_from_secs_f64(s).unwrap_or_default();
        Cut {
            start: seconds(start),
            end: self.length.map(|_| seconds(end)),
            rate: options.rate(),
            size: options.size(self.size),
        }
    }

    /// Draws the dialog.
    pub fn show(&mut self, ctx: &egui::Context, options: &mut GifOptions) -> Option<Answer> {
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("save-as-gif")).show(ctx, |ui| {
            ui.set_width(2.0 * PREVIEW.x + ui.spacing().item_spacing.x);
            ui.heading("Save as GIF");
            ui.add_space(4.0);
            if let Some(length) = self.length {
                self.part_ui(ui, length, options.rate());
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

    /// Lets the user choose a part of the video, which is so long.
    fn part_ui(&mut self, ui: &mut egui::Ui, length: f64, rate: u32) {
        let (start, end) = self.part;
        // A bit before the end, as nothing is shown at the end itself.
        let last = (end - 1.0 / f64::from(rate)).max(start);
        let shortest = SHORTEST.min(length);
        let [first_edge, last_edge] = &mut self.edges;
        let edges = [
            ("From", first_edge, start, start, 0.0..=end - shortest),
            ("To", last_edge, last, end, start + shortest..=length),
        ];
        let mut chosen = [start, end];
        ui.horizontal(|ui| {
            for ((name, edge, shown, value, range), chosen) in edges.into_iter().zip(&mut chosen) {
                ui.vertical(|ui| {
                    ui.set_width(PREVIEW.x);
                    let shown = Duration::try_from_secs_f64(shown).unwrap_or_default();
                    edge.show(ui, &self.video, shown);
                    let mut value = value;
                    ui.horizontal(|ui| {
                        let label = ui.label(name);
                        ui.spacing_mut().slider_width = PREVIEW.x - 86.0;
                        // The whole length, so that both are at the same scale.
                        let slider = egui::Slider::new(&mut value, 0.0..=length)
                            .custom_formatter(|n, _| time(n))
                            .custom_parser(parse_time);
                        ui.add(slider).labelled_by(label.id);
                    });
                    *chosen = value.clamp(*range.start(), range.end().max(*range.start()));
                });
            }
        });
        self.part = (chosen[0], chosen[1]);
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

/// Seconds as `1:02.3`.
fn time(seconds: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let tenths = (seconds.max(0.0) * 10.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// Reads [`time`], or just seconds.
fn parse_time(text: &str) -> Option<f64> {
    let mut seconds = 0.0;
    for part in text.trim().split(':') {
        let part: f64 = part.trim().replace(',', ".").parse().ok()?;
        if !part.is_finite() || part < 0.0 {
            return None;
        }
        seconds = seconds * 60.0 + part;
    }
    Some(seconds)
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
    fn times_are_read_as_they_are_written() {
        assert_eq!(time(0.0), "0:00.0");
        assert_eq!(time(62.34), "1:02.3");
        assert_eq!(time(59.96), "1:00.0");
        assert_eq!(parse_time("1:02.3"), Some(62.3));
        assert_eq!(parse_time(" 7,5 "), Some(7.5));
        assert_eq!(parse_time("1:00:01"), Some(3601.0));
        for junk in ["", "soon", "1:", "-3", "inf"] {
            assert_eq!(parse_time(junk), None, "{junk}");
        }
    }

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
