//! Selecting something by hand. The overlay for that belongs to the app, so
//! the running PixelPouch does it, and is started if there is none.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, bail};

use pixelpouch_capture::{Capture, CapturedWindow, Rect, RgbaImage};
use pixelpouch_core::instance;
use pixelpouch_core::selection::{self, Answer, START_FLAG, Select};

/// How long PixelPouch may take to start.
const START_TIME: Duration = Duration::from_secs(30);

/// Starts PixelPouch in the background if it isn't running.
pub fn start_app() -> anyhow::Result<()> {
    let name = instance::socket_name()?;
    let running = || instance::send(&name, instance::PING).is_ok();
    if running() {
        return Ok(());
    }
    launch().context("PixelPouch isn't running and could not be started")?;
    let started = Instant::now();
    while started.elapsed() < START_TIME {
        std::thread::sleep(Duration::from_millis(50));
        if running() {
            return Ok(());
        }
    }
    bail!("PixelPouch isn't running and did not start")
}

/// Has the user select something, and gives that and when the screen was as
/// it shows; `None` if they cancel.
pub fn select(what: Select) -> anyhow::Result<Option<(Capture, SystemTime)>> {
    let selected = match selection::select(&instance::socket_name()?, what)? {
        Answer::Captured(selected) => selected,
        Answer::Cancelled => return Ok(None),
        Answer::Failed(e) => bail!(e),
    };
    let image = RgbaImage::from_raw(selected.width, selected.height, selected.pixels)
        .context("the picture from PixelPouch is incomplete")?;
    let (x, y, width, height) = selected.bounds;
    let capture = Capture {
        image,
        bounds: Rect::new(x, y, width, height),
        window: selected
            .window
            .map(|(app_name, title)| CapturedWindow { title, app_name }),
    };
    Ok(Some((capture, selected.captured_at)))
}

/// The app's program next to this one, where installers and builds put it.
fn app_beside() -> Option<PathBuf> {
    let name = format!("pixelpouch{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::current_exe().ok()?.canonicalize().ok()?;
    Some(path.with_file_name(name)).filter(|p| p.is_file())
}

/// Through the shell, because a child process would inherit the pipe that
/// this program's output goes to, and whoever reads that would wait for
/// PixelPouch to quit.
#[cfg(windows)]
fn launch() -> io::Result<()> {
    let app = app_beside().map_or_else(
        || "pixelpouch.exe".to_owned(),
        |p| {
            let path = p.to_string_lossy();
            path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
        },
    );
    open::with_detached(START_FLAG, app)
}

/// Through `open`, because the permission to record the screen would
/// otherwise be looked up for the terminal. A build outside of an app bundle
/// can only be started directly.
#[cfg(target_os = "macos")]
fn launch() -> io::Result<()> {
    let beside = app_beside();
    let bundle = beside
        .as_deref()
        .and_then(|p| p.ancestors().nth(3))
        .filter(|p| p.extension().is_some_and(|e| e == "app"));
    let mut open = std::process::Command::new("open");
    open.arg("-g");
    match (bundle, &beside) {
        (Some(bundle), _) => open.arg(bundle),
        (None, Some(app)) => return spawn(app),
        (None, None) => open.args(["-b", pixelpouch_core::APP_ID]),
    };
    let output = open.args(["--args", START_FLAG]).output()?;
    if output.status.success() {
        Ok(())
    } else {
        let message = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(message.trim().to_owned()))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn launch() -> io::Result<()> {
    spawn(&app_beside().unwrap_or_else(|| "pixelpouch".into()))
}

/// Starts the app so that it outlives this program and the terminal.
#[cfg(unix)]
fn spawn(app: &std::path::Path) -> io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    std::process::Command::new(app)
        .arg(START_FLAG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // `Ctrl+C` in the terminal is for this program only.
        .process_group(0)
        .spawn()
        .map(drop)
}
