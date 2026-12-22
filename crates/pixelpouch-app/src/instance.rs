//! Single-instance enforcement.
//!
//! The first PixelPouch listens on a local socket (a Unix socket in a
//! per-user folder, or a per-user named pipe on Windows). A later launch
//! connects, passes on what it was started for (show the window, or a
//! capture), and exits, so the running instance does it instead.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::time::{Duration, Instant};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ListenerOptions, Name};

use crate::events::{Event, EventSender, Request};

/// The listening end, owned by the first instance.
#[derive(Debug)]
pub struct Primary {
    listener: LocalSocketListener,
}

/// Outcome of [`claim`].
#[derive(Debug)]
pub enum Claim {
    /// No other instance runs; this one is it.
    Primary(Primary),
    /// Another instance took the request.
    Forwarded,
}

/// Becomes the running instance, or hands `request` to the one already
/// running (with `None`, only checks that one is running). When the socket can't be set up at all, single-instance
/// enforcement is skipped (`None`) rather than refusing to start.
pub fn claim(request: Option<Request>) -> Option<Claim> {
    let name = match socket_name() {
        Ok(name) => name,
        Err(e) => {
            tracing::warn!(error = %e, "single-instance check unavailable");
            return None;
        }
    };
    // Two tries cover a race with an instance that was starting at the same
    // moment: its listener appears between our failed connect and our bind.
    for _ in 0..2 {
        match forward(&name, request) {
            Ok(()) => return Some(Claim::Forwarded),
            Err(e) => tracing::debug!(error = %e, "no running instance"),
        }
        // `try_overwrite` removes a socket file left by a crashed instance;
        // it is only reached when connecting just failed.
        match ListenerOptions::new()
            .name(name.borrow())
            .try_overwrite(true)
            .max_spin_time(Duration::from_millis(200))
            .create_sync()
        {
            Ok(listener) => return Some(Claim::Primary(Primary { listener })),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                tracing::warn!(error = %e, "single-instance check unavailable");
                return None;
            }
        }
    }
    None
}

/// How long [`quit_running`] waits for the other instance.
const QUIT_TIME: Duration = Duration::from_secs(15);

/// Asks the running instance to quit, and waits until it has. Returns whether
/// none is running any more.
pub fn quit_running() -> bool {
    let Ok(name) = socket_name() else {
        return false;
    };
    if forward(&name, Some(Request::Quit)).is_err() {
        return true;
    }
    let started = Instant::now();
    while started.elapsed() < QUIT_TIME {
        std::thread::sleep(Duration::from_millis(100));
        if forward(&name, None).is_err() {
            // The socket closes a moment before the process is gone, and
            // Windows can't replace its file until then.
            std::thread::sleep(Duration::from_millis(500));
            return true;
        }
    }
    false
}

/// Sent instead of a request to check that the other instance is alive.
const PING: &str = "ping";

fn forward(name: &Name<'_>, request: Option<Request>) -> io::Result<()> {
    let mut stream = LocalSocketStream::connect(name.borrow())?;
    stream.write_all(request.map_or(PING, Request::to_wire).as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    // Wait for the acknowledgement, so a request is never lost to an
    // instance that is just shutting down.
    let mut ack = String::new();
    BufReader::new(stream).read_line(&mut ack)?;
    if ack.trim() == "ok" {
        Ok(())
    } else {
        Err(io::Error::other("the running instance did not acknowledge"))
    }
}

impl Primary {
    /// Serves later launches on a background thread for the app's lifetime.
    pub fn serve(self, sender: EventSender) {
        let spawned = std::thread::Builder::new()
            .name("single-instance".to_owned())
            .spawn(move || {
                for conn in self.listener.incoming() {
                    match conn {
                        Ok(stream) => {
                            if let Err(e) = handle(stream, &sender) {
                                tracing::debug!(error = %e, "bad request from another instance");
                            }
                        }
                        Err(e) => tracing::debug!(error = %e, "accept failed"),
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "could not listen for other instances");
        }
    }
}

fn handle(stream: LocalSocketStream, sender: &EventSender) -> io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    // A well-behaved client sends one short line.
    (&mut reader).take(256).read_line(&mut line)?;
    if line.trim() != PING {
        let request = Request::from_wire(&line)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, line.trim().to_owned()))?;
        tracing::info!(?request, "request from another instance");
        sender.send(Event::Request(request));
    }
    let mut stream = reader.into_inner();
    stream.write_all(b"ok\n")?;
    stream.flush()
}

/// Per-user socket name.
fn socket_name() -> io::Result<Name<'static>> {
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        // Named pipes are machine-wide; the user name keeps sessions apart.
        let user = std::env::var("USERNAME").unwrap_or_default();
        format!("{}-{user}", pixelpouch_core::APP_NAME).to_ns_name::<GenericNamespaced>()
    }
    #[cfg(not(windows))]
    {
        use interprocess::local_socket::GenericFilePath;
        let dirs = directories::ProjectDirs::from("", "", pixelpouch_core::APP_NAME)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
        // The runtime dir (Linux) is private to the user and cleared at
        // logout; elsewhere the cache dir is the closest per-user place.
        let dir = dirs.runtime_dir().unwrap_or_else(|| dirs.cache_dir());
        std::fs::create_dir_all(dir)?;
        dir.join("instance.sock")
            .to_fs_name::<GenericFilePath>()
            .map(Name::into_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_name_is_available() {
        socket_name().expect("socket name");
    }
}
