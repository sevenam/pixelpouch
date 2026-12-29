//! Recording on macOS.

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSError, NSProcessInfo, NSString};
use pixelpouch_capture::CaptureBackend as _;

use crate::parts::layout;
use crate::{Error, Options, Recording, Result, Signals, run};
use streams::Streams;
use writer::Writer;

mod streams;
mod writer;

/// `ScreenCaptureKit` is there from macOS 12.3 on. The app is linked in a way
/// that lets it start without.
pub fn is_supported() -> bool {
    AnyClass::get(c"SCStream").is_some()
}

fn failed(what: &str) -> impl Fn(Retained<NSError>) -> Error {
    move |e| Error::Recording(format!("{what}: {}", describe(&e)))
}

fn describe(error: &NSError) -> String {
    format!(
        "{} ({} {})",
        error.localizedDescription(),
        error.domain(),
        error.code()
    )
}

/// Keeps the screen on, and macOS from slowing the app down as it has no
/// window in use.
struct Awake(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Awake {
    fn new() -> Self {
        Self(
            NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled,
                &NSString::from_str("Recording the screen"),
            ),
        )
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: this is what beginning it returned, and is ended only here.
        unsafe { NSProcessInfo::processInfo().endActivity(&self.0) }
    }
}

pub fn record(options: Options, signals: &Signals) -> Result<Recording> {
    // This thread has no pool of its own.
    autoreleasepool(|_| {
        let _awake = Awake::new();
        let monitors = pixelpouch_capture::default_backend().monitors()?;
        let layout = layout(&monitors, crate::area(options.target)?);
        if layout.parts.is_empty() {
            return Err(Error::RegionOutsideDesktop);
        }
        let writer = Writer::new(&options.path, layout.video)?;
        let streams = Streams::new(&layout, options.cursor, options.leave_out.as_deref())?;
        run::record(streams, writer, layout.video, options.path, signals)
    })
}
