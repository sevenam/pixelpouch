//! Bringing the index in line with the files in the library folder (#18):
//! rescanning after changes made outside the app, rebuilding the index from
//! nothing, and importing other folders.
//!
//! What a rescan finds is told apart by path, size and modification time;
//! only files that are new or differ in those are read. A file that went
//! missing while one with the same contents appeared was renamed, and keeps
//! everything the index knows about it.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, params};

use crate::sidecar::{self, Sidecar};
use crate::{
    CaptureMode, Error, Library, OnConflict, Record, Result, db_err, duration_millis, from_millis,
    labels, layout, to_millis,
};

/// How many files are read between two transactions.
const BATCH: usize = 64;

/// A long-running job as its caller sees it: told how far it is, and asked
/// whether to stop.
#[derive(Clone, Copy)]
pub struct Task<'a> {
    /// Called with how many of how many files are done.
    pub progress: &'a dyn Fn(usize, usize),
    /// Asked before each file; the job then ends with [`Error::Cancelled`].
    pub cancelled: &'a dyn Fn() -> bool,
}

impl std::fmt::Debug for Task<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task").finish_non_exhaustive()
    }
}

impl Task<'static> {
    /// Runs to the end, telling no one.
    pub const QUIET: Self = Self {
        progress: &|_, _| {},
        cancelled: &|| false,
    };
}

impl Task<'_> {
    pub(crate) fn check(&self) -> Result<()> {
        if (self.cancelled)() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(crate) fn step(&self, done: usize, total: usize) -> Result<()> {
        self.check()?;
        (self.progress)(done, total);
        Ok(())
    }
}

/// What [`Library::scan`] changed in the index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Files that weren't in the index.
    pub added: Vec<i64>,
    /// Those whose file is gone.
    pub removed: Vec<i64>,
    /// Those whose file has another name or folder now.
    pub renamed: Vec<i64>,
    /// Those whose file has other contents now.
    pub changed: Vec<i64>,
    /// Files that could not be read, by path in the library.
    pub unreadable: Vec<String>,
}

impl ScanReport {
    /// Whether the index is as it was.
    #[must_use]
    pub fn is_unchanged(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.renamed.is_empty()
            && self.changed.is_empty()
    }
}

/// What [`Library::rebuild`] put in the new index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RebuildReport {
    pub screenshots: usize,
    /// Files that could not be read, by path in the library.
    pub unreadable: Vec<String>,
}

/// What [`Library::import`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub added: Vec<i64>,
    /// Files that were in the library already, by their contents.
    pub duplicates: usize,
    /// Files that could not be read or copied.
    pub failed: Vec<String>,
    /// It was stopped before the end; what was added stays.
    pub cancelled: bool,
}

/// An image file in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// Relative to the folder, '/'-separated.
    pub path: String,
    pub size: u64,
    pub modified: Option<i64>,
}

/// The image files in a folder and the folders in it.
#[derive(Debug, Default)]
pub(crate) struct Walk {
    pub files: Vec<Found>,
    /// Folders that could not be read, relative and with a '/' at the end.
    pub failed: Vec<String>,
}

fn millis(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified().ok().map(to_millis)
}

/// When a file was last modified, in milliseconds since the Unix epoch.
pub(crate) fn modified_at(file: &Path) -> Option<i64> {
    std::fs::metadata(file).ok().as_ref().and_then(millis)
}

