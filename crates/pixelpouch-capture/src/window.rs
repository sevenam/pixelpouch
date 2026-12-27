//! Window capture: finding the window under the cursor in a snapshot of the
//! window list, and cutting it out of a [`FrozenDesktop`].
//!
//! For the overlay, the window is cut out of the frozen desktop rather than captured on its
//! own, so the result is exactly what the user saw and clicked on, at the
//! same moment as the rest of the overlay. [`capture_window`] captures a window
//! that nobody pointed at, and which others may cover.

use image::{RgbaImage, imageops};

use crate::backend::{Capture, CaptureBackend, CaptureOptions, CapturedWindow};
use crate::cursor;
use crate::geometry::{
    MonitorInfo, Point, Rect, WindowId, WindowInfo, monitor_at, virtual_desktop,
};
use crate::region::FrozenDesktop;
use pixelpouch_core::{Error, Result};

/// What a click in window mode would capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowTarget {
    /// The area to capture in desktop units: the window's frame clipped to
    /// the desktop, or a whole monitor when there is no window.
    pub rect: Rect,
    /// The window, or `None` when the pointer is over the bare desktop.
    pub window: Option<WindowInfo>,
    /// Radius in desktop units of the rounded window corners to make
    /// transparent, or 0 for square corners.
    pub corner_radius: u32,
}

/// The windows on screen at one moment, topmost first, for hit testing.
#[derive(Debug, Clone)]
pub struct WindowPicker {
    windows: Vec<WindowInfo>,
    monitors: Vec<MonitorInfo>,
    desktop: Rect,
}

impl WindowPicker {
    /// Keeps the windows that can be captured: not minimized, on a monitor,
    /// and not owned by `own_pid` (the overlay itself).
    #[must_use]
    pub fn new(
        mut windows: Vec<WindowInfo>,
        monitors: Vec<MonitorInfo>,
        own_pid: Option<u32>,
    ) -> Self {
        let desktop = virtual_desktop(&monitors);
        windows.retain(|w| {
            !w.is_minimized
                && Some(w.pid) != own_pid
                && monitors
                    .iter()
                    .any(|m| m.bounds.intersection(&w.bounds).is_some())
        });
        // Stable, so equal z keeps the backend's (topmost first) order.
        windows.sort_by_key(|w| std::cmp::Reverse(w.z_order));
        Self {
            windows,
            monitors,
            desktop,
        }
    }

    /// The capturable windows, topmost first.
    #[must_use]
    pub fn windows(&self) -> &[WindowInfo] {
        &self.windows
    }

    /// The topmost window under `p`, or the monitor under `p` if there is
    /// no window there. `None` only when `p` is off every monitor.
    #[must_use]
    pub fn target_at(&self, p: Point) -> Option<WindowTarget> {
        let monitor = monitor_at(&self.monitors, p)?;
        for w in &self.windows {
            if !w.bounds.contains(p) {
                continue;
            }
            match self.target(w) {
                Some(target) if target.rect.contains(p) => return Some(target),
                _ => {}
            }
        }
        Some(WindowTarget {
            rect: monitor.bounds,
            window: None,
            corner_radius: 0,
        })
    }

    /// This window, and whether another one covers a part of it. `None` when
    /// it isn't among [`Self::windows`].
    #[must_use]
    pub fn target_of(&self, id: WindowId) -> Option<(WindowTarget, bool)> {
        let index = self.windows.iter().position(|w| w.id == id)?;
        let target = self.target(&self.windows[index])?;
        let covered = self.windows[..index]
            .iter()
            .any(|above| above.bounds.intersection(&target.rect).is_some());
        Some((target, covered))
    }

    fn target(&self, w: &WindowInfo) -> Option<WindowTarget> {
        let home = self.home_monitor(w.bounds);
        // A maximized window can stick out a few pixels onto the next
        // monitor (Windows draws its resize border there), so it is
        // clipped to its own monitor; others to the whole desktop.
        let clip = match home {
            Some(m) if w.is_maximized => m.bounds,
            _ => self.desktop,
        };
        let square = w.is_maximized || home.is_some_and(|m| is_snapped(w.bounds, m.bounds));
        Some(WindowTarget {
            rect: w.bounds.intersection(&clip)?,
            window: Some(w.clone()),
            corner_radius: if square { 0 } else { w.corner_radius },
        })
    }

