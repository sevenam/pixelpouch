//! Turns a part of a video into a GIF.
//!
//! A GIF has no more than 256 colours in a picture and stores pictures
//! whole, which makes it large. So only what changed since the picture before
//! is stored, with colours of its own, and nothing if nothing did.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;

use color_quant::NeuQuant;
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use image::RgbaImage;

use crate::pictures::{Cut, pictures};
use crate::{Error, Result};

/// How much a colour may differ from what is shown before it is drawn again.
/// Videos have such differences also where nothing happened.
const TOLERANCE: u8 = 6;
/// Colours in a picture, without the one for what stays as it is.
const COLORS: usize = 255;
/// How many of them are kept as they are at most, for being so common.
const EXACT: usize = 64;
/// Of so many pixels one has to have a colour for that.
const COMMON: usize = 500;

/// How far a GIF is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// Pictures so far, of [`Cut::count`].
    pub pictures: u32,
    /// How large it is so far.
    pub bytes: u64,
}

/// Writes the part `cut` of the video at `path` to `to` as a GIF. `go_on` is
/// told how far it is after each picture; if it returns `false`, this fails
/// with [`Error::Cancelled`].
pub fn save_gif(
    path: &Path,
    cut: &Cut,
    to: impl Write,
    go_on: &mut dyn FnMut(Progress) -> bool,
) -> Result<()> {
    let mut writer = GifWriter::new(to, cut.size, cut.rate)?;
    let mut stopped = None;
    pictures(path, cut, &mut |picture, times| {
        let added = writer.add(picture, times).and_then(|()| {
            let progress = Progress {
                pictures: writer.time,
                bytes: writer.encoder.get_ref().bytes,
            };
            if go_on(progress) {
                Ok(())
            } else {
                Err(Error::Cancelled)
            }
        });
        stopped = added.err();
        stopped.is_none()
    })?;
    if let Some(error) = stopped {
        return Err(error);
    }
    if writer.time == 0 {
        return Err(Error::Video("there are no pictures in this part".into()));
    }
    writer.finish(cut.count())
}

/// Counts what goes through it.
struct Counted<W> {
    to: W,
    bytes: u64,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.to.write(bytes)?;
        self.bytes += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

struct GifWriter<W: Write> {
    encoder: Encoder<Counted<W>>,
    /// Pictures a second.
    rate: u32,
    /// The colours that what is shown was made from.
    shown: RgbaImage,
    /// The last frame, which is written once it is known how long it stays,
    /// and when it is shown.
    waiting: Option<(Frame<'static>, u32)>,
    /// When the next picture is shown, in pictures.
    time: u32,
}

fn failed(error: gif::EncodingError) -> Error {
    match error {
        gif::EncodingError::Io(e) => Error::Io(e),
        other => Error::Video(other.to_string()),
    }
}

impl<W: Write> GifWriter<W> {
    fn new(to: W, (width, height): (u32, u32), rate: u32) -> Result<Self> {
        let side = |n: u32| {
            u16::try_from(n)
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| Error::Video("a GIF can't have this size".into()))
        };
        let to = Counted { to, bytes: 0 };
        let mut encoder = Encoder::new(to, side(width)?, side(height)?, &[]).map_err(failed)?;
        encoder.set_repeat(Repeat::Infinite).map_err(failed)?;
        Ok(Self {
            encoder,
            rate,
            shown: RgbaImage::new(width, height),
            waiting: None,
            time: 0,
        })
    }

    /// Shows `picture` for the time of so many pictures.
    fn add(&mut self, picture: &RgbaImage, times: u32) -> Result<()> {
        if let Some(frame) = self.changes(picture) {
            self.write_waiting(self.time)?;
            self.waiting = Some((frame, self.time));
        }
        self.time += times;
        Ok(())
    }

    /// Ends the GIF, which lasts for `count` pictures if that is more than
    /// there were.
    fn finish(mut self, count: Option<u32>) -> Result<()> {
        self.write_waiting(self.time.max(count.unwrap_or(0)))?;
        // Writes the end of the file.
        self.encoder.into_inner().map_err(failed)?.flush()?;
        Ok(())
    }

    /// Writes the last frame, which stays until this time.
    fn write_waiting(&mut self, until: u32) -> Result<()> {
        let Some((mut frame, from)) = self.waiting.take() else {
            return Ok(());
        };
        // Rounded so that it isn't too fast or slow in the end.
        let hundredths = |n: u32| {
            let n = u64::from(n);
            (n * 200 + u64::from(self.rate)) / (2 * u64::from(self.rate))
        };
        let mut left = hundredths(until) - hundredths(from);
        loop {
            // There is room for almost eleven minutes.
            frame.delay = u16::try_from(left).unwrap_or(u16::MAX);
            self.encoder.write_frame(&frame).map_err(failed)?;
            left -= u64::from(frame.delay);
            if left == 0 {
                return Ok(());
            }
            frame = nothing();
        }
    }

