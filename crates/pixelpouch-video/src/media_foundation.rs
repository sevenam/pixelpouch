//! All pictures of a video, one after the other, and its sound, through Media
//! Foundation.
//!
//! The "N" editions of Windows come without it. Its functions are looked up
//! when they are needed, as the app wouldn't even start there otherwise.

use std::ffi::c_void;
use std::path::Path;
use std::time::Duration;

use image::{RgbaImage, imageops};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaBuffer, IMFMediaType, IMFSample, IMFSourceReader,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MF_MT_VIDEO_ROTATION, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION,
    MFAudioFormat_Float, MFMediaType_Audio, MFMediaType_Video, MFSTARTUP_LITE, MFVideoArea,
    MFVideoFormat_RGB32,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, Result, s, w};

use crate::pictures::{Cut, Sampler, Take};
use crate::sound::{Frame, Hear, Placer, SAMPLE_RATE};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0.cast_unsigned();
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0.cast_unsigned();
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0.cast_unsigned();

/// See [`crate::pictures::pictures`].
pub fn pictures(path: &Path, cut: &Cut, take: Take<'_>) -> std::result::Result<(), String> {
    let platform = platform()?;
    let mut reader = Reader::open(&platform, path, cut.start).map_err(|e| e.to_string())?;
    let mut sampler = Sampler::new(cut, &Picture::read, take);
    while let Some((at, picture)) = reader.next().map_err(|e| e.to_string())? {
        if !sampler.offer(at, picture)? {
            break;
        }
    }
    sampler.finish()
}

/// See [`crate::sound::sound`].
pub fn sound(path: &Path, start: Duration, take: Hear<'_>) -> std::result::Result<(), String> {
    let platform = platform()?;
    let mut read = || -> Result<()> {
        let source = open_sound(&platform, path, start)?;
        let mut placer = Placer::new(start, take);
        loop {
            let (flags, ticks, sample) = read_sample(&source, AUDIO)?;
            if let Some(sample) = sample
                && !placer.offer(ticks * 100, frames(&sample)?)
            {
                return Ok(());
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0.cast_unsigned() != 0 {
                return Ok(());
            }
        }
    };
    read().map_err(|e| e.to_string())
}

fn platform() -> std::result::Result<Platform, String> {
    Platform::start().map_err(|e| {
        format!(
            "Windows has no Media Foundation, which reads the video. On an \"N\" edition of \
             Windows, install the Media Feature Pack from its optional features ({e})"
        )
    })
}

/// Opens the sound of a video, from this time on or a bit before.
fn open_sound(platform: &Platform, path: &Path, start: Duration) -> Result<IMFSourceReader> {
    let make = &platform.functions;
    let url = HSTRING::from(path);
    // SAFETY: each function stores what it is asked to make. The other calls
    // get interfaces and values that live until they return.
    unsafe {
        let reader: IMFSourceReader =
            made(|p| (make.source_reader)(PCWSTR(url.as_ptr()), std::ptr::null_mut(), p))?;
        reader.SetStreamSelection(ALL, false)?;
        reader.SetStreamSelection(AUDIO, true)?;
        // It converts to this if the sound is something else.
        let wanted: IMFMediaType = made(|p| (make.media_type)(p))?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)?;
        wanted.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)?;
        wanted.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        reader.SetCurrentMediaType(AUDIO, None, &wanted)?;
        go_to(&reader, start)?;
        Ok(reader)
    }
}

/// Goes to this time, or a bit before, where others aren't needed.
fn go_to(reader: &IMFSourceReader, start: Duration) -> Result<()> {
    if start.is_zero() {
        return Ok(());
    }
    let ticks = i64::try_from(start.as_nanos() / 100).unwrap_or(i64::MAX);
    // SAFETY: both values live until it returns.
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(ticks)) }
}

/// What comes next in a stream: flags, a time in steps of 100 ns, and the
/// sample if there is one.
fn read_sample(reader: &IMFSourceReader, stream: u32) -> Result<(u32, i64, Option<IMFSample>)> {
    let (mut flags, mut ticks, mut sample) = (0, 0, None);
    // SAFETY: the pointers are valid.
    unsafe {
        reader.ReadSample(
            stream,
            0,
            None,
            Some(&raw mut flags),
            Some(&raw mut ticks),
            Some(&raw mut sample),
        )?;
    }
    Ok((flags, ticks, sample))
}

