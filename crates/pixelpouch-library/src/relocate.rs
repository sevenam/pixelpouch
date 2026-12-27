//! Moving a library to another folder.
//!
//! It takes two steps, so that at every moment one complete library exists:
//!
//! 1. [`copy`] makes a complete copy in the new folder and checks it. The
//!    old library isn't touched. If this fails or is cancelled, what was
//!    copied is removed again.
//! 2. Once the app uses the new folder, [`Relocation::finish`] brings over
//!    captures saved in the old one meanwhile, and removes the originals.
//!
//! "Copying" is making a second link to the same file where both folders are
//! on one file system, which takes no time or space. Only what belongs to
//! the library is moved: screenshots, their sidecars, the index, and what is
//! kept with it. Other files in the folder stay behind.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;

use crate::labels::DEFINITIONS_FILE;
use crate::scan::{self, Task};
use crate::thumbs::THUMBS_DIR;
use crate::{Error, INDEX_DIR, INDEX_FILE, Library, Result, db_err, layout, sidecar};

/// Marks a folder that a library is being copied to, so that what a crash
/// left there isn't taken for a library.
const MARKER: &str = ".pixelpouch-moving";
/// Files the system puts in folders by itself.
const CLUTTER: [&str; 3] = [".DS_Store", "desktop.ini", "Thumbs.db"];
/// How often, and with what pause, to try removing a file that is still
/// open somewhere, which Windows doesn't allow.
const REMOVE_TRIES: u32 = 20;
const REMOVE_PAUSE: Duration = Duration::from_millis(250);

/// Whether a folder has nothing in it, or doesn't exist. What a move that
/// was cut short left behind doesn't count.
fn is_free(dir: &Path) -> io::Result<bool> {
    match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
        Ok(entries) => {
            let names: Vec<_> = entries
                .map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<_>>()?;
            Ok(names.iter().any(|n| n == MARKER)
                || names.iter().all(|n| CLUTTER.iter().any(|c| n == c)))
        }
    }
}

/// Whether there is a library at `dir` already, rather than one that is
/// being copied there.
#[must_use]
pub fn is_library(dir: &Path) -> bool {
    Library::has_index(dir) && !dir.join(MARKER).exists()
}

/// Where a library moved to the folder `picked` goes: that folder if it is
/// empty, else a new one in it.
#[must_use]
pub fn target_in(picked: &Path) -> PathBuf {
    if is_free(picked).unwrap_or(true) {
        return picked.to_path_buf();
    }
    let name = pixelpouch_core::APP_NAME;
    let mut target = picked.join(name);
    let mut n = 2;
    while !is_free(&target).unwrap_or(true) {
        target = picked.join(format!("{name} {n}"));
        n += 1;
    }
    target
}

/// The real path of a folder that may not exist yet.
fn resolve(dir: &Path) -> io::Result<PathBuf> {
    let dir = std::path::absolute(dir)?;
    let mut rest = Vec::new();
    let mut base = dir.as_path();
    loop {
        match fs::canonicalize(base) {
            Ok(real) => {
                return Ok(rest.iter().rev().fold(real, |p, name| p.join(name)));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (base.parent(), base.file_name()) else {
                    return Err(e);
                };
                rest.push(name.to_owned());
                base = parent;
            }
            Err(e) => return Err(e),
        }
    }
}

fn check(from: &Path, to: &Path) -> Result<()> {
    let (from, real_to) = (fs::canonicalize(from)?, resolve(to)?);
    if real_to.starts_with(&from) || from.starts_with(&real_to) {
        return Err(Error::BadFolder(
            "the new folder can't be inside the library, or the library inside it".into(),
        ));
    }
    if !is_free(to)? {
        return Err(Error::BadFolder(format!(
            "the folder {} is not empty",
            to.display()
        )));
    }
    Ok(())
}

/// A copy of a library that isn't in use yet. Without
/// [`Relocation::finish`], it is removed again when dropped.
#[derive(Debug)]
pub struct Relocation {
    from: PathBuf,
    to: PathBuf,
    /// Relative paths of the screenshots copied.
    copied: HashSet<String>,
    /// Files and folders made in the new place, in order.
    made: Vec<PathBuf>,
    keep: bool,
}

