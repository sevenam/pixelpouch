//! What plays the sound.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::feed::Source;

#[cfg(target_os = "linux")]
mod pipewire;
#[cfg(target_os = "linux")]
use pipewire as system;
#[cfg(any(windows, target_os = "macos"))]
mod device;
#[cfg(any(windows, target_os = "macos"))]
use device as system;

/// How long it may take until something can be heard.
const PATIENCE: Duration = Duration::from_secs(2);

/// Tells that something can be heard now.
type Ready = Box<dyn FnOnce() + Send>;

/// The system's speakers, until it is dropped. They are opened on a thread of
/// their own, as that can take a moment.
#[derive(Debug)]
pub struct Speaker {
    stopper: system::Stopper,
    wanted: Arc<AtomicBool>,
    told: Receiver<Result<(), String>>,
    state: State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Opening(Instant),
    Playing,
    Failed(String),
}

impl Speaker {
    pub fn open(mut source: Source) -> Self {
        let wanted = Arc::new(AtomicBool::new(true));
        source.wanted = Arc::clone(&wanted);
        let (stopper, end) = system::stopper();
        let (tell, told) = mpsc::channel();
        let ready = tell.clone();
        let spawned = std::thread::Builder::new()
            .name("speaker".into())
            .spawn(move || {
                let ready = Box::new(move || {
                    let _ = ready.send(Ok(()));
                });
                // It ends without an error when it is stopped.
                if let Err(e) = system::play(source, end, ready) {
                    tracing::warn!(error = %e, "no sound");
                    let _ = tell.send(Err(e));
                }
            });
        Self {
            stopper,
            wanted,
            told,
            state: match spawned {
                Ok(_) => State::Opening(Instant::now()),
                Err(e) => State::Failed(e.to_string()),
            },
        }
    }

    pub fn state(&mut self) -> &State {
        loop {
            match self.told.try_recv() {
                Ok(Ok(())) => self.state = State::Playing,
                Ok(Err(e)) => self.state = State::Failed(e),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !matches!(self.state, State::Failed(_)) {
                        self.state = State::Failed("the sound stopped".to_owned());
                    }
                    break;
                }
            }
        }
        if matches!(self.state, State::Opening(since) if since.elapsed() > PATIENCE) {
            self.state = State::Failed("the computer has no speakers that answer".to_owned());
        }
        &self.state
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        // At once; closing them may take a moment.
        self.wanted.store(false, Ordering::Relaxed);
        self.stopper.stop();
    }
}
