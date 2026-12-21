//! The region capture overlay: one borderless fullscreen window per monitor
//! showing the frozen desktop, on which the user drags a selection.
//!
//! All windows share one [`RegionSelector`] in virtual-desktop units, so a
//! selection can span monitors. Each window maps its own egui points to
//! desktop units with its own scale factor, which keeps mixed-DPI setups
//! exact.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use eframe::egui::{
    self, Color32, CursorIcon, Event, Key, PointerButton, Pos2, Stroke, ViewportBuilder,
    ViewportClass, ViewportCommand, ViewportId, pos2, vec2,
};
use pixelpouch_capture::geometry::monitor_at;
use pixelpouch_capture::{
    Capture, FrozenDesktop, Handle, Hit, MonitorInfo, Point, Rect, RegionSelector,
};

/// Grab distance for resize handles, in points.
const HANDLE_GRAB: f32 = 6.0;
/// Drawn size of a resize handle, in points.
const HANDLE_SIZE: f32 = 6.0;
/// Length of one marching-ants dash, in points.
const DASH: f32 = 5.0;
/// How fast the ants march, in points per second.
const ANTS_SPEED: f32 = 12.0;

/// What the overlay wants after a frame.
#[derive(Debug)]
pub enum Outcome {
    /// Still selecting.
    Pending,
    /// The user cancelled (Esc, right-click or closing the window).
    Cancelled,
    /// The user confirmed a selection.
    Captured(Capture),
}

/// What one monitor's window asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Cancel,
    Confirm,
}

/// The overlay windows. Cheap to keep around; the frozen images are freed
/// when it is dropped.
#[derive(Debug)]
pub struct RegionOverlay {
    state: Arc<Mutex<State>>,
}

