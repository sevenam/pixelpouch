//! Times what copying a 4K annotated screenshot takes, up to handing it to
//! the system (#24), which should be under 100 ms:
//! `cargo run --release -p pixelpouch-library --example copy_bench [image]`.
//!
//! On Windows the clipboard gets the PNG for copying, on Linux one that
//! `arboard` encodes like that for keeping, and on a Mac the pixels.

use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use pixelpouch_core::settings::ImageFormat;
use pixelpouch_editor::render::flatten;
use pixelpouch_editor::{Document, Editor, Point, Tool};
use pixelpouch_library::layout::encode;
use pixelpouch_library::{png, thumbs};

const SIZE: (u32, u32) = (3840, 2160);
const RUNS: usize = 9;

/// Something like a window full of text, with a picture in it.
fn screenshot() -> RgbaImage {
    RgbaImage::from_fn(SIZE.0, SIZE.1, |x, y| {
        let shade = |n: u32| u8::try_from(n % 256).unwrap_or_default();
        if x > 2400 && y > 1200 {
            let grain = (x.wrapping_mul(7919) ^ y.wrapping_mul(104_729)) >> 3 & 7;
            Rgba([
                shade(x / 9 + grain),
                shade(y / 7 + grain),
                shade((x + y) / 16),
                255,
            ])
        } else if y % 24 < 14 && x % 700 < 560 && ((x / 3).wrapping_mul(31) ^ (y / 3 * 17)) % 5 < 2
        {
            Rgba([40, 42, 54, 255])
        } else {
            Rgba([248, 248, 250, 255])
        }
    })
}

fn annotations() -> Document {
    let mut editor = Editor::new(Document::default(), SIZE.0, SIZE.1);
    for i in 0..30_u16 {
        let at = Point::new(
            f32::from(i % 6) * 600.0 + 40.0,
            f32::from(i / 6) * 400.0 + 40.0,
        );
        editor.tool = [Tool::Arrow, Tool::Box, Tool::Highlight][usize::from(i % 3)];
        editor.pointer_down(at, false, 0.0, 0.0);
        editor.pointer_move(at + Point::new(450.0, 300.0), false);
        editor.pointer_up();
    }
    editor.document().clone()
}

/// Prints the median of some runs, and returns the last result.
fn time<T>(name: &str, mut run: impl FnMut() -> T) -> T {
    let mut took: Vec<Duration> = Vec::new();
    let mut last = None;
    for _ in 0..RUNS {
        let start = Instant::now();
        last = Some(run());
        took.push(start.elapsed());
    }
    took.sort_unstable();
    println!(
        "{name}: median {:.1?}, slowest {:.1?}",
        took[RUNS / 2],
        took[RUNS - 1]
    );
    last.expect("it ran")
}

fn main() {
    let base = std::env::args_os().nth(1).map_or_else(screenshot, |path| {
        thumbs::read_image(path.as_ref()).expect("an image")
    });
    let document = annotations();
    println!("{} × {}", base.width(), base.height());
    let flat = time("flatten a copy", || {
        let mut image = base.clone();
        flatten(&mut image, &document.objects);
        image
    });
    let fast = time("encode as PNG, for copying", || {
        png::encode_fast(&flat).expect("PNG")
    });
    println!("{} KB", fast.len() / 1024);
    let png = time("encode as PNG, for keeping", || {
        encode(&flat, ImageFormat::Png).expect("PNG")
    });
    println!("{} KB", png.len() / 1024);
    time("decode it, as the library does first", || {
        image::load_from_memory(&png).expect("decode").into_rgba8()
    });
}
