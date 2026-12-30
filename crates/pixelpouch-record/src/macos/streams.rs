//! The pictures, from `ScreenCaptureKit`: a stream for each monitor, already
//! scaled, converted and with the cursor.

use std::ptr::NonNull;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass as _, Message, define_class, msg_send, sel};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{kCGColorSpaceSRGB, kCGDisplayStreamYCbCrMatrix_ITU_R_709_2};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidthOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVReturnSuccess,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamErrorCode, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use pixelpouch_capture::{CaptureBackend as _, CaptureOptions, Rect};

use super::{describe, failed};
use crate::parts::{Layout, Part};
use crate::picture::to_nv12;
use crate::run::{RATE, Source};
use crate::{Error, Result};

/// How long macOS may take for an answer or the first picture.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long to wait for the first picture before taking a screenshot instead.
const SOON: Duration = Duration::from_millis(500);

/// The streams, which run until this is dropped.
pub struct Streams {
    /// The outputs too, as the streams don't keep them.
    running: Vec<(Retained<SCStream>, Retained<Output>)>,
    shared: Arc<Shared>,
    /// The last picture that was returned.
    picture: Vec<u8>,
    was_stopped: bool,
    /// What the whole picture shows, in desktop units.
    area: Rect,
    cursor: bool,
}

/// What the streams write to, from threads of their own.
#[derive(Debug)]
struct Shared {
    now: Mutex<Now>,
    /// When there is a new picture, or a stream has ended.
    news: Condvar,
}

#[derive(Debug)]
struct Now {
    picture: Vec<u8>,
    /// The width and height of the picture.
    size: (u32, u32),
    changed: bool,
    /// The parts that have no picture yet.
    missing: Vec<bool>,
    ended: Option<End>,
}

#[derive(Debug)]
struct End {
    by_user: bool,
    why: String,
}

impl Shared {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits up to `time` for the parts that have no picture yet.
    fn wait_for_all(&self, time: Duration) -> MutexGuard<'_, Now> {
        self.news
            .wait_timeout_while(self.now(), time, |now| {
                now.ended.is_none() && now.missing.contains(&true)
            })
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

impl Streams {
    /// Starts them, to show `area`. The window of this process that has the title `leave_out`
    /// isn't in the pictures.
    pub fn new(layout: &Layout, area: Rect, cursor: bool, leave_out: Option<&str>) -> Result<Self> {
        let content = content()?;
        let left_out = leave_out.map_or_else(NSArray::new, |title| own_windows(&content, title));
        tracing::debug!(windows = left_out.count(), "left out of the recording");
        let (width, height) = layout.video;
        let luma = width as usize * height as usize;
        // Black, where there is no monitor.
        let mut picture = vec![16; luma];
        picture.resize(luma * 3 / 2, 128);
        let mut streams = Self {
            running: Vec::new(),
            shared: Arc::new(Shared {
                now: Mutex::new(Now {
                    picture,
                    size: layout.video,
                    changed: false,
                    missing: vec![true; layout.parts.len()],
                    ended: None,
                }),
                news: Condvar::new(),
            }),
            picture: Vec::new(),
            was_stopped: false,
            area,
            cursor,
        };
        for (index, part) in layout.parts.iter().enumerate() {
            let output = Output::new(Ivars {
                shared: Arc::clone(&streams.shared),
                index,
                place: part.place,
            });
            let stream = stream(&content, &left_out, part, cursor, &output)?;
            // Dropping `streams` stops it, also if it doesn't start.
            streams.running.push((stream.clone(), output));
            wait("could not start recording", |done| {
                // SAFETY: the stream is set up.
                unsafe { stream.startCaptureWithCompletionHandler(Some(done)) }
            })?;
        }
        Ok(streams)
    }

