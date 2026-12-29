//! Reads the text in screenshots in the background, so they can be found by
//! it: each new capture, and whatever in the library wasn't read yet.
//!
//! It is one thread with the lowest priority, with a library connection of
//! its own. It takes one screenshot at a time, newest first, and waits while
//! a capture is being taken.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use pixelpouch_library::{Error, Library, Result, thumbs};
use pixelpouch_ocr::OcrEngine;
use thread_priority::{ThreadPriority, set_current_thread_priority};

/// After this many failures in a row the engine itself is broken, and it
/// isn't tried on the rest of the library.
const MAX_FAILURES: u32 = 5;

/// How the reader is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    /// It is waiting for screenshots, or reading.
    Ready {
        engine: String,
        /// How many of how many screenshots are done, while there are any
        /// left to do.
        progress: Option<(usize, usize)>,
    },
    /// It can't read text, and stopped; says why.
    Stopped(String),
}

#[derive(Debug, Default)]
struct State {
    /// Ids of the screenshots to read, the next one first.
    queue: VecDeque<i64>,
    /// How many were done since the queue was last empty.
    done: usize,
    /// One is being read, so it is in neither of the above.
    reading: bool,
    engine: Option<String>,
    stopped: Option<String>,
    paused: bool,
    quit: bool,
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the next screenshot to read; `None` to quit.
    fn next(&self) -> Option<i64> {
        let mut state = self.lock();
        loop {
            if state.quit {
                return None;
            }
            if !state.paused
                && let Some(id) = state.queue.pop_front()
            {
                state.reading = true;
                return Some(id);
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn finished_one(&self) {
        let mut state = self.lock();
        state.reading = false;
        state.done = if state.queue.is_empty() {
            0
        } else {
            state.done + 1
        };
    }
}

/// The reader of one library. Dropping it stops it after the screenshot it
/// is reading, without waiting for that.
#[derive(Debug)]
pub struct TextReader {
    shared: Arc<Shared>,
}

impl TextReader {
    /// Starts reading the library at `root` with this system's engine.
    /// `on_read` runs on the reader's thread after each screenshot, with its
    /// id, and with `None` when only the [`Status`] changed.
    pub fn spawn(root: &Path, on_read: impl Fn(Option<i64>) + Send + 'static) -> Self {
        Self::spawn_with(root, pixelpouch_ocr::system_engine, on_read)
    }

    fn spawn_with(
        root: &Path,
        engine: impl FnOnce() -> Result<Box<dyn OcrEngine>> + Send + 'static,
        on_read: impl Fn(Option<i64>) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let root = root.to_owned();
        let on_thread = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("text-reader".into())
            .spawn(move || {
                if let Err(e) = run(root, engine, &on_thread, &on_read) {
                    tracing::warn!(error = %e, "not reading text in screenshots");
                    on_thread.lock().stopped = Some(e.to_string());
                    on_read(None);
                }
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "could not start the text reader");
            shared.lock().stopped = Some(e.to_string());
        }
        Self { shared }
    }

    /// Reads a new screenshot, before any others.
    pub fn read(&self, id: i64) {
        self.shared.lock().queue.push_front(id);
        self.shared.wake.notify_one();
    }

    /// Reads these too, before any others, where they aren't waiting already.
    pub fn read_all(&self, ids: &[i64]) {
        let mut state = self.shared.lock();
        let queued: HashSet<i64> = state.queue.iter().copied().collect();
        for id in ids.iter().rev().filter(|id| !queued.contains(id)) {
            state.queue.push_front(*id);
        }
        self.shared.wake.notify_one();
    }

    /// Makes it wait, or carry on, before the next screenshot.
    pub fn set_paused(&self, paused: bool) {
        let mut state = self.shared.lock();
        if state.paused != paused {
            state.paused = paused;
            self.shared.wake.notify_one();
        }
    }

    pub fn status(&self) -> Status {
        let state = self.shared.lock();
        if let Some(why) = &state.stopped {
            return Status::Stopped(why.clone());
        }
        let Some(engine) = &state.engine else {
            return Status::Starting;
        };
        let left = state.queue.len() + usize::from(state.reading);
        Status::Ready {
            engine: engine.clone(),
            progress: (left > 0).then_some((state.done, state.done + left)),
        }
    }
}

impl Drop for TextReader {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.wake.notify_one();
    }
}

fn run(
    root: PathBuf,
    engine: impl FnOnce() -> Result<Box<dyn OcrEngine>>,
    shared: &Shared,
    on_read: &dyn Fn(Option<i64>),
) -> Result<()> {
    // On Linux, the Tesseract processes it starts inherit this.
    if let Err(e) = set_current_thread_priority(ThreadPriority::Min) {
        tracing::debug!(error = ?e, "could not lower the text reader's priority");
    }
    let engine = engine()?;
    let mut library = Library::open_existing(root)?;
    let pending = library.without_recognized_text()?;
    tracing::info!(
        engine = engine.name(),
        pending = pending.len(),
        "reading text in screenshots"
    );
    {
        let mut state = shared.lock();
        // Captures that came in meanwhile are in both.
        let queued: HashSet<i64> = state.queue.iter().copied().collect();
        state
            .queue
            .extend(pending.into_iter().filter(|id| !queued.contains(id)));
        state.engine = Some(engine.name().to_owned());
    }
    on_read(None);

    let mut failures = 0;
    while let Some(id) = shared.next() {
        let start = Instant::now();
        let result = read(&mut library, &*engine, id);
        shared.finished_one();
        match result {
            Ok(()) => {
                failures = 0;
                tracing::debug!(id, elapsed = ?start.elapsed(), "text read");
                on_read(Some(id));
            }
            Err(e) => {
                // Not stored, so it is tried again the next time.
                tracing::warn!(error = %e, id, "could not read the text in a screenshot");
                if matches!(e, Error::Ocr(_)) {
                    failures += 1;
                    if failures >= MAX_FAILURES {
                        return Err(e);
                    }
                }
                on_read(None);
            }
        }
    }
    Ok(())
}

fn read(library: &mut Library, engine: &dyn OcrEngine, id: i64) -> Result<()> {
    let screenshot = match library.get(id) {
        // Deleted before its turn.
        Err(Error::ScreenshotNotFound(_)) => return Ok(()),
        other => other?,
    };
    // The text in videos isn't read.
    if screenshot.is_video() || library.recognized_text(id)?.is_some() {
        return Ok(());
    }
    let image = thumbs::read_image(&library.file_path(&screenshot))?;
    let found = engine.recognize(&image)?;
    match library.set_recognized_text(id, &found) {
        // Deleted while it was read.
        Err(Error::ScreenshotNotFound(_)) => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime};

    use pixelpouch_core::settings::ImageFormat;
    use pixelpouch_library::image::{Rgba, RgbaImage};
    use pixelpouch_library::{CaptureMode, NewCapture, RecognizedText, RecognizedWord};

    use super::*;

    /// "Reads" the width of an image; 13 is unlucky.
    struct Ruler;

    impl OcrEngine for Ruler {
        fn name(&self) -> &'static str {
            "ruler"
        }

        fn recognize(&self, image: &RgbaImage) -> Result<RecognizedText> {
            if image.width() == 13 {
                return Err(Error::Ocr("unlucky".into()));
            }
            Ok(RecognizedText {
                lines: vec![vec![RecognizedWord {
                    text: format!("w{}", image.width()),
                    left: 0,
                    top: 0,
                    width: 1,
                    height: 1,
                }]],
            })
        }
    }

    fn save(library: &Library, width: u32) -> i64 {
        let capture = NewCapture {
            image: RgbaImage::from_pixel(width, 4, Rgba([9, 9, 9, 255])),
            captured_at: SystemTime::UNIX_EPOCH + Duration::from_hours(490_000),
            mode: CaptureMode::Region,
            source_app: None,
            window_title: None,
        };
        library.save(&capture, ImageFormat::Png).expect("save").id
    }

    fn start(root: &Path) -> (TextReader, mpsc::Receiver<Option<i64>>) {
        let (tx, rx) = mpsc::channel();
        let reader = TextReader::spawn_with(
            root,
            || Ok(Box::new(Ruler)),
            move |id| {
                let _ = tx.send(id);
            },
        );
        (reader, rx)
    }

    /// The next `n` screenshots that were read.
    fn wait(rx: &mpsc::Receiver<Option<i64>>, n: usize) -> Vec<i64> {
        std::iter::from_fn(|| Some(rx.recv_timeout(Duration::from_secs(20)).expect("read")))
            .flatten()
            .take(n)
            .collect()
    }

    fn text(library: &Library, id: i64) -> Option<String> {
        library.recognized_text(id).expect("read").map(|t| t.text())
    }

    #[test]
    fn reads_the_library_and_then_new_captures() {
        let dir = tempfile::tempdir().expect("dir");
        let library = Library::open(dir.path()).expect("open");
        let old: Vec<i64> = (20..23).map(|w| save(&library, w)).collect();
        let (reader, rx) = start(dir.path());
        assert_eq!(wait(&rx, 3), [old[2], old[1], old[0]], "newest first");
        assert_eq!(text(&library, old[0]).as_deref(), Some("w20"));
        assert_eq!(
            reader.status(),
            Status::Ready {
                engine: "ruler".into(),
                progress: None
            }
        );
        let new = save(&library, 30);
        reader.read(new);
        assert_eq!(wait(&rx, 1), [new]);
        assert_eq!(text(&library, new).as_deref(), Some("w30"));
    }

    #[test]
    fn waits_while_paused_and_counts() {
        let dir = tempfile::tempdir().expect("dir");
        let library = Library::open(dir.path()).expect("open");
        let (reader, rx) = start(dir.path());
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(None));
        reader.set_paused(true);
        let ids = [save(&library, 5), save(&library, 6)];
        reader.read(ids[0]);
        reader.read(ids[1]);
        reader.read_all(&ids);
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(matches!(
            reader.status(),
            Status::Ready {
                progress: Some((0, 2)),
                ..
            }
        ));
        reader.set_paused(false);
        assert_eq!(wait(&rx, 2), [ids[1], ids[0]]);
    }

