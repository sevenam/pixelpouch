//! The log: on stderr, and in a file that is still there after a crash.
//!
//! The file is meant to be sent along with a bug report, so at the default level nothing may be
//! logged that shows what is in someone's screenshots: no window titles, no text, and no names of
//! image files. Those may be logged at the debug level.

use std::backtrace::Backtrace;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io;
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, fmt};

/// What is logged when `RUST_LOG` doesn't say. The trash crate names files in
/// its warnings.
const DEFAULT_FILTER: &str = "info,trash=error";
/// A log file that would get larger than this makes way for a new one.
const MAX_SIZE: usize = 1024 * 1024;
/// How many older files are kept besides the current one.
const OLD_FILES: usize = 2;

static LOG: Log = Log::new();

/// Logs to stderr, and to the file once [`start_file`] is called. The level
/// is controlled by `RUST_LOG`. Panics go to the file too.
pub fn init() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    tracing_subscriber::registry()
        .with(filter)
        // The fields of spans are formatted once, by the first of these, and
        // the colours for a terminal don't belong in a file.
        .with(fmt::layer().with_ansi(false).with_writer(|| &LOG))
        .with(fmt::layer().with_writer(io::stderr))
        .init();

    let to_stderr = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        // It may be too early for the file to have been started.
        LOG.start(folder().as_deref());
        LOG.append(describe(info, &Backtrace::force_capture()).as_bytes());
        to_stderr(info);
    }));
}

/// Starts writing the file, with what was logged so far. Not for a process
/// that only hands something over to the running PixelPouch, which writes to
/// the same file.
pub fn start_file() {
    LOG.start(folder().as_deref());
    if let Some(e) = problem() {
        tracing::warn!(error = %e, "not writing a log file");
    }
}

/// Where the log files are. `None` if the system has no place for them.
pub fn folder() -> Option<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", pixelpouch_core::APP_NAME)?;
    Some(dirs.data_local_dir().join("logs"))
}

/// Why no log file is written, if so.
pub fn problem() -> Option<String> {
    match &*LOG.lock() {
        State::Off(e) => Some(e.clone()),
        State::Early(_) | State::Writing(_) => None,
    }
}

/// What is logged about a panic.
fn describe(info: &PanicHookInfo<'_>, backtrace: &Backtrace) -> String {
    let mut text = format!("{:.6} PANIC", jiff::Timestamp::now());
    let thread = std::thread::current();
    let _ = write!(text, " in thread '{}'", thread.name().unwrap_or("unnamed"));
    if let Some(location) = info.location() {
        let _ = write!(text, " at {location}");
    }
    let message = info.payload_as_str().unwrap_or("(no message)");
    let _ = writeln!(text, ": {}\n{backtrace}", without_quoted_text(message));
    text
}

/// Leaves out the string that Rust quotes when one is cut in the wrong place,
/// as it could be a window's title or text from a screenshot.
fn without_quoted_text(message: &str) -> &str {
    let is_about_text = [
        "byte index",
        "byte range",
        "char boundary",
        "out of bounds of",
    ]
    .iter()
    .any(|about| message.contains(about));
    match message.find('`') {
        Some(quote) if is_about_text => &message[..quote],
        _ => message,
    }
}

#[derive(Debug)]
struct Log(Mutex<State>);

#[derive(Debug)]
enum State {
    /// Not started; this was logged so far.
    Early(Vec<u8>),
    Writing(Files),
    /// The file can't be written, for this reason.
    Off(String),
}

