//! Taking the picture: through the capture backend, or the desktop portal on
//! Wayland.

use anyhow::{Context as _, bail};
use pixelpouch_capture::{
    Capture, CaptureBackend, CaptureOptions, DisplayServer, FrozenDesktop, MonitorInfo, Rect,
    WindowId, WindowInfo, default_backend, geometry, permission, portal, window,
};
use pixelpouch_core::Error;

/// What to capture.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Desktop,
    Monitor(MonitorInfo),
    Area(Rect),
    /// The window with this number or title, or the active one.
    Window(Option<String>),
}

pub fn monitors() -> anyhow::Result<Vec<MonitorInfo>> {
    if DisplayServer::current().is_wayland() {
        return Ok(portal::monitors());
    }
    default_backend()
        .monitors()
        .context("could not list the monitors")
}

/// The monitor with this number in the list, counted from 1, or this name.
pub fn find_monitor(monitors: Vec<MonitorInfo>, wanted: &str) -> anyhow::Result<MonitorInfo> {
    let number = wanted.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
    let mut found: Vec<MonitorInfo> = match number {
        Some(index) => monitors.into_iter().skip(index).take(1).collect(),
        None => monitors
            .into_iter()
            .filter(|m| m.name.to_lowercase() == wanted.to_lowercase())
            .collect(),
    };
    match (found.pop(), found.is_empty()) {
        (Some(monitor), true) => Ok(monitor),
        (Some(_), false) => {
            bail!(
                "several monitors are called {wanted:?}; use a number from `pixelpouch-cli monitors`"
            )
        }
        (None, _) => {
            bail!("there is no monitor {wanted:?}; `pixelpouch-cli monitors` lists them")
        }
    }
}

pub fn windows() -> anyhow::Result<Vec<WindowInfo>> {
    if DisplayServer::current().is_wayland() {
        bail!("Wayland doesn't let programs see the windows of others");
    }
    default_backend()
        .windows()
        .context("could not list the windows")
}

pub fn active_window() -> anyhow::Result<Option<WindowId>> {
    default_backend()
        .active_window()
        .context("could not find the active window")
}

/// The window with this number, or else this title, or else this in its title.
pub fn find_window(windows: Vec<WindowInfo>, wanted: &str) -> anyhow::Result<WindowInfo> {
    let lower = wanted.to_lowercase();
    let number = wanted.parse().ok().map(WindowId);
    let matches: [&dyn Fn(&WindowInfo) -> bool; 3] = [
        &|w| Some(w.id) == number,
        &|w| w.title.to_lowercase() == lower,
        &|w| !lower.is_empty() && w.title.to_lowercase().contains(&lower),
    ];
    let Some(matching) = matches.iter().find(|m| windows.iter().any(m)) else {
        bail!("there is no window {wanted:?}; `pixelpouch-cli windows` lists them");
    };
    let mut found: Vec<_> = windows.into_iter().filter(matching).collect();
    if let [_, _, ..] = found.as_slice() {
        let list: Vec<_> = found
            .iter()
            .map(|w| format!("\n  {}  {}  {}", w.id.0, w.app_name, w.title))
            .collect();
        bail!(
            "several windows match {wanted:?}; use a number:{}",
            list.concat()
        );
    }
    let window = found.remove(0);
    if window.is_minimized {
        bail!("the window {:?} is minimized", window.title);
    }
    Ok(window)
}

fn capture_window(wanted: Option<&str>, options: CaptureOptions) -> anyhow::Result<Capture> {
    let id = match wanted {
        Some(wanted) => find_window(windows()?, wanted)?.id,
        None => active_window()?.context("no window is active")?,
    };
    Ok(window::capture_window(&default_backend(), id, &options)?)
}

/// Fails if the screen may not be captured. Has macOS ask the user, which it
/// does the first time only.
pub fn check_permission() -> anyhow::Result<()> {
    if permission::granted() {
        return Ok(());
    }
    permission::request();
    // macOS holds the program responsible that started this one.
    bail!(
        "this terminal isn't allowed to record the screen. Allow it (the terminal, not \
         PixelPouch) under System Settings > Privacy & Security > Screen & System Audio \
         Recording, and start it again"
    )
}

