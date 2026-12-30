//! `pixelpouch-cli`: screenshots and videos from the terminal.
//!
//! It captures by itself, so the app doesn't have to be running, and saves
//! into the same library. Only what was asked for goes to stdout; everything
//! else goes to stderr.

mod args;
mod clipboard;
mod programs;
mod record;
mod screen;
mod select;

use std::io::{self, IsTerminal as _, Write as _};
use std::path::Path;
use std::process::ExitCode;
use std::time::SystemTime;

use anyhow::Context as _;
use clap::error::ErrorKind;
use clap::{CommandFactory as _, Parser as _};
use pixelpouch_capture::{Capture, CaptureOptions, CapturedWindow, MonitorInfo, Rect};
use pixelpouch_core::instance;
use pixelpouch_core::selection::{Request, Select};
use pixelpouch_core::settings::{self, ImageFormat, Settings, SettingsStore};
use pixelpouch_library::{CaptureMode, Library, NewCapture, layout};
use serde::Serialize;
use tracing_subscriber::EnvFilter;

use crate::args::{Cli, Command, Options};
use crate::screen::Target;

/// The user cancelled, such as while selecting.
const CANCELLED: u8 = 3;

fn main() -> ExitCode {
    // On some Wayland desktops, that one has hundreds of errors that aren't.
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("error,libwayshot_xcap=off"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();
    #[cfg(target_os = "linux")]
    if let Some(result) = clipboard::hold_if_asked() {
        return if result.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("pixelpouch-cli: {}", message(&e));
            ExitCode::FAILURE
        }
    }
}

/// An error and its causes, without those the error before them quotes.
fn message(error: &anyhow::Error) -> String {
    let mut text = String::new();
    for cause in error.chain().map(ToString::to_string) {
        if text.is_empty() {
            text = cause;
        } else if !text.contains(cause.trim_end()) {
            text = format!("{text}: {cause}");
        }
    }
    text.trim_end().to_owned()
}

