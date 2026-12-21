//! Starting PixelPouch when the user logs in.
//!
//! Registers the current executable with `--hidden`, so it starts in the
//! tray: a login item on macOS, the `Run` key on Windows, an XDG autostart
//! entry on Linux.

use auto_launch::{AutoLaunch, AutoLaunchBuilder};

/// The flag a login launch is started with.
pub const HIDDEN_FLAG: &str = "--hidden";

fn entry() -> Result<AutoLaunch, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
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
