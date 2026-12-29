use std::cell::Cell;
use std::fs;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use pixelpouch_core::settings::ImageFormat;

use super::*;
use crate::{INDEX_DIR, INDEX_FILE, Kind, NewCapture, RecognizedText, Screenshot, Search};

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(1_790_000_000_250 + secs * 1000)
}

/// An image unlike any with another number.
fn picture(n: u8) -> RgbaImage {
    RgbaImage::from_pixel(6 + u32::from(n), 4, Rgba([n, 1, 2, 255]))
}

fn png(n: u8) -> Vec<u8> {
    layout::encode(&picture(n), ImageFormat::Png).expect("encode")
}

fn save(lib: &Library, n: u8) -> Screenshot {
    let capture = NewCapture {
        image: picture(n),
        captured_at: at(u64::from(n)),
        mode: CaptureMode::Window,
        source_app: Some(format!("App {n}")),
        window_title: Some(format!("Title {n}")),
    };
    lib.save(&capture, ImageFormat::Png).expect("save")
}

fn library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("dir");
    let lib = Library::open(dir.path().join("lib")).expect("open");
    (dir, lib)
}

fn scan(lib: &mut Library) -> ScanReport {
    lib.scan(&Task::QUIET).expect("scan")
}

/// Everything about each screenshot but its ids: the record, its category
/// and its tags by name.
fn contents(lib: &Library) -> Vec<(Record, Option<String>, Vec<String>)> {
    let ids: Vec<i64> = known_files(&lib.conn)
        .expect("files")
        .into_values()
        .map(|k| k.id)
        .collect();
    let categories = lib.labels(Kind::Category).expect("categories");
    let tags = lib.labels(Kind::Tag).expect("tags");
    let name = |of: &[crate::Label], id: i64| {
        let l = of.iter().find(|l| l.id == id).expect("label");
        format!("{} {} {:?}", l.name, l.uid, l.color)
    };
    let of = lib.tags_of(&ids).expect("tags of");
    let mut out: Vec<_> = lib
        .get_many(&ids)
        .expect("get")
        .into_iter()
        .map(|s| {
            let mut names: Vec<_> = of
                .get(&s.id)
                .into_iter()
                .flatten()
                .map(|t| name(&tags, *t))
                .collect();
            names.sort();
            let category = s.category.map(|c| name(&categories, c));
            let mut record = s.record;
            record.category = None;
            (record, category, names)
        })
        .collect();
    out.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    out
}

/// Three captures with a bit of everything.
fn fill(lib: &mut Library) -> Vec<Screenshot> {
    let shots: Vec<_> = (1..=3).map(|n| save(lib, n)).collect();
    let work = lib
        .create_label(Kind::Category, "Work", Some([1, 2, 3]))
        .expect("category");
    let bug = lib.create_label(Kind::Tag, "bug", None).expect("tag");
    let todo = lib.create_label(Kind::Tag, "to do", None).expect("tag");
    lib.create_label(Kind::Tag, "unused", None).expect("tag");
    lib.set_category(&[shots[0].id, shots[1].id], Some(work))
        .expect("assign");
    lib.add_tags(&[shots[0].id], &[bug, todo]).expect("tag");
    lib.set_rule("Firefox", work).expect("rule");
    lib.set_favourite(shots[1].id, true).expect("star");
    lib.set_annotation_text(shots[2].id, Some("look over here"))
        .expect("annotate");
    lib.set_note(shots[1].id, "Ask Kim\nabout this")
        .expect("note");
    lib.conn
        .execute(
            "UPDATE screenshots SET edited_at = 1790000009123, in_sidecar = 0 WHERE id = ?1",
            [shots[2].id],
        )
        .expect("edit");
    lib.write_sidecars(&[shots[2].id]).expect("sidecar");
    shots
}

fn finds(lib: &Library, words: &str) -> usize {
    let query = crate::ViewQuery {
        search: Search::parse(words),
        ..crate::ViewQuery::default()
    };
    lib.order(&query).expect("search").ids.len()
}

