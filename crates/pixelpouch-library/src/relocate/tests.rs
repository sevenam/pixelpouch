use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::SystemTime;

use pixelpouch_core::settings::ImageFormat;

use super::*;
use crate::{CaptureMode, Kind, NewCapture};

fn save(lib: &Library, n: u32) -> i64 {
    let capture = NewCapture {
        image: image::RgbaImage::new(n, 4),
        captured_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000),
        mode: CaptureMode::Window,
        source_app: Some("App".into()),
        window_title: Some(format!("Window {n}")),
    };
    let saved = lib.save(&capture, ImageFormat::Png).expect("save");
    lib.thumbs()
        .store(&crate::thumbs::ThumbKey::of(&saved), &capture.image)
        .expect("thumb");
    saved.id
}

fn library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("dir");
    let mut lib = Library::open(dir.path().join("old")).expect("open");
    let ids: Vec<i64> = (1..=4).map(|n| save(&lib, n)).collect();
    let tag = lib.create_label(Kind::Tag, "bug", None).expect("tag");
    lib.add_tags(&ids[..2], &[tag]).expect("tag them");
    fs::write(lib.root().join("notes.txt"), "mine").expect("write");
    (dir, lib)
}

/// Every file under a folder with its contents, but for the open index.
fn files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).expect("ls").flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if !entry.file_name().to_string_lossy().starts_with(INDEX_FILE) {
                out.insert(path.clone(), fs::read(path).expect("read"));
            }
        }
    }
    out
}

#[test]
fn a_move_takes_everything_along() {
    let (dir, lib) = library();
    let old = lib.root().to_path_buf();
    let to = dir.path().join("a/b/new");
    let ids: Vec<i64> = lib.without_recognized_text().expect("ids");
    let before = lib.get_many(&ids).expect("get");

    let moved = copy(&lib, &to, &Task::QUIET).expect("copy");
    // Saved before the app switched over.
    save(&lib, 9);
    drop(lib);
    let mut lib = Library::open_existing(&to).expect("open the new one");
    assert_eq!(lib.get_many(&ids).expect("same ids"), before);
    assert_eq!(moved.finish(), MoveReport { late: 1, left: 0 });

    let report = lib.scan(&Task::QUIET).expect("scan");
    assert_eq!(report.added.len(), 1);
    assert!(report.removed.is_empty() && report.changed.is_empty());
    let late = lib.get(report.added[0]).expect("get");
    assert_eq!(late.window_title.as_deref(), Some("Window 9"));
    assert_eq!(lib.labels(Kind::Tag).expect("tags")[0].count, 2);
    for s in &before {
        assert!(lib.file_path(s).is_file());
        let thumb = lib.thumbs().load(&crate::thumbs::ThumbKey::of(s));
        assert!(thumb.is_some(), "thumbnails come along");
    }
    // Only what isn't the library's stays.
    let left: Vec<_> = files(&old).into_keys().collect();
    assert_eq!(left, [old.join("notes.txt")]);
    assert!(!to.join(MARKER).exists());
    assert!(is_library(&to));
}

/// Acceptance: a failed or cancelled move leaves the original library
/// intact.
#[test]
fn a_cancelled_move_leaves_no_trace() {
    let (dir, lib) = library();
    let before = files(lib.root());
    for stop_at in 0..=4 {
        let to = dir.path().join("x/new");
        let done = Cell::new(None);
        let task = Task {
            progress: &|n, _| done.set(Some(n)),
            cancelled: &|| done.get() == Some(stop_at),
        };
        let result = copy(&lib, &to, &task);
        if stop_at < 4 {
            assert!(matches!(result, Err(Error::Cancelled)), "at {stop_at}");
        }
        drop(result);
        assert!(!dir.path().join("x").exists(), "at {stop_at}");
        assert_eq!(files(lib.root()), before, "at {stop_at}");
        assert_eq!(lib.count().expect("count"), 4);
    }
}

#[test]
fn a_failed_move_leaves_no_trace() {
    let (dir, lib) = library();
    let before = files(lib.root());
    let to = dir.path().join("new");
    // Someone puts a folder where a screenshot has to go.
    let blocked = Cell::new(false);
    let path = lib.get(3).expect("get").path.clone();
    let task = Task {
        progress: &|n, _| {
            if n == 1 {
                let dir = layout::absolute(&to, &path);
                fs::create_dir_all(dir.join("in the way")).expect("mkdir");
                blocked.set(true);
            }
        },
        cancelled: &|| false,
    };
    assert!(copy(&lib, &to, &task).is_err());
    assert!(blocked.get());
    assert_eq!(files(lib.root()), before);
    assert!(files(&to).is_empty(), "only the foreign folder is left");
    assert!(!is_library(&to));
}

#[test]
fn unsuitable_folders_are_refused() {
    let (dir, lib) = library();
    let root = lib.root().to_path_buf();
    let full = dir.path().join("full");
    fs::create_dir(&full).expect("mkdir");
    fs::write(full.join("x"), "x").expect("write");
    for to in [
        root.clone(),
        root.join("inside"),
        dir.path().to_path_buf(),
        full.clone(),
    ] {
        let result = copy(&lib, &to, &Task::QUIET);
        assert!(matches!(result, Err(Error::BadFolder(_))), "{to:?}");
    }
    assert!(full.join("x").exists());
    assert_eq!(target_in(&full), full.join("PixelPouch"));
    assert_eq!(target_in(&dir.path().join("none")), dir.path().join("none"));
    fs::create_dir(full.join("PixelPouch")).expect("mkdir");
    fs::write(full.join("PixelPouch/x"), "x").expect("write");
    assert_eq!(target_in(&full), full.join("PixelPouch 2"));
}

/// The app was killed while it copied.
#[test]
fn a_move_can_be_tried_again_after_a_crash() {
    let (dir, lib) = library();
    let to = dir.path().join("new");
    let crashed = copy(&lib, &to, &Task::QUIET).expect("copy");
    std::mem::forget(crashed);
    assert!(!is_library(&to), "it was never used");
    assert_eq!(target_in(&to), to);
    let moved = copy(&lib, &to, &Task::QUIET).expect("again");
    drop(lib);
    assert_eq!(moved.finish(), MoveReport::default());
    assert_eq!(Library::open(&to).expect("open").count().expect("count"), 4);
}

/// Where links aren't possible, files are copied.
#[cfg(target_os = "linux")]
#[test]
fn a_move_to_another_file_system_copies() {
    use std::os::unix::fs::MetadataExt as _;
    let (_dir, lib) = library();
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    let device = |p: &Path| fs::metadata(p).expect("stat").dev();
    if device(other.path()) == device(lib.root()) {
        return;
    }
    let to = other.path().join("new");
    let moved = copy(&lib, &to, &Task::QUIET).expect("copy");
    drop(lib);
    assert_eq!(moved.finish().left, 0);
    let mut lib = Library::open(&to).expect("open");
    assert!(lib.scan(&Task::QUIET).expect("scan").is_unchanged());
    assert_eq!(lib.count().expect("count"), 4);
}
