//! The sound on its way to the speakers. What was heard of it is also the
//! clock for the pictures.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use pixelpouch_video::SAMPLE_RATE;

/// What both sides hear at one time.
pub type Frame = [f32; 2];

/// The sound of a video, from some time on.
#[derive(Debug)]
pub struct Feed {
    pieces: Receiver<Result<Vec<Frame>, String>>,
    piece: Vec<Frame>,
    /// How many of `piece` were handed over.
    used: usize,
    /// There are no more pieces. From here on it is silence, which counts as
    /// sound, as there can be pictures for longer.
    ended: bool,
    error: Option<String>,
    start: Duration,
    /// How many frames were handed over since then.
    done: u64,
    batch: Option<Batch>,
    /// How far it was when asked last. It never goes back.
    reached: Duration,
}

/// What was handed over last.
#[derive(Debug, Clone, Copy)]
struct Batch {
    /// How many frames there were before it.
    before: u64,
    /// When its first frame is heard.
    at: Instant,
}

fn length(frames: u64) -> Duration {
    Duration::from_nanos(frames.saturating_mul(1_000_000_000) / u64::from(SAMPLE_RATE))
}

impl Feed {
    pub fn new(start: Duration, pieces: Receiver<Result<Vec<Frame>, String>>) -> Self {
        Self {
            pieces,
            piece: Vec::new(),
            used: 0,
            ended: false,
            error: None,
            start,
            done: 0,
            batch: None,
            reached: start,
        }
    }

    /// Fills `to` with what comes next, which is heard after `delay`. Where
    /// nothing is there in time it is silence, and the clock waits.
    pub fn fill(&mut self, to: &mut [Frame], now: Instant, delay: Duration) {
        let mut filled = 0;
        while filled < to.len() {
            if self.used == self.piece.len() && !self.next_piece() {
                break;
            }
            let count = (to.len() - filled).min(self.piece.len() - self.used);
            to[filled..filled + count].copy_from_slice(&self.piece[self.used..self.used + count]);
            self.used += count;
            filled += count;
        }
        to[filled..].fill([0.0; 2]);
        if self.ended {
            filled = to.len();
        }
        self.batch = Some(Batch {
            before: self.done,
            at: now + delay,
        });
        self.done += filled as u64;
    }

    fn next_piece(&mut self) -> bool {
        match self.pieces.try_recv() {
            Ok(Ok(piece)) => {
                self.piece = piece;
                self.used = 0;
                true
            }
            Ok(Err(error)) => {
                self.error = Some(error);
                self.ended = true;
                false
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.ended = true;
                false
            }
        }
    }

    /// Which time of the video is heard now.
    pub fn position(&mut self, now: Instant) -> Duration {
        if let Some(Batch { before, at }) = self.batch {
            let before = self.start + length(before);
            let position = if now >= at {
                before + (now - at)
            } else {
                before.saturating_sub(at - now)
            };
            // Not beyond what was handed over.
            let end = self.start + length(self.done);
            self.reached = self.reached.max(position.min(end));
        }
        self.reached
    }

    /// Nothing is heard until more is handed over.
    pub fn hold(&mut self, now: Instant) {
        self.position(now);
        self.batch = None;
    }

    /// Why there is no more sound, if it could not be read.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// Where speakers get the sound from.
#[derive(Debug, Clone)]
pub struct Source {
    /// `None` while there is nothing to hear.
    pub feed: Arc<Mutex<Option<Feed>>>,
    /// The bits of an `f32`.
    pub volume: Arc<AtomicU32>,
    /// Whether these speakers are still wanted.
    pub wanted: Arc<AtomicBool>,
}

impl Source {
    /// See [`Feed::fill`].
    pub fn fill(&self, to: &mut [Frame], delay: Duration) {
        to.fill([0.0; 2]);
        if !self.wanted.load(Ordering::Relaxed) {
            return;
        }
        if let Some(feed) = &mut *self.feed.lock().unwrap_or_else(PoisonError::into_inner) {
            feed.fill(to, Instant::now(), delay);
        }
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed));
        for sample in to.as_flattened_mut() {
            *sample = (*sample * volume).clamp(-1.0, 1.0);
        }
    }
}

