//! Taking the picture: through the capture backend, or the desktop portal on
//! Wayland.

use anyhow::{Context as _, bail};
use pixelpouch_capture::{
    Capture, CaptureBackend, CaptureOptions, DisplayServer, FrozenDesktop, MonitorInfo, Rect,
    default_backend, geometry, permission, portal,
};
use pixelpouch_core::Error;

/// What to capture.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Desktop,
    Monitor(MonitorInfo),
    Area(Rect),
}

const OPTIONS: CaptureOptions = CaptureOptions {
    include_cursor: false,
};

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

pub fn capture(target: &Target) -> pixelpouch_core::Result<Capture> {
    if DisplayServer::current().is_wayland() {
        return capture_portal(target);
    }
    let backend = default_backend();
    match target {
        Target::Desktop => {
            let frozen = FrozenDesktop::capture(&backend, &OPTIONS)?;
            let monitors: Vec<_> = frozen.monitors().iter().map(|m| m.info.clone()).collect();
            frozen.crop(geometry::virtual_desktop(&monitors))
        }
        Target::Monitor(monitor) => backend.capture_monitor(monitor.id, &OPTIONS),
        Target::Area(rect) => backend.capture_rect(*rect, &OPTIONS),
    }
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
