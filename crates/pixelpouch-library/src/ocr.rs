//! The text recognised in screenshots (#17).
//!
//! It is kept in the index only: after a rebuild, it is recognised again.

use pixelpouch_core::ocr::RecognizedText;
use rusqlite::{OptionalExtension as _, params};

use crate::{Error, Library, Result, Search, db_err, sidecar};

impl Library {
    /// Stores the text recognised in a screenshot, which may be none, and
    /// makes it searchable, instead of what was there before.
    pub fn set_recognized_text(&mut self, id: i64, found: &RecognizedText) -> Result<()> {
        // Fails if there is no such screenshot.
        self.get(id)?;
        let words = serde_json::to_string(found).map_err(|e| Error::Ocr(e.to_string()))?;
        let text = found.text();
        let tx = self.conn.transaction().map_err(db_err)?;
        tx.execute(
            "INSERT INTO screenshot_ocr (screenshot_id, words) VALUES (?1, ?2) \
             ON CONFLICT (screenshot_id) DO UPDATE SET words = excluded.words",
            params![id, words],
        )
        .map_err(db_err)?;
        Self::set_text(&tx, "ocr", id, (!text.is_empty()).then_some(&text))?;
        tx.commit().map_err(db_err)
    }

    /// The text recognised in a screenshot; `None` if that wasn't done yet.
    pub fn recognized_text(&self, id: i64) -> Result<Option<RecognizedText>> {
        let words: Option<String> = self
            .conn
            .prepare_cached("SELECT words FROM screenshot_ocr WHERE screenshot_id = ?1")
            .map_err(db_err)?
            .query_row([id], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        words
            .map(|w| serde_json::from_str(&w).map_err(|e| sidecar::json_error(&e).into()))
            .transpose()
    }

    /// The ids of the screenshots whose text wasn't recognised yet, newest
    /// first.
    pub fn without_recognized_text(&self) -> Result<Vec<i64>> {
        self.conn
            .prepare(
                "SELECT id FROM screenshots s WHERE NOT EXISTS \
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
