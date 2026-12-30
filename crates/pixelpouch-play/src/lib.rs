//! Plays videos: hands over each picture when it is time for it, and plays the
//! sound meanwhile.
//!
//! `pixelpouch-video` has the system decode them. The sound is what sets the
//! pace, as a gap in it is noticed more than a picture that comes a moment
//! late. It comes out through `PipeWire` on Linux, and through `cpal` on
//! Windows and macOS.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use image::RgbaImage;
use pixelpouch_video::{Cut, Info};

mod feed;
mod speaker;

use feed::{Feed, Source};
use speaker::{Speaker, State};

/// How many pictures are decoded ahead.
const PICTURES_AHEAD: usize = 4;
/// How many pieces of sound, of about 20 ms each.
const SOUND_AHEAD: usize = 25;
/// How far the pictures may be behind before some are skipped.
const LATE: Duration = Duration::from_secs(2);
/// How long before its end a video still has a picture for sure.
const BEFORE_END: Duration = Duration::from_millis(100);
/// How often to look for a picture that is late.
const POLL: Duration = Duration::from_millis(15);
/// How often the time changes at least.
const TICK: Duration = Duration::from_millis(100);
/// The longest side of a picture; larger ones are made smaller.
const LARGEST: u32 = 3840;

/// Makes what is shown of a picture.
type Make<P> = Arc<dyn Fn(&RgbaImage) -> P + Send + Sync>;
/// Asks for [`Player::update`] to be called.
type Wake = Arc<dyn Fn() + Send + Sync>;

/// A picture and when it is shown.
struct Shown<P> {
    from: Duration,
    until: Duration,
    picture: P,
}

/// The video being decoded from some time on.
struct Reel<P> {
    start: Duration,
    pictures: Receiver<Result<Shown<P>, String>>,
    next: Option<Shown<P>>,
    /// The first picture was shown, or there is none.
    started: bool,
    /// There are no more pictures.
    done: bool,
    /// When the last picture shown is over.
    until: Duration,
    /// The sound, until there is a picture to go with it.
    sound: Option<Feed>,
}

/// A video that is played or paused. `P` is what is shown of a picture.
pub struct Player<P> {
    path: PathBuf,
    info: Info,
    make: Make<P>,
    wake: Wake,
    reel: Option<Reel<P>>,
    playing: bool,
    /// Where it is.
    at: Duration,
    /// When that was. `None` while it doesn't go on.
    since: Option<Instant>,
    /// Where to go to once the last such wish is done.
    wanted: Option<Duration>,
    /// Played to its end, so playing starts over.
    ended: bool,
    source: Source,
    speaker: Option<Speaker>,
    /// Those that may have the file open.
    threads: Vec<JoinHandle<()>>,
    error: Option<String>,
    sound_error: Option<String>,
}

