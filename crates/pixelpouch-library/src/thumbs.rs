//! Thumbnails: a disk cache of small copies of each screenshot, and a pool
//! of worker threads that fills it.
//!
//! Thumbnails live in `.pixelpouch/thumbs/<size>/<ab>/<hash>[_e<ms>].<ext>`
//! inside the library, where `<hash>` is the screenshot's content hash (so
//! identical files share one thumbnail) and `_e<ms>` is the time of its last
//! edit, so an edited screenshot gets a new thumbnail instead of its stale
//! one. Opaque thumbnails are JPEG, those with transparency PNG.
//!
//! Nothing here is precious: deleting the `thumbs` folder (or any file in
//! it) is safe, and whatever is missing is made again from the screenshot
//! the next time it is asked for.

use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use image::{ExtendedColorType, ImageEncoder as _, RgbaImage};

use crate::{Error, INDEX_DIR, Record, Result, to_millis};

/// Folder inside [`INDEX_DIR`] that holds the thumbnail cache.
pub const THUMBS_DIR: &str = "thumbs";
/// Thumbnails fit inside a square of this many pixels, keeping their aspect
/// ratio; screenshots smaller than that are kept at their own size. Large
/// enough for a generous grid cell on a 2× display.
pub const THUMB_SIZE: u32 = 384;
/// JPEG quality of opaque thumbnails, 1–100.
const JPEG_QUALITY: u8 = 85;
/// Requests beyond this many are dropped, oldest first: when the grid is
/// scrolled fast, what scrolled past no longer matters.
const MAX_QUEUED: usize = 512;

/// Which thumbnail a screenshot needs: what its pixels are, and whether and
/// when it was edited.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    content_hash: String,
    edited_at: Option<i64>,
}

impl ThumbKey {
    /// The thumbnail that shows `record` as it is now.
    #[must_use]
    pub fn of(record: &Record) -> Self {
        Self {
            content_hash: record.content_hash.clone(),
            edited_at: record.edited_at.map(to_millis),
        }
    }

    /// The file name without extension. Hashes are hex, so it is always a
    /// safe name; anything else is made safe just in case.
    fn stem(&self) -> String {
        let mut stem: String = self
            .content_hash
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        if stem.is_empty() {
            stem.push('_');
        }
        if let Some(ms) = self.edited_at {
            let _ = write!(stem, "_e{ms}");
        }
        stem
    }
}

/// What a worker is asked to make: the thumbnail `key` for the screenshot
/// file at `source`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbRequest {
    pub key: ThumbKey,
    /// Absolute path of the screenshot.
    pub source: PathBuf,
}

impl ThumbRequest {
    /// A request for `record`'s thumbnail, in the library at `root`.
    #[must_use]
    pub fn new(root: &Path, record: &Record) -> Self {
        Self {
            key: ThumbKey::of(record),
            source: crate::layout::absolute(root, &record.path),
        }
    }
}

/// The thumbnail folder of one library.
#[derive(Debug, Clone)]
pub struct ThumbCache {
    dir: PathBuf,
}

/// Distinguishes the temporary files of concurrent writes.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

