//! Remembers how large the main window is, for the next start.

use std::time::{Duration, Instant};

use eframe::egui;
use pixelpouch_core::settings::WindowSize;

/// The smallest the window can be, in points.
pub const MIN: egui::Vec2 = egui::vec2(480.0, 320.0);

/// How long the window keeps a size before it is remembered. Until then it may
/// still be dragged, or be on its way to being maximized.
const REMEMBER_AFTER: Duration = Duration::from_secs(1);

/// The size to open the window with, if it isn't maximized.
pub fn inner_size(size: WindowSize) -> egui::Vec2 {
    #[allow(clippy::cast_precision_loss)] // no window is that large
    let size = egui::vec2(size.width as f32, size.height as f32);
    size.max(MIN)
}

/// Whether the window can have this size on its monitor, which may be a smaller
/// one than last time.
pub fn fits(size: WindowSize, window: &egui::ViewportInfo) -> bool {
    let size = inner_size(size);
    window
        .monitor_size
        .is_none_or(|monitor| size.x <= monitor.x && size.y <= monitor.y)
}

/// The size of the window that `ctx` draws in, or `None` if it has none to
/// remember, as it is minimized or in full screen. A maximized window goes back
/// to the size it had `before`.
pub fn current(ctx: &egui::Context, before: WindowSize) -> Option<WindowSize> {
    let (maximized, minimized, fullscreen) = ctx.input(|i| {
        let window = i.viewport();
        (
            window.maximized == Some(true),
            window.minimized == Some(true),
            window.fullscreen == Some(true),
        )
    });
    // egui only tells what it was at the start there.
    #[cfg(target_os = "macos")]
    let (maximized, minimized) = {
        let _ = (maximized, minimized);
        let title = pixelpouch_core::APP_NAME;
        (
            crate::macos::is_zoomed(title),
            crate::macos::is_minimized(title),
        )
    };
    if minimized || fullscreen {
        return None;
    }
    if maximized {
        return Some(WindowSize {
            maximized,
            ..before
        });
    }
    // Windows are created without the zoom of the UI.
    let size = ctx.viewport_rect().size() * ctx.zoom_factor();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // checked
    (size.x >= 1.0 && size.y >= 1.0).then(|| WindowSize {
        width: size.x.round() as u32,
        height: size.y.round() as u32,
        maximized,
    })
}

/// Waits for the window to keep its size.
#[derive(Debug, Default)]
pub struct Watch {
    /// The size that isn't remembered yet, and since when it is that.
    new: Option<(WindowSize, Instant)>,
}

impl Watch {
    /// Takes note of the size the window has now, when `saved` is remembered.
    pub fn see(&mut self, size: WindowSize, saved: WindowSize) {
        if size == saved {
            self.new = None;
        } else if self.new.is_none_or(|(new, _)| new != size) {
            self.new = Some((size, Instant::now()));
        }
    }

    /// The size to remember, once it has been the same for a while, or `now`.
    pub fn settled(&mut self, now: bool) -> Option<WindowSize> {
        self.new
            .take_if(|(_, since)| now || since.elapsed() >= REMEMBER_AFTER)
            .map(|(size, _)| size)
    }

    /// When there may be a size to remember.
    pub fn wait(&self) -> Option<Duration> {
        self.new
            .map(|(_, since)| REMEMBER_AFTER.saturating_sub(since.elapsed()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: WindowSize = WindowSize {
        width: 900,
        height: 600,
        maximized: false,
    };

    /// What `current` says of a window like this.
    fn seen(size: egui::Vec2, window: egui::ViewportInfo) -> Option<WindowSize> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            viewports: std::iter::once((egui::ViewportId::ROOT, window)).collect(),
            ..egui::RawInput::default()
        };
        let mut seen = None;
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(input, |ui| seen = current(ui.ctx(), SAVED));
        output.textures_delta.clear();
        seen
    }

    // The state of the window comes from macOS itself there.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_maximized_window_keeps_the_size_it_goes_back_to() {
        let full = egui::vec2(1920.0, 1050.0);
        let window = egui::ViewportInfo {
            maximized: Some(true),
            ..egui::ViewportInfo::default()
        };
        let maximized = WindowSize {
            maximized: true,
            ..SAVED
        };
        assert_eq!(seen(full, window), Some(maximized));
    }

    #[test]
    fn only_a_normal_window_has_a_size_to_remember() {
        let size = egui::vec2(1000.4, 700.0);
        let normal = WindowSize {
            width: 1000,
            height: 700,
            maximized: false,
        };
        assert_eq!(seen(size, egui::ViewportInfo::default()), Some(normal));
        let fullscreen = egui::ViewportInfo {
            fullscreen: Some(true),
            ..egui::ViewportInfo::default()
        };
        assert_eq!(seen(size, fullscreen), None);
        #[cfg(not(target_os = "macos"))]
        {
            let minimized = egui::ViewportInfo {
                minimized: Some(true),
                ..egui::ViewportInfo::default()
            };
            assert_eq!(seen(size, minimized), None);
        }
    }

    #[test]
    fn a_size_is_remembered_once_it_stays() {
        let larger = WindowSize {
            width: 1000,
            ..SAVED
        };
        let mut watch = Watch::default();
        watch.see(SAVED, SAVED);
        assert_eq!((watch.wait(), watch.settled(true)), (None, None));

        watch.see(larger, SAVED);
        assert!(watch.wait().is_some());
        assert_eq!(watch.settled(false), None, "it may still change");
        watch.see(SAVED, SAVED);
        assert_eq!(watch.settled(true), None, "it changed back");

        watch.see(larger, SAVED);
        assert_eq!(watch.settled(true), Some(larger), "when quitting");
        watch.new = Instant::now()
            .checked_sub(REMEMBER_AFTER)
            .map(|since| (larger, since));
        watch.see(larger, SAVED);
        assert_eq!(watch.settled(false), Some(larger));
        assert_eq!(watch.wait(), None);
    }

    #[test]
    fn a_size_from_a_larger_monitor_does_not_fit() {
        let on = |x, y| egui::ViewportInfo {
            monitor_size: Some(egui::vec2(x, y)),
            ..egui::ViewportInfo::default()
        };
        assert!(fits(SAVED, &on(1920.0, 1080.0)));
        assert!(!fits(SAVED, &on(800.0, 1080.0)));
        assert!(!fits(SAVED, &on(1920.0, 500.0)));
        assert!(fits(SAVED, &egui::ViewportInfo::default()), "not known");
    }

    #[test]
    fn a_strange_size_is_made_usable() {
        let tiny = WindowSize {
            width: 0,
            height: 5000,
            maximized: false,
        };
        assert_eq!(inner_size(tiny), egui::vec2(MIN.x, 5000.0));
    }
}
