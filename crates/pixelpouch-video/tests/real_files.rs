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

/// The first picture in a GIF of this video.
fn first_picture(path: &Path, size: (u32, u32)) -> pixelpouch_video::Result<image::RgbaImage> {
    let cut = pixelpouch_video::Cut {
        start: Duration::ZERO,
        end: None,
        rate: 5,
        size,
    };
    let mut gif = Vec::new();
    pixelpouch_video::save_gif(path, &cut, &mut gif, &mut |_| true)?;
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options.read_info(&gif[..]).expect("a GIF");
    let frame = decoder.read_next_frame().expect("read").expect("a frame");
    let (width, height) = (u32::from(frame.width), u32::from(frame.height));
    Ok(image::RgbaImage::from_raw(width, height, frame.buffer.to_vec()).expect("pixels"))
}

/// Phones store videos lying on their side, and say so.
#[test]
fn a_gif_is_the_right_way_up() {
    let path = file("turned.mp4");
    let info = pixelpouch_video::info(&path).expect("info");
    assert_eq!((info.width, info.height), (320, 240));
    match first_picture(&path, (320, 240)) {
        Ok(picture) => {
            let [r, _, b, _] = picture.get_pixel(40, 120).0;
            assert!(r > 180 && b < 70, "{r} {b}");
            let [r, _, b, _] = picture.get_pixel(280, 120).0;
            assert!(r < 70 && b > 180, "{r} {b}");
        }
        Err(e) if std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none() => eprintln!("skipped: {e}"),
        Err(e) => panic!("{e}"),
    }
}

/// The same for turning them into a GIF.
#[test]
fn a_gif() {
    let names: &[&str] = if cfg!(any(windows, target_os = "macos")) {
        &["red-blue.mp4"]
    } else {
        &["red-blue.mp4", "red-blue.webm"]
    };
    let dir = tempfile::tempdir().expect("dir");
    for name in names {
        let path = dir.path().join(format!("å, 100% #1 {name}"));
        std::fs::copy(file(name), &path).expect("copy");
        for (start, end, count) in [(0, None, None), (500, Some(1700), Some(12))] {
            let cut = pixelpouch_video::Cut {
                start: Duration::from_millis(start),
                end: end.map(Duration::from_millis),
                rate: 10,
                size: (160, 120),
            };
            assert_eq!(cut.count(), count);
            let mut gif = Vec::new();
            let mut pictures = 0;
            let saved = pixelpouch_video::save_gif(&path, &cut, &mut gif, &mut |progress| {
                pictures = progress.pictures;
                true
            });
            match saved {
                Ok(()) => {}
                Err(e) if std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none() => {
                    eprintln!("skipped: {e}");
                    return;
                }
                Err(e) => panic!("{name}: {e}"),
            }
            assert!(count.map_or(pictures.abs_diff(20) <= 1, |c| pictures <= c));

            let mut options = gif::DecodeOptions::new();
            options.set_color_output(gif::ColorOutput::RGBA);
            let mut decoder = options.read_info(&gif[..]).expect("a GIF");
            assert_eq!((decoder.width(), decoder.height()), (160, 120));
            let first = decoder.read_next_frame().expect("read").expect("a frame");
            let mut length = u32::from(first.delay);
            let pixel = |x: usize| {
                let at = (60 * 160 + x) * 4;
                <[u8; 4]>::try_from(&first.buffer[at..at + 4]).expect("a pixel")
            };
            let [r, _, b, a] = pixel(20);
            assert!(r > 180 && b < 70 && a == 255, "{name}: {r} {b}");
            let [r, _, b, a] = pixel(140);
            assert!(r < 70 && b > 180 && a == 255, "{name}: {r} {b}");
            while let Some(frame) = decoder.read_next_frame().expect("read") {
                length += u32::from(frame.delay);
            }
            let expected = count.unwrap_or(20) * 10;
            assert!(length.abs_diff(expected) <= 10, "{name}: {length}");
        }

        // Stops when told to.
        let cut = pixelpouch_video::Cut {
            start: Duration::ZERO,
            end: None,
            rate: 25,
            size: (320, 240),
        };
        let stopped = pixelpouch_video::save_gif(&path, &cut, Vec::new(), &mut |_| false);
        assert!(matches!(stopped, Err(pixelpouch_video::Error::Cancelled)));
    }
}

/// Its sound is silent for the first second and has a tone after that, on one
/// channel at 44.1 kHz.
#[test]
fn the_sound() {
    let path = file("beep.mp4");
    assert!(pixelpouch_video::info(&path).expect("info").sound);
    let silent = file("red-blue.mp4");
    assert!(!pixelpouch_video::info(&silent).expect("info").sound);
    assert!(pixelpouch_video::sound(&silent, Duration::ZERO, &mut |_| true).is_err());

    for start in [0, 700, 1300] {
        let mut heard = Vec::new();
        let read = pixelpouch_video::sound(&path, Duration::from_millis(start), &mut |piece| {
            heard.extend(piece);
            true
        });
        match read {
            Ok(()) => {}
            Err(e) if std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none() => {
                eprintln!("skipped: {e}");
                return;
            }
            Err(e) => panic!("{e}"),
        }
        // The loudest in each 10 ms.
        let loudness: Vec<f32> = heard
            .chunks(480)
            .map(|c| c.iter().flatten().fold(0.0, |most, s| s.abs().max(most)))
            .collect();
        let start = usize::try_from(start / 10).expect("small");
        // Codecs work with pieces, so it can go on a bit.
        let length = loudness.len();
        assert!((195..=212).contains(&(start + length)), "{start}: {length}");
        for (i, loudness) in loudness.iter().enumerate() {
            match start + i {
                ..95 => assert!(*loudness < 0.01, "{start}: {i} {loudness}"),
                105..190 => assert!(*loudness > 0.05, "{start}: {i} {loudness}"),
                _ => {}
            }
        }
        // Both sides hear it.
        assert!(heard.iter().all(|[l, r]| (l - r).abs() < 0.001));
    }

    // Stops when told to.
    let mut pieces = 0;
    let stopped = pixelpouch_video::sound(&path, Duration::ZERO, &mut |_| {
        pieces += 1;
        false
    });
    assert!(stopped.is_ok());
    assert_eq!(pieces, 1);
}

