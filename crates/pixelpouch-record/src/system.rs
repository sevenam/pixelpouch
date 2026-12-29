//! Recording on Windows.

use std::sync::atomic::Ordering;
use std::time::Duration;

use ::windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use ::windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use image::RgbaImage;
use pixelpouch_capture::{CaptureBackend as _, Rect};

use crate::picture::video_size;
use crate::run::{Encoder, Screen, run};
use crate::{Error, Options, Recording, Result, Signals};
use duplication::Duplication;
use sink::Sink;

mod duplication;
mod sink;

fn failed(what: &str) -> impl Fn(::windows::core::Error) -> Error {
    move |e| Error::Recording(format!("{what}: {e}"))
}

/// Keeps the thread set up for the calls below, and the screen on.
struct Thread {
    com: bool,
}

impl Thread {
    fn new() -> Self {
        // SAFETY: undone in `drop`, on the same thread.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        // SAFETY: only takes flags.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
        }
        Self { com }
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        // SAFETY: undoes what `new` did.
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
            if self.com {
                CoUninitialize();
            }
        }
    }
}

pub fn record(options: Options, signals: &Signals) -> Result<Recording> {
    let _thread = Thread::new();
    let Options { area, cursor, path } = options;
    let pixels = (area.width, area.height);
    let video = video_size(area.width, area.height);
    let mut writer = Writer::new(&path, video)?;
    let mut source = Source::new(area);
    let result = run(
        &mut source,
        &mut writer,
        || {
            if !cursor {
                return None;
            }
            // Without it is better than not at all.
            pixelpouch_cursor::current().unwrap_or_default()
        },
        area,
        (pixels, video),
        signals,
    );
    signals.stop.store(true, Ordering::Relaxed);
    let result = result.and_then(|(duration, cut_short)| {
        writer.sink.finish()?;
        if let Some(e) = &cut_short {
            tracing::warn!(error = %e, "the recording was cut short");
        }
        Ok((duration, cut_short))
    });
    match result {
        Ok((duration, cut_short)) => Ok(Recording {
            path,
            width: video.0,
            height: video.1,
            duration,
            cut_short,
        }),
        Err(e) => {
            // It has to be closed first.
            drop(writer);
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

/// The encoder of the graphics card, or else the one that is part of Windows.
struct Writer {
    path: std::path::PathBuf,
    size: (u32, u32),
    sink: Sink,
    by_card: bool,
}

impl Writer {
    fn new(path: &std::path::Path, size: (u32, u32)) -> Result<Self> {
        let (sink, by_card) = match Sink::new(path, size, true) {
            Ok(sink) => (sink, true),
            Err(e) => {
                tracing::info!(error = %e, "not encoding with the graphics card");
                (Sink::new(path, size, false)?, false)
            }
        };
        Ok(Self {
            path: path.to_owned(),
            size,
            sink,
            by_card,
        })
    }
}

impl Encoder for Writer {
    fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()> {
        let result = self.sink.write(nv12, number);
        // Some only notice then that they can't.
        if let Err(e) = &result
            && number == 0
            && self.by_card
        {
            tracing::info!(error = %e, "the graphics card can't encode this");
            self.by_card = false;
            self.sink.close();
            self.sink = Sink::new(&self.path, self.size, false)?;
            return self.sink.write(nv12, number);
        }
        result
    }
}

/// Desktop Duplication, or else one screenshot after another, which is slower
/// but always works.
enum Source {
    Duplication(Duplication),
    Screenshots(Rect),
}

impl Source {
    fn new(area: Rect) -> Self {
        match Duplication::new(area) {
            Ok(duplication) => Self::Duplication(duplication),
            Err(e) => {
                tracing::warn!(error = %e, "recording with screenshots, which is slower");
                Self::Screenshots(area)
            }
        }
    }
}

impl Screen for Source {
    fn update(&mut self, image: &mut RgbaImage) -> Result<bool> {
        match self {
            Self::Duplication(duplication) => Ok(duplication.update(image)),
            Self::Screenshots(area) => {
                let taken = pixelpouch_capture::default_backend()
                    .capture_rect(*area, &pixelpouch_capture::CaptureOptions::default())?;
                let changed = taken.image.dimensions() == image.dimensions();
                if changed {
                    *image = taken.image;
                }
                Ok(changed)
            }
        }
    }
}

/// In the unit of Media Foundation, 100 nanoseconds.
fn ticks(time: Duration) -> i64 {
    i64::try_from(time.as_nanos() / 100).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::picture::to_nv12;

    /// Every size [`video_size`] can ask for has to work without a graphics
    /// card.
    #[test]
    fn windows_encodes_these_sizes() {
        let _thread = Thread::new();
        let dir = tempfile::tempdir().expect("dir");
        for size in [
            (128, 128),
            (130, 2304),
            (1918, 1078),
            (4096, 2304),
            (2304, 4096),
        ] {
            let path = dir.path().join(format!("{}.mp4", size.0));
            let mut sink = Sink::new(&path, size, false).expect("sink");
            let start = Instant::now();
            let mut nv12 = Vec::new();
            for i in 0..4_u8 {
                let image = RgbaImage::from_pixel(size.0, size.1, image::Rgba([i * 60; 4]));
                to_nv12(&image, size.0, size.1, &mut nv12);
                sink.write(Some(&nv12), i.into()).expect("write");
            }
            sink.write(None, 9).expect("write");
            sink.finish().expect("finish");
            println!("{size:?}: {:?}", start.elapsed());
            let info = pixelpouch_video::info(&path).expect("info");
            assert_eq!((info.width, info.height), size);
            let length = info.duration.expect("duration").as_millis();
            assert!((300..=400).contains(&length), "{size:?}: {length} ms");
        }
    }
}
