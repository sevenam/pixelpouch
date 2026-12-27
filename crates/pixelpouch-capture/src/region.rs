//! Region capture: a frozen snapshot of the desktop and the drag-to-select
//! state machine used by the selection overlay.
//!
//! Both work in virtual-desktop units (see [`crate::geometry`]). Selection
//! corners sit on the grid lines *between* units, so a selection from
//! `(0, 0)` to `(10, 5)` covers exactly 10 × 5 units.

use image::{RgbaImage, imageops};

use crate::backend::{Capture, CaptureBackend, CaptureOptions, compose, output_size};
use crate::cursor;
use crate::geometry::{MonitorInfo, Point, Rect, Size, virtual_desktop};
use pixelpouch_core::{Error, Result};

/// One monitor of a [`FrozenDesktop`].
#[derive(Debug, Clone)]
pub struct FrozenMonitor {
    pub info: MonitorInfo,
    /// The whole monitor at its native resolution.
    pub image: RgbaImage,
}

/// Every monitor captured at one moment, so a selection can be drawn over a
/// still image and later cropped from exactly what the user saw.
#[derive(Debug, Clone)]
pub struct FrozenDesktop {
    monitors: Vec<FrozenMonitor>,
    infos: Vec<MonitorInfo>,
    bounds: Rect,
}

impl FrozenDesktop {
    /// Captures all monitors, in parallel.
    pub fn capture<B: CaptureBackend + Sync>(
        backend: &B,
        options: &CaptureOptions,
    ) -> Result<Self> {
        let infos = backend.monitors()?;
        if infos.is_empty() {
            return Err(Error::Capture("no monitors found".to_owned()));
        }
        let cursor = cursor::wanted(backend, *options);
        let images: Vec<Result<RgbaImage>> = std::thread::scope(|s| {
            let handles: Vec<_> = infos
                .iter()
                .map(|m| {
                    s.spawn(move || {
                        let local = Rect::new(0, 0, m.bounds.width, m.bounds.height);
                        backend.capture_monitor_region(m, local)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(Error::Capture("capture thread panicked".into())))
                })
                .collect()
        });
        let monitors = infos
            .into_iter()
            .zip(images)
            .map(|(info, image)| {
                let mut image = image?;
                if let Some(cursor) = &cursor {
                    cursor::draw(cursor, &mut image, info.bounds);
                }
                Ok(FrozenMonitor { info, image })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self::from_monitors(monitors))
    }

    /// Builds a frozen desktop from images captured elsewhere.
    #[must_use]
    pub fn from_monitors(monitors: Vec<FrozenMonitor>) -> Self {
        let infos: Vec<MonitorInfo> = monitors.iter().map(|m| m.info.clone()).collect();
        let bounds = virtual_desktop(&infos);
        Self {
            monitors,
            infos,
            bounds,
        }
    }

    #[must_use]
    pub fn monitors(&self) -> &[FrozenMonitor] {
        &self.monitors
    }

    /// The bounding box of all monitors.
    #[must_use]
    pub const fn bounds(&self) -> Rect {
        self.bounds
    }

    /// Size in pixels of the image [`Self::crop`] would return for `rect`.
    #[must_use]
    pub fn output_size(&self, rect: Rect) -> Size {
        output_size(&self.infos, rect)
    }

    /// Crops `rect` (virtual-desktop units) out of the frozen images.
    ///
    /// The result is identical to what [`CaptureBackend::capture_rect`]
    /// would have returned at the moment of freezing.
    pub fn crop(&self, rect: Rect) -> Result<Capture> {
        compose(&self.infos, rect, |m, local| {
            let frozen = self
                .monitors
                .iter()
                .find(|f| f.info.id == m.id)
                .ok_or(Error::MonitorNotFound(m.id.0))?;
            let abs = Rect::new(
                m.bounds.x.saturating_add(local.x),
                m.bounds.y.saturating_add(local.y),
                local.width,
                local.height,
            );
            let (w, h) = frozen.image.dimensions();
            let px = m
                .desktop_to_pixels(&abs)
                .and_then(|px| px.intersection(&Rect::new(0, 0, w, h)))
                .ok_or(Error::RegionOutsideDesktop)?;
            #[allow(clippy::cast_sign_loss)] // inside the image, so non-negative
            let view =
                imageops::crop_imm(&frozen.image, px.x as u32, px.y as u32, px.width, px.height);
            Ok(view.to_image())
        })
    }
}

/// One of the eight resize handles of a selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl Handle {
    pub const ALL: [Self; 8] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
    ];