/// The sound in a sample, which has two channels of floating point numbers.
fn frames(sample: &IMFSample) -> Result<Vec<Frame>> {
    // SAFETY: the buffer is locked while it is read, and says itself how much
    // there is.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&raw mut start, None, Some(&raw mut length))?;
        let frames = std::slice::from_raw_parts(start, length as usize)
            .chunks_exact(size_of::<Frame>())
            .map(|b| {
                [
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                ]
            })
            .collect();
        buffer.Unlock()?;
        Ok(frames)
    }
}

/// The functions of Media Foundation that this uses.
struct Functions {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
    media_type: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
    source_reader: unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT,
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
                source_reader: find(read_write, s!("MFCreateSourceReaderFromURL"))?,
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
        unsafe { GetProcAddress(library, name) }.ok_or_else(windows::core::Error::from_thread)?;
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
        return Err(windows::core::Error::empty());
    }
    // SAFETY: the caller sees to that.
    Ok(unsafe { T::from_raw(object) })
}

/// Media Foundation while it is in use, on one thread.
struct Platform {
    functions: Functions,
    /// COM was started for it.
    com: bool,
}

impl Platform {
    fn start() -> Result<Self> {
        let functions = Functions::load()?;
        // SAFETY: both are undone in `drop`, on the same thread as this isn't
        // `Send`. If COM runs in another way already, that will do.
        unsafe {
            (functions.startup)(MF_VERSION, MFSTARTUP_LITE).ok()?;
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            Ok(Self { functions, com })
        }
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: once for each start in `start`.
        unsafe {
            let _ = (self.functions.shutdown)();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

/// How the pictures are stored.
#[derive(Debug, Clone, Copy)]
struct Layout {
    width: u32,
    height: u32,
    /// The part that is to be seen: left, top, width and height.
    visible: (u32, u32, u32, u32),
    /// From one row to the next, in bytes; negative if the last one comes
    /// first.
    pitch: i32,
    /// How far it has to be turned clockwise, in degrees.
    turn: u32,
}

struct Reader<'a> {
    /// Goes first.
    source: IMFSourceReader,
    layout: Layout,
    turn: u32,
    _platform: &'a Platform,
}

impl<'a> Reader<'a> {
    fn open(platform: &'a Platform, path: &Path, start: Duration) -> Result<Self> {
        let make = &platform.functions;
        // SAFETY: each function stores what it is asked to make. The other
        // calls get interfaces and values that live until they return.
        unsafe {
            let attributes: IMFAttributes = made(|p| (make.attributes)(p, 1))?;
            // To get RGB.
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let url = HSTRING::from(path);
            let reader: IMFSourceReader =
                made(|p| (make.source_reader)(PCWSTR(url.as_ptr()), attributes.as_raw(), p))?;
            reader.SetStreamSelection(ALL, false)?;
            reader.SetStreamSelection(VIDEO, true)?;
            let turn = reader
                .GetNativeMediaType(VIDEO, 0)?
                .GetUINT32(&MF_MT_VIDEO_ROTATION)
                .unwrap_or_default();
            let wanted: IMFMediaType = made(|p| (make.media_type)(p))?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            reader.SetCurrentMediaType(VIDEO, None, &wanted)?;
            go_to(&reader, start)?;
            Ok(Self {
                layout: layout(&reader, turn)?,
                source: reader,
                turn,
                _platform: platform,
            })
        }
    }

    /// The next picture and when it is shown; `None` at the end.
    fn next(&mut self) -> Result<Option<(Duration, Picture)>> {
        loop {
            let (flags, ticks, sample) = read_sample(&self.source, VIDEO)?;
            let has = |flag: i32| flags & flag.cast_unsigned() != 0;
            if has(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) {
                self.layout = layout(&self.source, self.turn)?;
            }
            if let Some(sample) = sample {
                let nanos = u64::try_from(ticks).unwrap_or_default() * 100;
                let picture = Picture {
                    sample,
                    layout: self.layout,
                };
                return Ok(Some((Duration::from_nanos(nanos), picture)));
            }
            if has(MF_SOURCE_READERF_ENDOFSTREAM.0) {
                return Ok(None);
            }
        }
    }
}

fn layout(reader: &IMFSourceReader, turn: u32) -> Result<Layout> {
    // SAFETY: these only read values, into places that are large enough.
    unsafe {
        let media = reader.GetCurrentMediaType(VIDEO)?;
        let size = media.GetUINT64(&MF_MT_FRAME_SIZE)?;
        #[allow(clippy::cast_possible_truncation)] // the two halves
        let (width, height) = ((size >> 32) as u32, size as u32);
        let mut visible = (0, 0, width, height);
        // Codecs work with blocks, so there can be more rows than there are
        // in the video.
        let mut area = [0_u8; size_of::<MFVideoArea>()];
        if media
            .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)
            .is_ok()
        {
            let area: MFVideoArea = std::ptr::read_unaligned(area.as_ptr().cast());
            let part = (
                u32::try_from(area.OffsetX.value).unwrap_or_default(),
                u32::try_from(area.OffsetY.value).unwrap_or_default(),
                u32::try_from(area.Area.cx).unwrap_or_default(),
                u32::try_from(area.Area.cy).unwrap_or_default(),
            );
            if part.2 > 0 && part.3 > 0 && part.0 + part.2 <= width && part.1 + part.3 <= height {
                visible = part;
            }
        }
        let pitch = media
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map_or(width.cast_signed() * 4, u32::cast_signed);
        Ok(Layout {
            width,
            height,
            visible,
            pitch,
            turn,
        })
    }
}

/// A picture that is still in the memory of Media Foundation.
struct Picture {
    sample: IMFSample,
    layout: Layout,
}

impl Picture {
    fn read(&self) -> std::result::Result<RgbaImage, String> {
        // SAFETY: only takes a reference.
        let buffer = unsafe { self.sample.ConvertToContiguousBuffer() };
        let image = buffer
            .and_then(|buffer| self.copy(&buffer))
            .map_err(|e| e.to_string())?;
        Ok(match self.layout.turn {
            90 => imageops::rotate90(&image),
            180 => imageops::rotate180(&image),
            270 => imageops::rotate270(&image),
            _ => image,
        })
    }

