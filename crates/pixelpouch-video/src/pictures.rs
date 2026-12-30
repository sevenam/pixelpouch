//! The pictures of a part of a video, one after the other.

use std::path::Path;
use std::time::Duration;

use image::RgbaImage;

use crate::{Error, Result};

/// Which pictures to take from a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    pub start: Duration,
    /// `None` for the end of the video.
    pub end: Option<Duration>,
    /// Pictures a second.
    pub rate: u32,
    /// How large to make them.
    pub size: (u32, u32),
}

impl Cut {
    /// How many pictures there are, if it says where it ends. Never none.
    #[must_use]
    pub fn count(&self) -> Option<u32> {
        let length = self.end?.saturating_sub(self.start);
        let count = (length.as_nanos() * u128::from(self.rate)).div_ceil(1_000_000_000);
        Some(u32::try_from(count).unwrap_or(u32::MAX).max(1))
    }
}

/// Takes a picture, to be shown this many times, and says whether to go on.
pub(crate) type Take<'a> = &'a mut dyn FnMut(&RgbaImage, u32) -> bool;

/// Hands the pictures of `cut` to `take`. There may be fewer than
/// [`Cut::count`] if the last one stays until the end.
pub(crate) fn pictures(path: &Path, cut: &Cut, take: Take<'_>) -> Result<()> {
    #[cfg(windows)]
    let result = crate::media_foundation::pictures(path, cut, take);
    #[cfg(target_os = "macos")]
    let result = crate::macos::pictures(path, cut, take);
    #[cfg(not(any(windows, target_os = "macos")))]
    let result = crate::ffmpeg::pictures(path, cut, take);
    result.map_err(Error::Video)
}

/// Picks from all pictures of a video those that are shown at the times of a
/// [`Cut`], and scales them. The others aren't even read from their buffers
/// `P`.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) struct Sampler<'a, P> {
    cut: &'a Cut,
    read: &'a dyn Fn(&P) -> std::result::Result<RgbaImage, String>,
    take: Take<'a>,
    /// What is shown until the next one comes.
    held: Option<P>,
    /// How many were handed over.
    done: u32,
}

#[cfg(any(windows, target_os = "macos", test))]
impl<'a, P> Sampler<'a, P> {
    pub fn new(
        cut: &'a Cut,
        read: &'a dyn Fn(&P) -> std::result::Result<RgbaImage, String>,
        take: Take<'a>,
    ) -> Self {
        Self {
            cut,
            read,
            take,
            held: None,
            done: 0,
        }
    }

    /// The video shows `picture` from this time on. Returns whether it takes
    /// more.
    pub fn offer(&mut self, at: Duration, picture: P) -> std::result::Result<bool, String> {
        // Those before this time show the one before.
        let since = at.saturating_sub(self.cut.start).as_nanos();
        let until = (since * u128::from(self.cut.rate)).div_ceil(1_000_000_000);
        let until = u32::try_from(until).unwrap_or(u32::MAX);
        let count = self.cut.count().unwrap_or(u32::MAX);
        let more = self.hand_over(until.min(count))?;
        self.held = Some(picture);
        Ok(more && until < count)
    }

    /// There are no more pictures.
    pub fn finish(mut self) -> std::result::Result<(), String> {
        let until = self.cut.count().unwrap_or(self.done + 1);
        self.hand_over(until).map(|_| ())
    }

    fn hand_over(&mut self, until: u32) -> std::result::Result<bool, String> {
        let times = until.saturating_sub(self.done);
        let Some(held) = self.held.as_ref().filter(|_| times > 0) else {
            // If there was none yet, the first one is for these times too.
            return Ok(true);
        };
        let picture = scale((self.read)(held)?, self.cut.size)?;
        self.done = until;
        Ok((self.take)(&picture, times))
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn scale(
    picture: RgbaImage,
    (width, height): (u32, u32),
) -> std::result::Result<RgbaImage, String> {
    use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};

    if picture.dimensions() == (width, height) {
        return Ok(picture);
    }
    let mut scaled = RgbaImage::new(width, height);
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(false);
    Resizer::new()
        .resize(&picture, &mut scaled, &options)
        .map_err(|e| e.to_string())?;
    Ok(scaled)
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    fn cut(start: u64, end: Option<u64>, rate: u32) -> Cut {
        Cut {
            start: Duration::from_millis(start),
            end: end.map(Duration::from_millis),
            rate,
            size: (2, 2),
        }
    }

    #[test]
    fn counts_pictures() {
        assert_eq!(cut(0, Some(2000), 10).count(), Some(20));
        assert_eq!(cut(500, Some(2001), 10).count(), Some(16));
        assert_eq!(cut(500, Some(500), 10).count(), Some(1));
        assert_eq!(cut(500, None, 10).count(), None);
    }

    /// The colour of each picture and how often it is shown, for a video
    /// that has a new one at these times.
    fn sampled(cut: &Cut, times: &[u64]) -> Vec<(u8, u32)> {
        let mut seen = Vec::new();
        let read = |n: &u8| Ok(RgbaImage::from_pixel(4, 4, Rgba([*n, 0, 0, 255])));
        let mut take = |picture: &RgbaImage, times| {
            assert_eq!(picture.dimensions(), (2, 2));
            seen.push((picture.get_pixel(1, 1).0[0], times));
            true
        };
        let mut sampler = Sampler::new(cut, &read, &mut take);
        for (n, at) in (0..).zip(times) {
            if !sampler.offer(Duration::from_millis(*at), n).expect("offer") {
                break;
            }
        }
        sampler.finish().expect("finish");
        seen
    }

    #[test]
    fn shows_what_the_video_shows_at_that_time() {
        // Faster than the cut.
        let times: Vec<u64> = (0..10).map(|n| n * 50).collect();
        assert_eq!(
            sampled(&cut(0, Some(400), 10), &times),
            [(0, 1), (2, 1), (4, 1), (6, 1)]
        );
        // From the middle, where the one before is still shown.
        assert_eq!(sampled(&cut(120, Some(320), 10), &times), [(2, 1), (4, 1)]);
        // Slower, and over before the end.
        assert_eq!(
            sampled(&cut(0, Some(1000), 10), &[0, 250, 600]),
            [(0, 3), (1, 3), (2, 4)]
        );
        // The first one comes late.
        assert_eq!(
            sampled(&cut(0, Some(500), 10), &[200, 300]),
            [(0, 3), (1, 2)]
        );
        // To an end that isn't known.
        assert_eq!(sampled(&cut(0, None, 10), &[0, 100]), [(0, 1), (1, 1)]);
        assert_eq!(sampled(&cut(0, Some(500), 10), &[]), []);
    }

    #[test]
    fn stops_when_told_to() {
        let cut = cut(0, None, 10);
        let read = |(): &()| Ok(RgbaImage::new(2, 2));
        let mut take = |_: &RgbaImage, _| false;
        let mut sampler = Sampler::new(&cut, &read, &mut take);
        assert_eq!(sampler.offer(Duration::ZERO, ()), Ok(true));
        assert_eq!(sampler.offer(Duration::from_secs(1), ()), Ok(false));
    }
}
