//! Sound on Windows and macOS. The system goes on with another device when the
//! user chooses one.

use std::sync::mpsc::{self, Receiver, Sender};

use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};
use cpal::{BufferSize, ErrorKind, OutputCallbackInfo, StreamConfig};

use super::Ready;
use crate::feed::{Resampler, Source};

/// Why it ends: with an error, or because it is to.
type End = Result<(), String>;

#[derive(Debug)]
pub struct Stopper(Sender<End>);

#[derive(Debug)]
pub struct Stopped(Sender<End>, Receiver<End>);

impl Stopper {
    pub fn stop(&self) {
        let _ = self.0.send(Ok(()));
    }
}

pub fn stopper() -> (Stopper, Stopped) {
    let (tx, rx) = mpsc::channel();
    (Stopper(tx.clone()), Stopped(tx, rx))
}

/// Plays `source` until it is stopped.
pub fn play(source: Source, stopped: Stopped, ready: Ready) -> End {
    let Stopped(end, ended) = stopped;
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("the computer has no speakers")?;
    // Another sample rate would change it for all programs on macOS.
    let usual = device.default_output_config().map_err(|e| e.to_string())?;
    let config = StreamConfig {
        channels: usual.channels(),
        sample_rate: usual.sample_rate(),
        buffer_size: BufferSize::Default,
    };
    let channels = usize::from(config.channels).max(1);
    let mut resampler = Resampler::new(config.sample_rate);
    let mut ready = Some(ready);
    let play = move |samples: &mut [f32], info: &OutputCallbackInfo| {
        if let Some(ready) = ready.take() {
            ready();
        }
        let times = info.timestamp();
        let delay = times.playback.duration_since(times.callback);
        let mut places = samples.chunks_exact_mut(channels);
        resampler.resample(
            places.len(),
            |frames| source.fill(frames, delay),
            |[left, right]| match places.next() {
                Some([both]) => *both = f32::midpoint(left, right),
                Some([first, second, others @ ..]) => {
                    (*first, *second) = (left, right);
                    others.fill(0.0);
                }
                _ => {}
            },
        );
    };
    let failed = move |error: cpal::Error| match error.kind() {
        // It goes on.
        ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied => {
            tracing::debug!(%error, "sound");
        }
        _ => {
            let _ = end.send(Err(error.to_string()));
        }
    };
    let stream = device
        .build_output_stream::<f32, _, _>(config, play, failed, None)
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    ended.recv().unwrap_or(Ok(()))
}
