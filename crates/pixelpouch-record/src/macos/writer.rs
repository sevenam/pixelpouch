//! The file, from `AVFoundation`. It encodes with the hardware if it can.

use std::path::Path;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{AnyThread as _, Message};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus,
    AVFileTypeMPEG4, AVMediaTypeVideo, AVVideoAverageBitRateKey, AVVideoCodecKey,
    AVVideoCodecTypeH264, AVVideoColorPrimaries_ITU_R_709_2, AVVideoColorPrimariesKey,
    AVVideoColorPropertiesKey, AVVideoCompressionPropertiesKey, AVVideoExpectedSourceFrameRateKey,
    AVVideoHeightKey, AVVideoProfileLevelH264HighAutoLevel, AVVideoProfileLevelKey,
    AVVideoTransferFunction_ITU_R_709_2, AVVideoTransferFunctionKey, AVVideoWidthKey,
    AVVideoYCbCrMatrix_ITU_R_709_2, AVVideoYCbCrMatrixKey,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::CMTime;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVReturnSuccess,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

use super::{describe, failed};
use crate::run::{Encoder, RATE, bit_rate};
use crate::{Error, Result};

/// How long the encoder may take before it has room for another picture, or is
/// done.
const PATIENCE: Duration = Duration::from_secs(20);

pub struct Writer {
    file: Retained<AVAssetWriter>,
    input: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    size: (u32, u32),
}

type Settings = Retained<NSDictionary<NSString, AnyObject>>;

