//! Notes about screenshots (#75): plain text that is kept with a
//! screenshot, but isn't on it. They are in the index, for searching, and in
//! the sidecar, for rebuilding that.

use rusqlite::{OptionalExtension as _, params};

use crate::{Error, Library, Result, db_err};

impl Library {
    /// The note about a screenshot, if it has one.
    pub fn note(&self, id: i64) -> Result<Option<String>> {
        self.conn
            .prepare_cached("SELECT note FROM screenshot_texts WHERE screenshot_id = ?1")
            .map_err(db_err)?
            .query_row([id], |r| r.get(0))
            .optional()
            .map_err(db_err)
            .map(Option::flatten)
    }

    /// Changes the note about a screenshot; a blank one removes it.
    pub fn set_note(&mut self, id: i64, note: &str) -> Result<()> {
        self.check_available()?;
        let note = Some(note).filter(|n| !n.trim().is_empty());
        let tx = self.conn.transaction().map_err(db_err)?;
        let changed = tx
            .execute(
                "UPDATE screenshots SET in_sidecar = 0 WHERE id = ?1",
                params![id],
            )
            .map_err(db_err)?;
        if changed == 0 {
            return Err(Error::ScreenshotNotFound(id));
        }
        Self::set_text(&tx, "note", id, note)?;
        tx.commit().map_err(db_err)?;
        // It is saved by now, and the next rescan tries this again.
        if let Err(e) = self.write_sidecars(&[id]) {
            tracing::warn!(error = %e, id, "could not write a note to the sidecar");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
