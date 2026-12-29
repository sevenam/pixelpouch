//! Frames through `AVFoundation`. It can't read `WebM`.
// Newer systems would have programs wait for the frame another way, which the
// oldest ones PixelPouch runs on don't have.
#![allow(deprecated)]

use std::path::Path;
use std::time::Duration;

use image::{ImageFormat, RgbaImage};
use objc2::AnyThread as _;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
use objc2_core_media::CMTime;
use objc2_foundation::{NSDictionary, NSString, NSURL};

pub fn frame(path: &Path, at: Duration) -> Result<RgbaImage, String> {
    // The thread this runs on has no pool of its own.
    let png = autoreleasepool(|_| png(path, at))?;
    image::load_from_memory_with_format(&png, ImageFormat::Png)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|e| e.to_string())
}

fn png(path: &Path, at: Duration) -> Result<Vec<u8>, String> {
    let path = path.to_str().ok_or("its path isn't Unicode")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let at = i64::try_from(at.as_millis()).unwrap_or_default();
    // SAFETY: there are no options whose type could be wrong, the generator
    // is used on this thread only, and the time asked for isn't written back.
    let image = unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
        let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
        // Turned the way it is shown.
        generator.setAppliesPreferredTrackTransform(true);
        generator.copyCGImageAtTime_actualTime_error(CMTime::new(at, 1000), std::ptr::null_mut())
    }
    .map_err(|e| e.localizedDescription().to_string())?;
    let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &image);
    // SAFETY: there are no properties whose type could be wrong.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    };
    png.map(|p| p.to_vec())
        .ok_or_else(|| "the frame could not be read".to_owned())
}
