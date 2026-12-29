//! The sound, from `PipeWire`. It converts it to what is asked for, and goes on
//! with another device when the user chooses one.

use std::any::Any;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use pipewire::spa;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pipewire::spa::pod::{Object, Pod};
use pipewire::spa::utils::{Direction, SpaTypes};
use pipewire::stream::{StreamFlags, StreamState};

use super::{failed, to_bytes};
use crate::sound::{CHANNELS, SAMPLE_RATE, Track};
use crate::{Error, Result};

/// How long `PipeWire` may take to connect to a device.
const PATIENCE: Duration = Duration::from_secs(5);

/// Records until it is dropped.
struct Listener {
    stop: pipewire::channel::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Records to `track` what the computer plays, or else the microphone.
pub fn listen(track: Arc<Track>, computer: bool) -> Result<Box<dyn Any>> {
    let (stop, stopped) = pipewire::channel::channel();
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("sound".into())
        .spawn(move || {
            if let Err(e) = receive(track, computer, stopped, &tx) {
                tracing::warn!(error = %e, computer, "no sound");
                let _ = tx.send(Err(e));
            }
        })?;
    let listener = Listener {
        stop,
        thread: Some(thread),
    };
    match rx.recv_timeout(PATIENCE) {
        Ok(result) => result.map(|()| Box::new(listener) as Box<dyn Any>),
        Err(_) if computer => Err(Error::Recording("PipeWire has no speakers".to_owned())),
        Err(_) => Err(Error::Recording("PipeWire finds none".to_owned())),
    }
}

fn receive(
    track: Arc<Track>,
    computer: bool,
    stopped: pipewire::channel::Receiver<()>,
    started: &mpsc::Sender<Result<()>>,
) -> Result<()> {
    let what = "PipeWire doesn't answer";
    pipewire::init();
    let main_loop = pipewire::main_loop::MainLoopRc::new(None).map_err(failed(what))?;
    let context = pipewire::context::ContextRc::new(&main_loop, None).map_err(failed(what))?;
    let core = context.connect_rc(None).map_err(failed(what))?;
    let _stopped = stopped.attach(main_loop.loop_(), {
        let main_loop = main_loop.clone();
        move |()| main_loop.quit()
    });
    let mut properties = pipewire::properties::properties! {
        *pipewire::keys::MEDIA_TYPE => "Audio",
        *pipewire::keys::MEDIA_CATEGORY => "Capture",
        *pipewire::keys::MEDIA_ROLE => "Production",
        *pipewire::keys::NODE_LATENCY => "1024/48000",
    };
    if computer {
        properties.insert(*pipewire::keys::STREAM_CAPTURE_SINK, "true");
    }
    let stream =
        pipewire::stream::StreamBox::new(&core, "PixelPouch", properties).map_err(failed(what))?;
    let problem = std::rc::Rc::new(std::cell::RefCell::new(None));
    let _listener = stream
        .add_local_listener_with_user_data(track)
        .state_changed({
            let (main_loop, problem) = (main_loop.clone(), problem.clone());
            let started = started.clone();
            move |_, _, old, new| {
                tracing::debug!(?old, ?new, computer, "PipeWire sound");
                match new {
                    StreamState::Streaming => {
                        let _ = started.send(Ok(()));
                    }
                    StreamState::Error(e) => {
                        *problem.borrow_mut() = Some(e);
                        main_loop.quit();
                    }
                    StreamState::Unconnected => main_loop.quit(),
                    _ => {}
                }
            }
        })
        .process(|stream, track| {
            while let Some(mut buffer) = stream.dequeue_buffer() {
                let Some(data) = buffer.datas_mut().first_mut() else {
                    continue;
                };
                let (from, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
                let Some(bytes) = data.data().and_then(|d| d.get(from..from + size)) else {
                    continue;
                };
                add(track, bytes);
            }
        })
        .register()
        .map_err(failed(what))?;
    let format = to_bytes(format());
    let mut params: Vec<&Pod> = Pod::from_bytes(&format).into_iter().collect();
    stream
        .connect(
            Direction::Input,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(failed(what))?;
    main_loop.run();
    problem.take().map_or(Ok(()), |e| Err(failed(what)(e)))
}

/// Adds a piece that was heard just now.
fn add(track: &Track, bytes: &[u8]) {
    let value = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let samples = bytes.chunks_exact(8);
    #[allow(clippy::cast_precision_loss)]
    let length = Duration::from_secs_f32(samples.len() as f32 / SAMPLE_RATE as f32);
    if let Some(at) = Instant::now().checked_sub(length) {
        track.add(at, samples.map(|s| [value(&s[..4]), value(&s[4..])]));
    }
}

fn format() -> Object {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(CHANNELS);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    }
}