fn settings<const N: usize>(
    entries: [(Option<&'static NSString>, Retained<AnyObject>); N],
) -> Settings {
    let (keys, values): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .filter_map(|(key, value)| Some((key?, value)))
        .unzip();
    NSDictionary::from_retained_objects(&keys, &values)
}

fn number(n: u32) -> Retained<AnyObject> {
    NSNumber::new_u32(n).into()
}

fn text(text: Option<&'static NSString>) -> Retained<AnyObject> {
    text.map_or_else(NSString::new, Message::retain).into()
}

impl Writer {
    pub fn new(path: &Path, size: (u32, u32)) -> Result<Self> {
        let could_not = |why: &str| {
            Error::Recording(format!(
                "could not start a video of {} × {}: {why}",
                size.0, size.1
            ))
        };
        let name = path
            .to_str()
            .ok_or_else(|| could_not("its path isn't Unicode"))?;
        // It wouldn't replace one.
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let url = NSURL::fileURLWithPath(&NSString::from_str(name));
        // SAFETY: the keys and values are those the settings are documented to
        // have, which is checked before they are used, as wrong ones would be
        // an exception. It all happens on this thread.
        unsafe {
            let missing = || could_not("macOS can't make MP4 files");
            let file_type = AVFileTypeMPEG4.ok_or_else(missing)?;
            let video = AVMediaTypeVideo.ok_or_else(missing)?;
            let writer =
                AVAssetWriter::initWithURL_fileType_error(AVAssetWriter::alloc(), &url, file_type)
                    .map_err(failed("could not make the video file"))?;
            let compression = settings([
                (AVVideoAverageBitRateKey, number(bit_rate(size))),
                (AVVideoExpectedSourceFrameRateKey, number(RATE)),
                (
                    AVVideoProfileLevelKey,
                    text(AVVideoProfileLevelH264HighAutoLevel),
                ),
            ]);
            let color = settings([
                (
                    AVVideoColorPrimariesKey,
                    text(AVVideoColorPrimaries_ITU_R_709_2),
                ),
                (
                    AVVideoTransferFunctionKey,
                    text(AVVideoTransferFunction_ITU_R_709_2),
                ),
                (AVVideoYCbCrMatrixKey, text(AVVideoYCbCrMatrix_ITU_R_709_2)),
            ]);
            let output = settings([
                (AVVideoCodecKey, text(AVVideoCodecTypeH264)),
                (AVVideoWidthKey, number(size.0)),
                (AVVideoHeightKey, number(size.1)),
                (AVVideoColorPropertiesKey, color.into()),
                (AVVideoCompressionPropertiesKey, compression.into()),
            ]);
            if !writer.canApplyOutputSettings_forMediaType(Some(&output), video) {
                return Err(could_not("macOS doesn't take the settings"));
            }
            let input = AVAssetWriterInput::initWithMediaType_outputSettings(
                AVAssetWriterInput::alloc(),
                video,
                Some(&output),
            );
            input.setExpectsMediaDataInRealTime(true);
            let key = |key: &'static CFString| Some(AsRef::<NSString>::as_ref(key));
            let pictures = settings([
                (
                    key(kCVPixelBufferPixelFormatTypeKey),
                    number(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
                ),
                (key(kCVPixelBufferWidthKey), number(size.0)),
                (key(kCVPixelBufferHeightKey), number(size.1)),
            ]);
            let adaptor =
                AVAssetWriterInputPixelBufferAdaptor::initWithAssetWriterInput_sourcePixelBufferAttributes(
                    AVAssetWriterInputPixelBufferAdaptor::alloc(),
                    &input,
                    Some(&pictures),
                );
            if !writer.canAddInput(&input) {
                return Err(could_not("macOS doesn't take the pictures"));
            }
            writer.addInput(&input);
            let writer = Self {
                file: writer,
                input,
                adaptor,
                size,
            };
            if !writer.file.startWriting() {
                return Err(writer.failed("could not start the video"));
            }
            writer.file.startSessionAtSourceTime(CMTime::new(0, 1));
            Ok(writer)
        }
    }

    fn failed(&self, what: &str) -> Error {
        // SAFETY: only reads a property.
        let why = unsafe { self.file.error() };
        let why = why.map_or_else(|| "no reason given".to_owned(), |e| describe(&e));
        Error::Recording(format!("{what}: {why}"))
    }

    /// A buffer of the encoder's, with this picture.
    fn buffer(&self, nv12: &[u8]) -> Result<CFRetained<CVPixelBuffer>> {
        // SAFETY: there is a pool once writing has started.
        let pool = unsafe { self.adaptor.pixelBufferPool() }
            .ok_or_else(|| self.failed("the encoder takes no pictures"))?;
        let mut buffer = std::ptr::null_mut();
        // SAFETY: `buffer` can be written to.
        let result = unsafe {
            CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut buffer))
        };
        let buffer = NonNull::new(buffer)
            .filter(|_| result == kCVReturnSuccess)
            .ok_or_else(|| Error::Recording(format!("no room for a picture ({result})")))?;
        // SAFETY: it was created for us.
        let buffer = unsafe { CFRetained::from_raw(buffer) };
        let flags = CVPixelBufferLockFlags(0);
        // SAFETY: unlocked below, with the same flags.
        let result = unsafe { CVPixelBufferLockBaseAddress(&buffer, flags) };
        if result != kCVReturnSuccess {
            return Err(Error::Recording(format!(
                "no room for a picture ({result})"
            )));
        }
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        let (luma, chroma) = nv12.split_at(width * height);
        for (plane, from) in [(0, luma), (1, chroma)] {
            let to = CVPixelBufferGetBaseAddressOfPlane(&buffer, plane).cast::<u8>();
            let pitch = CVPixelBufferGetBytesPerRowOfPlane(&buffer, plane);
            if to.is_null() {
                continue;
            }
            for (i, row) in from.chunks_exact(width).enumerate() {
                // SAFETY: the pool's buffers have this size and format, so the
                // plane has these rows, each at least as wide.
                unsafe {
                    std::ptr::copy_nonoverlapping(row.as_ptr(), to.add(i * pitch), width);
                }
            }
        }
        // SAFETY: it was locked above.
        unsafe { CVPixelBufferUnlockBaseAddress(&buffer, flags) };
        Ok(buffer)
    }
}

impl Encoder for Writer {
    fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()> {
        // The last picture is shown until there is another.
        let Some(nv12) = nv12 else { return Ok(()) };
        autoreleasepool(|_| {
            let start = Instant::now();
            // SAFETY: only used on this thread, and only given a picture when
            // it is ready for one.
            unsafe {
                while !self.input.isReadyForMoreMediaData() {
                    if self.file.status() != AVAssetWriterStatus::Writing
                        || start.elapsed() > PATIENCE
                    {
                        return Err(self.failed("could not write the video"));
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                let buffer = self.buffer(nv12)?;
                #[allow(clippy::cast_possible_wrap)]
                let time = CMTime::new(number as i64, RATE as i32);
                if self
                    .adaptor
                    .appendPixelBuffer_withPresentationTime(&buffer, time)
                {
                    Ok(())
                } else {
                    Err(self.failed("could not write the video"))
                }
            }
        })
    }

    fn finish(&mut self, length: Duration) -> Result<()> {
        // SAFETY: only used on this thread, and only finished once.
        unsafe {
            if self.file.status() != AVAssetWriterStatus::Writing {
                return Err(self.failed("could not write the video"));
            }
            self.input.markAsFinished();
            let end = i64::try_from(length.as_micros()).unwrap_or(i64::MAX);
            self.file
                .endSessionAtSourceTime(CMTime::new(end, 1_000_000));
            #[allow(deprecated)] // The new one calls back, and this has to wait.
            if self.file.finishWriting() {
                Ok(())
            } else {
                Err(self.failed("could not complete the video"))
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // SAFETY: it does nothing if the file is complete.
        unsafe {
            if self.file.status() == AVAssetWriterStatus::Writing {
                self.file.cancelWriting();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use image::RgbaImage;

    use super::*;
    use crate::picture::to_nv12;
    use crate::run::time_of;

    /// Every size `video_size` can ask for has to work, also in software.
    #[test]
    fn macos_encodes_these_sizes() {
        let dir = tempfile::tempdir().expect("dir");
        for size in [
            (128, 128),
            (130, 2304),
            (1918, 1078),
            (4096, 2304),
            (2304, 4096),
        ] {
            let path = dir.path().join(format!("{}.mp4", size.0));
            let mut writer = Writer::new(&path, size).expect("writer");
            let start = Instant::now();
            let mut nv12 = Vec::new();
            for i in 0..4_u8 {
                let image = RgbaImage::from_pixel(size.0, size.1, image::Rgba([i * 60; 4]));
                to_nv12(&image, size.0, size.1, &mut nv12);
                writer.write(Some(&nv12), i.into()).expect("write");
            }
            writer.write(None, 9).expect("write");
            writer.finish(time_of(10)).expect("finish");
            println!("{size:?}: {:?}", start.elapsed());
            let info = pixelpouch_video::info(&path).expect("info");
            assert_eq!((info.width, info.height), size);
            let length = info.duration.expect("duration").as_millis();
            assert!((300..=400).contains(&length), "{size:?}: {length} ms");
        }
    }
}