    /// The monitor showing most of `r`.
    fn home_monitor(&self, r: Rect) -> Option<&MonitorInfo> {
        self.monitors
            .iter()
            .filter_map(|m| {
                m.bounds
                    .intersection(&r)
                    .map(|i| (m, u64::from(i.width) * u64::from(i.height)))
            })
            .max_by_key(|(_, area)| *area)
            .map(|(m, _)| m)
    }
}

/// Windows 11 draws snapped windows with square corners. There is no API
/// for the snap state, so a window lying against two or more edges of its
/// monitor is taken to be snapped (or fullscreen).
fn is_snapped(window: Rect, monitor: Rect) -> bool {
    let touches = [
        window.x == monitor.x,
        window.y == monitor.y,
        window.right() == monitor.right(),
        window.bottom() == monitor.bottom(),
    ];
    touches.iter().filter(|t| **t).count() >= 2
}

impl FrozenDesktop {
    /// Cuts `target` out of the frozen images, makes rounded window
    /// corners transparent, and records the window's title and app.
    pub fn crop_window(&self, target: &WindowTarget) -> Result<Capture> {
        let mut capture = self.crop(target.rect)?;
        finish(&mut capture, target);
        Ok(capture)
    }
}

/// Captures one window as it is now, without what covers it.
///
/// Unless the backend can do better, a window that nothing covers is cut out of
/// the screen, so it looks as it does there; asking a window for its content
/// can miss things the system draws, or fail for some apps.
pub fn capture_window(
    backend: &impl CaptureBackend,
    id: WindowId,
    options: &CaptureOptions,
) -> Result<Capture> {
    let picker = WindowPicker::new(backend.windows()?, backend.monitors()?, None);
    let Some((target, covered)) = picker.target_of(id) else {
        return Err(Error::Capture("the window is not on the screen".to_owned()));
    };
    let mut capture = match &target.window {
        Some(w) if covered || backend.window_content_is_exact() => {
            let cursor = cursor::wanted(backend, *options);
            let mut image = cut(backend.capture_window_alone(w)?, w.bounds, target.rect);
            if let Some(cursor) = cursor {
                cursor::draw(&cursor, &mut image, target.rect);
            }
            Capture {
                image,
                bounds: target.rect,
                window: None,
            }
        }
        _ => backend.capture_rect(target.rect, options)?,
    };
    finish(&mut capture, &target);
    Ok(capture)
}

/// The part of `image`, which shows `whole`, that shows `part`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn cut(image: RgbaImage, whole: Rect, part: Rect) -> RgbaImage {
    if whole == part || whole.is_empty() {
        return image;
    }
    let part = part.relative_to(whole.origin());
    let (dx, dy) = (
        f64::from(image.width()) / f64::from(whole.width),
        f64::from(image.height()) / f64::from(whole.height),
    );
    let px = |v: f64| v.round() as u32;
    imageops::crop_imm(
        &image,
        px(f64::from(part.x) * dx),
        px(f64::from(part.y) * dy),
        px(f64::from(part.width) * dx),
        px(f64::from(part.height) * dy),
    )
    .to_image()
}

/// Cuts the invisible border that Windows puts around a window for resizing
/// it off `image`, leaving the part that shows `visible`. The border is
/// equally wide on the left, on the right and at the bottom; a maximised
/// window has it at the top too.
#[cfg(any(windows, test))]
pub(crate) fn without_resize_border(image: &RgbaImage, visible: Rect) -> RgbaImage {
    let left = image.width().saturating_sub(visible.width) / 2;
    let top = image
        .height()
        .saturating_sub(visible.height)
        .saturating_sub(left);
    imageops::crop_imm(image, left, top, visible.width, visible.height).to_image()
}

/// Makes the rounded corners of a captured window transparent, and records
/// its title and app.
fn finish(capture: &mut Capture, target: &WindowTarget) {
    let Some(w) = &target.window else {
        return;
    };
    if target.corner_radius > 0 {
        round_corners(
            &mut capture.image,
            target.rect,
            w.bounds,
            target.corner_radius,
        );
    }
    capture.window = Some(CapturedWindow {
        title: w.title.clone(),
        app_name: w.app_name.clone(),
    });
}

