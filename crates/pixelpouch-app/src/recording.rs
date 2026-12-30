//! Recording the screen: the small window with the time and **Stop** while it
//! runs, and putting the video into the library afterwards.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Sense, Vec2, ViewportBuilder, ViewportClass, ViewportId,
    X11WindowType, pos2, vec2,
};
use pixelpouch_capture::{CaptureBackend as _, MonitorInfo, Rect};
use pixelpouch_library::{Library, NewVideo, Screenshot};
use pixelpouch_record::{Error, Options, Recorder, Sounds, Target};

use crate::countdown::{BACKGROUND, FRAME, HINT, corner, corners};
use crate::events::{Event, EventSender};
use crate::library_grid::length;

/// Also how `pixelpouch-cloak` finds the window.
const TITLE: &str = "PixelPouch recording";
/// How large the window is, in points.
const SIZE: Vec2 = vec2(190.0, 48.0);
const RED: Color32 = Color32::from_rgb(235, 64, 52);
const BUTTON: Color32 = Color32::from_gray(70);
const BUTTON_HOVERED: Color32 = Color32::from_gray(95);
/// How long the recording waits for the window to be there, so that it isn't
/// in the first pictures.
const PATIENCE: Duration = Duration::from_secs(2);

/// A recording, from when its area is known until it is in the library.
#[derive(Debug)]
pub struct Recording {
    /// What to record, and how.
    target: Target,
    cursor: bool,
    sounds: Sounds,
    /// What the library is told; the file once there is one.
    video: NewVideo,
    stage: Stage,
    /// `None` where it would be in the video and there is another way to stop:
    /// on Wayland the desktop has one, and on X11 there is the tray.
    bar: Option<Bar>,
    /// So that **Stop** can be reached there too.
    #[cfg(target_os = "macos")]
    _over_full_screen: crate::macos::OverFullScreenApps,
}

#[derive(Debug)]
enum Stage {
    /// Waiting for PixelPouch's own windows to be out of the picture.
    Starting(Instant),
    Running(Recorder),
    /// Copying the file into the library.
    Saving(Option<JoinHandle<()>>),
}

/// How a recording ended.
#[derive(Debug)]
pub struct Saved {
    /// `None` if the user called it off.
    pub result: Result<Option<Screenshot>, String>,
    /// Why there is less of it than there should be.
    pub cut_short: Option<String>,
}

impl Recording {
    /// Gets ready to record. The file and the time in `video` are filled in
    /// when it starts. `has_tray` is whether it can be stopped there.
    pub fn new(
        target: Target,
        cursor: bool,
        sounds: Sounds,
        video: NewVideo,
        has_tray: bool,
    ) -> Self {
        Self {
            target,
            cursor,
            sounds,
            video,
            stage: Stage::Starting(Instant::now()),
            bar: Bar::new(target, has_tray),
            #[cfg(target_os = "macos")]
            _over_full_screen: crate::macos::OverFullScreenApps::new(),
        }
    }

