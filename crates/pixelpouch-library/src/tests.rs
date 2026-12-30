use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use image::{Rgba, RgbaImage};
use pixelpouch_core::settings::ImageFormat;

use super::*;

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

fn capture(secs: u64, app: Option<&str>) -> NewCapture {
    let mut image = RgbaImage::from_pixel(8, 5, Rgba([10, 20, 30, 255]));
    image.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    NewCapture {
        image,
        captured_at: at(secs),
        mode: if app.is_some() {
            CaptureMode::Window
        } else {
            CaptureMode::Region
        },
        source_app: app.map(str::to_owned),
        window_title: app.map(|a| format!("{a} — a page")),
    }
}

fn record(i: u64) -> Record {
    Record {
        path: format!("bulk/{i}.png"),
        // Several captures per second, so ties on time are exercised.
        captured_at: SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000 + i * 300),
        width: 1920,
        height: 1080,
        file_size: 123_456,
        source_app: Some("App".to_owned()),
        window_title: Some(format!("Window {i}")),
        mode: CaptureMode::Window,
        content_hash: format!("{i:064x}"),
        favourite: false,
        edited_at: None,
        category: None,
        duration: None,
    }
}

fn library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("dir");
    let lib = Library::open(dir.path().join("lib")).expect("open");
    (dir, lib)
}

#[test]
fn save_writes_the_file_and_indexes_it() {
    let (_dir, lib) = library();
    let c = capture(1_790_000_000, Some("Firefox"));
    let saved = lib.save(&c, ImageFormat::Png).expect("save");

    let expected = format!("{}.png", layout::relative_stem(c.captured_at, "Firefox", 1));
    assert_eq!(saved.path, expected);
    let file = lib.file_path(&saved);
    let bytes = std::fs::read(&file).expect("file on disk");
    assert_eq!(saved.file_size, bytes.len() as u64);
    assert_eq!(
        saved.content_hash,
        blake3::hash(&bytes).to_hex().to_string()
    );
    assert_eq!(
        image::load_from_memory(&bytes)
            .expect("decode")
            .into_rgba8(),
        c.image
    );
    assert_eq!((saved.width, saved.height), (8, 5));
    assert_eq!(saved.source_app.as_deref(), Some("Firefox"));
    assert_eq!(saved.window_title.as_deref(), Some("Firefox — a page"));
    assert_eq!(saved.mode, CaptureMode::Window);
    assert_eq!(saved.captured_at, c.captured_at);
    assert!(!saved.favourite);

    assert_eq!(lib.get(saved.id).expect("get"), saved);
    assert_eq!(lib.count().expect("count"), 1);
}

#[test]
fn captures_without_an_app_are_named_after_the_mode() {
    let (_dir, lib) = library();
    let saved = lib
        .save(&capture(1_790_000_000, None), ImageFormat::Jpeg)
        .expect("save");
    assert!(saved.path.ends_with("_region.jpg"), "{}", saved.path);
    let mut c = capture(1_790_000_000, Some("///"));
    c.mode = CaptureMode::FullScreen;
    let saved = lib.save(&c, ImageFormat::Webp).expect("save");
    assert!(saved.path.ends_with("_screen.webp"), "{}", saved.path);
}

#[test]
fn captures_in_the_same_second_get_distinct_files() {
    let (_dir, lib) = library();
    let c = capture(1_790_000_000, Some("Term"));
    let a = lib.save(&c, ImageFormat::Png).expect("first");
    let b = lib.save(&c, ImageFormat::Png).expect("second");
    let d = lib.save(&c, ImageFormat::Png).expect("third");
    assert_ne!(a.path, b.path);
    assert!(b.path.ends_with("_Term-2.png"), "{}", b.path);
    assert!(d.path.ends_with("_Term-3.png"), "{}", d.path);
    for s in [&a, &b, &d] {
        assert!(lib.file_path(s).is_file());
    }
}

#[test]
fn index_survives_reopening() {
    let dir = tempfile::tempdir().expect("dir");
    let id = {
        let lib = Library::open(dir.path()).expect("open");
        lib.save(&capture(1_790_000_000, Some("A")), ImageFormat::Png)
            .expect("save")
            .id
    };
    assert!(dir.path().join(INDEX_DIR).join(INDEX_FILE).is_file());
    let lib = Library::open(dir.path()).expect("reopen");
    assert_eq!(lib.get(id).expect("get").source_app.as_deref(), Some("A"));
}

#[test]
fn index_is_in_wal_mode() {
    let (_dir, lib) = library();
    let mode: String = lib
        .conn
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .expect("pragma");
    assert_eq!(mode, "wal");
}

