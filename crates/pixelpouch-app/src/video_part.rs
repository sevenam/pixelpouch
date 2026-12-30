//! Choosing a part of a video: when it starts and ends, with a picture of
//! each.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use eframe::egui;
use pixelpouch_library::{Screenshot, thumbs};

/// The shortest part that can be chosen, in seconds.
const SHORTEST: f64 = 0.1;
/// Times are shown in tenths of a second, so less than this isn't seen.
const SEEN: f64 = 0.05;
/// The area for the picture of where the part starts or ends, in points.
const PREVIEW: egui::Vec2 = egui::vec2(240.0, 150.0);
/// The longest side of that picture, in pixels.
const PREVIEW_PIXELS: u32 = 480;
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
        .name("video-preview".into())
        .spawn(move || {
            let picture = pixelpouch_video::frame_at(&video, at)
                .and_then(|picture| thumbs::downscale(&picture, PREVIEW_PIXELS))
                .inspect_err(|e| tracing::debug!(error = %e, "no picture of a video"))
                .ok()
                .map(|picture| {
                    let size = [picture.width() as usize, picture.height() as usize];
                    let color = egui::ColorImage::from_rgba_unmultiplied(size, picture.as_raw());
                    ctx.load_texture("video-preview", color, egui::TextureOptions::LINEAR)
                });
            // The dialog may be closed by now.
            let _ = tx.send(picture);
            ctx.request_repaint();
        })
        .inspect_err(|e| tracing::warn!(error = %e, "could not read a video"))
        .ok()?;
    Some(rx)
}

/// The part of a video that is chosen, all of it at first.
pub struct Part {
    /// How long the video is, in seconds.
    length: f64,
    /// When the part starts and ends, in seconds.
    range: (f64, f64),
    edges: [Edge; 2],
}

impl std::fmt::Debug for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Part")
            .field("length", &self.length)
            .field("range", &self.range)
            .finish_non_exhaustive()
    }
}

/// How wide [`Part::show`] is.
pub fn width(ui: &egui::Ui) -> f32 {
    2.0 * PREVIEW.x + ui.spacing().item_spacing.x
}

fn seconds(s: f64) -> Duration {
    Duration::try_from_secs_f64(s).unwrap_or_default()
}

impl Part {
    /// `None` if the video's file doesn't say how long it is.
    pub fn of(video: &Screenshot) -> Option<Self> {
        let length = video.duration?.as_secs_f64();
        (length > 0.0).then(|| Self {
            length,
            range: (0.0, length),
            edges: [Edge::new(), Edge::new()],
        })
    }

    pub fn range(&self) -> (Duration, Duration) {
        (seconds(self.range.0), seconds(self.range.1))
    }

    /// Whether it is all of the video, but for what can't be seen.
    pub fn is_all(&self) -> bool {
        let (start, end) = self.range;
        start < SEEN && self.length - end < SEEN
    }

    /// Lets the user choose it. `rate` is how many pictures a second will be
    /// shown.
    pub fn show(&mut self, ui: &mut egui::Ui, video: &Path, rate: u32) {
        let length = self.length;
        let (start, end) = self.range;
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
                    edge.show(ui, video, seconds(shown));
                    let mut value = value;
                    ui.horizontal(|ui| {
                        let label = ui.label(name);
                        ui.spacing_mut().slider_width = PREVIEW.x - 86.0;
                        // The whole length, so that both are at the same scale.
                        let slider = egui::Slider::new(&mut value, 0.0..=length)
                            .custom_formatter(|n, _| time(n))
                            .custom_parser(parse_time)
                            // Or what is typed is limited before it is complete.
                            .update_while_editing(false);
                        ui.add(slider).labelled_by(label.id);
                    });
                    *chosen = value.clamp(*range.start(), range.end().max(*range.start()));
                });
            }
        });
        self.range = (chosen[0], chosen[1]);
    }
}

/// Seconds as `1:02.3`.
pub fn time(seconds: f64) -> String {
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
}
