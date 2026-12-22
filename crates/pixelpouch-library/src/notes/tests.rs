use std::time::{Duration, SystemTime};

use pixelpouch_core::settings::ImageFormat;
use pixelpouch_editor::Document;

use crate::{CaptureMode, Error, Library, NewCapture, Screenshot, Search, ViewQuery, sidecar};

fn library() -> (tempfile::TempDir, Library, Screenshot) {
    let dir = tempfile::tempdir().expect("dir");
    let lib = Library::open(dir.path().join("lib")).expect("open");
    let capture = NewCapture {
        image: image::RgbaImage::new(3, 4),
        captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
        mode: CaptureMode::Region,
        source_app: None,
        window_title: None,
    };
    let shot = lib.save(&capture, ImageFormat::Png).expect("save");
    (dir, lib, shot)
}

fn is_found(lib: &Library, words: &str) -> bool {
    let query = ViewQuery {
        search: Search::parse(words),
        ..ViewQuery::default()
    };
    !lib.order(&query).expect("search").ids.is_empty()
}

#[test]
fn a_note_is_kept_in_the_index_and_the_sidecar_and_found() {
    let (_dir, mut lib, shot) = library();
    let in_sidecar = |lib: &Library| {
        sidecar::read(&lib.file_path(&shot))
            .expect("read")
            .expect("sidecar")
            .note
    };
    assert_eq!(lib.note(shot.id).expect("none yet"), None);

    let text = "Broken since the update.\n  Ask Kim. ";
    lib.set_note(shot.id, text).expect("set");
    assert_eq!(lib.note(shot.id).expect("get").as_deref(), Some(text));
    assert_eq!(in_sidecar(&lib).as_deref(), Some(text));
    assert!(is_found(&lib, "kim broken"));
    // The screenshot itself isn't changed.
    assert_eq!(lib.get(shot.id).expect("get"), shot);

    // Other changes leave it alone, and the other way round.
    lib.set_annotation_text(shot.id, Some("arrow"))
        .expect("text");
    assert!(is_found(&lib, "arrow kim"));
    lib.save_annotations(shot.id, &Document::default(), SystemTime::now())
        .expect("save");
    assert_eq!(in_sidecar(&lib).as_deref(), Some(text));
    assert!(is_found(&lib, "kim") && !is_found(&lib, "arrow"));

    lib.set_note(shot.id, " \n").expect("clear");
    assert_eq!(lib.note(shot.id).expect("get"), None);
    assert_eq!(in_sidecar(&lib), None);
    assert!(!is_found(&lib, "kim"));

    assert!(matches!(
        lib.set_note(shot.id + 1, "x"),
        Err(Error::ScreenshotNotFound(_))
    ));
}

#[test]
fn a_note_that_does_not_reach_the_sidecar_is_written_by_the_next_scan() {
    let (_dir, mut lib, shot) = library();
    let path = sidecar::path_for(&lib.file_path(&shot));
    std::fs::write(&path, "{ nonsense").expect("break");
    lib.set_note(shot.id, "mine").expect("set");
    assert_eq!(lib.note(shot.id).expect("get").as_deref(), Some("mine"));
    std::fs::remove_file(&path).expect("mend");
    lib.scan(&crate::Task::QUIET).expect("scan");
    let sidecar = sidecar::read(&lib.file_path(&shot)).expect("read");
    assert_eq!(sidecar.expect("sidecar").note.as_deref(), Some("mine"));
}
