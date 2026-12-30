//! Pictures, sound and trimming through `AVFoundation`. It can't read `WebM`.
// Newer systems would have programs wait for the frame another way, which the
// oldest ones PixelPouch runs on don't have.
#![allow(deprecated)]

use std::path::Path;
use std::ptr::NonNull;
use std::time::Duration;

use block2::RcBlock;
use image::{ImageFormat, RgbaImage, imageops};
use objc2::AnyThread as _;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_av_foundation::{
    AVAssetExportPresetHighestQuality, AVAssetExportSession, AVAssetExportSessionStatus,
    AVAssetImageGenerator, AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput,
    AVFileTypeMPEG4, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo, AVURLAsset,
};
use objc2_core_audio_types::kAudioFormatLinearPCM;
use objc2_core_foundation::{CFRetained, CGAffineTransform};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeRange};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_32BGRA, kCVReturnSuccess,
};
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString, NSURL};

use crate::pictures::{Cut, Sampler, Take};
use crate::sound::{Frame, Hear, Placer, SAMPLE_RATE};
use crate::trim::{Going, POLL, Part};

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

/// See [`crate::trim::trim`].
pub fn trim(path: &Path, part: &Part, to: &Path, going: Going<'_>) -> Result<bool, String> {
    autoreleasepool(|_| {
        let to = to.to_str().ok_or("its path isn't Unicode")?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(to));
        // SAFETY: constants.
        let (best, mp4) = unsafe { (AVAssetExportPresetHighestQuality, AVFileTypeMPEG4) };
        // SAFETY: nothing is changed any more once it has started, and the
        // rest may be asked of it meanwhile.
        unsafe {
            let export =
                AVAssetExportSession::exportSessionWithAsset_presetName(&*asset(path)?, best)
                    .ok_or("macOS can't convert it")?;
            // It raises an exception for one that it can't write.
            let mp4 = mp4.ok_or("macOS knows no MP4")?;
            if !export.supportedFileTypes().containsObject(mp4) {
                return Err("macOS can't convert it".to_owned());
            }
            export.setOutputFileType(Some(mp4));
            export.setOutputURL(Some(&url));
            export.setShouldOptimizeForNetworkUse(true);
            export.setTimeRange(CMTimeRange {
                start: time(part.start),
                duration: time(part.length()),
            });
            let (tx, done) = std::sync::mpsc::channel();
            let over = RcBlock::new(move || {
                let _ = tx.send(());
            });
            export.exportAsynchronouslyWithCompletionHandler(&over);
            let mut cancelled = false;
            // Also waits for a cancelled one, which may still write.
            while matches!(
                done.recv_timeout(POLL),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                if !cancelled && !going(export.progress()) {
                    cancelled = true;
                    export.cancelExport();
                }
            }
            if cancelled {
                return Ok(false);
            }
            if export.status() == AVAssetExportSessionStatus::Completed {
                return Ok(true);
            }
            Err(export.error().map_or_else(
                || "no reason given".to_owned(),
                |e| e.localizedDescription().to_string(),
            ))
        }
    })
}

/// See [`crate::pictures::pictures`].
pub fn pictures(path: &Path, cut: &Cut, take: Take<'_>) -> Result<(), String> {
    autoreleasepool(|_| {
        // SAFETY: constants.
        let (video, format) = unsafe { (AVMediaTypeVideo, kCVPixelBufferPixelFormatTypeKey) };
        let video = video.ok_or("macOS knows no videos")?;
        let format: &NSString = format.as_ref();
        let number = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
        let settings: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&[format], &[number.as_ref()]);
        let reader = Reader::open(path, video, &settings, cut.start, cut.end)?;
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
        while autoreleasepool(|_| match reader.next_picture()? {
            Some((at, picture)) => sampler.offer(at, picture),
            None => Ok(false),
        })? {}
        sampler.finish()
    })
}

