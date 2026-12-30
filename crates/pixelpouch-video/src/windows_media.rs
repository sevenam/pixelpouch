//! Frames and trimming through `Windows.Media.Editing`, which comes with Windows 10 and
//! later, except for the N editions without the Media Feature Pack.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use image::RgbaImage;
use windows::Foundation::TimeSpan;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
    ExifOrientationMode,
};
use windows::Media::Editing::{
    MediaClip, MediaComposition, MediaTrimmingPreference, VideoFramePrecision,
};
use windows::Media::Transcoding::TranscodeFailureReason;
use windows::Storage::StorageFile;
use windows::core::{HSTRING, Ref};
use windows_future::{AsyncOperationProgressHandler, AsyncStatus};

use crate::Info;
use crate::trim::{Going, POLL, Part};

pub fn frame(path: &Path, info: &Info, at: Duration) -> Result<RgbaImage, String> {
    let (width, height, pixels) = decode(path, info, at).map_err(|e| e.to_string())?;
    RgbaImage::from_raw(width, height, pixels).ok_or_else(|| "the frame has no pixels".to_owned())
}

fn open(path: &Path) -> windows::core::Result<StorageFile> {
    // It takes backslashes only, which collecting the components makes.
    let path: PathBuf = path.components().collect();
    StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_path()))?.join()
}

fn span(time: Duration) -> TimeSpan {
    TimeSpan {
        // In steps of 100 ns.
        Duration: i64::try_from(time.as_nanos() / 100).unwrap_or_default(),
    }
}

/// See [`crate::trim::trim`].
pub fn trim(path: &Path, part: &Part, to: &Path, going: Going<'_>) -> Result<bool, String> {
    // It only writes to a file that is there.
    std::fs::File::create(to).map_err(|e| e.to_string())?;
    match render(path, part, to, going).map_err(|e| e.to_string())? {
        Some(TranscodeFailureReason::None) => Ok(true),
        Some(TranscodeFailureReason::CodecNotFound) => {
            Err("Windows has no codec for this video".to_owned())
        }
        Some(reason) => Err(format!("Windows could not encode it ({})", reason.0)),
        None => Ok(false),
    }
}

/// `None` if it was cancelled.
fn render(
    path: &Path,
    part: &Part,
    to: &Path,
    going: Going<'_>,
) -> windows::core::Result<Option<TranscodeFailureReason>> {
    let clip = MediaClip::CreateFromFileAsync(&open(path)?)?.join()?;
    // Its length can differ a little from what the file says.
    let length = clip.OriginalDuration()?.Duration;
    clip.SetTrimTimeFromStart(span(part.start))?;
    clip.SetTrimTimeFromEnd(TimeSpan {
        Duration: (length - span(part.end).Duration).max(0),
    })?;
    let composition = MediaComposition::new()?;
    composition.Clips()?.Append(&clip)?;
    let (to, precise) = (open(to)?, MediaTrimmingPreference::Precise);
    let rendering = if part.sound {
        composition.RenderToFileWithTrimmingPreferenceAsync(&to, precise)?
    } else {
        // It would add silence.
        let profile = composition.CreateDefaultEncodingProfile()?;
        profile.SetAudio(None)?;
        composition.RenderToFileWithProfileAsync(&to, precise, &profile)?
    };
    let percent = Arc::new(AtomicU64::new(0));
    {
        let percent = Arc::clone(&percent);
        rendering.SetProgress(&AsyncOperationProgressHandler::new(
            move |_, done: Ref<'_, f64>| {
                percent.store(done.to_bits(), Ordering::Relaxed);
                Ok(())
            },
        ))?;
    }
    let mut cancelled = false;
    // Also waits for a cancelled one, which still has the files open.
    while rendering.Status()? == AsyncStatus::Started {
        std::thread::sleep(POLL);
        #[allow(clippy::cast_possible_truncation)]
        let done = (f64::from_bits(percent.load(Ordering::Relaxed)) / 100.0) as f32;
        if !cancelled && !going(done) {
            cancelled = true;
            rendering.Cancel()?;
        }
    }
    if cancelled {
        return Ok(None);
    }
    rendering.GetResults().map(Some)
}

fn decode(path: &Path, info: &Info, at: Duration) -> windows::core::Result<(u32, u32, Vec<u8>)> {
    let clip = MediaClip::CreateFromFileAsync(&open(path)?)?.join()?;
    let composition = MediaComposition::new()?;
    composition.Clips()?.Append(&clip)?;
    let side = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
    let picture = composition
        .GetThumbnailAsync(
            span(at),
            side(info.width),
            side(info.height),
            VideoFramePrecision::NearestFrame,
        )?
        .join()?;
    let decoder = BitmapDecoder::CreateAsync(&picture)?.join()?;
    let pixels = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Rgba8,
            BitmapAlphaMode::Ignore,
            &BitmapTransform::new()?,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )?
        .join()?
        .DetachPixelData()?;
    let mut pixels = pixels.to_vec();
    for alpha in pixels.iter_mut().skip(3).step_by(4) {
        *alpha = u8::MAX;
    }
    Ok((decoder.PixelWidth()?, decoder.PixelHeight()?, pixels))
}
