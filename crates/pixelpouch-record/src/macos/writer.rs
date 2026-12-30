//! The file, from `AVFoundation`. It encodes with the hardware if it can.

use std::path::Path;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{AnyThread as _, Message};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus,
    AVFileTypeMPEG4, AVMediaTypeAudio, AVMediaTypeVideo, AVVideoAverageBitRateKey, AVVideoCodecKey,
    AVVideoCodecTypeH264, AVVideoColorPrimaries_ITU_R_709_2, AVVideoColorPrimariesKey,
    AVVideoColorPropertiesKey, AVVideoCompressionPropertiesKey, AVVideoExpectedSourceFrameRateKey,
    AVVideoHeightKey, AVVideoProfileLevelH264HighAutoLevel, AVVideoProfileLevelKey,
    AVVideoTransferFunction_ITU_R_709_2, AVVideoTransferFunctionKey, AVVideoWidthKey,
    AVVideoYCbCrMatrix_ITU_R_709_2, AVVideoYCbCrMatrixKey,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger,
    kAudioFormatLinearPCM, kAudioFormatMPEG4AAC,
};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{
    CMAudioFormatDescriptionCreate, CMBlockBuffer, CMFormatDescription, CMSampleBuffer,
    CMSampleTimingInfo, CMTime, kCMBlockBufferAssureMemoryNowFlag, kCMTimeInvalid,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelBufferWidthKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVReturnSuccess,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

use super::{describe, failed};
use crate::run::{Encoder, RATE, bit_rate};
use crate::sound::{BIT_RATE, CHANNELS, SAMPLE_RATE};
use crate::{Error, Result};

/// How long the encoder may take before it has room for another picture, or is
/// done.
const PATIENCE: Duration = Duration::from_secs(20);

pub struct Writer {
    file: Retained<AVAssetWriter>,
    input: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    sound: Option<SoundInput>,
    /// The last picture and its number.
    last: Option<(CFRetained<CVPixelBuffer>, u64)>,
    size: (u32, u32),
}

/// Where the sound goes.
struct SoundInput {
    input: Retained<AVAssetWriterInput>,
    format: CFRetained<CMFormatDescription>,
    /// How many samples it was given, for each channel.
    written: i64,
    /// What it had no room for yet.
    waiting: Vec<i16>,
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
    pub fn new(path: &Path, size: (u32, u32), sound: bool) -> Result<Self> {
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
            let sound = if sound {
                let sound = SoundInput::new().map_err(|e| could_not(&e.to_string()))?;
                if !writer.canAddInput(&sound.input) {
                    return Err(could_not("macOS doesn't take the sound"));
                }
                writer.addInput(&sound.input);
                Some(sound)
            } else {
                None
            };
            let writer = Self {
                file: writer,
                input,
                adaptor,
                sound,
                last: None,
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

    fn flush_sound(&mut self) -> Result<()> {
        if self.sound.as_mut().is_none_or(SoundInput::flush) {
            Ok(())
        } else {
            Err(self.failed("could not write the sound"))
        }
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

impl SoundInput {
    fn new() -> Result<Self> {
        let failed = || Error::Recording("macOS can't encode the sound".to_owned());
        // The names of these constants are also their values.
        let settings = [
            ("AVFormatIDKey", kAudioFormatMPEG4AAC),
            ("AVSampleRateKey", SAMPLE_RATE),
            ("AVNumberOfChannelsKey", CHANNELS),
            ("AVEncoderBitRateKey", BIT_RATE),
        ];
        let keys = settings.map(|(key, _)| NSString::from_str(key));
        let values = settings.map(|(_, value)| number(value));
        let settings: Settings =
            NSDictionary::from_retained_objects(&keys.each_ref().map(|k| &**k), &values);
        let frame = CHANNELS * 2;
        let mut samples = AudioStreamBasicDescription {
            mSampleRate: SAMPLE_RATE.into(),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
            mBytesPerPacket: frame,
            mFramesPerPacket: 1,
            mBytesPerFrame: frame,
            mChannelsPerFrame: CHANNELS,
            mBitsPerChannel: 16,
            mReserved: 0,
        };
        let mut format = std::ptr::null();
        // SAFETY: the settings are ones an encoder of macOS has, the pointers
        // are valid, and the format is created for us.
        unsafe {
            let input = AVAssetWriterInput::initWithMediaType_outputSettings(
                AVAssetWriterInput::alloc(),
                AVMediaTypeAudio.ok_or_else(failed)?,
                Some(&settings),
            );
            input.setExpectsMediaDataInRealTime(true);
            CMAudioFormatDescriptionCreate(
                None,
                NonNull::from(&mut samples),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                None,
                NonNull::from(&mut format),
            );
            let format = NonNull::new(format.cast_mut()).ok_or_else(failed)?;
            Ok(Self {
                input,
                format: CFRetained::from_raw(format),
                written: 0,
                waiting: Vec::new(),
            })
        }
    }

    /// Hands over what waits, if there is room. Returns false if that fails.
    fn flush(&mut self) -> bool {
        // SAFETY: only used on this thread, and only given sound when it is
        // ready for that.
        unsafe {
            if self.waiting.is_empty() || !self.input.isReadyForMoreMediaData() {
                return true;
            }
            let Some(buffer) = self.buffer() else {
                return false;
            };
            self.written += buffer.num_samples() as i64;
            self.waiting.clear();
            self.input.appendSampleBuffer(&buffer)
        }
    }

    /// What waits, for the encoder.
    fn buffer(&self) -> Option<CFRetained<CMSampleBuffer>> {
        let bytes = size_of_val(&self.waiting[..]);
        let frame = CHANNELS as usize * 2;
        #[allow(clippy::cast_possible_wrap)]
        // SAFETY: only makes times.
        let timing = unsafe {
            CMSampleTimingInfo {
                duration: CMTime::new(1, SAMPLE_RATE as i32),
                presentationTimeStamp: CMTime::new(self.written, SAMPLE_RATE as i32),
                decodeTimeStamp: kCMTimeInvalid,
            }
        };
        let (mut block, mut sample) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: the pointers are valid, the block has room for these bytes,
        // and both objects are created for us.
        unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                std::ptr::null_mut(),
                bytes,
                None,
                std::ptr::null(),
                0,
                bytes,
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut block),
            );
            let block = CFRetained::from_raw(NonNull::new(block)?);
            let from = NonNull::from(&self.waiting[..]).cast();
            if CMBlockBuffer::replace_data_bytes(from, &block, 0, bytes) != 0 {
                return None;
            }
            #[allow(clippy::cast_possible_wrap)]
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(&self.format),
                (bytes / frame) as isize,
                1,
                &raw const timing,
                1,
                &raw const frame,
                NonNull::from(&mut sample),
            );
            Some(CFRetained::from_raw(NonNull::new(sample)?))
        }
    }
}

impl Encoder for Writer {
    fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()> {
        // The last picture is shown until there is another. But the sound has
        // to wait for the pictures, so there it comes again after a while.
        let again = self.sound.is_some()
            && (self.last.as_ref()).is_some_and(|(_, last)| number >= last + u64::from(RATE) / 4);
        if nv12.is_none() && !again {
            return Ok(());
        }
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
                    self.flush_sound()?;
                    std::thread::sleep(Duration::from_millis(2));
                }
                let buffer = match (nv12, self.last.take()) {
                    (Some(nv12), _) => self.buffer(nv12)?,
                    (None, Some((last, _))) => last,
                    (None, None) => return Ok(()),
                };
                #[allow(clippy::cast_possible_wrap)]
                let time = CMTime::new(number as i64, RATE as i32);
                if self
                    .adaptor
                    .appendPixelBuffer_withPresentationTime(&buffer, time)
                {
                    self.last = Some((buffer, number));
                    Ok(())
                } else {
                    Err(self.failed("could not write the video"))
                }
            }
        })
    }

    fn write_sound(&mut self, samples: &[i16]) -> Result<()> {
        if let Some(sound) = &mut self.sound {
            sound.waiting.extend_from_slice(samples);
        }
        autoreleasepool(|_| self.flush_sound())
    }

    fn finish(&mut self, length: Duration) -> Result<()> {
        // SAFETY: only used on this thread, and only finished once.
        unsafe {
            if self.file.status() != AVAssetWriterStatus::Writing {
                return Err(self.failed("could not write the video"));
            }
            self.input.markAsFinished();
            let start = Instant::now();
            while self.sound.as_ref().is_some_and(|s| !s.waiting.is_empty()) {
                self.flush_sound()?;
                if start.elapsed() > PATIENCE {
                    return Err(self.failed("the encoder is stuck"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if let Some(sound) = &self.sound {
                sound.input.markAsFinished();
            }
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
            let mut writer = Writer::new(&path, size, false).expect("writer");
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

    /// With pictures that stay the same, and sound that comes later than them.
    #[test]
    fn pictures_and_sound_wait_for_each_other() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("sound.mp4");
        let mut writer = Writer::new(&path, (640, 480), true).expect("writer");
        let start = Instant::now();
        let picture = vec![100; 640 * 480 * 3 / 2];
        for i in 0..300 {
            writer
                .write((i < 60).then_some(&picture[..]), i)
                .expect("write");
            if i >= 8 {
                writer.write_sound(&[1000; 3200]).expect("sound");
            }
        }
        for _ in 0..8 {
            writer.write_sound(&[1000; 3200]).expect("sound");
        }
        writer.finish(time_of(300)).expect("finish");
        println!("{:?}", start.elapsed());
        let info = pixelpouch_video::info(&path).expect("info");
        assert_eq!(info.duration.expect("duration").as_millis(), 10_000);
    }
}
