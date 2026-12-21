//! Times the library against the acceptance criteria of #11 and #14:
//! saving a capture (encode, write, index), querying a page from 50,000
//! items, and reordering all of them by every sort and grouping.
//!
//! ```sh
//! cargo run --release -p pixelpouch-library --example library_bench [WIDTH HEIGHT]
//! ```
//!
//! The capture is synthetic but screenshot-like: flat panels, gradients and
//! fine detail, so PNG compresses it about as well as a real desktop.

use std::time::{Duration, Instant, SystemTime};

use image::{Rgba, RgbaImage};
use pixelpouch_core::settings::ImageFormat;
use pixelpouch_library::{
    CaptureMode, GroupBy, Library, NewCapture, PageQuery, Record, SortBy, ViewQuery,
};

const APPS: [&str; 7] = [
    "Firefox", "Code", "Terminal", "Slack", "GIMP", "Files", "Zoom",
];

fn screenshot_like(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        let panel = (x / 320 + y / 240) % 3;
        // Text-like detail in bands.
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

fn main() -> pixelpouch_library::Result<()> {
    let mut args = std::env::args().skip(1).map(|a| a.parse::<u32>());
    let w = args.next().and_then(Result::ok).unwrap_or(3840);
    let h = args.next().and_then(Result::ok).unwrap_or(2160);

    let dir = tempfile::tempdir()?;
    let mut lib = Library::open(dir.path())?;

    let image = screenshot_like(w, h);
    for format in ImageFormat::ALL {
        let mut times = Vec::new();
        for _ in 0..5 {
            let capture = NewCapture {
                image: image.clone(),
                captured_at: SystemTime::now(),
                mode: CaptureMode::Region,
                source_app: Some("Bench".to_owned()),
                window_title: None,
            };
            let start = Instant::now();
            let saved = lib.save(&capture, format)?;
            times.push((start.elapsed(), saved.file_size));
        }
        times.sort();
        let (median, size) = times[times.len() / 2];
        println!(
            "save {w}×{h} {:<4}: median {median:?}, {} KiB",
            format.label(),
            size / 1024
        );
    }

    let records: Vec<_> = (0..50_000u64)
        .map(|i| {
            // About a year of captures, with spread-out apps, sizes and
            // edits, so groups and sorts are realistic.
            let captured_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i * 631);
            #[allow(clippy::cast_possible_truncation)]
            let app = (i % 9 < 7).then(|| APPS[(i * 7 % 9 % 7) as usize].to_owned());
            Record {
                path: format!(
                    "bulk/{:08}_{i}.png",
                    i.wrapping_mul(2_654_435_761) % 100_000_000
                ),
                captured_at,
                width: 1920,
                height: 1080,
                file_size: 20_000 + i.wrapping_mul(48_271) % 3_000_000,
                source_app: app,
                window_title: Some(format!("Window {i}")),
                mode: CaptureMode::Window,
                content_hash: format!("{i:064x}"),
                favourite: i % 13 == 0,
                edited_at: (i % 5 == 0).then(|| captured_at + Duration::from_secs(i % 100_000)),
            }
        })
        .collect();
    let start = Instant::now();
    lib.insert_batch(&records)?;
    println!("index 50,000 records: {:?}", start.elapsed());

    let mut query = PageQuery {
        after: None,
        limit: 100,
    };
    let mut worst = Duration::ZERO;
    let mut pages = 0;
    loop {
        let start = Instant::now();
        let page = lib.page(&query)?;
        worst = worst.max(start.elapsed());
        pages += 1;
        match page.next {
            Some(next) => query.after = Some(next),
            None => break,
        }
    }
    println!("{pages} pages of 100: slowest {worst:?}");

    time_orders(&lib)
}

/// #14: the whole order of every view, then its first screenful.
fn time_orders(lib: &Library) -> pixelpouch_library::Result<()> {
    let mut worst = (Duration::ZERO, String::new());
    for favourites_only in [false, true] {
        for group in GroupBy::ALL {
            for sort in SortBy::ALL {
                for descending in [true, false] {
                    let query = ViewQuery {
                        sort,
                        descending,
                        group,
                        favourites_only,
                    };
                    let start = Instant::now();
                    let order = lib.order(&query)?;
                    let first = lib.get_many(&order.ids[..order.ids.len().min(200)])?;
                    let elapsed = start.elapsed();
                    assert!(!first.is_empty());
                    let name = format!(
                        "{sort:?} {} / {group:?}{}: {} items, {} groups",
                        if descending { "desc" } else { "asc" },
                        if favourites_only { " / favourites" } else { "" },
                        order.ids.len(),
                        order.groups.len()
                    );
                    println!("order {name}: {elapsed:?}");
                    if elapsed > worst.0 {
                        worst = (elapsed, name);
                    }
                }
            }
        }
    }
    println!("slowest order: {:?} ({})", worst.0, worst.1);
    Ok(())
}