impl ThumbCache {
    /// The cache of the library at `root`. Nothing is created until a
    /// thumbnail is stored.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            dir: root
                .join(INDEX_DIR)
                .join(THUMBS_DIR)
                .join(THUMB_SIZE.to_string()),
        }
    }

    /// Where the thumbnails of one content hash go.
    fn bucket(&self, content_hash: &str) -> PathBuf {
        let prefix: String = content_hash
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(2)
            .collect();
        self.dir.join(if prefix.is_empty() { "_" } else { &prefix })
    }

    fn path(&self, key: &ThumbKey, ext: &str) -> PathBuf {
        self.bucket(&key.content_hash)
            .join(format!("{}.{ext}", key.stem()))
    }

    /// The cached thumbnail for `key`, if there is a readable one. A file
    /// that can't be decoded is removed, so it gets made again.
    #[must_use]
    pub fn load(&self, key: &ThumbKey) -> Option<RgbaImage> {
        for ext in ["jpg", "png"] {
            let path = self.path(key, ext);
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    tracing::debug!(error = %e, path = %path.display(), "could not read thumbnail");
                    continue;
                }
            };
            match image::load_from_memory(&bytes) {
                Ok(image) => return Some(image.into_rgba8()),
                Err(e) => {
                    tracing::warn!(error = %e, path = %path.display(), "removing unreadable thumbnail");
                    let _ = fs::remove_file(&path);
                }
            }
        }
        None
    }

    /// Makes `key`'s thumbnail from the full-size `image`, writes it to the
    /// cache and returns it. The thumbnail is still returned if it could not
    /// be written; the cache is only a cache.
    pub fn store(&self, key: &ThumbKey, image: &RgbaImage) -> Result<RgbaImage> {
        let thumb = downscale(image, THUMB_SIZE)?;
        if let Err(e) = self.write(key, &thumb) {
            tracing::warn!(error = %e, dir = %self.dir.display(), "could not write thumbnail");
        }
        Ok(thumb)
    }

    /// The thumbnail for `request`: from the cache, else made from the
    /// screenshot (and cached).
    pub fn get_or_create(&self, request: &ThumbRequest) -> Result<RgbaImage> {
        if let Some(thumb) = self.load(&request.key) {
            return Ok(thumb);
        }
        let image = render_source(&request.source)?;
        self.store(&request.key, &image)
    }

    fn write(&self, key: &ThumbKey, thumb: &RgbaImage) -> Result<()> {
        let opaque = thumb.pixels().all(|p| p.0[3] == u8::MAX);
        let (ext, bytes) = if opaque {
            ("jpg", encode_jpeg(thumb)?)
        } else {
            ("png", encode_png(thumb)?)
        };
        let path = self.path(key, ext);
        let dir = path.parent().unwrap_or(&self.dir);
        fs::create_dir_all(dir)?;
        // Write beside it and rename into place, so a reader never sees half
        // a file. Two writers of the same thumbnail write the same bytes, so
        // whichever rename lands last is fine.
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{}.{}-{n}.part", key.stem(), std::process::id()));
        let result = (|| {
            fs::File::create(&tmp)?.write_all(&bytes)?;
            fs::rename(&tmp, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        Ok(result?)
    }

    /// Removes the thumbnail for `key`, which nothing shows any more.
    pub(crate) fn forget(&self, key: &ThumbKey) {
        for ext in ["jpg", "png"] {
            // At worst it takes up some space.
            let _ = fs::remove_file(self.path(key, ext));
        }
    }

    /// Removes every thumbnail of `content_hash`, edited or not.
    pub fn remove(&self, content_hash: &str) -> Result<()> {
        let bucket = self.bucket(content_hash);
        let stem = ThumbKey {
            content_hash: content_hash.to_owned(),
            edited_at: None,
        }
        .stem();
        let entries = match fs::read_dir(&bucket) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let rest = name.strip_prefix(stem.as_str()).unwrap_or_default();
            if rest.starts_with('.') || rest.starts_with("_e") {
                match fs::remove_file(entry.path()) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }
}

/// A screenshot as it looks: the file with its annotations drawn in,
/// and cropped. This is
/// what thumbnails and copies are made from. For a video, a picture from it.
pub fn render_source(path: &Path) -> Result<RgbaImage> {
    let name = path.file_name().unwrap_or_default();
    if pixelpouch_video::is_video_name(&name.to_string_lossy()) {
        return pixelpouch_video::frame(path);
    }
    let mut image = read_image(path)?;
    match crate::annotations::read(path) {
        Ok(document) => pixelpouch_editor::render::flatten(&mut image, &document),
        Err(e) => {
            tracing::warn!(error = %e, "showing a screenshot without annotations");
            tracing::debug!(path = %path.display(), "shown without annotations");
        }
    }
    Ok(image)
}

/// The image in a screenshot's file, without its annotations and not cropped.
pub fn read_image(path: &Path) -> Result<RgbaImage> {
    let image = image::ImageReader::open(path)?
        .with_guessed_format()?
        .decode()
        .map_err(|e| Error::Image(e.to_string()))?;
    Ok(image.into_rgba8())
}

/// Scales `image` down to fit inside a `max` × `max` square, keeping its
/// aspect ratio, with a Lanczos filter. Images already small enough are
/// returned as they are.
pub fn downscale(image: &RgbaImage, max: u32) -> Result<RgbaImage> {
    let (w, h) = image.dimensions();
    let (tw, th) = fit(w, h, max);
    if (tw, th) == (w, h) {
        return Ok(image.clone());
    }
    let mut thumb = RgbaImage::new(tw, th);
    // Weighting by alpha keeps transparent pixels' colour from bleeding in;
    // it costs time, so only when there is transparency.
    let opaque = image.pixels().all(|p| p.0[3] == u8::MAX);
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(!opaque);
    Resizer::new()
        .resize(image, &mut thumb, &options)
        .map_err(|e| Error::Image(e.to_string()))?;
    Ok(thumb)
}

/// The size of a `w` × `h` image scaled to fit in `max` × `max`, never up
/// and never below one pixel.
#[must_use]
pub fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    if w <= max && h <= max {
        return (w, h);
    }
    let scale = f64::from(max) / f64::from(w.max(h));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let scaled = |v: u32| ((f64::from(v) * scale).round() as u32).clamp(1, max);
    (scaled(w), scaled(h))
}

fn encode_jpeg(thumb: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let w = u16::try_from(thumb.width()).map_err(|_| Error::Image("thumbnail too wide".into()))?;
    let h = u16::try_from(thumb.height()).map_err(|_| Error::Image("thumbnail too tall".into()))?;
    jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY)
        .encode(thumb.as_raw(), w, h, jpeg_encoder::ColorType::Rgba)
        .map_err(|e| Error::Image(e.to_string()))?;
    Ok(out)
}

fn encode_png(thumb: &RgbaImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            thumb.as_raw(),
            thumb.width(),
            thumb.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| Error::Image(e.to_string()))?;
    Ok(out)
}

