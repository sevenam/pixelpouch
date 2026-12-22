//! Saving captures on a background thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use image::RgbaImage;
use pixelpouch_core::settings::ImageFormat;

use crate::thumbs::ThumbKey;
use crate::{Library, NewCapture, Result, Screenshot};

/// The outcome of one [`Writer::save`].
#[derive(Debug)]
pub struct SaveResult {
    /// The capture that was saved, handed back so the caller can keep
    /// showing it without a copy.
    pub capture: NewCapture,
    pub result: Result<Screenshot>,
    /// Time from [`Writer::save`] to the file being on disk and indexed.
    pub elapsed: Duration,
    /// The saved capture's thumbnail, already in the thumbnail cache, so the
    /// library can show it without reading it back. `None` if the save
    /// failed or the thumbnail could not be made.
    pub thumbnail: Option<RgbaImage>,
}

struct Job {
    capture: NewCapture,
    format: ImageFormat,
    queued: Instant,
}

/// Saves captures into a library on its own thread, one at a time and in
/// the order they were handed over.
///
/// Dropping the writer waits for saves already queued to finish, so quitting
/// right after a capture doesn't lose it.
#[derive(Debug)]
pub struct Writer {
    root: PathBuf,
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// Starts a writer for the library at `root`. `on_done` runs on the
    /// writer's thread after each save.
    ///
    /// The library is opened on that thread; if it can't be, every save
    /// reports why (and tries to open it again first). It must have been
    /// opened once before, as the writer doesn't make a new one.
    pub fn spawn(
        root: impl Into<PathBuf>,
        on_done: impl Fn(SaveResult) + Send + 'static,
    ) -> std::io::Result<Self> {
        let root = root.into();
        let (tx, rx) = mpsc::channel::<Job>();
        let thread_root = root.clone();
        let thread = std::thread::Builder::new()
            .name("library-writer".into())
            .spawn(move || run(&thread_root, &rx, &on_done))?;
        Ok(Self {
            root,
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    /// The library folder this writer saves into.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Queues a capture to be saved in `format`. Returns at once.
    pub fn save(&self, capture: NewCapture, format: ImageFormat) {
        let job = Job {
            capture,
            format,
            queued: Instant::now(),
        };
        if let Some(tx) = &self.tx
            && tx.send(job).is_err()
        {
            tracing::error!("library writer thread is gone; capture not saved");
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Closing the channel ends the thread once the queue is empty.
        drop(self.tx.take());
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("library writer thread panicked");
        }
    }
}

fn run(root: &Path, rx: &mpsc::Receiver<Job>, on_done: &dyn Fn(SaveResult)) {
    let mut library = None;
    for job in rx {
        let result = match &mut library {
            Some(library) => Ok(&*library),
            slot @ None => Library::open_existing(root).map(|l| &*slot.insert(l)),
        }
        .and_then(|library: &Library| library.save(&job.capture, job.format));
        let elapsed = job.queued.elapsed();
        match &result {
            Ok(s) => tracing::info!(id = s.id, path = %s.path, ?elapsed, "capture saved"),
            Err(e) => tracing::warn!(error = %e, root = %root.display(), "could not save capture"),
        }
        // Made from the pixels in hand, so the library never has to decode
        // a new capture to show it. After the save, so it doesn't delay it.
        let thumbnail = match (&result, &library) {
            (Ok(saved), Some(library)) => library
                .thumbs()
                .store(&ThumbKey::of(saved), &job.capture.image)
                .inspect_err(|e| tracing::warn!(error = %e, "could not make thumbnail"))
                .ok(),
            _ => None,
        };
        on_done(SaveResult {
            capture: job.capture,
            result,
            elapsed,
            thumbnail,
        });
    }
}
