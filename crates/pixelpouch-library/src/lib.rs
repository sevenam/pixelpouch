//! The screenshot library: image files under a library folder, and a SQLite
//! index of them for fast browsing and search.
//!
//! Files are laid out as `YYYY/MM/YYYY-MM-DD_HH-MM-SS_<app>.<ext>` (see
//! [`layout`]) and are never modified once written. The index lives in
//! `.pixelpouch/index.sqlite` inside the library folder, so the library can
//! be moved as one folder. It holds nothing that can't be recovered from
//! the files and their sidecars, so it can be rebuilt.
//!
//! Screenshots have an optional category and any number of tags
//! ([`labels`]). Those are kept in the index for browsing, and also in a
//! JSON sidecar next to each file and in `.pixelpouch/labels.json`
//! ([`sidecar`]), which [`Library::restore_labels`] reads back after an
//! index rebuild.
//!
//! [`search`] finds screenshots by words and filters, through a full-text
//! index in the same database. That includes the text recognised in a
//! screenshot, once [`Library::set_recognized_text`] has stored it.
//!
//! [`Library`] is the synchronous API. [`Writer`] runs saves on a
//! background thread so a capture never blocks the UI. [`thumbs`] keeps a
//! cache of thumbnails under `.pixelpouch/thumbs`, made on capture and on
//! demand.

pub mod labels;
pub mod layout;
mod ocr;
mod schema;
pub mod search;
pub mod sidecar;
pub mod thumbs;
mod view;
mod writer;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use image::RgbaImage;
use pixelpouch_core::settings::ImageFormat;
use rusqlite::{Connection, OptionalExtension as _, Row, params};

pub use image;
pub use labels::{Kind, Label, PALETTE, RestoreReport, Rgb, Rule};
pub use pixelpouch_core::ocr::{RecognizedText, RecognizedWord};
pub use pixelpouch_core::settings::{GroupBy, SortBy};
pub use pixelpouch_core::{Error, Result};
pub use schema::SCHEMA_VERSION;
pub use search::Search;
pub use view::{CategoryFilter, Group, Order, ViewQuery};
pub use writer::{SaveResult, Writer};

/// Folder inside the library root that holds the index.
pub const INDEX_DIR: &str = ".pixelpouch";
/// File name of the index database inside [`INDEX_DIR`].
pub const INDEX_FILE: &str = "index.sqlite";

/// How long a connection waits for another one's write lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// How many captures in the same second get a numbered name before giving up.
const MAX_SAME_NAME: u32 = 1000;

#[allow(clippy::needless_pass_by_value)] // used as `map_err(db_err)`
fn db_err(e: rusqlite::Error) -> Error {
    Error::Database(e.to_string())
}

/// How a screenshot was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureMode {
    Region,
    Window,
    FullScreen,
}

impl CaptureMode {
    /// The name stored in the index and used in file names of captures
    /// without a source app.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::Window => "window",
            Self::FullScreen => "screen",
        }
    }

    /// Parses [`CaptureMode::as_str`]'s output.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "region" => Some(Self::Region),
            "window" => Some(Self::Window),
            "screen" => Some(Self::FullScreen),
            _ => None,
        }
    }
}

/// A capture to add to the library.
#[derive(Clone)]
pub struct NewCapture {
    pub image: RgbaImage,
    /// When the screen was captured.
    pub captured_at: SystemTime,
    pub mode: CaptureMode,
    /// Application that owned the captured window, if known.
    pub source_app: Option<String>,
    /// Title of the captured window, if known.
    pub window_title: Option<String>,
}

impl std::fmt::Debug for NewCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the pixels.
        f.debug_struct("NewCapture")
            .field("size", &self.image.dimensions())
            .field("captured_at", &self.captured_at)
            .field("mode", &self.mode)
            .field("source_app", &self.source_app)
            .field("window_title", &self.window_title)
            .finish()
    }
}

