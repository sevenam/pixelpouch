//! Times the library against the acceptance criteria of #11, #14 and #15:
//! saving a capture (encode, write, index), querying a page from 50,000
//! items, reordering all of them by every sort and grouping, and tagging,
//! categorising and renaming in bulk.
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
    CaptureMode, CategoryFilter, GroupBy, Kind, Library, NewCapture, PageQuery, Record, SortBy,
    ViewQuery,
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
                category: None,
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

    // Sidecars go next to the (here imaginary) files.
    std::fs::create_dir_all(dir.path().join("bulk"))?;
    let ids = lib.order(&ViewQuery::default())?.ids;
    let categories = [
        "Web", "Code", "Chat", "Design", "Docs", "Games", "Meetings", "Misc",
    ]
    .iter()
    .map(|name| lib.create_label(Kind::Category, name, None))
    .collect::<pixelpouch_library::Result<Vec<_>>>()?;
    let start = Instant::now();
    // Four in five screenshots get a category.
    for (n, chunk) in ids.chunks(1000).enumerate() {
        let keep = chunk.len() * 4 / 5;
        lib.set_category(&chunk[..keep], Some(categories[n % categories.len()]))?;
    }
    println!("categorise 40,000 screenshots: {:?}", start.elapsed());
    time_bulk(&mut lib, &ids)?;

    time_orders(&lib, categories[0])
}

/// #15: bulk-tagging 1,000 selected screenshots, and changing a category
/// that 5,000 screenshots are in.
fn time_bulk(lib: &mut Library, ids: &[i64]) -> pixelpouch_library::Result<()> {
    let tag = lib.create_label(Kind::Tag, "bench", None)?;
    let selected: Vec<i64> = ids.iter().step_by(37).take(1000).copied().collect();
    let mut times = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        lib.add_tags(&selected, &[tag])?;
        let added = start.elapsed();
        let start = Instant::now();
        lib.remove_tags(&selected, &[tag])?;
        times.push((added, start.elapsed()));
    }
    times.sort();
    let (add, remove) = times[times.len() / 2];
    println!("tag 1,000 screenshots: median {add:?}; untag them: {remove:?}");
    lib.add_tags(&selected, &[tag])?;

    let category = lib.labels(Kind::Category)?[0].clone();
    let start = Instant::now();
    lib.rename_label(Kind::Category, category.id, "Renamed")?;
    println!(
        "rename a category of {} screenshots: {:?}",
        category.count,
        start.elapsed()
    );
    let start = Instant::now();
    lib.recolor_label(Kind::Category, category.id, [1, 2, 3])?;
    println!("recolour it: {:?}", start.elapsed());
    let other = lib.labels(Kind::Category)?[1].clone();
    let start = Instant::now();
    lib.merge_labels(Kind::Category, other.id, category.id)?;
    println!(
        "merge a category of {} screenshots into it (sidecars included): {:?}",
        other.count,
        start.elapsed()
    );
    let start = Instant::now();
    let labels = lib.labels(Kind::Category)?;
    let tags = lib.labels(Kind::Tag)?;
    let none = lib.uncategorised_count()?;
    println!(
        "sidebar counts ({} categories, {} tags, {none} uncategorised): {:?}",
        labels.len(),
        tags.len(),
        start.elapsed()
    );
    Ok(())
}

/// #14: the whole order of every view, then its first screenful.
fn time_orders(lib: &Library, category: i64) -> pixelpouch_library::Result<()> {
    let mut worst = (Duration::ZERO, String::new());
    let filters = [
        (false, None),
        (true, None),
        (false, Some(CategoryFilter::Only(category))),
        (false, Some(CategoryFilter::Uncategorised)),
    ];
    for (favourites_only, category) in filters {
        for group in GroupBy::ALL {
            for sort in SortBy::ALL {
                for descending in [true, false] {
                    let query = ViewQuery {
                        sort,
                        descending,
                        group,
                        favourites_only,
                        category,
                        tag: None,
                    };
                    let start = Instant::now();
                    let order = lib.order(&query)?;
                    let first = lib.get_many(&order.ids[..order.ids.len().min(200)])?;
                    let elapsed = start.elapsed();
                    assert!(!first.is_empty());
                    let name = format!(
                        "{sort:?} {} / {group:?}{}{}: {} items, {} groups",
                        if descending { "desc" } else { "asc" },
                        if favourites_only { " / favourites" } else { "" },
                        category.map_or(String::new(), |c| format!(" / {c:?}")),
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
