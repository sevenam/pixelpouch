//! The countdown before a delayed capture: a small window in a corner of the
//! screen with the seconds that are left.
//!
//! The delay is for getting the screen ready, often by opening a menu that
//! closes when another window gets the focus, so this one never asks for it.
//! It has to be gone before the capture.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Pos2, Vec2, ViewportBuilder, ViewportClass,
    ViewportId, X11WindowType, pos2, vec2,
};
use pixelpouch_capture::{CaptureBackend as _, MonitorInfo};

/// Also how `pixelpouch-cloak` finds the window.
const TITLE: &str = "PixelPouch countdown";
/// How large the window is, in points.
const SIZE: Vec2 = vec2(120.0, 96.0);
/// How far it is from the right and bottom of the screen, in points: clear of
/// the taskbar on Windows.
const MARGIN: Vec2 = vec2(24.0, 72.0);
/// Fixed colours, as it is over other apps rather than part of the window.
pub const BACKGROUND: Color32 = Color32::from_rgb(32, 34, 38);
pub const FRAME: Color32 = Color32::from_rgb(64, 156, 255);
pub const HINT: Color32 = Color32::from_gray(190);
/// How many frames are painted before the window is seen, see the same in
/// `region_overlay`.
const CLOAKED_FRAMES: u8 = if cfg!(windows) { 2 } else { 0 };

/// The countdown's window, which closes when it is no longer shown.
#[derive(Debug)]
pub struct Countdown {
    until: Instant,
    /// The top left corner of the window, in points before egui's own zoom.
    /// `None` leaves it to the system.
    pos: Option<Pos2>,
    cancelled: Arc<AtomicBool>,
    cloaked_frames: Arc<AtomicU8>,
    /// `None` if Windows refused; the window is then blank at first.
    #[cfg(windows)]
    _cloak: Option<pixelpouch_cloak::Cloak>,
}

impl Countdown {
    /// Counts down to `until`.
    pub fn new(until: Instant) -> Self {
        let monitors = pixelpouch_capture::default_backend()
            .monitors()
            .inspect_err(|e| tracing::warn!(error = %e, "could not place the countdown"))
            .unwrap_or_default();
        let monitor = monitors.iter().find(|m| m.is_primary).or(monitors.first());
        Self {
            until,
            pos: monitor.map(|m| corner(m, SIZE)),
            cancelled: Arc::default(),
            cloaked_frames: Arc::new(AtomicU8::new(CLOAKED_FRAMES)),
            #[cfg(windows)]
            _cloak: pixelpouch_cloak::Cloak::new([TITLE.to_owned()])
                .inspect_err(|e| tracing::warn!(error = %e, "could not cloak the countdown"))
                .ok(),
        }
    }

    /// Shows (or keeps showing) the window. Call it every frame of the main
    /// window. Returns whether the user cancelled.
    pub fn show(&self, ctx: &egui::Context) -> bool {
        let zoom = ctx.zoom_factor();
        let mut builder = ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size(SIZE / zoom)
            .with_decorations(false)
            .with_taskbar(false)
            .with_active(false)
            .with_always_on_top()
            // X11 window managers focus new windows, unless they have no say
            // in them.
            .with_window_type(X11WindowType::Notification)
            .with_override_redirect(true);
        if let Some(pos) = self.pos {
            builder = builder.with_position(pos / zoom);
        }
        let until = self.until;
        let cancelled = Arc::clone(&self.cancelled);
        let cloaked_frames = Arc::clone(&self.cloaked_frames);
        // Deferred, as the main window is hidden (see `region_overlay`).
        ctx.show_viewport_deferred(
            ViewportId::from_hash_of(TITLE),
            builder,
            move |ui, class| {
                if class == ViewportClass::EmbeddedWindow {
                    return;
                }
                let left = cloaked_frames.load(Ordering::Relaxed);
                if left > 0 {
                    cloaked_frames.store(left - 1, Ordering::Relaxed);
                    ui.ctx().request_repaint();
                } else {
                    #[cfg(windows)]
                    pixelpouch_cloak::reveal(TITLE);
                }
                if paint(ui, until) {
                    cancelled.store(true, Ordering::Relaxed);
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
            },
        );
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Where a window of this size goes on a monitor, in points before egui's own zoom.
pub fn corner(monitor: &MonitorInfo, size: Vec2) -> Pos2 {
    corners(monitor, size)[0]
}

/// The same for each corner of the monitor, the usual one first.
#[allow(clippy::cast_precision_loss)]
pub fn corners(monitor: &MonitorInfo, size: Vec2) -> [Pos2; 4] {
    // Desktop units are points on macOS and pixels elsewhere.
    let units = if cfg!(target_os = "macos") {
        1.0
    } else {
        monitor.scale_factor.max(1.0)
    };
    let b = monitor.bounds;
    let start = pos2(b.x as f32, b.y as f32) / units + MARGIN;
    let end = pos2(b.right() as f32, b.bottom() as f32) / units - MARGIN - size;
    [end, pos2(start.x, end.y), pos2(end.x, start.y), start]
}

/// The seconds to show when this much is left: 3 for all of the third last
/// second.
fn seconds(left: Duration) -> u64 {
    left.as_secs() + u64::from(left.subsec_nanos() > 0)
}

/// Paints the countdown; returns whether it was clicked, or closed by the
/// system.
fn paint(ui: &egui::Ui, until: Instant) -> bool {
    let left = until.saturating_duration_since(Instant::now());
    let seconds = seconds(left);
    let ctx = ui.ctx();
    let rect = ctx.content_rect();
    let scale = rect.height() / SIZE.y;
    let painter = ui.painter();
    painter.rect(
        rect,
        0.0,
        BACKGROUND,
        egui::Stroke::new(2.0, FRAME),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center() - vec2(0.0, 10.0 * scale),
        Align2::CENTER_CENTER,
        seconds.max(1),
        FontId::proportional(48.0 * scale),
        Color32::WHITE,
    );
    painter.text(
        rect.center_bottom() - vec2(0.0, 10.0 * scale),
        Align2::CENTER_BOTTOM,
        "Click to cancel",
        FontId::proportional(13.0 * scale),
        HINT,
    );
    ctx.set_cursor_icon(CursorIcon::PointingHand);
    if seconds > 0 {
        ctx.request_repaint_after(left.saturating_sub(Duration::from_secs(seconds - 1)));
    }
    ctx.input(|i| i.pointer.any_pressed() || i.viewport().close_requested())
}

#[cfg(test)]
mod tests {
    use pixelpouch_capture::{MonitorId, Rect};

    use super::*;

    #[test]
    fn counts_whole_seconds_down_to_one() {
        let shown = [3000, 2999, 2001, 2000, 1, 0].map(|ms| seconds(Duration::from_millis(ms)));
        assert_eq!(shown, [3, 3, 3, 2, 1, 0]);
    }

    #[test]
    fn is_in_the_bottom_right_corner() {
        let bounds = Rect::new(0, 0, 3000, 2000);
        let monitor = MonitorInfo {
            id: MonitorId(1),
            name: "one".to_owned(),
            bounds,
            pixel_size: bounds.size(),
            scale_factor: 2.0,
            is_primary: true,
        };
        let expected = if cfg!(target_os = "macos") {
            pos2(2856.0, 1832.0)
        } else {
            pos2(1356.0, 832.0)
        };
        assert_eq!(corner(&monitor, SIZE), expected);
    }
}
