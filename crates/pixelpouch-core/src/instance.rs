//! Talking to the PixelPouch that is running.
//!
//! It listens on a local socket (a Unix socket in a per-user folder, or a
//! per-user named pipe on Windows) for one line per connection, and answers
//! `ok` once it has taken it. [`crate::selection`] is the exception: there it
//! answers more.

use std::io::{self, BufRead as _, BufReader, Write as _};

use interprocess::local_socket::Name;
use interprocess::local_socket::prelude::*;

/// A line that only checks that an instance is running.
pub const PING: &str = "ping";

/// Sends one line to the running instance and waits until it has taken it.
/// Fails if none is running.
pub fn send(name: &Name<'_>, line: &str) -> io::Result<()> {
    let mut stream = LocalSocketStream::connect(name.borrow())?;
    stream.write_all(line.as_bytes())?;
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

/// The line that tells the running instance that another program added the
/// screenshot with this id to the library.
#[must_use]
pub fn saved_line(id: i64) -> String {
    format!("saved {id}")
}

/// Per-user socket name.
pub fn socket_name() -> io::Result<Name<'static>> {
    name_for(None)
}

/// The socket for `purpose`, or else the running instance's.
pub(crate) fn name_for(purpose: Option<&str>) -> io::Result<Name<'static>> {
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        // Named pipes are machine-wide; the user name keeps sessions apart.
        let user = std::env::var("USERNAME").unwrap_or_default();
        let purpose = purpose.map(|p| format!("-{p}")).unwrap_or_default();
        format!("{}-{user}{purpose}", crate::APP_NAME).to_ns_name::<GenericNamespaced>()
    }
    #[cfg(not(windows))]
    {
        use interprocess::local_socket::GenericFilePath;
        let dirs = directories::ProjectDirs::from("", "", crate::APP_NAME)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
        // The runtime dir (Linux) is private to the user and cleared at
        // logout; elsewhere the cache dir is the closest per-user place.
        let dir = dirs.runtime_dir().unwrap_or_else(|| dirs.cache_dir());
        std::fs::create_dir_all(dir)?;
        dir.join(format!("{}.sock", purpose.unwrap_or("instance")))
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