fn run(command: Command) -> anyhow::Result<ExitCode> {
    match command {
        Command::Full { monitor, options } => {
            let target = match monitor {
                Some(wanted) => {
                    Target::Monitor(screen::find_monitor(screen::monitors()?, &wanted)?)
                }
                None => Target::Desktop,
            };
            take(&target, CaptureMode::FullScreen, &options)?;
        }
        Command::Region {
            rect: Some(rect),
            options,
        } => take(&Target::Area(rect.0), CaptureMode::Region, &options)?,
        Command::Region {
            rect: None,
            options,
        } => return take_by_hand(Select::Region, &options),
        Command::Window {
            select: true,
            options,
            ..
        } => return take_by_hand(Select::Window, &options),
        Command::Window {
            window, options, ..
        } => {
            screen::check_permission()?;
            // A wrong one shows before the wait, but the active one is that
            // after it.
            if let Some(wanted) = &window {
                screen::find_window(screen::windows()?, wanted)?;
            }
            take(&Target::Window(window), CaptureMode::Window, &options)?;
        }
        Command::Record(what) => return record::run(what),
        Command::Windows { json } => {
            // Without it, macOS leaves out the titles.
            screen::check_permission()?;
            list_windows(json)?;
        }
        Command::Monitors { json } => list_monitors(&screen::monitors()?, json)?,
        Command::Completions { shell } => {
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "pixelpouch-cli", &mut script);
            print(&script)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Where a capture went, as `--json` prints it.
#[derive(Debug, Serialize)]
struct Report<'a> {
    path: &'a Path,
    /// In the library, if it went there.
    id: Option<i64>,
    mode: &'static str,
    /// In pixels.
    width: u32,
    height: u32,
    /// The part of the desktop it shows.
    bounds: Bounds,
    /// The monitor asked for.
    monitor: Option<&'a str>,
    app: Option<&'a str>,
    title: Option<&'a str>,
    captured_at: String,
}

#[derive(Debug, Serialize)]
struct Bounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl From<Rect> for Bounds {
    fn from(r: Rect) -> Self {
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    }
}

fn take(target: &Target, mode: CaptureMode, options: &Options) -> anyhow::Result<()> {
    check_output(options);
    screen::check_cursor(options.cursor.include())?;
    screen::check_permission()?;
    // Before the wait, so mistakes show at once.
    let destination = Destination::new(options)?;
    let capture_options = CaptureOptions {
        include_cursor: (options.cursor.include())
            .unwrap_or_else(|| capture_settings().include_cursor),
    };

    std::thread::sleep(options.delay);
    let captured_at = SystemTime::now();
    let capture = screen::capture(target, capture_options)?;
    let monitor = match target {
        Target::Monitor(m) => Some(m.name.as_str()),
        _ => None,
    };
    deliver(capture, captured_at, mode, monitor, &destination, options)
}

/// Has the user select something in the app's overlay.
fn take_by_hand(what: Select, options: &Options) -> anyhow::Result<ExitCode> {
    check_output(options);
    screen::check_cursor(options.cursor.include())?;
    let destination = Destination::new(options)?;
    // Before the wait too, as it can take a moment.
    select::start_app()?;

    std::thread::sleep(options.delay);
    let request = Request {
        what,
        cursor: options.cursor.include(),
        to_record: false,
    };
    let Some(selection) = select::select(request)? else {
        eprintln!("pixelpouch-cli: cancelled");
        return Ok(ExitCode::from(CANCELLED));
    };
    let (capture, captured_at) = (selection.capture, selection.captured_at);
    // Selecting a window can also give an area.
    let mode = if capture.window.is_some() {
        CaptureMode::Window
    } else {
        CaptureMode::Region
    };
    deliver(capture, captured_at, mode, None, &destination, options)?;
    Ok(ExitCode::SUCCESS)
}

/// Ends the program if what is to go to stdout can't.
fn check_output(options: &Options) {
    if options.to_stdout() {
        if options.json {
            wrong_usage("--json can't be used with --output -, as both print to stdout");
        }
        if io::stdout().is_terminal() {
            wrong_usage("not printing an image to the terminal; pipe it into a file or program");
        }
    }
}

/// Puts a capture where it should go, prints where that is, and copies it if
/// that was asked for.
fn deliver(
    capture: Capture,
    captured_at: SystemTime,
    mode: CaptureMode,
    monitor: Option<&str>,
    destination: &Destination,
    options: &Options,
) -> anyhow::Result<()> {
    let Capture {
        image,
        bounds,
        window,
    } = capture;
    let (source_app, window_title) = window.map_or((None, None), |w: CapturedWindow| {
        let non_empty = |s: String| (!s.is_empty()).then_some(s);
        (non_empty(w.app_name), non_empty(w.title))
    });
    let capture = NewCapture {
        image,
        captured_at,
        mode,
        source_app,
        window_title,
    };
    put(&capture, bounds, monitor, destination, options.json)?;
    // Last, so it is safe if this fails.
    if options.clipboard {
        clipboard::copy(&capture.image).context("could not copy it to the clipboard")?;
    }
    Ok(())
}

fn put(
    capture: &NewCapture,
    bounds: Rect,
    monitor: Option<&str>,
    destination: &Destination,
    json: bool,
) -> anyhow::Result<()> {
    let (path, id) = match destination {
        Destination::Stdout(format) => return print(&layout::encode(&capture.image, *format)?),
        Destination::File(path, format) => {
            std::fs::write(path, layout::encode(&capture.image, *format)?)
                .with_context(|| format!("could not write {}", path.display()))?;
            (std::path::absolute(path)?, None)
        }
        Destination::Library(library, format) => {
            let (path, id) = save(library, capture, *format)?;
            (path, Some(id))
        }
    };
    if !json {
        return print(format!("{}\n", path.display()).as_bytes());
    }
    print_json(&Report {
        path: &path,
        id,
        mode: capture.mode.as_str(),
        width: capture.image.width(),
        height: capture.image.height(),
        bounds: bounds.into(),
        monitor,
        app: capture.source_app.as_deref(),
        title: capture.window_title.as_deref(),
        captured_at: jiff::Timestamp::try_from(capture.captured_at)?.to_string(),
    })
}

/// Where a capture goes.
#[derive(Debug)]
enum Destination<'a> {
    Stdout(ImageFormat),
    File(&'a Path, ImageFormat),
    Library(Box<Library>, ImageFormat),
}

impl<'a> Destination<'a> {
    fn new(options: &'a Options) -> anyhow::Result<Self> {
        let format = options.format.map(ImageFormat::from);
        Ok(match &options.output {
            Some(_) if options.to_stdout() => Self::Stdout(format.unwrap_or_default()),
            Some(path) => {
                let format = format.or_else(|| format_of(path)).unwrap_or_default();
                Self::File(path, format)
            }
            None => {
                let settings = load_settings()?;
                let library = open_library(&settings)?;
                Self::Library(Box::new(library), format.unwrap_or(settings.image_format))
            }
        })
    }
}

/// The format a file's name asks for.
fn format_of(path: &Path) -> Option<ImageFormat> {
    match path.extension()?.to_str()?.to_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

fn load_settings() -> anyhow::Result<Settings> {
    SettingsStore::platform()?
        .load()
        .context("could not read PixelPouch's settings")
}

/// The settings for what isn't said. Only the library needs settings that can
/// be read.
fn capture_settings() -> settings::CaptureOptions {
    load_settings()
        .inspect_err(|e| tracing::warn!("{e:#}"))
        .unwrap_or_default()
        .capture
}

/// Opens the library the settings name. Like the app, it doesn't make a new
/// one where one was before: its drive may not be connected.
fn open_library(settings: &Settings) -> anyhow::Result<Library> {
    let root = &settings.library_dir;
    if settings.last_library.as_ref() == Some(root) {
        Library::open_existing(root)
    } else {
        Library::open(root)
    }
    .context("could not open the library")
}

fn save(
    library: &Library,
    capture: &NewCapture,
    format: ImageFormat,
) -> anyhow::Result<(std::path::PathBuf, i64)> {
    let saved = library
        .save(capture, format)
        .context("could not save to the library")?;
    tell_app(saved.id);
    Ok((library.file_path(&saved.record), saved.id))
}

/// Has PixelPouch show what was added to the library, if it is running.
fn tell_app(id: i64) {
    let told =
        instance::socket_name().and_then(|name| instance::send(&name, &instance::saved_line(id)));
    if let Err(e) = told {
        tracing::debug!(error = %e, "no running PixelPouch to tell");
    }
}

#[derive(Debug, Serialize)]
struct Monitor<'a> {
    number: usize,
    name: &'a str,
    primary: bool,
    scale: f32,
    bounds: Bounds,
    /// In pixels.
    width: u32,
    height: u32,
}

fn list_monitors(monitors: &[MonitorInfo], json: bool) -> anyhow::Result<()> {
    let list: Vec<Monitor> = monitors
        .iter()
        .zip(1..)
        .map(|(m, number)| Monitor {
            number,
            name: &m.name,
            primary: m.is_primary,
            scale: m.scale_factor,
            bounds: m.bounds.into(),
            width: m.pixel_size.width,
            height: m.pixel_size.height,
        })
        .collect();
    if json {
        return print_json(&list);
    }
    let mut text = String::new();
    for m in &list {
        use std::fmt::Write as _;
        let Bounds {
            x,
            y,
            width,
            height,
        } = m.bounds;
        let primary = if m.primary { "  (primary)" } else { "" };
        writeln!(
            text,
            "{}  {}  {x},{y},{width},{height}{primary}",
            m.number, m.name
        )?;
    }
    print(text.as_bytes())
}

#[derive(Debug, Serialize)]
struct Window<'a> {
    number: u32,
    app: &'a str,
    title: &'a str,
    active: bool,
    minimized: bool,
    bounds: Bounds,
}

