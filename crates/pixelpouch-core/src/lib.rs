//! Shared types and configuration used across PixelPouch crates.

pub mod instance;
pub mod ocr;
pub mod recorder;
pub mod selection;
pub mod settings;

/// Human-readable application name.
pub const APP_NAME: &str = "PixelPouch";

/// Identifies the application to the desktop: its bundle identifier on macOS, and the name of its
/// `.desktop` file on Linux.
pub const APP_ID: &str = "io.github.sevenam.pixelpouch";

/// Application version, taken from the workspace manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors shared by every PixelPouch library crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An underlying I/O operation failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The settings file is not valid TOML or has the wrong shape.
    #[error("invalid settings file: {0}")]
    SettingsParse(#[from] toml::de::Error),

    /// Settings could not be serialised.
    #[error("cannot serialise settings: {0}")]
    SettingsSerialize(#[from] toml::ser::Error),

    /// The platform has no usable config directory (no home directory).
    #[error("no configuration directory available on this system")]
    NoConfigDir,

    /// The platform capture API reported an error.
    #[error("screen capture failed: {0}")]
    Capture(String),

    /// The user hasn't allowed the app to record the screen (macOS).
    #[error("PixelPouch isn't allowed to record the screen")]
    ScreenAccess,

    /// No monitor with the given id is currently connected.
    #[error("monitor {0} not found")]
    MonitorNotFound(u32),

    /// The requested capture region is empty or does not overlap any monitor.
    #[error("capture region is empty or does not overlap any monitor")]
    RegionOutsideDesktop,

    /// The capture backend does not support the requested option.
    #[error("not supported by this capture backend: {0}")]
    Unsupported(&'static str),

    /// The user dismissed a dialog the capture depended on, such as the
    /// desktop's screenshot dialog on Wayland.
    #[error("cancelled")]
    Cancelled,

    /// The library's index database reported an error.
    #[error("library index error: {0}")]
    Database(String),

    /// The library's index was written by a newer PixelPouch, whose schema
    /// this version does not know.
    #[error(
        "the library index is from a newer PixelPouch (schema {found}, this version knows up to {supported})"
    )]
    NewerSchema {
        /// Schema version found in the database.
        found: u32,
        /// Newest schema version this build can use.
        supported: u32,
    },

    /// The library folder isn't there, or is empty where a library was: it
    /// may be on a drive or network that isn't connected.
    #[error("the library folder {0} is not available")]
    LibraryUnavailable(std::path::PathBuf),

    /// A folder can't be used for what was asked; says why.
    #[error("{0}")]
    BadFolder(String),

    /// Files could not be moved to the trash.
    #[error("could not move to the trash: {0}")]
    Trash(String),

    /// An image could not be encoded or decoded.
    #[error("image error: {0}")]
    Image(String),

    /// A video could not be read.
    #[error("video error: {0}")]
    Video(String),

    /// The screen could not be recorded.
    #[error("{0}")]
    Recording(String),

    /// The annotations on a screenshot could not be read or saved.
    #[error("{0}")]
    Annotations(String),

    /// There is no text recognition on this system; says what is missing.
    #[error("{0}")]
    NoOcrEngine(String),

    /// The text in an image could not be recognised.
    #[error("text recognition failed: {0}")]
    Ocr(String),

    /// No screenshot with this id is in the library.
    #[error("screenshot {0} not found")]
    ScreenshotNotFound(i64),

    /// No category or tag with this id is in the library.
    #[error("{kind} {id} not found")]
    LabelNotFound {
        /// "category" or "tag".
        kind: &'static str,
        /// Its id in the index.
        id: i64,
    },

    /// A category or tag needs a name that isn't blank.
    #[error("the name can't be empty")]
    EmptyName,

    /// Another category or tag already has this name (ignoring case).
    #[error("there is already a {kind} called \"{name}\"")]
    NameTaken {
        /// "category" or "tag".
        kind: &'static str,
        /// The name asked for.
        name: String,
    },

    /// The index was changed, but some sidecar files, which keep the
    /// change for an index rebuild, could not be written.
    #[error("{failed} sidecar file(s) could not be written: {first}")]
    Sidecar {
        /// How many could not be written.
        failed: usize,
        /// Why the first one failed.
        first: String,
    },
}

impl Error {
    /// What went wrong, without the names of files, for the log.
    #[must_use]
    pub fn without_names(&self) -> String {
        match self {
            Self::BadFolder(_) => "a file or folder can't be used".into(),
            Self::Trash(_) => "could not move to the trash".into(),
            other => other.to_string(),
        }
    }
}

/// Convenience result alias using [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installers_use_the_same_names() {
        let packaging = include_str!("../../../packaging/app.env");
        for line in [format!("APP_NAME={APP_NAME}"), format!("APP_ID={APP_ID}")] {
            assert!(packaging.lines().any(|l| l == line), "{line}");
        }
    }
}
