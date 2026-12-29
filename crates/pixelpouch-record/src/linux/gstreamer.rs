//! The file, from `GStreamer`, which most desktops have.
//!
//! It is looked up at run time, as the app would otherwise not start without.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::path::Path;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use libloading::Library;

use crate::run::{Encoder, RATE, bit_rate, time_of};
use crate::{Error, Result};

/// How long the encoder may take before it has room for another picture, or is
/// done.
const PATIENCE: Duration = Duration::from_secs(20);
/// Pictures that may wait for the encoder.
const WAITING: usize = 4;
const STATE_NULL: c_int = 1;
const STATE_PLAYING: c_int = 4;
const STATE_CHANGE_FAILURE: c_int = 0;
const MESSAGE_EOS: c_uint = 1 << 0;
const MESSAGE_ERROR: c_uint = 1 << 1;
const FLOW_OK: c_int = 0;

/// The ways to encode, best first, and what the file is then.
const ENCODERS: [Kind; 3] = [
    Kind {
        elements: &["x264enc", "mp4mux"],
        extension: "mp4",
        // Constant quality, which is what text needs.
        encoder: |size, _| {
            format!(
                "x264enc pass=qual quantizer=20 bframes=0 speed-preset=veryfast key-int-max={} bitrate={} \
                 ! video/x-h264,profile=high ! mp4mux",
                RATE * 10,
                // It is the most there may be.
                bit_rate(size) * 2 / 1000,
            )
        },
    },
    Kind {
        elements: &["openh264enc", "h264parse", "mp4mux"],
        extension: "mp4",
        encoder: |size, _| {
            format!(
                "openh264enc bitrate={} gop-size={} ! h264parse ! mp4mux",
                bit_rate(size),
                RATE * 10,
            )
        },
    },
    Kind {
        elements: &["vp8enc", "webmmux"],
        extension: "webm",
        encoder: |size, threads| {
            format!(
                "vp8enc deadline=1 cpu-used=8 end-usage=vbr target-bitrate={} threads={threads} \
                 keyframe-max-dist={} ! webmmux",
                bit_rate(size),
                RATE * 10,
            )
        },
    },
];

struct Kind {
    elements: &'static [&'static str],
    extension: &'static str,
    /// The part of the pipeline from the encoder on, for a video of this size
    /// and with this many threads.
    encoder: fn((u32, u32), usize) -> String,
}

/// The start of a `GstBuffer`, which is the same in every version 1.
#[repr(C)]
struct Buffer {
    mini_object: MiniObject,
    pool: *mut c_void,
    pts: u64,
    dts: u64,
    duration: u64,
}

#[repr(C)]
struct MiniObject {
    kind: usize,
    counts_and_flags: [c_int; 3],
    functions: [*mut c_void; 3],
    private: (c_uint, *mut c_void),
}

/// The start of a `GError`.
#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}

