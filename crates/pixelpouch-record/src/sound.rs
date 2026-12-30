//! The sound of a recording: what the computer plays, the microphone, or both
//! mixed into one track.
//!
//! The systems hand over sound in pieces, from threads of their own, and may
//! leave out silence. So each piece goes where it belongs by its time.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::{Error, Result, Signals};

/// Samples in a second, for each channel.
pub const SAMPLE_RATE: u32 = 48_000;
/// Left and right.
pub const CHANNELS: u32 = 2;
/// Bits per second when compressed.
pub const BIT_RATE: u32 = 160_000;
/// How late a piece may come.
pub const DELAY: Duration = Duration::from_millis(250);
/// How far the time of a piece may be off before it isn't put right after the
/// one before.
const TOLERANCE: i64 = SAMPLE_RATE as i64 / 20;
/// More than this is never kept, should nobody take it.
const MOST: usize = SAMPLE_RATE as usize * 10;

/// Which sound to record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sounds {
    /// What the computer plays.
    pub computer: bool,
    pub microphone: bool,
}

/// One of the sounds, as it comes in.
#[derive(Debug)]
pub struct Track {
    /// What times are counted from.
    epoch: Instant,
    queue: Mutex<Queue>,
}

#[derive(Debug, Default)]
struct Queue {
    /// When the first of `samples` is to be heard, counted in samples.
    start: i64,
    /// Left and right.
    samples: VecDeque<[f32; 2]>,
}

impl Queue {
    fn end(&self) -> i64 {
        self.start + length(self.samples.len())
    }
}

#[allow(clippy::cast_possible_wrap)] // there are at most `MOST`
fn length(samples: usize) -> i64 {
    samples as i64
}

fn count(samples: i64) -> usize {
    usize::try_from(samples).unwrap_or_default()
}

/// The first sample at or after this time.
pub fn samples_in(time: Duration) -> i64 {
    i64::try_from(time.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000).unwrap_or(i64::MAX)
}

impl Track {
    fn new(epoch: Instant) -> Self {
        Self {
            epoch,
            queue: Mutex::default(),
        }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a piece of which the first sample was heard at `at`.
    pub fn add(&self, at: Instant, piece: impl IntoIterator<Item = [f32; 2]>) {
        let Some(at) = at.checked_duration_since(self.epoch) else {
            return;
        };
        let mut queue = self.queue();
        let late = samples_in(at) - queue.end();
        let mut skipped = 0;
        if late > TOLERANCE {
            if count(late) >= MOST {
                queue.samples.clear();
                queue.start = samples_in(at);
            } else {
                queue
                    .samples
                    .extend(std::iter::repeat_n([0.0; 2], count(late)));
            }
        } else if late < -TOLERANCE {
            skipped = count(-late);
        }
        queue.samples.extend(piece.into_iter().skip(skipped));
        let excess = queue.samples.len().saturating_sub(MOST);
        queue.samples.drain(..excess);
        queue.start += length(excess);
    }

    /// Adds what there is from `from` on to `mix`, and forgets it.
    fn mix(&self, from: i64, mix: &mut [[f32; 2]]) {
        let mut queue = self.queue();
        let old = count(from - queue.start).min(queue.samples.len());
        queue.samples.drain(..old);
        queue.start += length(old);
        let before = count(queue.start - from).min(mix.len());
        let there = queue.samples.len().min(mix.len() - before);
        for (to, sample) in mix[before..].iter_mut().zip(queue.samples.drain(..there)) {
            to[0] += sample[0];
            to[1] += sample[1];
        }
        queue.start += length(there);
        if queue.samples.is_empty() {
            // What comes later than this is too late.
            queue.start = queue.start.max(from + length(mix.len()));
        }
    }
}

/// All the sound that is recorded, while this is there.
pub struct Sound {
    epoch: Instant,
    tracks: Vec<Arc<Track>>,
    /// What records it, until this is dropped.
    sources: Vec<Box<dyn Any>>,
    /// Up to where it has been taken.
    taken: i64,
}

impl Sound {
    /// Starts to record, unless stopped before the user allows it. `None` if it is to be silent.
    pub fn start(sounds: Sounds, signals: &Signals) -> Result<Option<Self>> {
        if sounds == Sounds::default() {
            return Ok(None);
        }
        let mut sound = Self::new(Instant::now());
        // What asks the user for something first.
        if sounds.microphone {
            let source = crate::microphone(sound.track(), signals)
                .map_err(could_not("the microphone", "Turn off \"Microphone\""))?;
            sound.sources.push(source);
        }
        if sounds.computer {
            let source = crate::computer_sound(sound.track()).map_err(could_not(
                "what the computer plays",
                "Turn off \"Computer sound\"",
            ))?;
            sound.sources.push(source);
        }
        Ok(Some(sound))
    }

    pub fn new(epoch: Instant) -> Self {
        Self {
            epoch,
            tracks: Vec::new(),
            sources: Vec::new(),
            taken: 0,
        }
    }

