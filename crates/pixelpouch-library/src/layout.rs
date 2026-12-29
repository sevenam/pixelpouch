//! Where captures go on disk, and how they are encoded.
//!
//! A capture taken at 14:03:22 local time on 16 November 2026 in Firefox is
//! stored as `2026/11/2026-11-16_14-03-22_Firefox.png` under the library
//! root. Captures without a source window are named after the capture mode.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use image::{ExtendedColorType, ImageEncoder as _, RgbaImage};
use pixelpouch_core::settings::ImageFormat;

use crate::{Error, Result};

/// Longest name part taken from the source application, in characters.
const MAX_LABEL_CHARS: usize = 40;
/// JPEG quality, 1–100.
const JPEG_QUALITY: u8 = 90;

/// Library-relative path for a capture, `YYYY/MM/YYYY-MM-DD_HH-MM-SS_<label>`
/// without extension, using '/' between components. `n` > 1 adds a counter
/// for captures in the same second.
#[must_use]
pub fn relative_stem(captured_at: SystemTime, label: &str, n: u32) -> String {
    let local = jiff::Timestamp::try_from(captured_at)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(jiff::tz::TimeZone::system());
    let mut stem = format!(
        "{:04}/{:02}/{}_{}",
        local.year(),
        local.month(),
        local.strftime("%Y-%m-%d"),
        local.strftime("%H-%M-%S"),
    );
    let label = sanitize_label(label);
    if !label.is_empty() {
        stem.push('_');
        stem.push_str(&label);
    }
    if n > 1 {
        let _ = write!(stem, "-{n}");
    }
    stem
}

/// The folder for what was captured then, `YYYY/MM`.
#[must_use]
pub fn month_folder(captured_at: SystemTime) -> String {
    let stem = relative_stem(captured_at, "", 1);
    stem.rsplit_once('/')
        .map_or(String::new(), |(folder, _)| folder.to_owned())
}

/// Makes `label` safe as part of a file name on every platform: letters,
/// digits, `-`, `_` and `.` are kept, runs of anything else become one `-`,
/// and leading or trailing separators and dots are trimmed.
#[must_use]
pub fn sanitize_label(label: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in label.chars() {
        if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c);
        } else {
            pending_dash = true;
        }
        if out.chars().count() >= MAX_LABEL_CHARS {
            break;
        }
    }
    out.trim_matches(|c| matches!(c, '-' | '_' | '.'))
        .to_owned()
}

/// Reads back what [`relative_stem`] put in a file name: when it was taken,
/// to the second, and the label. `None` for any other name.
#[must_use]
pub fn parse_name(name: &str) -> Option<(SystemTime, String)> {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let (time, rest) = (stem.get(..19)?, stem.get(19..)?);
    let at = jiff::civil::DateTime::strptime("%Y-%m-%d_%H-%M-%S", time)
        .ok()?
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .ok()?
        .timestamp();
    let label = match rest.strip_prefix('_') {
        Some(label) => label,
        None if rest.is_empty() || rest.starts_with('-') => rest,
        None => return None,
    };
    let is_counter = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    let label = match label.rsplit_once('-') {
        Some((label, n)) if is_counter(n) => label,
        _ => label,
    };
    Some((crate::from_millis(at.as_millisecond()), label.to_owned()))
}

pub use pixelpouch_video::is_video_name;

/// Whether the library takes in a file with this name: an image or a video.
#[must_use]
pub fn is_library_name(name: &str) -> bool {
    is_image_name(name) || is_video_name(name)
}

/// Whether the library takes a file with this name for a screenshot.
#[must_use]
pub fn is_image_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ["png", "jpg", "jpeg", "webp"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    })
}

/// Turns a stored '/'-separated relative path into a path under `root`.
#[must_use]
pub fn absolute(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    path.extend(relative.split('/'));
    path
}

/// Encodes `image` in `format`.
///
/// JPEG has no alpha channel, so transparent areas (parts of a capture not
/// covered by any monitor) come out black there.
pub fn encode(image: &RgbaImage, format: ImageFormat) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let (w, h) = image.dimensions();
    let result =
        match format {
            ImageFormat::Png => image::codecs::png::PngEncoder::new_with_quality(
                &mut out,
                // Fast keeps a 4K capture well inside the save budget; the
                // file is maybe a fifth larger than with the default.
                image::codecs::png::CompressionType::Fast,
                image::codecs::png::FilterType::Adaptive,
            )
            .write_image(image.as_raw(), w, h, ExtendedColorType::Rgba8),
            ImageFormat::Jpeg => {
                // jpeg-encoder is several times faster than `image`'s encoder,
                // which would take a 4K capture well past the save budget.
                let w = u16::try_from(w).map_err(|_| Error::Image("too wide for JPEG".into()))?;
                let h = u16::try_from(h).map_err(|_| Error::Image("too tall for JPEG".into()))?;
                return jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY)
                    .encode(image.as_raw(), w, h, jpeg_encoder::ColorType::Rgba)
                    .map(|()| out)
                    .map_err(|e| Error::Image(e.to_string()));
            }
            ImageFormat::Webp => image::codecs::webp::WebPEncoder::new_lossless(&mut out)
                .write_image(image.as_raw(), w, h, ExtendedColorType::Rgba8),
        };
    result.map_err(|e| Error::Image(e.to_string()))?;
    Ok(out)
}

