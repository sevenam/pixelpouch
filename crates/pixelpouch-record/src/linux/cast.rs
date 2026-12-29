//! The pictures on Wayland: the desktop asks the user what to share, and sends
//! it through `PipeWire`.

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ashpd::desktop::inhibit::{InhibitFlags, InhibitOptions, InhibitProxy};
use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    StartCastOptions,
};

use ashpd::desktop::{CreateSessionOptions, PersistMode, ResponseError, Session};
use futures_util::StreamExt as _;
use futures_util::future::{AbortHandle, abortable};
use image::RgbaImage;
use pipewire::spa;
use pipewire::spa::buffer::meta::MetaVideoCrop;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use pipewire::spa::utils::{
    Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Id, Rectangle, SpaTypes,
};
use pipewire::stream::{StreamFlags, StreamState};
use pixelpouch_capture::Rect;

use super::failed;
use crate::painted::Screen;
use crate::picture::{Turn, copy_turned};
use crate::run::RATE;
use crate::{Error, Result, Shared, Signals};

/// How long the first picture may take, once the user has chosen.
const PATIENCE: Duration = Duration::from_secs(10);
/// How often to look whether the user stopped it meanwhile.
const POLL: Duration = Duration::from_millis(100);

/// Pictures of what the user shares, until this is dropped.
pub struct Cast {
    shared: Arc<State>,
    part: Option<(Rect, (u32, u32))>,
    size: (u32, u32),
    ended_by_user: bool,
}

/// What the thread with the pictures and the recording tell each other.
#[derive(Default)]
struct State {
    now: Mutex<Now>,
    /// When there is a new picture, or none will follow.
    news: Condvar,
    /// The recording is over.
    done: AtomicBool,
    /// Calls off asking the user.
    asking: Mutex<Option<AbortHandle>>,
    stop: Mutex<Option<pipewire::channel::Sender<()>>>,
}

#[derive(Default)]
struct Now {
    /// The user has chosen.
    chosen: Option<Instant>,
    picture: Picture,
    changed: bool,
    ended: Option<Result<()>>,
}

/// A picture as it came, in BGRA.
#[derive(Default)]
struct Picture {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
}

impl State {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self, result: Result<()>) {
        self.now().ended.get_or_insert(result);
        self.news.notify_all();
    }

    fn stop(&self) {
        self.done.store(true, Ordering::Relaxed);
        let asking = self.asking.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(asking) = &*asking {
            asking.abort();
        }
        let stop = self.stop.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stop) = &*stop {
            let _ = stop.send(());
        }
    }
}

