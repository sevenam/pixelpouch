//! The image editor: annotations are objects on top of a screenshot, never
//! pixels painted into it.
//!
//! - [`document`] is the model: an ordered list of objects, and the JSON it
//!   is saved as.
//! - [`editor`] is what the pointer and keys do to it: selecting, moving,
//!   resizing, reordering and drawing, and undoing that. It knows nothing
//!   of the UI toolkit.
//! - [`crop`] is the part of the screenshot that is shown.
//! - [`freehand`] smooths the lines drawn by hand.
//! - [`text`] lays out the text among them.
//! - [`render`] draws it. The screen and flattened copies both get their
//!   pixels there, in the same tiles, so they can't differ.
//!
//! Coordinates are in pixels of the screenshot, from its top left corner, also
//! if it is cropped.

mod clip;
pub mod crop;
pub mod document;
pub mod editor;
mod frame;
pub mod freehand;
pub mod geometry;
mod history;
pub mod render;
pub mod text;
mod typing;

pub use crop::Crop;
pub use document::{Color, Document, Ends, Head, Look, Object, Shape, Style};
pub use editor::{Change, Editor, Handle, Hover, Tool};
pub use freehand::Freehand;
pub use geometry::{Point, Rect};
pub use pixelpouch_core::{Error, Result};
pub use text::{Lettering, Text};
pub use typing::Step;