/// A finished thumbnail request.
#[derive(Debug)]
pub struct ThumbResult {
    pub key: ThumbKey,
    pub result: Result<RgbaImage>,
}

#[derive(Debug, Default)]
struct Queue {
    /// Newest at the back; workers take from the back, so what was asked
    /// for last (what is on screen now) is made first.
    jobs: VecDeque<ThumbRequest>,
    /// Keys queued or being made, so a key is never made twice at once.
    pending: HashSet<ThumbKey>,
    shutdown: bool,
}

#[derive(Debug, Default)]
struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

/// Worker threads that load thumbnails from the cache, or make them, off
/// the UI thread.
///
/// Ask with [`ThumbPool::request`] as often as you like (every frame, for
/// everything visible, is the intended use): asking again for a key that is
/// already queued just moves it to the front.
#[derive(Debug)]
pub struct ThumbPool {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl ThumbPool {
    /// Starts `threads` workers for `cache`. `on_done` runs on a worker
    /// after each request.
    pub fn spawn(
        cache: &ThumbCache,
        threads: usize,
        on_done: impl Fn(ThumbResult) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let on_done = Arc::new(on_done);
        let mut pool = Self {
            shared: Arc::clone(&shared),
            threads: Vec::new(),
        };
        for i in 0..threads.max(1) {
            let shared = Arc::clone(&shared);
            let cache = cache.clone();
            let on_done = Arc::clone(&on_done);
            // On failure, dropping `pool` stops the threads already started.
            let thread = std::thread::Builder::new()
                .name(format!("thumbnails-{i}"))
                .spawn(move || work(&shared, &cache, &*on_done))?;
            pool.threads.push(thread);
        }
        Ok(pool)
    }

    /// A sensible number of workers: leave a core for the UI, and don't
    /// flood a slow disk.
    #[must_use]
    pub fn default_threads() -> usize {
        std::thread::available_parallelism()
            .map_or(2, |n| n.get().saturating_sub(1))
            .clamp(1, 4)
    }

    /// Asks for a thumbnail. Returns at once; the result goes to `on_done`.
    pub fn request(&self, request: ThumbRequest) {
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if queue.pending.contains(&request.key) {
            // Queued already: move it to the front. Being made: nothing to do.
            if let Some(i) = queue.jobs.iter().rposition(|j| j.key == request.key)
                && let Some(job) = queue.jobs.remove(i)
            {
                queue.jobs.push_back(job);
            }
            return;
        }
        queue.pending.insert(request.key.clone());
        queue.jobs.push_back(request);
        while queue.jobs.len() > MAX_QUEUED {
            if let Some(dropped) = queue.jobs.pop_front() {
                queue.pending.remove(&dropped.key);
            }
        }
        drop(queue);
        self.shared.wake.notify_one();
    }

    /// Drops every request not yet started.
    pub fn clear(&self) {
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Queue { jobs, pending, .. } = &mut *queue;
        for job in jobs.drain(..) {
            pending.remove(&job.key);
        }
    }

    /// How many requests are waiting for a worker.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .jobs
            .len()
    }
}

impl Drop for ThumbPool {
    fn drop(&mut self) {
        {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            queue.shutdown = true;
            queue.jobs.clear();
        }
        self.shared.wake.notify_all();
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                tracing::error!("thumbnail worker panicked");
            }
        }
    }
}

