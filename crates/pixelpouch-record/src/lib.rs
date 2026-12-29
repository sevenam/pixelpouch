//! Records a part of the screen to an MP4 file (H.264), without sound.
//!
//! Only on Windows for now: Desktop Duplication gives the pictures and Media
//! Foundation, which has the encoder, writes the file.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pixelpouch_capture::Rect;
pub use pixelpouch_core::{Error, Result};

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod picture;
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod run;
#[cfg(windows)]
#[allow(unsafe_code)]
mod system;

/// Whether this system can be recorded.
pub const SUPPORTED: bool = cfg!(windows);

/// What to record, and where to.
#[derive(Debug, Clone)]
pub struct Options {
    /// The part of the desktop to record, in desktop units.
    pub area: Rect,
    /// With the mouse cursor.
    pub cursor: bool,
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
        if !SUPPORTED {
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
    system::record(options, signals)
}

#[cfg(not(windows))]
fn record(_: Options, _: &Signals) -> Result<Recording> {
    Err(Error::Unsupported("recording the screen"))
}
