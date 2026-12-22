//! A PNG encoder for copying screenshots (#24), which has to be quick: it
//! compresses strips of the image at the same time, on all cores. The files
//! are a bit larger than those of [`crate::layout::encode`].

use flate2::{Compress, Compression, FlushCompress, Status};
use image::RgbaImage;
use rayon::prelude::*;
use simd_adler32::Adler32;

use crate::{Error, Result};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
/// How many rows are compressed together.
const STRIP: usize = 64;
/// What the PNG format calls the filter that stores how a pixel differs
/// from the one above. Most of a screenshot is the same as what is above it.
const FILTER_UP: u8 = 2;

/// Encodes `image` as a PNG, without an alpha channel if it is opaque.
pub fn encode_fast(image: &RgbaImage) -> Result<Vec<u8>> {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Err(Error::Image("it is empty".into()));
    }
    let stride = width as usize * 4;
    let pixels = image.as_raw();
    let is_opaque = pixels
        .par_chunks(stride)
        .all(|row| row.as_chunks::<4>().0.iter().all(|p| p[3] == u8::MAX));

    let last = pixels.len().div_ceil(stride * STRIP) - 1;
    let strips = pixels
        .par_chunks(stride * STRIP)
        .enumerate()
        .map(|(i, strip)| {
            let above = i.checked_sub(1).map(|_| {
                let start = i * stride * STRIP;
                &pixels[start - stride..start]
            });
            let rows = if is_opaque {
                filter::<3>(strip, above, stride)
            } else {
                filter::<4>(strip, above, stride)
            };
            let mut sum = Adler32::new();
            sum.write(&rows);
            Ok((deflate(&rows, i == last)?, sum.finish(), rows.len()))
        })
        .collect::<Result<Vec<_>>>()?;

    // The strips are one zlib stream: its header, for a fast compressor,
    // what each of them was compressed to, and the checksum of them all.
    let mut data = vec![0x78, 0x01];
    let mut sum = 1;
    for (compressed, strip_sum, length) in strips {
        data.extend_from_slice(&compressed);
        sum = combine(sum, strip_sum, length);
    }
    data.extend_from_slice(&sum.to_be_bytes());

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    // 8 bits per channel, RGB or RGBA; the only way to compress and to
    // filter there is; not interlaced.
    header.extend_from_slice(&[8, if is_opaque { 2 } else { 6 }, 0, 0, 0]);

    let mut out = Vec::with_capacity(data.len() + 64);
    out.extend_from_slice(&SIGNATURE);
    chunk(&mut out, *b"IHDR", &header)?;
    chunk(&mut out, *b"IDAT", &data)?;
    chunk(&mut out, *b"IEND", &[])?;
    Ok(out)
}

/// The rows of `strip` as they are compressed: each starts with its filter,
/// and has the first `N` channels of its pixels. `above` is the row before
/// them, `None` at the top of the image.
fn filter<const N: usize>(strip: &[u8], above: Option<&[u8]>, stride: usize) -> Vec<u8> {
    let zeros = vec![0; if above.is_some() { 0 } else { stride }];
    let mut above = above.unwrap_or(&zeros);
    let rows = strip.len() / stride;
    let mut out = vec![0; rows * (stride / 4 * N + 1)];
    for (row, to) in strip
        .chunks_exact(stride)
        .zip(out.chunks_exact_mut(stride / 4 * N + 1))
    {
        to[0] = FILTER_UP;
        let to = to[1..].as_chunks_mut::<N>().0;
        let from = row.as_chunks::<4>().0.iter().zip(above.as_chunks::<4>().0);
        for (to, (p, q)) in to.iter_mut().zip(from) {
            for c in 0..N {
                to[c] = p[c].wrapping_sub(q[c]);
            }
        }
        above = row;
    }
    out
}

/// Compresses a part of a stream, so that what comes after it can follow
/// right behind.
fn deflate(bytes: &[u8], is_last: bool) -> Result<Vec<u8>> {
    let flush = if is_last {
        FlushCompress::Finish
    } else {
        FlushCompress::Sync
    };
    let mut compress = Compress::new(Compression::fast(), false);
    let mut out = Vec::with_capacity(bytes.len() / 4 + 1024);
    loop {
        let read = usize::try_from(compress.total_in()).unwrap_or(usize::MAX);
        let status = compress
            .compress_vec(&bytes[read..], &mut out, flush)
            .map_err(|e| Error::Image(e.to_string()))?;
        // There may be more to come for as long as it fills all the room.
        if status == Status::StreamEnd || (!is_last && out.len() < out.capacity()) {
            return Ok(out);
        }
        out.reserve(out.capacity().max(1024));
    }
}

/// The Adler-32 checksum of two parts in a row, from theirs and the length
/// of the second.
fn combine(first: u32, second: u32, second_len: usize) -> u32 {
    const BASE: u64 = 65521;
    let halves = |sum: u32| (u64::from(sum & 0xffff), u64::from(sum >> 16));
    let ((a1, b1), (a2, b2)) = (halves(first), halves(second));
    let length = second_len as u64 % BASE;
    let a = (a1 + a2 + BASE - 1) % BASE;
    let b = (b1 + b2 + length * (a1 + BASE - 1)) % BASE;
    #[allow(clippy::cast_possible_truncation)] // both are below `BASE`
    let sum = (b << 16 | a) as u32;
    sum
}

fn chunk(out: &mut Vec<u8>, name: [u8; 4], data: &[u8]) -> Result<()> {
    let length = u32::try_from(data.len())
        .ok()
        .filter(|&l| l <= i32::MAX.cast_unsigned())
        .ok_or_else(|| Error::Image("too large for PNG".into()))?;
    out.extend_from_slice(&length.to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&name);
    out.extend_from_slice(data);
    let sum = crc32fast::hash(&out[start..]);
    out.extend_from_slice(&sum.to_be_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    /// Looks random, and doesn't compress at all.
    fn noise(width: u32, height: u32, alpha: Option<u8>) -> RgbaImage {
        let mut state = 0x2545_f491_u32;
        RgbaImage::from_fn(width, height, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [r, g, b, a] = state.to_le_bytes();
            Rgba([r, g, b, alpha.unwrap_or(a)])
        })
    }

    fn decoded(png: &[u8]) -> image::DynamicImage {
        image::load_from_memory_with_format(png, image::ImageFormat::Png).expect("a valid PNG")
    }

    #[test]
    fn images_come_back_as_they_were() {
        // Of less than a strip, exactly some, and a bit more.
        for (width, height) in [(1, 1), (7, 64), (333, 128), (640, 401)] {
            for alpha in [Some(255), None] {
                let image = noise(width, height, alpha);
                let png = decoded(&encode_fast(&image).expect("encode"));
                assert_eq!(png.color().has_alpha(), alpha.is_none(), "{width}");
                assert_eq!(png.into_rgba8(), image, "{width} × {height}");
            }
        }
    }

    #[test]
    fn plain_images_get_small() {
        let image = RgbaImage::from_pixel(1000, 1000, Rgba([240, 240, 240, 255]));
        let png = encode_fast(&image).expect("encode");
        assert!(png.len() < 40_000, "{} bytes", png.len());
        assert_eq!(decoded(&png).into_rgba8(), image);
    }

    #[test]
    fn nothing_is_not_an_image() {
        assert!(encode_fast(&RgbaImage::new(0, 5)).is_err());
    }
}
