//! Thumbnail textures for the library grid.
//!
//! Workers ([`ThumbPool`]) load or make thumbnails off the UI thread and
//! upload them as textures; the UI asks for what is on screen every frame
//! and paints a placeholder until it arrives. Textures are kept in an LRU
//! with a byte budget, so memory stays bounded however large the library.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, mpsc};

use eframe::egui;
use pixelpouch_library::Record;
use pixelpouch_library::image::RgbaImage;
use pixelpouch_library::thumbs::{ThumbCache, ThumbKey, ThumbPool, ThumbRequest};

/// GPU memory the thumbnail textures may use. At the largest thumbnail
/// size that is about 300 of them: several screens of grid.
pub const DEFAULT_BUDGET: usize = 128 * 1024 * 1024;
/// What a failed thumbnail is counted as, so failures are evicted too.
const FAILED_COST: usize = 1024;

enum Slot {
    Ready(egui::TextureHandle),
    /// The screenshot couldn't be read; not asked for again until evicted.
    Failed,
}

struct Entry {
    slot: Slot,
    bytes: usize,
    /// The frame it was last asked for in.
    last_used: u64,
}

type Done = (ThumbKey, Result<egui::TextureHandle, String>);

/// The textures of one library's thumbnails.
pub struct Thumbnails {
    root: std::path::PathBuf,
    pool: Option<ThumbPool>,
    done: mpsc::Receiver<Done>,
    entries: HashMap<ThumbKey, Entry>,
    bytes: usize,
    budget: usize,
    frame: u64,
}

impl std::fmt::Debug for Thumbnails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbnails")
            .field("root", &self.root)
            .field("entries", &self.entries.len())
            .field("bytes", &self.bytes)
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

fn texture(ctx: &egui::Context, key: &ThumbKey, image: &RgbaImage) -> egui::TextureHandle {
    let color = egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    );
    ctx.load_texture(
        format!("thumb-{key:?}"),
        color,
        egui::TextureOptions::LINEAR,
    )
}

impl Thumbnails {
    /// Starts the workers for the library at `root`. Without them (if no
    /// thread could be started) every thumbnail stays a placeholder.
    pub fn new(ctx: &egui::Context, root: &Path, budget: usize) -> Self {
        let (tx, done) = mpsc::channel::<Done>();
        let tx = Mutex::new(tx);
        let worker_ctx = ctx.clone();
        let pool = ThumbPool::spawn(
            &ThumbCache::new(root),
            ThumbPool::default_threads(),
            move |r| {
                // Uploading from the worker keeps the conversion off the UI
                // thread; egui sends the texture to the GPU next frame.
                let result = r
                    .result
                    .map(|image| texture(&worker_ctx, &r.key, &image))
                    .map_err(|e| e.to_string());
                let sent = tx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send((r.key, result));
                if sent.is_ok() {
                    worker_ctx.request_repaint();
                }
            },
        )
        .inspect_err(|e| tracing::error!(error = %e, "could not start thumbnail workers"))
        .ok();
        Self {
            root: root.to_path_buf(),
            pool,
            done,
            entries: HashMap::new(),
            bytes: 0,
            budget,
            frame: 0,
        }
    }

