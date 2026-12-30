//! Recording the screen to a video, until `Ctrl+C`, `record stop` or the end
//! of `--duration`.

use std::ffi::OsStr;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, bail};
use pixelpouch_capture::{DisplayServer, Rect, geometry, portal};
use pixelpouch_core::Error;
use pixelpouch_core::recorder::{self, Listener, Waiting};
use pixelpouch_core::selection::{Recorded, Request, Select};
use pixelpouch_library::{CaptureMode, Library, NewVideo};
use pixelpouch_record::{Recorder, Recording, Shared, Sounds, Target};
use serde::Serialize;
use tempfile::TempPath;

use crate::args::{Record, RecordOptions};
use crate::{Bounds, CANCELLED, print, print_json, screen, select, wrong_usage};

/// How often to look whether the recording has begun or ended by itself.
const LOOK: Duration = Duration::from_millis(50);
/// How long the recording before may take to be gone after its video is saved.
const GONE: Duration = Duration::from_secs(1);
/// What unfinished videos on their way to the library end in. The app removes
/// its own at any time, so it isn't the same as there.
const UNFINISHED: &str = "recording";
/// Unfinished videos that haven't changed for this long are from a crash.
const LEFT_BEHIND: Duration = Duration::from_hours(24);

/// What to record, as it was asked for.
#[derive(Debug)]
enum What {
    Desktop,
    Monitor(String),
    Area(Rect),
    /// The window with this number or title, or the active one.
    Window(Option<String>),
    ByHand(Select),
}

pub fn run(record: Record) -> anyhow::Result<ExitCode> {
    let (what, options) = match record {
        Record::Stop => {
            recorder::stop()?;
            return Ok(ExitCode::SUCCESS);
        }
        Record::Full { monitor, options } => {
            (monitor.map_or(What::Desktop, What::Monitor), options)
        }
        Record::Region { rect, options } => (
            rect.map_or(What::ByHand(Select::Region), |r| What::Area(r.0)),
            options,
        ),
        Record::Window {
            select: true,
            options,
            ..
        } => (What::ByHand(Select::Window), options),
        Record::Window {
            window, options, ..
        } => (What::Window(window), options),
    };
    if let Err(message) = check_output(options.output.as_deref()) {
        wrong_usage(&message);
    }
    match make(&what, &options) {
        Ok(()) => Ok(ExitCode::SUCCESS),
        Err(e) if matches!(e.downcast_ref(), Some(Error::Cancelled)) => {
            eprintln!("pixelpouch-cli: cancelled");
            Ok(ExitCode::from(CANCELLED))
        }
        Err(e) => Err(e),
    }
}

/// Says what is wrong with the name of the file to write.
fn check_output(output: Option<&Path>) -> Result<(), String> {
    let Some(path) = output else {
        return Ok(());
    };
    if path.as_os_str() == "-" {
        return Err("a video can't be written to stdout; give the name of a file".to_owned());
    }
    let extension = path.extension().map(OsStr::to_ascii_lowercase);
    match extension {
        Some(e) if e != "mp4" && !(e == "webm" && cfg!(target_os = "linux")) => Err(format!(
            "videos are MP4 files, not {}; use a name that ends in .mp4",
            e.display()
        )),
        _ => Ok(()),
    }
}