/// Acceptance: deleting the database and rebuilding restores all
/// screenshots, tags, categories and annotations.
#[test]
fn a_deleted_index_comes_back_from_the_files() {
    let (dir, mut lib) = library();
    fill(&mut lib);
    let before = contents(&lib);
    let labels = |lib: &Library| {
        let names = |k| {
            let labels = lib.labels(k).expect("labels");
            labels
                .into_iter()
                .map(|l| (l.name, l.uid, l.color, l.count))
                .collect::<Vec<_>>()
        };
        (names(Kind::Category), names(Kind::Tag))
    };
    let labels_before = labels(&lib);
    drop(lib);
    let root = dir.path().join("lib");
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(root.join(INDEX_DIR).join(format!("{INDEX_FILE}{suffix}")));
    }

    let mut lib = Library::open(&root).expect("reopen");
    // Before the rescan is through, a change must not lose the others.
    lib.create_label(Kind::Tag, "early", None).expect("tag");
    let early = lib.labels(Kind::Tag).expect("tags");
    assert_eq!(early.len(), 4);
    lib.delete_label(
        Kind::Tag,
        early.iter().find(|t| t.name == "early").expect("early").id,
    )
    .expect("delete");

    let report = scan(&mut lib);
    assert_eq!(report.added.len(), 3);
    assert_eq!(contents(&lib), before);
    assert_eq!(labels(&lib), labels_before);
    assert_eq!(lib.rules().expect("rules").len(), 1);
    assert_eq!(finds(&lib, "over here"), 1);
    assert_eq!(finds(&lib, "ask kim"), 1);
    assert!(scan(&mut lib).is_unchanged());
}

/// The same, with the button rather than by deleting the file.
#[test]
fn rebuilding_restores_everything() {
    let (_dir, mut lib) = library();
    let shots = fill(&mut lib);
    let before = contents(&lib);
    // Lost and broken files are written again from the old index first.
    fs::remove_file(sidecar::path_for(&lib.file_path(&shots[0]))).expect("rm");
    fs::write(sidecar::path_for(&lib.file_path(&shots[1])), "{ nonsense").expect("break");
    fs::write(lib.root().join(INDEX_DIR).join("labels.json"), "{").expect("break");
    let report = lib.rebuild(&Task::QUIET).expect("rebuild");
    assert_eq!(report.screenshots, 3);
    assert_eq!(contents(&lib), before);
    assert_eq!(finds(&lib, "over here"), 1);
    assert_eq!(finds(&lib, "ask kim"), 1);
    assert!(scan(&mut lib).is_unchanged());
}

#[test]
fn a_cancelled_rebuild_changes_nothing() {
    let (_dir, mut lib) = library();
    let shots = fill(&mut lib);
    let before = contents(&lib);
    let calls = Cell::new(0);
    let task = Task {
        progress: &|_, _| calls.set(calls.get() + 1),
        cancelled: &|| calls.get() == 2,
    };
    assert!(matches!(lib.rebuild(&task), Err(Error::Cancelled)));
    assert_eq!(contents(&lib), before);
    assert_eq!(lib.get(shots[0].id).expect("same id").path, shots[0].path);
}

