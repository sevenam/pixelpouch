//! The capture overlay: one borderless fullscreen window per monitor
//! showing the frozen desktop, on which the user drags a selection.
//!
//! In window mode the overlay first follows the pointer, outlining the
//! window under it (or the whole monitor over the bare desktop); a click
//! captures that, while dragging falls back to selecting an area as in
//! region mode.
//!
//! All windows share one [`RegionSelector`] in virtual-desktop units, so a
//! selection can span monitors. Each window maps its own egui points to
//! desktop units with its own scale factor, which keeps mixed-DPI setups
//! exact.
//!
//! Once the capture is taken the same windows flash the captured area, as
//! the sign that it worked, and then close.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, CursorIcon, Event, Key, PointerButton, Pos2, Stroke, ViewportBuilder,
    ViewportClass, ViewportCommand, ViewportId, WindowLevel, pos2, vec2,
};
use pixelpouch_capture::geometry::monitor_at;
use pixelpouch_capture::{
    Capture, FrozenDesktop, Handle, Hit, MonitorInfo, Point, Rect, RegionSelector, WindowPicker,
    WindowTarget,
};
use pixelpouch_core::settings::LastRegion;

use crate::last_region;

/// Grab distance for resize handles, in points.
const HANDLE_GRAB: f32 = 6.0;
/// Drawn size of a resize handle, in points.
const HANDLE_SIZE: f32 = 6.0;
/// Length of one marching-ants dash, in points.
const DASH: f32 = 5.0;
/// How fast the ants march, in points per second.
const ANTS_SPEED: f32 = 12.0;
/// How far the pointer must move while pressed, in points, before a click
/// on a window becomes a drag to select an area.
const DRAG_THRESHOLD: f32 = 4.0;
/// How dark everything outside the selection gets (alpha).
const DIM: u8 = 110;
/// How long the flash after a capture takes to fade.
const FLASH_TIME: Duration = Duration::from_millis(350);
/// When to give up on a flash whose windows are not being painted.
const FLASH_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long a new window may take to cover its monitor before the flash
/// starts regardless. X11 window managers first show it at some other size.
const FLASH_SETTLE: Duration = Duration::from_millis(150);
/// How strongly the flash whitens the captured area at first (0 to 1).
const FLASH_FILL: f32 = 0.6;
/// The frame around the captured area during the flash. Coloured, so it
/// also shows on white content, where the whitening doesn't.
const FLASH_FRAME: Color32 = Color32::from_rgb(64, 156, 255);
/// Width of that frame, in points.
const FLASH_FRAME_WIDTH: f32 = 4.0;
/// Longest window title shown in the overlay's label, in characters.
const MAX_TITLE_CHARS: usize = 60;

/// Whether the windows are put on top once they exist instead of being
/// created that way.
///
/// winit's fullscreen windows on Windows have neither a caption nor
/// `WS_POPUP`, and DXGI refuses to create a swap chain for such a window while
/// it is topmost (`DXGI_ERROR_INVALID_CALL`), which wgpu treats as fatal
/// (#46). Making the window topmost once it has its swap chain is fine.
const RAISE_AFTER_CREATION: bool = cfg!(windows);

/// Whether the windows are placed over their monitor instead of being made
/// fullscreen.
///
/// macOS slides a fullscreen window into a space of its own, which takes
/// longer than the flash. Closed before that is done, it stays on screen
/// for good, and in the next capture (#97).
const PLACE_BY_HAND: bool = cfg!(target_os = "macos");

/// How many frames each window paints before it is seen.
///
/// A new window is blank on Windows until its first frame, and setting up its
/// swap chain takes long enough to notice (#95), so the windows start out
/// cloaked. A frame is only sure to be on the window once the one after it is
/// painted.
const CLOAKED_FRAMES: u8 = if cfg!(windows) { 2 } else { 0 };

/// What the overlay wants after a frame.
#[derive(Debug)]
pub enum Outcome {
    /// Still selecting.
    Pending,
    /// The user cancelled (Esc, right-click or closing the window).
    Cancelled,
    /// The user confirmed a selection or clicked a window. With the area, if
    /// they selected one.
    Captured(Capture, Option<LastRegion>),
}

/// What one monitor's window asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Cancel,
    /// Capture the selection.
    Confirm,
    /// Capture `State::chosen`.
    CaptureWindow,
}

/// A primary press in window mode that has not yet become a drag.
#[derive(Debug, Clone, Copy)]
struct Press {
    /// The window (by monitor index) that got the press.
    owner: usize,
    pos: Pos2,
    at: Point,
}

/// The flash that shows what was captured.
#[derive(Debug)]
struct Flash {
    /// The captured area.
    area: Rect,
    /// How dark the rest of the screen was when the flash began (alpha).
    dim: u8,
    requested: Instant,
    /// When each monitor's window was first painted.
    painted: Vec<Option<Instant>>,
    /// When the flash began on each monitor. A new window can take a while
    /// to appear, and should still show all of it.
    started: Vec<Option<Instant>>,
}

impl Flash {
    fn new(area: Rect, dim: u8, monitors: usize, now: Instant) -> Self {
        Self {
            area,
            dim,
            requested: now,
            painted: vec![None; monitors],
            started: vec![None; monitors],
        }
    }

