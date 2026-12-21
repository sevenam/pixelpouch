//! Times thumbnails (#12): making one on capture from the pixels in hand,
//! making one lazily from a file, and loading one from the cache.
//!
//! ```sh
//! cargo run --release -p pixelpouch-library --example thumb_bench [WIDTH HEIGHT]
//! ```

use std::time::{Duration, Instant, SystemTime};

use image::{Rgba, RgbaImage};
use pixelpouch_core::settings::ImageFormat;
use pixelpouch_library::thumbs::{ThumbKey, ThumbRequest};
use pixelpouch_library::{CaptureMode, Library, NewCapture};

const RUNS: usize = 7;

fn screenshot_like(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        let panel = (x / 320 + y / 240) % 3;
        let text = (y % 24 < 12) && ((x * 7 + y * 3) % 11 < 4) && (x % 320 > 40);
        if text {
            return Rgba([30, 30, 30, 255]);
        }
        #[allow(clippy::cast_possible_truncation)]
        let shade = ((x + y) % 256) as u8;
        match panel {
            0 => Rgba([245, 245, 245, 255]),
            1 => Rgba([shade, 120, 200, 255]),
            _ => Rgba([40, 44, 52, 255]),
        }
    })
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

fn main() -> pixelpouch_library::Result<()> {
    let mut args = std::env::args().skip(1).map(|a| a.parse::<u32>());
    let w = args.next().and_then(Result::ok).unwrap_or(3840);
    let h = args.next().and_then(Result::ok).unwrap_or(2160);

    let dir = tempfile::tempdir()?;
    let lib = Library::open(dir.path())?;
    let image = screenshot_like(w, h);
    let cache = lib.thumbs();

    for format in ImageFormat::ALL {
        let saved = lib.save(
            &NewCapture {
                image: image.clone(),
                captured_at: SystemTime::now(),
                mode: CaptureMode::Region,
                source_app: Some(format!("{format:?}")),
                window_title: None,
            },
            format,
        )?;
        let request = ThumbRequest::new(lib.root(), &saved);

        let on_capture = median(
            (0..RUNS)
                .map(|_| {
                    let start = Instant::now();
                    cache.store(&request.key, &image).expect("store");
                    start.elapsed()
                })
                .collect(),
        );
        let from_file = median(
            (0..RUNS)
                .map(|_| {
                    cache.remove(&saved.content_hash).expect("remove");
                    let start = Instant::now();
                    cache.get_or_create(&request).expect("create");
                    start.elapsed()
                })
                .collect(),
        );
        let mut size = (0, 0);
        let cached = median(
            (0..RUNS)
                .map(|_| {
                    let start = Instant::now();
                    size = cache
                        .load(&ThumbKey::of(&saved))
                        .expect("cached")
                        .dimensions();
                    start.elapsed()
                })
                .collect(),
        );
        println!(
            "{w}x{h} {format:?}: on capture {on_capture:?}, from file {from_file:?}, \
             cached {cached:?} ({}x{})",
            size.0, size.1
        );
    }
    Ok(())
}
