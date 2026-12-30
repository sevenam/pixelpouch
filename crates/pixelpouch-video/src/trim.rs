//! Cutting off the start and the end of a video.

use std::path::Path;
use std::time::Duration;

use crate::{Error, Result, info};

/// How often to ask whether to go on.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) const POLL: Duration = Duration::from_millis(100);

/// Told how much is done, from 0 to 1, and says whether to go on.
pub(crate) type Going<'a> = &'a mut dyn FnMut(f32) -> bool;

/// The part of a video to keep.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // each system needs others
pub(crate) struct Part {
    pub start: Duration,
    pub end: Duration,
    pub size: (u32, u32),
    pub sound: bool,
}

impl Part {
    /// Never negative, as that is checked first.
    #[cfg(not(windows))]
    pub fn length(&self) -> Duration {
        self.end.saturating_sub(self.start)
    }

    /// How much is done if it is at this time of what it writes.
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn progress(&self, at: Duration) -> f32 {
        at.div_duration_f32(self.length()).clamp(0.0, 1.0)
    }
}

/// The extension of what [`trim`] makes of the video at `path`.
#[must_use]
pub fn trimmed_extension(path: &Path) -> &'static str {
    let webm = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("webm"));
    // The others can't write WebM.
    if webm && cfg!(not(any(windows, target_os = "macos"))) {
        "webm"
    } else {
        "mp4"
    }
}

/// Writes the part of the video at `path` from `start` to `end`, with its
/// sound, to a new video at `to`, which has to have the extension
/// [`trimmed_extension`] and not be there yet. It is encoded anew, so it
/// starts and ends exactly there and has nothing of the rest in it.
///
/// `going` is told how much is done, from 0 to 1, and returns whether to go
/// on; if not, this is [`Error::Cancelled`]. No file is left if it fails.
pub fn trim(
    path: &Path,
    start: Duration,
    end: Duration,
    to: &Path,
    going: Going<'_>,
) -> Result<()> {
    let info = info(path)?;
    let end = info.duration.map_or(end, |d| d.min(end));
    if start >= end {
        return Err(Error::Video("there is nothing left of it".into()));
    }
    let part = Part {
        start,
        end,
        size: (info.width, info.height),
        sound: info.sound,
    };
    #[cfg(windows)]
    let result = crate::windows_media::trim(path, &part, to, going);
    #[cfg(target_os = "macos")]
    let result = crate::macos::trim(path, &part, to, going);
    #[cfg(not(any(windows, target_os = "macos")))]
    let result = crate::ffmpeg::trim(path, &part, to, going);
    let result = match result {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::Cancelled),
        Err(e) => Err(Error::Video(e)),
    };
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}
