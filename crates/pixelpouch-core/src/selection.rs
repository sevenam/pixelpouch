//! Letting the running PixelPouch have the user select something on the
//! screen, for a program that waits for it.
//!
//! The program sends [`Select`]'s line. PixelPouch answers `ok`, then
//! [`WAIT`] every now and then for as long as the user is selecting, and in
//! the end the [`Answer`] as a line of JSON, followed by the pixels if there
//! are any. The `wait` lines are how it finds out that the program is gone.
//!
//! Both sides may be of different versions: JSON fields may be added, but
//! not removed or changed.

use std::io::{self, BufRead, BufReader, Read as _, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, SystemTime};

use interprocess::local_socket::Name;
use interprocess::local_socket::prelude::*;
use serde::{Deserialize, Serialize};

/// Starts PixelPouch in the background, for a selection. Unlike `--hidden`,
/// its window stays away even if there is no tray icon to open it from.
pub const START_FLAG: &str = "--start-for-selection";

const WAIT: &str = "wait";
const WAIT_INTERVAL: Duration = Duration::from_millis(250);

/// What the user is to select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Select {
    /// An area.
    Region,
    /// A window, or an area.
    Window,
}

impl Select {
    /// The line that asks for it.
    #[must_use]
    pub fn to_wire(self) -> &'static str {
        match self {
            Self::Region => "select region",
            Self::Window => "select window",
        }
    }

    /// Parses [`Select::to_wire`]'s output.
    #[must_use]
    pub fn from_wire(line: &str) -> Option<Self> {
        [Self::Region, Self::Window]
            .into_iter()
            .find(|s| s.to_wire() == line.trim())
    }
}

/// How the selecting ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Captured(Selected),
    /// The user didn't want to after all.
    Cancelled,
    /// Why it didn't work.
    Failed(String),
}

/// What the user selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selected {
    /// In pixels.
    pub width: u32,
    pub height: u32,
    /// The part of the desktop it shows: x, y, width and height.
    pub bounds: (i32, i32, u32, u32),
    /// The app and title, if a window was selected.
    pub window: Option<(String, String)>,
    /// When the screen was as it shows.
    pub captured_at: SystemTime,
    /// RGBA, row by row.
    #[serde(skip)]
    pub pixels: Vec<u8>,
}

/// Why there is no [`Answer`].
#[derive(Debug, thiserror::Error)]
pub enum SelectError {
    #[error("PixelPouch isn't running")]
    NotRunning(#[source] io::Error),
    #[error("the PixelPouch that is running can't do this; update it, or quit it and try again")]
    Unknown,
    #[error("PixelPouch quit before anything was selected")]
    Quit,
}

/// Asks the running PixelPouch to have the user select something, and waits
/// until that is done.
pub fn select(name: &Name<'_>, what: Select) -> Result<Answer, SelectError> {
    let mut stream = LocalSocketStream::connect(name.borrow()).map_err(SelectError::NotRunning)?;
    writeln!(stream, "{}", what.to_wire())
        .and_then(|()| stream.flush())
        .map_err(SelectError::NotRunning)?;
    let mut reader = BufReader::new(stream);
    let mut ack = String::new();
    // Versions that don't know the request hang up.
    if reader.read_line(&mut ack).is_err() || ack.trim() != "ok" {
        return Err(SelectError::Unknown);
    }
    read_answer(&mut reader).map_err(|e| {
        tracing::debug!(error = %e, "no answer");
        SelectError::Quit
    })
}

fn read_answer(reader: &mut impl BufRead) -> io::Result<Answer> {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if line.trim() != WAIT {
            break;
        }
    }
    let mut answer = serde_json::from_str(&line)?;
    if let Answer::Captured(selected) = &mut answer {
        let size = u64::from(selected.width) * u64::from(selected.height) * 4;
        reader.take(size).read_to_end(&mut selected.pixels)?;
        if selected.pixels.len() as u64 != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(answer)
}

/// Passes on the answer when it comes. Fails if the program that asked is
/// gone; the user can stop selecting then.
pub fn write_answer(stream: &mut impl Write, answers: &Receiver<Answer>) -> io::Result<()> {
    stream.write_all(b"ok\n")?;
    loop {
        stream.flush()?;
        match answers.recv_timeout(WAIT_INTERVAL) {
            Ok(answer) => {
                serde_json::to_writer(&mut *stream, &answer)?;
                stream.write_all(b"\n")?;
                if let Answer::Captured(selected) = &answer {
                    stream.write_all(&selected.pixels)?;
                }
                return stream.flush();
            }
            Err(RecvTimeoutError::Timeout) => writeln!(stream, "{WAIT}")?,
            // PixelPouch is quitting.
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    /// What the other side makes of `answer`, given after `delay`.
    fn pass_on(answer: Answer, delay: Duration) -> io::Result<Answer> {
        let (tx, rx) = mpsc::channel();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(delay);
            tx.send(answer)
        });
        let mut wire = Vec::new();
        write_answer(&mut wire, &rx)?;
        sender.join().expect("thread").expect("send");
        let mut reader = wire.strip_prefix(b"ok\n").expect("ok");
        read_answer(&mut reader)
    }

    #[test]
    fn requests_round_trip() {
        for what in [Select::Region, Select::Window] {
            assert_eq!(Select::from_wire(what.to_wire()), Some(what));
        }
        assert_eq!(Select::from_wire("select region\r\n"), Some(Select::Region));
        assert_eq!(Select::from_wire("select"), None);
        assert_eq!(Select::from_wire("capture region"), None);
    }

    #[test]
    fn answers_round_trip() {
        let selected = Selected {
            width: 2,
            height: 1,
            bounds: (-5, 0, 2, 1),
            window: Some(("App".to_owned(), "A\n\"title\"".to_owned())),
            captured_at: SystemTime::UNIX_EPOCH + Duration::from_millis(1_234_567),
            // Line ends in the pixels don't matter.
            pixels: vec![10, 13, 10, 255, 1, 2, 3, 4],
        };
        for answer in [
            Answer::Captured(selected),
            Answer::Cancelled,
            Answer::Failed("no\nluck".to_owned()),
        ] {
            let got = pass_on(answer.clone(), Duration::ZERO).expect("answer");
            assert_eq!(got, answer);
        }
    }

    #[test]
    fn waiting_takes_as_long_as_it_takes() {
        let got = pass_on(Answer::Cancelled, WAIT_INTERVAL * 5 / 2).expect("answer");
        assert_eq!(got, Answer::Cancelled);
    }

    #[test]
    fn quitting_is_noticed() {
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let mut wire = Vec::new();
        write_answer(&mut wire, &rx).expect("write");
        assert_eq!(wire, b"ok\n");
        assert!(read_answer(&mut &b"wait\n"[..]).is_err());
    }

    #[test]
    fn a_picture_that_is_cut_off_is_an_error() {
        let line = br#"{"captured":{"width":9,"height":9,"bounds":[0,0,9,9],"window":null,"captured_at":{"secs_since_epoch":0,"nanos_since_epoch":0},"new":1}}"#;
        let mut wire = line.to_vec();
        wire.extend(b"\nabc");
        assert!(read_answer(&mut wire.as_slice()).is_err());
    }
}
