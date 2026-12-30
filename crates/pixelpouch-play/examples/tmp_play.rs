#![allow(clippy::unwrap_used)]
//! Plays a file and prints when white pictures were shown and the errors.
use std::time::{Duration, Instant};
fn main() {
    let path = std::env::args().nth(1).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let mut p = pixelpouch_play::Player::open(
        path.as_ref(),
        |i| i.get_pixel(i.width() / 2, i.height() / 2).0[0] > 128,
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    println!("{:?}", p.info());
    let start = Instant::now();
    p.play();
    let epoch = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    };
    let (mut n, mut was) = (0, false);
    while p.is_playing() && start.elapsed() < Duration::from_secs(15) {
        if let Some(white) = p.update() {
            n += 1;
            if n == 1 {
                println!("first picture after {:?}", start.elapsed());
            }
            if white && !was {
                println!(
                    "white epoch {:.3} wall {:.3} position {:.3}",
                    epoch(),
                    start.elapsed().as_secs_f64(),
                    p.position().as_secs_f64()
                );
            }
            was = white;
        }
        let _ = rx.recv_timeout(p.wait().unwrap_or(Duration::from_millis(50)));
    }
    println!(
        "END after {:?} at {:?} pictures {n} error {:?} sound {:?}",
        start.elapsed(),
        p.position(),
        p.error(),
        p.sound_error()
    );
}
