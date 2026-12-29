//! The text recognised in screenshots (#17).
//!
//! It is kept in the index only: after a rebuild, it is recognised again.
//! That is all of the text, but only what a crop leaves can be searched and
//! copied.

use std::path::Path;

use pixelpouch_core::ocr::RecognizedText;
use pixelpouch_editor::Crop;
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::{Error, Library, Record, Result, Search, annotations, db_err, layout, sidecar};

impl Library {
    /// Stores the text recognised in a screenshot, which may be none, and
    /// makes it searchable, instead of what was there before.
    pub fn set_recognized_text(&mut self, id: i64, found: &RecognizedText) -> Result<()> {
        // Fails if there is no such screenshot.
        let screenshot = self.get(id)?;
        let words = serde_json::to_string(found).map_err(|e| Error::Ocr(e.to_string()))?;
        let tx = self.conn.transaction().map_err(db_err)?;
        // Now that nobody else can change it.
        let crop = crop_of(&self.root, &screenshot);
        tx.execute(
            "INSERT INTO screenshot_ocr (screenshot_id, words) VALUES (?1, ?2) \
             ON CONFLICT (screenshot_id) DO UPDATE SET words = excluded.words",
            params![id, words],
        )
        .map_err(db_err)?;
        set_searched(&tx, id, found.clone(), crop)?;
        tx.commit().map_err(db_err)
    }

    /// Lets only the text in `crop` be found.
    pub(crate) fn crop_text(conn: &Connection, id: i64, crop: Option<Crop>) -> Result<()> {
        match read_text(conn, id)? {
            Some(text) => set_searched(conn, id, text, crop),
            None => Ok(()),
        }
    }

    /// The text that can be seen in a screenshot, which is without what was
    /// cropped away; `None` if it wasn't recognised yet.
    pub fn visible_text(&self, id: i64) -> Result<Option<String>> {
        let Some(text) = self.recognized_text(id)? else {
            return Ok(None);
        };
        let screenshot = self.get(id)?;
        let crop = crop_of(&self.root, &screenshot);
        Ok(Some(in_crop(text, crop).text()))
    }

    /// The text recognised in a screenshot, also what was cropped away; `None`
    /// if that wasn't done yet.
    pub fn recognized_text(&self, id: i64) -> Result<Option<RecognizedText>> {
        read_text(&self.conn, id)
    }

    /// The ids of the screenshots whose text wasn't recognised yet, newest
    /// first. Videos aren't among them.
    pub fn without_recognized_text(&self) -> Result<Vec<i64>> {
        self.conn
            .prepare(
                "SELECT id FROM screenshots s WHERE duration_ms IS NULL AND NOT EXISTS \
                 (SELECT 1 FROM screenshot_ocr o WHERE o.screenshot_id = s.id) \
                 ORDER BY captured_at DESC, id DESC",
            )
            .map_err(db_err)?
            .query_map([], |r| r.get(0))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)
    }

    /// Whether the words of a search, leaving aside its filters, find this
    /// screenshot. `false` for a search without words.
    pub fn has_words_of(&self, id: i64, search: &Search) -> Result<bool> {
        let Some(query) = search.fts_query() else {
            return Ok(false);
        };
        self.conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM screenshot_search \
                 WHERE screenshot_search MATCH ?1 AND rowid = ?2)",
            )
            .map_err(db_err)?
            .query_row(params![query, id], |r| r.get(0))
            .map_err(db_err)
    }
}

fn read_text(conn: &Connection, id: i64) -> Result<Option<RecognizedText>> {
    let words: Option<String> = conn
        .prepare_cached("SELECT words FROM screenshot_ocr WHERE screenshot_id = ?1")
        .map_err(db_err)?
        .query_row([id], |r| r.get(0))
        .optional()
        .map_err(db_err)?;
    words
        .map(|w| serde_json::from_str(&w).map_err(|e| sidecar::json_error(&e).into()))
        .transpose()
}

/// Makes what is in `crop` of a screenshot's text searchable.
fn set_searched(
    conn: &Connection,
    id: i64,
    text: RecognizedText,
    crop: Option<Crop>,
) -> Result<()> {
    let text = in_crop(text, crop).text();
    Library::set_text(conn, "ocr", id, (!text.is_empty()).then_some(&text))
}

fn in_crop(text: RecognizedText, crop: Option<Crop>) -> RecognizedText {
    match crop {
        Some(c) => text.within(c.x, c.y, c.width, c.height),
        None => text,
    }
}

/// How a screenshot in the library at `root` is cropped. If that can't be
/// read, it is shown whole too.
fn crop_of(root: &Path, screenshot: &Record) -> Option<Crop> {
    // Only what was edited has a crop.
    screenshot.edited_at?;
    let document = annotations::read(&layout::absolute(root, &screenshot.path)).ok()?;
    document.crop?.on(screenshot.width, screenshot.height)
}
