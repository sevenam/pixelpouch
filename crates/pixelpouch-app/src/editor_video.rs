//! A video in the editor: its picture, and below it a button to play it, a
//! timeline and how loud it is.

use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui;
use pixelpouch_core::settings::PlaybackOptions;
use pixelpouch_library::image::RgbaImage;
use pixelpouch_play::Player;

use crate::icons::{self, Icon, icon};
use crate::library_grid;
use crate::theme;
use crate::zoom::{Moves, Zoom};

/// How far the arrow keys go.
const STEP: Duration = Duration::from_secs(5);
/// How wide the slider for the volume is, in points.
const VOLUME_WIDTH: f32 = 80.0;
/// The button in the middle of a video that wasn't played yet, in points.
const BIG_BUTTON: f32 = 32.0;

/// A video that is played or paused.
pub struct Video {
    path: PathBuf,
    /// Or why it can't be read.
    player: Result<Player<egui::ColorImage>, String>,
    /// What it shows, once there is something.
    picture: Option<egui::TextureHandle>,
    /// It was played before, so everyone knows that it is a video.
    played: bool,
    /// While its timeline is dragged: whether it played before.
    dragged: Option<bool>,
    /// The volume while its slider is dragged, as the settings are saved
    /// when they change.
    volume: Option<u8>,
}

impl std::fmt::Debug for Video {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Video")
            .field("player", &self.player)
            .finish_non_exhaustive()
    }
}

/// What the keys ask of a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    PlayOrPause,
    Back,
    Forward,
    Mute,
}

impl Key {
    /// Those that were pressed.
    pub fn pressed(ui: &egui::Ui) -> Vec<Self> {
        let mut pressed = Vec::new();
        ui.input_mut(|i| {
            for (key, does) in [
                (egui::Key::Space, Self::PlayOrPause),
                (egui::Key::ArrowLeft, Self::Back),
                (egui::Key::ArrowRight, Self::Forward),
                (egui::Key::M, Self::Mute),
            ] {
                if i.consume_key(egui::Modifiers::NONE, key) {
                    pressed.push(does);
                }
            }
        });
        pressed
    }
}

fn to_color(picture: &RgbaImage) -> egui::ColorImage {
    let size = [picture.width() as usize, picture.height() as usize];
    // `Color32` is premultiplied RGBA too, and nothing is see-through here.
    egui::ColorImage::new(size, bytemuck::cast_slice(picture.as_raw()).to_vec())
}