    /// A frame that turns what is shown into `picture`, or `None` if it looks
    /// the same.
    fn changes(&mut self, picture: &RgbaImage) -> Option<Frame<'static>> {
        let first = self.time == 0;
        let width = picture.width() as usize;
        let changed =
            |old: &[u8], new: &[u8]| first || (0..3).any(|i| old[i].abs_diff(new[i]) > TOLERANCE);
        // The area with all changes.
        let (mut left, mut right) = (usize::MAX, 0);
        let (mut top, mut bottom) = (usize::MAX, 0);
        let rows = self.shown.chunks_exact(width * 4);
        for (y, (old, new)) in rows.zip(picture.chunks_exact(width * 4)).enumerate() {
            // Most rows are quickly told to be the same.
            if !first && old == new {
                continue;
            }
            for (x, (old, new)) in old.chunks_exact(4).zip(new.chunks_exact(4)).enumerate() {
                if changed(old, new) {
                    (left, right) = (left.min(x), right.max(x));
                    (top, bottom) = (top.min(y), bottom.max(y));
                }
            }
        }
        if left > right {
            return None;
        }

        let mut pixels = Vec::with_capacity((right - left + 1) * (bottom - top + 1));
        for y in top..=bottom {
            let row = (y * width + left) * 4..(y * width + right + 1) * 4;
            let new = picture.as_raw()[row.clone()].chunks_exact(4);
            let old = self.shown.as_flat_samples_mut().samples[row].chunks_exact_mut(4);
            pixels.extend(old.zip(new).map(|(old, new)| {
                changed(old, new).then(|| {
                    old.copy_from_slice(new);
                    [new[0], new[1], new[2]]
                })
            }));
        }
        let (palette, buffer) = paint(&pixels);
        #[allow(clippy::cast_possible_truncation)] // smaller than the GIF
        let side = |n: usize| n as u16;
        Some(Frame {
            left: side(left),
            top: side(top),
            width: side(right - left + 1),
            height: side(bottom - top + 1),
            transparent: Some(CLEAR),
            dispose: DisposalMethod::Keep,
            palette: Some(palette),
            buffer: buffer.into(),
            ..Frame::default()
        })
    }
}

/// The number of the colour of what stays as it is.
const CLEAR: u8 = 0;

/// A frame that changes nothing.
fn nothing() -> Frame<'static> {
    Frame {
        width: 1,
        height: 1,
        transparent: Some(CLEAR),
        dispose: DisposalMethod::Keep,
        palette: Some(vec![0; 6]),
        buffer: vec![CLEAR].into(),
        ..Frame::default()
    }
}

