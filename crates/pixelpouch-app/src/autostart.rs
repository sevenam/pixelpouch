//! Starting PixelPouch when the user logs in.
//!
//! Registers the current executable with `--hidden`, so it starts in the
//! tray: a login item on macOS, the `Run` key on Windows, an XDG autostart
//! entry on Linux.

use std::path::{Path, PathBuf};

use auto_launch::{AutoLaunch, AutoLaunchBuilder};

/// The flag a login launch is started with.
pub const HIDDEN_FLAG: &str = "--hidden";

/// What to start at login.
fn executable() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(appimage(
        &exe,
        std::env::var_os("APPDIR").map(PathBuf::from),
        std::env::var_os("APPIMAGE").map(PathBuf::from),
    )
    .unwrap_or(exe))
}

/// The `AppImage` file that `exe` runs from, if it does. `exe` itself is in a
/// folder then that is gone when it quits. Programs started by an `AppImage`
/// inherit its variables, so they may be about another app.
fn appimage(exe: &Path, appdir: Option<PathBuf>, appimage: Option<PathBuf>) -> Option<PathBuf> {
    exe.starts_with(appdir?).then_some(appimage?)
}

fn entry() -> Result<AutoLaunch, String> {
    let exe = executable().map_err(|e| e.to_string())?;
    let exe = exe
        .to_str()
        .ok_or_else(|| "the program's path is not valid Unicode".to_owned())?;
    AutoLaunchBuilder::new()
        .set_app_name(pixelpouch_core::APP_NAME)
        .set_app_path(exe)
        .set_args(&[HIDDEN_FLAG])
        .set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser)
        .build()
        .map_err(|e| e.to_string())
}

/// Makes the OS start PixelPouch at login, or stops it doing so.
///
/// Enabling always rewrites the entry, so it follows the executable if it
/// has moved since.
pub fn set(enabled: bool) -> Result<(), String> {
    let entry = entry()?;
    let result = if enabled {
        entry.enable()
    } else if entry.is_enabled().map_err(|e| e.to_string())? {
        entry.disable()
    } else {
        return Ok(());
    };
    result.map_err(|e| e.to_string())?;
    tracing::info!(enabled, "start at login updated");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_appimage_is_started_instead_of_what_is_in_it() {
        let image = Some(PathBuf::from("/home/me/PixelPouch.AppImage"));
        let dir = Some(PathBuf::from("/tmp/.mount_Pixel"));
        let inside = Path::new("/tmp/.mount_Pixel/usr/bin/pixelpouch");
        assert_eq!(appimage(inside, dir.clone(), image.clone()), image);
        // Started from another app's AppImage, such as a terminal.
        let installed = Path::new("/usr/bin/pixelpouch");
        assert_eq!(appimage(installed, dir, image), None);
        assert_eq!(appimage(installed, None, None), None);
    }
}
