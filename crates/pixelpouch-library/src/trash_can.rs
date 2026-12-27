//! Moving screenshots to the system's trash, and taking that back.
//!
//! Not every system lets an app take things out of its trash. So before a
//! file goes there, the library keeps a second link to it (or a copy, where
//! the file system has no links) in `.pixelpouch/undo`, until something else
//! is deleted or the app quits.

use std::path::PathBuf;

use crate::sidecar;
use crate::{
    Error, INDEX_DIR, Library, OnConflict, RecognizedText, Result, Screenshot, db_err, labels, scan,
};

/// Folder inside [`INDEX_DIR`] that holds what was deleted last.
const UNDO_DIR: &str = "undo";

/// Moves files to the trash, or recycle bin, of this system.
pub fn move_to_trash(files: &[PathBuf]) -> std::result::Result<(), String> {
    #[allow(unused_mut)]
    let mut context = trash::TrashContext::default();
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos as _};
        // Asking Finder needs a permission, and plays a sound for each file.
        context.set_delete_method(DeleteMethod::NsFileManager);
    }
    context.delete_all(files).map_err(|e| match e {
        trash::Error::Unknown { description } => description,
        trash::Error::Os { description, code } => {
            tracing::warn!(code, "the system could not move to the trash");
            description
        }
        other => other.to_string(),
    })
}

/// A screenshot that was deleted, and all it takes to bring it back.
#[derive(Debug)]
struct Kept {
    screenshot: Screenshot,
    /// Its image, in [`UNDO_DIR`].
    file: PathBuf,
    sidecar: Option<Vec<u8>>,
    text: Option<RecognizedText>,
}

/// What [`Library::trash`] did.
#[derive(Debug, Default)]
pub struct Deleted {
    /// The screenshots that are gone from the library.
    pub ids: Vec<i64>,
    /// Those that could not be moved to the trash, which are still there.
    pub failed: Vec<i64>,
    /// Why not.
    pub error: Option<String>,
    kept: Vec<Kept>,
}

impl Deleted {
    /// Whether [`Library::undo_delete`] can bring anything back.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.kept.is_empty()
    }
}

impl Library {
    fn undo_dir(&self) -> PathBuf {
        self.root.join(INDEX_DIR).join(UNDO_DIR)
    }

    /// Forgets what was deleted last, which can't be undone any more.
    pub fn clear_undo(&self) {
        match std::fs::remove_dir_all(self.undo_dir()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(error = %e, "could not clear what was kept to undo a delete");
            }
            _ => {}
        }
    }

    /// Moves screenshots and their sidecars to the trash with `dispose`
    /// (normally [`move_to_trash`]) and removes them from the index. What
    /// was deleted before can't be undone any more.
    pub fn trash(
        &mut self,
        ids: &[i64],
        dispose: &dyn Fn(&[PathBuf]) -> std::result::Result<(), String>,
    ) -> Result<Deleted> {
        self.check_available()?;
        self.clear_undo();
        let mut out = Deleted::default();
        let mut files = Vec::new();
        let mut kept = Vec::new();
        for screenshot in self.get_many(ids)? {
            let file = self.file_path(&screenshot);
            if !file.exists() {
                // Someone else deleted it.
                self.delete(screenshot.id)?;
                out.ids.push(screenshot.id);
                continue;
            }
            files.push(file.clone());
            files.extend(scan::sidecar_of(&self.root, &screenshot.path));
            kept.push(self.keep(screenshot)?);
        }
        if files.is_empty() {
            return Ok(out);
        }
        if let Err(e) = dispose(&files) {
            tracing::warn!(files = files.len(), "could not move to the trash");
            tracing::debug!(error = %e, "could not move to the trash");
            out.error = Some(e);
        }
        // Some may have been moved before one failed.
        for k in kept {
            let id = k.screenshot.id;
            if self.file_path(&k.screenshot).exists() {
                out.failed.push(id);
                let _ = std::fs::remove_file(&k.file);
            } else {
                if let Err(e) = sidecar::remove(&self.file_path(&k.screenshot)) {
                    tracing::warn!(error = %e, id, "could not remove the sidecar");
                }
                self.remove_entry(id)?;
                out.ids.push(id);
                out.kept.push(k);
            }
        }
        if !out.failed.is_empty() {
            out.error
                .get_or_insert_with(|| "the files are still there".into());
        }
        Ok(out)
    }

    /// Puts by what is needed to bring a screenshot back.
    fn keep(&self, screenshot: Screenshot) -> Result<Kept> {
        let source = self.file_path(&screenshot);
        let dir = self.undo_dir();
        std::fs::create_dir_all(&dir)?;
        let file = dir.join(screenshot.id.to_string());
        if std::fs::hard_link(&source, &file).is_err() {
            std::fs::copy(&source, &file)?;
        }
        Ok(Kept {
            sidecar: std::fs::read(sidecar::path_for(&source)).ok(),
            text: self.recognized_text(screenshot.id)?,
            file,
            screenshot,
        })
    }

    /// Brings back what [`Library::trash`] deleted, with its category and
    /// tags. Returns the new ids; what can't be brought back stays in the
    /// trash and is reported after trying them all.
    pub fn undo_delete(&mut self, deleted: Deleted) -> (Vec<i64>, Result<()>) {
        let mut ids = Vec::new();
        let mut result = Ok(());
        for kept in deleted.kept {
            match self.bring_back(&kept) {
                Ok(id) => ids.push(id),
                Err(e) => {
                    tracing::warn!(error = %e.without_names(), "could not undo");
                    tracing::debug!(path = kept.screenshot.path, "could not undo");
                    if result.is_ok() {
                        result = Err(e);
                    }
                }
            }
        }
        (ids, result)
    }

    fn bring_back(&mut self, kept: &Kept) -> Result<i64> {
        self.check_available()?;
        let mut record = kept.screenshot.record.clone();
        let target = self.file_path(&record);
        if target.exists() {
            return Err(Error::BadFolder(format!(
                "there is another {} now",
                record.path
            )));
        }
        if let Some(folder) = target.parent() {
            std::fs::create_dir_all(folder)?;
        }
        if let Some(bytes) = &kept.sidecar {
            sidecar::write_atomic(&sidecar::path_for(&target), bytes)?;
        }
        std::fs::rename(&kept.file, &target)?;
        // It may have been deleted since; the sidecar says which it was.
        record.category = None;
        let tx = self.conn.transaction().map_err(db_err)?;
        let id = Self::insert_with(
            &tx,
            &record,
            scan::modified_at(&target),
            OnConflict::Replace,
        )?
        .ok_or_else(|| Error::Database("the screenshot was not indexed".into()))?;
        labels::restore_some(&tx, &self.root, &[id])?;
        scan::restore_texts(&tx, &self.root, id, &record.path)?;
        tx.commit().map_err(db_err)?;
        if let Some(text) = &kept.text {
            self.set_recognized_text(id, text)?;
        }
        if let Err(e) = self.write_sidecars(&[id]) {
            tracing::warn!(error = %e, id, "could not write a sidecar");
        }
        Ok(id)
    }
}

#[cfg(test)]
mod tests;
