//! Keeps the library's index in line with its folder in the background.
//!
//! One thread with a library connection of its own rescans the folder when
//! the library is opened, whenever something in it changes, and when asked
//! to. It also rebuilds the index and imports folders. And it notices when
//! the library's folder goes away, such as with the drive it is on, and
//! when it comes back.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use notify::Watcher as _;
use pixelpouch_library::{
    Error, ImportReport, Library, RebuildReport, Result, ScanReport, Task, layout,
};

/// How long the folder has to be quiet before it is rescanned.
const QUIET: Duration = Duration::from_millis(400);
/// How long a rescan waits at most for that.
const MAX_WAIT: Duration = Duration::from_secs(3);
/// How often to look whether the library is still, or again, there.
const CHECK: Duration = Duration::from_secs(3);
/// How often progress is reported.
const PROGRESS: Duration = Duration::from_millis(100);
/// A rescan shows its progress only after this long, as most are done by
/// then.
const SHOW_AFTER: Duration = Duration::from_millis(500);

/// What the thread is busy with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Scan,
    Rebuild,
    Import,
}

/// What it is busy with, and how many of how many files are done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Activity {
    pub work: Work,
    pub done: usize,
    pub total: usize,
}

impl Activity {
    pub fn label(self) -> &'static str {
        match self.work {
            Work::Scan => "Reading new files in the library",
            Work::Rebuild => "Rebuilding the index",
            Work::Import => "Importing",
        }
    }
}

/// What the thread has to report.
#[derive(Debug)]
pub enum News {
    /// [`Upkeep::activity`] changed.
    Progress,
    Scanned {
        result: Result<ScanReport>,
        /// The user asked for it.
        asked: bool,
    },
    Rebuilt(Result<RebuildReport>),
    Imported(Result<ImportReport>),
    /// The library's folder went away. The thread has ended.
    Gone,
    /// It is there again. The thread has ended.
    Back,
}

#[derive(Debug)]
enum Message {
    /// Something in the folder changed.
    Changed,
    Scan,
    Rebuild,
    Import(PathBuf),
    /// Look at the flags.
    Wake,
}

#[derive(Debug, Default)]
struct Shared {
    /// Stop what is being done.
    cancel: AtomicBool,
    quit: AtomicBool,
    activity: Mutex<Option<Activity>>,
}

impl Shared {
    fn set(&self, activity: Option<Activity>) {
        *self.activity.lock().unwrap_or_else(PoisonError::into_inner) = activity;
    }

    fn quits(&self) -> bool {
        self.quit.load(Ordering::Relaxed)
    }
}

/// The upkeep of one library. Dropping it stops it soon, without waiting.
#[derive(Debug)]
pub struct Upkeep {
    shared: Arc<Shared>,
    tx: mpsc::Sender<Message>,
}

impl Upkeep {
    /// Looks after the open library at `root`, starting with a rescan.
    pub fn spawn(root: &Path, on_news: impl Fn(News) + Send + 'static) -> Self {
        Self::start(root, on_news, look_after)
    }

    /// Waits for the library at `root` to be there.
    pub fn wait_for(root: &Path, on_news: impl Fn(News) + Send + 'static) -> Self {
        Self::start(root, on_news, wait_for)
    }

    fn start<F: Fn(News) + Send + 'static>(
        root: &Path,
        on_news: F,
        run: impl FnOnce(&Thread<F>) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel();
        let thread = Thread {
            root: root.to_path_buf(),
            shared: Arc::clone(&shared),
            tx: tx.clone(),
            rx,
            on_news,
        };
        let spawned = std::thread::Builder::new()
            .name("library-upkeep".into())
            .spawn(move || run(&thread));
        if let Err(e) = spawned {
            tracing::error!(error = %e, "could not start looking after the library");
        }
        Self { shared, tx }
    }

    fn send(&self, message: Message) {
        // It has ended if the library went away, which it reported.
        let _ = self.tx.send(message);
    }

    pub fn scan(&self) {
        self.send(Message::Scan);
    }

    pub fn rebuild(&self) {
        self.send(Message::Rebuild);
    }

    pub fn import(&self, from: PathBuf) {
        self.send(Message::Import(from));
    }

    /// Stops the rebuild or import under way.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    pub fn activity(&self) -> Option<Activity> {
        *self
            .shared
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Upkeep {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Relaxed);
        self.send(Message::Wake);
    }
}

struct Thread<F> {
    root: PathBuf,
    shared: Arc<Shared>,
    tx: mpsc::Sender<Message>,
    rx: mpsc::Receiver<Message>,
    on_news: F,
}

