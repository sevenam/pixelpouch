//! Recording on Linux.

use std::path::Path;

use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Value};
use pixelpouch_capture::Rect;

use crate::painted::{Painted, Screen};
use crate::picture::video_size;
use crate::run;
use crate::sound::{Sound, Sounds};
use crate::{Error, Options, Recording, Result, Signals, Target};
use cast::Cast;
use gstreamer::GStreamer;
use x11::Desktop;

mod cast;
mod gstreamer;
pub mod sound;
mod x11;

pub fn record(options: Options, signals: &Signals) -> Result<Recording> {
    let Options {
        target,
        cursor,
        path,
        sounds,
        ..
    } = options;
    // Before the desktop asks the user what to share.
    let gstreamer = GStreamer::load(sounds != Sounds::default())?;
    let sound = || Sound::start(sounds, signals);
    match target {
        Target::Area(area) => {
            let screen = Desktop::new(area)?;
            let cursor = move || {
                if !cursor {
                    return None;
                }
                // Without it is better than not at all.
                pixelpouch_cursor::current().unwrap_or_default()
            };
            let area = screen.area();
            let pixels = (area.width, area.height);
            let video = video_size(pixels.0, pixels.1);
            let source = Painted::new(screen, cursor, area, pixels, video);
            encode(source, sound()?, &gstreamer, video, &path, signals)
        }
        Target::Shared(shared) => {
            let cast = Cast::new(shared, cursor, signals)?;
            let pixels = cast.size();
            let video = video_size(pixels.0, pixels.1);
            // The desktop draws the cursor.
            let source = Painted::new(cast, || None, Rect::default(), pixels, video);
            encode(source, sound()?, &gstreamer, video, &path, signals)
        }
    }
}

fn encode<S: Screen, C: FnMut() -> Option<pixelpouch_cursor::Cursor>>(
    source: Painted<S, C>,
    sound: Option<Sound>,
    gstreamer: &GStreamer,
    video: (u32, u32),
    path: &Path,
    signals: &Signals,
) -> Result<Recording> {
    let writer = gstreamer.writer(path, video, sound.is_some())?;
    let extension = writer.extension();
    let mut recording = run::record(source, sound, writer, video, path.to_owned(), signals)?;
    recording.extension = extension;
    Ok(recording)
}

fn failed<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> Error {
    move |e| Error::Recording(format!("{what}: {e}"))
}

/// What `PipeWire` is given.
fn to_bytes(object: Object) -> Vec<u8> {
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .unwrap_or_default()
}
