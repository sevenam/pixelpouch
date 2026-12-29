//! Writes an MP4 file with Media Foundation.
//!
//! The "N" editions of Windows come without it. Its functions are looked up
//! when they are needed, as the app wouldn't even start there otherwise.

use std::ffi::c_void;
use std::path::Path;

use ::windows::Win32::Foundation::HMODULE;
use ::windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSinkWriter, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_TRANSCODE_CONTAINERTYPE, MF_VERSION,
    MFMediaType_Video, MFNominalRange_16_235, MFSTARTUP_LITE, MFTranscodeContainerType_MPEG4,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709,
    MFVideoTransFunc_709, MFVideoTransferMatrix_BT709, eAVEncH264VProfile_High,
};
use ::windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use ::windows::core::{HRESULT, HSTRING, Interface, PCSTR, PCWSTR, Result, s, w};

use super::{failed, ticks};
use crate::run::{RATE, time_of};

/// The functions of Media Foundation that this uses.
#[derive(Clone, Copy)]
struct Functions {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
    media_type: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
    sample: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
    buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT,
    sink_writer:
        unsafe extern "system" fn(PCWSTR, *mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT,
}

impl Functions {
    fn load() -> Result<Self> {
        // SAFETY: a library of Windows, which stays loaded.
        let load = |name| unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) };
        let platform = load(w!("mfplat.dll"))?;
        let read_write = load(w!("mfreadwrite.dll"))?;
        // SAFETY: the fields have the signatures in mfapi.h and mfreadwrite.h.
        unsafe {
            Ok(Self {
                startup: find(platform, s!("MFStartup"))?,
                shutdown: find(platform, s!("MFShutdown"))?,
                attributes: find(platform, s!("MFCreateAttributes"))?,
                media_type: find(platform, s!("MFCreateMediaType"))?,
                sample: find(platform, s!("MFCreateSample"))?,
                buffer: find(platform, s!("MFCreateMemoryBuffer"))?,
                sink_writer: find(read_write, s!("MFCreateSinkWriterFromURL"))?,
            })
        }
    }
}

/// Looks up a function.
///
/// # Safety
/// `F` must be the type of a pointer to that function.
unsafe fn find<F: Copy>(library: HMODULE, name: PCSTR) -> Result<F> {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    // SAFETY: the library is loaded and the name ends with a zero.
    let found =
        unsafe { GetProcAddress(library, name) }.ok_or_else(::windows::core::Error::from_thread)?;
    // SAFETY: both are pointers to functions, and the caller vouches for `F`.
    Ok(unsafe { std::mem::transmute_copy(&found) })
}

/// Has `create` make an object of the type `T`.
///
/// # Safety
/// On success it must have stored one, for the caller to release.
unsafe fn made<T: Interface>(create: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut object = std::ptr::null_mut();
    create(&raw mut object).ok()?;
    if object.is_null() {
        return Err(::windows::core::Error::empty());
    }
    // SAFETY: the caller sees to that.
    Ok(unsafe { T::from_raw(object) })
}

/// Media Foundation while it is in use.
struct Platform(Functions);

impl Platform {
    fn start() -> Result<Self> {
        let functions = Functions::load()?;
        // SAFETY: undone in `drop`.
        unsafe { (functions.startup)(MF_VERSION, MFSTARTUP_LITE) }.ok()?;
        Ok(Self(functions))
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: once for the start in `start`.
        let _ = unsafe { (self.0.shutdown)() };
    }
}

pub struct Sink {
    /// `None` once it is closed.
    writer: Option<IMFSinkWriter>,
    stream: u32,
    /// The last picture, which can be written more than once.
    last: Option<IMFMediaBuffer>,
    /// Goes last.
    platform: Platform,
}

impl Sink {
    /// Starts a file for pictures of this size, using the encoder of the
    /// graphics card if `by_card`.
    pub fn new(path: &Path, size: (u32, u32), by_card: bool) -> crate::Result<Self> {
        let platform = Platform::start().map_err(|e| {
            crate::Error::Recording(format!(
                "Windows has no Media Foundation, which makes the video. On an \"N\" edition of \
                 Windows, install the Media Feature Pack from its optional features ({e})"
            ))
        })?;
        Self::open(platform, path, size, by_card)
            .map_err(failed("Windows can't make a video of this"))
    }

