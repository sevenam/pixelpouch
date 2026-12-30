//! Pictures through `AVFoundation`. It can't read `WebM`.
// Newer systems would have programs wait for the frame another way, which the
// oldest ones PixelPouch runs on don't have.
#![allow(deprecated)]

use std::path::Path;
use std::time::Duration;

use image::{ImageFormat, RgbaImage, imageops};
use objc2::AnyThread as _;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_av_foundation::{
    AVAssetImageGenerator, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput,
    AVMediaTypeVideo, AVURLAsset,
};
use objc2_core_foundation::{CFRetained, CFString, CGAffineTransform};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeRange};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_32BGRA, kCVReturnSuccess,
};
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString, NSURL};

use crate::pictures::{Cut, Sampler, Take};

pub fn frame(path: &Path, at: Duration, exact: bool) -> Result<RgbaImage, String> {
    // The thread this runs on has no pool of its own.
    let png = autoreleasepool(|_| png(path, at, exact))?;
    image::load_from_memory_with_format(&png, ImageFormat::Png)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|e| e.to_string())
}

fn asset(path: &Path) -> Result<Retained<AVURLAsset>, String> {
    let path = path.to_str().ok_or("its path isn't Unicode")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    // SAFETY: there are no options whose type could be wrong.
    Ok(unsafe { AVURLAsset::URLAssetWithURL_options(&url, None) })
}