/// What [`Relocation::finish`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MoveReport {
    /// Captures saved in the old folder since it was copied, which are in
    /// the new one now but not in its index.
    pub late: usize,
    /// Files that could not be removed from the old folder.
    pub left: usize,
}

/// Copies the library to the folder `to`, which must be empty or not exist.
/// See the module's documentation.
pub fn copy(library: &Library, to: &Path, task: &Task<'_>) -> Result<Relocation> {
    library.check_available()?;
    let from = library.root();
    check(from, to)?;
    let walk = scan::walk(from, None, task)?;
    if let Some(folder) = walk.failed.first() {
        return Err(Error::BadFolder(format!(
            "the folder {folder} in the library can't be read"
        )));
    }
    let mut new = Relocation {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        copied: HashSet::new(),
        made: Vec::new(),
        keep: false,
    };
    new.make_dir(to)?;
    let marker = to.join(MARKER);
    new.made.push(marker.clone());
    fs::write(&marker, b"")?;

    let total = walk.files.len();
    for (i, file) in walk.files.into_iter().enumerate() {
        task.step(i, total)?;
        new.copy_screenshot(&file.path)?;
        new.copied.insert(file.path);
    }
    let index = to.join(INDEX_DIR);
    let labels = Path::new(INDEX_DIR).join(DEFINITIONS_FILE);
    if from.join(&labels).exists() {
        new.copy_file(&from.join(&labels), &to.join(&labels))?;
    }
    new.copy_thumbnails(task)?;

    new.make_dir(&index)?;
    let index = index.join(INDEX_FILE);
    let _ = fs::remove_file(&index);
    new.made.push(index.clone());
    let path = index
        .to_str()
        .ok_or_else(|| Error::BadFolder("the folder's name isn't Unicode".into()))?;
    // A snapshot, also while something else writes.
    library
        .conn
        .execute("VACUUM INTO ?1", [path])
        .map_err(db_err)?;
    let copied = Connection::open(&index).map_err(db_err)?;
    let sound: String = copied
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(db_err)?;
    if sound != "ok" {
        return Err(Error::Database(format!("the copied index is bad: {sound}")));
    }
    drop(copied);
    fs::File::options().write(true).open(&index)?.sync_all()?;
    task.step(total, total)?;
    Ok(new)
}

impl Relocation {
    /// The new library's folder.
    #[must_use]
    pub fn target(&self) -> &Path {
        &self.to
    }

    fn make_dir(&mut self, dir: &Path) -> io::Result<()> {
        let mut missing: Vec<&Path> = dir.ancestors().take_while(|d| !d.is_dir()).collect();
        while let Some(dir) = missing.pop() {
            fs::create_dir(dir)?;
            self.made.push(dir.to_path_buf());
        }
        Ok(())
    }

    fn copy_screenshot(&mut self, path: &str) -> Result<()> {
        let source = layout::absolute(&self.from, path);
        let target = layout::absolute(&self.to, path);
        // The sidecar first, so that a rescan which sees the image already
        // finds it.
        if let Some(sidecar) = scan::sidecar_of(&self.from, path) {
            self.copy_file(&sidecar, &sidecar::path_for(&target))?;
        }
        self.copy_file(&source, &target)
    }

    /// Links or copies a file, replacing what an earlier try left there.
    fn copy_file(&mut self, source: &Path, target: &Path) -> Result<()> {
        if let Some(dir) = target.parent() {
            self.make_dir(dir)?;
        }
        match fs::remove_file(target) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        self.made.push(target.to_path_buf());
        if fs::hard_link(source, target).is_ok() {
            return Ok(());
        }
        fs::copy(source, target)?;
        if let Ok(time) = fs::metadata(source).and_then(|m| m.modified()) {
            scan::keep_time(target, time);
        }
        fs::File::options().write(true).open(target)?.sync_all()?;
        // The original is going to be deleted, so make sure.
        if hash(source)? != hash(target)? {
            return Err(Error::BadFolder(format!(
                "{} was not copied correctly",
                source.display()
            )));
        }
        Ok(())
    }

