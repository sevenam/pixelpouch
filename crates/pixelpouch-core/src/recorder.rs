//! What the app and `pixelpouch-cli` share for recording: where they put
//! unfinished videos, and stopping the recording that `pixelpouch-cli` makes from another terminal or
//! a script.
//!
//! While it records it listens on a socket of its own, which also makes sure
//! that there is only one. It answers [`STOP`] with `ok` once the video is
//! saved or the recording called off, and hangs up if it failed.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ListenerOptions, Name};

use crate::instance;

const STOP: &str = "stop";

/// The folder for videos until they are in the library. That may be slow or
/// synchronised with other computers.
#[must_use]
pub fn folder() -> PathBuf {
    directories::ProjectDirs::from("", "", crate::APP_NAME)
        .map_or_else(std::env::temp_dir, |dirs| dirs.data_local_dir().to_owned())
        .join("recordings")
}

/// Why the recording could not be stopped.
#[derive(Debug, thiserror::Error)]
pub enum StopError {
    #[error("nothing is being recorded from the terminal")]
    NotRecording,
    #[error("the recording ended without a video; it says why where it was started")]
    NoVideo,
}

/// The listening end, owned by whoever records.
#[derive(Debug)]
pub struct Listener(LocalSocketListener);

/// Someone who asked for the recording to stop and waits for the video.
/// Dropping this tells them that it failed.
#[derive(Debug)]
pub struct Waiting(LocalSocketStream);

impl Listener {
    /// Fails with [`io::ErrorKind::AddrInUse`] if there is a recording
    /// already.
    pub fn new() -> io::Result<Self> {
        Self::at(&instance::name_for(Some("recording"))?)
    }

    fn at(name: &Name<'_>) -> io::Result<Self> {
        if instance::send(name, instance::PING).is_ok() {
            return Err(io::ErrorKind::AddrInUse.into());
        }
        // The file of one that crashed is replaced, as nobody listens there.
        ListenerOptions::new()
            .name(name.borrow())
            .try_overwrite(true)
            .max_spin_time(Duration::from_millis(200))
            .create_sync()
            .map(Self)
    }

    /// Waits until someone wants the recording to stop.
    pub fn wait(&self) -> io::Result<Waiting> {
        loop {
            let asked = self.0.accept().and_then(|stream| {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                (&mut reader).take(256).read_line(&mut line)?;
                let waiting = Waiting(reader.into_inner());
                match line.trim() {
                    STOP => Ok(Some(waiting)),
                    instance::PING => waiting.done().map(|()| None),
                    _ => Ok(None),
                }
            });
            match asked {
                Ok(Some(waiting)) => return Ok(waiting),
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!(error = %e, "bad request");
                    // In case it is one that stays.
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

impl Waiting {
    /// Tells them that the video is there, or that the recording was stopped
    /// before there was anything to save.
    pub fn done(mut self) -> io::Result<()> {
        self.0.write_all(b"ok\n")?;
        self.0.flush()
    }
}

/// Stops the recording that is being made in a terminal, and waits until the
/// video is saved. Also calls off one that hasn't begun yet.
pub fn stop() -> Result<(), StopError> {
    let name = instance::name_for(Some("recording")).map_err(|_| StopError::NotRecording)?;
    stop_at(&name)
}

fn stop_at(name: &Name<'_>) -> Result<(), StopError> {
    // Whoever is there answers this at once.
    instance::send(name, instance::PING).map_err(|_| StopError::NotRecording)?;
    instance::send(name, STOP).map_err(|e| {
        tracing::debug!(error = %e, "no video");
        StopError::NoVideo
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_is_one_recording_and_it_can_be_stopped() {
        // Not that of a real recording.
        let purpose = format!("recording-test-{}", std::process::id());
        let name = instance::name_for(Some(&purpose)).expect("name");
        assert!(matches!(stop_at(&name), Err(StopError::NotRecording)));

        let listener = Listener::at(&name).expect("listen");
        let recording = std::thread::spawn(move || {
            listener.wait().expect("the first").done().expect("answer");
            drop(listener.wait().expect("the second"));
        });
        let second = Listener::at(&name).expect_err("there is one");
        assert_eq!(second.kind(), io::ErrorKind::AddrInUse);
        stop_at(&name).expect("saved");
        assert!(matches!(stop_at(&name), Err(StopError::NoVideo)));
        recording.join().expect("thread");
        assert!(matches!(stop_at(&name), Err(StopError::NotRecording)));
        // It can be used again.
        Listener::at(&name).expect("listen again");
    }
}