impl<F: Fn(News)> Thread<F> {
    /// Runs a job with its progress shown.
    fn work<T>(&self, work: Work, job: impl FnOnce(&Task<'_>) -> Result<T>) -> Result<T> {
        self.shared.cancel.store(false, Ordering::Relaxed);
        let start = Instant::now();
        let last = std::cell::Cell::new(None::<Instant>);
        let show = |done, total| {
            let due = last.get().is_none_or(|t| t.elapsed() >= PROGRESS);
            if due && (work != Work::Scan || start.elapsed() >= SHOW_AFTER) {
                last.set(Some(Instant::now()));
                self.shared.set(Some(Activity { work, done, total }));
                (self.on_news)(News::Progress);
            }
        };
        if work != Work::Scan {
            show(0, 0);
        }
        let result = job(&Task {
            progress: &show,
            cancelled: &|| self.shared.quits() || self.shared.cancel.load(Ordering::Relaxed),
        });
        self.shared.set(None);
        tracing::debug!(?work, elapsed = ?start.elapsed(), ok = result.is_ok(), "upkeep done");
        result
    }

    /// Whether to go on; if the library went away, says so.
    fn still_there(&self) -> bool {
        if self.shared.quits() {
            return false;
        }
        if Library::has_index(&self.root) {
            return true;
        }
        tracing::warn!(root = %self.root.display(), "the library went away");
        (self.on_news)(News::Gone);
        false
    }
}

/// Whether a change to this path can matter to the index.
fn matters(root: &Path, path: &Path) -> bool {
    let inside = path.strip_prefix(root).unwrap_or(path);
    let hidden = inside
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
    // A folder, as far as one can tell from the name of one that is gone,
    // or an image or video.
    !hidden
        && (path.extension().is_none()
            || path.is_dir()
            || path
                .file_name()
                .is_some_and(|n| layout::is_library_name(&n.to_string_lossy())))
}

/// Reports changes in the folder as [`Message::Changed`], for as long as
/// the watcher is kept.
fn watch(root: &Path, tx: mpsc::Sender<Message>) -> notify::Result<notify::RecommendedWatcher> {
    // Events come with the real path.
    let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let base = real.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let changed = match event {
            Ok(e) => {
                e.need_rescan()
                    || (!e.kind.is_access() && e.paths.iter().any(|p| matters(&base, p)))
            }
            Err(e) => {
                tracing::debug!(error = %e, "error while watching the library");
                true
            }
        };
        if changed {
            let _ = tx.send(Message::Changed);
        }
    })?;
    watcher.watch(&real, notify::RecursiveMode::Recursive)?;
    Ok(watcher)
}

