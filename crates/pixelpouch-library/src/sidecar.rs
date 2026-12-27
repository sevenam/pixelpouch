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
//!   "capture": {
//!     "at": "2026-11-16T13:03:22.5Z",
//!     "mode": "window",
//!     "source_app": "Firefox",
//!     "window_title": "Rust - Firefox"
//!   },
//!   "favourite": true,
//!   "note": "Broken since the last update",
//!   "category": { "id": "3f2a…", "name": "Web" },
//!   "tags": [{ "id": "91c0…", "name": "bug" }],
//!   "annotations": { "version": 1, "objects": [] }
//! }
//! ```
//!
//! Categories and tags are named by their stable `id` (`uid` in the index);
//! `.pixelpouch/labels.json` says what each one is called now, so renaming
//! one rewrites only that file. The `name` here is what it was called when
//! the sidecar was written, for when `labels.json` is lost too. Annotations
//! are only here, in the format of [`pixelpouch_editor::document`]. Keys this
//! build doesn't know are kept as they are.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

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

/// How a screenshot was taken.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureInfo {
    /// When, as an RFC 3339 timestamp.
    pub at: String,
    /// [`CaptureMode::as_str`](crate::CaptureMode::as_str).
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
}

/// A time as sidecars write it.
#[must_use]
pub fn format_time(t: SystemTime) -> String {
    jiff::Timestamp::from_millisecond(crate::to_millis(t))
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_string()
}

/// Reads [`format_time`]'s output.
#[must_use]
pub fn parse_time(text: &str) -> Option<SystemTime> {
    let t: jiff::Timestamp = text.parse().ok()?;
    Some(crate::from_millis(t.as_millisecond()))
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_false(b: &bool) -> bool {
    !b
}

/// The contents of a sidecar file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sidecar {
    #[serde(default)]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<CaptureInfo>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub favourite: bool,
    /// When it was last edited, as an RFC 3339 timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    /// What is written on it, to search for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_text: Option<String>,
    /// The note about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<LabelRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<LabelRef>,
    /// What was drawn on it, as [`crate::annotations`] reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<serde_json::Value>,
    /// Everything else, kept untouched.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl Sidecar {
    fn is_empty(&self) -> bool {
        *self
            == Self {
                version: self.version,
                ..Self::default()
            }
    }
}

/// Where the sidecar of the screenshot file `file` is.
#[must_use]
pub fn path_for(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".json");
    PathBuf::from(name)
}

/// What is wrong with a JSON file. `serde_json` may quote what is in it, such
/// as a window title, which doesn't belong in the log.
pub(crate) fn json_error(e: &serde_json::Error) -> io::Error {
    let (line, column) = (e.line(), e.column());
    let text = format!("not the expected JSON at line {line} column {column}");
    io::Error::new(io::ErrorKind::InvalidData, text)
}

/// Reads the sidecar of `file`; `None` if it has none.
pub fn read(file: &Path) -> io::Result<Option<Sidecar>> {
    match std::fs::read(path_for(file)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| json_error(&e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Held while a sidecar is read, changed and written, so that threads don't
/// undo each other's changes.
static UPDATING: Mutex<()> = Mutex::new(());

/// Changes the sidecar of `file` with `change`, keeping what it doesn't
/// touch; removes the sidecar if nothing is left in it. A sidecar that
/// can't be parsed is left alone and reported, rather than overwritten.
pub fn update(file: &Path, change: impl FnOnce(&mut Sidecar)) -> io::Result<()> {
    let _updating = UPDATING.lock().unwrap_or_else(PoisonError::into_inner);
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

/// Moves a sidecar that can't be parsed out of the way, to
/// `<file>.json.bak`, so a new one can be written.
pub(crate) fn set_aside(file: &Path) -> io::Result<()> {
    let path = path_for(file);
    let mut backup = path.clone().into_os_string();
    backup.push(".bak");
    std::fs::rename(path, backup)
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
            r#"{"version":1,"stamps":[{"kind":"star"}],"annotations":{"version":9},"tags":[{"id":"x","name":"X"}]}"#,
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
        assert_eq!(read.other["stamps"], serde_json::json!([{"kind": "star"}]));
        assert_eq!(read.annotations, Some(serde_json::json!({"version": 9})));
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
