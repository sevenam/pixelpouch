//! PixelPouch desktop application entry point.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod autostart;
mod clipboard;
mod editor_canvas;
mod editor_page;
mod events;
mod hotkeys;
mod instance;
mod library_actions;
mod library_grid;
mod library_labels;
mod library_location;
mod library_search;
mod library_upkeep;
mod library_viewer;
mod portal_shortcuts;
mod region_overlay;
mod settings_ui;
mod share;
mod text_reader;
mod thumbnails;
mod tray;
mod zoom;

use anyhow::Context as _;
use tracing_subscriber::EnvFilter;

use crate::app::{CaptureKind, Startup};
use crate::events::Request;

const USAGE: &str = "\
Usage: pixelpouch [--hidden | --capture region|window|fullscreen]

  --hidden     start in the tray without opening the window
  --capture    take a capture; if PixelPouch is already running, it takes it
  --capture-region, --capture-window, --capture-fullscreen
               the same as --capture region, window or fullscreen, for
               binding to a desktop keyboard shortcut (e.g. on Wayland)

With no options the window opens, or the running PixelPouch comes to the front.";

/// What the command line asked for.
#[derive(Debug, PartialEq, Eq)]
enum Args {
    Run {
        hidden: bool,
        capture: Option<CaptureKind>,
    },
    Help,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut hidden = false;
    let mut capture = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Args::Help),
            autostart::HIDDEN_FLAG => hidden = true,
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
    Ok(Args::Run { hidden, capture })
}

fn main() -> anyhow::Result<()> {
    init_logging();
    let (hidden, capture) = match parse_args(std::env::args().skip(1)) {
        Ok(Args::Run { hidden, capture }) => (hidden, capture),
        Ok(Args::Help) => {
            println!("{USAGE}");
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
    tracing::info!(version = pixelpouch_core::VERSION, "starting");

    let store = match pixelpouch_core::settings::SettingsStore::platform() {
        Ok(store) => Some(store),
        Err(e) => {
            tracing::warn!(error = %e, "settings will not be persisted");
            None
        }
    };

    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(pixelpouch_core::APP_NAME)
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([480.0, 320.0])
            // Login launches and captures start in the tray.
            .with_visible(!hidden && capture.is_none()),
        wgpu_options: wgpu_options(),
        ..Default::default()
    };

    eframe::run_native(
        pixelpouch_core::APP_NAME,
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::PixelPouchApp::new(
                &cc.egui_ctx,
                store,
                Startup {
                    instance: primary,
                    hidden: hidden || capture.is_some(),
                    capture,
                },
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
    .context("failed to run the application window")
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

/// Logs to stderr; level is controlled by `RUST_LOG` (default `info`).
fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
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
                capture: Some(CaptureKind::FullScreen)
            })
        );
    }

    #[test]
    fn capture_shortcut_flags_are_understood() {
        for (flag, kind) in [
            ("--capture-region", CaptureKind::Region),
            ("--capture-window", CaptureKind::Window),
            ("--capture-fullscreen", CaptureKind::FullScreen),
        ] {
            assert_eq!(
                parse(&[flag]),
                Ok(Args::Run {
                    hidden: false,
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
}