#[test]
fn newer_index_is_refused() {
    let dir = tempfile::tempdir().expect("dir");
    drop(Library::open(dir.path()).expect("create"));
    let conn = Connection::open(dir.path().join(INDEX_DIR).join(INDEX_FILE)).expect("raw");
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .expect("bump");
    drop(conn);
    assert!(matches!(
        Library::open(dir.path()),
        Err(Error::NewerSchema { .. })
    ));
}

#[test]
fn pages_run_newest_first_without_gaps_or_repeats() {
    let dir = tempfile::tempdir().expect("dir");
    let mut lib = Library::open_in_memory(dir.path()).expect("open");
    let records: Vec<_> = (0..25).map(record).collect();
    let mut ids = lib.insert_batch(&records).expect("insert");
    // Two more with the same time as an existing one, to test the tie-break.
    let tie = Record {
        path: "tie.png".to_owned(),
        ..record(12)
    };
    ids.push(lib.insert(&tie).expect("tie"));

    let mut seen = Vec::new();
    let mut query = PageQuery {
        after: None,
        limit: 4,
    };
    loop {
        let page = lib.page(&query).expect("page");
        assert!(page.items.len() <= 4);
        seen.extend(page.items.iter().map(|s| (s.captured_at, s.id)));
        match page.next {
            Some(next) => query.after = Some(next),
            None => break,
        }
    }
    assert_eq!(seen.len(), ids.len());
    let mut sorted = seen.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(seen, sorted, "newest first, id breaking ties");
}

#[test]
fn empty_library_has_one_empty_page() {
    let (_dir, lib) = library();
    let page = lib
        .page(&PageQuery {
            after: None,
            limit: 50,
        })
        .expect("page");
    assert!(page.items.is_empty());
    assert_eq!(page.next, None);
    assert_eq!(lib.count().expect("count"), 0);
}

#[test]
fn favourite_can_be_toggled() {
    let (_dir, lib) = library();
    let s = lib
        .save(&capture(1_790_000_000, None), ImageFormat::Png)
        .expect("save");
    lib.set_favourite(s.id, true).expect("set");
    assert!(lib.get(s.id).expect("get").favourite);
    lib.set_favourite(s.id, false).expect("unset");
    assert!(!lib.get(s.id).expect("get").favourite);
    assert!(matches!(
        lib.set_favourite(9999, true),
        Err(Error::ScreenshotNotFound(9999))
    ));
}

#[test]
fn delete_removes_file_and_entry() {
    let (_dir, lib) = library();
    let s = lib
        .save(&capture(1_790_000_000, None), ImageFormat::Png)
        .expect("save");
    let file = lib.file_path(&s);
    lib.delete(s.id).expect("delete");
    assert!(!file.exists());
    assert!(matches!(lib.get(s.id), Err(Error::ScreenshotNotFound(_))));
    assert!(matches!(
        lib.delete(s.id),
        Err(Error::ScreenshotNotFound(_))
    ));
}

#[test]
fn delete_removes_the_thumbnail_with_the_last_copy() {
    let (_dir, lib) = library();
    let c = capture(1_790_000_000, None);
    let a = lib.save(&c, ImageFormat::Png).expect("a");
    let b = lib.save(&c, ImageFormat::Png).expect("b");
    assert_eq!(a.content_hash, b.content_hash, "identical files");
    let key = thumbs::ThumbKey::of(&a);
    lib.thumbs().store(&key, &c.image).expect("thumb");
    lib.delete(a.id).expect("delete a");
    assert!(lib.thumbs().load(&key).is_some(), "still used by b");
    lib.delete(b.id).expect("delete b");
    assert!(lib.thumbs().load(&key).is_none());
}

#[test]
fn delete_tolerates_a_missing_file() {
    let (_dir, lib) = library();
    let s = lib
        .save(&capture(1_790_000_000, None), ImageFormat::Png)
        .expect("save");
    std::fs::remove_file(lib.file_path(&s)).expect("rm");
    lib.delete(s.id).expect("delete");
    assert_eq!(lib.count().expect("count"), 0);
}

#[test]
fn record_round_trips_every_field() {
    let dir = tempfile::tempdir().expect("dir");
    let lib = Library::open_in_memory(dir.path()).expect("open");
    let r = Record {
        favourite: true,
        edited_at: Some(SystemTime::UNIX_EPOCH + Duration::from_millis(1_800_000_000_123)),
        source_app: None,
        mode: CaptureMode::FullScreen,
        ..record(3)
    };
    let id = lib.insert(&r).expect("insert");
    assert_eq!(lib.get(id).expect("get").record, r);
    assert!(lib.insert(&r).is_err(), "paths are unique");
}