/// Index entry for a file already on disk; what [`Library::insert`] takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Relative to the library root, '/'-separated.
    pub path: String,
    pub captured_at: SystemTime,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub source_app: Option<String>,
    pub window_title: Option<String>,
    pub mode: CaptureMode,
    /// BLAKE3 of the file's bytes, lowercase hex.
    pub content_hash: String,
    pub favourite: bool,
    pub edited_at: Option<SystemTime>,
    /// Id of its category, if it has one.
    pub category: Option<i64>,
}

/// A screenshot in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screenshot {
    pub id: i64,
    pub record: Record,
}

impl std::ops::Deref for Screenshot {
    type Target = Record;
    fn deref(&self) -> &Record {
        &self.record
    }
}

/// Where a page of results starts: after this screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    captured_at: i64,
    id: i64,
}

/// A request for one page of screenshots, newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageQuery {
    /// `None` for the first page, else the previous page's [`Page::next`].
    pub after: Option<Cursor>,
    pub limit: u32,
}

/// One page of screenshots, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub items: Vec<Screenshot>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<Cursor>,
}

fn to_millis(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

fn from_millis(ms: i64) -> SystemTime {
    let d = Duration::from_millis(ms.unsigned_abs());
    if ms >= 0 {
        SystemTime::UNIX_EPOCH + d
    } else {
        SystemTime::UNIX_EPOCH - d
    }
}

const COLUMNS: &str = "id, path, captured_at, width, height, file_size, source_app, \
                       window_title, capture_mode, content_hash, favourite, edited_at, \
                       category_id";

fn screenshot_from_row(row: &Row<'_>) -> rusqlite::Result<Screenshot> {
    let mode: String = row.get(8)?;
    let mode = CaptureMode::from_name(&mode).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            8,
            rusqlite::types::Type::Text,
            format!("unknown capture mode {mode:?}").into(),
        )
    })?;
    Ok(Screenshot {
        id: row.get(0)?,
        record: Record {
            path: row.get(1)?,
            captured_at: from_millis(row.get(2)?),
            width: row.get(3)?,
            height: row.get(4)?,
            file_size: row.get::<_, i64>(5)?.try_into().unwrap_or_default(),
            source_app: row.get(6)?,
            window_title: row.get(7)?,
            mode,
            content_hash: row.get(9)?,
            favourite: row.get(10)?,
            edited_at: row.get::<_, Option<i64>>(11)?.map(from_millis),
            category: row.get(12)?,
        },
    })
}

/// An open library: its root folder and a connection to its index.
///
/// Each `Library` has its own connection; open one per thread. The index is
/// in WAL mode, so readers and the writer don't block each other.
#[derive(Debug)]
pub struct Library {
    root: PathBuf,
    conn: Connection,
}