/// `colours.mp4` is red, green, blue and white for a second each, with a tone
/// only while it is blue. It can only be decoded from its start.
#[test]
fn trimming() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("å, 100% #1 colours.mp4");
    std::fs::copy(file("colours.mp4"), &path).expect("copy");
    let to = dir.path().join("å, 100% #2.mp4");
    let ms = Duration::from_millis;
    let trim = |start, end, going: &mut dyn FnMut(f32) -> bool| {
        pixelpouch_video::trim(&path, ms(start), ms(end), &to, going)
    };

    let mut last = 0.0;
    let trimmed = trim(1500, 3400, &mut |done| {
        assert!((last..=1.0).contains(&done), "{done} after {last}");
        last = done;
        true
    });
    match trimmed {
        Ok(()) => {}
        Err(e) if std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none() => {
            eprintln!("skipped: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    }
    let info = pixelpouch_video::info(&to).expect("info");
    assert_eq!((info.width, info.height), (320, 240));
    let length = info.duration.expect("a length");
    assert!(length.abs_diff(ms(1900)) <= ms(70), "{length:?}");
    for (at, colour) in [
        (0, [false, true, false]),
        (400, [false, true, false]),
        (600, [false, false, true]),
        (1400, [false, false, true]),
        (1600, [true, true, true]),
        (1800, [true, true, true]),
    ] {
        let picture = pixelpouch_video::frame_at(&to, ms(at)).expect("a picture");
        let [r, g, b, _] = picture.get_pixel(160, 120).0;
        assert_eq!([r, g, b].map(|c| c > 100), colour, "{at}: {r} {g} {b}");
    }
    let mut heard = Vec::new();
    pixelpouch_video::sound(&to, Duration::ZERO, &mut |piece| {
        heard.extend(piece);
        true
    })
    .expect("sound");
    for (i, piece) in heard.chunks(480).enumerate() {
        let loudest = piece.iter().flatten().fold(0.0, |m: f32, s| s.abs().max(m));
        match i {
            ..42 | 158..186 => assert!(loudest < 0.02, "{i}: {loudest}"),
            58..142 => assert!(loudest > 0.05, "{i}: {loudest}"),
            _ => {}
        }
    }

    // Beyond its end.
    std::fs::remove_file(&to).expect("remove");
    trim(3000, 60_000, &mut |_| true).expect("trim");
    let info = pixelpouch_video::info(&to).expect("info");
    let length = info.duration.expect("a length");
    assert!(length.abs_diff(ms(1000)) <= ms(70), "{length:?}");

    // Nothing is left behind otherwise.
    std::fs::remove_file(&to).expect("remove");
    assert!(trim(2000, 2000, &mut |_| true).is_err());
    assert!(!to.exists());
    let stopped = trim(0, 4000, &mut |_| false);
    // It may be done before it is asked.
    assert!(matches!(
        stopped,
        Ok(()) | Err(pixelpouch_video::Error::Cancelled)
    ));
    assert_eq!(to.exists(), stopped.is_ok());
}

/// A video without sound, that is a `WebM` where those can be written.
#[test]
fn trimming_others() {
    let dir = tempfile::tempdir().expect("dir");
    let names: &[&str] = if cfg!(any(windows, target_os = "macos")) {
        &["red-blue.mp4", "turned.mp4"]
    } else {
        &["red-blue.mp4", "turned.mp4", "red-blue.webm"]
    };
    for name in names {
        let path = file(name);
        // Each to its own file, as macOS doesn't write over another one.
        let to = dir.path().join(format!("trimmed {name}"));
        let to = to.with_extension(pixelpouch_video::trimmed_extension(&path));
        let whole = pixelpouch_video::info(&path).expect("info").duration;
        let quarter = whole.expect("a length") / 4;
        match pixelpouch_video::trim(&path, quarter, 3 * quarter, &to, &mut |_| true) {
            Ok(()) => {}
            Err(e) if std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none() => {
                eprintln!("skipped: {e}");
                return;
            }
            Err(e) => panic!("{name}: {e}"),
        }
        let info = pixelpouch_video::info(&to).expect("info");
        assert_eq!((info.width, info.height), (320, 240), "{name}");
        assert!(!info.sound);
        let length = info.duration.expect("a length");
        assert!(
            length.abs_diff(2 * quarter) <= Duration::from_millis(70),
            "{name}: {length:?}"
        );
        let picture = pixelpouch_video::frame_at(&to, quarter).expect("a picture");
        let [r, _, b, _] = picture.get_pixel(40, 120).0;
        assert!(r > 180 && b < 70, "{name}: {r} {b}");
        let [r, _, b, _] = picture.get_pixel(280, 120).0;
        assert!(r < 70 && b > 180, "{name}: {r} {b}");
    }
}