    fn track(&mut self) -> Arc<Track> {
        let track = Arc::new(Track::new(self.epoch));
        self.tracks.push(Arc::clone(&track));
        track
    }

    /// The sound since the last call, up to `end` in a video that started at
    /// `started`.
    pub fn take(&mut self, started: Instant, end: Duration) -> Vec<i16> {
        let offset = samples_in(started.saturating_duration_since(self.epoch));
        let more = count(samples_in(end) - self.taken);
        let mut mix = vec![[0.0; 2]; more];
        for track in &self.tracks {
            track.mix(offset + self.taken, &mut mix);
        }
        self.taken += length(more);
        mix.into_iter().flatten().map(to_i16).collect()
    }
}

fn could_not(what: &str, instead: &str) -> impl FnOnce(Error) -> Error {
    move |e| match e {
        Error::Cancelled => e,
        e => Error::Recording(format!(
            "could not record {what}: {e}. {instead} in the settings to record without it"
        )),
    }
}

#[allow(clippy::cast_possible_truncation)] // it is in range
fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: usize = SAMPLE_RATE as usize;

    fn sound(tracks: usize) -> (Instant, Sound) {
        let epoch = Instant::now();
        let mut sound = Sound::new(epoch);
        for _ in 0..tracks {
            sound.track();
        }
        (epoch, sound)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The left channel, with each run of the same value as one.
    fn runs(samples: &[i16]) -> Vec<(i16, usize)> {
        let mut runs: Vec<(i16, usize)> = Vec::new();
        for pair in samples.as_chunks::<2>().0 {
            match runs.last_mut() {
                Some((value, n)) if *value == pair[0] => *n += 1,
                _ => runs.push((pair[0], 1)),
            }
        }
        runs
    }

    #[test]
    fn a_piece_goes_where_it_belongs() {
        let (epoch, mut sound) = sound(1);
        sound.tracks[0].add(epoch + ms(1500), vec![[1.0, -1.0]; SECOND / 2]);
        // The video starts a second later.
        let started = epoch + ms(1000);
        let taken = sound.take(started, ms(700));
        assert_eq!(runs(&taken), [(0, SECOND / 2), (i16::MAX, SECOND / 5)]);
        assert_eq!(taken[taken.len() - 1], -i16::MAX);
        let taken = sound.take(started, ms(1200));
        assert_eq!(runs(&taken), [(i16::MAX, SECOND * 3 / 10), (0, SECOND / 5)]);
    }

    #[test]
    fn small_differences_in_time_leave_no_gaps() {
        let (epoch, mut sound) = sound(1);
        for i in 0..10 {
            let off = if i % 2 == 0 { 0 } else { 20 };
            sound.tracks[0].add(epoch + ms(i * 100 + off), vec![[1.0; 2]; SECOND / 10]);
        }
        assert_eq!(runs(&sound.take(epoch, ms(1000))), [(i16::MAX, SECOND)]);
    }

    #[test]
    fn what_comes_twice_or_too_late_is_left_out() {
        let (epoch, mut sound) = sound(1);
        sound.tracks[0].add(epoch, vec![[1.0; 2]; SECOND]);
        sound.tracks[0].add(epoch + ms(500), vec![[0.5; 2]; SECOND]);
        let taken = sound.take(epoch, ms(2000));
        assert_eq!(
            runs(&taken),
            [(i16::MAX, SECOND), (16384, SECOND / 2), (0, SECOND / 2)]
        );
        sound.tracks[0].add(epoch + ms(1800), vec![[1.0; 2]; SECOND / 2]);
        let taken = sound.take(epoch, ms(2500));
        assert_eq!(runs(&taken), [(i16::MAX, SECOND * 3 / 10), (0, SECOND / 5)]);
    }

    #[test]
    fn both_are_heard_and_too_loud_is_as_loud_as_can_be() {
        let (epoch, mut sound) = sound(2);
        sound.tracks[0].add(epoch, vec![[0.75; 2]; SECOND]);
        sound.tracks[1].add(epoch + ms(500), vec![[0.75; 2]; SECOND]);
        let taken = sound.take(epoch, ms(1500));
        let once = to_i16(0.75);
        assert_eq!(
            runs(&taken),
            [
                (once, SECOND / 2),
                (i16::MAX, SECOND / 2),
                (once, SECOND / 2)
            ]
        );
    }

    #[test]
    fn it_never_keeps_more_than_ten_seconds() {
        let (epoch, mut sound) = sound(1);
        for i in 0..15 {
            sound.tracks[0].add(epoch + ms(i * 1000), vec![[1.0; 2]; SECOND]);
        }
        assert_eq!(sound.tracks[0].queue().samples.len(), MOST);
        let taken = sound.take(epoch, ms(15_000));
        assert_eq!(runs(&taken), [(0, SECOND * 5), (i16::MAX, SECOND * 10)]);
        // After a long silence.
        sound.tracks[0].add(epoch + ms(60_000), vec![[1.0; 2]; SECOND]);
        assert_eq!(sound.tracks[0].queue().samples.len(), SECOND);
    }
}
