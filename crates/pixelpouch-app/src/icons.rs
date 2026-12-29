//! The icons on buttons, from [Lucide](https://lucide.dev/icons).

use std::sync::Arc;

use eframe::egui::{self, FontFamily, RichText};
pub use lucide_icons::Icon;

/// The name of the icon font. It isn't a fallback for text, as other fonts
/// have glyphs of their own at the same private code points.
const FAMILY: &str = "icons";
/// How large icons are, in points; lines of text are a little smaller.
const SIZE: f32 = 16.0;

/// Adds the icon font. Drawing an icon without it panics.
pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let data = egui::FontData::from_static(lucide_icons::LUCIDE_FONT_BYTES);
    fonts.font_data.insert(FAMILY.to_owned(), Arc::new(data));
    fonts
        .families
        .insert(FontFamily::Name(FAMILY.into()), vec![FAMILY.to_owned()]);
    ctx.set_fonts(fonts);
}

/// The font for painting [`Icon::unicode`] this large.
pub fn font(size: f32) -> egui::FontId {
    egui::FontId::new(size, FontFamily::Name(FAMILY.into()))
}

/// An icon to put on a button, alone or as `(icon(…), "text")`.
pub fn icon(icon: Icon) -> RichText {
    RichText::new(icon.unicode())
        .family(FontFamily::Name(FAMILY.into()))
        .size(SIZE)
}

/// Tells screen readers what a button with only an icon is called.
pub fn name(response: &egui::Response, name: &str) {
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, response.enabled(), name));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_in_the_font() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut drawn = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let id = egui::FontId::new(SIZE, FontFamily::Name(FAMILY.into()));
            drawn = [Icon::MousePointer2, Icon::Undo2, Icon::Trash2]
                .map(|i| ui.fonts_mut(|f| f.has_glyph(&id, i.unicode())))
                .to_vec();
            let _ = ui.button((icon(Icon::Undo2), "Undo"));
        });
        // Nothing is painted; egui panics if textures are dropped unnoticed.
        output.textures_delta.clear();
        assert_eq!(drawn, [true; 3]);
    }
}
