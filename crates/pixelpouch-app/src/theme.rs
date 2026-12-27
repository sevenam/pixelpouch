//! The light and dark themes.

use eframe::egui::{self, Color32};
use pixelpouch_core::settings::Theme;

/// Sets the colours of both themes; [`apply`] picks one. The dark one is
/// egui's own.
pub fn install(ctx: &egui::Context) {
    ctx.set_visuals_of(egui::Theme::Light, light());
}

/// egui's light theme, with darker text where that is hard to read on a
/// light background, and cells that stand out from it.
fn light() -> egui::Visuals {
    egui::Visuals {
        faint_bg_color: Color32::from_gray(236),
        weak_text_color: Some(Color32::from_gray(100)),
        hyperlink_color: Color32::from_rgb(0x0b, 0x62, 0xb8),
        warn_fg_color: Color32::from_rgb(0x9a, 0x4a, 0x00),
        error_fg_color: Color32::from_rgb(0xc0, 0x20, 0x20),
        ..egui::Visuals::light()
    }
}

/// What is around a screenshot in the editor. Not white in the light theme,
/// or the edges of white screenshots couldn't be seen.
pub fn canvas(visuals: &egui::Visuals) -> Color32 {
    if visuals.dark_mode {
        visuals.extreme_bg_color
    } else {
        Color32::from_gray(218)
    }
}

/// Shows the windows in this theme from now on, title bars included.
pub fn apply(ctx: &egui::Context, theme: Theme) {
    ctx.set_theme(match theme {
        Theme::System => egui::ThemePreference::System,
        Theme::Light => egui::ThemePreference::Light,
        Theme::Dark => egui::ThemePreference::Dark,
    });
    ctx.request_repaint();
}

/// On Windows, winit gives the title bar the theme of the system when that
/// changes, even if another one was chosen here. This puts it back.
pub fn keep_title_bar(ctx: &egui::Context) {
    let id = egui::Id::unique("system-theme");
    let system = ctx.system_theme();
    let before = ctx.data_mut(|data| {
        let before = data.get_temp::<Option<egui::Theme>>(id);
        data.insert_temp(id, system);
        before
    });
    if before.is_none_or(|before| before == system) {
        return;
    }
    let chosen = match ctx.options(|options| options.theme_preference) {
        egui::ThemePreference::System => return,
        egui::ThemePreference::Light => egui::SystemTheme::Light,
        egui::ThemePreference::Dark => egui::SystemTheme::Dark,
    };
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(chosen));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast between two opaque colours, as WCAG defines it.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let luminance = |c: Color32| {
            let c = egui::Rgba::from(c);
            0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
        };
        let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
        a.max(b) / a.min(b)
    }

    #[test]
    fn text_is_readable_in_the_light_theme() {
        let light = light();
        for text in [
            light.text_color(),
            light.weak_text_color(),
            light.hyperlink_color,
            light.warn_fg_color,
            light.error_fg_color,
        ] {
            for background in [light.panel_fill, light.window_fill, light.faint_bg_color] {
                let contrast = contrast(text, background);
                assert!(contrast >= 4.5, "{text:?} on {background:?}: {contrast}");
            }
        }
    }

    #[test]
    fn a_chosen_theme_wins_over_the_system() {
        let ctx = egui::Context::default();
        install(&ctx);
        let dark = |theme, system| {
            apply(&ctx, theme);
            let input = egui::RawInput {
                system_theme: system,
                ..egui::RawInput::default()
            };
            let mut dark = false;
            let mut output = ctx.run_ui(input, |ui| dark = ui.visuals().dark_mode);
            output.textures_delta.clear();
            dark
        };
        let (on_light, on_dark) = (Some(egui::Theme::Light), Some(egui::Theme::Dark));
        assert!(!dark(Theme::System, on_light));
        assert!(dark(Theme::System, on_dark));
        assert!(!dark(Theme::Light, on_dark));
        assert!(dark(Theme::Dark, on_light));
        assert!(dark(Theme::System, None));
    }
}