/// Shared by all overlay windows.
struct State {
    frozen: FrozenDesktop,
    selector: RegionSelector,
    /// Frozen image of each monitor, uploaded on first use.
    textures: Vec<Option<egui::TextureHandle>>,
    confirm_on_release: bool,
    /// The window (by monitor index) that started the current drag.
    drag_owner: Option<usize>,
    /// The window (by monitor index) that last asked for keyboard focus.
    focused: Option<usize>,
    /// Monitors whose window was found not to cover the monitor exactly.
    misplaced_warned: Vec<bool>,
    /// What a window asked for, waiting for [`RegionOverlay::show`].
    action: Option<Action>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("selector", &self.selector)
            .field("drag_owner", &self.drag_owner)
            .field("action", &self.action)
            .finish_non_exhaustive()
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RegionOverlay {
    pub fn new(frozen: FrozenDesktop, confirm_on_release: bool) -> Self {
        let n = frozen.monitors().len();
        let state = State {
            selector: RegionSelector::new(frozen.bounds()),
            frozen,
            textures: vec![None; n],
            confirm_on_release,
            drag_owner: None,
            focused: None,
            misplaced_warned: vec![false; n],
            action: None,
        };
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// Shows (or keeps showing) the overlay windows. Call every frame of the
    /// main window while [`Outcome::Pending`]; stop calling it to close them.
    ///
    /// The windows are deferred viewports: they repaint on their own, and
    /// eframe can create them while the main window is hidden, which it
    /// cannot do for immediate viewports.
    pub fn show(&self, ctx: &egui::Context) -> Outcome {
        let infos: Vec<MonitorInfo> = lock(&self.state)
            .frozen
            .monitors()
            .iter()
            .map(|m| m.info.clone())
            .collect();
        for (index, info) in infos.into_iter().enumerate() {
            let id = ViewportId::from_hash_of(("pixelpouch-region-overlay", info.id.0));
            let builder = ViewportBuilder::default()
                .with_title("PixelPouch region capture")
                .with_decorations(false)
                // Not `with_resizable(false)`: on X11 that pins the size
                // hints to the default size and the window manager then
                // refuses to make the window fullscreen.
                .with_taskbar(false)
                .with_always_on_top()
                .with_has_shadow(false)
                // Borderless fullscreen on this monitor. winit and xcap both
                // list monitors in the OS's enumeration order, so the
                // indices line up; `check_placement` warns if they don't.
                .with_monitor(index);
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

        let mut state = lock(&self.state);
        match state.action.take() {
            None => Outcome::Pending,
            Some(Action::Cancel) => Outcome::Cancelled,
            Some(Action::Confirm) => {
                match state.selector.selection().map(|r| state.frozen.crop(r)) {
                    Some(Ok(capture)) => Outcome::Captured(capture),
                    Some(Err(e)) => {
                        tracing::warn!(error = %e, "could not crop the selection");
                        Outcome::Cancelled
                    }
                    None => Outcome::Pending,
                }
            }
        }
    }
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

        if self.focused.is_none() && (info.is_primary || index == 0) {
            self.focus(&ctx, index, id);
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
        let expected = info.pixel_size;
        #[allow(clippy::cast_precision_loss)]
        let off = (px.x - expected.width as f32).abs() > 1.0
            || (px.y - expected.height as f32).abs() > 1.0;
        if off {
            tracing::warn!(
                monitor = %info.name,
                window_px = ?(px.x, px.y),
                monitor_px = ?(expected.width, expected.height),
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
        let (events, close, double_click, hover) = ctx.input(|i| {
            (
                i.events.clone(),
                i.viewport().close_requested(),
                i.pointer.button_double_clicked(PointerButton::Primary),
                i.pointer.latest_pos(),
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
                } => {
                    let step = |neg: bool| if neg { -1 } else { 1 };
                    let (dx, dy) = match key {
                        Key::Escape => {
                            action = Some(Action::Cancel);
                            continue;
                        }
                        Key::Enter => {
                            if self.selector.selection().is_some() {
                                action = action.or(Some(Action::Confirm));
                            }
                            continue;
                        }
                        Key::ArrowLeft | Key::ArrowRight => (step(*key == Key::ArrowLeft), 0),
                        Key::ArrowUp | Key::ArrowDown => (0, step(*key == Key::ArrowUp)),
                        _ => continue,
                    };
                    if modifiers.shift {
                        self.selector.resize_by(dx, dy);
                    } else {
                        self.selector.nudge(dx, dy);
                    }
                }
                _ => {}
            }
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

    fn paint(&mut self, ui: &egui::Ui, index: usize, info: &MonitorInfo, map: &Mapping) {
        let ctx = ui.ctx();
        let painter = ui.painter();
        let screen = ctx.viewport_rect();

        // The frozen desktop, one image pixel per screen pixel.
        let texture = self.textures[index].get_or_insert_with(|| {
            let image = &self.frozen.monitors()[index].image;
            let size = [image.width() as usize, image.height() as usize];
            // Screens are opaque, so premultiplied and straight alpha agree.
            let color = egui::ColorImage::from_rgba_premultiplied(size, image.as_raw());
            ctx.load_texture(
                format!("region-overlay-{}", info.id.0),
                color,
                egui::TextureOptions::NEAREST,
            )
        });
        let image_rect = egui::Rect::from_min_size(Pos2::ZERO, texture.size_vec2() / map.ppp);
        painter.image(
            texture.id(),
            image_rect,
            egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );

        let dim = Color32::from_black_alpha(110);
        let Some(sel) = self.selector.selection() else {
            painter.rect_filled(screen, 0.0, dim);
            self.paint_hint(painter, screen);
            return;
        };

        // Dim everything outside the selection.
        let s = map.to_local(sel);
        let outside = [
            egui::Rect::from_min_max(screen.min, pos2(screen.max.x, s.min.y)),
            egui::Rect::from_min_max(pos2(screen.min.x, s.max.y), screen.max),
            egui::Rect::from_min_max(pos2(screen.min.x, s.min.y), pos2(s.min.x, s.max.y)),
            egui::Rect::from_min_max(pos2(s.max.x, s.min.y), pos2(screen.max.x, s.max.y)),
        ];
        for r in outside {
            let r = r.intersect(screen);
            if r.is_positive() {
                painter.rect_filled(r, 0.0, dim);
            }
        }

        // Marching ants just outside the selection, so the outline never
        // covers a pixel that will be captured.
        let width = 1.0;
        let outline = s.expand(width / 2.0);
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

        if !self.selector.is_creating() && !self.confirm_on_release {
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

        self.paint_size(painter, screen, info, sel, outline);
    }

    /// The "W × H px" readout, shown once, on the monitor holding the
    /// selection's bottom-left corner.
    fn paint_size(
        &self,
        painter: &egui::Painter,
        screen: egui::Rect,
        info: &MonitorInfo,
        sel: Rect,
        outline: egui::Rect,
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

        let size = self.frozen.output_size(sel);
        let text = format!("{} × {} px", size.width, size.height);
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
        let text = if self.confirm_on_release {
            "Drag to capture an area  ·  Esc to cancel"
        } else {
            "Drag to select an area  ·  Enter to capture  ·  Esc to cancel"
        };
        let galley = painter.layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(15.0),
            Color32::WHITE,
        );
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
    fn positions_outside_the_window_map_onto_neighbours() {
        // During a drag the pointer may leave the window it started in.
        let m = info(Rect::new(0, 0, 2560, 1440), Size::new(2560, 1440));
        let map = Mapping::new(&m, 2.0);
        assert_eq!(map.to_desktop(pos2(-10.0, 800.0)), Point::new(-20, 1600));
    }
}