    fn open(platform: Platform, path: &Path, size: (u32, u32), by_card: bool) -> Result<Self> {
        let make = platform.0;
        // SAFETY: each function stores what it is asked to make. The other
        // calls get interfaces and values that live until they return.
        unsafe {
            let attributes: IMFAttributes = made(|p| (make.attributes)(p, 2))?;
            attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, by_card.into())?;
            let url = HSTRING::from(path);
            let writer: IMFSinkWriter = made(|p| {
                (make.sink_writer)(
                    PCWSTR(url.as_ptr()),
                    std::ptr::null_mut(),
                    attributes.as_raw(),
                    p,
                )
            })?;
            let output: IMFMediaType = made(|p| (make.media_type)(p))?;
            describe(&output, size)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bit_rate(size))?;
            output.SetUINT32(
                &MF_MT_MPEG2_PROFILE,
                eAVEncH264VProfile_High.0.cast_unsigned(),
            )?;
            // For going to any place in the video quickly.
            output.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, 2 * RATE)?;
            let stream = writer.AddStream(&output)?;
            let input: IMFMediaType = made(|p| (make.media_type)(p))?;
            describe(&input, size)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            writer.SetInputMediaType(stream, &input, None)?;
            writer.BeginWriting()?;
            Ok(Self {
                writer: Some(writer),
                stream,
                last: None,
                platform,
            })
        }
    }

    /// See [`crate::run::Encoder::write`].
    pub fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> crate::Result<()> {
        self.try_write(nv12, number)
            .map_err(failed("the video could not be written"))
    }

    fn try_write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()> {
        if let Some(nv12) = nv12 {
            self.last = Some(self.buffer(nv12)?);
        }
        let (Some(buffer), Some(writer)) = (&self.last, &self.writer) else {
            return Ok(());
        };
        let at = ticks(time_of(number));
        // SAFETY: the function stores a sample, and nobody writes to the buffer
        // any more.
        unsafe {
            let sample: IMFSample = made(|p| (self.platform.0.sample)(p))?;
            sample.AddBuffer(buffer)?;
            sample.SetSampleTime(at)?;
            sample.SetSampleDuration(ticks(time_of(number + 1)) - at)?;
            writer.WriteSample(self.stream, &sample)
        }
    }

    fn buffer(&self, bytes: &[u8]) -> Result<IMFMediaBuffer> {
        let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        // SAFETY: the buffer has room for `length` bytes, and is locked while
        // they are copied.
        unsafe {
            let buffer: IMFMediaBuffer = made(|p| (self.platform.0.buffer)(length, p))?;
            let mut to = std::ptr::null_mut();
            buffer.Lock(&raw mut to, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            Ok(buffer)
        }
    }

    /// Completes the file.
    pub fn finish(&mut self) -> crate::Result<()> {
        let result = match &self.writer {
            // SAFETY: has no conditions.
            Some(writer) => unsafe { writer.Finalize() },
            None => Ok(()),
        };
        self.close();
        result.map_err(failed("the video could not be completed"))
    }

    /// Lets go of the file.
    pub fn close(&mut self) {
        self.last = None;
        self.writer = None;
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        // Before the platform.
        self.close();
    }
}

/// What the pictures that go in and the video have in common.
///
/// # Safety
/// None in particular; these are calls to Windows.
unsafe fn describe(media: &IMFMediaType, (width, height): (u32, u32)) -> Result<()> {
    let pair = |a: u32, b: u32| u64::from(a) << 32 | u64::from(b);
    let number = |n: i32| n.cast_unsigned();
    // SAFETY: only stores values.
    unsafe {
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
        media.SetUINT64(&MF_MT_FRAME_RATE, pair(RATE, 1))?;
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        media.SetUINT32(
            &MF_MT_INTERLACE_MODE,
            number(MFVideoInterlace_Progressive.0),
        )?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, number(MFNominalRange_16_235.0))?;
        media.SetUINT32(&MF_MT_YUV_MATRIX, number(MFVideoTransferMatrix_BT709.0))?;
        media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, number(MFVideoPrimaries_BT709.0))?;
        media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, number(MFVideoTransFunc_709.0))
    }
}

/// Bits per second: enough for text to stay sharp while it scrolls. Pictures
/// that don't change take far less.
fn bit_rate((width, height): (u32, u32)) -> u32 {
    let bits = u64::from(width) * u64::from(height) * u64::from(RATE) / 8;
    u32::try_from(bits.clamp(1_500_000, 40_000_000)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_hd_gets_eight_megabits() {
        assert_eq!(bit_rate((1920, 1080)), 7_776_000);
        assert_eq!(bit_rate((128, 128)), 1_500_000);
        assert_eq!(bit_rate((4096, 2304)), 35_389_440);
    }
}
