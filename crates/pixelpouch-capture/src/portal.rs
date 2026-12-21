//! Capture through the desktop portal (`org.freedesktop.portal.Screenshot`),
//! the only way to read the screen on Wayland.
//!
//! The portal hands back one image of the whole desktop. Where we can tell
//! how it maps onto monitors (a single monitor) the app freezes it and runs
//! its own selection overlay on top; otherwise, and for window captures,
//! the portal's interactive mode lets the desktop's own screenshot UI do
//! the picking, since Wayland apps can't see other windows.
//!
//! Every call blocks until the portal answers, which in interactive mode
//! (and the first time GNOME asks the user for permission) waits for the
//! user, so run them off the UI thread.

use image::RgbaImage;

use crate::backend::Capture;
use crate::geometry::{MonitorId, MonitorInfo, Rect, Size};
use crate::region::{FrozenDesktop, FrozenMonitor};
use pixelpouch_core::Result;

/// How to ask the portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The whole desktop, without any UI (after a one-time permission
    /// prompt on GNOME).
    Screen,
    /// The desktop's screenshot UI, where the user picks an area, a window
    /// or a screen.
    Interactive,
    /// The desktop's screenshot UI, asking it to start in window mode
    /// (portals that don't know the hint ignore it).
    InteractiveWindow,
}

/// The monitors Xwayland reports, if it is running; empty when the layout
/// is unknown.
#[must_use]
pub fn monitors() -> Vec<MonitorInfo> {
    crate::CaptureBackend::monitors(&crate::XcapBackend::new())
        .inspect_err(|e| tracing::debug!(error = %e, "no monitor list on Wayland"))
        .unwrap_or_default()
}

/// Whether our own overlay can be shown on top of a portal screenshot.
///
/// The overlay is one fullscreen window per monitor, but on Wayland we
/// cannot read where monitors sit in the portal's image, or match them
/// with the outputs our windows go fullscreen on, so we only trust the
/// single-monitor case, where both are the whole image.
#[must_use]
pub fn overlay_fits(monitors: &[MonitorInfo]) -> bool {
    monitors.len() == 1
}

/// Takes a screenshot through the portal.
///
/// Returns [`pixelpouch_core::Error::Cancelled`] when the user dismisses
/// the dialog.
pub fn screenshot(mode: Mode) -> Result<RgbaImage> {
    imp::screenshot(mode)
}

/// Takes a screenshot of the whole desktop to select from, as one monitor
/// (see [`desktop_from_screenshot`]).
pub fn freeze(monitors: &[MonitorInfo]) -> Result<FrozenDesktop> {
    Ok(desktop_from_screenshot(screenshot(Mode::Screen)?, monitors))
}

/// A capture showing the whole of a portal screenshot.
#[must_use]
pub fn whole(image: RgbaImage) -> Capture {
    let (w, h) = image.dimensions();
    Capture {
        image,
        bounds: Rect::new(0, 0, w, h),
        window: None,
    }
}

