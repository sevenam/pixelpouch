//! The tray (menu bar on macOS) icon and its menu.

use pixelpouch_core::settings::CaptureOptions;
use tray_icon::menu::{CheckMenuItem, Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use crate::app::{CaptureKind, Section};
use crate::events::Request;

/// The tray icon; dropping it removes the icon.
pub struct Tray {
    _icon: TrayIcon,
    items: Vec<(MenuId, Request)>,
    /// The delays to choose from, in seconds.
    delays: Vec<(u32, CheckMenuItem)>,
    /// Where the screen can be recorded.
    recording: Option<RecordingItems>,
}

struct RecordingItems {
    start: Submenu,
    stop: MenuItem,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tray").finish_non_exhaustive()
    }
}

impl Tray {
    /// Adds the icon to the tray. Must run on the main thread once the event
    /// loop is running (macOS). `delay` is the one that is chosen.
    pub fn create(delay: u32) -> Result<Self, String> {
        let menu = Menu::new();
        let mut items = Vec::new();
        let delay_menu = Submenu::new("Delay", true);
        let mut delays = Vec::new();
        for seconds in CaptureOptions::DELAYS {
            let label = CaptureOptions::delay_label(seconds);
            let item = CheckMenuItem::new(label, true, seconds == delay, None);
            delay_menu.append(&item).map_err(|e| e.to_string())?;
            items.push((item.id().clone(), Request::Delay(seconds)));
            delays.push((seconds, item));
        }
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
        // After the captures.
        menu.insert(&delay_menu, 4).map_err(|e| e.to_string())?;
        let recording = if pixelpouch_record::is_supported() {
            Some(recording_items(&menu, &mut items).map_err(|e| e.to_string())?)
        } else {
            None
        };

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(pixelpouch_core::APP_NAME)
            .with_icon(icon()?)
            // Left click opens the window on Windows and Linux; on macOS the
            // menu bar convention is a menu on any click.
            .with_menu_on_left_click(cfg!(target_os = "macos"))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            _icon: icon,
            items,
            delays,
            recording,
        })
    }

    /// Whether the desktop shows the icon. Not every Linux desktop does, and
    /// making one doesn't fail then.
    #[allow(clippy::unused_self)]
    pub fn is_shown(&self) -> bool {
        #[cfg(target_os = "linux")]
        return pollster::block_on(has_tray()).unwrap_or_else(|e| {
            tracing::debug!(error = %e, "no tray");
            false
        });
        #[cfg(not(target_os = "linux"))]
        true
    }

    /// Offers to stop the recording, or to start one.
    pub fn set_recording(&self, recording: bool) {
        if let Some(items) = &self.recording {
            items.start.set_enabled(!recording);
            items.stop.set_enabled(recording);
        }
    }

    /// Checks this delay in the menu, and no other. Also needed after one was
    /// clicked, as that only checks or unchecks that one.
    pub fn set_delay(&self, delay: u32) {
        for (seconds, item) in &self.delays {
            item.set_checked(*seconds == delay);
        }
    }

    /// What the menu item with `id` asks for.
    pub fn request_for(&self, id: &MenuId) -> Option<Request> {
        self.items
            .iter()
            .find(|(item, _)| item == id)
            .map(|(_, request)| *request)
    }
}

/// Whether something shows the icons of apps.
#[cfg(target_os = "linux")]
async fn has_tray() -> ashpd::zbus::Result<bool> {
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    let bus = ashpd::zbus::connection::Builder::session()
        .method_timeout(std::time::Duration::from_secs(1))
        .build()
        .await?;
    let reply = bus
        .call_method(
            Some(WATCHER),
            "/StatusNotifierWatcher",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(WATCHER, "IsStatusNotifierHostRegistered"),
        )
        .await?;
    let body = reply.body();
    let shown: ashpd::zbus::Variant<'_> = body.deserialize()?;
    shown.downcast()
}

/// Adds what is for recording, below the captures.
fn recording_items(
    menu: &Menu,
    items: &mut Vec<(MenuId, Request)>,
) -> tray_icon::menu::Result<RecordingItems> {
    let start = Submenu::new("Record", true);
    for (label, kind) in [
        ("Region", CaptureKind::RecordRegion),
        ("Window", CaptureKind::RecordWindow),
        ("Full screen", CaptureKind::RecordFullScreen),
    ] {
        let item = MenuItem::new(label, true, None);
        start.append(&item)?;
        items.push((item.id().clone(), Request::Capture(kind)));
    }
    let stop = MenuItem::new("Stop recording", false, None);
    // Asking for one while there is one stops it.
    let request = Request::Capture(CaptureKind::RecordRegion);
    items.push((stop.id().clone(), request));
    menu.insert(&start, 4)?;
    menu.insert(&stop, 5)?;
    Ok(RecordingItems { start, stop })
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