impl Cast {
    /// Has the desktop ask the user what to share, and waits for the first
    /// picture of it.
    pub fn new(what: Shared, cursor: bool, signals: &Signals) -> Result<Self> {
        let state = Arc::new(State::default());
        let theirs = Arc::clone(&state);
        // The user may take any time to answer, and the recording can be
        // stopped meanwhile, so that thread is on its own.
        std::thread::Builder::new()
            .name("screen-cast".into())
            .spawn(move || {
                let result = pollster::block_on(cast(&theirs, what, cursor));
                theirs.end(result);
            })?;
        let (part, is_part) = match what {
            Shared::Part { area, of } => (Some((area, of)), true),
            Shared::Monitor | Shared::Window => (None, false),
        };
        let mut this = Self {
            shared: state,
            part,
            size: (0, 0),
            ended_by_user: false,
        };
        let shared = Arc::clone(&this.shared);
        let mut now = shared.now();
        while now.ended.is_none() && !now.changed {
            if signals.stop.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if now.chosen.is_some_and(|at| at.elapsed() > PATIENCE) {
                return Err(Error::Recording("the desktop sent no pictures".to_owned()));
            }
            now = shared
                .news
                .wait_timeout(now, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        match now.ended.take() {
            Some(Err(e)) => return Err(e),
            Some(Ok(())) => return Err(Error::Cancelled),
            None => {}
        }
        let shown = this.shown(&now.picture);
        if shown.is_empty() {
            let why = if is_part {
                "the area isn't on the screen that was shared"
            } else {
                "the pictures are empty"
            };
            return Err(Error::Recording(why.to_owned()));
        }
        this.size = (shown.width, shown.height);
        Ok(this)
    }

    /// How large the pictures are.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The part of the picture to record.
    fn shown(&self, picture: &Picture) -> Rect {
        let whole = Rect::new(0, 0, picture.width, picture.height);
        self.part.map_or(whole, |(area, of)| {
            part(area, of, (picture.width, picture.height))
        })
    }
}

/// Where `area` of something as large as `of` is in a picture of it.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn part(area: Rect, of: (u32, u32), picture: (u32, u32)) -> Rect {
    let scale = |at: i64, of: u32, picture: u32| {
        (at as f64 * f64::from(picture) / f64::from(of.max(1))).round() as i64
    };
    let (w, h) = picture;
    Rect::from_edges(
        scale(area.x.into(), of.0, w),
        scale(area.y.into(), of.1, h),
        scale(area.right(), of.0, w),
        scale(area.bottom(), of.1, h),
    )
    .intersection(&Rect::new(0, 0, w, h))
    .unwrap_or_default()
}

impl Screen for Cast {
    fn update(&mut self, image: &mut RgbaImage) -> Result<bool> {
        let shared = Arc::clone(&self.shared);
        let mut now = shared.now();
        if let Some(result) = now.ended.take() {
            self.ended_by_user = result.is_ok();
            return Err(result
                .err()
                .unwrap_or_else(|| Error::Recording("it is no longer shared".to_owned())));
        }
        if !std::mem::take(&mut now.changed) {
            return Ok(false);
        }
        // A window can get another size, which the video can't. What there is
        // no room for is left out.
        let shown = self.shown(&now.picture);
        let width = shown.width.min(image.width());
        let height = shown.height.min(image.height());
        if (width, height) != image.dimensions() {
            image.fill(0);
        }
        let pitch = now.picture.width as usize * 4;
        let start = usize::try_from(shown.y).unwrap_or_default() * pitch
            + usize::try_from(shown.x).unwrap_or_default() * 4;
        if width > 0 && height > 0 {
            let to = Rect::new(0, 0, width, height);
            copy_turned(&now.picture.pixels[start..], pitch, Turn::None, image, to);
        }
        Ok(true)
    }