fn make(what: &What, options: &RecordOptions) -> anyhow::Result<()> {
    // Mistakes show at once, rather than after the wait or the recording.
    if !pixelpouch_record::is_supported() {
        bail!("this version of the system can't record the screen");
    }
    let by_app = matches!(what, What::ByHand(s) if !shared_by_desktop(*s));
    // It is this program that records, also if PixelPouch selects.
    screen::check_permission()?;
    check(what)?;
    let destination = Destination::new(options.output.as_deref())?;
    let settings = crate::capture_settings();
    let sounds = Sounds {
        computer: options.include_sound().unwrap_or(settings.record_sound),
        microphone: (options.include_microphone()).unwrap_or(settings.record_microphone),
    };
    let cursor = options.cursor.include().unwrap_or(settings.include_cursor);

    let stop = Stop::listen()?;
    if by_app {
        select::start_app()?;
    }
    std::thread::sleep(options.delay);
    let mut found = find(what, cursor)?;

    let file = destination.new_file()?;
    let captured_at = SystemTime::now();
    stop.begin();
    let recorder = Recorder::start(
        pixelpouch_record::Options {
            target: found.target,
            cursor,
            sounds,
            leave_out: None,
            path: file.to_path_buf(),
        },
        || {},
    )?;
    wait(&recorder, &stop, options.duration);
    let made = recorder.finish();
    // PixelPouch's window can come back now.
    found.away = None;
    if matches!(made, Err(Error::Cancelled)) {
        stop.answer();
    }
    let made = made?;

    let (path, id) = destination.keep(
        file,
        made.extension,
        NewVideo {
            file: PathBuf::new(),
            captured_at,
            mode: found.mode,
            source_app: found.app.clone(),
            window_title: found.title.clone(),
        },
    )?;
    stop.answer();
    report(&path, id, &made, &found, captured_at, options.json)?;
    if let Some(e) = made.cut_short {
        bail!("the recording ended early, but what there is was saved: {e}");
    }
    Ok(())
}

/// Fails if this can't be recorded here, as far as that can be told already.
fn check(what: &What) -> anyhow::Result<()> {
    if !DisplayServer::current().is_wayland() {
        match what {
            What::Monitor(wanted) => {
                screen::find_monitor(screen::monitors()?, wanted)?;
            }
            What::Area(rect) => {
                on_screen(*rect)?;
            }
            What::Window(Some(wanted)) => {
                screen::find_window(screen::windows()?, wanted)?;
            }
            What::Desktop | What::Window(None) | What::ByHand(_) => {}
        }
        return Ok(());
    }
    match what {
        What::Monitor(_) => {
            bail!("on Wayland, the desktop asks which monitor to record; leave out --monitor")
        }
        What::Window(_) => {
            bail!("on Wayland, only the desktop can find the window to record; use --select")
        }
        What::Area(_) | What::ByHand(Select::Region) => {
            if !portal::overlay_fits(&portal::monitors()) {
                bail!(
                    "on Wayland, a region can only be recorded with a single monitor and with \
                     XWayland"
                );
            }
        }
        What::Desktop | What::ByHand(Select::Window) => {}
    }
    Ok(())
}

/// Whether the desktop has the user select this, instead of PixelPouch.
fn shared_by_desktop(what: Select) -> bool {
    what == Select::Window && DisplayServer::current().is_wayland()
}

/// Where what is to be recorded is.
struct Found {
    target: Target,
    mode: CaptureMode,
    /// The monitor asked for.
    monitor: Option<String>,
    app: Option<String>,
    title: Option<String>,
    /// Keeps PixelPouch's window away.
    away: Option<Recorded>,
}

impl Found {
    fn new(target: Target, mode: CaptureMode) -> Self {
        Self {
            target,
            mode,
            monitor: None,
            app: None,
            title: None,
            away: None,
        }
    }

    fn of_window(mut self, app: String, title: String) -> Self {
        let non_empty = |s: String| (!s.is_empty()).then_some(s);
        (self.app, self.title) = (non_empty(app), non_empty(title));
        self
    }
}

