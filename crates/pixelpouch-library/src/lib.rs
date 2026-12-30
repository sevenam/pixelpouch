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
//! A screenshot can have a note ([`Library::set_note`]), which is in its
//! sidecar too, and is searched.
//!
//! [`annotations`] made in the editor are objects in the sidecar; copies and
//! thumbnails have them drawn in, the original file never does.
//!
//! Videos (#149) are in the library too, as entries with a
//! [`Record::duration`]. What is said of screenshots here goes for them as
//! well, except that they have no annotations and no recognised text.
//!
//! [`Library::scan`] brings the index in line with the files when they were
//! changed outside the app, and [`Library::rebuild`] makes it anew from the
//! files and sidecars. [`relocate`] moves a library to another folder.
//!
//! [`Library`] is the synchronous API. [`Writer`] runs saves on a
//! background thread so a capture never blocks the UI. [`thumbs`] keeps a
//! cache of thumbnails under `.pixelpouch/thumbs`, made on capture and on
//! demand.

pub mod annotations;
pub mod labels;
pub mod layout;
mod notes;
mod ocr;
pub mod png;
pub mod relocate;
mod scan;
mod schema;
pub mod search;
pub mod sidecar;
pub mod thumbs;
mod trash_can;
mod view;
mod writer;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use image::RgbaImage;
use pixelpouch_core::settings::ImageFormat;
use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior, params};

pub use image;
pub use labels::{Kind, Label, PALETTE, RestoreReport, Rgb, Rule};
pub use pixelpouch_core::ocr::{RecognizedText, RecognizedWord};
pub use pixelpouch_core::settings::{GroupBy, SortBy};
pub use pixelpouch_core::{Error, Result};
pub use scan::{ImportReport, RebuildReport, ScanReport, Task};
pub use schema::SCHEMA_VERSION;
pub use search::Search;
pub use trash_can::{Deleted, move_to_trash};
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
    /// It wasn't taken by PixelPouch: it was imported, or put in the
    /// library folder by something else.
    Imported,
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
            Self::Imported => "imported",
        }
    }

    /// Parses [`CaptureMode::as_str`]'s output.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "region" => Some(Self::Region),
            "window" => Some(Self::Window),
            "screen" => Some(Self::FullScreen),
            "imported" => Some(Self::Imported),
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

/// A finished recording to add to the library.
#[derive(Debug, Clone)]
pub struct NewVideo {
    /// The file it is in, whose extension says what kind of video it is.
    pub file: PathBuf,
    /// When it was started.
    pub captured_at: SystemTime,
    pub mode: CaptureMode,
    /// Application that owned the recorded window, if known.
    pub source_app: Option<String>,
    /// Title of the recorded window, if known.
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
    /// How long it is, if it is a video; zero if its file doesn't say.
    /// `None` for a screenshot.
    pub duration: Option<Duration>,
}

impl Record {
    #[must_use]
    pub fn is_video(&self) -> bool {
        self.duration.is_some()
    }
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

fn duration_millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

const COLUMNS: &str = "id, path, captured_at, width, height, file_size, source_app, \
                       window_title, capture_mode, content_hash, favourite, edited_at, \
                       category_id, duration_ms";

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
            duration: row
                .get::<_, Option<i64>>(13)?
                .map(|ms| Duration::from_millis(ms.try_into().unwrap_or_default())),
        },
    })
}

/// What [`Library::insert_with`] does about an entry with the same path.
#[derive(Debug, Clone, Copy)]
enum OnConflict {
    Fail,
    Keep,
    Replace,
}

