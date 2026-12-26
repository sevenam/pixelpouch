//! The macOS permission to record the screen.
//!
//! Without it macOS doesn't refuse a capture: it leaves out the windows of
//! other apps, so the image shows only the desktop background. Elsewhere there
//! is no such permission, and [`granted`] is always true.
//!
//! macOS decides when an app first asks and sticks to it for as long as the
//! app runs, so a permission given meanwhile only counts after a restart.

/// Whether this process may capture the screen. Never asks the user.
#[must_use]
#[cfg(target_os = "macos")]
pub fn granted() -> bool {
    objc2_core_graphics::CGPreflightScreenCaptureAccess()
}

/// Whether this process may capture the screen. Never asks the user.
#[must_use]
#[cfg(not(target_os = "macos"))]
pub const fn granted() -> bool {
    true
}

/// Adds the app to the list in System Settings, where the user can allow it.
/// macOS also shows a dialog of its own about that, the first time only.
#[cfg(target_os = "macos")]
pub fn request() {
    objc2_core_graphics::CGRequestScreenCaptureAccess();
}

/// Adds the app to the list in System Settings, where the user can allow it.
/// macOS also shows a dialog of its own about that, the first time only.
#[cfg(not(target_os = "macos"))]
pub const fn request() {}
