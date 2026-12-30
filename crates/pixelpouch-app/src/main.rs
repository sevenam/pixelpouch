//! PixelPouch desktop application entry point.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod autostart;
mod countdown;
mod editor_canvas;
mod editor_details;
mod editor_note;
mod editor_page;
mod editor_recent;
mod editor_video;
mod events;
#[cfg(target_os = "linux")]
mod frames;
mod gif_export;
mod hotkeys;
mod icons;
mod image_loader;
mod instance;
mod last_region;
mod library_actions;
mod library_grid;
mod library_labels;
mod library_location;
mod library_search;
mod library_upkeep;
mod logging;
mod logo;
#[cfg(target_os = "macos")]
mod macos;
mod portal_shortcuts;
mod recording;
mod region_overlay;
mod screen_access;
mod settings_ui;
mod share;
mod text_reader;
mod theme;
mod thumbnails;
mod top_bar;
mod tray;
mod updates;
mod video_part;
mod video_trim;
mod window_order;
mod window_size;
mod zoom;

use anyhow::Context as _;
use pixelpouch_core::selection::START_FLAG;
use pixelpouch_core::settings::{Settings, SettingsStore};

use crate::app::{CaptureKind, Startup};
use crate::events::Request;

const USAGE: &str = "\
Usage: pixelpouch [--hidden | --capture KIND | --quit | --version]

  --hidden     start in the tray without opening the window
  --capture    take a capture of this kind: region, window, fullscreen or
               last-region (the same area as the last region again); if
               PixelPouch is already running, it takes it. On Windows also
               record-region, record-window or record-fullscreen, which
               record a video; the next one of these stops that
  --capture-region, --capture-window, --capture-fullscreen,
  --capture-last-region
               the same, as one flag, for binding to a desktop keyboard
               shortcut (e.g. on Wayland)
  --quit       quit the running PixelPouch, and wait until it has
  --version    print the version

With no options the window opens, or the running PixelPouch comes to the front.";

/// What the command line asked for.
#[derive(Debug, PartialEq, Eq)]
enum Args {
    Run {
        hidden: bool,
        for_selection: bool,
        capture: Option<CaptureKind>,
    },
    /// Quit the running instance. The Windows uninstaller also has the login
    /// item removed, which the installer doesn't know about.
    Quit {
        forget_login: bool,
    },
    /// Tell whether the screen may be captured.
    CheckScreenAccess,
    Version,
    Help,
}

/// Not in the usage text: only the uninstaller needs it.
const FORGET_LOGIN_FLAG: &str = "--quit-and-forget-login";

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut hidden = false;
    let mut for_selection = false;
    let mut capture = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Args::Help),
            "-V" | "--version" => return Ok(Args::Version),
            "--quit" => {
                return Ok(Args::Quit {
                    forget_login: false,
                });
            }
            screen_access::CHECK_FLAG => return Ok(Args::CheckScreenAccess),
            FORGET_LOGIN_FLAG => return Ok(Args::Quit { forget_login: true }),
            autostart::HIDDEN_FLAG => hidden = true,
            // Not in the usage text: only the CLI needs it.
            START_FLAG => {
                hidden = true;
                for_selection = true;
            }
            "--capture" => {
                let kind = args.next().ok_or("--capture needs a kind")?;
                capture = Some(
                    CaptureKind::from_name(&kind)
                        .ok_or_else(|| format!("unknown capture kind {kind:?}"))?,
                );
            }
            other => {
                let kind = other
                    .strip_prefix("--capture-")
                    .and_then(CaptureKind::from_name)
                    .ok_or_else(|| format!("unknown option {other:?}"))?;
                capture = Some(kind);
            }
        }
    }
    Ok(Args::Run {
        hidden,
        for_selection,
        capture,
    })
}

