use std::fs;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use pixelpouch_core::settings::ImageFormat;
use pixelpouch_editor::{Crop, Lettering, Look, Object, Point, Rect, Shape, Style, Text};

use super::*;
use crate::thumbs::{ThumbRequest, read_image, render_source};
use crate::{CaptureMode, NewCapture, RecognizedText, Search, Task, ViewQuery};

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(1_790_000_000_250 + secs * 1000)
}

fn library() -> (tempfile::TempDir, Library, Screenshot) {
    let dir = tempfile::tempdir().expect("dir");
    let lib = Library::open(dir.path().join("lib")).expect("open");
    let capture = NewCapture {
        image: RgbaImage::from_pixel(60, 40, Rgba([10, 200, 30, 255])),
        captured_at: at(0),
        mode: CaptureMode::Region,
        source_app: None,
        window_title: None,
    };
    let shot = lib.save(&capture, ImageFormat::Png).expect("save");
    (dir, lib, shot)
}

fn document() -> Document {
    let rect = Rect::from_corners(Point::new(10.0, 10.0), Point::new(50.0, 30.0));
    let mut document = Document::default();
    document.objects.push(Object::new(
        Shape::Box {
            rect,
            look: Look::default(),
        },
        Style::for_size(60, 40),
    ));
    document
}

#[test]
fn annotations_come_back_and_the_original_is_untouched() {
    let (dir, mut lib, shot) = library();
    let file = lib.file_path(&shot);
    let original = fs::read(&file).expect("read");
    assert_eq!(read(&file).expect("none yet"), Document::default());

    let saved = lib
        .save_annotations(shot.id, &document(), at(5))
        .expect("save");
    assert_eq!(saved.edited_at, Some(at(5)));
    assert_eq!(fs::read(&file).expect("read"), original);

    drop(lib);
    let mut lib = Library::open(dir.path().join("lib")).expect("reopen");
    assert_eq!(read(&file).expect("read"), document());
    assert_eq!(lib.get(shot.id).expect("get"), saved);
    // The rest of the sidecar is still there, and so are the annotations
    // when something else in it changes.
    lib.set_favourite(shot.id, true).expect("star");
    let sidecar = sidecar::read(&file).expect("read").expect("sidecar");
    assert!(sidecar.favourite && sidecar.capture.is_some());
    assert_eq!(read(&file).expect("read"), document());

    // Without annotations it isn't edited any more.
    let saved = lib
        .save_annotations(shot.id, &Document::default(), at(9))
        .expect("save");
    assert_eq!(saved.edited_at, None);
    let sidecar = sidecar::read(&file).expect("read").expect("sidecar");
    assert_eq!((sidecar.annotations, sidecar.edited_at), (None, None));
}

#[test]
fn copies_and_thumbnails_show_them() {
    let (_dir, mut lib, shot) = library();
    let file = lib.file_path(&shot);
    let red = |image: &RgbaImage| image.get_pixel(10, 20).0[0] > 200;
    let thumb = |lib: &Library, s: &Screenshot| {
        lib.thumbs()
            .get_or_create(&ThumbRequest::new(lib.root(), s))
            .expect("thumb")
    };
    assert!(!red(&thumb(&lib, &shot)));
    let first = lib
        .save_annotations(shot.id, &document(), at(5))
        .expect("save");
    assert!(red(&render_source(&file).expect("render")));
    assert!(!red(&read_image(&file).expect("read")));
    assert!(red(&thumb(&lib, &first)));
    // The one of the previous edit is dropped, that of the original stays.
    lib.save_annotations(shot.id, &document(), at(6))
        .expect("save");
    assert_eq!(lib.thumbs().load(&ThumbKey::of(&first)), None);
    assert!(lib.thumbs().load(&ThumbKey::of(&shot)).is_some());
}

#[test]
fn a_rebuilt_index_still_has_them() {
    let (_dir, mut lib, shot) = library();
    let saved = lib
        .save_annotations(shot.id, &document(), at(5))
        .expect("save");
    lib.rebuild(&Task::QUIET).expect("rebuild");
    let found = lib.find(&shot.path).expect("find").expect("there");
    assert_eq!(found.record, saved.record);
    assert_eq!(read(&lib.file_path(&found)).expect("read"), document());
    assert_eq!(lib.find("2020/01/other.png").expect("find"), None);
}

