//! The logo, in the About section and in the bar along the top.

use eframe::egui::{self, Color32};

/// The logo on its blue background.
static FULL: &[u8] = include_bytes!("../../../assets/logo.png");
/// The logo without a background, in white so it can be given any colour.
static SMALL: &[u8] = include_bytes!("../../../assets/logo-small.png");

/// The sizes in points, half those of the images so they are sharp on
/// high-density screens.
const FULL_SIZE: egui::Vec2 = egui::vec2(300.0, 120.0);
pub const SMALL_SIZE: egui::Vec2 = egui::vec2(124.0, 28.0);

/// Shows the logo on its background.
pub fn full(ui: &mut egui::Ui) {
    if let Some(logo) = texture(ui.ctx(), "logo", FULL) {
        ui.add(image(&logo, FULL_SIZE));
    }
}

/// Shows the logo in one colour that suits the theme, or the name of the app
/// if there is no logo to show.
pub fn small(ui: &mut egui::Ui) {
    if let Some(logo) = texture(ui.ctx(), "logo-small", SMALL) {
        ui.add(image(&logo, SMALL_SIZE).tint(small_color(ui.visuals())));
    } else {
        ui.heading(pixelpouch_core::APP_NAME);
    }
}

/// The colours of the logo itself: that of its background on a light bar,
/// that of its name on a dark one.
fn small_color(visuals: &egui::Visuals) -> Color32 {
    if visuals.dark_mode {
        Color32::from_rgb(0xf4, 0xe8, 0xd0)
    } else {
        Color32::from_rgb(0x24, 0x57, 0xa6)
    }
}

fn image(logo: &egui::TextureHandle, size: egui::Vec2) -> egui::Image<'static> {
    egui::Image::new(logo)
        .fit_to_exact_size(size)
        .alt_text(pixelpouch_core::APP_NAME)
}

/// The image as a texture. It is read the first time it is shown.
fn texture(ctx: &egui::Context, name: &str, png: &[u8]) -> Option<egui::TextureHandle> {
    let id = egui::Id::unique(name);
    if let Some(logo) = ctx.data(|data| data.get_temp::<Option<egui::TextureHandle>>(id)) {
        return logo;
    }
    let logo = decode(png)
        .map(|image| ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
        .inspect_err(|e| tracing::warn!(error = %e, "the logo can't be shown"))
        .ok();
    ctx.data_mut(|data| data.insert_temp(id, logo.clone()));
    logo
}

fn decode(png: &[u8]) -> Result<egui::ColorImage, String> {
    let logo = eframe::icon_data::from_png_bytes(png).map_err(|e| e.to_string())?;
    let size = [logo.width as usize, logo.height as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, &logo.rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logos_can_be_read() {
        assert_eq!(decode(FULL).expect("logo").size, [600, 240]);
        assert_eq!(decode(SMALL).expect("small logo").size, [248, 56]);
    }
}