    #[test]
    fn a_bad_file_is_passed_over() {
        let dir = tempfile::tempdir().expect("dir");
        let library = Library::open(dir.path()).expect("open");
        let good = save(&library, 40);
        let bad = [save(&library, 13), save(&library, 41)];
        let file = library.file_path(&library.get(bad[1]).expect("get"));
        std::fs::write(file, "not an image").expect("write");
        let (reader, rx) = start(dir.path());
        assert_eq!(wait(&rx, 1), [good]);
        assert!(matches!(reader.status(), Status::Ready { .. }));
        assert_eq!(library.without_recognized_text().expect("left").len(), 2);
    }

    #[test]
    fn stops_without_an_engine_or_with_a_broken_one() {
        let dir = tempfile::tempdir().expect("dir");
        let library = Library::open(dir.path()).expect("open");
        let (tx, rx) = mpsc::channel();
        let reader = TextReader::spawn_with(
            dir.path(),
            || Err(Error::NoOcrEngine("nothing here".into())),
            move |id| {
                let _ = tx.send(id);
            },
        );
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(None));
        assert_eq!(reader.status(), Status::Stopped("nothing here".into()));

        for _ in 0..=MAX_FAILURES {
            save(&library, 13);
        }
        let (reader, rx) = start(dir.path());
        while rx.recv_timeout(Duration::from_secs(20)).is_ok() {}
        assert!(matches!(reader.status(), Status::Stopped(_)));
    }
}
