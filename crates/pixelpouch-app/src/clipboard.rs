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
    fn open(&mut self) -> Result<&mut arboard::Clipboard, String> {
        Ok(match &mut self.inner {
            Some(c) => c,
            slot @ None => slot.insert(arboard::Clipboard::new().map_err(|e| e.to_string())?),
        })
    }

    /// Puts files on the clipboard, to paste into a file manager or an app
    /// that takes files.
    pub fn copy_files(&mut self, files: &[std::path::PathBuf]) -> Result<(), String> {
        self.open()?
            .set()
            .file_list(files)
            .map_err(|e| e.to_string())
    }

    pub fn copy_text(&mut self, text: String) -> Result<(), String> {
        self.open()?.set_text(text).map_err(|e| e.to_string())
    }

    pub fn copy_image(&mut self, image: &RgbaImage) -> Result<(), String> {
        self.open()?
            .set_image(arboard::ImageData {
                width: image.width() as usize,
                height: image.height() as usize,
                bytes: image.as_raw().into(),
            })
            .map_err(|e| e.to_string())
    }
}
