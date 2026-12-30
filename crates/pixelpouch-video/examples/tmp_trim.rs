#![allow(missing_docs, clippy::unwrap_used)]
use std::{
    path::Path,
    time::{Duration, Instant},
};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let s = Instant::now();
    let mut calls = Vec::new();
    let r = pixelpouch_video::trim(
        Path::new(&a[1]),
        Duration::from_millis(2500),
        Duration::from_millis(17500),
        Path::new(&a[2]),
        &mut |p| {
            calls.push(p);
            true
        },
    );
    println!(
        "{r:?} {:?} {:?} {}",
        s.elapsed(),
        pixelpouch_video::info(Path::new(&a[2])),
        std::fs::metadata(&a[2]).unwrap().len()
    );
    println!("{calls:?}");
    let c = Path::new(&a[2]).with_file_name("c.mp4");
    let _ = std::fs::remove_file(&c);
    let s = Instant::now();
    let r = pixelpouch_video::trim(
        Path::new(&a[1]),
        Duration::ZERO,
        Duration::from_secs(20),
        &c,
        &mut |p| p < 0.2,
    );
    println!("cancel {r:?} {:?} left {}", s.elapsed(), c.exists());
}
