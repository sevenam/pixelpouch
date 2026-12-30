//! Plays real videos. With `PIXELPOUCH_TEST_VIDEO` set, as on CI, it is an
//! error if this system can't decode them. Speakers aren't needed.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use pixelpouch_play::Player;

fn file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../pixelpouch-video/tests/files")
        .join(name)
}

/// The size of each picture and the red in it at the left.
type Seen = ((u32, u32), u8);

struct Cinema {
    player: Player<Seen>,
    woken: mpsc::Receiver<()>,
}

impl Cinema {
    fn open(path: &Path) -> Self {
        let (tx, woken) = mpsc::channel();
        let make = |picture: &image::RgbaImage| {
            let (width, height) = picture.dimensions();
            let red = picture.get_pixel(width / 8, height / 2).0[0];
            ((width, height), red)
        };
        let wake = move || {
            let _ = tx.send(());
        };
        let player = Player::open(path, make, wake).expect("open");
        Self { player, woken }
    }

    /// Runs it like the app does, until `done` or for ten seconds. Returns
    /// the pictures it showed.
    fn run(&mut self, mut done: impl FnMut(&Player<Seen>, &[Seen]) -> bool) -> Vec<Seen> {
        let start = Instant::now();
        let mut seen = Vec::new();
        loop {
            seen.extend(self.player.update());
            if done(&self.player, &seen) || self.player.error().is_some() {
                return seen;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{:?}",
                self.player
            );
            let wait = self.player.wait().unwrap_or(Duration::from_secs(10));
            let _ = self.woken.recv_timeout(wait);
        }
    }

    /// Whether this system can decode it. Shows the first picture.
    fn works(&mut self) -> bool {
        let seen = self.run(|_, seen| !seen.is_empty());
        if let Some(error) = self.player.error() {
            assert!(
                std::env::var_os("PIXELPOUCH_TEST_VIDEO").is_none(),
                "{error}"
            );
            eprintln!("skipped: {error}");
            return false;
        }
        assert_eq!(seen[0].0, (320, 240));
        assert!(seen[0].1 > 180);
        true
    }
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

#[test]
fn plays_to_the_end_and_over_again() {
    // The second has sound, whether or not this computer can play it.
    for name in ["red-blue.mp4", "beep.mp4"] {
        let mut cinema = Cinema::open(&file(name));
        if !cinema.works() {
            return;
        }
        assert!(!cinema.player.is_playing());
        assert_eq!(cinema.player.wait(), None, "nothing to do while paused");
        for _ in 0..2 {
            let start = Instant::now();
            cinema.player.play();
            assert!(cinema.player.is_playing());
            let seen = cinema.run(|player, _| !player.is_playing());
            let took = start.elapsed();
            // Opening the speakers can take three seconds.
            assert!((ms(1900)..ms(6500)).contains(&took), "{name}: {took:?}");
            assert!(!seen.is_empty(), "{name}");
            assert_eq!(cinema.player.position(), ms(2000), "{name}");
        }
    }
}

#[test]
fn goes_elsewhere_and_pauses() {
    let mut cinema = Cinema::open(&file("red-blue.mp4"));
    if !cinema.works() {
        return;
    }
    // Only the last of many wishes counts, and paused it stays there.
    for at in [300, 600, 900, 1500] {
        cinema.player.seek(ms(at));
        assert_eq!(cinema.player.position(), ms(at));
    }
    let mut shown = 0;
    cinema.run(|_, seen| {
        shown = seen.len();
        shown == 2
    });
    assert_eq!(cinema.player.position(), ms(1500));
    assert!(!cinema.player.is_playing());

    cinema.player.play();
    cinema.run(|player, _| player.position() > ms(1600));
    cinema.player.pause();
    let paused = cinema.player.position();
    std::thread::sleep(ms(50));
    cinema.player.update();
    assert_eq!(cinema.player.position(), paused);
    assert!(paused < ms(1950), "{paused:?}");

    // To the end, or what is beyond it.
    cinema.player.seek(ms(9000));
    cinema.run(|_, seen| !seen.is_empty());
    assert_eq!(cinema.player.position(), ms(2000));

    // While it plays.
    cinema.player.seek(ms(0));
    cinema.player.play();
    cinema.run(|player, _| player.position() > ms(100));
    cinema.player.seek(ms(1000));
    cinema.run(|player, _| player.position() > ms(1100));
    assert!(cinema.player.is_playing());
    cinema.player.close();
}

#[test]
fn what_is_no_video_is_refused() {
    let nothing = || {};
    assert!(Player::open(Path::new("gone.mp4"), |_| (), nothing).is_err());
    let text = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    assert!(Player::open(&text, |_| (), nothing).is_err());
}