/// Fails if the mouse cursor is asked for where it can't be captured.
pub fn check_cursor(wanted: Option<bool>) -> anyhow::Result<()> {
    if wanted == Some(true) && DisplayServer::current().is_wayland() {
        bail!("on Wayland, the mouse cursor can't be captured; leave out --cursor");
    }
    Ok(())
}

pub fn capture(target: &Target, options: CaptureOptions) -> anyhow::Result<Capture> {
    if let Target::Window(wanted) = target {
        return capture_window(wanted.as_deref(), options);
    }
    if DisplayServer::current().is_wayland() {
        return Ok(capture_portal(target)?);
    }
    let backend = default_backend();
    let capture = match target {
        Target::Desktop => {
            let frozen = FrozenDesktop::capture(&backend, &options)?;
            let monitors: Vec<_> = frozen.monitors().iter().map(|m| m.info.clone()).collect();
            frozen.crop(geometry::virtual_desktop(&monitors))
        }
        Target::Monitor(monitor) => backend.capture_monitor(monitor.id, &options),
        Target::Area(rect) => backend.capture_rect(*rect, &options),
        Target::Window(_) => unreachable!("handled above"),
    };
    Ok(capture?)
}

/// The portal gives one picture of everything, and where the monitors are in
/// it is only known if there is just one.
fn capture_portal(target: &Target) -> pixelpouch_core::Result<Capture> {
    if *target == Target::Desktop {
        return portal::screenshot(portal::Mode::Screen).map(portal::whole);
    }
    let monitors = portal::monitors();
    if !portal::overlay_fits(&monitors) {
        return Err(Error::Unsupported(
            "on Wayland, a part of the desktop can only be captured with a single monitor",
        ));
    }
    let frozen = portal::freeze(&monitors)?;
    match target {
        Target::Area(rect) => frozen.crop(*rect),
        _ => frozen.crop(frozen.bounds()),
    }
}

#[cfg(test)]
mod tests {
    use pixelpouch_capture::{MonitorId, Size};

    use super::*;

    fn monitor(id: u32, name: &str) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(id),
            name: name.to_owned(),
            bounds: Rect::new(0, 0, 10, 10),
            pixel_size: Size::new(10, 10),
            scale_factor: 1.0,
            is_primary: false,
        }
    }

    #[test]
    fn windows_are_found_by_number_and_title() {
        let window = |id, title: &str, is_minimized| WindowInfo {
            id: WindowId(id),
            title: title.to_owned(),
            app_name: "app".to_owned(),
            pid: 1,
            bounds: Rect::new(0, 0, 10, 10),
            z_order: 0,
            is_minimized,
            is_maximized: false,
            corner_radius: 0,
        };
        let windows = [
            window(7, "Notes", false),
            window(8, "Notes - old", false),
            window(9, "7", false),
            window(10, "Mail", true),
        ];
        let find = |wanted| find_window(windows.to_vec(), wanted).map(|w| w.id.0);
        assert_eq!(find("7").expect("the number wins"), 7);
        assert_eq!(find("notes").expect("the whole title wins"), 7);
        assert_eq!(find("OLD").expect("a part"), 8);
        for (wanted, says) in [
            ("note", "several"),
            ("mail", "minimized"),
            ("x", "no window"),
            ("", "no window"),
        ] {
            let error = find(wanted).expect_err(wanted).to_string();
            assert!(error.contains(says), "{wanted:?}: {error}");
        }
    }

    #[test]
    fn monitors_are_found_by_number_and_name() {
        let monitors = [
            monitor(70, "Left"),
            monitor(71, "DELL"),
            monitor(72, "DELL"),
        ];
        let find = |wanted| find_monitor(monitors.to_vec(), wanted).map(|m| m.id.0);
        assert_eq!(find("1").expect("first"), 70);
        assert_eq!(find("3").expect("third"), 72);
        assert_eq!(find("left").expect("by name"), 70);
        assert!(
            find("dell")
                .expect_err("two")
                .to_string()
                .contains("several")
        );
        for missing in ["0", "4", "right", ""] {
            assert!(find(missing).is_err(), "{missing:?}");
        }
    }
}
