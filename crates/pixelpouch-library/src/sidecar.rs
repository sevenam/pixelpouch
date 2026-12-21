//! Sidecar files: what the library knows about a screenshot beyond its
//! pixels, in a small JSON file next to it, so that an index rebuild (#18)
//! can recover it from the library folder alone.
//!
//! The sidecar of `2026/11/2026-11-16_14-03-22_Firefox.png` is
//! `2026/11/2026-11-16_14-03-22_Firefox.png.json`:
//!
//! ```json
//! {
//!   "version": 1,
//!   "category": { "id": "3f2a…", "name": "Web" },
//!   "tags": [{ "id": "91c0…", "name": "bug" }]
//! }
//! ```
//!
//! Categories and tags are named by their stable `id` (`uid` in the index);
//! `.pixelpouch/labels.json` says what each one is called now, so renaming
//! one rewrites only that file. The `name` here is what it was called when
//! the sidecar was written, for when `labels.json` is lost too. Keys this
//! build doesn't know (annotations, or ones from a newer build) are kept as
//! they are. A screenshot with nothing to keep has no sidecar.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The sidecar format this build writes.
pub const VERSION: u32 = 1;

/// A category or tag as a sidecar names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelRef {
    /// Its stable id.
    pub id: String,
    /// What it was called when this was written.
    pub name: String,
}

/// The contents of a sidecar file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sidecar {
    #[serde(default)]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<LabelRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<LabelRef>,
    /// Everything else, kept untouched.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl Sidecar {
    fn is_empty(&self) -> bool {
        self.category.is_none() && self.tags.is_empty() && self.other.is_empty()
    }
}

/// Where the sidecar of the screenshot file `file` is.
#[must_use]
pub fn path_for(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".json");
    PathBuf::from(name)
}

/// Reads the sidecar of `file`; `None` if it has none.
pub fn read(file: &Path) -> io::Result<Option<Sidecar>> {
    match std::fs::read(path_for(file)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Changes the sidecar of `file` with `change`, keeping what it doesn't
/// touch; removes the sidecar if nothing is left in it. A sidecar that
/// can't be parsed is left alone and reported, rather than overwritten.
pub fn update(file: &Path, change: impl FnOnce(&mut Sidecar)) -> io::Result<()> {
    let mut sidecar = read(file)?.unwrap_or_default();
    let before = sidecar.clone();
    change(&mut sidecar);
    if sidecar == before {
        return Ok(());
    }
    if sidecar.is_empty() {
        return remove(file);
    }
    sidecar.version = VERSION;
    let bytes = serde_json::to_vec_pretty(&sidecar).map_err(io::Error::other)?;
    write_atomic(&path_for(file), &bytes)
}

/// Removes the sidecar of `file`, if it has one.
pub fn remove(file: &Path) -> io::Result<()> {
    match std::fs::remove_file(path_for(file)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Replaces `path` with `bytes` all at once: readers see the old file or
/// the new one, never part of it.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp_name = OsString::from(".");
    tmp_name.push(path.file_name().unwrap_or_default());
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(id: &str) -> LabelRef {
        LabelRef {
            id: id.to_owned(),
            name: id.to_uppercase(),
        }
    }

    #[test]
    fn round_trips_and_keeps_unknown_keys() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("a.png");
        std::fs::write(
            path_for(&file),
            r#"{"version":1,"annotations":[{"kind":"arrow"}],"tags":[{"id":"x","name":"X"}]}"#,
        )
        .expect("write");
        update(&file, |s| {
            s.category = Some(label("c"));
            s.tags.push(label("y"));
        })
        .expect("update");
        let read = read(&file).expect("read").expect("sidecar");
        assert_eq!(read.category, Some(label("c")));
        assert_eq!(read.tags, [label("x"), label("y")]);
        assert_eq!(
            read.other["annotations"],
            serde_json::json!([{"kind": "arrow"}])
        );
    }

    #[test]
    fn an_empty_sidecar_is_removed() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("a.png");
        assert_eq!(read(&file).expect("read"), None);
        update(&file, |s| s.tags.push(label("x"))).expect("add");
        assert!(path_for(&file).exists());
        update(&file, |s| s.tags.clear()).expect("clear");
        assert!(!path_for(&file).exists());
        // No temporary files are left behind.
        assert_eq!(std::fs::read_dir(dir.path()).expect("ls").count(), 0);
    }

    #[test]
    fn a_broken_sidecar_is_not_overwritten() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("a.png");
        std::fs::write(path_for(&file), "{ not json").expect("write");
        assert!(update(&file, |s| s.tags.push(label("x"))).is_err());
        assert_eq!(
            std::fs::read_to_string(path_for(&file)).expect("read"),
            "{ not json"
        );
    }
}