    fn copy(&self, buffer: &IMFMediaBuffer) -> Result<RgbaImage> {
        // SAFETY: the buffer is locked while it is read, and says itself where
        // its first row is and how far it is to the next.
        unsafe {
            if let Ok(rows) = buffer.cast::<IMF2DBuffer>() {
                let (mut first, mut pitch) = (std::ptr::null_mut(), 0);
                rows.Lock2D(&raw mut first, &raw mut pitch)?;
                let image = self.copy_rows(first, pitch);
                rows.Unlock2D()?;
                return Ok(image);
            }
            let (mut start, mut length) = (std::ptr::null_mut(), 0);
            buffer.Lock(&raw mut start, None, Some(&raw mut length))?;
            let Layout { height, pitch, .. } = self.layout;
            let stride = pitch.unsigned_abs() as usize;
            let result = if stride * height as usize <= length as usize {
                let first = if pitch < 0 {
                    start.add(stride * (height as usize - 1))
                } else {
                    start
                };
                Ok(self.copy_rows(first, pitch))
            } else {
                Err(windows::core::Error::empty())
            };
            buffer.Unlock()?;
            result
        }
    }

    /// Copies the part that is to be seen.
    ///
    /// # Safety
    /// There must be a picture of the layout's size, with its first row at
    /// `first` and the next one `pitch` bytes further.
    unsafe fn copy_rows(&self, first: *const u8, pitch: i32) -> RgbaImage {
        let (left, top, width, height) = self.layout.visible;
        debug_assert!(left + width <= self.layout.width);
        let bytes = width as usize * 4;
        let mut image = RgbaImage::new(width, height);
        for (row, to) in image.chunks_exact_mut(bytes).enumerate() {
            // SAFETY: this row is in the picture, by the caller's word.
            let from = unsafe {
                let start = first.offset((top as usize + row).cast_signed() * pitch as isize);
                std::slice::from_raw_parts(start.add(left as usize * 4), bytes)
            };
            for (to, from) in to.chunks_exact_mut(4).zip(from.chunks_exact(4)) {
                to.copy_from_slice(&[from[2], from[1], from[0], u8::MAX]);
            }
        }
        image
    }
}
