//! The tray (menu bar on macOS) icon and its menu.

use tray_icon::menu::{Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::app::{CaptureKind, Section};
use crate::events::Request;

/// The tray icon; dropping it removes the icon.
pub struct Tray {
    _icon: TrayIcon,
    items: Vec<(MenuId, Request)>,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tray").finish_non_exhaustive()
    }
}

impl Tray {
    /// Adds the icon to the tray. Must run on the main thread once the event
    /// loop is running (macOS).
    pub fn create() -> Result<Self, String> {
        let menu = Menu::new();
        let mut items = Vec::new();
        // `None` is a separator.
        let entries: [Option<(&str, Request)>; 8] = [
            Some(("Capture region", Request::Capture(CaptureKind::Region))),
            Some(("Capture window", Request::Capture(CaptureKind::Window))),
            Some((
                "Capture full screen",
                Request::Capture(CaptureKind::FullScreen),
            )),
            None,
            Some(("Open library", Request::Open(Section::Library))),
            Some(("Settings", Request::Open(Section::Settings))),
            None,
            Some(("Quit PixelPouch", Request::Quit)),
        ];
        for entry in entries {
            match entry {
                Some((label, request)) => {
                    let item = MenuItem::new(label, true, None);
                    menu.append(&item).map_err(|e| e.to_string())?;
                    items.push((item.id().clone(), request));
                }
                None => menu
                    .append(&PredefinedMenuItem::separator())
                    .map_err(|e| e.to_string())?,
            }
        }

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(pixelpouch_core::APP_NAME)
            .with_icon(icon()?)
            // Left click opens the window on Windows and Linux; on macOS the
            // menu bar convention is a menu on any click.
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { _icon: icon, items })
    }

    /// What the menu item with `id` asks for.
    pub fn request_for(&self, id: &MenuId) -> Option<Request> {
        self.items
            .iter()
            .find(|(item, _)| item == id)
            .map(|(_, request)| *request)
    }
}

/// The app icon, drawn at start-up: a rounded pouch with a dashed selection
/// rectangle, in the accent colour.
fn icon() -> Result<Icon, String> {
    const SIZE: u32 = 32;
    let rgba = icon_pixels(SIZE);
    Icon::from_rgba(rgba, SIZE, SIZE).map_err(|e| e.to_string())
}

#[allow(clippy::cast_precision_loss)]
fn icon_pixels(size: u32) -> Vec<u8> {
    let s = size as f32;
    let radius = s * 0.22;
    let inset = s * 0.06;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            // Signed distance to a rounded square.
            let qx = (px - s / 2.0).abs() - (s / 2.0 - inset - radius);
            let qy = (py - s / 2.0).abs() - (s / 2.0 - inset - radius);
            let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let coverage = (0.5 - outside).clamp(0.0, 1.0);

            // Dashed inner rectangle.
            let (lo, hi) = (s * 0.3, s * 0.7);
            let near = |v: f32| (v - lo).abs() < 1.2 || (v - hi).abs() < 1.2;
            let within = |v: f32| v > lo - 1.2 && v < hi + 1.2;
            let on_rect = within(px) && within(py) && (near(px) || near(py));
            let dash = ((px + py) / 3.0).floor().rem_euclid(2.0) < 1.0;
            let [r, g, b] = if on_rect && dash {
                [255, 255, 255]
            } else {
                [64, 132, 214]
            };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            out.extend_from_slice(&[r, g, b, (coverage * 255.0).round() as u8]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::icon_pixels;

    #[test]
    fn icon_has_transparent_corners_and_an_opaque_middle() {
        let size = 32;
        let px = icon_pixels(size);
        assert_eq!(px.len(), (size * size * 4) as usize);
        let alpha = |x: u32, y: u32| px[((y * size + x) * 4 + 3) as usize];
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(alpha(size - 1, size - 1), 0);
        assert_eq!(alpha(size / 2, size / 2), 255);
    }
}