/// Finds it, or has the user select it.
fn find(what: &What, cursor: bool) -> anyhow::Result<Found> {
    let wayland = DisplayServer::current().is_wayland();
    let found = match what {
        What::Desktop if wayland => {
            Found::new(Target::Shared(Shared::Monitor), CaptureMode::FullScreen)
        }
        What::Desktop => {
            let everything = geometry::virtual_desktop(&screen::monitors()?);
            Found::new(Target::Area(everything), CaptureMode::FullScreen)
        }
        What::Monitor(wanted) => {
            let monitor = screen::find_monitor(screen::monitors()?, wanted)?;
            Found {
                monitor: Some(monitor.name),
                ..Found::new(Target::Area(monitor.bounds), CaptureMode::FullScreen)
            }
        }
        What::Area(rect) if wayland => {
            // It is in the units of a screenshot, as for those.
            let desktop = portal::freeze(&portal::monitors())?.bounds();
            let area = (desktop.intersection(rect)).ok_or(Error::RegionOutsideDesktop)?;
            let of = (desktop.width, desktop.height);
            Found::new(
                Target::Shared(Shared::Part { area, of }),
                CaptureMode::Region,
            )
        }
        What::Area(rect) => Found::new(Target::Area(on_screen(*rect)?), CaptureMode::Region),
        What::Window(wanted) => {
            let window = if let Some(wanted) = wanted {
                screen::find_window(screen::windows()?, wanted)?
            } else {
                let active = screen::active_window()?.context("no window is active")?;
                screen::find_window(screen::windows()?, &active.0.to_string())?
            };
            let area = on_screen(window.bounds)?;
            Found::new(Target::Area(area), CaptureMode::Window)
                .of_window(window.app_name, window.title)
        }
        What::ByHand(what) if shared_by_desktop(*what) => {
            Found::new(Target::Shared(Shared::Window), CaptureMode::Window)
        }
        What::ByHand(what) => select_by_hand(*what, cursor)?,
    };
    Ok(found)
}

fn select_by_hand(what: Select, cursor: bool) -> anyhow::Result<Found> {
    let request = Request {
        what,
        cursor: Some(cursor),
        to_record: true,
    };
    let selection = select::select(request)?.ok_or(Error::Cancelled)?;
    let bounds = selection.capture.bounds;
    let target = match selection.of {
        Some(of) => Target::Shared(Shared::Part { area: bounds, of }),
        None => Target::Area(on_screen(bounds)?),
    };
    // Selecting a window can also give an area.
    let found = match selection.capture.window {
        Some(w) => Found::new(target, CaptureMode::Window).of_window(w.app_name, w.title),
        None => Found::new(target, CaptureMode::Region),
    };
    Ok(Found {
        away: Some(selection.recorded),
        ..found
    })
}

/// The part of `area` that is on the screen: a window can stick out.
fn on_screen(area: Rect) -> anyhow::Result<Rect> {
    let desktop = geometry::virtual_desktop(&screen::monitors()?);
    Ok(desktop
        .intersection(&area)
        .ok_or(Error::RegionOutsideDesktop)?)
}

/// Waits until the recording is to stop, or has ended by itself.
fn wait(recorder: &Recorder, stop: &Stop, duration: Option<Duration>) {
    let mut announced = false;
    loop {
        let elapsed = recorder.elapsed();
        if elapsed.is_some() && !announced {
            announced = true;
            if io::stderr().is_terminal() {
                let _ = writeln!(io::stderr(), "Recording. Press Ctrl+C to stop.");
            }
        }
        let left = duration.map(|d| d.saturating_sub(elapsed.unwrap_or_default()));
        if left.is_some_and(|l| l.is_zero())
            || recorder.has_ended()
            || stop.wait(left.map_or(LOOK, |l| l.min(LOOK)))
        {
            return;
        }
    }
}

/// How far the recording is, for those who want to stop it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// There is nothing to save yet, so stopping just ends the program.
    Before,
    Recording,
    Stopping,
}

/// Notices `Ctrl+C` and `record stop`.
struct Stop {
    shared: Arc<StopShared>,
}

struct StopShared {
    stage: Mutex<Stage>,
    changed: Condvar,
    /// Those who wait for the video.
    waiting: Mutex<Vec<Waiting>>,
}

impl Stop {
    /// Fails if there is a recording already.
    fn listen() -> anyhow::Result<Self> {
        let started = Instant::now();
        let listener = loop {
            match Listener::new() {
                Ok(listener) => break listener,
                Err(e) if e.kind() != io::ErrorKind::AddrInUse => {
                    return Err(e).context("could not get ready for `pixelpouch-cli record stop`");
                }
                Err(_) if started.elapsed() > GONE => {
                    bail!(
                        "there is a recording from the terminal already; `pixelpouch-cli record \
                         stop` stops it"
                    );
                }
                Err(_) => std::thread::sleep(LOOK),
            }
        };
        let shared = Arc::new(StopShared {
            stage: Mutex::new(Stage::Before),
            changed: Condvar::new(),
            waiting: Mutex::default(),
        });
        let theirs = Arc::clone(&shared);
        // Also when the terminal is closed or the program is told to end.
        ctrlc::set_handler(move || theirs.stop()).context("could not listen for Ctrl+C")?;
        let theirs = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("stop".into())
            .spawn(move || {
                while let Ok(waiting) = listener.wait() {
                    lock(&theirs.waiting).push(waiting);
                    if *lock(&theirs.stage) == Stage::Before {
                        theirs.answer();
                    }
                    theirs.stop();
                }
            })?;
        Ok(Self { shared })
    }