fn look_after<F: Fn(News)>(thread: &Thread<F>) {
    let mut library = match Library::open_existing(&thread.root) {
        Ok(library) => library,
        Err(Error::LibraryUnavailable(_)) => return (thread.on_news)(News::Gone),
        Err(e) => {
            return (thread.on_news)(News::Scanned {
                result: Err(e),
                asked: false,
            });
        }
    };
    // Before the first rescan, so nothing falls in between.
    let _watcher = watch(&thread.root, thread.tx.clone())
        .inspect_err(|e| {
            tracing::warn!(error = %e, "not watching the library; changes show after a rescan");
        })
        .ok();
    let scan = |library: &mut Library, asked| {
        let result = thread.work(Work::Scan, |task| library.scan(task));
        if let Ok(report) = &result
            && !report.is_unchanged()
        {
            tracing::info!(
                added = report.added.len(),
                removed = report.removed.len(),
                renamed = report.renamed.len(),
                changed = report.changed.len(),
                "the library's files changed"
            );
        }
        (thread.on_news)(News::Scanned { result, asked });
    };
    scan(&mut library, false);

    // Since when, and until when at most, a rescan is waiting.
    let mut waiting: Option<(Instant, Instant)> = None;
    while thread.still_there() {
        let now = Instant::now();
        let timeout = waiting.map_or(CHECK, |(due, latest)| {
            due.min(latest).saturating_duration_since(now)
        });
        match thread.rx.recv_timeout(timeout) {
            Ok(Message::Changed) => {
                let now = Instant::now();
                let latest = waiting.map_or(now + MAX_WAIT, |(_, latest)| latest);
                waiting = Some((now + QUIET, latest));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if waiting.take().is_some() && thread.still_there() {
                    scan(&mut library, false);
                }
            }
            Ok(Message::Scan) => {
                waiting = None;
                scan(&mut library, true);
            }
            Ok(Message::Rebuild) => {
                let result = thread.work(Work::Rebuild, |task| library.rebuild(task));
                (thread.on_news)(News::Rebuilt(result));
                // For what was saved meanwhile.
                scan(&mut library, false);
            }
            Ok(Message::Import(from)) => {
                let result = thread.work(Work::Import, |task| library.import(&from, task));
                (thread.on_news)(News::Imported(result));
            }
            Ok(Message::Wake) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn wait_for<F: Fn(News)>(thread: &Thread<F>) {
    while !thread.shared.quits() {
        if Library::is_available(&thread.root) {
            return (thread.on_news)(News::Back);
        }
        let _ = thread.rx.recv_timeout(CHECK);
    }
}

#[cfg(test)]
mod tests {
    use pixelpouch_library::image::RgbaImage;

    use super::*;

    const LONG: Duration = Duration::from_secs(20);

    fn write_png(path: &Path, width: u32) {
        RgbaImage::new(width, 4).save(path).expect("save");
    }

    fn start(root: &Path) -> (Upkeep, mpsc::Receiver<News>) {
        let (tx, rx) = mpsc::channel();
        let upkeep = Upkeep::spawn(root, move |news| {
            let _ = tx.send(news);
        });
        (upkeep, rx)
    }

    /// The next rescan that changed something.
    fn next_change(rx: &mpsc::Receiver<News>) -> ScanReport {
        loop {
            if let News::Scanned { result, .. } = rx.recv_timeout(LONG).expect("news") {
                let report = result.expect("scan");
                if !report.is_unchanged() {
                    return report;
                }
            }
        }
    }

    /// Acceptance: externally added images appear without restarting.
    #[test]
    fn files_added_while_it_runs_are_found() {
        let dir = tempfile::tempdir().expect("dir");
        let library = Library::open(dir.path()).expect("open");
        write_png(&dir.path().join("before.png"), 5);
        let (_upkeep, rx) = start(dir.path());
        assert_eq!(next_change(&rx).added.len(), 1);

        write_png(&dir.path().join("one.png"), 6);
        assert_eq!(next_change(&rx).added.len(), 1);
        std::fs::create_dir(dir.path().join("sub")).expect("mkdir");
        write_png(&dir.path().join("sub/two.png"), 7);
        assert_eq!(next_change(&rx).added.len(), 1);
        assert_eq!(library.count().expect("count"), 3);

        std::fs::rename(dir.path().join("one.png"), dir.path().join("uno.png")).expect("mv");
        assert_eq!(next_change(&rx).renamed.len(), 1);
        std::fs::remove_dir_all(dir.path().join("sub")).expect("rm");
        assert_eq!(next_change(&rx).removed.len(), 1);
    }

    #[test]
    fn a_library_that_goes_away_is_waited_for() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().join("lib");
        drop(Library::open(&root).expect("open"));
        write_png(&root.join("a.png"), 5);
        let (upkeep, rx) = start(&root);
        assert_eq!(next_change(&rx).added.len(), 1);
        // On Windows a folder with an open file in it can't be renamed.
        if cfg!(windows) {
            return;
        }
        let away = dir.path().join("away");
        std::fs::rename(&root, &away).expect("unplug");
        while !matches!(rx.recv_timeout(LONG).expect("news"), News::Gone) {}
        drop(upkeep);
        let (tx, rx) = mpsc::channel();
        let _waiting = Upkeep::wait_for(&root, move |news| {
            let _ = tx.send(news);
        });
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        std::fs::rename(&away, &root).expect("plug in");
        assert!(matches!(rx.recv_timeout(LONG).expect("news"), News::Back));
    }

    #[test]
    fn imports_and_rebuilds_when_asked() {
        let dir = tempfile::tempdir().expect("dir");
        let from = dir.path().join("from");
        std::fs::create_dir(&from).expect("mkdir");
        write_png(&from.join("a.png"), 5);
        write_png(&from.join("b.png"), 6);
        let root = dir.path().join("lib");
        drop(Library::open(&root).expect("open"));
        let (upkeep, rx) = start(&root);
        upkeep.import(from);
        upkeep.rebuild();
        let mut imported = 0;
        loop {
            match rx.recv_timeout(LONG).expect("news") {
                News::Imported(report) => imported = report.expect("import").added.len(),
                News::Rebuilt(report) => {
                    assert_eq!(report.expect("rebuild").screenshots, 2);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(imported, 2);
        assert_eq!(upkeep.activity(), None);
    }

    #[test]
    fn only_images_and_folders_matter() {
        let root = Path::new("/home/me/.pictures/lib");
        for (path, expected) in [
            ("2026/11/a.png", true),
            ("2026/new", true),
            ("a.png.json", false),
            (".a.png.json.tmp", false),
            ("2026/11/a.png.part", false),
            (".pixelpouch/index.sqlite-wal", false),
            (".pixelpouch/thumbs/384/ab/abc.jpg", false),
        ] {
            assert_eq!(matters(root, &root.join(path)), expected, "{path}");
        }
    }
}
