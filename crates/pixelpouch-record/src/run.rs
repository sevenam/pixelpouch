//! The recording itself: takes pictures at a steady pace until told to stop.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::sound::{DELAY, Sound};
use crate::{Error, Recording, Result, Signals};

/// Pictures in a second.
pub const RATE: u32 = 30;

/// Where the pictures come from.
pub trait Source {
    /// The picture to show now, in the format of [`crate::picture::to_nv12`],
    /// or `None` if it is the same as the last one. The first time there is
    /// always one.
    fn next(&mut self) -> Result<Option<&[u8]>>;

    /// Whether [`Self::next`] failed because the user stopped the recording
    /// with something the system offers for that.
    fn was_stopped(&self) -> bool {
        false
    }
}

/// What makes a video of them.
pub trait Encoder {
    /// Hands over the next picture, in the format of
    /// [`crate::picture::to_nv12`], or `None` to have the last one again. It is
    /// shown from picture `number` on, counted at [`RATE`].
    fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()>;

    /// Hands over the sound that follows what there was, as pairs of samples
    /// for left and right (see [`crate::sound`]). Only if there is to be sound.
    fn write_sound(&mut self, samples: &[i16]) -> Result<()>;

    /// Completes the file, for a video of this length.
    fn finish(&mut self, length: Duration) -> Result<()>;
}