/// See [`crate::sound::sound`].
pub fn sound(path: &Path, start: Duration, take: Hear<'_>) -> Result<(), String> {
    autoreleasepool(|_| {
        // SAFETY: a constant.
        let audio = unsafe { AVMediaTypeAudio }.ok_or("macOS knows no sound")?;
        let keys = SOUND.map(|(key, _)| NSString::from_str(key));
        let values = SOUND.map(|(_, value)| NSNumber::new_u32(value).into());
        let settings: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_retained_objects(&keys.each_ref().map(|k| &**k), &values);
        let reader = Reader::open(path, audio, &settings, start, None)?;
        let mut placer = Placer::new(start, take);
        while autoreleasepool(|_| match reader.next()? {
            Some(sample) => {
                // SAFETY: only reads the time.
                let at = unsafe { sample.presentation_time_stamp().seconds() };
                #[allow(clippy::cast_possible_truncation)]
                let at = (at * 1e9) as i64;
                Ok::<_, String>(placer.offer(at, frames(&sample)?))
            }
            None => Ok(false),
        })? {}
        Ok(())
    })
}

/// What the sound is converted to. The names of the constants for these keys
/// are also their values.
const SOUND: [(&str, u32); 7] = [
    ("AVFormatIDKey", kAudioFormatLinearPCM),
    ("AVSampleRateKey", SAMPLE_RATE),
    ("AVNumberOfChannelsKey", 2),
    ("AVLinearPCMBitDepthKey", 32),
    ("AVLinearPCMIsFloatKey", 1),
    ("AVLinearPCMIsBigEndianKey", 0),
    ("AVLinearPCMIsNonInterleaved", 0),
];

/// The sound in a sample that is like [`SOUND`].
fn frames(sample: &CMSampleBuffer) -> Result<Vec<Frame>, String> {
    // SAFETY: only takes a reference.
    let Some(data) = (unsafe { sample.data_buffer() }) else {
        return Ok(Vec::new());
    };
    // SAFETY: only reads a number.
    let length = unsafe { data.data_length() } / size_of::<Frame>();
    let mut frames: Vec<Frame> = vec![[0.0; 2]; length];
    if length > 0 {
        // SAFETY: there is room for that much, and any bytes are numbers.
        let status = unsafe {
            let to = NonNull::from(&mut frames[..]).cast();
            data.copy_data_bytes(0, length * size_of::<Frame>(), to)
        };
        if status != 0 {
            return Err(format!("the sound could not be read ({status})"));
        }
    }
    Ok(frames)
}

/// Reads the pictures or the sound of a video from its start to its end.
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
    /// The output is as `settings` say.
    fn open(
        path: &Path,
        kind: &AVMediaType,
        settings: &NSDictionary<NSString, AnyObject>,
        start: Duration,
        end: Option<Duration>,
    ) -> Result<Self, String> {
        let describe = |e: Retained<NSError>| e.localizedDescription().to_string();
        let asset = asset(path)?;
        // SAFETY: the settings are of the types they should have, and nothing
        // is changed any more once reading has started.
        unsafe {
            let tracks = asset.tracksWithMediaType(kind);
            let track = tracks.firstObject().ok_or("it has none")?;
            let turn = turn(&track.preferredTransform());
            let reader = AVAssetReader::assetReaderWithAsset_error(&asset).map_err(describe)?;
            let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                &track,
                Some(settings),
            );
            output.setAlwaysCopiesSampleData(false);
            if !reader.canAddOutput(&output) {
                return Err("macOS can't convert it".to_owned());
            }
            reader.addOutput(&output);
            // From a bit before, for what is still shown at the start.
            let start = start.saturating_sub(Duration::from_secs(2));
            let end = end.unwrap_or(Duration::from_secs(1_000_000));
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

    /// What comes next; `None` at the end.
    fn next(&self) -> Result<Option<Retained<CMSampleBuffer>>, String> {
        // SAFETY: reading has started.
        let (sample, status) =
            unsafe { (self.output.copyNextSampleBuffer(), self.source.status()) };
        if sample.is_none() && status == AVAssetReaderStatus::Failed {
            return Err(self.error());
        }
        Ok(sample)
    }

    /// The next picture and when it is shown; `None` at the end.
    fn next_picture(&self) -> Result<Option<(Duration, CFRetained<CVPixelBuffer>)>, String> {
        while let Some(sample) = self.next()? {
            // SAFETY: the buffer isn't written to.
            let (at, picture) = unsafe {
                let at = sample.presentation_time_stamp().seconds();
                (at, sample.image_buffer())
            };
            if let Some(picture) = picture {
                let at = Duration::try_from_secs_f64(at).unwrap_or_default();
                return Ok(Some((at, picture)));
            }
        }
        Ok(None)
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
