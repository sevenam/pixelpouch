//! Reads screenshots for the editor on a worker thread.
//!
//! The one focused in the grid, and the neighbours of the one being edited,
//! are read ahead, so that opening them and stepping through is instant.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::Instant;

use eframe::egui;
use pixelpouch_library::image::RgbaImage;
use pixelpouch_library::{Library, Screenshot, thumbs};

type Loaded = Result<RgbaImage, String>;

enum Slot {
    /// Waiting for the answer to this request.
    Loading(u64),
    Ready(Loaded),
}

#[derive(Debug)]
struct Request {
    number: u64,
    id: i64,
    path: PathBuf,
}

/// What the worker should read, most wanted first.
#[derive(Debug, Default)]
struct Wanted {
    queue: Vec<Request>,
    stop: bool,
}

/// Holds the images of a few screenshots, without their annotations.
pub struct ImageLoader {
    wanted: Arc<(Mutex<Wanted>, Condvar)>,
    done: mpsc::Receiver<(u64, i64, Loaded)>,
    slots: HashMap<i64, Slot>,
    requests: u64,
    has_worker: bool,
}

impl std::fmt::Debug for ImageLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageLoader")
            .field("images", &self.slots.len())
            .finish_non_exhaustive()
    }
}

impl ImageLoader {
    pub fn new(ctx: &egui::Context) -> Self {
        let wanted = Arc::new((Mutex::new(Wanted::default()), Condvar::new()));
        let (tx, done) = mpsc::channel();
        let ctx = ctx.clone();
        let shared = Arc::clone(&wanted);
        // Not joined at the end: a read in progress finishes on its own and
        // its result is dropped.
        let has_worker = std::thread::Builder::new()
            .name("image-loader".into())
            .spawn(move || worker(&ctx, &shared, &tx))
            .inspect_err(|e| tracing::error!(error = %e, "could not start the image loader"))
            .is_ok();
        Self {
            wanted,
            done,
            slots: HashMap::new(),
            requests: 0,
            has_worker,
        }
    }

    /// Forgets everything, for when files or ids changed.
    pub fn reset(&mut self) {
        self.slots.clear();
    }

    /// Asks for these screenshots, most wanted first, and forgets the images
    /// of any others.
    pub fn want(&mut self, library: &Library, items: &[&Screenshot]) {
        let files = items.iter().map(|s| (s.id, library.file_path(s)));
        self.want_files(files.collect());
    }

    fn want_files(&mut self, files: Vec<(i64, PathBuf)>) {
        self.receive();
        self.slots
            .retain(|id, _| files.iter().any(|(wanted, _)| wanted == id));
        if !self.has_worker {
            for (id, _) in files {
                let error = Err("the image loader could not start".to_owned());
                self.slots.insert(id, Slot::Ready(error));
            }
            return;
        }
        let (lock, condvar) = &*self.wanted;
        let mut wanted = lock.lock().unwrap_or_else(PoisonError::into_inner);
        // What is no longer wanted is dropped, so it isn't read for nothing.
        let mut waiting = std::mem::take(&mut wanted.queue);
        for (id, path) in files {
            match self.slots.get(&id) {
                Some(Slot::Ready(_)) => {}
                Some(Slot::Loading(number)) => {
                    // Not there if the worker is at it.
                    if let Some(i) = waiting.iter().position(|r| r.number == *number) {
                        wanted.queue.push(waiting.swap_remove(i));
                    }
                }
                None => {
                    self.requests += 1;
                    let number = self.requests;
                    self.slots.insert(id, Slot::Loading(number));
                    wanted.queue.push(Request { number, id, path });
                }
            }
        }
        if !wanted.queue.is_empty() {
            condvar.notify_one();
        }
    }

    /// Hands over the image of a screenshot, or why it can't be read, once
    /// that is known.
    pub fn take(&mut self, id: i64) -> Option<Loaded> {
        self.receive();
        match self.slots.remove(&id)? {
            Slot::Ready(loaded) => Some(loaded),
            loading @ Slot::Loading(_) => {
                self.slots.insert(id, loading);
                None
            }
        }
    }

    fn receive(&mut self) {
        while let Ok((number, id, loaded)) = self.done.try_recv() {
            // Else it isn't wanted any more, or was asked for anew since.
            if let Some(slot @ Slot::Loading(_)) = self.slots.get_mut(&id)
                && matches!(slot, Slot::Loading(n) if *n == number)
            {
                *slot = Slot::Ready(loaded);
            }
        }
    }
}

impl Drop for ImageLoader {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.wanted;
        lock.lock().unwrap_or_else(PoisonError::into_inner).stop = true;
        condvar.notify_one();
    }
}

fn worker(
    ctx: &egui::Context,
    wanted: &(Mutex<Wanted>, Condvar),
    tx: &mpsc::Sender<(u64, i64, Loaded)>,
) {
    let (lock, condvar) = wanted;
    loop {
        let Request { number, id, path } = {
            let mut w = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if w.stop {
                    return;
                }
                if !w.queue.is_empty() {
                    break w.queue.remove(0);
                }
                w = condvar.wait(w).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let start = Instant::now();
        let loaded = thumbs::read_image(&path).map_err(|e| e.to_string());
        tracing::debug!(id, elapsed = ?start.elapsed(), "image read");
        if tx.send((number, id, loaded)).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn wait_for(loader: &mut ImageLoader, id: i64) -> Loaded {
        let start = Instant::now();
        loop {
            if let Some(loaded) = loader.take(id) {
                return loaded;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{id} never came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Files with images as wide as their id.
    fn files(dir: &std::path::Path, ids: std::ops::Range<u32>) -> Vec<(i64, PathBuf)> {
        ids.map(|id| {
            let path = dir.join(format!("{id}.png"));
            RgbaImage::new(id, 1).save(&path).expect("save");
            (i64::from(id), path)
        })
        .collect()
    }

    #[test]
    fn stepping_on_before_images_are_read_loses_none() {
        let dir = tempfile::tempdir().expect("temp dir");
        let files = files(dir.path(), 1..40);
        let mut loader = ImageLoader::new(&egui::Context::default());
        for three in files.windows(3) {
            loader.want_files(three.to_vec());
        }
        for id in 37..40 {
            assert_eq!(
                i64::from(wait_for(&mut loader, id).expect("read").width()),
                id
            );
        }
        assert!(loader.take(1).is_none());
    }

    #[test]
    fn a_reset_drops_what_was_on_its_way() {
        let dir = tempfile::tempdir().expect("temp dir");
        let files = files(dir.path(), 1..3);
        let mut loader = ImageLoader::new(&egui::Context::default());
        loader.want_files(vec![files[0].clone()]);
        loader.reset();
        // The same id is another file now, as after rebuilding the index.
        loader.want_files(vec![(1, files[1].1.clone())]);
        assert_eq!(wait_for(&mut loader, 1).expect("read").width(), 2);
    }

    #[test]
    fn an_unreadable_file_says_so() {
        let mut loader = ImageLoader::new(&egui::Context::default());
        loader.want_files(vec![(1, "/nowhere/1.png".into())]);
        assert!(wait_for(&mut loader, 1).is_err());
    }
}
