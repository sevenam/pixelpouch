//! What the mouse cursor looks like and where it is.
//!
//! Screenshots come without it, so it has to be drawn into them. This only
//! reads it; `pixelpouch-capture` does the drawing.

use image::RgbImage;

#[cfg_attr(target_os = "linux", path = "x11.rs")]
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(target_os = "macos", path = "macos.rs")]
mod platform;

/// The mouse cursor at one moment.
///
/// Its picture is given as it looks on black and on white. That covers parts
/// that are see-through, and those that invert what is below them, like the
/// text cursor on Windows. In between, it changes evenly.
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    /// Left edge of the picture, in the units of the desktop: points on
    /// macOS, pixels elsewhere.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Size in the same units; the pictures can have more pixels.
    pub width: f64,
    pub height: f64,
    pub on_black: RgbImage,
    /// As large as `on_black`.
    pub on_white: RgbImage,
}

/// Why the cursor could not be read.
#[derive(Debug, thiserror::Error)]
#[error("could not read the mouse cursor: {0}")]
pub struct Error(Box<dyn std::error::Error + Send + Sync>);

impl Error {
    #[cfg_attr(windows, allow(dead_code))]
    fn new(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self(e.into())
    }
}

/// The cursor as it is now, or `None` while it is hidden.
///
/// Not for Wayland, where it isn't known.
pub fn current() -> Result<Option<Cursor>, Error> {
    platform::current()
}