impl Log {
    const fn new() -> Self {
        Self(Mutex::new(State::Early(Vec::new())))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Does nothing if it was started before.
    fn start(&self, folder: Option<&Path>) {
        let mut state = self.lock();
        let State::Early(early) = &*state else {
            return;
        };
        let files = folder
            .ok_or_else(|| io::Error::other("there is no data folder"))
            .and_then(Files::open)
            .and_then(|mut files| files.append(early).map(|()| files));
        *state = match files {
            Ok(files) => State::Writing(files),
            Err(e) => State::Off(e.to_string()),
        };
    }

    fn append(&self, bytes: &[u8]) {
        match &mut *self.lock() {
            State::Early(early) => early.extend_from_slice(bytes),
            // There is nowhere to report it. The disk may only be full for
            // now, so the next one is tried again.
            State::Writing(files) => drop(files.append(bytes)),
            State::Off(_) => {}
        }
    }
}

/// Gets one whole event at a time.
impl io::Write for &Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.append(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The current log file, and the older ones next to it.
#[derive(Debug)]
struct Files {
    folder: PathBuf,
    current: File,
    size: usize,
}

impl Files {
    fn open(folder: &Path) -> io::Result<Self> {
        fs::create_dir_all(folder)?;
        let current = open_to_append(&path(folder, 0))?;
        let size = usize::try_from(current.metadata()?.len()).unwrap_or(usize::MAX);
        Ok(Self {
            folder: folder.to_owned(),
            current,
            size,
        })
    }

    /// Writes `bytes` straight to the file, so that they are there if the
    /// program ends right after.
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let bytes = &bytes[..bytes.len().min(MAX_SIZE)];
        if self.size.saturating_add(bytes.len()) > MAX_SIZE {
            self.start_new()?;
        }
        io::Write::write_all(&mut self.current, bytes)?;
        self.size += bytes.len();
        Ok(())
    }

    fn start_new(&mut self) -> io::Result<()> {
        for n in (0..OLD_FILES).rev() {
            // There may be none yet.
            let _ = fs::rename(path(&self.folder, n), path(&self.folder, n + 1));
        }
        let current = path(&self.folder, 0);
        // Empties it if another program kept it from being renamed.
        File::create(&current)?;
        self.current = open_to_append(&current)?;
        self.size = 0;
        Ok(())
    }
}

/// The `n`th newest log file; 0 is the one being written.
fn path(folder: &Path, n: usize) -> PathBuf {
    folder.join(match n {
        0 => "pixelpouch.log".to_owned(),
        n => format!("pixelpouch.{n}.log"),
    })
}

fn open_to_append(path: &Path) -> io::Result<File> {
    File::options().append(true).create(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(folder: &Path, n: usize) -> String {
        fs::read_to_string(path(folder, n)).expect("read")
    }

    #[test]
    fn what_was_logged_before_the_start_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = dir.path().join("a").join("logs");
        for _ in 0..2 {
            let log = Log::new();
            log.append(b"early\n");
            log.start(Some(&folder));
            log.append(b"late\n");
        }
        assert_eq!(read(&folder, 0), "early\nlate\nearly\nlate\n");
    }

    #[test]
    fn the_files_do_not_grow_without_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = Log::new();
        log.start(Some(dir.path()));
        let line = vec![b'x'; MAX_SIZE / 4];
        for _ in 0..50 {
            log.append(&line);
        }
        log.append(&vec![b'y'; 2 * MAX_SIZE]);
        log.append(b"last");
        assert_eq!(read(dir.path(), 0), "last");
        let mut files = 0;
        for entry in fs::read_dir(dir.path()).expect("read_dir") {
            files += 1;
            let size = entry.and_then(|e| e.metadata()).expect("metadata").len();
            assert!(size <= MAX_SIZE as u64, "{size}");
        }
        assert_eq!(files, OLD_FILES + 1);
    }

    #[test]
    fn a_file_that_cannot_be_written_is_no_reason_to_stop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let in_the_way = dir.path().join("file");
        fs::write(&in_the_way, "").expect("write");
        for folder in [None, Some(in_the_way.join("logs"))] {
            let log = Log::new();
            log.append(b"early");
            log.start(folder.as_deref());
            log.append(b"late");
            assert!(matches!(&*log.lock(), State::Off(_)));
        }
    }

    #[test]
    fn panics_are_described_without_the_text_they_were_about() {
        let title = "Ünpaid bills";
        let text = std::sync::Arc::new(Mutex::new(String::new()));
        let described = text.clone();
        // The hook is for all threads, and other tests may panic too.
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if std::thread::current().name() == Some("culprit") {
                *described.lock().expect("lock") = describe(info, &Backtrace::force_capture());
            }
        }));
        let end = std::hint::black_box(1);
        let result = std::thread::Builder::new()
            .name("culprit".into())
            .spawn(move || title[..end].len())
            .expect("spawn")
            .join();
        panic::set_hook(previous);
        assert!(result.is_err());
        let text = text.lock().expect("lock");
        assert!(text.contains(" PANIC in thread 'culprit' at "), "{text}");
        assert!(text.contains("logging.rs:"), "{text}");
        assert!(text.contains("byte"), "{text}");
        assert!(text.contains("0: "), "{text}");
        assert!(!text.contains("bills"), "{text}");
        assert_eq!(without_quoted_text("no `file` here"), "no `file` here");
    }
}