impl Video {
    pub fn open(ctx: &egui::Context, path: PathBuf) -> Self {
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let player = Player::open(&path, to_color, wake).map_err(|e| e.to_string());
        Self {
            path,
            player,
            picture: None,
            played: false,
            dragged: None,
            volume: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn play(&mut self) {
        if let Ok(player) = &mut self.player {
            player.play();
            self.played = true;
        }
    }

    pub fn pause(&mut self) {
        self.dragged = None;
        if let Ok(player) = &mut self.player {
            player.pause();
        }
    }

    /// Closes its file, so that it can be deleted or moved.
    pub fn close(self) {
        if let Ok(player) = self.player {
            player.close();
        }
    }

    /// Why it can't be played here.
    pub fn error(&self) -> Option<&str> {
        match &self.player {
            Ok(player) => player.error(),
            Err(error) => Some(error),
        }
    }

    /// Does what the keys ask for.
    pub fn press(&mut self, keys: &[Key], options: &mut PlaybackOptions) {
        for key in keys {
            let Ok(player) = &mut self.player else {
                return;
            };
            let at = player.position();
            match key {
                Key::PlayOrPause if player.is_playing() => player.pause(),
                Key::PlayOrPause => self.play(),
                Key::Back => player.seek(at.saturating_sub(STEP)),
                Key::Forward => player.seek(at + STEP),
                Key::Mute => options.muted = !options.muted,
            }
        }
    }

    /// Draws the video with its controls, filling `ui`. Until there is a
    /// picture, `preview` draws something in its place. Returns whether to
    /// open it in another player instead.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        zoom: &mut Zoom,
        zoom_by: Option<f32>,
        options: &mut PlaybackOptions,
        preview: impl FnOnce(&mut egui::Ui, &mut Zoom),
    ) -> bool {
        if let Some(error) = self.error() {
            return cannot_play(ui, error);
        }
        let Ok(player) = &mut self.player else {
            return false;
        };
        let volume = self.volume.unwrap_or(options.volume);
        player.set_volume(PlaybackOptions { volume, ..*options }.loudness());
        if let Some(picture) = player.update() {
            let linear = egui::TextureOptions::LINEAR;
            match &mut self.picture {
                Some(texture) => texture.set(picture, linear),
                None => self.picture = Some(ui.ctx().load_texture("video", picture, linear)),
            }
        }
        egui::Panel::bottom("video-controls")
            .resizable(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| self.controls(ui, options));
            });
        if self.picture.is_some() {
            self.picture(ui, zoom, zoom_by);
        } else {
            preview(ui, zoom);
        }
        if let Ok(player) = &self.player
            && let Some(wait) = player.wait()
        {
            ui.ctx().request_repaint_after(wait);
        }
        false
    }

    /// What it shows now. A click plays or pauses it.
    fn picture(&mut self, ui: &mut egui::Ui, zoom: &mut Zoom, zoom_by: Option<f32>) {
        let (Ok(player), Some(picture)) = (&mut self.player, &self.picture) else {
            return;
        };
        // Not focusable, so the keys keep working after a click.
        let (rect, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::CLICK | egui::Sense::DRAG);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::canvas(ui.visuals()));
        if rect.width() < 1.0 || rect.height() < 1.0 {
            return;
        }
        let info = player.info();
        #[allow(clippy::cast_precision_loss)]
        let size = egui::vec2(info.width as f32, info.height as f32);
        let moves = Moves {
            hover: response.hover_pos(),
            zoom_by,
            toggle_at: None,
            pan_by: response.drag_delta(),
        };
        let view = zoom.update(ui, rect, size, &moves);
        if view.can_pan && response.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        painter.image(picture.id(), view.image, whole, egui::Color32::WHITE);
        if !self.played {
            big_button(&painter, rect.center(), response.hovered());
        }
        if response.clicked() {
            if player.is_playing() {
                player.pause();
            } else {
                self.play();
            }
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui, options: &mut PlaybackOptions) {
        let Ok(player) = &mut self.player else {
            return;
        };
        // What it goes back to once the timeline is let go of.
        let playing = self.dragged.unwrap_or(player.is_playing());
        let (image, name) = if playing {
            (Icon::Pause, "Pause")
        } else {
            (Icon::Play, "Play")
        };
        if button(ui, image, name, &format!("{name} (Space)")) {
            if playing {
                player.pause();
            } else {
                player.play();
                self.played = true;
            }
        }
        let (at, length) = (player.position(), player.info().duration);
        ui.label(time(at, length));
        // The volume goes to the right, and the timeline is between.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            self.volume(ui, options);
            if let Some(length) = length {
                self.timeline(ui, at, length);
            }
        });
    }

    fn timeline(&mut self, ui: &mut egui::Ui, at: Duration, length: Duration) {
        let Ok(player) = &mut self.player else {
            return;
        };
        let mut seconds = at.as_secs_f64();
        ui.spacing_mut().slider_width = ui.available_width();
        let slider = egui::Slider::new(&mut seconds, 0.0..=length.as_secs_f64())
            .show_value(false)
            .trailing_fill(true);
        let slider = ui.add(slider);
        slider.widget_info(|| egui::WidgetInfo::slider(true, seconds, "Position"));
        let held = slider.is_pointer_button_down_on();
        if held && self.dragged.is_none() {
            self.dragged = Some(player.is_playing());
            player.pause();
        }
        if slider.changed() {
            player.seek(Duration::try_from_secs_f64(seconds).unwrap_or_default());
        }
        if !held && let Some(played) = self.dragged.take() {
            // Or the arrow keys would go to it from now on.
            slider.surrender_focus();
            if played {
                player.play();
            }
        }
    }

    /// How loud it is, from right to left.
    fn volume(&mut self, ui: &mut egui::Ui, options: &mut PlaybackOptions) {
        let Ok(player) = &self.player else {
            return;
        };
        if !player.info().sound {
            ui.add_enabled(false, egui::Button::new(icon(Icon::VolumeOff)))
                .on_disabled_hover_text("This video has no sound");
            return;
        }
        let mut volume = self.volume.unwrap_or(options.volume).min(100);
        ui.spacing_mut().slider_width = VOLUME_WIDTH;
        let slider = egui::Slider::new(&mut volume, 0..=100)
            .show_value(false)
            .trailing_fill(true);
        let slider = ui.add(slider);
        slider.widget_info(|| egui::WidgetInfo::slider(true, f64::from(volume), "Volume"));
        // Also at the same value: whoever reaches for it wants to hear it.
        if slider.changed() || slider.is_pointer_button_down_on() {
            self.volume = Some(volume);
            options.muted = false;
        }
        if !slider.is_pointer_button_down_on()
            && let Some(volume) = self.volume.take()
        {
            options.volume = volume;
            slider.surrender_focus();
        }
        slider.on_hover_text(format!("Volume: {volume}%"));
        let (image, name) = if options.muted {
            (Icon::VolumeX, "Unmute")
        } else if volume < 50 {
            (Icon::Volume1, "Mute")
        } else {
            (Icon::Volume2, "Mute")
        };
        if button(ui, image, name, &format!("{name} (M)")) {
            options.muted = !options.muted;
        }
        if let Some(error) = player.sound_error() {
            ui.colored_label(ui.visuals().warn_fg_color, "No sound")
                .on_hover_text(format!("The sound can't be played: {error}."));
        }
    }
}

