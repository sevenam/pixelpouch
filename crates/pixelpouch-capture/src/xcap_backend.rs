//! [`CaptureBackend`] implemented on top of the cross-platform `xcap` crate
//! (GDI on Windows, `CoreGraphics` on macOS, XCB on X11).

use image::RgbaImage;
use pixelpouch_core::{Error, Result};

use crate::backend::{CaptureBackend, CaptureOptions};
use crate::geometry::{MonitorId, MonitorInfo, Rect, Size, WindowId, WindowInfo};

/// Capture backend using `xcap`.
#[derive(Debug, Default, Clone, Copy)]
pub struct XcapBackend;

impl XcapBackend {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    fn find_monitor(id: MonitorId) -> Result<xcap::Monitor> {
        xcap::Monitor::all()
            .map_err(capture_err)?
            .into_iter()
            .find(|m| m.id().is_ok_and(|mid| mid == id.0))
            .ok_or(Error::MonitorNotFound(id.0))
    }
}

#[allow(clippy::needless_pass_by_value)]
fn capture_err(e: xcap::XCapError) -> Error {
    Error::Capture(e.to_string())
}

fn monitor_info(m: &xcap::Monitor) -> xcap::XCapResult<MonitorInfo> {
    let bounds = Rect::new(m.x()?, m.y()?, m.width()?, m.height()?);
    let scale_factor = m.scale_factor()?;
    Ok(MonitorInfo {
        id: MonitorId(m.id()?),
        name: m.friendly_name().or_else(|_| m.name())?,
        bounds,
        pixel_size: pixel_size(bounds, scale_factor),
        scale_factor,
        is_primary: m.is_primary()?,
    })
}

/// On macOS bounds are in points and captures come back in pixels.
#[cfg(target_os = "macos")]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn pixel_size(bounds: Rect, scale_factor: f32) -> Size {
    let scale = |v: u32| (f64::from(v) * f64::from(scale_factor)).round() as u32;
    Size::new(scale(bounds.width), scale(bounds.height))
}

/// Elsewhere bounds are already physical pixels.
#[cfg(not(target_os = "macos"))]
fn pixel_size(bounds: Rect, _scale_factor: f32) -> Size {
    bounds.size()
}

fn window_info(w: &xcap::Window, z_order: i32) -> xcap::XCapResult<WindowInfo> {
    Ok(WindowInfo {
        id: WindowId(w.id()?),
        title: w.title()?,
        app_name: w.app_name()?,
        pid: w.pid()?,
        // Windows: DWM extended frame bounds, which leave out the invisible
        // resize border and the shadow. macOS: the frame without shadow.
        // X11: the client area only; `x11::adjust_frames` adds the frame.
        bounds: Rect::new(w.x()?, w.y()?, w.width()?, w.height()?),
        z_order,
        is_minimized: w.is_minimized()?,
        // xcap's X11 implementation reports the minimized state here;
        // `x11::adjust_frames` reads the real one.
        is_maximized: cfg!(not(target_os = "linux")) && w.is_maximized()?,
        corner_radius: 0,
    })
}

/// Windows that are part of the macOS desktop itself rather than apps.
#[cfg(target_os = "macos")]
fn is_system_window(w: &WindowInfo) -> bool {
    matches!(
        w.app_name.as_str(),
        "Window Server" | "Dock" | "WindowManager"
    )
}

#[cfg(not(target_os = "macos"))]
const fn is_system_window(_w: &WindowInfo) -> bool {
    false
}

/// Windows 11 rounds the corners of floating windows by 8 effective
/// pixels; desktop units on Windows are physical pixels.
#[cfg(windows)]
fn set_corner_radius(windows: &mut [WindowInfo], monitors: &[MonitorInfo]) {
    const WINDOWS_11_BUILD: u32 = 22000;
    if windows_version::OsVersion::current().build < WINDOWS_11_BUILD {
        return;
    }
    for w in windows {
        let scale = crate::geometry::monitor_at(monitors, w.bounds.center())
            .map_or(1.0, |m| m.scale_factor);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            w.corner_radius = (8.0 * scale).round() as u32;
        }
    }
}

#[cfg(not(windows))]
const fn set_corner_radius(_windows: &mut [WindowInfo], _monitors: &[MonitorInfo]) {}