impl<P> std::fmt::Debug for Player<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Player")
            .field("info", &self.info)
            .field("playing", &self.playing)
            .field("at", &self.at)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl<P: Send + 'static> Player<P> {
    /// Opens the video at `path`, paused at its start. `make` turns a picture
    /// into what is shown, on another thread. `wake` is called from there when
    /// [`Self::update`] has something to do that [`Self::wait`] didn't tell.
    pub fn open(
        path: &Path,
        make: impl Fn(&RgbaImage) -> P + Send + Sync + 'static,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> pixelpouch_video::Result<Self> {
        let info = pixelpouch_video::info(path)?;
        let mut player = Self {
            path: path.to_owned(),
            info,
            make: Arc::new(make),
            wake: Arc::new(wake),
            reel: None,
            playing: false,
            at: Duration::ZERO,
            since: None,
            wanted: None,
            ended: false,
            source: Source {
                feed: Arc::new(Mutex::new(None)),
                volume: Arc::new(AtomicU32::new(1_f32.to_bits())),
                wanted: Arc::new(AtomicBool::new(true)),
            },
            speaker: None,
            threads: Vec::new(),
            error: None,
            sound_error: None,
        };
        player.start(Duration::ZERO);
        Ok(player)
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Which time it shows, or is going to.
    pub fn position(&self) -> Duration {
        self.wanted.unwrap_or(self.at)
    }

    /// Why its pictures can't be shown.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Why its sound can't be heard.
    pub fn sound_error(&self) -> Option<&str> {
        self.sound_error.as_deref()
    }

    /// How loud it is, from 0 to 1.
    pub fn set_volume(&self, volume: f32) {
        let bits = volume.clamp(0.0, 1.0).to_bits();
        self.source.volume.store(bits, Ordering::Relaxed);
    }

    /// Plays on from where it is, or from the start if that is the end.
    pub fn play(&mut self) {
        if self.playing || self.error.is_some() {
            return;
        }
        self.playing = true;
        if std::mem::take(&mut self.ended) {
            self.seek(Duration::ZERO);
        }
        if self.info.sound {
            self.sound_error = None;
            self.speaker = Some(Speaker::open(self.source.clone()));
            self.add_sound();
        }
    }

    pub fn pause(&mut self) {
        if !self.playing {
            return;
        }
        self.advance(Instant::now());
        self.stop();
    }

    fn stop(&mut self) {
        self.playing = false;
        self.since = None;
        // An open device would keep the computer from sleeping.
        self.speaker = None;
        if let Some(feed) = &mut *self.feed() {
            feed.hold(Instant::now());
        }
    }

    /// Goes to this time. While the picture there isn't known yet, more such
    /// wishes wait, so that some are shown while a slider is dragged.
    pub fn seek(&mut self, to: Duration) {
        if self.error.is_some() {
            return;
        }
        let to = self.info.duration.map_or(to, |length| to.min(length));
        self.ended = self.info.duration == Some(to);
        if self.reel.as_ref().is_none_or(|r| r.started) {
            self.start(to);
        } else {
            self.wanted = Some(to);
        }
    }

    /// Closes the file, which couldn't be deleted or moved on Windows while it
    /// is open. That takes a moment.
    pub fn close(mut self) {
        self.stop();
        *self.feed() = None;
        self.reel = None;
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }

    /// What there is to hear.
    fn feed(&self) -> std::sync::MutexGuard<'_, Option<Feed>> {
        let feed = self.source.feed.lock();
        feed.unwrap_or_else(PoisonError::into_inner)
    }

    /// Decodes it from this time on.
    fn start(&mut self, at: Duration) {
        *self.feed() = None;
        self.reel = None;
        self.threads.retain(|t| !t.is_finished());
        self.wanted = None;
        self.since = None;
        self.at = at;
        // There is nothing to see at the end itself.
        let last = self.info.duration.map(|d| d.saturating_sub(BEFORE_END));
        let start = last.map_or(at, |last| at.min(last));
        match self.read_pictures(start) {
            Ok(pictures) => {
                self.reel = Some(Reel {
                    start,
                    pictures,
                    next: None,
                    started: false,
                    done: false,
                    until: start,
                    sound: None,
                });
                self.add_sound();
            }
            Err(e) => self.fail(e.to_string()),
        }
    }

    fn fail(&mut self, error: String) {
        self.stop();
        self.error = Some(error);
    }

    fn read_pictures(
        &mut self,
        start: Duration,
    ) -> std::io::Result<Receiver<Result<Shown<P>, String>>> {
        let size = fitting(self.info.width, self.info.height);
        let cut = Cut {
            start,
            end: self.info.duration,
            rate: rate(size),
            size,
        };
        let (tx, rx) = mpsc::sync_channel(PICTURES_AHEAD);
        let (path, make, wake) = (self.path.clone(), self.make.clone(), self.wake.clone());
        let thread = std::thread::Builder::new()
            .name("video".into())
            .spawn(move || {
                let mut count = 0;
                let time = |count: u64| {
                    start + Duration::from_nanos(count * 1_000_000_000 / u64::from(cut.rate))
                };
                // Nobody listens any more once another part is wanted.
                let result = pixelpouch_video::pictures(&path, &cut, &mut |picture, times| {
                    let from = time(count);
                    count += u64::from(times);
                    let shown = Shown {
                        from,
                        until: time(count),
                        picture: make(picture),
                    };
                    let more = tx.send(Ok(shown)).is_ok();
                    if from == start {
                        wake();
                    }
                    more
                });
                if let Err(e) = result {
                    let _ = tx.send(Err(e.to_string()));
                }
                drop(tx);
                wake();
            })?;
        self.threads.push(thread);
        Ok(rx)
    }

    /// Has the sound decoded too if it is going to be heard. Not while the
    /// video is paused, as it may go elsewhere before it is played.
    fn add_sound(&mut self) {
        if !self.info.sound || !self.playing || self.feed().is_some() {
            return;
        }
        let Some(reel) = self.reel.as_ref().filter(|r| r.sound.is_none()) else {
            return;
        };
        let start = if reel.started { self.at } else { reel.start };
        let feed = match self.read_sound(start) {
            Ok(feed) => feed,
            Err(e) => {
                self.sound_error = Some(e.to_string());
                return;
            }
        };
        match &mut self.reel {
            Some(reel) if !reel.started => reel.sound = Some(feed),
            _ => *self.feed() = Some(feed),
        }
    }

    fn read_sound(&mut self, start: Duration) -> std::io::Result<Feed> {
        let (tx, rx) = mpsc::sync_channel(SOUND_AHEAD);
        let path = self.path.clone();
        let thread = std::thread::Builder::new()
            .name("video-sound".into())
            .spawn(move || {
                let take = &mut |piece| tx.send(Ok(piece)).is_ok();
                if let Err(e) = pixelpouch_video::sound(&path, start, take) {
                    let _ = tx.send(Err(e.to_string()));
                }
            })?;
        self.threads.push(thread);
        Ok(Feed::new(start, rx))
    }

    /// Goes on to where it is by now. Returns the picture to show from now on
    /// if it is another one.
    pub fn update(&mut self) -> Option<P> {
        let now = Instant::now();
        let first = self.first_picture();
        if self.reel.as_ref().is_some_and(|r| r.started) {
            if let Some(to) = self.wanted.take() {
                self.start(to);
                return first;
            }
            self.advance(now);
        }
        let next = self.due_picture();
        self.keep_up();
        next.or(first)
    }

    /// The first picture after it went somewhere, which is shown at once.
    fn first_picture(&mut self) -> Option<P> {
        let reel = self.reel.as_mut().filter(|r| !r.started)?;
        let first = match reel.pictures.try_recv() {
            Ok(Ok(shown)) => {
                reel.until = shown.until;
                Some(shown.picture)
            }
            Ok(Err(e)) => {
                self.fail(e);
                return None;
            }
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                reel.done = true;
                None
            }
        };
        reel.started = true;
        let sound = reel.sound.take();
        if sound.is_some() {
            *self.feed() = sound;
        }
        first
    }

    /// Finds out where it is.
    fn advance(&mut self, now: Instant) {
        if !self.playing || self.reel.as_ref().is_none_or(|r| !r.started) {
            return;
        }
        let speaker = self.speaker.as_mut().map(|s| s.state().clone());
        if let Some(State::Failed(e)) = &speaker {
            // On without it; the next time it is played it is tried again.
            self.sound_error = Some(e.clone());
            self.speaker = None;
            *self.feed() = None;
            self.since = Some(now);
        }
        match speaker {
            // The sound is to start with the pictures.
            Some(State::Opening(_)) => return,
            Some(State::Playing) => {
                let heard = self
                    .feed()
                    .as_mut()
                    .map(|f| (f.position(now), f.error().map(str::to_owned)));
                if let Some((at, error)) = heard {
                    self.at = self.at.max(at);
                    self.sound_error = error;
                    self.since = Some(now);
                    return;
                }
            }
            Some(State::Failed(_)) | None => {}
        }
        if let Some(since) = self.since.replace(now) {
            self.at += now.saturating_duration_since(since);
        }
    }

    /// The last picture that should be there by now, if not shown before.
    fn due_picture(&mut self) -> Option<P> {
        let reel = self.reel.as_mut().filter(|r| r.started)?;
        let mut due = None;
        loop {
            if reel.next.is_none() && !reel.done {
                match reel.pictures.try_recv() {
                    Ok(Ok(shown)) => reel.next = Some(shown),
                    Ok(Err(e)) => {
                        self.fail(e);
                        return due;
                    }
                    Err(TryRecvError::Empty) => return due,
                    Err(TryRecvError::Disconnected) => reel.done = true,
                }
            }
            match reel.next.take_if(|next| next.from <= self.at) {
                Some(shown) => {
                    reel.until = shown.until;
                    due = Some(shown.picture);
                }
                None => return due,
            }
        }
    }

    /// Stops at the end, and skips what can't be decoded in time.
    fn keep_up(&mut self) {
        let Some(reel) = self.reel.as_ref().filter(|r| r.started && self.playing) else {
            return;
        };
        let end = match self.info.duration {
            Some(length) => length,
            None if reel.done => reel.until,
            None => Duration::MAX,
        };
        if self.at >= end {
            self.stop();
            self.at = end;
            self.ended = true;
        } else if !reel.done && reel.next.is_none() && reel.until + LATE < self.at {
            tracing::debug!(at = ?self.at, "pictures are late");
            self.start(self.at);
        }
    }

    /// How long until [`Self::update`] has something to do. `None` if nothing
    /// happens before `wake` is called.
    pub fn wait(&self) -> Option<Duration> {
        let reel = self.reel.as_ref().filter(|r| r.started && self.playing)?;
        Some(match &reel.next {
            Some(next) => next.from.saturating_sub(self.at).clamp(MS, TICK),
            None if reel.done => {
                let end = self.info.duration.unwrap_or(reel.until);
                end.saturating_sub(self.at).clamp(MS, TICK)
            }
            None => POLL,
        })
    }
}

const MS: Duration = Duration::from_millis(1);

/// How large to show pictures of this size.
fn fitting(width: u32, height: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= LARGEST {
        return (width.max(1), height.max(1));
    }
    let scaled = |side: u32| {
        let side = u64::from(side) * u64::from(LARGEST) / u64::from(longest);
        u32::try_from(side).unwrap_or(LARGEST).max(1)
    };
    (scaled(width), scaled(height))
}

/// How many pictures a second to take of this size. A picture that stays costs
/// nothing on Windows and macOS. On Linux each comes through a pipe, so for
/// large videos there are as many as PixelPouch records.
fn rate((width, height): (u32, u32)) -> u32 {
    const MOST_AT_60: u32 = 1920 * 1200;
    if cfg!(any(windows, target_os = "macos")) || width.saturating_mul(height) <= MOST_AT_60 {
        60
    } else {
        30
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_pictures_are_made_smaller() {
        assert_eq!(fitting(1920, 1080), (1920, 1080));
        assert_eq!(fitting(3840, 2160), (3840, 2160));
        assert_eq!(fitting(7680, 4320), (3840, 2160));
        assert_eq!(fitting(100, 76_800), (5, 3840));
        assert_eq!(fitting(1, 76_800), (1, 3840));
    }
}
