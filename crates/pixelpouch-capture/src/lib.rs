//! PixelPouch capture subsystem.
//!
//! [`CaptureBackend`] is the platform abstraction for grabbing pixels from
//! the screen: enumerate monitors and windows, capture a monitor, or capture
//! an arbitrary rectangle of the virtual desktop. [`default_backend`] returns
//! the implementation for the current platform.
//!
//! [`region`] holds the frozen desktop and selection logic behind region
//! capture, and [`window`] finds the window under the cursor for window
//! capture.
//!
//! On Wayland, where apps can't read the screen, [`session`] tells the app
//! so and [`portal`] captures through the desktop portal instead.
//!
//! On macOS the user has to allow capturing; see [`permission`].
//!
//! Coordinates are explained in [`geometry`].

pub mod backend;
mod cursor;
pub mod geometry;
pub mod permission;
pub mod portal;
pub mod region;
pub mod session;
pub mod window;
#[cfg(target_os = "linux")]
mod x11;
mod xcap_backend;

pub use backend::{Capture, CaptureBackend, CaptureOptions, CapturedWindow};
pub use cursor::draw as draw_cursor;
pub use geometry::{MonitorId, MonitorInfo, Point, Rect, Size, WindowId, WindowInfo};
pub use image::RgbaImage;
pub use pixelpouch_core::{Error, Result};
pub use region::{FrozenDesktop, FrozenMonitor, Handle, Hit, RegionSelector};
pub use session::DisplayServer;
pub use window::{WindowPicker, WindowTarget};
pub use xcap_backend::XcapBackend;

/// The capture backend for the current platform.
#[must_use]
pub fn default_backend() -> impl CaptureBackend {
    XcapBackend::new()
}