/// Chooses colours for these pixels, and says which one each of them gets.
/// `None` is what stays as it is.
fn paint(pixels: &[Option<[u8; 3]>]) -> (Vec<u8>, Vec<u8>) {
    let mut counts = HashMap::<[u8; 3], usize>::new();
    for color in pixels.iter().flatten() {
        *counts.entry(*color).or_default() += 1;
    }
    let total: usize = counts.values().sum();
    let mut colors: Vec<_> = counts.into_iter().collect();
    // By colour too, so that the same picture gives the same file.
    colors.sort_unstable_by_key(|(color, n)| (std::cmp::Reverse(*n), *color));
    if colors.len() > COLORS {
        // Such as the background: it would look patched if it had another
        // shade in each frame.
        let common = |(_, n): &([u8; 3], usize)| n * COMMON > total;
        colors.truncate(colors.iter().take(EXACT).take_while(|c| common(c)).count());
    }
    let mut numbers: HashMap<[u8; 3], u8> = (1..)
        .zip(&colors)
        .map(|(n, (color, _))| (*color, n))
        .collect();

    let rest: Vec<u8> = pixels
        .iter()
        .flatten()
        .filter(|color| !numbers.contains_key(*color))
        .flat_map(|[r, g, b]| [*r, *g, *b, u8::MAX])
        .collect();
    let mut palette = vec![0; 3];
    palette.extend(colors.iter().flat_map(|(color, _)| *color));
    if !rest.is_empty() {
        // Looks at some of the pixels only if there are many.
        let step = i32::try_from(rest.len() / 4 / 20_000)
            .unwrap_or(30)
            .clamp(1, 30);
        let quant = NeuQuant::new(step, COLORS - colors.len(), &rest);
        let first = palette.len() / 3;
        palette.extend(quant.color_map_rgb());
        // Colours this close get the same one, as looking for it takes time.
        let mut found = HashMap::<[u8; 3], u8>::new();
        for color in rest.chunks_exact(4) {
            let color = [color[0], color[1], color[2]];
            let number = *found.entry(color.map(|c| c >> 2)).or_insert_with(|| {
                let [r, g, b] = color;
                let n = first + quant.index_of(&[r, g, b, u8::MAX]);
                u8::try_from(n).unwrap_or(u8::MAX)
            });
            numbers.insert(color, number);
        }
    }
    if palette.len() == 3 {
        // A GIF has no palettes of a single colour.
        palette.extend([0; 3]);
    }
    let buffer = pixels
        .iter()
        .map(|p| p.map_or(CLEAR, |color| numbers[&color]))
        .collect();
    (palette, buffer)
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    const WHITE: Rgba<u8> = Rgba([255, 255, 255, 255]);
    const RED: Rgba<u8> = Rgba([200, 10, 10, 255]);

    /// The GIF of these pictures, each shown so often.
    fn encode(pictures: &[(&RgbaImage, u32)], rate: u32, count: Option<u32>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let size = pictures[0].0.dimensions();
        let mut writer = GifWriter::new(&mut bytes, size, rate).expect("new");
        for (picture, times) in pictures {
            writer.add(picture, *times).expect("add");
        }
        writer.finish(count).expect("finish");
        bytes
    }

    /// What it shows and for how long, and the areas that were stored.
    #[allow(clippy::type_complexity)]
    fn decode(bytes: &[u8]) -> Vec<(RgbaImage, u16, (u16, u16, u16, u16))> {
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut decoder = options.read_info(bytes).expect("a GIF");
        let size = (u32::from(decoder.width()), u32::from(decoder.height()));
        let mut screen = RgbaImage::new(size.0, size.1);
        let mut shown = Vec::new();
        while let Some(frame) = decoder.read_next_frame().expect("frame") {
            let width = usize::from(frame.width);
            for (i, pixel) in frame.buffer.chunks_exact(4).enumerate() {
                if pixel[3] > 0 {
                    let x = u32::from(frame.left) + u32::try_from(i % width).expect("x");
                    let y = u32::from(frame.top) + u32::try_from(i / width).expect("y");
                    screen.put_pixel(x, y, Rgba([pixel[0], pixel[1], pixel[2], 255]));
                }
            }
            let area = (frame.left, frame.top, frame.width, frame.height);
            shown.push((screen.clone(), frame.delay, area));
        }
        shown
    }

    #[test]
    fn only_changes_are_stored() {
        let first = RgbaImage::from_pixel(40, 30, WHITE);
        let mut second = first.clone();
        second.put_pixel(10, 5, RED);
        second.put_pixel(14, 9, RED);
        // Hardly another colour: stays as it is.
        second.put_pixel(30, 20, Rgba([252, 255, 255, 255]));
        let gif = encode(&[(&first, 1), (&first, 2), (&second, 1)], 10, None);
        let shown = decode(&gif);
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[0], (first.clone(), 30, (0, 0, 40, 30)));
        assert_eq!((shown[1].1, shown[1].2), (10, (10, 5, 5, 5)));
        assert_eq!(shown[1].0.get_pixel(14, 9), &RED);
        assert_eq!(shown[1].0.get_pixel(12, 7), &WHITE);
        assert_eq!(shown[1].0.get_pixel(30, 20), &WHITE);
    }

    #[test]
    fn slow_changes_are_noticed() {
        let shades: Vec<_> = (0..=40)
            .map(|n| RgbaImage::from_pixel(4, 4, Rgba([n, n, n, 255])))
            .collect();
        let pictures: Vec<_> = shades.iter().map(|p| (p, 1)).collect();
        let shown = decode(&encode(&pictures, 10, None));
        let last = shown.last().expect("some").0.get_pixel(0, 0).0[0];
        assert!(last >= 40 - TOLERANCE, "{last}");
    }

    #[test]
    fn the_length_is_right() {
        let pictures: Vec<_> = (0..30)
            .map(|n| RgbaImage::from_pixel(4, 4, Rgba([n * 8, 0, 0, 255])))
            .collect();
        let pictures: Vec<_> = pictures.iter().map(|p| (p, 1)).collect();
        for rate in [5, 10, 15, 25] {
            let shown = decode(&encode(&pictures, rate, None));
            let length: u32 = shown.iter().map(|s| u32::from(s.1)).sum();
            assert_eq!(length, 3000 / rate, "{rate}");
        }
        // The last one stays until the end, also if that takes very long.
        let shown = decode(&encode(&pictures[..2], 10, Some(10_000)));
        let length: u32 = shown.iter().map(|s| u32::from(s.1)).sum();
        assert_eq!((shown.len(), length), (3, 100_000));
    }

    #[test]
    fn many_colours_stay_close_and_common_ones_exact() {
        let picture = RgbaImage::from_fn(256, 128, |x, y| {
            let [x, y] = [x, y].map(|n| u8::try_from(n).expect("small"));
            if y < 64 {
                Rgba([250, 251, 249, 255])
            } else {
                Rgba([x, 2 * y, 255 - x, 255])
            }
        });
        let shown = decode(&encode(&[(&picture, 1)], 10, None));
        let mut difference = 0;
        for (a, b) in picture.pixels().zip(shown[0].0.pixels()) {
            difference += (0..3)
                .map(|i| u64::from(a.0[i].abs_diff(b.0[i])))
                .sum::<u64>();
        }
        assert_eq!(shown[0].0.get_pixel(9, 9), picture.get_pixel(9, 9));
        let mean = difference / (256 * 64 * 3);
        assert!(mean < 10, "{mean}");
    }

    #[test]
    fn impossible_sizes_are_refused() {
        assert!(GifWriter::new(Vec::new(), (70_000, 10), 10).is_err());
        assert!(GifWriter::new(Vec::new(), (0, 10), 10).is_err());
    }
}
