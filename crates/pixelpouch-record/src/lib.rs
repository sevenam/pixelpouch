//! Records a part of the screen to an MP4 file (H.264), with sound if
//! asked for. On
//! Linux it is a `WebM` file (VP8) if there is no encoder for the other.
//!
//! On Windows Desktop Duplication gives the pictures and Media Foundation,
//! which has the encoder, writes the file. On macOS those are `ScreenCaptureKit`
//! and `AVFoundation`. On Linux the pictures come from the X server or, on
//! Wayland, from the desktop through `PipeWire`, and `GStreamer` writes the file.

use std::any::Any;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pixelpouch_capture::Rect;
pub use pixelpouch_core::{Error, Result};
pub use sound::Sounds;
use sound::Track;

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos;
#[cfg(any(windows, target_os = "linux", test))]
mod painted;
#[cfg(any(target_os = "macos", test))]
mod parts;
#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
mod picture;
mod run;
mod sound;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

/// Whether this system can be recorded. macOS can from 12.3 on. On Linux it
/// only turns out when recording whether there is all it needs.
#[must_use]
pub fn is_supported() -> bool {
    #[cfg(target_os = "macos")]
    return macos::is_supported();
    #[cfg(not(target_os = "macos"))]
    cfg!(any(windows, target_os = "linux"))
}

/// What to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A part of the desktop, in desktop units. Not on Wayland.
    Area(Rect),
    /// What the user shares when the desktop asks for it. Only on Wayland.
    Shared(Shared),
}

/// What the desktop asks the user to share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shared {
    Monitor,
    Window,
    /// A monitor, of which only `area` is recorded: that part of a screenshot
    /// with the size `of`.
    Part {
        area: Rect,
        of: (u32, u32),
    },
}

/// What to record, and where to.
#[derive(Debug, Clone)]
pub struct Options {
    pub target: Target,
    /// With the mouse cursor.
    pub cursor: bool,
    pub sounds: Sounds,
    /// The title of a window of this process that macOS leaves out of the
    /// video. On Windows, `pixelpouch-cloak` does that for a window.
    pub leave_out: Option<String>,
    /// The file to write; one that is there is replaced.
    pub path: PathBuf,
}

/// A finished recording.
#[derive(Debug)]
pub struct Recording {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
    /// What kind of file it is, as its name should end: `mp4` or `webm`.
    pub extension: &'static str,
    /// Why it ended before it was stopped.
    pub cut_short: Option<Error>,
}

/// A recording that is being made, on a thread of its own. Dropping it stops
/// the recording, without waiting for the file.
#[derive(Debug)]
pub struct Recorder {
    signals: Arc<Signals>,
    thread: Option<JoinHandle<Result<Recording>>>,
}

/// What the recording and whoever started it tell each other.
#[derive(Debug, Default)]
struct Signals {
    stop: AtomicBool,
    /// When the first picture was taken.
    started: OnceLock<Instant>,
}

impl Recorder {
    /// Starts to record. Calls `on_end` from another thread when the file is
    /// complete, or recording failed.
    pub fn start(options: Options, on_end: impl FnOnce() + Send + 'static) -> Result<Self> {
        if !is_supported() {
            return Err(Error::Unsupported("recording the screen"));
        }
        let signals = Arc::new(Signals::default());
        let theirs = Arc::clone(&signals);
        let thread = std::thread::Builder::new()
            .name("recorder".into())
            .spawn(move || {
                // Also if this panics.
                let _end = OnDrop(Some(on_end));
                record(options, &theirs)
            })?;
        Ok(Self {
            signals,
            thread: Some(thread),
        })
    }

    /// How long it has been recording; `None` if it hasn't begun yet.
    #[must_use]
    pub fn elapsed(&self) -> Option<Duration> {
        self.signals.started.get().map(Instant::elapsed)
    }

    /// Asks it to stop. The file takes a moment to be complete.
    pub fn stop(&self) {
        self.signals.stop.store(true, Ordering::Relaxed);
    }

    /// Whether [`Self::finish`] returns at once.
    #[must_use]
    pub fn has_ended(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops, waits for the file to be complete and returns what was recorded.
    pub fn finish(mut self) -> Result<Recording> {
        self.stop();
        let thread = self.thread.take();
        thread
            .and_then(|t| t.join().ok())
            .unwrap_or_else(|| Err(Error::Recording("it stopped unexpectedly".to_owned())))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

#[cfg(windows)]
fn record(options: Options, signals: &Signals) -> Result<Recording> {
    windows::record(options, signals)
}

#[cfg(target_os = "macos")]
fn record(options: Options, signals: &Signals) -> Result<Recording> {
    macos::record(options, signals)
}

#[cfg(target_os = "linux")]
fn record(options: Options, signals: &Signals) -> Result<Recording> {
    linux::record(options, signals)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn record(_: Options, _: &Signals) -> Result<Recording> {
    Err(Error::Unsupported("recording the screen"))
}

/// Records what the computer plays to `track`, until what this returns is
/// dropped.
fn computer_sound(track: Arc<Track>) -> Result<Box<dyn Any>> {
    #[cfg(windows)]
    return windows::sound::listen(track, true);
    #[cfg(target_os = "macos")]
    return macos::sound::computer(track);
    #[cfg(target_os = "linux")]
    return linux::sound::listen(track, true);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported("recording sound"))
}

/// The same for the microphone. macOS may ask the user about it first.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn microphone(track: Arc<Track>, signals: &Signals) -> Result<Box<dyn Any>> {
    #[cfg(windows)]
    return windows::sound::listen(track, false);
    #[cfg(target_os = "macos")]
    return macos::sound::microphone(track, signals);
    #[cfg(target_os = "linux")]
    return linux::sound::listen(track, false);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Err(Error::Unsupported("recording sound"))
}

/// The area to record on the systems that have no other target.
#[cfg(any(windows, target_os = "macos"))]
fn area(target: Target) -> Result<Rect> {
    match target {
        Target::Area(area) => Ok(area),
        Target::Shared(_) => Err(Error::Unsupported("sharing the screen")),
    }
}