#[test]
fn page_queries_walk_the_time_index() {
    let (_dir, lib) = library();
    for after in [false, true] {
        let plan = lib.explain_page_query(after).expect("plan");
        assert!(plan.contains("screenshots_by_time"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "no sort step: {plan}");
    }
}

/// Acceptance: a page from a 50,000-item library in under 10 ms.
#[test]
fn page_from_50k_items_is_fast() {
    const ITEMS: u64 = 50_000;
    let dir = tempfile::tempdir().expect("dir");
    let mut lib = Library::open(dir.path()).expect("open");
    let records: Vec<_> = (0..ITEMS).map(record).collect();
    lib.insert_batch(&records).expect("insert");
    assert_eq!(lib.count().expect("count"), ITEMS);

    // A cursor deep into the library, as when scrolled far down.
    let mut deep = PageQuery {
        after: None,
        limit: 1000,
    };
    for _ in 0..40 {
        deep.after = lib.page(&deep).expect("walk").next;
    }
    let deep = PageQuery {
        after: deep.after,
        limit: 100,
    };
    let first = PageQuery {
        after: None,
        limit: 100,
    };
    for query in [first, deep] {
        let best = (0..5)
            .map(|_| {
                let start = Instant::now();
                let page = lib.page(&query).expect("page");
                let elapsed = start.elapsed();
                assert_eq!(page.items.len(), 100);
                elapsed
            })
            .min()
            .expect("runs");
        eprintln!("page of 100 from {ITEMS}: {best:?}");
        assert!(best < Duration::from_millis(10), "took {best:?}");
    }
}

#[test]
fn writer_saves_in_the_background_in_order() {
    let dir = tempfile::tempdir().expect("dir");
    drop(Library::open(dir.path()).expect("make it"));
    let results = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&results);
    let writer = Writer::spawn(dir.path(), move |r| {
        sink.lock().expect("lock").push(r);
    })
    .expect("spawn");
    for app in ["One", "Two", "Three"] {
        writer.save(capture(1_790_000_000, Some(app)), ImageFormat::Png);
    }
    // Dropping waits for the queue.
    drop(writer);

    let results = results.lock().expect("lock");
    let apps: Vec<_> = results
        .iter()
        .map(|r| r.result.as_ref().expect("saved").source_app.clone())
        .collect();
    assert_eq!(
        apps,
        [Some("One".into()), Some("Two".into()), Some("Three".into())]
    );
    assert_eq!(
        results[0].capture.image.dimensions(),
        (8, 5),
        "image handed back"
    );
    let lib = Library::open(dir.path()).expect("open");
    assert_eq!(lib.count().expect("count"), 3);
    for r in results.iter() {
        let thumb = r.thumbnail.as_ref().expect("thumbnail");
        assert_eq!(thumb.dimensions(), (8, 5), "small captures keep their size");
        let saved = r.result.as_ref().expect("saved");
        let cached = lib.thumbs().load(&thumbs::ThumbKey::of(saved));
        assert_eq!(
            cached.map(|t| t.dimensions()),
            Some((8, 5)),
            "thumbnail cached on capture"
        );
    }
}

#[test]
fn writer_reports_a_library_it_cannot_open() {
    let dir = tempfile::tempdir().expect("dir");
    // A file where the library folder should be.
    let root = dir.path().join("not-a-folder");
    std::fs::write(&root, b"x").expect("write");
    let results = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&results);
    let writer =
        Writer::spawn(&root, move |r| sink.lock().expect("lock").push(r.result)).expect("spawn");
    writer.save(capture(1_790_000_000, None), ImageFormat::Png);
    drop(writer);
    let results = results.lock().expect("lock");
    assert!(results[0].is_err());
}

#[test]
fn a_library_that_went_away_is_not_made_anew() {
    let dir = tempfile::tempdir().expect("dir");
    let root = dir.path().join("drive");
    let gone = |r: Result<Library>| matches!(r, Err(Error::LibraryUnavailable(p)) if p == root);
    assert!(gone(Library::open_existing(&root)), "no folder");
    std::fs::create_dir(&root).expect("mkdir");
    assert!(gone(Library::open_existing(&root)), "an empty mount point");
    std::fs::write(root.join("a.png"), b"x").expect("write");
    let lib = Library::open_existing(&root).expect("files to index");

    // Unplugged while it is open: nothing is written in its place. (Windows
    // doesn't let a folder with an open file in it be renamed.)
    if cfg!(windows) {
        return;
    }
    std::fs::rename(&root, dir.path().join("elsewhere")).expect("unplug");
    std::fs::create_dir(&root).expect("mount point");
    let saved = lib.save(&capture(1_790_000_000, None), ImageFormat::Png);
    assert!(matches!(saved, Err(Error::LibraryUnavailable(_))));
    assert_eq!(std::fs::read_dir(&root).expect("ls").count(), 0);
}

