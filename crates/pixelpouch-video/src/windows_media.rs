//! Frames through `Windows.Media.Editing`, which comes with Windows 10 and
//! later, except for the N editions without the Media Feature Pack.

use std::path::{Path, PathBuf};
use std::time::Duration;

use image::RgbaImage;
use windows::Foundation::TimeSpan;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
    ExifOrientationMode,
};
use windows::Media::Editing::{MediaClip, MediaComposition, VideoFramePrecision};
use windows::Storage::StorageFile;
use windows::core::HSTRING;

use crate::Info;

pub fn frame(path: &Path, info: &Info, at: Duration) -> Result<RgbaImage, String> {
    let (width, height, pixels) = decode(path, info, at).map_err(|e| e.to_string())?;
    RgbaImage::from_raw(width, height, pixels).ok_or_else(|| "the frame has no pixels".to_owned())
}

fn decode(path: &Path, info: &Info, at: Duration) -> windows::core::Result<(u32, u32, Vec<u8>)> {
    // It takes backslashes only, which collecting the components makes.
    let path: PathBuf = path.components().collect();
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_path()))?.join()?;
    let clip = MediaClip::CreateFromFileAsync(&file)?.join()?;
    let composition = MediaComposition::new()?;
    composition.Clips()?.Append(&clip)?;
    let at = TimeSpan {
        // In steps of 100 ns.
        Duration: i64::try_from(at.as_nanos() / 100).unwrap_or_default(),
    };
    let side = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
    let picture = composition
        .GetThumbnailAsync(
            at,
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