/// A button with an icon, which is called `name`; returns whether it was
/// clicked.
fn button(ui: &mut egui::Ui, image: Icon, name: &str, hint: &str) -> bool {
    let response = ui.button(icon(image));
    icons::name(&response, name);
    if response.clicked() {
        // Or the keys would go to the button from now on.
        response.surrender_focus();
    }
    response.on_hover_text(hint).clicked()
}

/// Shows that a click plays the video.
fn big_button(painter: &egui::Painter, center: egui::Pos2, hovered: bool) {
    let dark = if hovered { 200 } else { 150 };
    painter.circle(
        center,
        BIG_BUTTON,
        egui::Color32::from_black_alpha(dark),
        egui::Stroke::new(1.5, egui::Color32::from_white_alpha(180)),
    );
    painter.text(
        // Its middle looks too far left.
        center + egui::vec2(2.0, 0.0),
        egui::Align2::CENTER_CENTER,
        Icon::Play.unicode(),
        icons::font(BIG_BUTTON),
        egui::Color32::WHITE,
    );
}

/// Says why a video can't be played. Returns whether to open it in another
/// player.
fn cannot_play(ui: &mut egui::Ui, error: &str) -> bool {
    ui.add_space(8.0);
    ui.colored_label(
        ui.visuals().error_fg_color,
        format!("This video can't be played here: {error}."),
    );
    ui.add_space(4.0);
    ui.button((
        icon(Icon::ExternalLink),
        crate::library_actions::PLAY_ELSEWHERE,
    ))
    .clicked()
}

/// Where it is and how long it is, such as `0:07 / 0:12`.
fn time(at: Duration, length: Option<Duration>) -> String {
    // The length is rounded up, so that no video has none.
    let whole = |d: Duration| library_grid::length(Duration::from_secs(d.as_secs()));
    match length {
        Some(length) if at >= length => {
            let length = library_grid::length(length);
            format!("{length} / {length}")
        }
        Some(length) => format!("{} / {}", whole(at), library_grid::length(length)),
        None => whole(at),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_reach_the_length() {
        let ms = Duration::from_millis;
        assert_eq!(time(ms(0), Some(ms(2500))), "0:00 / 0:03");
        assert_eq!(time(ms(1999), Some(ms(2500))), "0:01 / 0:03");
        assert_eq!(time(ms(2500), Some(ms(2500))), "0:03 / 0:03");
        assert_eq!(time(ms(61_000), None), "1:01");
    }
}
