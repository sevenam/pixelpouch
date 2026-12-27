//! Where the programs of this PixelPouch are.

use std::path::PathBuf;

/// The app's program next to this one, where installers and builds put it.
pub fn app_beside() -> Option<PathBuf> {
    let name = format!("pixelpouch{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::current_exe().ok()?.canonicalize().ok()?;
    Some(path.with_file_name(name)).filter(|p| p.is_file())
}

/// The `AppImage` this runs from. What is to outlive this program has to be
/// started through it, as its files go away when this program ends. It starts
/// the program whose name it is given as its own.
#[cfg(target_os = "linux")]
pub fn app_image() -> Option<PathBuf> {
    let mounted_at = PathBuf::from(std::env::var_os("APPDIR")?)
        .canonicalize()
        .ok()?;
    // Another AppImage, such as a terminal, may have started this program.
    if !std::env::current_exe().ok()?.starts_with(mounted_at) {
        return None;
    }
    std::env::var_os("APPIMAGE").map(PathBuf::from)
}