fn main() -> anyhow::Result<()> {
    logging::init();
    let (hidden, for_selection, capture) = match parse_args(std::env::args().skip(1)) {
        Ok(Args::Run {
            hidden,
            for_selection,
            capture,
        }) => (hidden, for_selection, capture),
        Ok(Args::Help) => {
            println!("{USAGE}");
            return Ok(());
        }
        Ok(Args::CheckScreenAccess) => {
            std::process::exit(i32::from(!pixelpouch_capture::permission::granted()));
        }
        Ok(Args::Version) => {
            println!("{} {}", pixelpouch_core::APP_NAME, pixelpouch_core::VERSION);
            return Ok(());
        }
        Ok(Args::Quit { forget_login }) => {
            // The instance that is quitting has to be gone first, or it could
            // put the login item back.
            let gone = instance::quit_running();
            if forget_login && let Err(e) = autostart::set(false) {
                tracing::warn!(error = %e, "could not remove the login item");
            }
            anyhow::ensure!(gone, "the running PixelPouch did not quit");
            return Ok(());
        }
        Err(e) => {
            eprintln!("pixelpouch: {e}\n\n{USAGE}");
            std::process::exit(2);
        }
    };

    // A login launch finding PixelPouch already running has nothing to ask.
    let request = match capture {
        Some(kind) => Some(Request::Capture(kind)),
        None if hidden => None,
        None => Some(Request::Show),
    };
    let primary = match instance::claim(request) {
        Some(instance::Claim::Forwarded) => {
            tracing::info!("PixelPouch is already running; handed over to it");
            return Ok(());
        }
        Some(instance::Claim::Primary(primary)) => Some(primary),
        None => None,
    };
    logging::start_file();
    tracing::info!(
        version = pixelpouch_core::VERSION,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        "starting"
    );

    let store = match SettingsStore::platform() {
        Ok(store) => Some(store),
        Err(e) => {
            tracing::warn!(error = %e, "settings will not be persisted");
            None
        }
    };
    let settings = store
        .as_ref()
        .map_or_else(Settings::default, SettingsStore::load_or_default);

    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(pixelpouch_core::APP_NAME)
            .with_app_id(pixelpouch_core::APP_ID)
            .with_icon(window_icon())
            .with_inner_size(window_size::inner_size(settings.window))
            .with_min_inner_size(window_size::MIN)
            .with_maximized(settings.window.maximized)
            // Login launches and captures start in the tray.
            .with_visible(!hidden && capture.is_none()),
        wgpu_options: wgpu_options(),
        ..Default::default()
    };

    #[cfg(target_os = "macos")]
    macos::keep_windows_apart();

    let result = run_native(
        pixelpouch_core::APP_NAME,
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::PixelPouchApp::new(
                cc,
                store,
                settings,
                Startup {
                    instance: primary,
                    hidden: hidden || capture.is_some(),
                    for_selection,
                    capture,
                },
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
    .context("failed to run the application window");
    // Without this line in the log, it crashed or was ended from outside.
    match &result {
        Ok(()) => tracing::info!("ended"),
        Err(e) => tracing::error!("{e:#}"),
    }
    result
}

/// Runs the app in its window until it quits.
fn run_native(
    name: &str,
    options: eframe::NativeOptions,
    create: eframe::AppCreator<'_>,
) -> eframe::Result {
    #[cfg(target_os = "linux")]
    if pixelpouch_capture::DisplayServer::current().is_wayland() {
        return frames::run(name, options, create);
    }
    eframe::run_native(name, options, create)
}

/// The icon of the window and the taskbar.
fn window_icon() -> eframe::egui::IconData {
    // On macOS that would replace the icon of the app bundle, which has the
    // margins macOS icons should have. An empty one leaves it alone.
    if cfg!(target_os = "macos") {
        return eframe::egui::IconData::default();
    }
    eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon/icon-256.png"))
        .unwrap_or_default()
}

/// wgpu configuration with a single default backend per platform.
///
/// Probing every backend (Vulkan, DX12, GL) at startup costs ~100 ms on Windows, so we pick
/// one up front. `WGPU_BACKEND` (e.g. `vulkan`, `dx12`, `gl`) still overrides the choice.
fn wgpu_options() -> eframe::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew};
    use eframe::wgpu::Backends;

    let preferred = if cfg!(windows) {
        Backends::DX12
    } else {
        Backends::PRIMARY | Backends::GL
    };

    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = Backends::from_env().unwrap_or(preferred);

    eframe::WgpuConfiguration {
        wgpu_setup: WgpuSetup::CreateNew(setup),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(ToString::to_string))
    }

    #[test]
    fn no_arguments_opens_the_window() {
        assert_eq!(
            parse(&[]),
            Ok(Args::Run {
                hidden: false,
                for_selection: false,
                capture: None
            })
        );
    }

    #[test]
    fn capture_and_hidden_are_understood() {
        assert_eq!(
            parse(&["--hidden", "--capture", "fullscreen"]),
            Ok(Args::Run {
                hidden: true,
                for_selection: false,
                capture: Some(CaptureKind::FullScreen)
            })
        );
    }

    #[test]
    fn starting_for_a_selection_opens_no_window() {
        assert_eq!(
            parse(&[START_FLAG]),
            Ok(Args::Run {
                hidden: true,
                for_selection: true,
                capture: None
            })
        );
    }

    #[test]
    fn capture_shortcut_flags_are_understood() {
        for (flag, kind) in [
            ("--capture-region", CaptureKind::Region),
            ("--capture-window", CaptureKind::Window),
            ("--capture-fullscreen", CaptureKind::FullScreen),
            ("--capture-last-region", CaptureKind::LastRegion),
        ] {
            assert_eq!(
                parse(&[flag]),
                Ok(Args::Run {
                    hidden: false,
                    for_selection: false,
                    capture: Some(kind)
                })
            );
        }
        assert!(parse(&["--capture-everything"]).is_err());
    }

    #[test]
    fn bad_arguments_are_errors() {
        assert!(parse(&["--capture"]).is_err());
        assert!(parse(&["--capture", "everything"]).is_err());
        assert!(parse(&["--frobnicate"]).is_err());
        assert_eq!(parse(&["--help"]), Ok(Args::Help));
    }

    #[test]
    fn quit_and_version_are_understood() {
        assert_eq!(parse(&["--version"]), Ok(Args::Version));
        assert_eq!(
            parse(&[screen_access::CHECK_FLAG]),
            Ok(Args::CheckScreenAccess)
        );
        for (flag, forget_login) in [("--quit", false), (FORGET_LOGIN_FLAG, true)] {
            assert_eq!(parse(&[flag]), Ok(Args::Quit { forget_login }));
        }
    }
}
