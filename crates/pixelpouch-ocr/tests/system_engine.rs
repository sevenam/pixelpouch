//! Runs the real engine of this system on a small screenshot: 13-pixel text
//! in a dark theme, and white text on a purple banner.
//!
//! Without an engine there is nothing to test, unless `PIXELPOUCH_TEST_OCR`
//! is set, as it is in CI.

use pixelpouch_ocr::{Error, system_engine};

#[test]
fn reads_a_screenshot() {
    let engine = match system_engine() {
        Ok(engine) => engine,
        Err(Error::NoOcrEngine(why)) if std::env::var_os("PIXELPOUCH_TEST_OCR").is_none() => {
            eprintln!("skipped: {why}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let image = image::load_from_memory(include_bytes!("screenshot.png"))
        .expect("image")
        .into_rgba8();
    let found = engine.recognize(&image).expect("recognise");
    let text = found.text();
    for expected in [
        "Settings",
        "Invoice number 4127",
        "quick brown fox",
        "Friday",
    ] {
        assert!(text.contains(expected), "no {expected:?} in:\n{text}");
    }
    // Drawn at (40, 70), 26 pixels high.
    let invoice = found
        .lines
        .iter()
        .flatten()
        .find(|w| w.text == "Invoice")
        .expect("word");
    assert!(invoice.left.abs_diff(42) <= 6, "{invoice:?}");
    assert!(invoice.top.abs_diff(75) <= 8, "{invoice:?}");
    assert!(invoice.width.abs_diff(94) <= 14, "{invoice:?}");
    assert!((12..=36).contains(&invoice.height), "{invoice:?}");

    let blank = image::RgbaImage::from_pixel(200, 100, image::Rgba([250, 250, 250, 255]));
    assert_eq!(engine.recognize(&blank).expect("blank").text(), "");
}
