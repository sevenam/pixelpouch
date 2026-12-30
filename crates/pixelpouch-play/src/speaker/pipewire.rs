//! Sound on Linux, through `PipeWire`. It goes on with another device when the
//! user chooses one.

use std::cell::RefCell;
use std::fmt::Display;
use std::rc::Rc;
use std::time::Duration;

use pipewire::spa;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Pod, Value};
use pipewire::spa::utils::{Direction, SpaTypes};
use pipewire::stream::{Stream, StreamFlags, StreamState};
use pixelpouch_video::SAMPLE_RATE;

use super::Ready;
use crate::feed::{Frame, Source};

pub struct Stopper(pipewire::channel::Sender<()>);

pub type Stopped = pipewire::channel::Receiver<()>;

impl std::fmt::Debug for Stopper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stopper").finish_non_exhaustive()
    }
}

impl Stopper {
    pub fn stop(&self) {
        let _ = self.0.send(());
    }
}

pub fn stopper() -> (Stopper, Stopped) {
    let (tx, rx) = pipewire::channel::channel();
    (Stopper(tx), rx)
}

fn failed(error: impl Display) -> String {
    format!("PipeWire doesn't answer: {error}")
}

/// Plays `source` until it is stopped.
pub fn play(source: Source, stopped: Stopped, ready: Ready) -> Result<(), String> {
    pipewire::init();
    let main_loop = pipewire::main_loop::MainLoopRc::new(None).map_err(failed)?;
    let context = pipewire::context::ContextRc::new(&main_loop, None).map_err(failed)?;
    let core = context.connect_rc(None).map_err(failed)?;
    let _stopped = stopped.attach(main_loop.loop_(), {
        let main_loop = main_loop.clone();
        move |()| main_loop.quit()
    });
    let properties = pipewire::properties::properties! {
        *pipewire::keys::MEDIA_TYPE => "Audio",
        *pipewire::keys::MEDIA_CATEGORY => "Playback",
        *pipewire::keys::MEDIA_ROLE => "Movie",
        *pipewire::keys::NODE_LATENCY => "1024/48000",
    };
    let stream =
        pipewire::stream::StreamBox::new(&core, "PixelPouch", properties).map_err(failed)?;
    let problem = Rc::new(RefCell::new(None));
    let _listener = stream
        .add_local_listener_with_user_data((source, Vec::new()))
        .state_changed({
            let (main_loop, problem) = (main_loop.clone(), problem.clone());
            let mut ready = Some(ready);
            move |_, _, old, new| {
                tracing::debug!(?old, ?new, "PipeWire sound");
                match new {
                    StreamState::Streaming => {
                        if let Some(ready) = ready.take() {
                            ready();
                        }
                    }
                    StreamState::Error(e) => {
                        *problem.borrow_mut() = Some(e);
                        main_loop.quit();
                    }
                    StreamState::Unconnected => {
                        *problem.borrow_mut() = Some("it is gone".to_owned());
                        main_loop.quit();
                    }
                    _ => {}
                }
            }
        })
        .process(|stream, (source, frames)| hand_over(stream, source, frames))
        .register()
        .map_err(failed)?;
    let format = PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(sound_format()),
    )
    .map(|(cursor, _)| cursor.into_inner())
    .unwrap_or_default();
    let mut params: Vec<&Pod> = Pod::from_bytes(&format).into_iter().collect();
    stream
        .connect(
            Direction::Output,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(failed)?;
    main_loop.run();
    problem.take().map_or(Ok(()), |e| Err(failed(e)))
}

/// Gives `PipeWire` as much as it needs now. `frames` is only kept to not make
/// a new one each time.
fn hand_over(stream: &Stream, source: &Source, frames: &mut Vec<Frame>) {
    // What is still on its way to the device.
    let delay = stream.time().map_or(Duration::ZERO, |time| {
        let rate = time.rate();
        let ticks = u64::try_from(time.delay()).unwrap_or_default();
        let nanos = ticks * 1_000_000_000 * u64::from(rate.num) / u64::from(rate.denom.max(1));
        // Nonsense while it starts.
        Duration::from_nanos(nanos).min(Duration::from_secs(1))
    });
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
    };
    let wanted = usize::try_from(buffer.requested()).unwrap_or_default();
    let Some(data) = buffer.datas_mut().first_mut() else {
        return;
    };
    let mut size = 0;
    if let Some(bytes) = data.data() {
        let room = bytes.len() / size_of::<Frame>();
        let count = if wanted == 0 { room } else { wanted.min(room) };
        frames.resize(count, [0.0; 2]);
        source.fill(frames, delay);
        for (to, sample) in bytes.chunks_exact_mut(4).zip(frames.as_flattened()) {
            to.copy_from_slice(&sample.to_le_bytes());
        }
        size = count * size_of::<Frame>();
    }
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = 8;
    *chunk.size_mut() = u32::try_from(size).unwrap_or_default();
}

fn sound_format() -> Object {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(2);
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
