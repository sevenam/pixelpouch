//! Records the real screen. On Linux that takes an X server.
//!
//! `PIXELPOUCH_TEST_SOUND` can be `computer`, `microphone` or both, where there
//! is such a device, and `PIXELPOUCH_TEST_KEEP` a folder to keep the video in.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use pixelpouch_capture::{CaptureBackend as _, CaptureOptions, Rect};
use pixelpouch_record::{Options, Recorder, Sounds, Target};

#[test]
fn the_video_shows_the_screen() {
    if cfg!(target_os = "linux") && std::env::var_os("PIXELPOUCH_TEST_X11").is_none() {
        eprintln!("skipped: PIXELPOUCH_TEST_X11 isn't set");
        return;
    }
    let wanted = std::env::var("PIXELPOUCH_TEST_SOUND").unwrap_or_default();
    let sounds = Sounds {
        computer: wanted.contains("computer"),
        microphone: wanted.contains("microphone"),
    };
    let dir = tempfile::tempdir().expect("dir");
    let area = Rect::new(20, 10, 641, 401);
    let path = dir.path().join("recording.part");
    let options = Options {
        target: Target::Area(area),
        cursor: true,
        leave_out: None,
        sounds,
        path: path.clone(),
    };
    let (tx, rx) = mpsc::channel();
    let recorder = Recorder::start(options, move || tx.send(()).expect("send")).expect("start");
    let start = Instant::now();
    while recorder.elapsed().is_none() {
        assert!(!recorder.has_ended(), "{:?}", recorder.finish());
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "it doesn't begin"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_secs(2));
    recorder.stop();
    rx.recv_timeout(Duration::from_secs(20)).expect("end");
    let recording = recorder.finish().expect("recording");
    assert!(recording.cut_short.is_none(), "{:?}", recording.cut_short);
    assert_eq!((recording.width, recording.height), (640, 400));

    let video = path.with_extension(recording.extension);
    std::fs::rename(&recording.path, &video).expect("the file is closed");
    if let Some(keep) = std::env::var_os("PIXELPOUCH_TEST_KEEP") {
        let to = std::path::Path::new(&keep).join(video.file_name().expect("name"));
        std::fs::copy(&video, to).expect("copy");
    }
    let info = pixelpouch_video::info(&video).expect("info");
    assert_eq!((info.width, info.height), (640, 400));
    let length = info.duration.expect("duration");
    println!(
        "{length:?}, {} bytes",
        video.metadata().expect("file").len()
    );
    assert!(length.abs_diff(recording.duration) < Duration::from_millis(100));
    assert!(length > Duration::from_millis(1900) && length < Duration::from_secs(3));

    // Nothing moves on the screen but maybe a clock or the cursor.
    let seen = pixelpouch_capture::default_backend()
        .capture_rect(area, &CaptureOptions::default())
        .expect("screenshot");
    let frame = pixelpouch_video::frame(&video).expect("frame");
    let differing = frame
        .enumerate_pixels()
        .filter(|(x, y, p)| {
            let expected = seen.image.get_pixel(*x, *y);
            (0..3).any(|c| p[c].abs_diff(expected[c]) > 24)
        })
        .count();
    println!("{differing} pixels differ");
    assert!(differing < 640 * 400 / 20, "{differing} pixels differ");
}
