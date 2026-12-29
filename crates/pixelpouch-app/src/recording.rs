//! Recording the screen: the small window with the time and **Stop** while it
//! runs, and putting the video into the library afterwards.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Sense, Vec2, ViewportBuilder, ViewportClass, ViewportId,
    X11WindowType, vec2,
};
use pixelpouch_capture::{CaptureBackend as _, Rect};
use pixelpouch_library::{Library, NewVideo, Screenshot};
use pixelpouch_record::{Options, Recorder};

use crate::countdown::{BACKGROUND, FRAME, HINT, corner};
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
    /// The area to record, and how.
    area: Rect,
    cursor: bool,
    /// What the library is told; the file once there is one.
    video: NewVideo,
    stage: Stage,
    bar: Bar,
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
    pub result: Result<Screenshot, String>,
    /// Why there is less of it than there should be.
    pub cut_short: Option<String>,
}

impl Recording {
    /// Gets ready to record `area` of the desktop. The file and the time in
    /// `video` are filled in when it starts.
    pub fn new(area: Rect, cursor: bool, video: NewVideo) -> Self {
        Self {
            area,
            cursor,
            video,
            stage: Stage::Starting(Instant::now()),
            bar: Bar::new(),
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
        self.bar.show(ctx);
        match &self.stage {
            Stage::Starting(since) => {
                let ready = self.bar.shared.is_out_of_picture.load(Ordering::Relaxed);
                if clear && (ready || since.elapsed() > PATIENCE) {
                    self.start(sender)?;
                }
                ctx.request_repaint_after(Duration::from_millis(15));
            }
            Stage::Running(recorder) => {
                if let Some(elapsed) = recorder.elapsed() {
                    let shown = &mut *self.bar.shared.state();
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
        let state = *self.bar.shared.state();
        if self.bar.last != state {
            self.bar.last = state;
            ctx.request_repaint_of(ViewportId::from_hash_of(TITLE));
        }
        Ok(self.bar.shared.stop.swap(false, Ordering::Relaxed))
    }

    /// Whether [`Self::show`] has to be called again soon. Between its start
    /// and its end the window with the time gets by without, and the main
    /// window, which is hidden, needn't be painted all the time.
    pub fn needs_attention(&self) -> bool {
        let shared = &self.bar.shared;
        !matches!(self.bar.last, State::Since(_))
            || self.bar.last != *shared.state()
            || shared.stop.load(Ordering::Relaxed)
    }

    fn start(&mut self, sender: &EventSender) -> Result<(), String> {
        let path = new_file().map_err(|e| format!("could not make a file for the video: {e}"))?;
        self.video.file.clone_from(&path);
        self.video.captured_at = std::time::SystemTime::now();
        let options = Options {
            area: self.area,
            cursor: self.cursor,
            leave_out: Some(TITLE.to_owned()),
            path,
        };
        let sender = sender.clone();
        let recorder = Recorder::start(options, move || sender.send(Event::RecordingEnded))
            .map_err(|e| e.to_string())?;
        tracing::info!(area = ?self.area, "recording");
        self.stage = Stage::Running(recorder);
        Ok(())
    }

    /// Ends the recording. Returns whether it hadn't begun yet, so that there
    /// is nothing to wait for.
    pub fn stop(&self) -> bool {
        if let Stage::Running(recorder) = &self.stage {
            recorder.stop();
        }
        *self.bar.shared.state() = State::Saving;
        matches!(self.stage, Stage::Starting(_))
    }

    /// Puts it into the library at `root`, after [`Event::RecordingEnded`]. An
    /// [`Event::RecordingSaved`] follows.
    pub fn save(&mut self, root: &Path, sender: &EventSender) {
        *self.bar.shared.state() = State::Saving;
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
    let result = recorder
        .finish()
        .map_err(|e| e.to_string())
        .and_then(|made| {
            cut_short = made.cut_short.map(|e| e.to_string());
            video.file = made.path.with_extension("");
            std::fs::rename(&made.path, &video.file).map_err(|e| e.to_string())?;
            tracing::info!(length = ?made.duration, size = ?(made.width, made.height), "recorded");
            let saved = Library::open_existing(root).and_then(|library| library.save_video(&video));
            match saved {
                Ok(saved) => {
                    let _ = std::fs::remove_file(&video.file);
                    Ok(saved)
                }
                Err(e) => Err(format!(
                    "the recording could not be saved to the library: {e}. It is in {}",
                    video.file.display()
                )),
            }
        });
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
    Ok(folder.join(format!("{now}-{n}.mp4.part")))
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
    fn new() -> Self {
        let monitors = pixelpouch_capture::default_backend()
            .monitors()
            .inspect_err(|e| tracing::warn!(error = %e, "could not place the recording's window"))
            .unwrap_or_default();
        let monitor = monitors.iter().find(|m| m.is_primary).or(monitors.first());
        Self {
            pos: monitor.map(|m| corner(m, SIZE)),
            last: State::default(),
            shared: Arc::default(),
        }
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