    /// Shows the window with the time, and starts once nothing of PixelPouch
    /// is in the way (`clear`). Call it every frame of the main window.
    /// Returns whether the user wants it to stop.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        clear: bool,
        sender: &EventSender,
    ) -> Result<bool, String> {
        if let Some(bar) = &self.bar {
            bar.show(ctx);
        }
        match &self.stage {
            Stage::Starting(since) => {
                let ready = self
                    .bar
                    .as_ref()
                    .is_none_or(|b| b.shared.is_out_of_picture.load(Ordering::Relaxed));
                if clear && (ready || since.elapsed() > PATIENCE) {
                    self.start(sender)?;
                }
                ctx.request_repaint_after(Duration::from_millis(15));
            }
            Stage::Running(recorder) => {
                if let Some(bar) = &self.bar
                    && let Some(elapsed) = recorder.elapsed()
                {
                    let shown = &mut *bar.shared.state();
                    if *shown == State::Starting {
                        *shown = State::Since(
                            Instant::now()
                                .checked_sub(elapsed)
                                .unwrap_or_else(Instant::now),
                        );
                    }
                }
            }
            Stage::Saving(_) => {}
        }
        let Some(bar) = &mut self.bar else {
            return Ok(false);
        };
        let state = *bar.shared.state();
        if bar.last != state {
            bar.last = state;
            ctx.request_repaint_of(ViewportId::from_hash_of(TITLE));
        }
        Ok(bar.shared.stop.swap(false, Ordering::Relaxed))
    }

    /// Whether [`Self::show`] has to be called again soon. Between its start
    /// and its end the window with the time gets by without, and the main
    /// window, which is hidden, needn't be painted all the time.
    pub fn needs_attention(&self) -> bool {
        let Some(Bar { last, shared, .. }) = &self.bar else {
            return matches!(self.stage, Stage::Starting(_));
        };
        !matches!(last, State::Since(_))
            || *last != *shared.state()
            || shared.stop.load(Ordering::Relaxed)
    }

    fn start(&mut self, sender: &EventSender) -> Result<(), String> {
        let path = new_file().map_err(|e| format!("could not make a file for the video: {e}"))?;
        self.video.file.clone_from(&path);
        self.video.captured_at = std::time::SystemTime::now();
        let options = Options {
            target: self.target,
            cursor: self.cursor,
            sounds: self.sounds,
            leave_out: Some(TITLE.to_owned()),
            path,
        };
        let sender = sender.clone();
        let recorder = Recorder::start(options, move || sender.send(Event::RecordingEnded))
            .map_err(|e| e.to_string())?;
        tracing::info!(target = ?self.target, "recording");
        self.stage = Stage::Running(recorder);
        Ok(())
    }

    /// Ends the recording. Returns whether it hadn't begun yet, so that there
    /// is nothing to wait for.
    pub fn stop(&self) -> bool {
        if let Stage::Running(recorder) = &self.stage {
            recorder.stop();
        }
        self.show_saving();
        matches!(self.stage, Stage::Starting(_))
    }

    fn show_saving(&self) {
        if let Some(bar) = &self.bar {
            *bar.shared.state() = State::Saving;
        }
    }

    /// Puts it into the library at `root`, after [`Event::RecordingEnded`]. An
    /// [`Event::RecordingSaved`] follows.
    pub fn save(&mut self, root: &Path, sender: &EventSender) {
        self.show_saving();
        let stage = std::mem::replace(&mut self.stage, Stage::Saving(None));
        let Stage::Running(recorder) = stage else {
            self.stage = stage;
            return;
        };
        let (video, root, sender) = (self.video.clone(), root.to_owned(), sender.clone());
        let thread = std::thread::Builder::new()
            .name("save-recording".into())
            .spawn(move || {
                let saved = finish(recorder, video, &root);
                sender.send(Event::RecordingSaved(Box::new(saved)));
            });
        match thread {
            Ok(thread) => self.stage = Stage::Saving(Some(thread)),
            // The file stays where it is.
            Err(e) => tracing::error!(error = %e, "could not save the recording"),
        }
    }

    /// Ends the recording and waits until it is in the library, as the app is
    /// quitting.
    pub fn finish(self, root: &Path) {
        match self.stage {
            Stage::Starting(_) => {}
            Stage::Running(recorder) => {
                finish(recorder, self.video, root);
            }
            Stage::Saving(thread) => {
                let _ = thread.map(JoinHandle::join);
            }
        }
    }
}

fn finish(recorder: Recorder, mut video: NewVideo, root: &Path) -> Saved {
    let mut cut_short = None;
    let result = match recorder.finish() {
        Err(Error::Cancelled) => {
            let result = Ok(None);
            return Saved { result, cut_short };
        }
        made => made.map_err(|e| e.to_string()).and_then(|made| {
            cut_short = made.cut_short.map(|e| e.to_string());
            video.file = made.path.with_extension(made.extension);
            std::fs::rename(&made.path, &video.file).map_err(|e| e.to_string())?;
            tracing::info!(length = ?made.duration, size = ?(made.width, made.height), "recorded");
            let saved = Library::open_existing(root).and_then(|library| library.save_video(&video));
            match saved {
                Ok(saved) => {
                    let _ = std::fs::remove_file(&video.file);
                    Ok(Some(saved))
                }
                Err(e) => Err(format!(
                    "the recording could not be saved to the library: {e}. It is in {}",
                    video.file.display()
                )),
            }
        }),
    };
    if let Err(e) = &result {
        tracing::warn!(error = %e, "no recording");
    }
    Saved { result, cut_short }
}