/// Finds the images and videos under `root`, leaving out hidden files and
/// folders (the index among them), links, the system's own folders, and
/// `skip`.
pub(crate) fn walk(root: &Path, skip: Option<&Path>, task: &Task<'_>) -> Result<Walk> {
    let mut out = Walk::default();
    // Prefixes of the folders still to read.
    let mut folders = vec![String::new()];
    while let Some(prefix) = folders.pop() {
        task.check()?;
        let dir = layout::absolute(root, prefix.trim_end_matches('/'));
        let entries = std::fs::read_dir(&dir).and_then(Iterator::collect::<io::Result<Vec<_>>>);
        let entries = match entries {
            Ok(entries) => entries,
            Err(e) if prefix.is_empty() => return Err(e.into()),
            Err(e) => {
                tracing::warn!(error = %e, dir = %dir.display(), "could not read a folder");
                out.failed.push(prefix);
                continue;
            }
        };
        for entry in entries {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                tracing::warn!("skipping a file whose name isn't Unicode");
                tracing::debug!(?name, "skipped");
                continue;
            };
            if name.starts_with(['.', '$']) {
                continue;
            }
            let path = format!("{prefix}{name}");
            // Doesn't follow links, so there are no loops.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let skipped =
                    skip.is_some_and(|s| std::fs::canonicalize(entry.path()).is_ok_and(|p| p == s));
                if !skipped {
                    folders.push(format!("{path}/"));
                }
            } else if kind.is_file()
                && layout::is_library_name(name)
                && let Ok(meta) = entry.metadata()
            {
                out.files.push(Found {
                    path,
                    size: meta.len(),
                    modified: millis(&meta),
                });
            }
        }
    }
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// What is read from an image or video file for the index.
struct Probe {
    size: u64,
    hash: String,
    width: u32,
    height: u32,
    /// [`Record::duration`].
    duration: Option<Duration>,
}

/// Reads an image or video file.
fn probe(file: &Path) -> Result<Probe> {
    let name = file.file_name().unwrap_or_default();
    if pixelpouch_video::is_video_name(&name.to_string_lossy()) {
        return probe_video(file);
    }
    let bytes = std::fs::read(file)?;
    let (width, height) = image::ImageReader::new(io::Cursor::new(&bytes))
        .with_guessed_format()?
        .into_dimensions()
        .map_err(|e| Error::Image(e.to_string()))?;
    Ok(Probe {
        hash: blake3::hash(&bytes).to_hex().to_string(),
        size: bytes.len() as u64,
        width,
        height,
        duration: None,
    })
}

/// Reads a video file, which may be too large to have all of it in memory.
fn probe_video(file: &Path) -> Result<Probe> {
    // First, as it fails at once for one that is still being written.
    let info = pixelpouch_video::info(file)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(std::fs::File::open(file)?)?;
    Ok(Probe {
        hash: hasher.finalize().to_hex().to_string(),
        size: hasher.count(),
        width: info.width,
        height: info.height,
        duration: Some(info.duration.unwrap_or_default()),
    })
}

/// The index entry for a file outside the library, as far as the file itself
/// tells.
pub(crate) fn describe_file(file: &Path) -> Result<Record> {
    Ok(describe("", None, &probe(file)?, None))
}

/// The index entry for a file: from its sidecar, else what its name says,
/// else as an image from elsewhere. Its category isn't filled in.
fn describe(path: &str, modified: Option<i64>, probe: &Probe, sidecar: Option<&Sidecar>) -> Record {
    let name = path.rsplit('/').next().unwrap_or_default();
    let mut record = Record {
        path: path.to_owned(),
        captured_at: modified.map_or_else(SystemTime::now, from_millis),
        width: probe.width,
        height: probe.height,
        file_size: probe.size,
        source_app: None,
        window_title: None,
        mode: CaptureMode::Imported,
        content_hash: probe.hash.clone(),
        favourite: sidecar.is_some_and(|s| s.favourite),
        edited_at: sidecar
            .and_then(|s| s.edited_at.as_deref())
            .and_then(sidecar::parse_time),
        category: None,
        duration: probe.duration,
    };
    if let Some(capture) = sidecar.and_then(|s| s.capture.as_ref())
        && let Some(at) = sidecar::parse_time(&capture.at)
    {
        record.captured_at = at;
        record.mode = CaptureMode::from_name(&capture.mode).unwrap_or(CaptureMode::Imported);
        record.source_app.clone_from(&capture.source_app);
        record.window_title.clone_from(&capture.window_title);
    } else if let Some((at, label)) = layout::parse_name(name) {
        record.captured_at = at;
        if let Some(mode) = CaptureMode::from_name(&label) {
            record.mode = mode;
        } else if !label.is_empty() {
            record.mode = CaptureMode::Window;
            record.source_app = Some(label);
        }
    }
    record
}

fn read_sidecar(file: &Path) -> Option<Sidecar> {
    sidecar::read(file)
        .inspect_err(|e| {
            tracing::warn!(error = %e, "bad sidecar");
            tracing::debug!(file = %file.display(), "bad sidecar");
        })
        .ok()
        .flatten()
}