    /// How much of the flash is left on a monitor whose window is painted
    /// now, from 1 down to 0. `None` until the window `covers` the monitor,
    /// which is when the flash starts there.
    fn remaining(&mut self, monitor: usize, covers: bool, now: Instant) -> Option<f32> {
        let painted = *self.painted[monitor].get_or_insert(now);
        let started = &mut self.started[monitor];
        if started.is_none() && !covers && now.saturating_duration_since(painted) < FLASH_SETTLE {
            return None;
        }
        let elapsed = now.saturating_duration_since(*started.get_or_insert(now));
        Some(1.0 - (elapsed.as_secs_f32() / FLASH_TIME.as_secs_f32()).min(1.0))
    }

    /// Whether it has faded on every monitor, or is taking too long.
    fn finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.requested) >= FLASH_TIMEOUT
            || self
                .started
                .iter()
                .all(|s| s.is_some_and(|s| now.saturating_duration_since(s) >= FLASH_TIME))
    }
}

/// The overlay windows. Cheap to keep around; the frozen images are freed
/// when it is dropped.
#[derive(Debug)]
pub struct RegionOverlay {
    state: Arc<Mutex<State>>,
    #[cfg(target_os = "macos")]
    _over_full_screen: crate::macos::OverFullScreenApps,
    /// `None` if Windows refused; the windows are then blank at first.
    #[cfg(windows)]
    _cloak: Option<pixelpouch_cloak::Cloak>,
}

