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
        let entries: [Option<(&str, Request)>; 9] = [
            Some(("Capture region", Request::Capture(CaptureKind::Region))),
            Some(("Capture window", Request::Capture(CaptureKind::Window))),
            Some((
                "Capture full screen",
                Request::Capture(CaptureKind::FullScreen),
            )),
            Some((
                "Capture last region",
                Request::Capture(CaptureKind::LastRegion),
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

fn icon() -> Result<Icon, String> {
    let png = include_bytes!("../../../assets/icon/icon-32.png");
    let icon = eframe::icon_data::from_png_bytes(png).map_err(|e| e.to_string())?;
    Icon::from_rgba(icon.rgba, icon.width, icon.height).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_icon_can_be_read() {
        super::icon().expect("icon");
    }
}