fn work(shared: &Shared, cache: &ThumbCache, on_done: &dyn Fn(ThumbResult)) {
    loop {
        let request = {
            let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if queue.shutdown {
                    return;
                }
                if let Some(job) = queue.jobs.pop_back() {
                    break job;
                }
                queue = shared
                    .wake
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let result = cache.get_or_create(&request);
        if let Err(e) = &result {
            tracing::debug!(error = %e, source = %request.source.display(), "no thumbnail");
        }
        shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending
            .remove(&request.key);
        on_done(ThumbResult {
            key: request.key,
            result,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime};

    use image::Rgba;

    use super::*;
    use crate::CaptureMode;

    fn record(hash: &str, path: &str) -> Record {
        Record {
            path: path.to_owned(),
            captured_at: SystemTime::UNIX_EPOCH,
            width: 1,
            height: 1,
            file_size: 1,
            source_app: None,
            window_title: None,
            mode: CaptureMode::Region,
            content_hash: hash.to_owned(),
            favourite: false,
            edited_at: None,
            category: None,
            duration: None,
        }
    }

    fn gradient(w: u32, h: u32, alpha: u8) -> RgbaImage {
        #[allow(clippy::cast_possible_truncation)]
        RgbaImage::from_fn(w, h, |x, y| {
            Rgba([(x % 256) as u8, (y % 256) as u8, 128, alpha])
        })
    }

    #[test]
    fn fit_keeps_aspect_and_never_upscales() {
        assert_eq!(fit(3840, 2160, 384), (384, 216));
        assert_eq!(fit(1080, 1920, 384), (216, 384));
        assert_eq!(fit(300, 200, 384), (300, 200));
        assert_eq!(fit(10_000, 3, 384), (384, 1));
        assert_eq!(fit(384, 384, 384), (384, 384));
    }

    #[test]
    fn downscale_fits_the_box() {
        let thumb = downscale(&gradient(1920, 1080, 255), THUMB_SIZE).expect("downscale");
        assert_eq!(thumb.dimensions(), (384, 216));
        let small = gradient(20, 10, 255);
        assert_eq!(downscale(&small, THUMB_SIZE).expect("small"), small);
    }

    #[test]
    fn transparent_areas_do_not_bleed_colour() {
        // Left half opaque grey, right half transparent red.
        let image = RgbaImage::from_fn(800, 100, |x, _| {
            if x < 400 {
                Rgba([100, 100, 100, 255])
            } else {
                Rgba([255, 0, 0, 0])
            }
        });
        let thumb = downscale(&image, 200).expect("downscale");
        let edge = thumb.get_pixel(99, 10);
        assert!(edge.0[3] > 0);
        assert!(edge.0[0].abs_diff(100) < 8, "{edge:?}");
    }

    #[test]
    fn store_then_load_round_trips_and_picks_the_format() {
        let dir = tempfile::tempdir().expect("dir");
        let cache = ThumbCache::new(dir.path());
        let opaque = ThumbKey::of(&record("aa11", "a.png"));
        let clear = ThumbKey::of(&record("bb22", "b.png"));
        cache
            .store(&opaque, &gradient(800, 600, 255))
            .expect("opaque");
        cache.store(&clear, &gradient(800, 600, 90)).expect("clear");
        assert!(cache.path(&opaque, "jpg").exists());
        assert!(cache.path(&clear, "png").exists());
        assert_eq!(cache.load(&opaque).expect("load").dimensions(), (384, 288));
        let back = cache.load(&clear).expect("load");
        assert_eq!(back.get_pixel(5, 5).0[3], 90, "PNG keeps alpha");
    }

    #[test]
    fn missing_cache_is_regenerated_from_the_file() {
        let dir = tempfile::tempdir().expect("dir");
        let source = dir.path().join("shot.png");
        gradient(1000, 500, 255).save(&source).expect("save");
        let cache = ThumbCache::new(dir.path());
        let request = ThumbRequest {
            key: ThumbKey::of(&record("cc33", "shot.png")),
            source,
        };
        assert_eq!(
            cache.get_or_create(&request).expect("make").dimensions(),
            (384, 192)
        );
        assert!(cache.load(&request.key).is_some());

        fs::remove_dir_all(dir.path().join(INDEX_DIR)).expect("rm");
        assert!(cache.load(&request.key).is_none());
        assert_eq!(
            cache.get_or_create(&request).expect("again").dimensions(),
            (384, 192)
        );
        assert!(cache.load(&request.key).is_some());
    }

    #[test]
    fn corrupt_thumbnail_is_replaced() {
        let dir = tempfile::tempdir().expect("dir");
        let source = dir.path().join("shot.png");
        gradient(500, 500, 255).save(&source).expect("save");
        let cache = ThumbCache::new(dir.path());
        let request = ThumbRequest {
            key: ThumbKey::of(&record("dd44", "shot.png")),
            source,
        };
        let path = cache.path(&request.key, "jpg");
        fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
        fs::write(&path, b"not an image").expect("write");
        assert!(cache.load(&request.key).is_none());
        assert!(!path.exists());
        cache.get_or_create(&request).expect("make");
        assert!(cache.load(&request.key).is_some());
    }

    #[test]
    fn edits_get_their_own_thumbnail_and_remove_takes_all() {
        let dir = tempfile::tempdir().expect("dir");
        let cache = ThumbCache::new(dir.path());
        let mut r = record("ee55", "e.png");
        let original = ThumbKey::of(&r);
        r.edited_at = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(5));
        let edited = ThumbKey::of(&r);
        assert_ne!(original, edited);
        let other = ThumbKey::of(&record("ee5566", "f.png"));
        for key in [&original, &edited, &other] {
            cache.store(key, &gradient(10, 10, 255)).expect("store");
        }
        cache.remove("ee55").expect("remove");
        assert!(cache.load(&original).is_none());
        assert!(cache.load(&edited).is_none());
        assert!(
            cache.load(&other).is_some(),
            "a longer hash is another file"
        );
    }

    #[test]
    fn unreadable_source_is_an_error() {
        let dir = tempfile::tempdir().expect("dir");
        let source = dir.path().join("broken.png");
        fs::write(&source, b"nope").expect("write");
        let cache = ThumbCache::new(dir.path());
        let request = ThumbRequest {
            key: ThumbKey::of(&record("ff66", "broken.png")),
            source,
        };
        assert!(cache.get_or_create(&request).is_err());
        let gone = ThumbRequest {
            source: dir.path().join("gone.png"),
            ..request
        };
        assert!(cache.get_or_create(&gone).is_err());
    }

    #[test]
    fn pool_makes_each_requested_thumbnail_once() {
        let dir = tempfile::tempdir().expect("dir");
        let mut requests = Vec::new();
        for i in 0..12 {
            let name = format!("{i}.png");
            gradient(600, 400, 255)
                .save(dir.path().join(&name))
                .expect("save");
            requests.push(ThumbRequest::new(
                dir.path(),
                &record(&format!("{i:04x}"), &name),
            ));
        }
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let pool = ThumbPool::spawn(&ThumbCache::new(dir.path()), 3, move |r| {
            let _ = tx.lock().expect("lock").send(r);
        })
        .expect("spawn");
        for _ in 0..3 {
            for request in &requests {
                pool.request(request.clone());
            }
        }
        let mut done = HashSet::new();
        while done.len() < requests.len() {
            let r = rx.recv_timeout(Duration::from_secs(10)).expect("result");
            assert_eq!(r.result.expect("thumb").dimensions(), (384, 256));
            done.insert(r.key);
        }
        drop(pool);
        assert!(ThumbCache::new(dir.path()).load(&requests[0].key).is_some());
    }

    #[test]
    fn pool_serves_the_latest_request_first_and_drops_old_ones() {
        let shared = Shared::default();
        let pool = ThumbPool {
            shared: Arc::new(shared),
            threads: Vec::new(),
        };
        let req = |i: usize| ThumbRequest {
            key: ThumbKey::of(&record(&format!("{i:x}"), "x.png")),
            source: PathBuf::from("x.png"),
        };
        for i in 0..MAX_QUEUED + 10 {
            pool.request(req(i));
        }
        assert_eq!(pool.queued(), MAX_QUEUED);
        // Asking again for an old one moves it to the front.
        pool.request(req(20));
        let queue = pool.shared.queue.lock().expect("lock");
        assert_eq!(queue.jobs.back().expect("job").key, req(20).key);
        assert!(!queue.pending.contains(&req(0).key), "oldest dropped");
        assert_eq!(queue.pending.len(), MAX_QUEUED);
        drop(queue);
        pool.clear();
        assert_eq!(pool.queued(), 0);
        assert!(pool.shared.queue.lock().expect("lock").pending.is_empty());
    }
}