#[test]
fn a_broken_index_can_be_set_aside() {
    let dir = tempfile::tempdir().expect("dir");
    let saved = {
        let lib = Library::open(dir.path()).expect("open");
        lib.save(&capture(1_790_000_000, Some("App")), ImageFormat::Png)
            .expect("save")
    };
    let index = dir.path().join(INDEX_DIR).join(INDEX_FILE);
    std::fs::write(&index, "this is no database, however long it goes on for").expect("break");
    assert!(matches!(Library::open(dir.path()), Err(Error::Database(_))));
    Library::set_index_aside(dir.path()).expect("aside");
    let mut lib = Library::open(dir.path()).expect("new");
    let report = lib.scan(&Task::QUIET).expect("scan");
    assert_eq!(report.added.len(), 1);
    assert_eq!(lib.get(report.added[0]).expect("get").record, saved.record);
}

#[test]
fn a_recording_is_saved_like_a_capture() {
    let (_dir, mut lib) = library();
    let outside = tempfile::tempdir().expect("dir");
    let file = outside.path().join("made just now.mp4");
    let bytes = include_bytes!("../../pixelpouch-video/tests/files/red-blue.mp4");
    std::fs::write(&file, bytes).expect("write");
    let video = |app: Option<&str>| NewVideo {
        file: file.clone(),
        captured_at: at(1_790_000_000),
        mode: CaptureMode::Window,
        source_app: app.map(str::to_owned),
        window_title: Some("A film".to_owned()),
    };
    let saved = lib.save_video(&video(Some("Player"))).expect("save");
    assert!(saved.path.ends_with("_Player.mp4"), "{}", saved.path);
    assert_eq!((saved.width, saved.height), (320, 240));
    assert_eq!(saved.duration, Some(Duration::from_secs(2)));
    assert_eq!(saved.captured_at, at(1_790_000_000));
    assert_eq!(saved.window_title.as_deref(), Some("A film"));
    assert_eq!(lib.get(saved.id).expect("get"), saved);
    let copy = std::fs::read(lib.file_path(&saved)).expect("read");
    assert!(copy == bytes && file.exists());

    let unnamed = lib.save_video(&video(None)).expect("save");
    assert!(unnamed.path.ends_with("_window.mp4"), "{}", unnamed.path);
    assert!(lib.scan(&Task::QUIET).expect("scan").is_unchanged());

    std::fs::write(&file, b"cut off").expect("write");
    assert!(lib.save_video(&video(None)).is_err());
    assert_eq!(lib.count().expect("count"), 2);
}

#[test]
fn a_trimmed_video_is_put_next_to_the_original() {
    let (_dir, mut lib) = library();
    let files =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../pixelpouch-video/tests/files");
    let original = lib
        .save_video(&NewVideo {
            file: files.join("colours.mp4"),
            captured_at: at(1_790_000_000),
            mode: CaptureMode::Window,
            source_app: Some("Player".to_owned()),
            window_title: Some("A film".to_owned()),
        })
        .expect("save");
    let category = lib
        .create_label(Kind::Category, "Talks", None)
        .expect("category");
    let tag = lib.create_label(Kind::Tag, "short", None).expect("tag");
    lib.set_category(&[original.id], Some(category))
        .expect("set");
    lib.add_tags(&[original.id], &[tag]).expect("tag it");
    lib.set_note(original.id, "for Monday").expect("note");

    let start = Duration::from_millis(1500);
    let trimmed = files.join("red-blue.mp4");
    let saved = lib
        .save_trimmed(&trimmed, original.id, start)
        .expect("save");
    let stem = original.path.strip_suffix(".mp4").expect("an MP4");
    assert_eq!(saved.path, format!("{stem}-trimmed.mp4"));
    assert_eq!(saved.captured_at, original.captured_at + start);
    assert_eq!(saved.duration, Some(Duration::from_secs(2)));
    assert_eq!(saved.window_title.as_deref(), Some("A film"));
    assert_eq!(saved.category, Some(category));
    assert_eq!(lib.tags_of(&[saved.id]).expect("tags")[&saved.id], [tag]);
    assert_eq!(
        lib.note(saved.id).expect("note").as_deref(),
        Some("for Monday")
    );

    let again = lib
        .save_trimmed(&trimmed, original.id, start)
        .expect("save");
    assert_eq!(again.path, format!("{stem}-trimmed-2.mp4"));
    assert_eq!(lib.count().expect("count"), 3);
    assert!(lib.file_path(&original).exists());
    assert!(lib.scan(&Task::QUIET).expect("scan").is_unchanged());
    assert!(lib.save_trimmed(&trimmed, 999, start).is_err());
}