    fn was_stopped(&self) -> bool {
        self.ended_by_user
    }
}

impl Drop for Cast {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

fn portal_error(e: ashpd::Error) -> Error {
    match e {
        ashpd::Error::Response(ResponseError::Cancelled)
        | ashpd::Error::Portal(ashpd::PortalError::Cancelled(_)) => Error::Cancelled,
        e => Error::Recording(format!(
            "the desktop can't share the screen ({e}); is xdg-desktop-portal running with a \
             backend for your desktop?"
        )),
    }
}

/// Asks what to share and passes on the pictures, until one side ends it.
async fn cast(state: &Arc<State>, what: Shared, cursor: bool) -> Result<()> {
    let proxy = Screencast::new().await.map_err(portal_error)?;
    let wanted = match what {
        Shared::Window => SourceType::WINDOW,
        Shared::Monitor | Shared::Part { .. } => SourceType::MONITOR,
    };
    let there = proxy.available_source_types().await.map_err(portal_error)?;
    if !there.contains(wanted) {
        return Err(Error::Recording(
            "this desktop can only share whole screens, not windows".to_owned(),
        ));
    }
    let cursor = if cursor {
        CursorMode::EMBEDDED
    } else {
        CursorMode::HIDDEN
    };
    // Not every desktop can leave it out, or say so.
    let cursor = match proxy.available_cursor_modes().await {
        Ok(modes) if modes.contains(cursor) => Some(cursor),
        _ => None,
    };
    let session = proxy
        .create_session(CreateSessionOptions::default())
        .await
        .map_err(portal_error)?;
    let result = async {
        let options = SelectSourcesOptions::default()
            .set_cursor_mode(cursor)
            .set_sources(wanted)
            .set_multiple(false)
            .set_persist_mode(PersistMode::DoNot);
        proxy
            .select_sources(&session, options)
            .await
            .and_then(|r| r.response())
            .map_err(portal_error)?;
        // Closing the session closes its dialog.
        let (start, abort) = abortable(proxy.start(&session, None, StartCastOptions::default()));
        *state.asking.lock().unwrap_or_else(PoisonError::into_inner) = Some(abort);
        if state.done.load(Ordering::Relaxed) {
            return Ok(());
        }
        let Ok(streams) = start.await else {
            return Ok(());
        };
        let streams = streams.and_then(|r| r.response()).map_err(portal_error)?;
        let stream = streams
            .streams()
            .first()
            .ok_or_else(|| Error::Recording("the desktop shares nothing".to_owned()))?;
        tracing::debug!(?stream, "shared by the desktop");
        if state.done.load(Ordering::Relaxed) {
            return Ok(());
        }
        let remote = proxy
            .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
            .await
            .map_err(portal_error)?;
        state.now().chosen = Some(Instant::now());
        let awake = keep_awake().await;
        let result = watch(state, &session, remote, stream.pipe_wire_node_id());
        if let Some(awake) = awake {
            let _ = awake.close().await;
        }
        result
    }
    .await;
    if let Err(e) = session.close().await {
        // It has ended already.
        tracing::debug!(error = %e, "closing the session");
    }
    result
}

/// Keeps the screen on until what this returns is closed.
async fn keep_awake() -> Option<ashpd::desktop::Request<()>> {
    let options = InhibitOptions::default().set_reason("Recording the screen");
    let result = async {
        InhibitProxy::new()
            .await?
            .inhibit(None, InhibitFlags::IDLE, options)
            .await
    }
    .await;
    result
        .inspect_err(|e| tracing::debug!(error = %e, "can't keep the screen on"))
        .ok()
}

/// Passes on the pictures while watching whether the desktop closes the
/// session, as it does when the user stops sharing there.
fn watch(
    state: &Arc<State>,
    session: &Session<Screencast>,
    remote: OwnedFd,
    node: u32,
) -> Result<()> {
    let (stop, stopped) = pipewire::channel::channel();
    *state.stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop.clone());
    if state.done.load(Ordering::Relaxed) {
        return Ok(());
    }
    std::thread::scope(|scope| {
        let closed = async {
            if let Ok(mut closed) = session.receive_closed().await
                && closed.next().await.is_some()
            {
                tracing::info!("the desktop stopped sharing");
                let _ = stop.send(());
            }
        };
        let (closed, abort) = abortable(closed);
        scope.spawn(move || {
            let _ = pollster::block_on(closed);
        });
        let result = receive(state, remote, node, stopped);
        abort.abort();
        result
    })
}

/// Passes on the pictures of a `PipeWire` node until told to stop.
fn receive(
    state: &Arc<State>,
    remote: OwnedFd,
    node: u32,
    stopped: pipewire::channel::Receiver<()>,
) -> Result<()> {
    let what = "could not get the pictures from PipeWire";
    pipewire::init();
    let main_loop = pipewire::main_loop::MainLoopRc::new(None).map_err(failed(what))?;
    let context = pipewire::context::ContextRc::new(&main_loop, None).map_err(failed(what))?;
    let core = context.connect_fd_rc(remote, None).map_err(failed(what))?;
    let _stopped = stopped.attach(main_loop.loop_(), {
        let main_loop = main_loop.clone();
        move |()| main_loop.quit()
    });
    let properties = pipewire::properties::properties! {
        *pipewire::keys::MEDIA_TYPE => "Video",
        *pipewire::keys::MEDIA_CATEGORY => "Capture",
        *pipewire::keys::MEDIA_ROLE => "Screen",
    };
    let stream =
        pipewire::stream::StreamBox::new(&core, "PixelPouch", properties).map_err(failed(what))?;
    let problem = std::rc::Rc::new(std::cell::RefCell::new(None));
    let sink = Sink {
        state: Arc::clone(state),
        format: VideoInfoRaw::default(),
    };
    let _listener = stream
        .add_local_listener_with_user_data(sink)
        .state_changed({
            let (main_loop, problem) = (main_loop.clone(), problem.clone());
            move |_, _, old, new| {
                tracing::debug!(?old, ?new, "PipeWire stream");
                match new {
                    StreamState::Error(e) => {
                        *problem.borrow_mut() = Some(e);
                        main_loop.quit();
                    }
                    StreamState::Unconnected => main_loop.quit(),
                    _ => {}
                }
            }
        })
        .param_changed(|stream, sink, id, param| {
            let Some(param) = param.filter(|_| id == ParamType::Format.as_raw()) else {
                return;
            };
            if let Err(e) = sink.format.parse(param) {
                tracing::warn!(error = ?e, "a format PipeWire should not have chosen");
                return;
            }
            tracing::debug!(format = ?sink.format, "PipeWire pictures");
            let (buffers, crop) = (to_bytes(buffers()), to_bytes(crop()));
            let mut params: Vec<&Pod> = [&buffers, &crop]
                .into_iter()
                .filter_map(|b| Pod::from_bytes(b))
                .collect();
            if let Err(e) = stream.update_params(&mut params) {
                tracing::warn!(error = %e, "could not choose PipeWire's buffers");
            }
        })
        .process(|stream, sink| {
            // Only the newest is of interest.
            let mut newest = None;
            while let Some(mut buffer) = stream.dequeue_buffer() {
                // Some only say where the cursor is.
                if buffer.datas_mut().first().is_some_and(is_picture) {
                    newest = Some(buffer);
                }
            }
            if let Some(mut buffer) = newest {
                sink.show(&mut buffer);
            }
        })
        .register()
        .map_err(failed(what))?;
    let formats = to_bytes(formats());
    let mut params: Vec<&Pod> = Pod::from_bytes(&formats).into_iter().collect();
    stream
        .connect(
            Direction::Input,
            Some(node),
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(failed(what))?;
    main_loop.run();
    let problem = problem.take();
    match problem {
        // What was shared is gone, for example a window that was closed.
        Some(e) if state.now().picture.width > 0 => {
            tracing::info!(error = %e, "PipeWire ended the stream");
            Ok(())
        }
        Some(e) => Err(failed(what)(e)),
        None => Ok(()),
    }
}

fn is_picture(data: &spa::buffer::Data) -> bool {
    let chunk = data.chunk();
    chunk.size() > 0 && !chunk.flags().contains(spa::buffer::ChunkFlags::CORRUPTED)
}

/// Where the pictures go.
struct Sink {
    state: Arc<State>,
    format: VideoInfoRaw,
}

impl Sink {
    /// Copies the picture in `buffer`.
    fn show(&self, buffer: &mut pipewire::buffer::Buffer<'_>) {
        let size = self.format.size();
        let whole = Rect::new(0, 0, size.width, size.height);
        // A window can be in a larger picture.
        let shown = buffer
            .find_meta::<MetaVideoCrop>()
            .map(MetaVideoCrop::meta_region)
            .filter(|region| region.is_valid())
            .and_then(|region| {
                let (at, size) = (region.position(), region.size());
                Rect::new(at.x, at.y, size.width, size.height).intersection(&whole)
            })
            .unwrap_or(whole);
        let format = self.format.format();
        let is_rgb = format == VideoFormat::RGBx || format == VideoFormat::RGBA;
        let Some(data) = buffer.datas_mut().first_mut() else {
            return;
        };
        let (offset, pitch) = (data.chunk().offset() as usize, data.chunk().stride());
        let pitch = usize::try_from(pitch)
            .ok()
            .filter(|p| *p > 0)
            .unwrap_or(size.width as usize * 4);
        let Some(pixels) = data.data().and_then(|d| d.get(offset..)) else {
            tracing::warn!("a picture that isn't in memory");
            return;
        };
        let (left, top) = (
            usize::try_from(shown.x).unwrap_or_default() * 4,
            usize::try_from(shown.y).unwrap_or_default(),
        );
        let length = shown.width as usize * 4;
        let mut now = self.state.now();
        let picture = &mut now.picture;
        picture.pixels.clear();
        for row in top..top + shown.height as usize {
            let start = row * pitch + left;
            let Some(row) = pixels.get(start..start + length) else {
                tracing::warn!("an incomplete picture");
                // The next one is a whole one.
                picture.pixels.resize(length * shown.height as usize, 0);
                break;
            };
            picture.pixels.extend_from_slice(row);
        }
        if is_rgb {
            for pixel in picture.pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }
        (picture.width, picture.height) = (shown.width, shown.height);
        now.changed = true;
        drop(now);
        self.state.news.notify_all();
    }
}

fn to_bytes(object: Object) -> Vec<u8> {
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .unwrap_or_default()
}

fn property(key: u32, value: Value) -> Property {
    Property {
        key,
        flags: PropertyFlags::empty(),
        value,
    }
}

/// The pictures this can read.
fn formats() -> Object {
    let id = |id: u32| Value::Id(Id(id));
    let choice = |default: VideoFormat, others: &[VideoFormat]| {
        Value::Choice(ChoiceValue::Id(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Enum {
                default: Id(default.as_raw()),
                alternatives: others.iter().map(|f| Id(f.as_raw())).collect(),
            },
        )))
    };
    let size = |width, height| Rectangle { width, height };
    let rate = |num| Fraction { num, denom: 1 };
    let rates = |default: u32| {
        Value::Choice(ChoiceValue::Fraction(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: rate(default),
                min: rate(0),
                max: rate(1000),
            },
        )))
    };
    Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: vec![
            property(
                FormatProperties::MediaType.as_raw(),
                id(MediaType::Video.as_raw()),
            ),
            property(
                FormatProperties::MediaSubtype.as_raw(),
                id(MediaSubtype::Raw.as_raw()),
            ),
            property(
                FormatProperties::VideoFormat.as_raw(),
                choice(
                    VideoFormat::BGRx,
                    &[
                        VideoFormat::BGRx,
                        VideoFormat::BGRA,
                        VideoFormat::RGBx,
                        VideoFormat::RGBA,
                    ],
                ),
            ),
            property(
                FormatProperties::VideoSize.as_raw(),
                Value::Choice(ChoiceValue::Rectangle(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: size(1920, 1080),
                        min: size(1, 1),
                        max: size(16384, 16384),
                    },
                ))),
            ),
            // More often than needed, so that each picture is a recent one.
            property(FormatProperties::VideoFramerate.as_raw(), rates(2 * RATE)),
        ],
    }
}