fn list_windows(json: bool) -> anyhow::Result<()> {
    let windows = screen::windows()?;
    let active = screen::active_window()?;
    let list: Vec<Window> = windows
        .iter()
        .map(|w| Window {
            number: w.id.0,
            app: &w.app_name,
            title: &w.title,
            active: Some(w.id) == active,
            minimized: w.is_minimized,
            bounds: w.bounds.into(),
        })
        .collect();
    if json {
        return print_json(&list);
    }
    let mut text = String::new();
    for w in &list {
        use std::fmt::Write as _;
        let state = match (w.active, w.minimized) {
            (true, _) => "  (active)",
            (_, true) => "  (minimized)",
            _ => "",
        };
        writeln!(text, "{}  {}  {}{state}", w.number, w.app, w.title)?;
    }
    print(text.as_bytes())
}

fn print_json(value: &impl Serialize) -> anyhow::Result<()> {
    let mut text = serde_json::to_vec_pretty(value)?;
    text.push(b'\n');
    print(&text)
}

/// Unlike `print!`, doesn't panic when the reader of a pipe is gone.
fn print(bytes: &[u8]) -> anyhow::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(bytes)
        .and_then(|()| out.flush())
        .context("could not write to stdout")
}

/// Ends the program like clap does for wrong arguments.
fn wrong_usage(message: &str) -> ! {
    Cli::command()
        .error(ErrorKind::ArgumentConflict, message)
        .exit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_give_the_format() {
        for (name, format) in [
            ("a.png", Some(ImageFormat::Png)),
            ("a.JPEG", Some(ImageFormat::Jpeg)),
            ("dir.png/a.jpg", Some(ImageFormat::Jpeg)),
            ("a.webp", Some(ImageFormat::Webp)),
            ("a.bmp", None),
            ("a", None),
        ] {
            assert_eq!(format_of(Path::new(name)), format, "{name}");
        }
    }

    #[test]
    fn messages_do_not_repeat_causes() {
        let inner = std::io::Error::other("disk on fire");
        let error = anyhow::Error::from(pixelpouch_core::Error::from(inner)).context("no luck");
        assert_eq!(message(&error), "no luck: I/O error: disk on fire");
    }

    #[test]
    fn a_library_that_went_away_is_not_made_anew() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().join("library");
        let mut settings = Settings {
            library_dir: root.clone(),
            last_library: Some(root.clone()),
            ..Settings::default()
        };
        assert!(open_library(&settings).is_err());
        assert!(!root.exists());
        settings.last_library = None;
        assert!(open_library(&settings).is_ok());
    }
}
