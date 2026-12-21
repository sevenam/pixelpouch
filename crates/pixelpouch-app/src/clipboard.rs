//! Copying captures to the system clipboard.

use pixelpouch_capture::RgbaImage;

/// The clipboard. Kept for the app's lifetime: on X11 the owner of a
/// clipboard selection has to stay around to hand it out.
#[derive(Default)]
pub struct Clipboard {
    inner: Option<arboard::Clipboard>,
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clipboard")
            .field("open", &self.inner.is_some())
            .finish()
    }
}

impl Clipboard {
    pub fn copy_image(&mut self, image: &RgbaImage) -> Result<(), String> {
        let clipboard = match &mut self.inner {
            Some(c) => c,
            slot @ None => slot.insert(arboard::Clipboard::new().map_err(|e| e.to_string())?),
        };
        clipboard
            .set_image(arboard::ImageData {
                width: image.width() as usize,
                height: image.height() as usize,
                bytes: image.as_raw().into(),
            })
            .map_err(|e| e.to_string())
    }
}
