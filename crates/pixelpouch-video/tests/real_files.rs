//! Reads real videos of 2 seconds, red at the left and blue at the right.

use std::path::{Path, PathBuf};
use std::time::Duration;

fn file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/files")
        .join(name)
}

#[test]
fn size_and_length() {
    for name in ["red-blue.mp4", "red-blue.webm"] {
        let info = pixelpouch_video::info(&file(name)).expect(name);
        assert_eq!((info.width, info.height), (320, 240), "{name}");
        assert_eq!(info.duration, Some(Duration::from_secs(2)), "{name}");
    }
}

/// With `PIXELPOUCH_TEST_VIDEO` set, as on CI, it is an error if this system
/// can't decode videos.
#[test]
fn a_frame() {
    // macOS can't read the other one, and Windows may lack its codec.
    let names: &[&str] = if cfg!(any(windows, target_os = "macos")) {
        &["red-blue.mp4"]
    } else {
        &["red-blue.mp4", "red-blue.webm"]
    };
    // Also with a name that has to be passed on with care.
    let dir = tempfile::tempdir().expect("dir");
    for name in names {
        let path = dir.path().join(format!("å, 100% #1 {name}"));
        std::fs::copy(file(name), &path).expect("copy");
        let frame = match pixelpouch_video::frame(&path) {
            Ok(frame) => frame,
            Err(e) if std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none() => {
                eprintln!("skipped: {e}");
                return;
            }
            Err(e) => panic!("{name}: {e}"),
        };
        assert_eq!(frame.dimensions(), (320, 240), "{name}");
        let [r, _, b, a] = frame.get_pixel(40, 120).0;
        assert!(r > 180 && b < 70 && a == 255, "{name}: {r} {b}");
        let [r, _, b, a] = frame.get_pixel(280, 120).0;
        assert!(r < 70 && b > 180 && a == 255, "{name}: {r} {b}");
    }
}