impl OnConflict {
    fn clause(self) -> &'static str {
        match self {
            Self::Fail => "",
            Self::Keep => "ON CONFLICT (path) DO NOTHING",
            Self::Replace => {
                "ON CONFLICT (path) DO UPDATE SET captured_at = excluded.captured_at, \
                 width = excluded.width, height = excluded.height, \
                 file_size = excluded.file_size, source_app = excluded.source_app, \
                 window_title = excluded.window_title, capture_mode = excluded.capture_mode, \
                 content_hash = excluded.content_hash, category_id = excluded.category_id, \
                 modified_at = excluded.modified_at, duration_ms = excluded.duration_ms, \
                 in_sidecar = 0"
            }
        }
    }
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

    /// Opens a library that was there before, for when a new one must not be
    /// made by accident because the drive it is on isn't connected. An index
    /// that is gone is still made anew if there are any files.
    pub fn open_existing(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        if !Self::is_available(&root) {
            return Err(Error::LibraryUnavailable(root));
        }
        Self::open(root)
    }

    /// Whether there is a library at `root`, or files to make one of.
    #[must_use]
    pub fn is_available(root: &Path) -> bool {
        Self::has_index(root)
            || std::fs::read_dir(root).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|e| e.file_name() != std::ffi::OsStr::new(INDEX_DIR))
            })
    }

    /// Whether the index of the library at `root` is there. While a library
    /// is open, `false` means that its folder went away.
    #[must_use]
    pub fn has_index(root: &Path) -> bool {
        root.join(INDEX_DIR).join(INDEX_FILE).is_file()
    }

    /// Moves an index that can't be opened out of the way, so the next
    /// [`Library::open`] makes a new one, to be filled by
    /// [`Library::scan`]. No connection to it may be open.
    pub fn set_index_aside(root: &Path) -> Result<()> {
        let dir = root.join(INDEX_DIR);
        // The log first: with a new index of the same name, it would be
        // taken for that one's.
        for suffix in ["-wal", "-shm", ""] {
            let name = format!("{INDEX_FILE}{suffix}");
            match std::fs::rename(dir.join(&name), dir.join(format!("{name}.bak"))) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Fails if this library's folder went away since it was opened.
    fn check_available(&self) -> Result<()> {
        let in_memory = self.conn.path().is_none_or(str::is_empty);
        if in_memory || Self::has_index(&self.root) {
            Ok(())
        } else {
            Err(Error::LibraryUnavailable(self.root.clone()))
        }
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
        // the last commits, which a rescan recovers from the files.
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_err)?;
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(db_err)?;
        // Taking the write lock up front waits for another connection's
        // transaction; taking it after a read would fail at once instead.
        conn.set_transaction_behavior(TransactionBehavior::Immediate);
        let is_new = schema::version(&conn)? == 0;
        schema::migrate(&mut conn)?;
        let mut library = Self { root, conn };
        if is_new {
            // The index may have been deleted. Without this, the next change
            // to a category or tag would write a `labels.json` without the
            // ones there were.
            library.restore_definitions()?;
        }
        Ok(library)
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
        // Or the file would go into the folder a drive is mounted on.
        self.check_available()?;
        let bytes = layout::encode(&capture.image, format)?;
        let label = label(capture.source_app.as_deref(), capture.mode);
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
            duration: None,
        };
        self.index_new(record)
    }

    /// Indexes a file that was just written.
    fn index_new(&self, record: Record) -> Result<Screenshot> {
        // The file is safely on disk even if indexing fails; a rescan picks
        // it up. One running now may have done so already, with less to go
        // by.
        let modified = scan::modified_at(&self.file_path(&record));
        let id = Self::insert_with(&self.conn, &record, modified, OnConflict::Replace)?
            .ok_or_else(|| Error::Database("the capture was not indexed".into()))?;
        if let Err(e) = self.write_sidecars(&[id]) {
            tracing::warn!(error = %e, id, "could not write the sidecar of a new capture");
        }
        Ok(Screenshot { id, record })
    }

    /// Copies a recording into the library folder and indexes it, like
    /// [`Self::save`].
    pub fn save_video(&self, video: &NewVideo) -> Result<Screenshot> {
        self.check_available()?;
        let mut record = scan::describe_file(&video.file)?;
        let label = label(video.source_app.as_deref(), video.mode);
        let extension = video
            .file
            .extension()
            .map_or("mp4".into(), |e| e.to_string_lossy().to_ascii_lowercase());
        record.path = self.write_free_name(
            |path| layout::copy_new(path, &video.file),
            |n| {
                format!(
                    "{}.{extension}",
                    layout::relative_stem(video.captured_at, label, n)
                )
            },
        )?;
        record.captured_at = video.captured_at;
        record.mode = video.mode;
        record.source_app.clone_from(&video.source_app);
        record.window_title.clone_from(&video.window_title);
        if let Some(app) = &video.source_app {
            record.category = self.rule_for(app)?;
        }
        self.index_new(record)
    }

    /// Copies what was made of the video with this id by trimming it into the
    /// library folder, next to that one, and indexes it. It started at
    /// `start` of the other one, and gets its category, tags and note.
    pub fn save_trimmed(&mut self, file: &Path, of: i64, start: Duration) -> Result<Screenshot> {
        self.check_available()?;
        let original = self.get(of)?;
        let note = self.note(of)?;
        let tags = self.tags_of(&[of])?.remove(&of).unwrap_or_default();
        let mut record = scan::describe_file(file)?;
        let extension = file
            .extension()
            .map_or("mp4".into(), |e| e.to_string_lossy().to_ascii_lowercase());
        let stem = original
            .path
            .rsplit_once('.')
            .map_or(original.path.as_str(), |(stem, _)| stem);
        record.path = self.write_free_name(
            |path| layout::copy_new(path, file),
            |n| match n {
                1 => format!("{stem}-trimmed.{extension}"),
                n => format!("{stem}-trimmed-{n}.{extension}"),
            },
        )?;
        // So it is also next to that one if sorted by time.
        record.captured_at = original.captured_at + start;
        record.mode = original.mode;
        record.source_app.clone_from(&original.source_app);
        record.window_title.clone_from(&original.window_title);
        record.category = original.category;
        let saved = self.index_new(record)?;
        // The video is there, whatever becomes of these.
        let labelled = self
            .add_tags(&[saved.id], &tags)
            .and_then(|()| note.map_or(Ok(()), |note| self.set_note(saved.id, &note)));
        if let Err(e) = labelled {
            tracing::warn!(error = %e, id = saved.id, "could not copy the tags and the note");
        }
        Ok(saved)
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
        self.write_free_name(
            |path| layout::write_new(path, bytes),
            |n| {
                format!(
                    "{}.{}",
                    layout::relative_stem(captured_at, label, n),
                    format.extension()
                )
            },
        )
    }

    /// Has `write` make a file under the first free one of the relative paths
    /// `name(1)`, `name(2)`, … and returns it.
    fn write_free_name(
        &self,
        write: impl Fn(&Path) -> std::io::Result<()>,
        name: impl Fn(u32) -> String,
    ) -> Result<String> {
        for n in 1..=MAX_SAME_NAME {
            let relative = name(n);
            match write(&layout::absolute(&self.root, &relative)) {
                Ok(()) => return Ok(relative),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "too many files with the same name",
        )
        .into())
    }

    /// Adds an index entry for a file that is already in the library folder.
    /// Returns its id.
    pub fn insert(&self, record: &Record) -> Result<i64> {
        Self::insert_with(&self.conn, record, None, OnConflict::Fail).map(Option::unwrap_or_default)
    }

    /// Adds many index entries in one transaction, much faster than
    /// [`Library::insert`] in a loop. Returns their ids.
    pub fn insert_batch(&mut self, records: &[Record]) -> Result<Vec<i64>> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let ids = records
            .iter()
            .map(|r| {
                Self::insert_with(&tx, r, None, OnConflict::Fail).map(Option::unwrap_or_default)
            })
            .collect::<Result<_>>()?;
        tx.commit().map_err(db_err)?;
        Ok(ids)
    }

    /// Adds an index entry; `None` if there is one for the path already and
    /// that was to be kept.
    fn insert_with(
        conn: &Connection,
        r: &Record,
        modified_at: Option<i64>,
        on_conflict: OnConflict,
    ) -> Result<Option<i64>> {
        let mut stmt = conn
            .prepare_cached(&format!(
                "INSERT INTO screenshots (path, captured_at, width, height, file_size, \
                 source_app, window_title, capture_mode, content_hash, favourite, edited_at, \
                 name, category_id, modified_at, duration_ms) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15) \
                 {} RETURNING id",
                on_conflict.clause()
            ))
            .map_err(db_err)?;
        stmt.query_row(
            params![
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
                modified_at,
                r.duration.map(duration_millis),
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)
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

    /// How many of those in the library are videos.
    pub fn count_videos(&self) -> Result<u64> {
        self.conn
            .query_row("SELECT count(duration_ms) FROM screenshots", [], |r| {
                r.get::<_, i64>(0)
            })
            .map(|n| n.try_into().unwrap_or_default())
            .map_err(db_err)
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
            stmt.query_map(params![limit], screenshot_from_row)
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
        self.write_sidecars(&[id])
    }

    /// Deletes a screenshot's file for good, and its index entry; see
    /// [`Library::trash`] to move it to the trash instead.
    ///
    /// The file goes first: if it can't be removed the entry stays, so the
    /// index never loses track of a file that is still there. A file that
    /// is already gone is not an error.
    pub fn delete(&self, id: i64) -> Result<()> {
        let screenshot = self.get(id)?;
        match std::fs::remove_file(self.file_path(&screenshot)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if let Err(e) = sidecar::remove(&self.file_path(&screenshot)) {
            tracing::warn!(error = %e, id, "could not remove the sidecar");
        }
        self.remove_entry(id)
    }

    /// Removes the index entry of a screenshot whose file is gone, and its
    /// thumbnail.
    fn remove_entry(&self, id: i64) -> Result<()> {
        // Its tags go with it (ON DELETE CASCADE).
        let hash: Option<String> = self
            .conn
            .prepare_cached("DELETE FROM screenshots WHERE id = ?1 RETURNING content_hash")
            .map_err(db_err)?
            .query_row([id], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        hash.map_or(Ok(()), |hash| self.remove_unused_thumbnail(&hash))
    }

    /// Removes the thumbnail for a content hash unless a screenshot still
    /// has it: identical files share one.
    fn remove_unused_thumbnail(&self, content_hash: &str) -> Result<()> {
        let shared: bool = self
            .conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM screenshots WHERE content_hash = ?1)",
                [content_hash],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !shared && let Err(e) = self.thumbs().remove(content_hash) {
            // Only space is lost; the thumbnail is never shown again.
            tracing::warn!(error = %e, "could not remove thumbnail");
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

/// What a new file is called after: the app it shows, or else how it was
/// taken.
fn label(source_app: Option<&str>, mode: CaptureMode) -> &str {
    source_app
        .filter(|app| !layout::sanitize_label(app).is_empty())
        .unwrap_or(mode.as_str())
}

#[cfg(test)]
mod tests;