macro_rules! functions {
    ($($library:ident { $($name:ident($($arg:ty),*) $(-> $result:ty)?;)* })*) => {
        /// `GStreamer`'s functions.
        #[derive(Debug, Clone, Copy)]
        struct Functions {
            $($($name: unsafe extern "C" fn($($arg),*) $(-> $result)?,)*)*
        }

        impl Functions {
            /// # Safety
            ///
            /// The libraries must be the ones the functions are declared for.
            unsafe fn load($($library: &'static Library),*) -> Result<Self, libloading::Error> {
                Ok(Self {
                    $($($name: *unsafe { $library.get(concat!(stringify!($name), "\0").as_bytes()) }?,)*)*
                })
            }
        }
    };
}

functions! {
    gst {
        gst_init_check(*mut c_int, *mut c_void, *mut *mut GError) -> c_int;
        gst_element_factory_find(*const c_char) -> *mut c_void;
        gst_parse_launch(*const c_char, *mut *mut GError) -> *mut c_void;
        gst_bin_get_by_name(*mut c_void, *const c_char) -> *mut c_void;
        gst_element_get_bus(*mut c_void) -> *mut c_void;
        gst_element_set_state(*mut c_void, c_int) -> c_int;
        gst_bus_timed_pop_filtered(*mut c_void, u64, c_uint) -> *mut c_void;
        gst_message_parse_error(*mut c_void, *mut *mut GError, *mut *mut c_char);
        gst_mini_object_unref(*mut c_void);
        gst_object_unref(*mut c_void);
        gst_buffer_new_allocate(*mut c_void, usize, *mut c_void) -> *mut Buffer;
        gst_buffer_fill(*mut Buffer, usize, *const c_void, usize) -> usize;
    }
    app {
        gst_app_src_push_buffer(*mut c_void, *mut Buffer) -> c_int;
        gst_app_src_end_of_stream(*mut c_void) -> c_int;
        gst_app_src_get_current_level_bytes(*mut c_void) -> u64;
    }
    glib {
        g_error_free(*mut GError);
        g_free(*mut c_void);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GStreamer(Functions);

fn missing(what: &str) -> Error {
    Error::Recording(format!(
        "{what}. Recording needs GStreamer 1 with its \"good\" plugins, and the \"ugly\" ones for \
         MP4 files (packages gstreamer1.0-plugins-good and gstreamer1.0-plugins-ugly, or similar)"
    ))
}

impl GStreamer {
    pub fn load() -> Result<Self> {
        // It can't be unloaded once it has threads.
        let library = |name: &str| {
            // SAFETY: loading GStreamer has no side effects that matter.
            unsafe { Library::new(name) }.map(|l| &*Box::leak(Box::new(l)))
        };
        let functions = library("libgstreamer-1.0.so.0").and_then(|gst| {
            let app = library("libgstapp-1.0.so.0")?;
            let glib = library("libglib-2.0.so.0")?;
            // SAFETY: that is their interface, which stays the same in all of
            // version 1 (and 2, for GLib).
            unsafe { Functions::load(gst, app, glib) }
        });
        let f = functions.map_err(|e| {
            tracing::warn!(error = %e, "no GStreamer");
            missing("GStreamer isn't installed")
        })?;
        let this = Self(f);
        let mut error = null_mut();
        // SAFETY: it may be called more than once, and takes no arguments
        // here.
        if unsafe { (f.gst_init_check)(null_mut(), null_mut(), &raw mut error) } == 0 {
            return Err(Error::Recording(format!(
                "GStreamer doesn't start: {}",
                this.take(error)
            )));
        }
        this.kind()?;
        Ok(this)
    }

    fn has(self, element: &str) -> bool {
        let Ok(name) = CString::new(element) else {
            return false;
        };
        // SAFETY: the name is a valid string, and what is returned is ours.
        unsafe {
            let factory = (self.0.gst_element_factory_find)(name.as_ptr());
            if !factory.is_null() {
                (self.0.gst_object_unref)(factory);
            }
            !factory.is_null()
        }
    }

    /// The first way of encoding there is everything for.
    fn kind(self) -> Result<&'static Kind> {
        if !["appsrc", "videoconvert", "filesink"]
            .iter()
            .all(|e| self.has(e))
        {
            return Err(missing("GStreamer's \"base\" plugins aren't installed"));
        }
        let kind = ENCODERS
            .iter()
            .find(|k| k.elements.iter().all(|e| self.has(e)))
            .ok_or_else(|| missing("GStreamer has nothing to encode videos with"))?;
        tracing::debug!(encoder = kind.elements[0], "encoding with GStreamer");
        Ok(kind)
    }

    /// The text of an error, which is freed.
    fn take(self, error: *mut GError) -> String {
        if error.is_null() {
            return "no reason given".to_owned();
        }
        // SAFETY: it is a valid error with a string, and ours.
        unsafe {
            let text = CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned();
            (self.0.g_error_free)(error);
            text
        }
    }

    pub fn writer(self, path: &Path, size: (u32, u32)) -> Result<Writer> {
        self.writer_of(self.kind()?, path, size)
    }

    fn writer_of(self, kind: &Kind, path: &Path, size: (u32, u32)) -> Result<Writer> {
        let path = path
            .to_str()
            .ok_or_else(|| Error::Recording("the video's path isn't Unicode".to_owned()))?
            .replace('\\', r"\\")
            .replace('"', "\\\"");
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        let (width, height) = size;
        let pipeline = format!(
            "appsrc name=src format=time max-bytes=0 caps=\"video/x-raw,format=NV12,\
             width={width},height={height},framerate={RATE}/1,interlace-mode=progressive,\
             pixel-aspect-ratio=1/1,colorimetry=bt709\" ! videoconvert ! {} ! \
             filesink location=\"{path}\"",
            (kind.encoder)(size, threads.min(16)),
        );
        let pipeline = CString::new(pipeline)
            .map_err(|_| Error::Recording("the video's path has a null in it".to_owned()))?;
        let mut error = null_mut();
        // SAFETY: the strings are valid, and what is returned is only used if
        // it is there.
        unsafe {
            let pipeline = (self.0.gst_parse_launch)(pipeline.as_ptr(), &raw mut error);
            if !error.is_null() || pipeline.is_null() {
                if !pipeline.is_null() {
                    (self.0.gst_object_unref)(pipeline);
                }
                return Err(Error::Recording(format!(
                    "could not start the video: {}",
                    self.take(error)
                )));
            }
            let writer = Writer {
                gst: self,
                pipeline,
                source: (self.0.gst_bin_get_by_name)(pipeline, c"src".as_ptr()),
                bus: (self.0.gst_element_get_bus)(pipeline),
                size,
                extension: kind.extension,
                last: Vec::new(),
                last_number: 0,
            };
            if (self.0.gst_element_set_state)(pipeline, STATE_PLAYING) == STATE_CHANGE_FAILURE {
                writer.check()?;
                return Err(Error::Recording("could not start the video".to_owned()));
            }
            Ok(writer)
        }
    }
}

pub struct Writer {
    gst: GStreamer,
    /// These are ours, and stay until this is dropped.
    pipeline: *mut c_void,
    source: *mut c_void,
    bus: *mut c_void,
    size: (u32, u32),
    extension: &'static str,
    /// The last picture, the way `GStreamer` wants it, and its number.
    last: Vec<u8>,
    last_number: u64,
}

impl Writer {
    /// What the file is.
    pub fn extension(&self) -> &'static str {
        self.extension
    }

    /// The next message of these kinds, waiting for it this long. Fails if it
    /// is an error.
    fn message(&self, kinds: c_uint, wait: Duration) -> Result<bool> {
        let f = &self.gst.0;
        let wait = u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: the bus is valid, the message ours, and it is an error where
        // it is read as one, as nothing else is asked for then.
        unsafe {
            let error = (f.gst_bus_timed_pop_filtered)(self.bus, 0, MESSAGE_ERROR);
            let message = if error.is_null() {
                (f.gst_bus_timed_pop_filtered)(self.bus, wait, kinds)
            } else {
                error
            };
            if message.is_null() {
                return Ok(false);
            }
            let (mut why, mut details) = (null_mut(), null_mut());
            let is_error = !error.is_null() || kinds == MESSAGE_ERROR;
            if is_error {
                (f.gst_message_parse_error)(message, &raw mut why, &raw mut details);
            }
            (f.gst_mini_object_unref)(message);
            if !is_error {
                return Ok(true);
            }
            if !details.is_null() {
                let text = CStr::from_ptr(details).to_string_lossy();
                tracing::warn!(details = %text, "GStreamer failed");
                (f.g_free)(details.cast());
            }
            Err(Error::Recording(format!(
                "could not write the video: {}",
                self.gst.take(why)
            )))
        }
    }

    /// Fails if something went wrong.
    fn check(&self) -> Result<()> {
        self.message(MESSAGE_ERROR, Duration::ZERO).map(|_| ())
    }

    /// Hands over `last` as picture `number`.
    fn push(&mut self, number: u64) -> Result<()> {
        let f = self.gst.0;
        let start = Instant::now();
        loop {
            self.check()?;
            // SAFETY: the source is valid.
            let waiting = unsafe { (f.gst_app_src_get_current_level_bytes)(self.source) };
            if waiting < (WAITING * self.last.len()) as u64 {
                break;
            }
            if start.elapsed() > PATIENCE {
                return Err(Error::Recording("the encoder is stuck".to_owned()));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let nanos = |n| u64::try_from(time_of(n).as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: the buffer has room for the picture, is only ours until it
        // is pushed, and starts as declared above.
        let result = unsafe {
            let buffer = (f.gst_buffer_new_allocate)(null_mut(), self.last.len(), null_mut());
            if buffer.is_null() {
                return Err(Error::Recording("no room for a picture".to_owned()));
            }
            (f.gst_buffer_fill)(buffer, 0, self.last.as_ptr().cast(), self.last.len());
            (*buffer).pts = nanos(number);
            (*buffer).duration = nanos(number + 1) - nanos(number);
            (f.gst_app_src_push_buffer)(self.source, buffer)
        };
        self.last_number = number;
        if result != FLOW_OK {
            self.message(MESSAGE_ERROR, Duration::from_secs(1))?;
            return Err(Error::Recording("the encoder stopped".to_owned()));
        }
        Ok(())
    }
}

impl Encoder for Writer {
    fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()> {
        // The last picture is shown until there is another, but not for too
        // long, so that players can jump to any time.
        match nv12 {
            Some(nv12) => aligned(nv12, self.size.0 as usize, &mut self.last),
            None if number >= self.last_number + u64::from(RATE) => {}
            None => return self.check(),
        }
        self.push(number)
    }

    fn finish(&mut self, length: Duration) -> Result<()> {
        // The last one lasts as long as a picture does, so it has to be there
        // at the end.
        let mut end = self.last_number;
        while time_of(end + 2) <= length {
            end += 1;
        }
        if end > self.last_number {
            self.push(end)?;
        }
        // SAFETY: the source is valid.
        unsafe { (self.gst.0.gst_app_src_end_of_stream)(self.source) };
        if self.message(MESSAGE_EOS | MESSAGE_ERROR, Duration::ZERO)? {
            return Ok(());
        }
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            if self.message(MESSAGE_EOS, Duration::from_millis(50))? {
                return Ok(());
            }
        }
        Err(Error::Recording("the encoder is stuck".to_owned()))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let f = &self.gst.0;
        // SAFETY: these are ours, and not used again. The file is closed once
        // the pipeline has stopped.
        unsafe {
            (f.gst_element_set_state)(self.pipeline, STATE_NULL);
            for object in [self.source, self.bus, self.pipeline] {
                if !object.is_null() {
                    (f.gst_object_unref)(object);
                }
            }
        }
    }
}

/// Copies a picture `width` pixels wide so that each row starts at a multiple
/// of four bytes, as `GStreamer` expects.
fn aligned(nv12: &[u8], width: usize, out: &mut Vec<u8>) {
    out.clear();
    let gap = width.next_multiple_of(4) - width;
    if gap == 0 {
        out.extend_from_slice(nv12);
        return;
    }
    for row in nv12.chunks_exact(width) {
        out.extend_from_slice(row);
        out.extend(std::iter::repeat_n(0, gap));
    }
}

#[cfg(test)]
mod tests {
    use image::RgbaImage;

    use super::*;
    use crate::picture::to_nv12;

    #[test]
    fn rows_start_at_multiples_of_four() {
        let mut out = Vec::new();
        aligned(&[1, 2, 3, 4, 5, 6], 2, &mut out);
        assert_eq!(out, [1, 2, 0, 0, 3, 4, 0, 0, 5, 6, 0, 0]);
        aligned(&[1; 24], 4, &mut out);
        assert_eq!(out, [1; 24]);
    }

    /// Every size `video_size` can ask for has to work with every encoder
    /// there is.
    #[test]
    fn gstreamer_encodes_these_sizes() {
        let gst = match GStreamer::load() {
            Ok(gst) => gst,
            Err(e) if std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none() => {
                eprintln!("skipped: {e}");
                return;
            }
            Err(e) => panic!("{e}"),
        };
        let dir = tempfile::tempdir().expect("dir");
        for kind in ENCODERS
            .iter()
            .filter(|k| k.elements.iter().all(|e| gst.has(e)))
        {
            for size in [
                (128, 128),
                (130, 2304),
                (1918, 1078),
                (4096, 2304),
                (2304, 4096),
            ] {
                let name = format!("a \"{}\".{}", size.0, kind.extension);
                let path = dir.path().join(name);
                let mut writer = gst.writer_of(kind, &path, size).expect("writer");
                let start = Instant::now();
                let mut nv12 = Vec::new();
                for i in 0..4_u8 {
                    let image = RgbaImage::from_pixel(size.0, size.1, image::Rgba([i * 60; 4]));
                    to_nv12(&image, size.0, size.1, &mut nv12);
                    writer.write(Some(&nv12), i.into()).expect("write");
                }
                writer.write(None, 9).expect("write");
                writer.finish(time_of(10)).expect("finish");
                drop(writer);
                println!("{} {size:?}: {:?}", kind.elements[0], start.elapsed());
                let info = pixelpouch_video::info(&path).expect("info");
                assert_eq!((info.width, info.height), size);
                let length = info.duration.expect("duration").as_millis();
                assert!((300..=400).contains(&length), "{size:?}: {length} ms");
            }
        }
    }

    #[test]
    fn a_full_disk_is_noticed() {
        let Ok(gst) = GStreamer::load() else { return };
        if !Path::new("/dev/full").exists() {
            return;
        }
        let Ok(mut writer) = gst.writer(Path::new("/dev/full"), (640, 480)) else {
            return;
        };
        let mut nv12 = vec![128_u8; 640 * 480 * 3 / 2];
        let result = (0..200_u8)
            .try_for_each(|i| {
                for (n, byte) in nv12.iter_mut().enumerate() {
                    *byte = byte.wrapping_mul(31).wrapping_add(i ^ n.to_le_bytes()[0]);
                }
                writer.write(Some(&nv12), i.into())
            })
            .and_then(|()| writer.finish(time_of(200)));
        assert!(matches!(result, Err(Error::Recording(_))), "{result:?}");
    }
}