/// Acceptance: images added by something else are found.
#[test]
fn added_files_are_indexed() {
    let (_dir, mut lib) = library();
    save(&lib, 1);
    let root = lib.root().to_path_buf();
    fs::create_dir(root.join("holiday")).expect("mkdir");
    fs::write(root.join("holiday/Beach.PNG"), png(10)).expect("write");
    keep_time(&root.join("holiday/Beach.PNG"), at(500));
    fs::write(root.join("2026-03-04_05-06-07_Firefox-2.png"), png(11)).expect("write");
    // None of these are screenshots.
    fs::write(root.join("notes.txt"), "x").expect("write");
    fs::write(root.join(".hidden.png"), png(12)).expect("write");
    fs::write(root.join("half.png"), &png(13)[..20]).expect("write");

    let report = scan(&mut lib);
    assert_eq!(report.added.len(), 2);
    assert_eq!(report.unreadable, ["half.png"]);
    assert_eq!(lib.count().expect("count"), 3);
    let all = contents(&lib);
    let find = |path: &str| &all.iter().find(|c| c.0.path == path).expect(path).0;
    let beach = find("holiday/Beach.PNG");
    assert_eq!(beach.mode, CaptureMode::Imported);
    assert_eq!(beach.captured_at, at(500));
    assert_eq!((beach.width, beach.height), (16, 4));
    let old = find("2026-03-04_05-06-07_Firefox-2.png");
    assert_eq!(old.source_app.as_deref(), Some("Firefox"));
    assert_eq!(old.mode, CaptureMode::Window);

    // Once the copy is complete it is taken in too.
    fs::write(root.join("half.png"), png(13)).expect("write");
    assert_eq!(scan(&mut lib).added.len(), 1);
    assert!(scan(&mut lib).is_unchanged());
}

#[test]
fn removed_files_leave_the_index() {
    let (_dir, mut lib) = library();
    let (a, b) = (save(&lib, 1), save(&lib, 2));
    fs::remove_file(lib.file_path(&a)).expect("rm");
    let report = scan(&mut lib);
    assert_eq!(report.removed, [a.id]);
    assert_eq!(lib.count().expect("count"), 1);
    assert!(lib.get(b.id).is_ok());
}

#[test]
fn renamed_files_keep_everything() {
    let (_dir, mut lib) = library();
    let shots = fill(&mut lib);
    let id = shots[0].id;
    fs::create_dir(lib.root().join("best")).expect("mkdir");
    let old = lib.file_path(&shots[0]);
    fs::rename(&old, lib.root().join("best/one.png")).expect("mv");
    let report = scan(&mut lib);
    assert_eq!(report.renamed, [id]);
    assert!(report.added.is_empty() && report.removed.is_empty());
    let now = lib.get(id).expect("same id");
    assert_eq!(now.path, "best/one.png");
    assert_eq!(now.source_app, shots[0].source_app);
    assert!(now.category.is_some());
    assert_eq!(lib.tags_of(&[id]).expect("tags")[&id].len(), 2);
    assert!(!sidecar::path_for(&old).exists(), "the sidecar follows");
    let moved = read_sidecar(&lib.file_path(&now)).expect("sidecar");
    assert_eq!(moved.tags.len(), 2);
    assert_eq!(finds(&lib, "one"), 1, "found by its new name");
}

#[test]
fn changed_files_are_read_again() {
    let (_dir, mut lib) = library();
    let a = save(&lib, 1);
    lib.set_recognized_text(a.id, &RecognizedText::default())
        .expect("text");
    fs::write(lib.file_path(&a), png(40)).expect("overwrite");
    let report = scan(&mut lib);
    assert_eq!(report.changed, [a.id]);
    let now = lib.get(a.id).expect("get");
    assert_eq!(now.width, 46);
    assert_ne!(now.content_hash, a.content_hash);
    assert_eq!(now.source_app, a.source_app);
    assert_eq!(lib.recognized_text(a.id).expect("text"), None);

    // Only touched: nothing to report, and not read again the next time.
    keep_time(&lib.file_path(&a), at(9_000));
    assert!(scan(&mut lib).is_unchanged());
}

/// Windows doesn't let a folder with an open file in it be renamed.
#[cfg(not(windows))]
#[test]
fn a_folder_that_went_away_does_not_empty_the_index() {
    let (dir, mut lib) = library();
    save(&lib, 1);
    let root = lib.root().to_path_buf();
    fs::rename(&root, dir.path().join("away")).expect("unplug");
    assert!(matches!(
        lib.scan(&Task::QUIET),
        Err(Error::LibraryUnavailable(_))
    ));
    fs::create_dir(&root).expect("empty mount point");
    assert!(lib.scan(&Task::QUIET).is_err());
    assert_eq!(lib.count().expect("count"), 1);
}