/// Buffers in memory, rather than on the graphics card.
fn buffers() -> Object {
    let kinds = (1 << spa::sys::SPA_DATA_MemPtr) | (1 << spa::sys::SPA_DATA_MemFd);
    Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![property(
            spa::sys::SPA_PARAM_BUFFERS_dataType,
            Value::Choice(ChoiceValue::Int(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Flags {
                    default: kinds,
                    flags: Vec::new(),
                },
            ))),
        )],
    }
}

/// With which part of the picture to show.
fn crop() -> Object {
    let size = i32::try_from(size_of::<spa::sys::spa_meta_region>()).unwrap_or_default();
    Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: ParamType::Meta.as_raw(),
        properties: vec![
            property(
                spa::sys::SPA_PARAM_META_type,
                Value::Id(Id(spa::sys::SPA_META_VideoCrop)),
            ),
            property(spa::sys::SPA_PARAM_META_size, Value::Int(size)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_is_found_in_a_picture_of_another_size() {
        let area = Rect::new(100, 50, 301, 200);
        let of = (1000, 500);
        assert_eq!(part(area, of, of), area);
        assert_eq!(part(area, of, (2000, 1000)), Rect::new(200, 100, 602, 400));
        assert!(part(Rect::new(1000, 0, 10, 10), of, of).is_empty());
    }

    #[test]
    fn what_pipewire_is_told_is_valid() {
        for object in [formats(), buffers(), crop()] {
            assert!(Pod::from_bytes(&to_bytes(object)).is_some());
        }
    }
}