    /// From now on there is something to save.
    fn begin(&self) {
        *lock(&self.shared.stage) = Stage::Recording;
    }

    /// Waits this long for someone who wants it to stop. Returns whether
    /// someone does.
    fn wait(&self, time: Duration) -> bool {
        let stage = lock(&self.shared.stage);
        let (stage, _) = (self.shared.changed)
            .wait_timeout_while(stage, time, |stage| *stage != Stage::Stopping)
            .unwrap_or_else(PoisonError::into_inner);
        *stage == Stage::Stopping
    }

    fn answer(&self) {
        self.shared.answer();
    }
}

impl StopShared {
    /// Tells those who wait that the video is there, or won't be.
    fn answer(&self) {
        for waiting in lock(&self.waiting).drain(..) {
            if let Err(e) = waiting.done() {
                tracing::debug!(error = %e, "nobody waits any more");
            }
        }
    }

    fn stop(&self) {
        let mut stage = lock(&self.stage);
        if *stage == Stage::Before {
            let _ = writeln!(io::stderr(), "pixelpouch-cli: cancelled");
            std::process::exit(CANCELLED.into());
        }
        *stage = Stage::Stopping;
        self.changed.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a video goes.
#[derive(Debug)]
enum Destination<'a> {
    File(&'a Path),
    Library(Box<Library>),
}

impl<'a> Destination<'a> {
    fn new(output: Option<&'a Path>) -> anyhow::Result<Self> {
        let Some(path) = output else {
            let library = crate::open_library(&crate::load_settings()?)?;
            return Ok(Self::Library(Box::new(library)));
        };
        if path.is_dir() {
            bail!("{} is a folder", path.display());
        }
        let this = Self::File(path);
        // Whether that works.
        this.new_file()?;
        Ok(this)
    }

    /// The file to record to. It is removed when this is dropped, unless it is
    /// given to [`Self::keep`].
    fn new_file(&self) -> anyhow::Result<TempPath> {
        let (folder, suffix) = match self {
            // Next to where it goes, so that it only has to be renamed.
            Self::File(path) => {
                let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
                (folder.unwrap_or(Path::new(".")).to_owned(), ".part".into())
            }
            Self::Library(_) => {
                let folder = recorder::folder();
                std::fs::create_dir_all(&folder)
                    .with_context(|| format!("could not make {}", folder.display()))?;
                remove_left_behind(&folder);
                (folder, format!(".{UNFINISHED}"))
            }
        };
        let mut builder = tempfile::Builder::new();
        builder.prefix(".pixelpouch-").suffix(&suffix);
        // Not only for this user, unless the system is set up that way.
        #[cfg(unix)]
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
        let file = builder
            .tempfile_in(&folder)
            .with_context(|| format!("could not write to {}", folder.display()))?;
        Ok(file.into_temp_path())
    }

    /// Puts the finished video there. Returns where it is, and its id in the
    /// library.
    fn keep(
        &self,
        file: TempPath,
        extension: &str,
        mut video: NewVideo,
    ) -> anyhow::Result<(PathBuf, Option<i64>)> {
        let library = match self {
            Self::File(path) => {
                persist(file, path)?;
                let named = path.extension().map(OsStr::to_ascii_lowercase);
                if named.is_some_and(|e| e != extension) {
                    eprintln!(
                        "pixelpouch-cli: {} is a {} file, whatever its name says",
                        path.display(),
                        if extension == "webm" { "WebM" } else { "MP4" }
                    );
                }
                return Ok((std::path::absolute(path)?, None));
            }
            Self::Library(library) => library,
        };
        let at = jiff::Timestamp::try_from(video.captured_at)?
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%Y-%m-%d_%H-%M-%S");
        let name = format!("{at}-{}.{extension}", std::process::id());
        video.file = recorder::folder().join(name);
        persist(file, &video.file)?;
        let saved = library.save_video(&video).with_context(|| {
            format!(
                "could not save to the library; the video is in {}",
                video.file.display()
            )
        })?;
        let _ = std::fs::remove_file(&video.file);
        crate::tell_app(saved.id);
        Ok((library.file_path(&saved.record), Some(saved.id)))
    }
}

/// Renames the file; it is still there if that fails.
fn persist(file: TempPath, to: &Path) -> anyhow::Result<()> {
    file.persist(to).or_else(|e| {
        let error = anyhow::Error::from(e.error);
        let kept = e.path.keep()?;
        Err(error.context(format!(
            "could not write {}; the video is in {}",
            to.display(),
            kept.display()
        )))
    })
}

fn remove_left_behind(folder: &Path) {
    for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let is_old = || {
            let changed = file.metadata().and_then(|m| m.modified()).ok()?;
            Some(changed.elapsed().ok()? > LEFT_BEHIND)
        };
        if file.path().extension().is_some_and(|e| e == UNFINISHED) && is_old() == Some(true) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// What a video is, as `--json` prints it.
#[derive(Debug, Serialize)]
struct Report<'a> {
    path: &'a Path,
    /// In the library, if it went there.
    id: Option<i64>,
    mode: &'static str,
    /// In pixels.
    width: u32,
    height: u32,
    /// In seconds.
    duration: f64,
    /// The part of the desktop it shows, if known.
    bounds: Option<Bounds>,
    /// The monitor asked for.
    monitor: Option<&'a str>,
    app: Option<&'a str>,
    title: Option<&'a str>,
    captured_at: String,
}

fn report(
    path: &Path,
    id: Option<i64>,
    made: &Recording,
    found: &Found,
    captured_at: SystemTime,
    json: bool,
) -> anyhow::Result<()> {
    if !json {
        return print(format!("{}\n", path.display()).as_bytes());
    }
    let bounds = match found.target {
        Target::Area(area) | Target::Shared(Shared::Part { area, .. }) => Some(area.into()),
        Target::Shared(_) => None,
    };
    print_json(&Report {
        path,
        id,
        mode: found.mode.as_str(),
        width: made.width,
        height: made.height,
        duration: made.duration.as_secs_f64(),
        bounds,
        monitor: found.monitor.as_deref(),
        app: found.app.as_deref(),
        title: found.title.as_deref(),
        captured_at: jiff::Timestamp::try_from(captured_at)?.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_of_videos_will_do() {
        let ok = |name: &str| check_output(Some(Path::new(name))).is_ok();
        assert!(check_output(None).is_ok());
        for name in ["a.mp4", "a.MP4", "a", "dir.gif/a"] {
            assert!(ok(name), "{name}");
        }
        for name in ["-", "a.gif", "a.png"] {
            assert!(!ok(name), "{name}");
        }
        assert_eq!(ok("a.webm"), cfg!(target_os = "linux"));
    }

    #[test]
    fn a_file_is_replaced_only_by_a_finished_video() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("a.mp4");
        std::fs::write(&path, "old").expect("write");
        let destination = Destination::new(Some(&path)).expect("destination");
        drop(destination.new_file().expect("file"));
        let files = || std::fs::read_dir(dir.path()).expect("list").count();
        assert_eq!(files(), 1);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "old");

        let file = destination.new_file().expect("file");
        std::fs::write(&file, "new").expect("write");
        let video = NewVideo {
            file: PathBuf::new(),
            captured_at: SystemTime::now(),
            mode: CaptureMode::Region,
            source_app: None,
            window_title: None,
        };
        let (at, id) = destination.keep(file, "mp4", video).expect("keep");
        assert_eq!((at.as_path(), id), (path.as_path(), None));
        assert_eq!(files(), 1);
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "new");

        assert!(Destination::new(Some(dir.path())).is_err(), "a folder");
        assert!(Destination::new(Some(&dir.path().join("no/a.mp4"))).is_err());
    }
}