/// Shared by all overlay windows.
struct State {
    frozen: FrozenDesktop,
    selector: RegionSelector,
    /// Frozen image of each monitor, uploaded on first use.
    textures: Vec<Option<egui::TextureHandle>>,
    confirm_on_release: bool,
    /// The area is going to be recorded.
    recording: bool,
    /// The window (by monitor index) that started the current drag.
    drag_owner: Option<usize>,
    /// The window (by monitor index) that last asked for keyboard focus.
    focused: Option<usize>,
    /// Monitors whose window was found not to cover the monitor exactly.
    misplaced_warned: Vec<bool>,
    /// Monitors whose window was put on top (see [`RAISE_AFTER_CREATION`]).
    raised: Vec<bool>,
    /// Monitors whose window was put over all of it (see [`PLACE_BY_HAND`]).
    #[cfg(target_os = "macos")]
    covers: Vec<bool>,
    /// How many frames each monitor's window still paints out of sight (see
    /// [`CLOAKED_FRAMES`]).
    cloaked_frames: Vec<u8>,
    /// The selection is over; the windows are about to close.
    done: bool,
    /// Set once the capture is taken, if it is to be flashed.
    flash: Option<Flash>,
    /// What a window asked for, waiting for [`RegionOverlay::show`].
    action: Option<Action>,
    /// The windows on screen; `Some` in window mode.
    picker: Option<WindowPicker>,
    /// What a click would capture now (window mode).
    hover: Option<WindowTarget>,
    press: Option<Press>,
    /// What the user clicked, for [`Action::CaptureWindow`].
    chosen: Option<WindowTarget>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("selector", &self.selector)
            .field("drag_owner", &self.drag_owner)
            .field("action", &self.action)
            .field("hover", &self.hover)
            .finish_non_exhaustive()
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RegionOverlay {
    /// With a `picker` the overlay starts in window mode.
    pub fn new(
        frozen: FrozenDesktop,
        picker: Option<WindowPicker>,
        confirm_on_release: bool,
        recording: bool,
    ) -> Self {
        let n = frozen.monitors().len();
        let state = State {
            selector: RegionSelector::new(frozen.bounds()),
            frozen,
            textures: vec![None; n],
            confirm_on_release,
            recording,
            drag_owner: None,
            focused: None,
            misplaced_warned: vec![false; n],
            raised: vec![!RAISE_AFTER_CREATION; n],
            #[cfg(target_os = "macos")]
            covers: vec![false; n],
            cloaked_frames: vec![CLOAKED_FRAMES; n],
            done: false,
            flash: None,
            action: None,
            picker,
            hover: None,
            press: None,
            chosen: None,
        };
        Self {
            state: Arc::new(Mutex::new(state)),
            #[cfg(target_os = "macos")]
            _over_full_screen: crate::macos::OverFullScreenApps::new(),
            #[cfg(windows)]
            _cloak: pixelpouch_cloak::Cloak::new((0..n).map(window_title))
                .inspect_err(|e| tracing::warn!(error = %e, "could not cloak the overlay"))
                .ok(),
        }
    }

    /// An overlay that only flashes `area`, for captures taken without
    /// selecting anything.
    pub fn flash_only(frozen: FrozenDesktop, area: Rect) -> Self {
        let overlay = Self::new(frozen, None, true, false);
        overlay.begin_flash(area, 0);
        overlay
    }

    /// Ends the selection and flashes `area`, the part that was captured.
    /// Continue with [`Self::show_flash`] instead of [`Self::show`].
    pub fn start_flash(&self, area: Rect) {
        self.begin_flash(area, DIM);
    }

    fn begin_flash(&self, area: Rect, dim: u8) {
        let mut state = lock(&self.state);
        let monitors = state.frozen.monitors().len();
        state.done = true;
        state.flash = Some(Flash::new(area, dim, monitors, Instant::now()));
    }

    /// Shows the flash; call like [`Self::show`]. Returns whether it is
    /// still going.
    pub fn show_flash(&self, ctx: &egui::Context) -> bool {
        self.show_windows(ctx);
        lock(&self.state)
            .flash
            .as_ref()
            .is_some_and(|f| !f.finished(Instant::now()))
    }

    /// Shows (or keeps showing) the overlay windows. Call every frame of the
    /// main window while [`Outcome::Pending`]; stop calling it to close them.
    pub fn show(&self, ctx: &egui::Context) -> Outcome {
        self.show_windows(ctx);
        self.take_outcome()
    }

    /// The windows are deferred viewports: they repaint on their own, and
    /// eframe can create them while the main window is hidden, which it
    /// cannot do for immediate viewports.
    fn show_windows(&self, ctx: &egui::Context) {
        let infos: Vec<MonitorInfo> = {
            let state = lock(&self.state);
            let monitors = state.frozen.monitors().iter();
            monitors.map(|m| m.info.clone()).collect()
        };
        for (index, info) in infos.into_iter().enumerate() {
            let id = ViewportId::from_hash_of(("pixelpouch-region-overlay", info.id.0));
            let title = window_title(index);
            let mut builder = ViewportBuilder::default()
                .with_title(title.as_str())
                .with_decorations(false)
                // Not `with_resizable(false)`: on X11 that pins the size
                // hints to the default size and the window manager then
                // refuses to make the window fullscreen.
                .with_taskbar(false)
                .with_has_shadow(false);
            if PLACE_BY_HAND {
                let area = area_in_points(&info, ctx.zoom_factor());
                builder = builder.with_position(area.min).with_inner_size(area.size());
            } else {
                // Borderless fullscreen on this monitor. winit and xcap both
                // list monitors in the OS's enumeration order, so the
                // indices line up; `check_placement` warns if they don't.
                builder = builder.with_monitor(index);
            }
            if !RAISE_AFTER_CREATION {
                builder = builder.with_always_on_top();
            }
            #[cfg(target_os = "macos")]
            self.cover_monitor(ctx, index, &title, info.bounds);
            let state = Arc::clone(&self.state);
            ctx.show_viewport_deferred(id, builder, move |ui, class| {
                let mut state = lock(&state);
                let action = if class == ViewportClass::EmbeddedWindow {
                    tracing::warn!("multiple windows are not supported; cancelling region capture");
                    Some(Action::Cancel)
                } else {
                    state.monitor_ui(ui, index, &info, id)
                };
                if let Some(action) = action {
                    // Cancelling wins over confirming.
                    if state.action != Some(Action::Cancel) {
                        state.action = Some(action);
                    }
                    ui.ctx().request_repaint_of(ViewportId::ROOT);
                }
            });
        }
    }

    /// Puts a window over its whole monitor once it exists. Not left to the
    /// window itself, as macOS may not have it painted before that.
    #[cfg(target_os = "macos")]
    fn cover_monitor(&self, ctx: &egui::Context, index: usize, title: &str, bounds: Rect) {
        let covers = lock(&self.state).covers[index];
        // Not while locked: resizing the window can have it painted.
        if covers {
            return;
        }
        if crate::macos::cover_monitor(title, bounds) {
            lock(&self.state).covers[index] = true;
        } else {
            // Nothing else has a hidden main window come back here.
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    /// Acts on what the windows asked for.
    fn take_outcome(&self) -> Outcome {
        let mut state = lock(&self.state);
        let outcome = match state.action.take() {
            None => Outcome::Pending,
            Some(Action::Cancel) => Outcome::Cancelled,
            Some(Action::Confirm) => {
                match state.selector.selection().map(|r| state.frozen.crop(r)) {
                    Some(Ok(capture)) => {
                        let monitors = state.frozen.monitors().iter().map(|m| &m.info);
                        let region = last_region::remember(capture.bounds, monitors);
                        Outcome::Captured(capture, Some(region))
                    }
                    Some(Err(e)) => {
                        tracing::warn!(error = %e, "could not crop the selection");
                        Outcome::Cancelled
                    }
                    None => Outcome::Pending,
                }
            }
            Some(Action::CaptureWindow) => {
                match state.chosen.take().map(|t| state.frozen.crop_window(&t)) {
                    Some(Ok(capture)) => Outcome::Captured(capture, None),
                    Some(Err(e)) => {
                        tracing::warn!(error = %e, "could not crop the window");
                        Outcome::Cancelled
                    }
                    None => Outcome::Pending,
                }
            }
        };
        state.done = !matches!(outcome, Outcome::Pending);
        outcome
    }
}

/// Also how [`crate::macos::cover_monitor`] and `pixelpouch-cloak` find the
/// windows.
fn window_title(index: usize) -> String {
    format!("PixelPouch capture {}", index + 1)
}

/// Where a monitor is in egui's points, on macOS, where desktop units are
/// points before egui's own zoom.
#[allow(clippy::cast_precision_loss)]
fn area_in_points(info: &MonitorInfo, zoom: f32) -> egui::Rect {
    let bounds = info.bounds;
    egui::Rect::from_min_size(
        pos2(bounds.x as f32, bounds.y as f32) / zoom,
        vec2(bounds.width as f32, bounds.height as f32) / zoom,
    )
}

impl State {
    fn monitor_ui(
        &mut self,
        ui: &mut egui::Ui,
        index: usize,
        info: &MonitorInfo,
        id: ViewportId,
    ) -> Option<Action> {
        let ctx = ui.ctx().clone();
        let map = Mapping::new(info, ctx.pixels_per_point());
        // The window may take a few frames to go fullscreen, so check its
        // placement when the user starts interacting with it.
        if ctx.input(|i| i.pointer.any_pressed()) {
            self.check_placement(&ctx, index, info, &map);
        }

        // The first frame runs after the window got its swap chain.
        if !std::mem::replace(&mut self.raised[index], true) {
            ctx.send_viewport_cmd_to(id, ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
        }

        if self.cloaked_frames[index] > 0 {
            self.cloaked_frames[index] -= 1;
            ctx.request_repaint();
            if self.flash.is_some() {
                // The flash starts once it can be seen.
                self.paint_frozen(ui, index, info, &map);
                return None;
            }
        } else {
            #[cfg(windows)]
            pixelpouch_cloak::reveal(&window_title(index));
        }

        if self.flash.is_some() {
            if self.paint_flash(ui, index, info, &map) {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            return None;
        }

        if self.focused.is_none() && (info.is_primary || index == 0) {
            self.focus(&ctx, index, id);
        }

        if self.done {
            // The window closes when the main window next runs its UI. Asking
            // for more frames could keep it from getting there: Windows only
            // delivers repaints when nothing else is waiting.
            self.paint(ui, index, info, &map);
            return None;
        }

        let action = self.handle_input(&ctx, index, id, &map);
        self.paint(ui, index, info, &map);

        // Keep the ants marching.
        ctx.request_repaint_after(Duration::from_millis(50));
        action
    }

    fn focus(&mut self, ctx: &egui::Context, index: usize, id: ViewportId) {
        ctx.send_viewport_cmd_to(id, ViewportCommand::Focus);
        self.focused = Some(index);
    }

    /// Logs once if the window does not exactly cover its monitor, which
    /// would make the selection drawn on screen differ from the capture.
    fn check_placement(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        info: &MonitorInfo,
        map: &Mapping,
    ) {
        if self.misplaced_warned[index] {
            return;
        }
        let Some(inner) = ctx.input(|i| i.viewport().inner_rect) else {
            return;
        };
        let px = inner.size() * map.ppp;
        if !covers_monitor(px, info) {
            tracing::warn!(
                monitor = %info.name,
                window_px = ?(px.x, px.y),
                monitor_px = ?(info.pixel_size.width, info.pixel_size.height),
                "region overlay does not cover its monitor exactly"
            );
            self.misplaced_warned[index] = true;
        }
    }

    fn handle_input(
        &mut self,
        ctx: &egui::Context,
        index: usize,
        id: ViewportId,
        map: &Mapping,
    ) -> Option<Action> {
        let tolerance = map.units(HANDLE_GRAB);
        let (events, close, double_click, hover, inside) = ctx.input(|i| {
            (
                i.events.clone(),
                i.viewport().close_requested(),
                i.pointer.button_double_clicked(PointerButton::Primary),
                i.pointer.latest_pos(),
                i.pointer.hover_pos(),
            )
        });
        if close {
            ctx.send_viewport_cmd_to(id, ViewportCommand::CancelClose);
            return Some(Action::Cancel);
        }

        // Cancelling always wins over confirming in the same frame, so
        // confirmations use `or` and cancellations overwrite.
        let mut action = None;
        for event in &events {
            if self.window_pointer_event(event, index, map, tolerance, &mut action) {
                continue;
            }
            match event {
                Event::PointerMoved(pos) if self.drag_owner == Some(index) => {
                    self.selector.pointer_move(map.to_desktop(*pos));
                }
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    ..
                } => {
                    self.selector.pointer_down(map.to_desktop(*pos), tolerance);
                    self.drag_owner = Some(index);
                }
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } if self.drag_owner == Some(index) => {
                    self.drag_owner = None;
                    let created = self.selector.is_creating();
                    if self.selector.pointer_up(map.to_desktop(*pos)).is_some()
                        && created
                        && self.confirm_on_release
                    {
                        action = action.or(Some(Action::Confirm));
                    }
                }
                Event::PointerButton {
                    button: PointerButton::Secondary,
                    pressed: true,
                    ..
                } => action = Some(Action::Cancel),
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => self.key_event(*key, *modifiers, &mut action),
                _ => {}
            }
        }

        // Follow the pointer in the window it is on.
        if let Some(pos) = inside
            && self.picking_window()
            && self.press.is_none()
        {
            self.hover = self.target_at(map.to_desktop(pos));
        }

        if let Some(pos) = hover {
            let p = map.to_desktop(pos);
            if double_click
                && !self.selector.is_dragging()
                && self.selector.selection().is_some_and(|r| r.contains(p))
            {
                action = action.or(Some(Action::Confirm));
            }
            // Keyboard input goes to the window the pointer is on.
            if self.focused != Some(index) && self.drag_owner.is_none() {
                self.focus(ctx, index, id);
            }
            ctx.set_cursor_icon(self.cursor_for(p, tolerance));
        }
        action
    }

    fn key_event(&mut self, key: Key, modifiers: egui::Modifiers, action: &mut Option<Action>) {
        let step = |neg: bool| if neg { -1 } else { 1 };
        let (dx, dy) = match key {
            Key::Escape => {
                *action = Some(Action::Cancel);
                return;
            }
            Key::Enter => {
                if self.selector.selection().is_some() {
                    *action = action.or(Some(Action::Confirm));
                } else if self.picking_window() && self.hover.is_some() {
                    self.chosen.clone_from(&self.hover);
                    *action = action.or(Some(Action::CaptureWindow));
                }
                return;
            }
            Key::ArrowLeft | Key::ArrowRight => (step(key == Key::ArrowLeft), 0),
            Key::ArrowUp | Key::ArrowDown => (0, step(key == Key::ArrowUp)),
            _ => return,
        };
        if modifiers.shift {
            self.selector.resize_by(dx, dy);
        } else {
            self.selector.nudge(dx, dy);
        }
    }

    /// Window mode's clicks: a press on a window waits to see whether it
    /// becomes a drag (an area selection) or a click (capture the window).
    /// Returns whether the event was used.
    fn window_pointer_event(
        &mut self,
        event: &Event,
        index: usize,
        map: &Mapping,
        tolerance: i64,
        action: &mut Option<Action>,
    ) -> bool {
        match event {
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                ..
            } if self.picking_window() => {
                self.press = Some(Press {
                    owner: index,
                    pos: *pos,
                    at: map.to_desktop(*pos),
                });
                true
            }
            Event::PointerMoved(pos) => {
                let Some(press) = self.press.filter(|p| p.owner == index) else {
                    return false;
                };
                if press.pos.distance(*pos) > DRAG_THRESHOLD {
                    // Not a click after all: select an area instead.
                    self.press = None;
                    self.hover = None;
                    self.selector.pointer_down(press.at, tolerance);
                    self.selector.pointer_move(map.to_desktop(*pos));
                    self.drag_owner = Some(index);
                }
                true
            }
            Event::PointerButton {
                button: PointerButton::Primary,
                pressed: false,
                ..
            } if self.press.is_some_and(|p| p.owner == index) => {
                let target = self.press.take().and_then(|p| self.target_at(p.at));
                if target.is_some() {
                    self.chosen = target;
                    *action = action.or(Some(Action::CaptureWindow));
                }
                true
            }
            _ => false,
        }
    }

    /// True in window mode until the user starts selecting an area.
    fn picking_window(&self) -> bool {
        self.picker.is_some() && self.selector.selection().is_none() && !self.selector.is_dragging()
    }

    fn target_at(&self, p: Point) -> Option<WindowTarget> {
        self.picker.as_ref().and_then(|picker| picker.target_at(p))
    }

    fn cursor_for(&self, p: Point, tolerance: i64) -> CursorIcon {
        if self.selector.is_creating() || self.confirm_on_release {
            return CursorIcon::Crosshair;
        }
        match self.selector.hit_test(p, tolerance) {
            Hit::Outside => CursorIcon::Crosshair,
            Hit::Inside => CursorIcon::Move,
            Hit::Handle(h) => match h {
                Handle::TopLeft | Handle::BottomRight => CursorIcon::ResizeNwSe,
                Handle::TopRight | Handle::BottomLeft => CursorIcon::ResizeNeSw,
                Handle::Left | Handle::Right => CursorIcon::ResizeHorizontal,
                Handle::Top | Handle::Bottom => CursorIcon::ResizeVertical,
            },
        }
    }

    /// The frozen desktop, one image pixel per screen pixel.
    fn paint_frozen(&mut self, ui: &egui::Ui, index: usize, info: &MonitorInfo, map: &Mapping) {
        let texture = self.textures[index].get_or_insert_with(|| {
            let image = &self.frozen.monitors()[index].image;
            let size = [image.width() as usize, image.height() as usize];
            // Screens are opaque, so premultiplied and straight alpha agree.
            let color = egui::ColorImage::from_rgba_premultiplied(size, image.as_raw());
            ui.ctx().load_texture(
                format!("region-overlay-{}", info.id.0),
                color,
                egui::TextureOptions::NEAREST,
            )
        });
        let image_rect = egui::Rect::from_min_size(Pos2::ZERO, texture.size_vec2() / map.ppp);
        ui.painter().image(
            texture.id(),
            image_rect,
            egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    /// The flash after a capture: the captured area lights up inside a
    /// coloured frame, and both fade along with the dimming around it.
    /// Returns whether there is more to paint.
    fn paint_flash(
        &mut self,
        ui: &egui::Ui,
        index: usize,
        info: &MonitorInfo,
        map: &Mapping,
    ) -> bool {
        self.paint_frozen(ui, index, info, map);
        let Some(flash) = &mut self.flash else {
            return false;
        };
        let screen = ui.ctx().viewport_rect();
        let covers = covers_monitor(screen.size() * map.ppp, info);
        let Some(left) = flash.remaining(index, covers, Instant::now()) else {
            return true;
        };
        if left <= 0.0 {
            return false;
        }
        let painter = ui.painter();
        let area = map.to_local(flash.area);
        let dim = Color32::from_black_alpha(flash.dim).gamma_multiply(left);
        paint_around(painter, screen, area, dim);

        let visible = area.intersect(screen);
        if visible.is_positive() {
            // Squared, so it starts bright and quickly gets out of the way.
            let white = Color32::WHITE.gamma_multiply(FLASH_FILL * left * left);
            painter.rect_filled(visible, 0.0, white);
            // Around the area, but pulled inside the screen like the outline.
            painter.rect_stroke(
                area.expand(FLASH_FRAME_WIDTH)
                    .intersect(screen)
                    .shrink(FLASH_FRAME_WIDTH / 2.0),
                0.0,
                Stroke::new(FLASH_FRAME_WIDTH, FLASH_FRAME.gamma_multiply(left)),
                egui::StrokeKind::Middle,
            );
        }
        true
    }

    fn paint(&mut self, ui: &egui::Ui, index: usize, info: &MonitorInfo, map: &Mapping) {
        self.paint_frozen(ui, index, info, map);
        let ctx = ui.ctx();
        let painter = ui.painter();
        let screen = ctx.viewport_rect();

        let dim = Color32::from_black_alpha(DIM);
        let Some((target, label)) = self.highlight() else {
            painter.rect_filled(screen, 0.0, dim);
            self.paint_hint(painter, screen);
            return;
        };
        let picking = self.picking_window();

        let s = map.to_local(target);
        paint_around(painter, screen, s, dim);

        // Marching ants just outside the selection, so the outline never
        // covers a pixel that will be captured. Windows often fill the
        // screen, so their outline is pulled inside it to stay visible.
        let width = 1.0;
        let mut outline = s.expand(width / 2.0);
        if picking {
            let inner = screen.shrink(width / 2.0);
            outline =
                egui::Rect::from_min_max(outline.min.max(inner.min), outline.max.min(inner.max));
        }
        let path = [
            outline.left_top(),
            outline.right_top(),
            outline.right_bottom(),
            outline.left_bottom(),
            outline.left_top(),
        ];
        painter.add(egui::Shape::line(
            path.to_vec(),
            Stroke::new(width, Color32::WHITE),
        ));
        #[allow(clippy::cast_possible_truncation)]
        let offset = (ctx.input(|i| i.time) as f32 * ANTS_SPEED) % (2.0 * DASH);
        painter.extend(egui::Shape::dashed_line_with_offset(
            &path,
            Stroke::new(width, Color32::BLACK),
            &[DASH],
            &[DASH],
            offset,
        ));

        if !picking && !self.selector.is_creating() && !self.confirm_on_release {
            for h in Handle::ALL {
                let (fx, fy) = h.anchor();
                let c = pos2(
                    outline.min.x + outline.width() * fx,
                    outline.min.y + outline.height() * fy,
                );
                let r = egui::Rect::from_center_size(c, vec2(HANDLE_SIZE, HANDLE_SIZE));
                painter.rect_filled(r, 0.0, Color32::WHITE);
                painter.rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.0, Color32::BLACK),
                    egui::StrokeKind::Inside,
                );
            }
        }

        self.paint_label(painter, screen, info, target, outline, label);
    }

    /// The outlined area and the text of its label: the selection, or in
    /// window mode the window under the pointer.
    fn highlight(&self) -> Option<(Rect, String)> {
        if self.picking_window() {
            let t = self.hover.as_ref()?;
            let size = self.frozen.output_size(t.rect);
            let size = format!("{} × {} px", size.width, size.height);
            let text = match &t.window {
                Some(w) => {
                    let title = truncate(w.title.trim(), MAX_TITLE_CHARS);
                    match (w.app_name.trim(), title.as_str()) {
                        ("", "") => format!("Window  ·  {size}"),
                        (app, "") | ("", app) => format!("{app}  ·  {size}"),
                        (app, title) => format!("{app} — {title}  ·  {size}"),
                    }
                }
                None => format!("Whole screen  ·  {size}"),
            };
            return Some((t.rect, text));
        }
        let sel = self.selector.selection()?;
        let size = self.frozen.output_size(sel);
        Some((sel, format!("{} × {} px", size.width, size.height)))
    }

    /// The label (size, and the window's name in window mode), shown once,
    /// on the monitor holding the outlined area's bottom-left corner.
    fn paint_label(
        &self,
        painter: &egui::Painter,
        screen: egui::Rect,
        info: &MonitorInfo,
        sel: Rect,
        outline: egui::Rect,
        text: String,
    ) {
        let infos: Vec<MonitorInfo> = self
            .frozen
            .monitors()
            .iter()
            .map(|m| m.info.clone())
            .collect();
        let corner = Point::new(sel.x, i32::try_from(sel.bottom() - 1).unwrap_or(i32::MAX));
        let owner = monitor_at(&infos, corner)
            .or_else(|| {
                infos.iter().max_by_key(|m| {
                    m.bounds
                        .intersection(&sel)
                        .map_or(0, |r| u64::from(r.width) * u64::from(r.height))
                })
            })
            .map(|m| m.id);
        if owner != Some(info.id) {
            return;
        }

        let font = egui::FontId::proportional(13.0);
        let galley = painter.layout_no_wrap(text, font, Color32::WHITE);
        let pad = vec2(6.0, 3.0);
        let box_size = galley.size() + 2.0 * pad;
        // Below the selection if it fits, otherwise inside its bottom edge.
        let mut min = pos2(outline.min.x, outline.max.y + 4.0);
        if min.y + box_size.y > screen.max.y {
            min.y = outline.max.y - box_size.y - 4.0;
        }
        min.x = min
            .x
            .clamp(screen.min.x, (screen.max.x - box_size.x).max(screen.min.x));
        min.y = min
            .y
            .clamp(screen.min.y, (screen.max.y - box_size.y).max(screen.min.y));
        let bg = egui::Rect::from_min_size(min, box_size);
        painter.rect_filled(bg, 3.0, Color32::from_black_alpha(200));
        painter.galley(min + pad, galley, Color32::WHITE);
    }

    fn paint_hint(&self, painter: &egui::Painter, screen: egui::Rect) {
        let verb = if self.recording { "record" } else { "capture" };
        let text = if self.picker.is_some() {
            format!("Click a window to {verb} it  ·  Drag to select an area  ·  Esc to cancel")
        } else if self.confirm_on_release {
            format!("Drag to {verb} an area  ·  Esc to cancel")
        } else {
            format!("Drag to select an area  ·  Enter to {verb}  ·  Esc to cancel")
        };
        let galley = painter.layout_no_wrap(text, egui::FontId::proportional(15.0), Color32::WHITE);
        let pad = vec2(10.0, 6.0);
        let size = galley.size() + 2.0 * pad;
        let min = pos2(screen.center().x - size.x / 2.0, screen.min.y + 24.0);
        painter.rect_filled(
            egui::Rect::from_min_size(min, size),
            6.0,
            Color32::from_black_alpha(180),
        );
        painter.galley(min + pad, galley, Color32::WHITE);
    }
}

/// Whether a window of `size` physical pixels is as large as its monitor.
#[allow(clippy::cast_precision_loss)]
fn covers_monitor(size: egui::Vec2, info: &MonitorInfo) -> bool {
    let expected = info.pixel_size;
    (size.x - expected.width as f32).abs() <= 1.0 && (size.y - expected.height as f32).abs() <= 1.0
}

/// Fills everything on `screen` outside `area`.
fn paint_around(painter: &egui::Painter, screen: egui::Rect, area: egui::Rect, color: Color32) {
    let outside = [
        egui::Rect::from_min_max(screen.min, pos2(screen.max.x, area.min.y)),
        egui::Rect::from_min_max(pos2(screen.min.x, area.max.y), screen.max),
        egui::Rect::from_min_max(pos2(screen.min.x, area.min.y), pos2(area.min.x, area.max.y)),
        egui::Rect::from_min_max(pos2(area.max.x, area.min.y), pos2(screen.max.x, area.max.y)),
    ];
    for r in outside {
        let r = r.intersect(screen);
        if r.is_positive() {
            painter.rect_filled(r, 0.0, color);
        }
    }
}

/// `text` cut to at most `max` characters, with an ellipsis if it was cut.
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Maps between a monitor window's egui points and desktop units.
///
/// The window covers the monitor exactly, so a point `p` is `p * ppp`
/// physical pixels from the monitor's corner, and a desktop unit is
/// `density` physical pixels.
#[derive(Debug, Clone, Copy)]
struct Mapping {
    origin: (f64, f64),
    /// Physical pixels per desktop unit.
    density: (f64, f64),
    /// Physical pixels per egui point in this window.
    ppp: f32,
}

impl Mapping {
    fn new(info: &MonitorInfo, ppp: f32) -> Self {
        Self {
            origin: (f64::from(info.bounds.x), f64::from(info.bounds.y)),
            density: info.pixel_density(),
            ppp,
        }
    }

    /// The desktop grid point nearest to a window position.
    #[allow(clippy::cast_possible_truncation)]
    fn to_desktop(self, pos: Pos2) -> Point {
        let ppp = f64::from(self.ppp);
        let x = self.origin.0 + f64::from(pos.x) * ppp / self.density.0;
        let y = self.origin.1 + f64::from(pos.y) * ppp / self.density.1;
        let clamp = |v: f64| v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        Point::new(clamp(x), clamp(y))
    }

    /// A desktop rectangle in this window's points (may lie off-window).
    #[allow(clippy::cast_possible_truncation)]
    fn to_local(self, r: Rect) -> egui::Rect {
        let ppp = f64::from(self.ppp);
        let x = |v: f64| ((v - self.origin.0) * self.density.0 / ppp) as f32;
        let y = |v: f64| ((v - self.origin.1) * self.density.1 / ppp) as f32;
        #[allow(clippy::cast_precision_loss)]
        egui::Rect::from_min_max(
            pos2(x(f64::from(r.x)), y(f64::from(r.y))),
            pos2(x(r.right() as f64), y(r.bottom() as f64)),
        )
    }

    /// A length in points as whole desktop units (at least 1).
    #[allow(clippy::cast_possible_truncation)]
    fn units(self, points: f32) -> i64 {
        let d = self.density.0.max(self.density.1);
        ((f64::from(points) * f64::from(self.ppp) / d).round() as i64).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixelpouch_capture::{MonitorId, Size};

    fn info(bounds: Rect, pixel_size: Size) -> MonitorInfo {
        MonitorInfo {
            id: MonitorId(1),
            name: "m".into(),
            bounds,
            pixel_size,
            scale_factor: 1.0,
            is_primary: true,
        }
    }

    #[test]
    fn windows_150_percent_maps_points_to_physical_pixels() {
        // Windows: desktop units are physical pixels, egui has 1.5 px/point.
        let m = info(Rect::new(-1920, 0, 1920, 1080), Size::new(1920, 1080));
        let map = Mapping::new(&m, 1.5);
        assert_eq!(map.to_desktop(pos2(0.0, 0.0)), Point::new(-1920, 0));
        assert_eq!(map.to_desktop(pos2(10.0, 20.0)), Point::new(-1905, 30));
        let local = map.to_local(Rect::new(-1905, 30, 15, 3));
        assert_eq!(
            local,
            egui::Rect::from_min_max(pos2(10.0, 20.0), pos2(20.0, 22.0))
        );
        assert_eq!(map.units(6.0), 9);
    }

    #[test]
    fn windows_placed_by_hand_cover_their_monitor() {
        let m = info(Rect::new(-1440, -900, 1440, 900), Size::new(2880, 1800));
        assert_eq!(
            area_in_points(&m, 1.0),
            egui::Rect::from_min_max(pos2(-1440.0, -900.0), pos2(0.0, 0.0))
        );
        // Zoomed in, egui's points are larger.
        assert_eq!(
            area_in_points(&m, 2.0),
            egui::Rect::from_min_max(pos2(-720.0, -450.0), pos2(0.0, 0.0))
        );
    }

    #[test]
    fn macos_retina_maps_points_to_points() {
        // macOS: desktop units are points; 2 px per point and per unit.
        let m = info(Rect::new(0, -900, 1440, 900), Size::new(2880, 1800));
        let map = Mapping::new(&m, 2.0);
        assert_eq!(map.to_desktop(pos2(100.0, 50.0)), Point::new(100, -850));
        assert_eq!(
            map.to_local(Rect::new(100, -850, 10, 10)),
            egui::Rect::from_min_max(pos2(100.0, 50.0), pos2(110.0, 60.0))
        );
        assert_eq!(map.units(6.0), 6);
    }

    #[test]
    fn long_titles_are_truncated() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abcdefghijkl", 5), "abcd…");
        assert_eq!(truncate("äöüäöü", 6), "äöüäöü");
    }

    #[test]
    fn positions_outside_the_window_map_onto_neighbours() {
        // During a drag the pointer may leave the window it started in.
        let m = info(Rect::new(0, 0, 2560, 1440), Size::new(2560, 1440));
        let map = Mapping::new(&m, 2.0);
        assert_eq!(map.to_desktop(pos2(-10.0, 800.0)), Point::new(-20, 1600));
    }

    fn assert_left(left: Option<f32>, expected: f32) {
        let left = left.expect("the flash has started");
        assert!((left - expected).abs() < 1e-3, "{left} is not {expected}");
    }

    #[test]
    fn flash_fades_on_each_monitor_from_its_first_frame() {
        let t0 = Instant::now();
        let mut flash = Flash::new(Rect::new(0, 0, 10, 10), DIM, 2, t0);
        assert_left(flash.remaining(0, true, t0), 1.0);
        assert_left(flash.remaining(0, true, t0 + FLASH_TIME / 2), 0.5);
        // The second monitor's window shows up late and still gets it all.
        let late = t0 + FLASH_TIME;
        assert_left(flash.remaining(1, true, late), 1.0);
        assert_left(flash.remaining(0, true, late), 0.0);
        assert!(!flash.finished(late));
        assert!(flash.finished(late + FLASH_TIME));
    }

    #[test]
    fn flash_waits_for_the_window_to_cover_the_monitor() {
        let t0 = Instant::now();
        let mut flash = Flash::new(Rect::new(0, 0, 10, 10), 0, 2, t0);
        assert_eq!(flash.remaining(0, false, t0), None);
        let ms = Duration::from_millis;
        assert_left(flash.remaining(0, true, t0 + ms(20)), 1.0);
        // One that never does flashes anyway.
        assert_eq!(flash.remaining(1, false, t0), None);
        assert_left(flash.remaining(1, false, t0 + FLASH_SETTLE), 1.0);
    }

    #[test]
    fn flash_gives_up_on_windows_that_never_paint() {
        let t0 = Instant::now();
        let flash = Flash::new(Rect::new(0, 0, 10, 10), DIM, 1, t0);
        assert!(!flash.finished(t0 + FLASH_TIME));
        assert!(flash.finished(t0 + FLASH_TIMEOUT));
    }
}