/// A file to record to. It isn't in the library's folder, which may be slow or
/// synchronised with other computers. Removes what a crash left behind.
fn new_file() -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let folder = directories::ProjectDirs::from("", "", pixelpouch_core::APP_NAME)
        .map_or_else(std::env::temp_dir, |dirs| dirs.data_local_dir().to_owned())
        .join("recordings");
    std::fs::create_dir_all(&folder)?;
    for left in std::fs::read_dir(&folder)?.flatten() {
        if left.path().extension().is_some_and(|e| e == "part") {
            let _ = std::fs::remove_file(left.path());
        }
    }
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
    let now = now.strftime("%Y-%m-%d_%H-%M-%S");
    Ok(folder.join(format!("{now}-{n}.part")))
}

/// The window with the time. It closes when it is no longer shown.
#[derive(Debug)]
struct Bar {
    /// Its top left corner, in points before egui's own zoom. `None` leaves it
    /// to the system.
    pos: Option<Pos2>,
    /// What it was last told to show.
    last: State,
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    stop: AtomicBool,
    is_out_of_picture: AtomicBool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum State {
    #[default]
    Starting,
    Since(Instant),
    Saving,
}

impl Shared {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Bar {
    fn new(target: Target, has_tray: bool) -> Option<Self> {
        let Target::Area(area) = target else {
            return None;
        };
        let monitors = pixelpouch_capture::default_backend()
            .monitors()
            .inspect_err(|e| tracing::warn!(error = %e, "could not place the recording's window"))
            .unwrap_or_default();
        let monitor = monitors.iter().find(|m| m.is_primary).or(monitors.first());
        let usual = monitor.map(|m| corner(m, SIZE));
        let pos = if cfg!(target_os = "linux") {
            // X11 can't leave a window out of the video.
            match place_beside(area, &monitors) {
                None if has_tray => return None,
                pos => pos.or(usual),
            }
        } else {
            usual
        };
        Some(Self {
            pos,
            last: State::default(),
            shared: Arc::default(),
        })
    }

