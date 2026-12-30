//! Single-instance enforcement.
//!
//! The first PixelPouch listens on a local socket
//! ([`pixelpouch_core::instance`]). A later launch connects, passes on what it was started for (show the window, or a
//! capture), and exits, so the running instance does it instead.

use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::time::{Duration, Instant};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ListenerOptions, Name};
use pixelpouch_core::instance::{PING, socket_name};
use pixelpouch_core::selection;

use crate::events::{Caller, Event, EventSender, Request};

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

fn forward(name: &Name<'_>, request: Option<Request>) -> io::Result<()> {
    let line = request.map_or_else(|| PING.to_owned(), Request::to_wire);
    pixelpouch_core::instance::send(name, &line)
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
    if let Some(request) = selection::Request::from_wire(&line) {
        tracing::info!(?request, "selection for another program");
        return wait_for_selection(reader.into_inner(), request, sender.clone());
    }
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

/// Has the user select something and passes it on. That takes a while, so it
/// gets a thread of its own.
fn wait_for_selection(
    mut stream: LocalSocketStream,
    request: selection::Request,
    sender: EventSender,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("selection".to_owned())
        .spawn(move || {
            let (caller, answers) = Caller::new();
            let id = caller.id();
            sender.send(Event::Select(request, caller));
            if let Err(e) = selection::write_answer(&mut stream, &answers) {
                tracing::info!(error = %e, "the program that waited for a selection is gone");
                sender.send(Event::CallerGone(id));
            } else if request.to_record {
                // It says nothing more, but hangs up when it is done.
                let _ = stream.read(&mut [0]);
                sender.send(Event::CallerGone(id));
            }
        })
        .map(drop)
}