impl CaptureBackend for XcapBackend {
    fn monitors(&self) -> Result<Vec<MonitorInfo>> {
        xcap::Monitor::all()
            .map_err(capture_err)?
            .iter()
            .map(|m| monitor_info(m).map_err(capture_err))
            .collect()
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        // xcap lists windows topmost first. Its per-window `z()` lists all
        // windows again, so the stacking order comes from the position.
        let all = xcap::Window::all().map_err(capture_err)?;
        let count = i32::try_from(all.len()).unwrap_or(i32::MAX);
        let mut windows: Vec<WindowInfo> = all
            .iter()
            .zip((0..count).rev())
            // Windows can close while we enumerate; skip those that vanish.
            .filter_map(|(w, z)| {
                window_info(w, z)
                    .inspect_err(|e| tracing::debug!("skipping window: {e}"))
                    .ok()
            })
            .filter(|w| !is_system_window(w))
            .collect();
        #[cfg(target_os = "linux")]
        crate::x11::adjust_frames(&mut windows);
        windows.retain(|w| !w.bounds.is_empty());
        set_corner_radius(&mut windows, &self.monitors()?);
        windows.sort_by_key(|w| std::cmp::Reverse(w.z_order));
        Ok(windows)
    }

    fn active_window(&self) -> Result<Option<WindowId>> {
        // Topmost first: on macOS every window of the active app counts.
        let all = xcap::Window::all().map_err(capture_err)?;
        let active = all.iter().find(|w| w.is_focused().unwrap_or(false));
        active
            .map(|w| w.id().map(WindowId).map_err(capture_err))
            .transpose()
    }

    /// On macOS it is, with the rounded corners cut out. The Dock can also
    /// cover a window there without being in [`Self::windows`].
    fn window_content_is_exact(&self) -> bool {
        cfg!(target_os = "macos")
    }

    #[cfg(target_os = "linux")]
    fn capture_window_alone(&self, window: &WindowInfo) -> Result<RgbaImage> {
        crate::x11::capture_window(window)
    }

    #[cfg(windows)]
    #[allow(clippy::cast_possible_wrap)]
    fn capture_window_alone(&self, window: &WindowInfo) -> Result<RgbaImage> {
        // xcap scales the picture and cuts off the wrong part of it.
        let picture = win_screenshot::capture::capture_window(window.id.0 as isize)
            .map_err(|e| Error::Capture(e.to_string()))?;
        let mut image = RgbaImage::from_raw(picture.width, picture.height, picture.pixels)
            .ok_or_else(|| Error::Capture("the window's picture is incomplete".to_owned()))?;
        // GDI leaves the transparency undefined.
        for pixel in image.pixels_mut() {
            pixel.0[3] = 255;
        }
        Ok(crate::window::without_resize_border(&image, window.bounds))
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    fn capture_window_alone(&self, window: &WindowInfo) -> Result<RgbaImage> {
        if !crate::permission::granted() {
            return Err(Error::ScreenAccess);
        }
        xcap::Window::all()
            .map_err(capture_err)?
            .iter()
            .find(|w| w.id().is_ok_and(|id| id == window.id.0))
            .ok_or_else(|| Error::Capture("the window is gone".to_owned()))?
            .capture_image()
            .map_err(capture_err)
    }

    fn capture_monitor_region(
        &self,
        monitor: &MonitorInfo,
        region: Rect,
        options: &CaptureOptions,
    ) -> Result<RgbaImage> {
        if options.include_cursor {
            return Err(Error::Unsupported("cursor capture"));
        }
        // macOS would leave out every window instead of failing.
        if !crate::permission::granted() {
            return Err(Error::ScreenAccess);
        }
        let (Ok(x), Ok(y)) = (u32::try_from(region.x), u32::try_from(region.y)) else {
            return Err(Error::RegionOutsideDesktop);
        };
        let m = Self::find_monitor(monitor.id)?;
        let full = x == 0
            && y == 0
            && region.width == monitor.bounds.width
            && region.height == monitor.bounds.height;
        let image = if full {
            m.capture_image()
        } else {
            m.capture_region(x, y, region.width, region.height)
        };
        image.map_err(capture_err)
    }
}