    /// Call once per frame before [`Thumbnails::get`]: takes in finished
    /// thumbnails.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
        while let Ok((key, result)) = self.done.try_recv() {
            let slot = match result {
                Ok(texture) => Slot::Ready(texture),
                Err(e) => {
                    tracing::debug!(error = %e, "thumbnail failed");
                    Slot::Failed
                }
            };
            self.insert(key, slot);
        }
    }

    /// Call once per frame after the grid is drawn: drops the least recently
    /// shown textures over the budget. What was shown this frame is kept
    /// even over budget, so a huge window never flickers.
    pub fn end_frame(&mut self) {
        if self.bytes <= self.budget {
            return;
        }
        let mut old: Vec<(u64, ThumbKey)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.last_used < self.frame)
            .map(|(k, e)| (e.last_used, k.clone()))
            .collect();
        old.sort_unstable_by_key(|(used, _)| *used);
        let before = self.entries.len();
        for (_, key) in old {
            if self.bytes <= self.budget {
                break;
            }
            if let Some(entry) = self.entries.remove(&key) {
                self.bytes -= entry.bytes;
            }
        }
        tracing::trace!(
            evicted = before - self.entries.len(),
            kept = self.entries.len(),
            bytes = self.bytes,
            "thumbnails evicted"
        );
    }

    fn insert(&mut self, key: ThumbKey, slot: Slot) {
        let bytes = match &slot {
            Slot::Ready(texture) => texture.byte_size(),
            Slot::Failed => FAILED_COST,
        };
        let entry = Entry {
            slot,
            bytes,
            // Just arrived, so likely still on screen.
            last_used: self.frame,
        };
        self.bytes += bytes;
        if let Some(old) = self.entries.insert(key, entry) {
            self.bytes -= old.bytes;
        }
    }

    /// Adds a thumbnail made elsewhere: the writer makes one for each new
    /// capture.
    pub fn insert_image(&mut self, ctx: &egui::Context, record: &Record, image: &RgbaImage) {
        let key = ThumbKey::of(record);
        let texture = texture(ctx, &key, image);
        self.insert(key, Slot::Ready(texture));
    }

    /// `record`'s thumbnail if it is ready; otherwise asks the workers for
    /// it (again, which moves it to the front of their queue) and returns
    /// `None`. `Err` if it can't be made.
    pub fn get(&mut self, record: &Record) -> Result<Option<&egui::TextureHandle>, ()> {
        let key = ThumbKey::of(record);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = self.frame;
            return match &entry.slot {
                Slot::Ready(texture) => Ok(Some(texture)),
                Slot::Failed => Err(()),
            };
        }
        if let Some(pool) = &self.pool {
            pool.request(ThumbRequest::new(&self.root, record));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant, SystemTime};

    use pixelpouch_library::CaptureMode;

    use super::*;

    fn record(i: usize) -> Record {
        Record {
            path: format!("{i}.png"),
            captured_at: SystemTime::UNIX_EPOCH,
            width: 1,
            height: 1,
            file_size: 1,
            source_app: None,
            window_title: None,
            mode: CaptureMode::Region,
            content_hash: format!("{i:08x}"),
            favourite: false,
            edited_at: None,
            category: None,
            duration: None,
        }
    }

    #[test]
    fn textures_stay_within_budget_keeping_what_is_on_screen() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().expect("dir");
        let image = RgbaImage::new(100, 100);
        let one = 100 * 100 * 4;
        let mut thumbs = Thumbnails::new(&ctx, dir.path(), 5 * one);
        // Ten frames, each showing two new thumbnails.
        for frame in 0..10 {
            thumbs.begin_frame();
            for i in [frame * 2, frame * 2 + 1] {
                thumbs.insert_image(&ctx, &record(i), &image);
                assert!(thumbs.get(&record(i)).expect("ok").is_some());
            }
            thumbs.end_frame();
            assert!(thumbs.bytes <= 5 * one, "frame {frame}: {}", thumbs.bytes);
        }
        // The newest are kept, the oldest went first.
        assert!(thumbs.entries.contains_key(&ThumbKey::of(&record(19))));
        assert!(!thumbs.entries.contains_key(&ThumbKey::of(&record(0))));

        // More on screen than the budget allows: nothing shown is dropped.
        thumbs.begin_frame();
        for i in 100..108 {
            thumbs.insert_image(&ctx, &record(i), &image);
            thumbs.get(&record(i)).expect("ok");
        }
        thumbs.end_frame();
        assert_eq!(thumbs.entries.len(), 8);
    }

    #[test]
    fn missing_thumbnails_arrive_from_the_workers() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().expect("dir");
        RgbaImage::from_pixel(800, 600, image::Rgba([1, 2, 3, 255]))
            .save(dir.path().join("0.png"))
            .expect("save");
        let mut thumbs = Thumbnails::new(&ctx, dir.path(), DEFAULT_BUDGET);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            thumbs.begin_frame();
            if let Some(texture) = thumbs.get(&record(0)).expect("ok") {
                assert_eq!(texture.size(), [384, 288]);
                break;
            }
            assert!(Instant::now() < deadline, "no thumbnail");
            std::thread::sleep(Duration::from_millis(10));
        }
        // A file that isn't there fails once and is not asked for again.
        loop {
            thumbs.begin_frame();
            if thumbs.get(&record(1)).is_err() {
                break;
            }
            assert!(Instant::now() < deadline, "no failure");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
