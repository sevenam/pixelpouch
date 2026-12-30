//! The sound of a video, one piece after the other.

use std::path::Path;
use std::time::Duration;

use crate::{Error, Result};

/// How many samples a second [`sound`] hands over, for each side.
pub const SAMPLE_RATE: u32 = 48_000;
/// How many frames there are in a piece at most: 20 ms.
pub(crate) const PIECE: usize = 960;
/// What both sides hear at one time.
pub(crate) type Frame = [f32; 2];
/// Takes a piece of the sound, and says whether to go on.
pub(crate) type Hear<'a> = &'a mut dyn FnMut(Vec<Frame>) -> bool;

/// Hands the sound of the video at `path` to `take`, left and right, from
/// `start` on. Where there is none, it is silence; after its end nothing more
/// comes. Fails if the video has no sound.
pub fn sound(path: &Path, start: Duration, take: Hear<'_>) -> Result<()> {
    #[cfg(windows)]
    let result = crate::media_foundation::sound(path, start, take);
    #[cfg(target_os = "macos")]
    let result = crate::macos::sound(path, start, take);
    #[cfg(not(any(windows, target_os = "macos")))]
    let result = crate::ffmpeg::sound(path, start, take);
    result.map_err(Error::Video)
}

/// Puts the sound that a video has at some times where it belongs: what is
/// before the start is left out, and gaps are filled with silence.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) struct Placer<'a> {
    /// In frames, as all times here.
    start: i64,
    take: Hear<'a>,
    /// How many were handed over.
    done: i64,
}

#[cfg(any(windows, target_os = "macos", test))]
impl<'a> Placer<'a> {
    /// Times are rounded, so a gap up to this one isn't one: 5 ms.
    const TOLERANCE: i64 = SAMPLE_RATE as i64 / 200;

    pub fn new(start: Duration, take: Hear<'a>) -> Self {
        let start = i64::try_from(start.as_nanos()).unwrap_or(i64::MAX);
        Self {
            start: Self::frames(start),
            take,
            done: 0,
        }
    }

    fn frames(nanos: i64) -> i64 {
        let frames = i128::from(nanos) * i128::from(SAMPLE_RATE) / 1_000_000_000;
        i64::try_from(frames).unwrap_or(i64::MAX)
    }

    /// The video has these from `at` on, in nanoseconds. Returns whether it
    /// takes more.
    pub fn offer(&mut self, at: i64, mut piece: Vec<Frame>) -> bool {
        let mut gap = Self::frames(at) - self.start - self.done;
        if gap.abs() <= Self::TOLERANCE && self.done > 0 {
            gap = 0;
        }
        while gap > 0 {
            let length = usize::try_from(gap).unwrap_or(PIECE).min(PIECE);
            if !self.hand_over(vec![[0.0; 2]; length]) {
                return false;
            }
            gap -= i64::try_from(length).unwrap_or(gap);
        }
        let late = usize::try_from(-gap).unwrap_or(0).min(piece.len());
        piece.drain(..late);
        piece.is_empty() || self.hand_over(piece)
    }

    fn hand_over(&mut self, piece: Vec<Frame>) -> bool {
        self.done += i64::try_from(piece.len()).unwrap_or(0);
        (self.take)(piece)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    /// Pieces of 10 ms at these times, from `start` on; as the milliseconds
    /// that have sound.
    fn placed(start: u64, times: &[i64]) -> Vec<bool> {
        let mut heard = Vec::new();
        let mut take = |piece: Vec<Frame>| {
            heard.extend(piece);
            true
        };
        let mut placer = Placer::new(Duration::from_millis(start), &mut take);
        for at in times {
            assert!(placer.offer(*at, vec![[1.0; 2]; 480]));
        }
        assert_eq!(heard.len() % 48, 0);
        heard.chunks(48).map(|ms| ms[24][0] > 0.0).collect()
    }

    fn silence_then_sound(silence: usize, sound: usize) -> Vec<bool> {
        [vec![false; silence], vec![true; sound]].concat()
    }

    #[test]
    fn sound_is_where_it_belongs() {
        assert_eq!(placed(0, &[0, 10 * MS]), [true; 20]);
        assert_eq!(placed(0, &[3 * MS]), silence_then_sound(3, 10));
        assert_eq!(placed(0, &[100 * MS]), silence_then_sound(100, 10));
        // From the middle of a piece, after one that is over by then.
        assert_eq!(placed(26, &[10 * MS, 20 * MS, 30 * MS]), [true; 14]);
        // Before the start of the video, as some codecs begin.
        assert_eq!(placed(0, &[-4 * MS, 6 * MS]), [true; 16]);
    }

    #[test]
    fn gaps_are_silent_and_overlaps_left_out() {
        let gap = placed(0, &[0, 30 * MS]);
        assert_eq!(gap, [vec![true; 10], silence_then_sound(20, 10)].concat());
        assert_eq!(placed(0, &[0, 2 * MS, 12 * MS]), [true; 22]);
        // Only rounded.
        assert_eq!(placed(0, &[0, 11 * MS, 19 * MS]), [true; 30]);
    }

    #[test]
    fn stops_when_told_to() {
        let mut take = |_: Vec<Frame>| false;
        let mut placer = Placer::new(Duration::ZERO, &mut take);
        assert!(!placer.offer(1000 * MS, vec![[1.0; 2]]));
    }
}