    /// Has a screenshot be the first picture. macOS may give none until
    /// something changes on that part of the screen.
    fn start_with_screenshot(&self) -> Result<()> {
        let options = CaptureOptions {
            include_cursor: self.cursor,
        };
        let shot = pixelpouch_capture::default_backend().capture_rect(self.area, &options)?;
        let mut picture = Vec::new();
        let (width, height) = self.shared.now().size;
        to_nv12(&shot.image, width, height, &mut picture);
        let mut now = self.shared.now();
        if now.missing.contains(&true) {
            tracing::debug!("nothing changes yet; starting with a screenshot");
            now.picture = picture;
            now.changed = true;
            now.missing.fill(false);
        }
        Ok(())
    }
}

impl Source for Streams {
    fn next(&mut self) -> Result<Option<&[u8]>> {
        let late = {
            let now = self.shared.wait_for_all(SOON);
            now.ended.is_none() && now.missing.contains(&true)
        };
        if late && let Err(e) = self.start_with_screenshot() {
            tracing::warn!(error = %e, "no screenshot to start with");
        }
        let mut now = self.shared.wait_for_all(PATIENCE);
        if let Some(end) = &now.ended {
            self.was_stopped = end.by_user;
            return Err(Error::Recording(end.why.clone()));
        }
        if now.missing.contains(&true) {
            return Err(Error::Recording("macOS sent no pictures".to_owned()));
        }
        if !std::mem::take(&mut now.changed) {
            return Ok(None);
        }
        self.picture.clone_from(&now.picture);
        Ok(Some(&self.picture))
    }

    fn was_stopped(&self) -> bool {
        self.was_stopped
    }
}

impl Drop for Streams {
    fn drop(&mut self) {
        for (stream, _) in &self.running {
            let stopped = wait("could not stop recording", |done| {
                // SAFETY: it is no more than an error if it doesn't run.
                unsafe { stream.stopCaptureWithCompletionHandler(Some(done)) }
            });
            if let Err(e) = stopped {
                tracing::debug!(error = %e, "stopping a stream");
            }
        }
    }
}

/// Lets `start` begin something, and waits until it is done.
pub fn wait(what: &str, start: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: null, or valid for as long as this runs.
        let error = unsafe { error.as_ref() }.map(describe);
        let _ = tx.send(error);
    });
    start(&done);
    match rx.recv_timeout(PATIENCE) {
        Ok(None) => Ok(()),
        Ok(Some(error)) => Err(Error::Recording(format!("{what}: {error}"))),
        Err(_) => Err(Error::Recording(format!("{what}: macOS doesn't answer"))),
    }
}

/// The monitors and windows there are.
pub fn content() -> Result<Retained<SCShareableContent>> {
    /// To the thread that asked.
    struct Sent(Retained<SCShareableContent>);
    // SAFETY: it never changes, and the thread it comes from is done with it.
    unsafe impl Send for Sent {}

    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: null, or valid for as long as this runs.
            let (content, error) = unsafe { (content.as_ref(), error.as_ref()) };
            let _ = tx.send(match content {
                Some(content) => Ok(Sent(content.retain())),
                None => Err(error.map_or_else(|| "no reason given".to_owned(), describe)),
            });
        },
    );
    // SAFETY: the block takes what the method gives.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(false, false, &done);
    }
    let why = match rx.recv_timeout(PATIENCE) {
        Ok(Ok(content)) => return Ok(content.0),
        Ok(Err(why)) => why,
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
            "macOS doesn't answer".to_owned()
        }
    };
    Err(Error::Recording(format!(
        "could not find the screen: {why}"
    )))
}

/// The windows of this process with this title.
fn own_windows(content: &SCShareableContent, title: &str) -> Retained<NSArray<SCWindow>> {
    let own = std::process::id();
    // SAFETY: only reads properties.
    let windows: Vec<_> = unsafe { content.windows() }
        .iter()
        .filter(|w| unsafe {
            w.title().is_some_and(|t| t.to_string() == title)
                && w.owningApplication()
                    .is_some_and(|a| u32::try_from(a.processID()) == Ok(own))
        })
        .collect();
    NSArray::from_retained_slice(&windows)
}