/// A library from before sidecars held how a screenshot was taken.
#[test]
fn a_scan_writes_missing_sidecars() {
    let (_dir, mut lib) = library();
    let a = save(&lib, 1);
    let file = lib.file_path(&a);
    fs::remove_file(sidecar::path_for(&file)).expect("rm");
    lib.conn
        .execute(
            "UPDATE screenshots SET in_sidecar = 0, modified_at = NULL",
            [],
        )
        .expect("as if migrated");
    assert!(scan(&mut lib).is_unchanged());
    let capture = read_sidecar(&file)
        .expect("sidecar")
        .capture
        .expect("capture");
    assert_eq!(capture.source_app.as_deref(), Some("App 1"));
    assert_eq!(sidecar::parse_time(&capture.at), Some(a.captured_at));
}

/// The writer saves a file, and a rescan sees it before it is indexed.
#[test]
fn a_capture_saved_during_a_scan_is_not_doubled() {
    let (_dir, lib) = library();
    let a = save(&lib, 1);
    let bare = Record {
        source_app: None,
        ..a.record.clone()
    };
    lib.conn
        .execute("DELETE FROM screenshots", [])
        .expect("not indexed yet");
    let scanned = Library::insert_with(&lib.conn, &bare, None, OnConflict::Keep)
        .expect("scan")
        .expect("new");
    let saved = Library::insert_with(&lib.conn, &a.record, None, OnConflict::Replace)
        .expect("save")
        .expect("id");
    assert_eq!(saved, scanned);
    assert_eq!(lib.get(saved).expect("get").record, a.record);
    let again = Library::insert_with(&lib.conn, &bare, None, OnConflict::Keep).expect("scan");
    assert_eq!(again, None);
}

#[test]
fn importing_copies_new_images_only() {
    let (dir, mut lib) = library();
    let own = save(&lib, 1);
    // The library is inside the folder that is imported.
    let from = dir.path();
    fs::create_dir(from.join("sub")).expect("mkdir");
    fs::write(from.join("a.png"), png(20)).expect("write");
    keep_time(&from.join("a.png"), at(77));
    fs::write(from.join("sub/a.png"), png(21)).expect("write");
    keep_time(&from.join("sub/a.png"), at(77));
    fs::write(from.join("sub/same as a.png"), png(20)).expect("write");
    fs::copy(lib.file_path(&own), from.join("sub/own.png")).expect("copy");
    fs::write(from.join("bad.png"), "nope").expect("write");
    fs::write(
        from.join("sub/a.png.json"),
        r#"{"version":1,"favourite":true,"tags":[{"id":"t1","name":"imported"}],"annotations":[1]}"#,
    )
    .expect("write");

    let report = lib.import(from, &Task::QUIET).expect("import");
    assert_eq!(report.added.len(), 2);
    assert_eq!(report.duplicates, 2);
    assert_eq!(report.failed, ["bad.png"]);
    assert!(from.join("a.png").exists(), "originals stay");
    let added = lib.get_many(&report.added).expect("get");
    let folder = layout::month_folder(at(77));
    assert_eq!(added[0].path, format!("{folder}/a.png"));
    assert_eq!(added[1].path, format!("{folder}/a-2.png"));
    assert_eq!(added[0].captured_at, at(77));
    assert_eq!(added[0].mode, CaptureMode::Imported);
    assert!(added[1].favourite);
    assert_eq!(lib.tags_of(&[added[1].id]).expect("tags").len(), 1);
    let sidecar = read_sidecar(&lib.file_path(&added[1])).expect("sidecar");
    assert!(sidecar.annotations.is_some());

    let root = lib.root().to_path_buf();
    let again = lib.import(from, &Task::QUIET).expect("import");
    assert_eq!((again.added.len(), again.duplicates), (0, 4));
    assert!(scan(&mut lib).is_unchanged());
    assert!(matches!(
        lib.import(&root, &Task::QUIET),
        Err(Error::BadFolder(_))
    ));
}

