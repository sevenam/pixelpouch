//! Zooming and panning an image in a view, for the viewer and the editor.

use eframe::egui;

/// Zoom limits, as a multiple of the image's own size.
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 32.0;
/// Each zoom step (keys, buttons) multiplies or divides by this.
pub const ZOOM_STEP: f32 = 1.25;
/// How many points of mouse wheel scroll double the zoom.
const WHEEL_POINTS_PER_DOUBLING: f32 = 240.0;

/// How the image is placed in the view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Zoom {
    /// As large as fits, but never larger than its own size.
    Fit,
    /// Screen pixels per image pixel, with the image's centre this far
    /// from the view's centre, in points.
    Scale { scale: f32, pan: egui::Vec2 },
}

/// What the pointer, keys and buttons ask of the zoom in a frame.
#[derive(Debug, Default)]
pub struct Moves {
    /// Where the pointer is, if it is over the view; the wheel zooms there.
    pub hover: Option<egui::Pos2>,
    pub zoom_by: Option<f32>,
    /// Go between fitting the view and actual size, about this point.
    pub toggle_at: Option<egui::Pos2>,
    pub pan_by: egui::Vec2,
}

/// Where the image is to be drawn.
#[derive(Debug, Clone, Copy)]
pub struct View {
    /// Screen pixels per image pixel.
    pub scale: f32,
    pub image: egui::Rect,
    /// The image is larger than the view.
    pub can_pan: bool,
}

impl Zoom {
    /// Actual size: one image pixel per screen pixel.
    pub const ACTUAL: Self = Self::Scale {
        scale: 1.0,
        pan: egui::Vec2::ZERO,
    };

    /// Applies `moves`, and places an image of `size` pixels in `rect`.
    pub fn update(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        size: egui::Vec2,
        moves: &Moves,
    ) -> View {
        let ppp = ui.ctx().pixels_per_point();
        let fit_scale = (rect.width() * ppp / size.x)
            .min(rect.height() * ppp / size.y)
            .clamp(MIN_ZOOM, 1.0);
        let (mut scale, mut pan) = match *self {
            Self::Fit => (fit_scale, egui::Vec2::ZERO),
            Self::Scale { scale, pan } => (scale, pan),
        };
        // The new scale, and the point that stays where it is.
        let target = if let Some(about) = moves.toggle_at {
            let actual = (scale - 1.0).abs() < 1e-3;
            Some((if actual { fit_scale } else { 1.0 }, about))
        } else {
            // About the pointer, or the centre for keys and buttons.
            let wheel = moves.hover.map_or(1.0, |_| {
                ui.input(|i| {
                    i.zoom_delta() * (i.smooth_scroll_delta.y / WHEEL_POINTS_PER_DOUBLING).exp2()
                })
            });
            let factor = moves.zoom_by.unwrap_or(1.0) * wheel;
            let about = moves.hover.filter(|_| moves.zoom_by.is_none());
            ((factor - 1.0).abs() > f32::EPSILON).then(|| {
                let new_scale = (scale * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                (new_scale, about.unwrap_or(rect.center()))
            })
        };
        if let Some((new_scale, about)) = target {
            let image_point = (about - rect.center() - pan) / (scale / ppp);
            pan = about - rect.center() - image_point * (new_scale / ppp);
            scale = new_scale;
            *self = Self::Scale { scale, pan };
        }
        if moves.pan_by != egui::Vec2::ZERO {
            pan += moves.pan_by;
            *self = Self::Scale { scale, pan };
        }
        // Keep the image in view: centred along an axis it fits in, and
        // with no gap at the edges along one it doesn't.
        let shown = size * (scale / ppp);
        let slack = ((shown - rect.size()) * 0.5).max(egui::Vec2::ZERO);
        pan = pan.clamp(-slack, slack);
        if let Self::Scale { pan: p, .. } = self {
            *p = pan;
        }
        // On whole screen pixels, or it would be blurred at actual size.
        let corner = rect.center() + pan - shown * 0.5;
        let corner = egui::pos2(
            (corner.x * ppp).round() / ppp,
            (corner.y * ppp).round() / ppp,
        );
        View {
            scale,
            image: egui::Rect::from_min_size(corner, shown),
            can_pan: slack != egui::Vec2::ZERO,
        }
    }
}