/// Sound for speakers with another sample rate.
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Debug)]
pub struct Resampler {
    /// How many frames there are to one of the speakers.
    step: f64,
    /// Where the next one is between the first two of `ahead`.
    at: f64,
    ahead: Vec<Frame>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl Resampler {
    pub fn new(rate: u32) -> Self {
        Self {
            step: f64::from(SAMPLE_RATE) / f64::from(rate.max(1)),
            at: 0.0,
            ahead: Vec::new(),
        }
    }

    /// Hands so many frames to `to`, getting what that takes from `fill`.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    pub fn resample(
        &mut self,
        count: usize,
        fill: impl FnOnce(&mut [Frame]),
        mut to: impl FnMut(Frame),
    ) {
        if count == 0 {
            return;
        }
        let last = self.at + (count - 1) as f64 * self.step;
        let there = self.ahead.len();
        // Two for each: those before and after it.
        self.ahead.resize(there.max(last as usize + 2), [0.0; 2]);
        fill(&mut self.ahead[there..]);
        for i in 0..count {
            let at = self.at + i as f64 * self.step;
            let (index, part) = (at as usize, at.fract() as f32);
            let (a, b) = (self.ahead[index], self.ahead[index + 1]);
            to([0, 1].map(|side| a[side] + (b[side] - a[side]) * part));
        }
        let next = self.at + count as f64 * self.step;
        let used = (next as usize).min(self.ahead.len());
        self.ahead.drain(..used);
        self.at = next - used as f64;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn what_is_heard_is_the_clock() {
        let (tx, rx) = mpsc::sync_channel(9);
        let start = Duration::from_secs(5);
        let mut feed = Feed::new(start, rx);
        let now = Instant::now();
        assert_eq!(feed.position(now), start);

        // Nothing there yet.
        let mut to = [[1.0; 2]; 480];
        feed.fill(&mut to, now, Duration::ZERO);
        assert_eq!(to, [[0.0; 2]; 480]);
        assert_eq!(feed.position(now + 5 * MS), start);

        // 15 ms, heard 20 ms later.
        tx.send(Ok(vec![[0.5; 2]; 720])).expect("send");
        feed.fill(&mut to, now, 20 * MS);
        assert_eq!(to, [[0.5; 2]; 480]);
        assert_eq!(feed.position(now + 20 * MS), start);
        assert_eq!(feed.position(now + 24 * MS), start + 4 * MS);
        feed.fill(&mut to, now + 10 * MS, 20 * MS);
        assert_eq!((to[239], to[240]), ([0.5; 2], [0.0; 2]));
        assert_eq!(feed.position(now + 32 * MS), start + 12 * MS);
        // It doesn't go on without sound…
        assert_eq!(feed.position(now + 60 * MS), start + 15 * MS);
        // …nor back.
        assert_eq!(feed.position(now + 30 * MS), start + 15 * MS);

        // After its end it is silent, but goes on.
        drop(tx);
        feed.fill(&mut to, now + 100 * MS, Duration::ZERO);
        assert_eq!(feed.position(now + 104 * MS), start + 19 * MS);
        feed.hold(now + 105 * MS);
        assert_eq!(feed.position(now + 200 * MS), start + 20 * MS);
        assert_eq!(feed.error(), None);
    }

    #[test]
    fn sound_that_cannot_be_read_is_silent() {
        let (tx, rx) = mpsc::sync_channel(9);
        let mut feed = Feed::new(Duration::ZERO, rx);
        tx.send(Err("broken".into())).expect("send");
        let now = Instant::now();
        feed.fill(&mut [[0.0; 2]; 480], now, Duration::ZERO);
        assert_eq!(feed.error(), Some("broken"));
        assert_eq!(feed.position(now + 9 * MS), 9 * MS);
    }

    #[test]
    fn other_sample_rates_sound_the_same() {
        for rate in [44_100, 48_000, 96_000, 16_000] {
            let mut resampler = Resampler::new(rate);
            let (mut given, mut heard) = (0_u16, Vec::new());
            for count in [0, 1, 7, 441, 2, 1000] {
                let fill = |to: &mut [Frame]| {
                    for frame in to {
                        *frame = [f32::from(given), -f32::from(given)];
                        given += 1;
                    }
                };
                resampler.resample(count, fill, |frame| heard.push(frame));
            }
            assert_eq!(heard.len(), 1451);
            let step = 48_000.0 / f64::from(rate);
            for (i, [left, right]) in (0_u16..).zip(&heard) {
                let expected = f64::from(i) * step;
                assert!((f64::from(*left) - expected).abs() < 0.01, "{rate} {i}");
                assert!((f64::from(*right) + expected).abs() < 0.01, "{rate} {i}");
            }
            assert!(
                f64::from(given) < 1451.0 * step + 3.0,
                "no more than it takes"
            );
        }
    }
}
