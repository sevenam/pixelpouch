//! What the library needs to know about a video: how large and how long it
//! is ([`info`]), and what it looks like ([`frame`]). Also turns videos into
//! GIFs ([`save_gif`]), cuts off their start and end ([`trim`]), and hands over their pictures ([`pictures`]) and sound
//! ([`sound`]) one after the other, to play them.
//!
//! The first is read from the file itself, for MP4 and `WebM`. Decoding is left
//! to the system: Windows and macOS can do it, and on Linux it takes the
//! `ffmpeg` program, if it is installed.

use std::path::Path;
use std::time::Duration;

use image::RgbaImage;
pub use pixelpouch_core::{Error, Result};

mod boxes;
mod ebml;
#[cfg(not(any(windows, target_os = "macos")))]
mod ffmpeg;
mod gif;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos;
#[cfg(windows)]
#[allow(unsafe_code)]
mod media_foundation;
mod pictures;
mod sound;
mod trim;
#[cfg(windows)]
mod windows_media;

pub use gif::{Progress, save_gif};
pub use pictures::{Cut, Take, pictures};
pub use sound::{SAMPLE_RATE, sound};
pub use trim::{trim, trimmed_extension};

/// The extensions of the videos this can read.
pub const EXTENSIONS: [&str; 2] = ["mp4", "webm"];

/// What a video's file says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    /// The size it is shown at, in pixels.
    pub width: u32,
    pub height: u32,
    /// `None` if the file doesn't say.
    pub duration: Option<Duration>,
    /// Whether there is any sound in it.
    pub sound: bool,
}

/// Whether a file with this name is a video this can read.
#[must_use]
pub fn is_video_name(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// Reads the size and length of the video at `path`, without decoding it.
/// Fails if the file isn't complete, such as while it is being copied.
pub fn info(path: &Path) -> Result<Info> {
    let mut file = std::io::BufReader::new(std::fs::File::open(path)?);
    let info = if ebml::is_ebml(&mut file)? {
        ebml::info(&mut file)
    } else {
        boxes::info(&mut file)
    };
    info.map_err(|e| Error::Video(e.to_string()))
}

/// A picture from near the start of the video at `path`, to recognise it by.
pub fn frame(path: &Path) -> Result<RgbaImage> {
    let info = info(path)?;
    // The very first one is often black.
    let at = info
        .duration
        .map_or(Duration::ZERO, |d| (d / 10).min(Duration::from_secs(1)));
    decode(path, &info, at, false)
}

/// The picture the video at `path` shows at this time.
pub fn frame_at(path: &Path, at: Duration) -> Result<RgbaImage> {
    decode(path, &info(path)?, at, true)
}

/// A picture from this time, or if not `exact` near it.
#[allow(unused_variables)] // each system needs others
fn decode(path: &Path, info: &Info, at: Duration, exact: bool) -> Result<RgbaImage> {
    #[cfg(windows)]
    let frame = windows_media::frame(path, info, at);
    #[cfg(target_os = "macos")]
    let frame = macos::frame(path, at, exact);
    #[cfg(not(any(windows, target_os = "macos")))]
    let frame = ffmpeg::frame(path, at);
    frame.map_err(Error::Video)
}

fn invalid(what: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, what)
}

/// Parts in one part of a file; more than any real one has.
const MAX_PARTS: usize = 100_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_are_told_by_their_extension() {
        assert!(is_video_name("a.mp4"));
        assert!(is_video_name("b.c.WebM"));
        assert!(!is_video_name("mp4"));
        assert!(!is_video_name("a.png"));
        assert!(!is_video_name("a.mp4.json"));
    }

    #[test]
    fn other_files_are_not_videos() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.mp4");
        for bytes in [&b""[..], b"no", b"not a video at all, just text"] {
            std::fs::write(&path, bytes).expect("write");
            assert!(info(&path).is_err());
            assert!(frame(&path).is_err());
        }
        assert!(matches!(
            info(&dir.path().join("gone.mp4")),
            Err(Error::Io(_))
        ));
    }
}