/// What the index knows about a file before a rescan.
struct Known {
    id: i64,
    path: String,
    size: i64,
    hash: String,
    modified: Option<i64>,
}

fn known_files(conn: &Connection) -> Result<HashMap<String, Known>> {
    conn.prepare("SELECT id, path, file_size, content_hash, modified_at FROM screenshots")
        .map_err(db_err)?
        .query_map([], |r| {
            let path: String = r.get(1)?;
            Ok((
                path.clone(),
                Known {
                    id: r.get(0)?,
                    path,
                    size: r.get(2)?,
                    hash: r.get(3)?,
                    modified: r.get(4)?,
                },
            ))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)
}

/// Points an index entry at the file's new path.
fn rename(conn: &Connection, root: &Path, old: &Known, new: &Found) -> Result<()> {
    let to = layout::absolute(root, &new.path);
    let from = sidecar::path_for(&layout::absolute(root, &old.path));
    // The sidecar follows, unless whoever renamed the file saw to that.
    if from.exists()
        && !sidecar::path_for(&to).exists()
        && let Err(e) = std::fs::rename(&from, sidecar::path_for(&to))
    {
        tracing::warn!(error = %e, id = old.id, "could not move a sidecar");
    }
    conn.prepare_cached(
        "UPDATE screenshots SET path = ?2, name = ?3, modified_at = ?4, in_sidecar = 0 \
         WHERE id = ?1",
    )
    .map_err(db_err)?
    .execute(params![
        old.id,
        new.path,
        new.path.rsplit('/').next().unwrap_or_default(),
        new.modified
    ])
    .map_err(db_err)?;
    Ok(())
}

impl Library {
    /// Brings the index in line with the files: adds new ones, follows
    /// renamed ones, rereads changed ones and drops those that are gone.
    /// Also writes any sidecar that is behind the index.
    ///
    /// Cancelling it leaves the index usable, with some of that done.
    pub fn scan(&mut self, task: &Task<'_>) -> Result<ScanReport> {
        self.check_available()?;
        // The index is read before the folder: a capture saved in between is
        // then found as a new file that turns out to be indexed, and never
        // as an entry without a file.
        let mut known = known_files(&self.conn)?;
        let walk = walk(&self.root, None, task)?;
        let mut new = Vec::new();
        let mut changed = Vec::new();
        let mut unseen = Vec::new();
        for file in walk.files {
            match known.remove(&file.path) {
                None => new.push(file),
                Some(k) => {
                    let same_size = u64::try_from(k.size) == Ok(file.size);
                    if same_size && k.modified.is_none() {
                        unseen.push((k.id, file.modified));
                    } else if !same_size || k.modified != file.modified {
                        changed.push((k, file));
                    }
                }
            }
        }
        let mut missing: HashMap<String, Vec<Known>> = HashMap::new();
        for (path, k) in known {
            // Nothing can be said about what is in a folder that can't be read.
            if !walk.failed.iter().any(|f| path.starts_with(f.as_str())) {
                missing.entry(k.hash.clone()).or_default().push(k);
            }
        }

        let total = new.len() + changed.len();
        let mut report = ScanReport::default();
        if !unseen.is_empty() {
            let tx = self.conn.transaction().map_err(db_err)?;
            for (id, modified) in unseen {
                tx.prepare_cached("UPDATE screenshots SET modified_at = ?2 WHERE id = ?1")
                    .map_err(db_err)?
                    .execute(params![id, modified])
                    .map_err(db_err)?;
            }
            tx.commit().map_err(db_err)?;
        }
        for (i, files) in new.chunks(BATCH).enumerate() {
            self.scan_new(files, &mut missing, &mut report, task, (i * BATCH, total))?;
        }
        for (i, (old, file)) in changed.iter().enumerate() {
            task.step(new.len() + i, total)?;
            self.scan_changed(old, file, &mut report)?;
        }
        task.check()?;
        // Had the folder gone away meanwhile, everything would be missing.
        self.check_available()?;
        for gone in missing.into_values().flatten() {
            if !layout::absolute(&self.root, &gone.path).exists() {
                self.remove_entry(gone.id)?;
                report.removed.push(gone.id);
            }
        }
        report.removed.sort_unstable();
        self.write_missing_sidecars(task)?;
        Ok(report)
    }

    /// Adds files to the index, or finds out what they were called before.
    fn scan_new(
        &mut self,
        files: &[Found],
        missing: &mut HashMap<String, Vec<Known>>,
        report: &mut ScanReport,
        task: &Task<'_>,
        (done, total): (usize, usize),
    ) -> Result<()> {
        enum Entry<'a> {
            Renamed(Known, &'a Found),
            New(Box<Record>, Option<i64>),
        }
        let mut entries = Vec::new();
        for (i, file) in files.iter().enumerate() {
            task.step(done + i, total)?;
            let path = layout::absolute(&self.root, &file.path);
            match probe(&path) {
                Ok(p) => {
                    let old = missing.get_mut(&p.hash).and_then(Vec::pop);
                    entries.push(if let Some(old) = old {
                        Entry::Renamed(old, file)
                    } else {
                        let sidecar = read_sidecar(&path);
                        let record = describe(&file.path, file.modified, &p, sidecar.as_ref());
                        Entry::New(Box::new(record), file.modified)
                    });
                }
                Err(e) => {
                    // Perhaps still being copied; the next rescan tries again.
                    tracing::info!(error = %e, "could not read a file");
                    tracing::debug!(path = file.path, "could not read a file");
                    report.unreadable.push(file.path.clone());
                }
            }
        }
        let tx = self.conn.transaction().map_err(db_err)?;
        let mut added = Vec::new();
        for entry in entries {
            match entry {
                Entry::Renamed(old, file) => {
                    rename(&tx, &self.root, &old, file)?;
                    report.renamed.push(old.id);
                }
                Entry::New(record, modified) => {
                    if let Some(id) = Self::insert_with(&tx, &record, modified, OnConflict::Keep)? {
                        restore_texts(&tx, &self.root, id, &record.path)?;
                        added.push(id);
                    }
                }
            }
        }
        labels::restore_some(&tx, &self.root, &added)?;
        tx.commit().map_err(db_err)?;
        report.added.extend(added);
        Ok(())
    }

    /// Reads a file again whose size or modification time is different.
    fn scan_changed(&mut self, old: &Known, file: &Found, report: &mut ScanReport) -> Result<()> {
        let probe = match probe(&layout::absolute(&self.root, &file.path)) {
            Ok(p) => p,
            Err(e) => {
                tracing::info!(error = %e, "could not read a file");
                tracing::debug!(path = file.path, "could not read a file");
                report.unreadable.push(file.path.clone());
                return Ok(());
            }
        };
        let tx = self.conn.transaction().map_err(db_err)?;
        tx.prepare_cached(
            "UPDATE screenshots SET modified_at = ?2, file_size = ?3, content_hash = ?4, \
             width = ?5, height = ?6, duration_ms = ?7 WHERE id = ?1",
        )
        .map_err(db_err)?
        .execute(params![
            old.id,
            file.modified,
            i64::try_from(probe.size).unwrap_or(i64::MAX),
            probe.hash,
            probe.width,
            probe.height,
            probe.duration.map(duration_millis)
        ])
        .map_err(db_err)?;
        if probe.hash != old.hash {
            // Its text is read again.
            tx.execute(
                "DELETE FROM screenshot_ocr WHERE screenshot_id = ?1",
                [old.id],
            )
            .map_err(db_err)?;
            Self::set_text(&tx, "ocr", old.id, None)?;
        }
        tx.commit().map_err(db_err)?;
        if probe.hash != old.hash {
            self.remove_unused_thumbnail(&old.hash)?;
            report.changed.push(old.id);
        }
        Ok(())
    }

    /// Writes the sidecars that don't hold everything the index knows.
    /// Returns how many could not be written.
    fn write_missing_sidecars(&self, task: &Task<'_>) -> Result<usize> {
        let ids: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM screenshots WHERE in_sidecar = 0")
            .map_err(db_err)?
            .query_map([], |r| r.get(0))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        let mut left = 0;
        for chunk in ids.chunks(BATCH) {
            task.check()?;
            match self.write_sidecars(chunk) {
                Err(Error::Sidecar { failed, .. }) => left += failed,
                other => other?,
            }
        }
        Ok(left)
    }

    /// Sets aside the sidecars that can't be parsed, of those that are
    /// behind the index.
    fn set_bad_sidecars_aside(&self) -> Result<()> {
        let paths: Vec<String> = self
            .conn
            .prepare("SELECT path FROM screenshots WHERE in_sidecar = 0")
            .map_err(db_err)?
            .query_map([], |r| r.get(0))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        for path in paths {
            let file = layout::absolute(&self.root, &path);
            if sidecar::read(&file).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData) {
                tracing::warn!(path, "setting a broken sidecar aside");
                sidecar::set_aside(&file)?;
            }
        }
        Ok(())
    }

    /// Makes the index anew from the files, their sidecars and
    /// `labels.json`. What only the index knows is written to those first.
    /// Every id changes, and recognised text has to be read again.
    ///
    /// The old index stays as it was until the new one is complete, so
    /// cancelling or failing changes nothing.
    pub fn rebuild(&mut self, task: &Task<'_>) -> Result<RebuildReport> {
        self.check_available()?;
        // All of them, as sidecars may have been lost since they were
        // written; those that are up to date are only read.
        self.conn
            .execute("UPDATE screenshots SET in_sidecar = 0", [])
            .map_err(db_err)?;
        if self.write_missing_sidecars(task)? > 0 {
            self.set_bad_sidecars_aside()?;
            let failed = self.write_missing_sidecars(task)?;
            // One whose file is gone has nothing to be kept for.
            let lost = self.unsaved_details()?;
            if lost > 0 {
                return Err(Error::Sidecar {
                    failed: lost.min(failed),
                    first: "the index was kept, as details in it would be lost".into(),
                });
            }
        }
        let walk = walk(&self.root, None, task)?;
        if let Some(folder) = walk.failed.first() {
            return Err(Error::BadFolder(format!(
                "the folder {folder} in the library can't be read"
            )));
        }
        let mut report = RebuildReport::default();
        let mut found = Vec::new();
        let total = walk.files.len();
        for (i, file) in walk.files.into_iter().enumerate() {
            task.step(i, total)?;
            match probe(&layout::absolute(&self.root, &file.path)) {
                Ok(p) => found.push((file, p)),
                Err(e) => {
                    tracing::warn!(error = %e, "could not read a file");
                    tracing::debug!(path = file.path, "could not read a file");
                    report.unreadable.push(file.path);
                }
            }
        }
        self.check_available()?;
        let tx = self.conn.transaction().map_err(db_err)?;
        // From the index as it is, in case the file was lost or broken.
        labels::write_definitions(&tx, &self.root)?;
        tx.execute_batch(
            "DELETE FROM screenshots; DELETE FROM category_rules; DELETE FROM categories; \
             DELETE FROM tags; DELETE FROM label_replacements;",
        )
        .map_err(db_err)?;
        // Sidecars are read only now, as they may have changed since the
        // start. From here on, changes have to wait.
        for (file, probe) in &found {
            let sidecar = read_sidecar(&layout::absolute(&self.root, &file.path));
            let record = describe(&file.path, file.modified, probe, sidecar.as_ref());
            if let Some(id) = Self::insert_with(&tx, &record, file.modified, OnConflict::Keep)? {
                restore_texts(&tx, &self.root, id, &record.path)?;
                report.screenshots += 1;
            }
        }
        labels::restore_all(&tx, &self.root)?;
        tx.commit().map_err(db_err)?;
        Ok(report)
    }

    /// How many screenshots with a file have a sidecar that is behind.
    fn unsaved_details(&self) -> Result<usize> {
        let paths: Vec<String> = self
            .conn
            .prepare("SELECT path FROM screenshots WHERE in_sidecar = 0")
            .map_err(db_err)?
            .query_map([], |r| r.get(0))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        Ok(paths
            .iter()
            .filter(|p| layout::absolute(&self.root, p).exists())
            .count())
    }

    /// Copies the images and videos in `from`, and in the folders in it, into the
    /// library, leaving the originals alone. Those the library has already
    /// are left out. Details in a sidecar next to an image come along.
    pub fn import(&mut self, from: &Path, task: &Task<'_>) -> Result<ImportReport> {
        self.check_available()?;
        let root = std::fs::canonicalize(&self.root)?;
        if std::fs::canonicalize(from)?.starts_with(&root) {
            return Err(Error::BadFolder(
                "that folder is in the library already".into(),
            ));
        }
        let mut report = ImportReport::default();
        // The library may be inside it, such as in the Pictures folder.
        let walk = match walk(from, Some(&root), task) {
            Err(Error::Cancelled) => {
                report.cancelled = true;
                return Ok(report);
            }
            other => other?,
        };
        report.failed.extend(walk.failed);
        let total = walk.files.len();
        for (i, file) in walk.files.iter().enumerate() {
            if task.step(i, total).is_err() {
                report.cancelled = true;
                break;
            }
            self.check_available()?;
            match self.import_one(from, file) {
                Ok(Some(id)) => report.added.push(id),
                Ok(None) => report.duplicates += 1,
                Err(e @ Error::Database(_)) => return Err(e),
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::StorageFull => {
                    return Err(e.into());
                }
                Err(e) => {
                    tracing::warn!(error = %e.without_names(), "could not import a file");
                    tracing::debug!(path = file.path, "could not import a file");
                    report.failed.push(file.path.clone());
                }
            }
        }
        Ok(report)
    }

    /// Imports one file; `None` if the library has it already.
    fn import_one(&mut self, from: &Path, file: &Found) -> Result<Option<i64>> {
        let source = layout::absolute(from, &file.path);
        let probe = probe(&source)?;
        let known: bool = self
            .conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM screenshots WHERE content_hash = ?1)")
            .map_err(db_err)?
            .query_row([&probe.hash], |r| r.get(0))
            .map_err(db_err)?;
        if known {
            return Ok(None);
        }
        let sidecar = read_sidecar(&source);
        let mut record = describe(&file.path, file.modified, &probe, sidecar.as_ref());
        let name = file.path.rsplit('/').next().unwrap_or_default();
        let (stem, ext) = name.rsplit_once('.').unwrap_or((name, "png"));
        let folder = layout::month_folder(record.captured_at);
        record.path = self.write_free_name(
            |path| layout::copy_new(path, &source),
            |n| {
                if n == 1 {
                    format!("{folder}/{name}")
                } else {
                    format!("{folder}/{stem}-{n}.{ext}")
                }
            },
        )?;
        let target = self.file_path(&record);
        if let Some(modified) = file.modified {
            keep_time(&target, from_millis(modified));
        }
        if sidecar.is_some() {
            std::fs::copy(sidecar::path_for(&source), sidecar::path_for(&target))?;
        }
        let tx = self.conn.transaction().map_err(db_err)?;
        let id = Self::insert_with(&tx, &record, modified_at(&target), OnConflict::Replace)?
            .ok_or_else(|| Error::Database("the file was not indexed".into()))?;
        restore_texts(&tx, &self.root, id, &record.path)?;
        labels::restore_some(&tx, &self.root, &[id])?;
        tx.commit().map_err(db_err)?;
        if let Err(e) = self.write_sidecars(&[id]) {
            tracing::warn!(error = %e, id, "could not write the sidecar of an imported image");
        }
        Ok(Some(id))
    }
}

/// Sets a file's modification time; it doesn't matter much if that fails.
pub(crate) fn keep_time(file: &Path, time: SystemTime) {
    let result = std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .and_then(|f| f.set_modified(time));
    if let Err(e) = result {
        tracing::debug!(error = %e, file = %file.display(), "could not set a file's time");
    }
}

/// Puts the text of its annotations and its note, from the sidecar, into
/// the index.
pub(crate) fn restore_texts(conn: &Connection, root: &Path, id: i64, path: &str) -> Result<()> {
    let Some(sidecar) = read_sidecar(&layout::absolute(root, path)) else {
        return Ok(());
    };
    for (column, text) in [
        ("annotations", sidecar.annotation_text),
        ("note", sidecar.note),
    ] {
        if text.is_some() {
            Library::set_text(conn, column, id, text.as_deref())?;
        }
    }
    Ok(())
}

/// The sidecar of a file in the library at `root`, if it has one.
pub(crate) fn sidecar_of(root: &Path, path: &str) -> Option<PathBuf> {
    let sidecar = sidecar::path_for(&layout::absolute(root, path));
    sidecar.is_file().then_some(sidecar)
}

#[cfg(test)]
mod tests;