    /// Takes the thumbnails along; any that can't be are made again.
    fn copy_thumbnails(&mut self, task: &Task<'_>) -> Result<()> {
        let thumbs = Path::new(INDEX_DIR).join(THUMBS_DIR);
        let mut folders = vec![thumbs];
        while let Some(folder) = folders.pop() {
            task.check()?;
            let Ok(entries) = fs::read_dir(self.from.join(&folder)) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = folder.join(entry.file_name());
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    folders.push(path);
                    continue;
                }
                task.check()?;
                let target = self.to.join(&path);
                if let Err(e) = self.copy_file(&entry.path(), &target) {
                    tracing::debug!(error = %e, "could not take a thumbnail along");
                    let _ = fs::remove_file(target);
                }
            }
        }
        Ok(())
    }

    /// Removes the old library, now that the new one is in use and nothing
    /// saves into the old one any more.
    #[must_use]
    pub fn finish(mut self) -> MoveReport {
        self.keep = true;
        let mut report = MoveReport::default();
        let files = scan::walk(&self.from, None, &Task::QUIET)
            .inspect_err(|e| tracing::warn!(error = %e, "could not read the old library folder"))
            .map(|w| w.files)
            .unwrap_or_default();
        let mut folders: HashSet<PathBuf> = HashSet::new();
        for file in files {
            let source = layout::absolute(&self.from, &file.path);
            let target = layout::absolute(&self.to, &file.path);
            if !self.copied.contains(&file.path) {
                // Never over a file that is in the new library by now.
                let copied = if target.exists() {
                    Err(Error::BadFolder("the name is taken".into()))
                } else {
                    self.copy_screenshot(&file.path)
                };
                if let Err(e) = copied {
                    tracing::warn!(error = %e.without_names(), "left a file in the old folder");
                    tracing::debug!(path = file.path, "left in the old folder");
                    report.left += 1;
                    continue;
                }
                report.late += 1;
            }
            let sidecar = scan::sidecar_of(&self.from, &file.path);
            for old in std::iter::once(source).chain(sidecar) {
                if let Err(e) = remove(&old, 1) {
                    tracing::warn!(error = %e, "could not remove a file from the old folder");
                    tracing::debug!(file = %old.display(), "could not remove");
                    report.left += 1;
                }
                // Every folder up to the library's, to go if it is empty.
                folders.extend(
                    old.ancestors()
                        .skip(1)
                        .take_while(|d| d.starts_with(&self.from))
                        .map(Path::to_path_buf),
                );
            }
        }
        report.left += self.remove_index();
        folders.insert(self.from.clone());
        let mut folders: Vec<_> = folders.into_iter().collect();
        folders.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for folder in folders {
            // Fails, as it should, if there is anything else in it.
            let _ = fs::remove_dir(folder);
        }
        let _ = fs::remove_file(self.to.join(MARKER));
        report
    }

    /// Removes the old index and what is kept with it. Returns how many
    /// files are left.
    fn remove_index(&self) -> usize {
        let dir = self.from.join(INDEX_DIR);
        // Background threads may take a moment to let go of it.
        for suffix in ["", "-wal", "-shm"] {
            let file = dir.join(format!("{INDEX_FILE}{suffix}"));
            if let Err(e) = remove(&file, REMOVE_TRIES) {
                tracing::warn!(error = %e, file = %file.display(), "could not remove");
                return 1;
            }
        }
        match fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(error = %e, dir = %dir.display(), "could not remove");
                1
            }
            _ => 0,
        }
    }
}

impl Drop for Relocation {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        tracing::info!(to = %self.to.display(), "removing the unfinished copy of the library");
        // SQLite may have made these next to the index.
        for suffix in ["-wal", "-shm", "-journal"] {
            let _ = fs::remove_file(
                self.to
                    .join(INDEX_DIR)
                    .join(format!("{INDEX_FILE}{suffix}")),
            );
        }
        // The marker, made early on, goes among the last.
        for path in self.made.iter().rev() {
            // `remove_dir` leaves a folder that something else was put in.
            if fs::remove_file(path).is_err() {
                let _ = fs::remove_dir(path);
            }
        }
    }
}

/// Removes a file; that it is gone already is fine.
fn remove(file: &Path, tries: u32) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match fs::remove_file(file) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if attempt >= tries => return Err(e),
            Err(_) => std::thread::sleep(REMOVE_PAUSE),
        }
        attempt += 1;
    }
}

fn hash(file: &Path) -> io::Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(fs::File::open(file)?)?;
    Ok(hasher.finalize())
}

#[cfg(test)]
mod tests;