/// Treats a portal screenshot as one monitor whose desktop units are the
/// image's pixels, named after the monitor when there is just one.
#[must_use]
pub fn desktop_from_screenshot(image: RgbaImage, monitors: &[MonitorInfo]) -> FrozenDesktop {
    let (w, h) = image.dimensions();
    let single = match monitors {
        [m] => Some(m),
        _ => None,
    };
    let info = MonitorInfo {
        id: single.map_or(MonitorId(0), |m| m.id),
        name: single.map_or_else(|| "Desktop".to_owned(), |m| m.name.clone()),
        bounds: Rect::new(0, 0, w, h),
        pixel_size: Size::new(w, h),
        scale_factor: single.map_or(1.0, |m| m.scale_factor),
        is_primary: true,
    };
    FrozenDesktop::from_monitors(vec![FrozenMonitor { info, image }])
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;
    use std::path::PathBuf;

    use ashpd::desktop::ResponseError;
    use ashpd::desktop::screenshot::{AvailableTargets, Screenshot};
    use image::RgbaImage;
    use pixelpouch_core::{Error, Result};

    use super::Mode;

    pub(super) fn screenshot(mode: Mode) -> Result<RgbaImage> {
        let uri = pollster::block_on(request(mode)).map_err(portal_error)?;
        let path = file_path(&uri)
            .ok_or_else(|| Error::Capture(format!("the portal returned {uri:?}, not a file")))?;
        let image = image::ImageReader::open(&path)
            .and_then(image::ImageReader::with_guessed_format)
            .map_err(Error::Io)?
            .decode()
            .map_err(|e| Error::Capture(format!("could not read the portal's screenshot: {e}")));
        // The file was written for us; the capture lives on in PixelPouch.
        if let Err(e) = std::fs::remove_file(&path) {
            tracing::debug!(path = %path.display(), error = %e, "could not remove portal screenshot");
        }
        Ok(image?.into_rgba8())
    }

    async fn request(mode: Mode) -> ashpd::Result<String> {
        let mut request = Screenshot::request()
            .interactive(mode != Mode::Screen)
            .modal(true);
        if mode == Mode::InteractiveWindow {
            request = request.target(AvailableTargets::WINDOW);
        }
        let response = request.send().await?.response()?;
        Ok(response.uri().as_str().to_owned())
    }

    fn portal_error(e: ashpd::Error) -> Error {
        match e {
            ashpd::Error::Response(ResponseError::Cancelled)
            | ashpd::Error::Portal(ashpd::PortalError::Cancelled(_)) => Error::Cancelled,
            e => Error::Capture(format!(
                "the desktop's screenshot portal failed ({e}); is xdg-desktop-portal running \
                 with a backend for your desktop?"
            )),
        }
    }

    /// The local path of a `file://` URI, percent-decoded.
    pub(super) fn file_path(uri: &str) -> Option<PathBuf> {
        let rest = uri.strip_prefix("file://")?;
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        let bytes = rest.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        Some(PathBuf::from(OsString::from_vec(out)))
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use image::RgbaImage;
    use pixelpouch_core::{Error, Result};

    use super::Mode;

    pub(super) fn screenshot(_mode: Mode) -> Result<RgbaImage> {
        Err(Error::Unsupported("the desktop portal"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(id: u32, bounds: Rect) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(id),
            name: format!("m{id}"),
            bounds,
            pixel_size: bounds.size(),
            scale_factor: 2.0,
            is_primary: false,
        }
    }

    #[test]
    fn a_single_monitor_takes_the_image_size() {
        // Xwayland may report logical sizes; the image is what counts.
        let image = RgbaImage::new(2880, 1800);
        let d = desktop_from_screenshot(image, &[monitor(7, Rect::new(0, 0, 1440, 900))]);
        let [m] = d.monitors() else {
            panic!("one monitor expected");
        };
        assert_eq!(m.info.id, MonitorId(7));
        assert_eq!(m.info.name, "m7");
        assert_eq!(m.info.bounds, Rect::new(0, 0, 2880, 1800));
        assert_eq!(m.info.pixel_density(), (1.0, 1.0));
        assert!(m.info.is_primary);
        let crop = d.crop(Rect::new(10, 20, 30, 40)).expect("crop");
        assert_eq!(crop.image.dimensions(), (30, 40));
    }

    #[test]
    fn several_monitors_become_one_desktop() {
        let image = RgbaImage::new(3000, 1000);
        let d = desktop_from_screenshot(
            image,
            &[
                monitor(1, Rect::new(0, 0, 1000, 1000)),
                monitor(2, Rect::new(1000, 0, 2000, 1000)),
            ],
        );
        assert_eq!(d.monitors().len(), 1);
        assert_eq!(d.bounds(), Rect::new(0, 0, 3000, 1000));
        assert_eq!(d.monitors()[0].info.name, "Desktop");
    }

    #[test]
    fn overlay_only_with_one_known_monitor() {
        let m = monitor(1, Rect::new(0, 0, 10, 10));
        assert!(overlay_fits(std::slice::from_ref(&m)));
        assert!(!overlay_fits(&[m.clone(), m]));
        assert!(!overlay_fits(&[]));
    }

    #[test]
    fn whole_covers_the_image() {
        let c = whole(RgbaImage::new(5, 6));
        assert_eq!(c.bounds, Rect::new(0, 0, 5, 6));
        assert!(c.window.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn file_uris_decode_to_paths() {
        use std::path::PathBuf;
        let path = imp::file_path;
        assert_eq!(
            path("file:///home/me/Pictures/Screenshot%20from%202026.png"),
            Some(PathBuf::from("/home/me/Pictures/Screenshot from 2026.png"))
        );
        assert_eq!(
            path("file://localhost/tmp/a%C3%A9.png"),
            Some(PathBuf::from("/tmp/aé.png"))
        );
        assert_eq!(path("https://example.com/a.png"), None);
        assert_eq!(path("file://host/a.png"), None);
        assert_eq!(path("file:///bad%zz"), None);
        assert_eq!(path("file:///cut%2"), None);
    }
}