impl Library {
    /// Opens the library at `root`, creating the folder and its index if
    /// needed and bringing the index's schema up to date.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let index_dir = root.join(INDEX_DIR);
        std::fs::create_dir_all(&index_dir)?;
        let conn = Connection::open(index_dir.join(INDEX_FILE)).map_err(db_err)?;
        Self::setup(root, conn)
    }

    /// A library at `root` whose index is in memory only, for tests.
    pub fn open_in_memory(root: impl Into<PathBuf>) -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        Self::setup(root.into(), conn)
    }

    fn setup(root: PathBuf, mut conn: Connection) -> Result<Self> {
        conn.busy_timeout(BUSY_TIMEOUT).map_err(db_err)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))
            .map_err(db_err)?;
        // With WAL, NORMAL is safe against corruption; a power cut may lose
        // the last commits, which a rescan (#18) recovers from the files.
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_err)?;
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(db_err)?;
        schema::migrate(&mut conn)?;
        Ok(Self { root, conn })
    }

    /// The library folder.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The library's thumbnail cache.
    #[must_use]
    pub fn thumbs(&self) -> thumbs::ThumbCache {
        thumbs::ThumbCache::new(&self.root)
    }

    /// Absolute path of a screenshot's file.
    #[must_use]
    pub fn file_path(&self, screenshot: &Record) -> PathBuf {
        layout::absolute(&self.root, &screenshot.path)
    }

    /// Encodes a capture, writes it into the library folder and indexes it.
    /// A [`Rule`] for its source app puts it in that category.
    ///
    /// This does the slow work (encoding); call it through a [`Writer`]
    /// from UI code.
    pub fn save(&self, capture: &NewCapture, format: ImageFormat) -> Result<Screenshot> {
        let bytes = layout::encode(&capture.image, format)?;
        let label = capture
            .source_app
            .as_deref()
            .filter(|app| !layout::sanitize_label(app).is_empty())
            .unwrap_or(capture.mode.as_str());
        let path = self.write_unique(capture.captured_at, label, format, &bytes)?;
        let category = match capture.source_app.as_deref() {
            Some(app) => self.rule_for(app)?,
            None => None,
        };
        let record = Record {
            path,
            captured_at: capture.captured_at,
            width: capture.image.width(),
            height: capture.image.height(),
            file_size: bytes.len() as u64,
            source_app: capture.source_app.clone(),
            window_title: capture.window_title.clone(),
            mode: capture.mode,
            content_hash: blake3::hash(&bytes).to_hex().to_string(),
            favourite: false,
            edited_at: None,
            category,
        };
        // The file is safely on disk even if indexing fails; a rescan (#18)
        // picks it up.
        let id = self.insert(&record)?;
        if category.is_some()
            && let Err(e) = self.write_sidecars(&[id])
        {
            tracing::warn!(error = %e, id, "could not write the sidecar of a new capture");
        }
        Ok(Screenshot { id, record })
    }

    /// Writes `bytes` under the first free name for this second and returns
    /// its relative path.
    fn write_unique(
        &self,
        captured_at: SystemTime,
        label: &str,
        format: ImageFormat,
        bytes: &[u8],
    ) -> Result<String> {
        for n in 1..=MAX_SAME_NAME {
            let relative = format!(
                "{}.{}",
                layout::relative_stem(captured_at, label, n),
                format.extension()
            );
            match layout::write_new(&layout::absolute(&self.root, &relative), bytes) {
                Ok(()) => return Ok(relative),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "too many captures with the same name",
        )
        .into())
    }

    /// Adds an index entry for a file that is already in the library folder.
    /// Returns its id.
    pub fn insert(&self, record: &Record) -> Result<i64> {
        Self::insert_with(&self.conn, record)
    }

    /// Adds many index entries in one transaction, much faster than
    /// [`Library::insert`] in a loop. Returns their ids.
    pub fn insert_batch(&mut self, records: &[Record]) -> Result<Vec<i64>> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let ids = records
            .iter()
            .map(|r| Self::insert_with(&tx, r))
            .collect::<Result<_>>()?;
        tx.commit().map_err(db_err)?;
        Ok(ids)
    }

    fn insert_with(conn: &Connection, r: &Record) -> Result<i64> {
        let mut stmt = conn
            .prepare_cached(
                "INSERT INTO screenshots (path, captured_at, width, height, file_size, \
                 source_app, window_title, capture_mode, content_hash, favourite, edited_at, \
                 name, category_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )
            .map_err(db_err)?;
        stmt.execute(params![
            r.path,
            to_millis(r.captured_at),
            r.width,
            r.height,
            i64::try_from(r.file_size).unwrap_or(i64::MAX),
            r.source_app,
            r.window_title,
            r.mode.as_str(),
            r.content_hash,
            r.favourite,
            r.edited_at.map(to_millis),
            r.path.rsplit('/').next().unwrap_or_default(),
            r.category,
        ])
        .map_err(db_err)?;
        Ok(conn.last_insert_rowid())
    }

    /// The screenshot with this id.
    pub fn get(&self, id: i64) -> Result<Screenshot> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM screenshots WHERE id = ?1"))
            .map_err(db_err)?;
        stmt.query_row([id], screenshot_from_row)
            .optional()
            .map_err(db_err)?
            .ok_or(Error::ScreenshotNotFound(id))
    }

    /// How many screenshots the library holds.
    pub fn count(&self) -> Result<u64> {
        self.conn
            .query_row("SELECT count(*) FROM screenshots", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|n| n.try_into().unwrap_or_default())
            .map_err(db_err)
    }

    /// One page of screenshots, newest first.
    ///
    /// Pages are keyed on the last item seen rather than an offset, so each
    /// one is an index seek however deep into the library it is, and
    /// captures added meanwhile don't shift later pages.
    pub fn page(&self, query: &PageQuery) -> Result<Page> {
        let limit = i64::from(query.limit);
        let items: Vec<Screenshot> = if let Some(after) = query.after {
            let mut stmt = self
                .conn
                .prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM screenshots \
                     WHERE (captured_at, id) < (?1, ?2) \
                     ORDER BY captured_at DESC, id DESC LIMIT ?3"
                ))
                .map_err(db_err)?;
            stmt.query_map(
                params![after.captured_at, after.id, limit],
                screenshot_from_row,
            )
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
        } else {
            let mut stmt = self
                .conn
                .prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM screenshots \
                     ORDER BY captured_at DESC, id DESC LIMIT ?1"
                ))
                .map_err(db_err)?;
            stmt.query_map([limit], screenshot_from_row)
                .map_err(db_err)?
                .collect::<rusqlite::Result<_>>()
        }
        .map_err(db_err)?;
        let next = (items.len() == query.limit as usize && query.limit > 0)
            .then(|| items.last())
            .flatten()
            .map(|s| Cursor {
                captured_at: to_millis(s.captured_at),
                id: s.id,
            });
        Ok(Page { items, next })
    }

    /// Marks or unmarks a screenshot as a favourite.
    pub fn set_favourite(&self, id: i64, favourite: bool) -> Result<()> {
        let changed = self
            .conn
            .execute(
                "UPDATE screenshots SET favourite = ?2 WHERE id = ?1",
                params![id, favourite],
            )
            .map_err(db_err)?;
        if changed == 0 {
            return Err(Error::ScreenshotNotFound(id));
        }
        Ok(())
    }

    /// Deletes a screenshot's file and its index entry.
    ///
    /// The file goes first: if it can't be removed the entry stays, so the
    /// index never loses track of a file that is still there. A file that
    /// is already gone is not an error. (Moving to the trash instead is #18.)
    pub fn delete(&self, id: i64) -> Result<()> {
        let screenshot = self.get(id)?;
        match std::fs::remove_file(self.file_path(&screenshot)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        // Its tags go with it (ON DELETE CASCADE).
        self.conn
            .execute("DELETE FROM screenshots WHERE id = ?1", [id])
            .map_err(db_err)?;
        if let Err(e) = sidecar::remove(&self.file_path(&screenshot)) {
            tracing::warn!(error = %e, id, "could not remove the sidecar");
        }
        // Identical files share a thumbnail, so it goes with the last one.
        let shared: bool = self
            .conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM screenshots WHERE content_hash = ?1)",
                [&screenshot.content_hash],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !shared && let Err(e) = self.thumbs().remove(&screenshot.content_hash) {
            // Only space is lost; the thumbnail is never shown again.
            tracing::warn!(error = %e, id, "could not remove thumbnail");
        }
        Ok(())
    }

    /// SQLite's plan for the page query, for tests and benchmarks.
    #[doc(hidden)]
    pub fn explain_page_query(&self, after: bool) -> Result<String> {
        let sql = if after {
            format!(
                "EXPLAIN QUERY PLAN SELECT {COLUMNS} FROM screenshots \
                 WHERE (captured_at, id) < (0, 0) ORDER BY captured_at DESC, id DESC LIMIT 100"
            )
        } else {
            format!(
                "EXPLAIN QUERY PLAN SELECT {COLUMNS} FROM screenshots \
                 ORDER BY captured_at DESC, id DESC LIMIT 100"
            )
        };
        let mut stmt = self.conn.prepare(&sql).map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;
        Ok(rows.join("\n"))
    }
}

#[cfg(test)]
mod tests;