fn png(path: &Path, at: Duration, exact: bool) -> Result<Vec<u8>, String> {
    let asset = asset(path)?;
    let at = i64::try_from(at.as_millis()).unwrap_or_default();
    // SAFETY: the generator is used on this thread only, and the time asked
    // for isn't written back.
    let image = unsafe {
        let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
        // Turned the way it is shown.
        generator.setAppliesPreferredTrackTransform(true);
        if exact {
            generator.setRequestedTimeToleranceBefore(CMTime::new(0, 1));
            generator.setRequestedTimeToleranceAfter(CMTime::new(0, 1));
        }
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

/// See [`crate::pictures::pictures`].
pub fn pictures(path: &Path, cut: &Cut, take: Take<'_>) -> Result<(), String> {
    autoreleasepool(|_| {
        let reader = Reader::open(path, cut)?;
        let read = |picture: &_| {
            let image = read(picture)?;
            Ok(match reader.turn {
                90 => imageops::rotate90(&image),
                180 => imageops::rotate180(&image),
                270 => imageops::rotate270(&image),
                _ => image,
            })
        };
        let mut sampler = Sampler::new(cut, &read, take);
        // What a picture leaves behind goes away before the next one.
        while autoreleasepool(|_| match reader.next()? {
            Some((at, picture)) => sampler.offer(at, picture),
            None => Ok(false),
        })? {}
        sampler.finish()
    })
}

/// Reads a video from its start to its end.
struct Reader {
    source: Retained<AVAssetReader>,
    output: Retained<AVAssetReaderTrackOutput>,
    /// How far the pictures have to be turned clockwise, in degrees.
    turn: u32,
}

/// How far this turns something clockwise, in degrees, if in steps of 90.
fn turn(transform: &CGAffineTransform) -> u32 {
    if transform.b > 0.5 {
        90
    } else if transform.b < -0.5 {
        270
    } else if transform.a < -0.5 {
        180
    } else {
        0
    }
}

fn time(at: Duration) -> CMTime {
    // SAFETY: only makes a value.
    unsafe { CMTime::new(i64::try_from(at.as_micros()).unwrap_or(i64::MAX), 1_000_000) }
}

impl Reader {
    fn open(path: &Path, cut: &Cut) -> Result<Self, String> {
        let describe = |e: Retained<NSError>| e.localizedDescription().to_string();
        let asset = asset(path)?;
        // SAFETY: the settings are of the types they should have, and nothing
        // is changed any more once reading has started.
        unsafe {
            let video = AVMediaTypeVideo.ok_or("macOS knows no videos")?;
            let tracks = asset.tracksWithMediaType(video);
            let track = tracks.firstObject().ok_or("there is no video in it")?;
            let turn = turn(&track.preferredTransform());
            let reader = AVAssetReader::assetReaderWithAsset_error(&asset).map_err(describe)?;
            let format: &CFString = kCVPixelBufferPixelFormatTypeKey;
            let format: &NSString = format.as_ref();
            let number = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
            let settings = NSDictionary::from_slices(&[format], &[number.as_ref()]);
            let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                &track,
                Some(&settings),
            );
            output.setAlwaysCopiesSampleData(false);
            if !reader.canAddOutput(&output) {
                return Err("macOS can't read its pictures".to_owned());
            }
            reader.addOutput(&output);
            // From a bit before, for what is still shown at the start.
            let start = cut.start.saturating_sub(Duration::from_secs(2));
            let end = cut.end.unwrap_or(Duration::from_secs(1_000_000));
            reader.setTimeRange(CMTimeRange {
                start: time(start),
                duration: time(end.saturating_sub(start)),
            });
            let this = Self {
                source: reader,
                output,
                turn,
            };
            if !this.source.startReading() {
                return Err(this.error());
            }
            Ok(this)
        }
    }

    fn error(&self) -> String {
        // SAFETY: only reads a property.
        let error = unsafe { self.source.error() };
        error.map_or_else(
            || "no reason given".to_owned(),
            |e| e.localizedDescription().to_string(),
        )
    }

    /// The next picture and when it is shown; `None` at the end.
    fn next(&self) -> Result<Option<(Duration, CFRetained<CVPixelBuffer>)>, String> {
        loop {
            // SAFETY: reading has started, and the buffer isn't written to.
            unsafe {
                let Some(sample) = self.output.copyNextSampleBuffer() else {
                    return if self.source.status() == AVAssetReaderStatus::Failed {
                        Err(self.error())
                    } else {
                        Ok(None)
                    };
                };
                let sample: &CMSampleBuffer = &sample;
                let at = sample.presentation_time_stamp().seconds();
                if let Some(picture) = sample.image_buffer() {
                    let at = Duration::try_from_secs_f64(at).unwrap_or_default();
                    return Ok(Some((at, picture)));
                }
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: may be called at any time.
        unsafe { self.source.cancelReading() };
    }
}

// As the sampler asks for it.
fn read(picture: &CFRetained<CVPixelBuffer>) -> Result<RgbaImage, String> {
    let flags = CVPixelBufferLockFlags::ReadOnly;
    // SAFETY: unlocked below, with the same flags.
    let result = unsafe { CVPixelBufferLockBaseAddress(picture, flags) };
    if result != kCVReturnSuccess {
        return Err(format!("a picture could not be read ({result})"));
    }
    let (width, height) = (
        CVPixelBufferGetWidth(picture),
        CVPixelBufferGetHeight(picture),
    );
    let pitch = CVPixelBufferGetBytesPerRow(picture);
    let from = CVPixelBufferGetBaseAddress(picture).cast::<u8>();
    let mut pixels = Vec::with_capacity(width * height * 4);
    if !from.is_null() {
        for row in 0..height {
            // SAFETY: the picture has this many rows, each this far from the
            // one before, and stays while it is locked.
            let row = unsafe { std::slice::from_raw_parts(from.add(row * pitch), width * 4) };
            pixels.extend(
                row.chunks_exact(4)
                    .flat_map(|p| [p[2], p[1], p[0], u8::MAX]),
            );
        }
    }
    // SAFETY: it was locked above.
    unsafe { CVPixelBufferUnlockBaseAddress(picture, flags) };
    let side = |n: usize| u32::try_from(n).unwrap_or_default();
    RgbaImage::from_raw(side(width), side(height), pixels)
        .ok_or_else(|| "a picture has no pixels".to_owned())
}