/// Writes `bytes` to a new file at `path`, never replacing an existing one.
///
/// The data goes to a temporary file in the same folder first and is
/// renamed into place once it is on disk, so a crash never leaves a
/// half-written screenshot under its real name.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    make_new(path, |file| file.write_all(bytes))
}

/// [`write_new`], with the contents of the file `from`, which may be large.
pub(crate) fn copy_new(path: &Path, from: &Path) -> io::Result<()> {
    let mut from = fs::File::open(from)?;
    make_new(path, |file| io::copy(&mut from, file).map(|_| ()))
}

fn make_new(path: &Path, fill: impl FnOnce(&mut fs::File) -> io::Result<()>) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".part");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut made = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        fill(&mut made)?;
        made.sync_all()?;
        drop(made);
        // Nothing else can take the name between this check and the rename:
        // any other save, also by another process, needs the same temporary
        // file.
        if path.exists() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn stem_has_year_month_folders_and_timestamp() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        let stem = relative_stem(at, "Firefox", 1);
        let local = jiff::Timestamp::from_second(1_790_000_000)
            .expect("ts")
            .to_zoned_datetime(jiff::tz::TimeZone::system());
        let expected = format!(
            "{}/{}_Firefox",
            local.strftime("%Y/%m"),
            local.strftime("%Y-%m-%d_%H-%M-%S")
        );
        assert_eq!(stem, expected);
        assert_eq!(relative_stem(at, "Firefox", 3), format!("{expected}-3"));
    }

    #[test]
    fn empty_label_is_left_out() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        assert!(!relative_stem(at, "???", 1).ends_with('_'));
    }

    #[test]
    fn names_are_read_back() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000);
        for (label, n) in [("Visual-Studio-Code", 1), ("region", 3), ("", 1), ("", 2)] {
            let stem = relative_stem(at, label, n);
            let name = format!("{}.png", stem.rsplit('/').next().expect("name"));
            assert_eq!(parse_name(&name), Some((at, label.to_owned())), "{name}");
        }
        for other in ["photo.png", "2026-13-40_10-00-00_x.png", "é.png", ""] {
            assert_eq!(parse_name(other), None, "{other}");
        }
    }

    #[test]
    fn labels_are_made_safe() {
        assert_eq!(sanitize_label("Firefox"), "Firefox");
        assert_eq!(sanitize_label("Visual Studio Code"), "Visual-Studio-Code");
        assert_eq!(
            sanitize_label("a/b\\c:d*e?f\"g<h>i|j"),
            "a-b-c-d-e-f-g-h-i-j"
        );
        assert_eq!(sanitize_label("  ..hidden.. "), "hidden");
        assert_eq!(sanitize_label("Café · Ünïcode"), "Café-Ünïcode");
        assert_eq!(sanitize_label(&"x".repeat(100)).len(), MAX_LABEL_CHARS);
        assert_eq!(sanitize_label(""), "");
    }

    #[test]
    fn absolute_joins_components() {
        let p = absolute(Path::new("/lib"), "2026/11/a.png");
        assert_eq!(p, Path::new("/lib").join("2026").join("11").join("a.png"));
    }

    #[test]
    fn every_format_round_trips() {
        let mut img = RgbaImage::new(4, 3);
        img.put_pixel(1, 1, image::Rgba([200, 10, 30, 255]));
        for format in ImageFormat::ALL {
            let bytes = encode(&img, format).expect("encode");
            let back = image::load_from_memory(&bytes).expect("decode");
            assert_eq!((back.width(), back.height()), (4, 3), "{format:?}");
        }
        let png = image::load_from_memory(&encode(&img, ImageFormat::Png).expect("png"))
            .expect("decode")
            .into_rgba8();
        assert_eq!(png, img, "PNG is lossless");
    }

    #[test]
    fn write_new_never_overwrites() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a").join("b.png");
        write_new(&path, b"one").expect("first");
        let err = write_new(&path, b"two").expect_err("second");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).expect("read"), b"one");
        assert_eq!(
            fs::read_dir(path.parent().expect("dir"))
                .expect("ls")
                .count(),
            1
        );
    }
}