    fn show(&self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        let mut builder = ViewportBuilder::default()
            .with_title(TITLE)
            .with_inner_size(SIZE / zoom)
            .with_decorations(false)
            .with_resizable(false)
            .with_taskbar(false)
            .with_active(false)
            .with_always_on_top()
            .with_window_type(X11WindowType::Notification)
            .with_override_redirect(true);
        if let Some(pos) = self.pos {
            builder = builder.with_position(pos / zoom);
        }
        let shared = Arc::clone(&self.shared);
        // Deferred, as the main window is hidden (see `region_overlay`).
        ctx.show_viewport_deferred(
            ViewportId::from_hash_of(TITLE),
            builder,
            move |ui, class| {
                if class == ViewportClass::EmbeddedWindow {
                    return;
                }
                if !shared.is_out_of_picture.load(Ordering::Relaxed) {
                    if keep_out_of_captures() {
                        shared.is_out_of_picture.store(true, Ordering::Relaxed);
                        ui.ctx().request_repaint_of(ViewportId::ROOT);
                    } else {
                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                    }
                }
                let state = *shared.state();
                if paint(ui, state) {
                    shared.stop.store(true, Ordering::Relaxed);
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
            },
        );
    }
}

/// A corner of a monitor where the window isn't in the way of `area`, the
/// primary one first.
#[allow(clippy::cast_precision_loss)]
fn place_beside(area: Rect, monitors: &[MonitorInfo]) -> Option<Pos2> {
    let mut monitors: Vec<_> = monitors.iter().collect();
    monitors.sort_by_key(|m| !m.is_primary);
    monitors.into_iter().find_map(|m| {
        let area = egui::Rect::from_min_max(
            pos2(area.x as f32, area.y as f32),
            pos2(area.right() as f32, area.bottom() as f32),
        ) / m.scale_factor.max(1.0);
        corners(m, SIZE)
            .into_iter()
            .find(|pos| !egui::Rect::from_min_size(*pos, SIZE).intersects(area))
    })
}

/// Whether the window is left out of recordings, or can be.
fn keep_out_of_captures() -> bool {
    #[cfg(windows)]
    return pixelpouch_cloak::keep_out_of_captures(TITLE);
    // `pixelpouch-record` does the rest.
    #[cfg(target_os = "macos")]
    return crate::macos::show_everywhere(TITLE);
    #[cfg(not(any(windows, target_os = "macos")))]
    true
}

/// Paints the window; returns whether **Stop** was clicked, or the system asked
/// to close it.
fn paint(ui: &egui::Ui, state: State) -> bool {
    let ctx = ui.ctx();
    let rect = ctx.content_rect();
    let scale = rect.height() / SIZE.y;
    let painter = ui.painter();
    painter.rect(
        rect,
        0.0,
        BACKGROUND,
        egui::Stroke::new(1.0, FRAME),
        egui::StrokeKind::Inside,
    );
    // Whatever it covers can be reached by moving it.
    let background = ui.interact(rect, ui.scope_id().with("move"), Sense::drag());
    if background.drag_started() {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    let left = rect.left_center();
    let text = |at: f32, text: &str, size: f32, color| {
        painter.text(
            left + vec2(at * scale, 0.0),
            Align2::LEFT_CENTER,
            text,
            FontId::proportional(size * scale),
            color,
        );
    };
    let closed = ctx.input(|i| i.viewport().close_requested());
    let since = match state {
        State::Starting => {
            text(18.0, "Starting…", 15.0, HINT);
            return closed;
        }
        State::Saving => {
            text(18.0, "Saving…", 15.0, HINT);
            return false;
        }
        State::Since(since) => since,
    };
    let elapsed = since.elapsed();
    painter.circle_filled(left + vec2(22.0 * scale, 0.0), 6.0 * scale, RED);
    text(
        38.0,
        &length(Duration::from_secs(elapsed.as_secs())),
        18.0,
        Color32::WHITE,
    );

    let button = egui::Rect::from_min_size(
        rect.right_center() + vec2(-78.0, -15.0) * scale,
        vec2(66.0, 30.0) * scale,
    );
    let response = ui.interact(button, ui.scope_id().with("stop"), Sense::click());
    crate::icons::name(&response, "Stop recording");
    let fill = if response.hovered() {
        BUTTON_HOVERED
    } else {
        BUTTON
    };
    painter.rect_filled(button, 4.0 * scale, fill);
    painter.text(
        button.center(),
        Align2::CENTER_CENTER,
        "Stop",
        FontId::proportional(15.0 * scale),
        Color32::WHITE,
    );
    // When the next second begins.
    let next = Duration::from_secs(elapsed.as_secs() + 1).saturating_sub(elapsed);
    ctx.request_repaint_after(next + Duration::from_millis(5));
    response.clicked() || closed
}

#[cfg(test)]
mod tests {
    use pixelpouch_capture::{MonitorId, Size};

    use super::*;

    fn monitor(id: u32, bounds: Rect) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(id),
            name: String::new(),
            bounds,
            pixel_size: Size::new(bounds.width, bounds.height),
            scale_factor: 1.0,
            is_primary: id == 1,
        }
    }

    #[test]
    fn the_time_is_shown_beside_what_is_recorded() {
        let monitors = [
            monitor(2, Rect::new(1000, 0, 1000, 800)),
            monitor(1, Rect::new(0, 0, 1000, 800)),
        ];
        let at = |area| place_beside(area, &monitors);
        let usual = corner(&monitors[1], SIZE);
        assert_eq!(at(Rect::new(0, 0, 500, 500)), Some(usual));
        // Its left half is free.
        let left = at(Rect::new(500, 0, 500, 800)).expect("place");
        assert!(left.x + SIZE.x < 500.0 && left.y > 600.0);
        // All of the primary monitor, but not the other one.
        assert_eq!(
            at(Rect::new(0, 0, 1000, 800)),
            Some(corner(&monitors[0], SIZE))
        );
        assert_eq!(at(Rect::new(0, 0, 2000, 800)), None);
    }
}
