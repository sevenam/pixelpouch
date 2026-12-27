//! Annotations of screenshots (#19) and how they are cropped (#114): kept in
//! the sidecar, next to the original, which is never changed. The index only knows when they
//! were last edited, and the text in them, for searching.

use std::path::Path;
use std::time::SystemTime;

use pixelpouch_editor::Document;
use rusqlite::{OptionalExtension as _, params};

use crate::thumbs::ThumbKey;
use crate::{COLUMNS, Error, Library, Result, Screenshot, db_err, screenshot_from_row, sidecar};

/// Reads the annotations on the screenshot at `file`; none if it has none.
/// Fails if they are from a newer build or broken, and must not be
/// overwritten.
pub fn read(file: &Path) -> Result<Document> {
    let sidecar = sidecar::read(file).map_err(|e| Error::Annotations(e.to_string()))?;
    match sidecar.and_then(|s| s.annotations) {
        Some(json) => Document::from_json(json).map_err(|e| Error::Annotations(e.to_string())),
        None => Ok(Document::default()),
    }
}

impl Library {
    /// The screenshot whose file is at this path in the library, if any.
    pub fn find(&self, path: &str) -> Result<Option<Screenshot>> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM screenshots WHERE path = ?1"
            ))
            .map_err(db_err)?
            .query_row([path], screenshot_from_row)
            .optional()
            .map_err(db_err)
    }

    /// Saves the annotations on a screenshot, instead of those it had, as
    /// edited at `at`; without any, it is as if it was never edited.
    /// Returns the screenshot as it is now.
    pub fn save_annotations(
        &mut self,
        id: i64,
        document: &Document,
        at: SystemTime,
    ) -> Result<Screenshot> {
        self.check_available()?;
        // Waits for a rebuild, which reads the sidecars, and changes the ids.
        let tx = self.conn.transaction().map_err(db_err)?;
        let get = format!("SELECT {COLUMNS} FROM screenshots WHERE id = ?1");
        let before = tx
            .query_row(&get, [id], screenshot_from_row)
            .optional()
            .map_err(db_err)?
            .ok_or(Error::ScreenshotNotFound(id))?;
        let edited = (!document.is_empty()).then(|| crate::to_millis(at));
        tx.execute(
            "UPDATE screenshots SET edited_at = ?2 WHERE id = ?1",
            params![id, edited],
        )
        .map_err(db_err)?;
        let text = document.text();
        Self::set_text(&tx, "annotations", id, text.as_deref())?;
        let after = tx
            .query_row(&get, [id], screenshot_from_row)
            .map_err(db_err)?;
        let file = crate::layout::absolute(&self.root, &before.path);
        // Those there were may be broken; then it isn't known what is found.
        if read(&file).map_or(true, |old| old.crop != document.crop) {
            let crop = document.crop;
            let crop = crop.and_then(|c| c.on(before.width, before.height));
            Self::crop_text(&tx, id, crop)?;
        }
        // The sidecar is the only place they are in, so nothing is saved
        // unless this works.
        sidecar::update(&file, |s| {
            s.annotations = (*document != Document::default()).then(|| document.to_json());
            s.annotation_text = text;
            s.edited_at = after.edited_at.map(sidecar::format_time);
        })
        .map_err(|e| Error::Annotations(e.to_string()))?;
        tx.commit().map_err(db_err)?;
        // What else belongs in it, in case it was lost.
        if let Err(e) = self.write_sidecars(&[id]) {
            tracing::warn!(error = %e, id, "could not complete a sidecar");
        }
        if before.edited_at.is_some() && before.edited_at != after.edited_at {
            self.thumbs().forget(&ThumbKey::of(&before));
        }
        Ok(after)
    }
}

#[cfg(test)]
mod tests;