/// Makes the pixels outside the rounded corners of `window` transparent,
/// with anti-aliased edges. `image` shows `shown` (desktop units); corners
/// of the window that are off screen, and so not in the image, are skipped.
#[allow(clippy::many_single_char_names)]
fn round_corners(image: &mut RgbaImage, shown: Rect, window: Rect, radius: u32) {
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 || shown.width == 0 {
        return;
    }
    let density = f64::from(w) / f64::from(shown.width);
    // Never let two corners overlap.
    let r = (f64::from(radius) * density).min(f64::from(w.min(h)) / 2.0);
    let (left, top) = (shown.x == window.x, shown.y == window.y);
    let (right, bottom) = (
        shown.right() == window.right(),
        shown.bottom() == window.bottom(),
    );
    let corners = [(left, top), (right, top), (right, bottom), (left, bottom)];

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let n = r.ceil() as u32;
    for cy in 0..n {
        for cx in 0..n {
            let cover = corner_coverage(cx, cy, r);
            if cover >= 1.0 {
                continue;
            }
            for (&(on_x, on_y), (flip_x, flip_y)) in
                corners
                    .iter()
                    .zip([(false, false), (true, false), (true, true), (false, true)])
            {
                if !(on_x && on_y) {
                    continue;
                }
                let x = if flip_x { w - 1 - cx } else { cx };
                let y = if flip_y { h - 1 - cy } else { cy };
                let px = image.get_pixel_mut(x, y);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    px[3] = (f64::from(px[3]) * cover).round() as u8;
                }
            }
        }
    }
}