fn stream(
    content: &SCShareableContent,
    left_out: &NSArray<SCWindow>,
    part: &Part,
    cursor: bool,
    output: &Output,
) -> Result<Retained<SCStream>> {
    let [x, y, width, height] = part.shows;
    // SAFETY: the numbers are within what the properties take, the strings are
    // ones made for them, and newer properties are only set where there are.
    unsafe {
        let display = content
            .displays()
            .iter()
            .find(|d| d.displayID() == part.monitor)
            .ok_or_else(|| Error::Recording("the monitor is gone".to_owned()))?;
        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            &display,
            left_out,
        );
        let config = SCStreamConfiguration::new();
        config.setSourceRect(CGRect::new(CGPoint::new(x, y), CGSize::new(width, height)));
        config.setWidth(part.place.width as usize);
        config.setHeight(part.place.height as usize);
        if config.respondsToSelector(sel!(setPreservesAspectRatio:)) {
            // It is off by less than a pixel, which would leave an edge.
            config.setPreservesAspectRatio(false);
        }
        config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
        config.setColorMatrix(kCGDisplayStreamYCbCrMatrix_ITU_R_709_2);
        config.setColorSpaceName(kCGColorSpaceSRGB);
        config.setShowsCursor(cursor);
        // More often than needed, so that each picture is a recent one.
        #[allow(clippy::cast_possible_wrap)]
        config.setMinimumFrameInterval(CMTime::new(1, 2 * RATE as i32));

        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            Some(ProtocolObject::from_ref(output)),
        );
        let queue = DispatchQueue::new("pixelpouch.recording", None);
        stream
            .addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
            .map_err(failed("could not record the screen"))?;
        Ok(stream)
    }
}

#[derive(Debug)]
struct Ivars {
    shared: Arc<Shared>,
    /// Which part this is, and where it goes.
    index: usize,
    place: Rect,
}

define_class!(
    // SAFETY: `NSObject` asks nothing of subclasses, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    #[derive(Debug)]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output(&self, _: &SCStream, sample: &CMSampleBuffer, _: SCStreamOutputType) {
            // SAFETY: the sample is valid. Without a change it has no picture.
            if let Some(picture) = unsafe { sample.image_buffer() } {
                self.show(&picture);
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _: &SCStream, error: &NSError) {
            let shared = &self.ivars().shared;
            shared.now().ended.get_or_insert(End {
                by_user: error.code() == SCStreamErrorCode::UserStopped.0,
                why: describe(error),
            });
            shared.news.notify_all();
        }
    }
);

impl Output {
    fn new(ivars: Ivars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        // SAFETY: the initializer of `NSObject`.
        unsafe { msg_send![super(this), init] }
    }

    /// Copies the picture to its place.
    fn show(&self, picture: &CVPixelBuffer) {
        let Ivars {
            shared,
            index,
            place,
        } = self.ivars();
        let format = CVPixelBufferGetPixelFormatType(picture);
        if format != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange {
            tracing::warn!(format, "a picture in another format");
            return;
        }
        let read_only = CVPixelBufferLockFlags::ReadOnly;
        // SAFETY: unlocked below, with the same flags.
        if unsafe { CVPixelBufferLockBaseAddress(picture, read_only) } != kCVReturnSuccess {
            return;
        }
        let mut now = shared.now();
        let now_ = &mut *now;
        let columns = now_.size.0 as usize;
        let (luma, chroma) = now_.picture.split_at_mut(columns * now_.size.1 as usize);
        let (left, top) = (offset(place.x), offset(place.y));
        let (width, height) = (place.width as usize, place.height as usize);
        for (plane, to, top, rows, values) in [
            (0, luma, top, height, 1),
            (1, chroma, top / 2, height / 2, 2),
        ] {
            let Some(from) = NonNull::new(CVPixelBufferGetBaseAddressOfPlane(picture, plane))
            else {
                continue;
            };
            let pitch = CVPixelBufferGetBytesPerRowOfPlane(picture, plane);
            let there = CVPixelBufferGetHeightOfPlane(picture, plane);
            let bytes = width.min(CVPixelBufferGetWidthOfPlane(picture, plane) * values);
            for row in 0..rows.min(there) {
                // SAFETY: the plane has this many rows and bytes in them, and
                // stays while it is locked.
                let from = unsafe {
                    std::slice::from_raw_parts(from.cast::<u8>().as_ptr().add(row * pitch), bytes)
                };
                let at = (top + row) * columns + left;
                to[at..at + bytes].copy_from_slice(from);
            }
        }
        now.changed = true;
        now.missing[*index] = false;
        drop(now);
        shared.news.notify_all();
        // SAFETY: it was locked above.
        unsafe { CVPixelBufferUnlockBaseAddress(picture, read_only) };
    }
}

fn offset(at: i32) -> usize {
    usize::try_from(at).unwrap_or_default()
}