#[test]
fn a_cancelled_import_keeps_what_it_added() {
    let (dir, mut lib) = library();
    let from = dir.path().join("from");
    fs::create_dir(&from).expect("mkdir");
    for n in 0..4 {
        fs::write(from.join(format!("{n}.png")), png(n)).expect("write");
    }
    let done = Cell::new(0);
    let task = Task {
        progress: &|n, _| done.set(n),
        cancelled: &|| done.get() == 2,
    };
    let report = lib.import(&from, &task).expect("import");
    assert!(report.cancelled);
    assert_eq!(report.added.len(), 3);
    assert_eq!(lib.count().expect("count"), 3);
}

/// A video of 2 seconds, 320 × 240, red at the left and blue at the right.
const VIDEO: &[u8] = include_bytes!("../../../pixelpouch-video/tests/files/red-blue.mp4");

#[test]
fn videos_are_taken_in() {
    let (_dir, mut library) = library();
    let file = library.root().join("2026/11/talk.mp4");
    std::fs::create_dir_all(file.parent().expect("folder")).expect("mkdir");
    // Still being copied.
    std::fs::write(&file, &VIDEO[..VIDEO.len() / 2]).expect("write");
    let report = library.scan(&Task::QUIET).expect("scan");
    assert_eq!(report.unreadable, ["2026/11/talk.mp4"]);

    std::fs::write(&file, VIDEO).expect("write");
    let report = library.scan(&Task::QUIET).expect("scan");
    let [id] = report.added[..] else {
        panic!("{report:?}");
    };
    let video = library.get(id).expect("get");
    assert!(video.is_video());
    assert_eq!(video.duration, Some(Duration::from_secs(2)));
    assert_eq!((video.width, video.height), (320, 240));
    assert_eq!(video.file_size, VIDEO.len() as u64);
    assert_eq!(video.content_hash, blake3::hash(VIDEO).to_hex().to_string());
    assert!(library.scan(&Task::QUIET).expect("scan").is_unchanged());

    // It has no text to read, and isn't among the images.
    assert!(library.without_recognized_text().expect("ids").is_empty());
    let page = |images_only| {
        let query = crate::PageQuery {
            after: None,
            limit: 10,
            images_only,
        };
        library.page(&query).expect("page").items.len()
    };
    assert_eq!((page(false), page(true)), (1, 0));
    assert_eq!(library.count_videos().expect("count"), 1);

    // What is known about it outlives the index, and a delete.
    library.set_favourite(id, true).expect("star");
    library.rebuild(&Task::QUIET).expect("rebuild");
    let video = library.find("2026/11/talk.mp4").expect("find");
    let video = video.expect("still there");
    assert!(video.favourite && video.is_video());
    let deleted = library
        .trash(&[video.id], &|files| {
            files
                .iter()
                .try_for_each(std::fs::remove_file)
                .map_err(|e| e.to_string())
        })
        .expect("delete");
    let (ids, result) = library.undo_delete(deleted);
    result.expect("undo");
    let video = library.get(ids[0]).expect("get");
    assert!(video.favourite && video.is_video());
    assert_eq!(std::fs::read(&file).expect("read"), VIDEO);
}

#[test]
fn videos_are_imported_once() {
    let (_dir, mut library) = library();
    let from = tempfile::tempdir().expect("dir");
    for name in ["a.mp4", "same.MP4"] {
        std::fs::write(from.path().join(name), VIDEO).expect("write");
    }
    let report = library.import(from.path(), &Task::QUIET).expect("import");
    assert_eq!((report.added.len(), report.duplicates), (1, 1));
    let video = library.get(report.added[0]).expect("get");
    assert!(video.is_video());
    let copy = std::fs::read(library.file_path(&video)).expect("read");
    assert_eq!(copy, VIDEO);
}