    /// Which edges the handle moves: (left, top, right, bottom).
    const fn edges(self) -> (bool, bool, bool, bool) {
        match self {
            Self::TopLeft => (true, true, false, false),
            Self::Top => (false, true, false, false),
            Self::TopRight => (false, true, true, false),
            Self::Right => (false, false, true, false),
            Self::BottomRight => (false, false, true, true),
            Self::Bottom => (false, false, false, true),
            Self::BottomLeft => (true, false, false, true),
            Self::Left => (true, false, false, false),
        }
    }

    /// Position of the handle on `rect`, as a fraction of its size.
    #[must_use]
    pub const fn anchor(self) -> (f32, f32) {
        match self {
            Self::TopLeft => (0.0, 0.0),
            Self::Top => (0.5, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::Right => (1.0, 0.5),
            Self::BottomRight => (1.0, 1.0),
            Self::Bottom => (0.5, 1.0),
            Self::BottomLeft => (0.0, 1.0),
            Self::Left => (0.0, 0.5),
        }
    }
}

/// What lies under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Handle(Handle),
    Inside,
    Outside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    /// Drawing a new selection from `anchor`.
    Create { anchor: Point },
    /// Moving the selection; `grab` is where the pointer went down.
    Move { start: Rect, grab: Point },
    /// Dragging a handle.
    Resize {
        start: Rect,
        grab: Point,
        handle: Handle,
    },
}

/// The drag-to-select state machine behind the region overlay.
///
/// Pointer positions are grid points in virtual-desktop units. The selection
/// always stays inside `bounds`.
#[derive(Debug, Clone)]
pub struct RegionSelector {
    bounds: Rect,
    selection: Option<Rect>,
    drag: Option<Drag>,
}

