use std::cell::RefCell;
use std::fs;
use std::time::{Duration, SystemTime};

use pixelpouch_core::settings::ImageFormat;

use super::*;
use crate::{CaptureMode, Kind, NewCapture, RecognizedWord, Task};

fn library() -> (tempfile::TempDir, Library, Vec<i64>) {
    let dir = tempfile::tempdir().expect("dir");
    let lib = Library::open(dir.path().join("lib")).expect("open");
    let ids = (1..=3)
        .map(|n| {
            let capture = NewCapture {
                image: image::RgbaImage::new(n, 4),
                captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
                mode: CaptureMode::Window,
                source_app: Some("App".into()),
                window_title: None,
            };
            lib.save(&capture, ImageFormat::Png).expect("save").id
        })
        .collect();
    (dir, lib, ids)
}

#[test]
fn deleting_can_be_undone() {
    let (dir, mut lib, ids) = library();
    let tag = lib.create_label(Kind::Tag, "bug", None).expect("tag");
    let category = lib.create_label(Kind::Category, "Work", None).expect("cat");
    lib.add_tags(&ids[..1], &[tag]).expect("tag");
    lib.set_category(&ids[..1], Some(category)).expect("set");
    lib.set_favourite(ids[0], true).expect("star");
    let text = RecognizedText {
        lines: vec![vec![RecognizedWord {
            text: "hello".into(),
            left: 0,
            top: 0,
            width: 1,
            height: 1,
        }]],
    };
    lib.set_recognized_text(ids[0], &text).expect("text");
    lib.set_note(ids[0], "keep this").expect("note");
    let before = lib.get(ids[0]).expect("get");
    let bytes = fs::read(lib.file_path(&before)).expect("read");

    let bin = dir.path().join("bin");
    fs::create_dir(&bin).expect("mkdir");
    let trashed = RefCell::new(Vec::new());
    let deleted = lib
        .trash(&ids[..2], &|files| {
            for f in files {
                fs::rename(f, bin.join(f.file_name().expect("name"))).expect("mv");
                trashed.borrow_mut().push(f.clone());
            }
            Ok(())
        })
        .expect("trash");
    assert_eq!(deleted.ids, ids[..2]);
    assert!(deleted.can_undo() && deleted.failed.is_empty());
    assert_eq!(trashed.borrow().len(), 4, "images and sidecars");
    assert_eq!(lib.count().expect("count"), 1);
    assert!(
        lib.scan(&Task::QUIET).expect("scan").is_unchanged(),
        "what is kept isn't taken for new screenshots"
    );

    let (back, result) = lib.undo_delete(deleted);
    result.expect("undo");
    assert_eq!(back.len(), 2);
    let after = lib.get(back[0]).expect("get");
    assert_eq!(after.record, before.record);
    assert_eq!(fs::read(lib.file_path(&after)).expect("read"), bytes);
    assert_eq!(lib.tags_of(&back).expect("tags")[&back[0]], [tag]);
    assert_eq!(lib.recognized_text(back[0]).expect("text"), Some(text));
    let note = lib.note(back[0]).expect("note");
    assert_eq!(note.as_deref(), Some("keep this"));
    assert!(lib.scan(&Task::QUIET).expect("scan").is_unchanged());
}

#[test]
fn what_cannot_be_trashed_stays() {
    let (_dir, mut lib, ids) = library();
    // The first goes, then it fails.
    let deleted = lib
        .trash(&ids, &|files| {
            fs::remove_file(&files[0]).expect("rm");
            Err("the bin is full".into())
        })
        .expect("trash");
    assert_eq!(deleted.ids, ids[..1]);
    assert_eq!(deleted.failed, ids[1..]);
    assert_eq!(deleted.error.as_deref(), Some("the bin is full"));
    for id in &ids[1..] {
        let s = lib.get(*id).expect("still there");
        assert!(lib.file_path(&s).exists());
        assert!(sidecar::path_for(&lib.file_path(&s)).exists());
    }
}

#[test]
fn the_next_delete_forgets_the_last() {
    let (_dir, mut lib, ids) = library();
    let rm = |files: &[PathBuf]| {
        for f in files {
            fs::remove_file(f).expect("rm");
        }
        Ok(())
    };
    let first = lib.trash(&ids[..1], &rm).expect("first");
    let second = lib.trash(&ids[1..2], &rm).expect("second");
    let (back, result) = lib.undo_delete(first);
    assert!(back.is_empty() && result.is_err());
    assert_eq!(lib.undo_delete(second).0.len(), 1);
    lib.clear_undo();
    assert!(!lib.undo_dir().exists());
}