/// How much of pixel `(cx, cy)` of a top-left corner lies inside a circle
/// of radius `r` centred at `(r, r)`, from 4 × 4 samples.
fn corner_coverage(cx: u32, cy: u32, r: f64) -> f64 {
    const N: u32 = 4;
    let mut inside = 0;
    for sy in 0..N {
        for sx in 0..N {
            let x = f64::from(cx) + (f64::from(sx) + 0.5) / f64::from(N);
            let y = f64::from(cy) + (f64::from(sy) + 0.5) / f64::from(N);
            let (dx, dy) = (r - x, r - y);
            if dx <= 0.0 || dy <= 0.0 || dx * dx + dy * dy <= r * r {
                inside += 1;
            }
        }
    }
    f64::from(inside) / f64::from(N * N)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{MonitorId, Size, WindowId};
    use crate::region::FrozenMonitor;
    use image::Rgba;

    fn monitor(id: u32, bounds: Rect, density: u32) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(id),
            name: format!("m{id}"),
            bounds,
            pixel_size: Size::new(bounds.width * density, bounds.height * density),
            #[allow(clippy::cast_precision_loss)]
            scale_factor: density as f32,
            is_primary: id == 1,
        }
    }

    fn window(id: u32, bounds: Rect, z: i32) -> WindowInfo {
        WindowInfo {
            id: WindowId(id),
            title: format!("window {id}"),
            app_name: format!("app {id}"),
            pid: 100 + id,
            bounds,
            z_order: z,
            is_minimized: false,
            is_maximized: false,
            corner_radius: 0,
        }
    }

    /// Primary 400 × 300 at the origin, a second monitor to its left.
    fn monitors() -> Vec<MonitorInfo> {
        vec![
            monitor(1, Rect::new(0, 0, 400, 300), 1),
            monitor(2, Rect::new(-200, 0, 200, 300), 1),
        ]
    }

    fn picker(windows: Vec<WindowInfo>) -> WindowPicker {
        WindowPicker::new(windows, monitors(), Some(999))
    }

    fn id_at(p: &WindowPicker, x: i32, y: i32) -> Option<u32> {
        p.target_at(Point::new(x, y))
            .and_then(|t| t.window)
            .map(|w| w.id.0)
    }

    #[test]
    fn topmost_window_under_the_pointer_wins() {
        let p = picker(vec![
            window(1, Rect::new(10, 10, 200, 150), 1),
            window(2, Rect::new(100, 50, 200, 150), 5),
        ]);
        assert_eq!(id_at(&p, 20, 20), Some(1));
        assert_eq!(id_at(&p, 150, 100), Some(2));
        assert_eq!(id_at(&p, 250, 60), Some(2));
        // Exclusive far edge.
        assert_eq!(id_at(&p, 300, 60), None);
    }

    #[test]
    fn bare_desktop_targets_the_monitor() {
        let p = picker(vec![window(1, Rect::new(10, 10, 20, 20), 1)]);
        let t = p.target_at(Point::new(-5, 5)).expect("on a monitor");
        assert_eq!(t.rect, Rect::new(-200, 0, 200, 300));
        assert_eq!(t.window, None);
        assert_eq!(p.target_at(Point::new(-500, 5)), None);
    }

    #[test]
    fn minimized_and_own_windows_are_ignored() {
        let mut minimized = window(1, Rect::new(0, 0, 100, 100), 3);
        minimized.is_minimized = true;
        let mut own = window(2, Rect::new(0, 0, 100, 100), 2);
        own.pid = 999;
        let off_screen = window(3, Rect::new(5000, 0, 100, 100), 9);
        let p = picker(vec![
            minimized,
            own,
            off_screen,
            window(4, Rect::new(0, 0, 50, 50), 1),
        ]);
        assert_eq!(p.windows().len(), 1);
        assert_eq!(id_at(&p, 10, 10), Some(4));
    }

    #[test]
    fn windows_on_secondary_monitors_and_across_them() {
        let p = picker(vec![
            window(1, Rect::new(-150, 20, 100, 100), 2),
            window(2, Rect::new(-50, 150, 100, 100), 1),
        ]);
        assert_eq!(id_at(&p, -100, 50), Some(1));
        let t = p.target_at(Point::new(10, 160)).expect("target");
        assert_eq!(t.rect, Rect::new(-50, 150, 100, 100));
    }

    #[test]
    fn partially_off_screen_windows_are_clipped_to_the_desktop() {
        let p = picker(vec![window(1, Rect::new(300, -40, 200, 100), 1)]);
        let t = p.target_at(Point::new(350, 10)).expect("target");
        assert_eq!(t.rect, Rect::new(300, 0, 100, 60));
    }

    #[test]
    fn maximized_windows_are_clipped_to_their_monitor() {
        // Windows reports a maximized window 8 px larger on every side.
        let mut w = window(1, Rect::new(-8, -8, 416, 316), 1);
        w.is_maximized = true;
        w.corner_radius = 8;
        let p = picker(vec![w]);
        let t = p.target_at(Point::new(200, 100)).expect("target");
        assert_eq!(t.rect, Rect::new(0, 0, 400, 300));
        assert_eq!(t.corner_radius, 0);
        // The sliver on the left monitor belongs to the desktop there.
        assert_eq!(id_at(&p, -4, 100), None);
    }

    #[test]
    fn snapped_windows_have_square_corners() {
        let mut floating = window(1, Rect::new(50, 50, 100, 100), 2);
        floating.corner_radius = 8;
        let mut snapped = window(2, Rect::new(0, 0, 200, 300), 1);
        snapped.corner_radius = 8;
        let p = picker(vec![floating, snapped]);
        assert_eq!(
            p.target_at(Point::new(60, 60)).map(|t| t.corner_radius),
            Some(8)
        );
        assert_eq!(
            p.target_at(Point::new(10, 10)).map(|t| t.corner_radius),
            Some(0)
        );
    }

    fn frozen(density: u32) -> FrozenDesktop {
        let ms = monitors();
        FrozenDesktop::from_monitors(
            ms.into_iter()
                .map(|info| {
                    let info = monitor(info.id.0, info.bounds, density);
                    let (w, h) = (info.pixel_size.width, info.pixel_size.height);
                    FrozenMonitor {
                        info,
                        image: RgbaImage::from_pixel(w, h, Rgba([10, 20, 30, 255])),
                    }
                })
                .collect(),
        )
    }

    #[test]
    fn window_crop_records_metadata() {
        let p = picker(vec![window(7, Rect::new(10, 20, 30, 40), 1)]);
        let t = p.target_at(Point::new(15, 25)).expect("target");
        let c = frozen(1).crop_window(&t).expect("crop");
        assert_eq!(c.bounds, Rect::new(10, 20, 30, 40));
        assert_eq!(c.image.dimensions(), (30, 40));
        assert_eq!(
            c.window,
            Some(CapturedWindow {
                title: "window 7".into(),
                app_name: "app 7".into()
            })
        );
        // Square corners stay opaque.
        assert_eq!(c.image.get_pixel(0, 0)[3], 255);
        // The bare desktop has no window metadata.
        let t = p.target_at(Point::new(300, 200)).expect("target");
        assert_eq!(frozen(1).crop_window(&t).expect("crop").window, None);
    }

    /// The screen is grey, and a window's own content is its id.
    struct FakeScreen(Vec<WindowInfo>);

    impl CaptureBackend for FakeScreen {
        fn monitors(&self) -> Result<Vec<MonitorInfo>> {
            Ok(monitors())
        }

        fn windows(&self) -> Result<Vec<WindowInfo>> {
            Ok(self.0.clone())
        }

        #[allow(clippy::cast_possible_truncation)]
        fn capture_window_alone(&self, w: &WindowInfo) -> Result<RgbaImage> {
            Ok(RgbaImage::from_fn(
                w.bounds.width,
                w.bounds.height,
                |x, y| Rgba([w.id.0 as u8, x as u8, y as u8, 255]),
            ))
        }

        fn capture_monitor_region(
            &self,
            _monitor: &MonitorInfo,
            region: Rect,
        ) -> Result<RgbaImage> {
            Ok(RgbaImage::from_pixel(
                region.width,
                region.height,
                Rgba([200; 4]),
            ))
        }
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn the_resize_border_of_windows_is_cut_off() {
        let picture = |w, h| RgbaImage::from_fn(w, h, |x, y| Rgba([x as u8, y as u8, 0, 255]));
        let visible = Rect::new(30, 40, 100, 80);
        // Left, right and bottom.
        let image = without_resize_border(&picture(114, 87), visible);
        assert_eq!(image.dimensions(), (100, 80));
        assert_eq!(image.get_pixel(0, 0).0, [7, 0, 0, 255]);
        // All around a maximised window.
        let image = without_resize_border(&picture(116, 96), visible);
        assert_eq!(image.dimensions(), (100, 80));
        assert_eq!(image.get_pixel(0, 0).0, [8, 8, 0, 255]);
        // A window without a border.
        assert_eq!(
            without_resize_border(&picture(100, 80), visible),
            picture(100, 80)
        );
    }

    #[test]
    fn only_covered_windows_are_asked_for_their_content() {
        let screen = FakeScreen(vec![
            window(1, Rect::new(0, 0, 100, 100), 3),
            // Partly under the first one, and off the top of the screen.
            window(2, Rect::new(50, -10, 100, 100), 2),
            window(3, Rect::new(300, 100, 50, 50), 1),
        ]);
        let capture =
            |id| capture_window(&screen, WindowId(id), &CaptureOptions::default()).expect("window");
        for (id, size) in [(1, 100), (3, 50)] {
            let c = capture(id);
            assert_eq!(c.image.dimensions(), (size, size));
            assert_eq!(c.image.get_pixel(0, 0)[0], 200, "window {id} is on top");
        }
        let c = capture(2);
        assert_eq!(c.bounds, Rect::new(50, 0, 100, 90));
        assert_eq!(c.image.dimensions(), (100, 90));
        assert_eq!(*c.image.get_pixel(0, 0), Rgba([2, 0, 10, 255]));
        assert_eq!(c.window.expect("window").title, "window 2");
        assert!(capture_window(&screen, WindowId(9), &CaptureOptions::default()).is_err());
    }

    #[test]
    fn rounded_corners_become_transparent() {
        let mut w = window(1, Rect::new(50, 50, 100, 80), 1);
        w.corner_radius = 8;
        let p = picker(vec![w]);
        let t = p.target_at(Point::new(60, 60)).expect("target");
        let c = frozen(1).crop_window(&t).expect("crop");
        let alpha = |x, y| c.image.get_pixel(x, y)[3];
        for (x, y) in [(0, 0), (99, 0), (99, 79), (0, 79)] {
            assert_eq!(alpha(x, y), 0, "corner pixel ({x}, {y})");
        }
        // Along the edges and inside, nothing changes.
        for (x, y) in [(8, 0), (0, 8), (50, 0), (91, 79), (50, 40), (3, 3)] {
            assert_eq!(alpha(x, y), 255, "pixel ({x}, {y})");
        }
        // The arc itself is anti-aliased.
        let edge = alpha(1, 3);
        assert!(edge > 0 && edge < 255, "edge alpha {edge}");
        // Colour is untouched.
        assert_eq!(c.image.get_pixel(0, 0).0[..3], [10, 20, 30]);
    }

    #[test]
    fn rounded_corners_scale_with_density_and_skip_off_screen_corners() {
        // Half the window hangs off the top of the desktop.
        let mut w = window(1, Rect::new(100, -50, 100, 100), 1);
        w.corner_radius = 4;
        let p = picker(vec![w]);
        let t = p.target_at(Point::new(150, 10)).expect("target");
        assert_eq!(t.rect, Rect::new(100, 0, 100, 50));
        let c = frozen(2).crop_window(&t).expect("crop");
        assert_eq!(c.image.dimensions(), (200, 100));
        let alpha = |x, y| c.image.get_pixel(x, y)[3];
        // Top corners are off screen, so the visible top edge is square.
        assert_eq!(alpha(0, 0), 255);
        assert_eq!(alpha(199, 0), 255);
        // Bottom corners are rounded by 4 units = 8 pixels.
        assert_eq!(alpha(0, 99), 0);
        assert_eq!(alpha(1, 98), 0);
        assert_eq!(alpha(199, 99), 0);
        assert_eq!(alpha(8, 99), 255);
    }
}