#[test]
fn text_in_them_is_found() {
    let (_dir, mut lib, shot) = library();
    let look = Lettering {
        size: 16.0,
        bold: false,
        outline: None,
        background: None,
    };
    let text = Text::new(Point::new(5.0, 5.0), "Broken\nbutton", look, None);
    let mut with_text = document();
    with_text
        .objects
        .push(Object::new(Shape::Text(text), Style::for_size(60, 40)));
    let found = |lib: &Library, words: &str| {
        let query = ViewQuery {
            search: Search::parse(words),
            ..ViewQuery::default()
        };
        !lib.order(&query).expect("search").ids.is_empty()
    };
    lib.save_annotations(shot.id, &with_text, at(5))
        .expect("save");
    assert!(found(&lib, "broken button") && !found(&lib, "other"));
    // Also after the index is made anew, and not once the text is gone.
    lib.rebuild(&Task::QUIET).expect("rebuild");
    assert!(found(&lib, "button"));
    let shot = lib.find(&shot.path).expect("find").expect("there");
    lib.save_annotations(shot.id, &document(), at(6))
        .expect("save");
    assert!(!found(&lib, "button"));
    let sidecar = sidecar::read(&lib.file_path(&shot)).expect("read");
    assert_eq!(sidecar.expect("sidecar").annotation_text, None);
}

#[test]
fn what_cannot_be_read_is_not_overwritten() {
    let (_dir, mut lib, shot) = library();
    let file = lib.file_path(&shot);
    let newer = serde_json::json!({"version": 99, "layers": []});
    sidecar::update(&file, |s| s.annotations = Some(newer)).expect("write");
    assert!(matches!(read(&file), Err(Error::Annotations(_))));
    // It is still shown, as far as that goes.
    assert!(render_source(&file).is_ok());

    fs::write(sidecar::path_for(&file), "{ broken").expect("write");
    assert!(matches!(read(&file), Err(Error::Annotations(_))));
    let result = lib.save_annotations(shot.id, &document(), at(5));
    assert!(matches!(result, Err(Error::Annotations(_))));
    assert_eq!(lib.get(shot.id).expect("get").edited_at, None);
    assert_eq!(
        fs::read_to_string(sidecar::path_for(&file)).expect("read"),
        "{ broken"
    );
}

#[test]
fn a_crop_hides_the_rest_but_keeps_it() {
    let (dir, mut lib, shot) = library();
    let file = lib.file_path(&shot);
    let original = fs::read(&file).expect("read");
    let word = |text: &str, left| (text.to_owned(), left, 5, 10, 10).into();
    let text = RecognizedText {
        lines: vec![vec![word("secret", 0), word("invoice", 40)]],
    };
    lib.set_recognized_text(shot.id, &text).expect("text");
    let find = |lib: &Library, text: &str| {
        let query = ViewQuery {
            search: Search::parse(text),
            ..ViewQuery::default()
        };
        lib.order(&query).expect("search").ids.len()
    };
    assert_eq!((find(&lib, "secret"), find(&lib, "invoice")), (1, 1));

    // Without any annotations.
    let mut cropped = Document::default();
    cropped.crop = Some(Crop {
        x: 30,
        y: 0,
        width: 30,
        height: 25,
    });
    let saved = lib
        .save_annotations(shot.id, &cropped, at(5))
        .expect("save");
    assert_eq!(saved.edited_at, Some(at(5)));
    let thumbs = lib.thumbs();
    let request = ThumbRequest::new(&dir.path().join("lib"), &saved);
    let thumb = thumbs.get_or_create(&request).expect("thumb");
    assert_eq!(thumb.dimensions(), (30, 25));
    assert_eq!(render_source(&file).expect("copy").dimensions(), (30, 25));
    assert_eq!(fs::read(&file).expect("read"), original);
    assert_eq!((saved.width, saved.height), (60, 40));
    let visible = |lib: &Library| lib.visible_text(shot.id).expect("text");
    assert_eq!((find(&lib, "secret"), find(&lib, "invoice")), (0, 1));
    assert_eq!(visible(&lib).as_deref(), Some("invoice"));

    // Also if the text is read, or read again, later on.
    lib.set_recognized_text(shot.id, &text).expect("text");
    assert_eq!((find(&lib, "secret"), find(&lib, "invoice")), (0, 1));
    drop(lib);
    let mut lib = Library::open(dir.path().join("lib")).expect("reopen");
    assert_eq!(read(&file).expect("read"), cropped);

    let saved = lib
        .save_annotations(shot.id, &Document::default(), at(9))
        .expect("reset");
    assert_eq!(saved.edited_at, None);
    assert_eq!(render_source(&file).expect("copy").dimensions(), (60, 40));
    assert_eq!((find(&lib, "secret"), find(&lib, "invoice")), (1, 1));
    assert_eq!(visible(&lib).as_deref(), Some("secret invoice"));
}
