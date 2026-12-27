//! Times redrawing a 4K screenshot with 200 objects while they are dragged
//! (#19): `cargo run --release -p pixelpouch-editor --example editor_bench`.
//! A frame at 60 fps has 16.7 ms, of which this is the drawing.

use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use pixelpouch_editor::render::{Scene, Tiles, changed, flatten};
use pixelpouch_editor::{Document, Editor, Point, Tool};
use rayon::prelude::*;

const SIZE: (u32, u32) = (3840, 2160);
const OBJECTS: u16 = 200;
const FRAMES: u16 = 120;

fn editor() -> Editor {
    let mut editor = Editor::new(Document::default(), SIZE.0, SIZE.1);
    for i in 0..OBJECTS {
        let at = Point::new(
            f32::from(i % 20) * 185.0 + 20.0,
            f32::from(i / 20) * 205.0 + 20.0,
        );
        editor.tool = if i % 2 == 0 { Tool::Arrow } else { Tool::Box };
        editor.pointer_down(at, false, 0.0, 0.0);
        editor.pointer_move(at + Point::new(150.0, 120.0), false);
        editor.pointer_up();
    }
    editor
}

/// Drags what is selected, or draws, along `path`, redrawing after each step
/// as the app does.
fn drag(
    name: &str,
    editor: &mut Editor,
    base: &RgbaImage,
    from: Point,
    path: impl Iterator<Item = Point>,
) {
    let tiles = Tiles::new(SIZE.0, SIZE.1);
    let mut took: Vec<Duration> = Vec::new();
    let mut drawn = editor.objects().to_vec();
    let mut most = 0;
    editor.pointer_down(from, false, 4.0, 0.0);
    for to in path {
        let start = Instant::now();
        editor.pointer_move(to, false);
        let mut stale = vec![false; tiles.count()];
        for object in changed(&drawn, editor.objects()) {
            for tile in tiles.of(object) {
                stale[tile] = true;
            }
        }
        let stale: Vec<usize> = (0..stale.len()).filter(|&i| stale[i]).collect();
        let scene = Scene::new(editor.objects());
        let pixels: Vec<Vec<u8>> = stale
            .par_iter()
            .map(|&i| {
                let tile = tiles.get(i);
                let mut out = vec![0; (tile.width * tile.height * 4) as usize];
                scene.draw(base, tile, &mut out);
                out
            })
            .collect();
        std::hint::black_box(pixels);
        took.push(start.elapsed());
        most = most.max(stale.len());
        drawn = editor.objects().to_vec();
    }
    editor.pointer_up();
    took.sort_unstable();
    println!(
        "{name}: median {:.2?}, slowest {:.2?}, up to {most} of {} tiles",
        took[took.len() / 2],
        took[took.len() - 1],
        tiles.count()
    );
}

/// Small moves around `from`.
fn shake(from: Point) -> impl Iterator<Item = Point> {
    (1..=FRAMES).map(move |i| from + Point::new(f32::from(i % 40), f32::from(i % 30)))
}

/// All over the screenshot, in a line of 2000 points.
fn doodle() -> impl Iterator<Item = Point> {
    (1..=2000_u16).map(|i| {
        let t = f32::from(i) / 40.0;
        Point::new(
            1900.0 + 1800.0 * (t * 1.03).sin(),
            1050.0 + 1000.0 * (t * 0.71).cos(),
        )
    })
}

fn main() {
    let base = RgbaImage::from_pixel(SIZE.0, SIZE.1, Rgba([240, 240, 240, 255]));
    let mut editor = editor();
    println!("{} threads", rayon::current_num_threads());
    // On the left side of the second object, a box.
    let grab = Point::new(205.0, 80.0);
    editor.cancel();
    drag("dragging one object", &mut editor, &base, grab, shake(grab));
    editor.select_all();
    let grab = editor.objects()[1]
        .bounds()
        .map_or(grab, |b| Point::new(b.min.x + 2.0, b.center().y));
    drag("dragging all 200", &mut editor, &base, grab, shake(grab));
    editor.choose(Tool::Freehand);
    let start = Point::new(1900.0, 2050.0);
    drag("drawing a long line", &mut editor, &base, start, doodle());
    let mut image = base.clone();
    let start = Instant::now();
    flatten(&mut image, editor.document());
    println!("flattening: {:.2?}", start.elapsed());
}