/// Records to `path`, which `encoder` writes, until it is stopped. Leaves no
/// file behind if there is nothing in it.
pub fn record(
    mut source: impl Source,
    mut sound: Option<Sound>,
    mut encoder: impl Encoder,
    (width, height): (u32, u32),
    path: PathBuf,
    signals: &Signals,
) -> Result<Recording> {
    let result = run(&mut source, sound.as_mut(), &mut encoder, signals);
    signals.stop.store(true, Ordering::Relaxed);
    let was_stopped = source.was_stopped();
    // Nothing needs to watch the screen while the file is completed.
    drop(source);
    let result = result.and_then(|(duration, cut_short)| {
        if let (Some(mut sound), Some(started)) = (sound.take(), signals.started.get()) {
            // The rest may still be on its way.
            let ago = (*started + duration).elapsed();
            std::thread::sleep(DELAY.saturating_sub(ago));
            encoder.write_sound(&sound.take(*started, duration))?;
        }
        encoder.finish(duration)?;
        Ok((duration, cut_short.filter(|_| !was_stopped)))
    });
    match result {
        Ok((duration, cut_short)) => {
            if let Some(e) = &cut_short {
                tracing::warn!(error = %e, "the recording was cut short");
            }
            Ok(Recording {
                path,
                width,
                height,
                duration,
                extension: "mp4",
                cut_short,
            })
        }
        Err(e) => {
            // It has to be closed first.
            drop(encoder);
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

/// Records until it is stopped. Returns how long the video is, and why it ended
/// if that was for another reason; fails if there is nothing in it.
fn run(
    source: &mut impl Source,
    mut sound: Option<&mut Sound>,
    encoder: &mut impl Encoder,
    signals: &Signals,
) -> Result<(Duration, Option<Error>)> {
    let mut started = None;
    let mut number = 0;
    let mut spent = Spent::default();
    loop {
        let result = (|| {
            let before = Instant::now();
            let picture = source.next()?;
            let made = Instant::now();
            started.get_or_insert(made);
            encoder.write(picture, number)?;
            spent.pictures += 1;
            spent.changed += u32::from(picture.is_some());
            spent.making += made - before;
            spent.encoding += made.elapsed();
            Ok(())
        })();
        let started = match (result, started) {
            (Ok(()), Some(started)) => started,
            (Err(e), _) if number == 0 => return Err(e),
            (result, _) => {
                tracing::info!(?spent, "stopped recording early");
                return Ok((time_of(number), result.err()));
            }
        };
        // Only now, so that the time shown isn't more than there is.
        signals.started.get_or_init(|| started);
        if let Some(sound) = &mut sound {
            let samples = sound.take(started, time_of(number + 1).saturating_sub(DELAY));
            if !samples.is_empty()
                && let Err(e) = encoder.write_sound(&samples)
            {
                return Ok((time_of(number + 1), Some(e)));
            }
        }
        // Pictures there was no time for are left out: the one before is
        // shown for longer.
        number = (number + 1).max(number_at(started.elapsed()));
        while let wait = (started + time_of(number)).saturating_duration_since(Instant::now())
            && !wait.is_zero()
            && !signals.stop.load(Ordering::Relaxed)
        {
            std::thread::sleep(wait);
        }
        if signals.stop.load(Ordering::Relaxed) {
            tracing::info!(?spent, of = number, "stopped recording");
            return Ok((time_of(number), None));
        }
    }
}

/// Where the time went, for the log: there are 33 ms for each picture.
#[derive(Debug, Default)]
#[allow(dead_code)] // for `Debug`
struct Spent {
    pictures: u32,
    changed: u32,
    making: Duration,
    encoding: Duration,
}

/// When picture `number` is due.
pub fn time_of(number: u64) -> Duration {
    Duration::from_nanos(number * 1_000_000_000 / u64::from(RATE))
}

/// The picture that is shown at this time.
#[allow(clippy::cast_possible_truncation)] // 19 years
fn number_at(time: Duration) -> u64 {
    (time.as_micros() * u128::from(RATE) / 1_000_000) as u64
}

/// Bits per second: enough for text to stay sharp while it scrolls. Pictures
/// that don't change take far less.
pub fn bit_rate((width, height): (u32, u32)) -> u32 {
    let bits = u64::from(width) * u64::from(height) * u64::from(RATE) / 8;
    u32::try_from(bits.clamp(1_500_000, 40_000_000)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sound::samples_in;

    /// Different pictures, and none where `false`; fails after them.
    struct Fake {
        changes: Vec<bool>,
        asked: usize,
        picture: [u8; 1],
        was_stopped: bool,
    }

    fn fake(changes: &[bool]) -> Fake {
        Fake {
            changes: changes.to_vec(),
            asked: 0,
            picture: [0],
            was_stopped: false,
        }
    }

    impl Source for Fake {
        fn next(&mut self) -> Result<Option<&[u8]>> {
            let changed = *self
                .changes
                .get(self.asked)
                .ok_or_else(|| Error::Recording("gone".to_owned()))?;
            self.asked += 1;
            self.picture[0] += 1;
            Ok(changed.then_some(&self.picture[..]))
        }

        fn was_stopped(&self) -> bool {
            self.was_stopped
        }
    }

    #[derive(Default)]
    struct Written {
        pictures: Vec<(u64, Option<Vec<u8>>)>,
        length: Option<Duration>,
        samples: usize,
    }

    impl Encoder for &mut Written {
        fn write(&mut self, nv12: Option<&[u8]>, number: u64) -> Result<()> {
            self.pictures.push((number, nv12.map(<[u8]>::to_vec)));
            Ok(())
        }

        fn write_sound(&mut self, samples: &[i16]) -> Result<()> {
            self.samples += samples.len();
            Ok(())
        }

        fn finish(&mut self, length: Duration) -> Result<()> {
            self.length = Some(length);
            Ok(())
        }
    }

    fn record(source: Fake, written: &mut Written, signals: &Signals) -> Result<Recording> {
        super::record(
            source,
            None,
            written,
            (8, 8),
            "no-such-file".into(),
            signals,
        )
    }

    #[test]
    fn the_sound_is_as_long_as_the_video() {
        let mut written = Written::default();
        let signals = Signals::default();
        let made = super::record(
            fake(&[true; 20]),
            Some(Sound::new(Instant::now())),
            &mut written,
            (8, 8),
            "no-such-file".into(),
            &signals,
        )
        .expect("made");
        let samples = usize::try_from(samples_in(made.duration)).expect("length");
        assert!(samples > 0);
        assert_eq!(written.samples, samples * 2);
    }

    #[test]
    fn it_records_until_the_source_fails() {
        let mut written = Written::default();
        let signals = Signals::default();
        let made = record(fake(&[true, false, true, false]), &mut written, &signals).expect("made");
        let pictures: Vec<_> = written.pictures.iter().map(|(_, p)| p.clone()).collect();
        assert_eq!(pictures, [Some(vec![1]), None, Some(vec![3]), None]);
        assert!(written.pictures.is_sorted_by_key(|(n, _)| *n));
        assert!(made.duration >= time_of(4));
        assert_eq!(written.length, Some(made.duration));
        assert!(matches!(made.cut_short, Some(Error::Recording(_))));
        assert!(signals.started.get().is_some());
    }

    #[test]
    fn it_stops_when_told() {
        let signals = Signals::default();
        signals.stop.store(true, Ordering::Relaxed);
        let mut written = Written::default();
        let made = record(fake(&[true; 25]), &mut written, &signals).expect("made");
        assert_eq!(written.pictures.len(), 1);
        assert_eq!(made.duration, time_of(1));
        assert!(made.cut_short.is_none());
    }

    #[test]
    fn stopping_it_through_the_system_is_no_failure() {
        let mut source = fake(&[true, true]);
        source.was_stopped = true;
        let mut written = Written::default();
        let made = record(source, &mut written, &Signals::default()).expect("made");
        assert!(made.duration >= time_of(2));
        assert!(made.cut_short.is_none());
    }

    #[test]
    fn a_failure_at_the_start_is_one() {
        let signals = Signals::default();
        let mut written = Written::default();
        assert!(record(fake(&[]), &mut written, &signals).is_err());
        assert!(written.length.is_none());
        assert!(signals.started.get().is_none());
    }

    #[test]
    fn full_hd_gets_eight_megabits() {
        assert_eq!(bit_rate((1920, 1080)), 7_776_000);
        assert_eq!(bit_rate((128, 128)), 1_500_000);
        assert_eq!(bit_rate((4096, 2304)), 35_389_440);
    }
}