impl RegionSelector {
    #[must_use]
    pub const fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            selection: None,
            drag: None,
        }
    }

    /// The current selection, if it is not empty.
    #[must_use]
    pub fn selection(&self) -> Option<Rect> {
        self.selection.filter(|r| !r.is_empty())
    }

    /// True while a new selection is being drawn.
    #[must_use]
    pub const fn is_creating(&self) -> bool {
        matches!(self.drag, Some(Drag::Create { .. }))
    }

    /// True while any drag is in progress.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// What is under `p`. Handles are hit within `tolerance` units.
    #[must_use]
    #[allow(clippy::many_single_char_names)] // edges: l, t, r, b
    pub fn hit_test(&self, p: Point, tolerance: i64) -> Hit {
        let Some(r) = self.selection() else {
            return Hit::Outside;
        };
        let (px, py) = (i64::from(p.x), i64::from(p.y));
        let (l, t, rr, b) = (i64::from(r.x), i64::from(r.y), r.right(), r.bottom());
        let near = |v: i64, edge: i64| (v - edge).abs() <= tolerance;
        let within = |v: i64, lo: i64, hi: i64| v >= lo - tolerance && v <= hi + tolerance;
        if within(px, l, rr) && within(py, t, b) {
            let (on_l, on_r) = (near(px, l), near(px, rr));
            let (on_t, on_b) = (near(py, t), near(py, b));
            // For tiny selections prefer the corner the pointer is closest to.
            let horizontal = match (on_l, on_r) {
                (true, true) => Some((px - l).abs() > (px - rr).abs()),
                (true, false) => Some(false),
                (false, true) => Some(true),
                (false, false) => None,
            };
            let vertical = match (on_t, on_b) {
                (true, true) => Some((py - t).abs() > (py - b).abs()),
                (true, false) => Some(false),
                (false, true) => Some(true),
                (false, false) => None,
            };
            let handle = match (horizontal, vertical) {
                (Some(false), Some(false)) => Some(Handle::TopLeft),
                (Some(true), Some(false)) => Some(Handle::TopRight),
                (Some(true), Some(true)) => Some(Handle::BottomRight),
                (Some(false), Some(true)) => Some(Handle::BottomLeft),
                (None, Some(false)) => Some(Handle::Top),
                (None, Some(true)) => Some(Handle::Bottom),
                (Some(false), None) => Some(Handle::Left),
                (Some(true), None) => Some(Handle::Right),
                (None, None) => None,
            };
            if let Some(h) = handle {
                return Hit::Handle(h);
            }
            if r.contains(p) {
                return Hit::Inside;
            }
        }
        Hit::Outside
    }

    /// Primary button pressed at `p`.
    pub fn pointer_down(&mut self, p: Point, tolerance: i64) {
        let p = self.clamp_point(p);
        self.drag = Some(match (self.hit_test(p, tolerance), self.selection()) {
            (Hit::Handle(handle), Some(start)) => Drag::Resize {
                start,
                grab: p,
                handle,
            },
            (Hit::Inside, Some(start)) => Drag::Move { start, grab: p },
            _ => {
                self.selection = Some(Rect::new(p.x, p.y, 0, 0));
                Drag::Create { anchor: p }
            }
        });
    }

    /// Pointer moved to `p` (only matters while dragging).
    #[allow(clippy::many_single_char_names)] // edges: l, t, r, b
    pub fn pointer_move(&mut self, p: Point) {
        let p = self.clamp_point(p);
        match self.drag {
            None => {}
            Some(Drag::Create { anchor }) => {
                self.selection = Some(Rect::from_corners(anchor, p));
            }
            Some(Drag::Move { start, grab }) => {
                let dx = i64::from(p.x) - i64::from(grab.x);
                let dy = i64::from(p.y) - i64::from(grab.y);
                self.selection = Some(self.moved(start, dx, dy));
            }
            Some(Drag::Resize {
                start,
                grab,
                handle,
            }) => {
                let dx = i64::from(p.x) - i64::from(grab.x);
                let dy = i64::from(p.y) - i64::from(grab.y);
                let (ml, mt, mr, mb) = handle.edges();
                let mut l = i64::from(start.x);
                let mut t = i64::from(start.y);
                let mut r = start.right();
                let mut b = start.bottom();
                let (bl, bt, br, bb) = self.edges();
                if ml {
                    l = (l + dx).clamp(bl, br);
                }
                if mr {
                    r = (r + dx).clamp(bl, br);
                }
                if mt {
                    t = (t + dy).clamp(bt, bb);
                }
                if mb {
                    b = (b + dy).clamp(bt, bb);
                }
                // Dragging an edge past the opposite one flips the selection.
                self.selection = Some(rect_from_edges(l.min(r), t.min(b), l.max(r), t.max(b)));
            }
        }
    }

    /// Primary button released at `p`. Returns the selection if there is one.
    pub fn pointer_up(&mut self, p: Point) -> Option<Rect> {
        self.pointer_move(p);
        self.drag = None;
        if self.selection().is_none() {
            self.selection = None;
        }
        self.selection()
    }

    /// Moves the selection by whole units, keeping it inside the bounds.
    pub fn nudge(&mut self, dx: i32, dy: i32) {
        if self.drag.is_some() {
            return;
        }
        if let Some(r) = self.selection() {
            self.selection = Some(self.moved(r, i64::from(dx), i64::from(dy)));
        }
    }

    /// Grows or shrinks the selection's right and bottom edges by whole
    /// units. The selection never gets smaller than one unit.
    pub fn resize_by(&mut self, dw: i32, dh: i32) {
        if self.drag.is_some() {
            return;
        }
        if let Some(r) = self.selection() {
            let (_, _, br, bb) = self.edges();
            let (l, t) = (i64::from(r.x), i64::from(r.y));
            let right = (r.right() + i64::from(dw)).clamp(l + 1, br.max(l + 1));
            let bottom = (r.bottom() + i64::from(dh)).clamp(t + 1, bb.max(t + 1));
            self.selection = Some(rect_from_edges(l, t, right, bottom));
        }
    }

    fn edges(&self) -> (i64, i64, i64, i64) {
        (
            i64::from(self.bounds.x),
            i64::from(self.bounds.y),
            self.bounds.right(),
            self.bounds.bottom(),
        )
    }

    #[allow(clippy::cast_possible_truncation)] // clamped to the i32 bounds
    fn clamp_point(&self, p: Point) -> Point {
        let (bl, bt, br, bb) = self.edges();
        Point::new(
            i64::from(p.x).clamp(bl, br) as i32,
            i64::from(p.y).clamp(bt, bb) as i32,
        )
    }

    #[allow(clippy::many_single_char_names)]
    fn moved(&self, r: Rect, dx: i64, dy: i64) -> Rect {
        let (bl, bt, br, bb) = self.edges();
        let w = i64::from(r.width);
        let h = i64::from(r.height);
        let x = (i64::from(r.x) + dx).clamp(bl, (br - w).max(bl));
        let y = (i64::from(r.y) + dy).clamp(bt, (bb - h).max(bt));
        rect_from_edges(x, y, x + w, y + h)
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn rect_from_edges(l: i64, t: i64, r: i64, b: i64) -> Rect {
    let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let len = |a: i64, b: i64| (b - a).clamp(0, i64::from(u32::MAX)) as u32;
    Rect::new(clamp(l), clamp(t), len(l, r), len(t, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{MonitorId, WindowInfo};
    use image::Rgba;

    const B: Rect = Rect::new(-100, -50, 300, 200);

    #[allow(clippy::many_single_char_names)]
    fn sel(x: i32, y: i32, w: u32, h: u32) -> RegionSelector {
        let mut s = RegionSelector::new(B);
        s.pointer_down(Point::new(x, y), 2);
        s.pointer_up(Point::new(x + w.cast_signed(), y + h.cast_signed()));
        s
    }

    #[test]
    fn drag_creates_selection_in_any_direction() {
        let mut s = RegionSelector::new(B);
        s.pointer_down(Point::new(20, 30), 2);
        assert!(s.is_creating());
        s.pointer_move(Point::new(-10, 5));
        assert_eq!(s.selection(), Some(Rect::new(-10, 5, 30, 25)));
        assert_eq!(
            s.pointer_up(Point::new(-12, 4)),
            Some(Rect::new(-12, 4, 32, 26))
        );
        assert!(!s.is_dragging());
    }

    #[test]
    fn click_without_drag_selects_nothing() {
        let mut s = RegionSelector::new(B);
        s.pointer_down(Point::new(5, 5), 2);
        assert_eq!(s.pointer_up(Point::new(5, 5)), None);
        assert_eq!(s.selection(), None);
        // A zero-width drag is also nothing.
        s.pointer_down(Point::new(5, 5), 2);
        assert_eq!(s.pointer_up(Point::new(5, 40)), None);
    }

    #[test]
    fn selection_is_clamped_to_the_desktop() {
        let mut s = RegionSelector::new(B);
        s.pointer_down(Point::new(-500, -500), 2);
        s.pointer_up(Point::new(10_000, 10));
        assert_eq!(s.selection(), Some(Rect::new(-100, -50, 300, 60)));
    }

    #[test]
    fn hit_test_finds_handles_inside_and_outside() {
        let s = sel(0, 0, 100, 50);
        assert_eq!(
            s.hit_test(Point::new(1, -1), 2),
            Hit::Handle(Handle::TopLeft)
        );
        assert_eq!(
            s.hit_test(Point::new(50, 51), 2),
            Hit::Handle(Handle::Bottom)
        );
        assert_eq!(
            s.hit_test(Point::new(101, 25), 2),
            Hit::Handle(Handle::Right)
        );
        assert_eq!(
            s.hit_test(Point::new(99, 49), 2),
            Hit::Handle(Handle::BottomRight)
        );
        assert_eq!(s.hit_test(Point::new(50, 25), 2), Hit::Inside);
        assert_eq!(s.hit_test(Point::new(150, 25), 2), Hit::Outside);
        assert_eq!(s.hit_test(Point::new(50, 60), 2), Hit::Outside);
    }

    #[test]
    fn dragging_inside_moves_and_stays_on_screen() {
        let mut s = sel(0, 0, 100, 50);
        s.pointer_down(Point::new(50, 25), 2);
        s.pointer_move(Point::new(60, 20));
        assert_eq!(s.selection(), Some(Rect::new(10, -5, 100, 50)));
        // Far past the right/bottom edge: pinned to the desktop corner.
        s.pointer_up(Point::new(5000, 5000));
        assert_eq!(s.selection(), Some(Rect::new(100, 100, 100, 50)));
    }

    #[test]
    fn dragging_handles_resizes_and_can_flip() {
        let mut s = sel(0, 0, 100, 50);
        s.pointer_down(Point::new(100, 50), 2);
        s.pointer_up(Point::new(120, 70));
        assert_eq!(s.selection(), Some(Rect::new(0, 0, 120, 70)));

        // The left handle only moves the left edge, even if the pointer
        // also moves vertically.
        s.pointer_down(Point::new(0, 35), 2);
        s.pointer_up(Point::new(10, 0));
        assert_eq!(s.selection(), Some(Rect::new(10, 0, 110, 70)));

        // Dragging the top edge below the bottom edge flips the selection.
        s.pointer_down(Point::new(60, 0), 2);
        s.pointer_up(Point::new(60, 90));
        assert_eq!(s.selection(), Some(Rect::new(10, 70, 110, 20)));
    }

    #[test]
    fn grab_offset_is_kept_while_resizing() {
        let mut s = sel(0, 0, 100, 50);
        // Grab the right handle 2 units outside the edge: no jump.
        s.pointer_down(Point::new(102, 25), 2);
        s.pointer_move(Point::new(102, 25));
        assert_eq!(s.selection(), Some(Rect::new(0, 0, 100, 50)));
        s.pointer_up(Point::new(107, 25));
        assert_eq!(s.selection(), Some(Rect::new(0, 0, 105, 50)));
    }

    #[test]
    fn pressing_outside_starts_a_new_selection() {
        let mut s = sel(0, 0, 10, 10);
        s.pointer_down(Point::new(50, 50), 2);
        assert!(s.is_creating());
        s.pointer_up(Point::new(60, 55));
        assert_eq!(s.selection(), Some(Rect::new(50, 50, 10, 5)));
    }

    #[test]
    fn keyboard_nudge_and_resize() {
        let mut s = sel(0, 0, 10, 10);
        s.nudge(1, 0);
        s.nudge(0, -1);
        assert_eq!(s.selection(), Some(Rect::new(1, -1, 10, 10)));
        s.resize_by(1, -1);
        assert_eq!(s.selection(), Some(Rect::new(1, -1, 11, 9)));
        s.resize_by(-100, -100);
        assert_eq!(s.selection(), Some(Rect::new(1, -1, 1, 1)));
        // Nudging stops at the desktop edge.
        for _ in 0..1000 {
            s.nudge(-1, -1);
        }
        assert_eq!(s.selection(), Some(Rect::new(-100, -50, 1, 1)));
        // Growing stops there too.
        s.resize_by(10_000, 10_000);
        assert_eq!(s.selection(), Some(Rect::new(-100, -50, 300, 200)));
    }

    // --- FrozenDesktop ---

    /// Every pixel encodes its monitor and its pixel coordinates.
    fn frozen_monitor(id: u32, bounds: Rect, density: u32) -> FrozenMonitor {
        let info = MonitorInfo {
            id: MonitorId(id),
            name: format!("m{id}"),
            bounds,
            pixel_size: Size::new(bounds.width * density, bounds.height * density),
            #[allow(clippy::cast_precision_loss)]
            scale_factor: density as f32,
            is_primary: id == 1,
        };
        #[allow(clippy::cast_possible_truncation)]
        let image = RgbaImage::from_fn(info.pixel_size.width, info.pixel_size.height, |x, y| {
            Rgba([id as u8, (x % 256) as u8, (y % 256) as u8, 255])
        });
        FrozenMonitor { info, image }
    }

    struct FakeBackend(Vec<FrozenMonitor>);

    impl CaptureBackend for FakeBackend {
        fn monitors(&self) -> Result<Vec<MonitorInfo>> {
            Ok(self.0.iter().map(|m| m.info.clone()).collect())
        }
        fn windows(&self) -> Result<Vec<WindowInfo>> {
            Ok(Vec::new())
        }
        fn capture_monitor_region(&self, monitor: &MonitorInfo, region: Rect) -> Result<RgbaImage> {
            let m = self
                .0
                .iter()
                .find(|f| f.info.id == monitor.id)
                .expect("known monitor");
            let abs = Rect::new(
                monitor.bounds.x + region.x,
                monitor.bounds.y + region.y,
                region.width,
                region.height,
            );
            let px = monitor.desktop_to_pixels(&abs).expect("inside");
            #[allow(clippy::cast_sign_loss)]
            Ok(
                imageops::crop_imm(&m.image, px.x as u32, px.y as u32, px.width, px.height)
                    .to_image(),
            )
        }
    }

    fn layout(scale_second: u32) -> Vec<FrozenMonitor> {
        vec![
            frozen_monitor(1, Rect::new(0, 0, 160, 90), 1),
            frozen_monitor(2, Rect::new(-80, -20, 80, 60), scale_second),
        ]
    }

    #[test]
    fn freezing_captures_every_monitor() {
        let backend = FakeBackend(layout(1));
        let frozen = FrozenDesktop::capture(&backend, &CaptureOptions::default()).expect("freeze");
        assert_eq!(frozen.monitors().len(), 2);
        assert_eq!(frozen.bounds(), Rect::new(-80, -20, 240, 110));
        assert_eq!(frozen.monitors()[1].image.dimensions(), (80, 60));
    }

    #[test]
    fn crop_matches_live_capture_exactly() {
        for scale in [1, 2] {
            let backend = FakeBackend(layout(scale));
            let frozen =
                FrozenDesktop::capture(&backend, &CaptureOptions::default()).expect("freeze");
            for rect in [
                Rect::new(3, 4, 17, 9),        // inside the primary
                Rect::new(-79, -19, 5, 3),     // inside the second
                Rect::new(-30, -10, 60, 40),   // across both
                Rect::new(-80, -20, 240, 110), // everything, with gaps
            ] {
                let live = backend
                    .capture_rect(rect, &CaptureOptions::default())
                    .expect("live");
                let crop = frozen.crop(rect).expect("crop");
                assert_eq!(crop.bounds, rect);
                assert_eq!(crop.image.dimensions(), live.image.dimensions(), "{rect:?}");
                assert!(
                    crop.image == live.image,
                    "pixels differ for {rect:?} at {scale}x"
                );
                let size = frozen.output_size(rect);
                assert_eq!((size.width, size.height), crop.image.dimensions());
            }
        }
    }

    #[test]
    fn crop_has_no_off_by_one() {
        let frozen = FrozenDesktop::from_monitors(layout(1));
        let c = frozen.crop(Rect::new(10, 20, 3, 2)).expect("crop");
        assert_eq!(c.image.dimensions(), (3, 2));
        assert_eq!(*c.image.get_pixel(0, 0), Rgba([1, 10, 20, 255]));
        assert_eq!(*c.image.get_pixel(2, 1), Rgba([1, 12, 21, 255]));

        // A 2x monitor gives 2 pixels per unit, starting at the exact pixel.
        let frozen = FrozenDesktop::from_monitors(layout(2));
        let c = frozen.crop(Rect::new(-70, -10, 3, 2)).expect("crop");
        assert_eq!(c.image.dimensions(), (6, 4));
        assert_eq!(*c.image.get_pixel(0, 0), Rgba([2, 20, 20, 255]));
        assert_eq!(*c.image.get_pixel(5, 3), Rgba([2, 25, 23, 255]));
    }

    #[test]
    fn crop_outside_desktop_is_an_error() {
        let frozen = FrozenDesktop::from_monitors(layout(1));
        assert!(matches!(
            frozen.crop(Rect::new(500, 500, 5, 5)),
            Err(Error::RegionOutsideDesktop)
        ));
    }
}
