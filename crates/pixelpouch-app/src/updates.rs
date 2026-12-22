//! Finding out whether there is a newer version.
//!
//! A background thread asks GitHub for the latest release, soon after the
//! start and then once a day, or when told to. Nothing is downloaded or
//! installed: the app links to the page of the release.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use semver::Version;
use ureq::tls::{RootCerts, TlsConfig};

use crate::events::{Event, EventSender};

/// Where the project lives.
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

const CHECK_EVERY: Duration = Duration::from_hours(24);
/// Lets the app start, and a computer that was just turned on get online.
const FIRST_CHECK: Duration = Duration::from_secs(20);
const TIMEOUT: Duration = Duration::from_secs(20);

/// What is known about a newer version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Unknown,
    Checking,
    UpToDate,
    Available(Version),
    Failed(String),
}

#[derive(Debug, Clone, Copy)]
enum Command {
    CheckNow,
    Automatic(bool),
}

/// Looks for newer versions in the background.
#[derive(Debug)]
pub struct UpdateChecker {
    status: Status,
    automatic: bool,
    commands: mpsc::Sender<Command>,
}

impl UpdateChecker {
    /// With `automatic`, checks by itself. Development builds never do.
    pub fn new(automatic: bool, sender: &EventSender) -> Self {
        let (commands, rx) = mpsc::channel();
        let sender = sender.clone();
        let spawned = std::thread::Builder::new()
            .name("updates".to_owned())
            .spawn(move || run(automatic, &rx, &sender));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "could not start looking for updates");
        }
        Self {
            status: Status::Unknown,
            automatic,
            commands,
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn set_status(&mut self, status: Status) {
        self.status = status;
    }

    pub fn check_now(&mut self) {
        // The thread is only gone if it could not be started.
        self.status = match self.commands.send(Command::CheckNow) {
            Ok(()) => Status::Checking,
            Err(_) => Status::Failed("the background thread is not running".to_owned()),
        };
    }

    pub fn set_automatic(&mut self, automatic: bool) {
        if automatic != self.automatic {
            self.automatic = automatic;
            let _ = self.commands.send(Command::Automatic(automatic));
        }
    }
}

/// Runs until the app drops its end of `commands`.
fn run(mut automatic: bool, commands: &mpsc::Receiver<Command>, sender: &EventSender) {
    let mut wait = FIRST_CHECK;
    loop {
        let command = if automatic && !cfg!(debug_assertions) {
            commands.recv_timeout(wait)
        } else {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let asked = match command {
            Ok(Command::Automatic(on)) => {
                automatic = on;
                continue;
            }
            Ok(Command::CheckNow) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        wait = CHECK_EVERY;
        match latest_version(&latest_release_url(REPOSITORY)) {
            Ok(latest) => {
                tracing::info!(latest = ?latest.as_ref().map(ToString::to_string), "looked for updates");
                sender.send(Event::Updates(compare(pixelpouch_core::VERSION, latest)));
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not look for updates");
                // Being offline is no news, unless it was asked for.
                if asked {
                    sender.send(Event::Updates(Status::Failed(e)));
                }
            }
        }
    }
}

/// The page to download this version from.
pub fn release_page(version: &Version) -> String {
    format!("{REPOSITORY}/releases/tag/v{version}")
}

fn latest_release_url(repository: &str) -> String {
    let api = repository.replacen("://github.com/", "://api.github.com/repos/", 1);
    format!("{api}/releases/latest")
}

fn compare(current: &str, latest: Option<Version>) -> Status {
    match (Version::parse(current), latest) {
        (Ok(current), Some(latest)) if latest > current => Status::Available(latest),
        _ => Status::UpToDate,
    }
}

/// The version of the latest release that isn't a pre-release, or `None` if
/// there is none yet.
fn latest_version(url: &str) -> Result<Option<Version>, String> {
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: String,
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        // GitHub refuses requests without one.
        .user_agent(concat!("pixelpouch/", env!("CARGO_PKG_VERSION")))
        // The certificates the system trusts, which matters behind company proxies.
        .tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into();
    let response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call();
    let body = match response {
        Ok(mut response) => response
            .body_mut()
            .read_to_string()
            .map_err(|e| e.to_string())?,
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let release: Release =
        serde_json::from_str(&body).map_err(|_| "GitHub sent an unexpected answer".to_owned())?;
    let tag = &release.tag_name;
    Version::parse(tag.strip_prefix('v').unwrap_or(tag))
        .map(Some)
        .map_err(|_| format!("the latest release has an unusual name, {tag:?}"))
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;

    use super::*;

    /// Answers one request, and returns the address to send it to.
    fn answer(status: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}/latest", listener.local_addr().expect("address"));
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let lines = BufReader::new(stream.try_clone().expect("clone")).lines();
            for line in lines {
                if line.expect("read").is_empty() {
                    break;
                }
            }
            let length = body.len();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            )
            .expect("write");
        });
        url
    }

    #[test]
    fn reads_the_version_from_the_latest_release() {
        let url = answer("200 OK", r#"{"tag_name": "v1.4.0", "name": "1.4.0"}"#);
        assert_eq!(latest_version(&url), Ok(Some(Version::new(1, 4, 0))));
    }

    #[test]
    fn no_release_yet_is_not_an_error() {
        let url = answer("404 Not Found", "{}");
        assert_eq!(latest_version(&url), Ok(None));
    }

    #[test]
    fn other_answers_are_errors() {
        for (status, body) in [
            ("200 OK", r#"{"tag_name": "nightly"}"#),
            ("200 OK", "<html>"),
            ("403 Forbidden", "{}"),
        ] {
            assert!(latest_version(&answer(status, body)).is_err(), "{body}");
        }
    }

    #[test]
    fn only_newer_versions_are_offered() {
        let latest = |v: &str| Some(Version::parse(v).expect("version"));
        assert_eq!(
            compare("0.9.0", latest("0.10.0")),
            Status::Available(Version::new(0, 10, 0))
        );
        assert_eq!(compare("1.0.0", latest("1.0.0")), Status::UpToDate);
        assert_eq!(compare("1.1.0", latest("1.0.0")), Status::UpToDate);
        assert_eq!(
            compare("1.0.0-rc.1", latest("1.0.0")),
            Status::Available(Version::new(1, 0, 0))
        );
        assert_eq!(compare("1.0.0", None), Status::UpToDate);
    }

    #[test]
    fn asks_the_api_about_the_repository() {
        assert_eq!(
            latest_release_url("https://github.com/someone/something"),
            "https://api.github.com/repos/someone/something/releases/latest"
        );
        assert!(REPOSITORY.starts_with("https://github.com/"));
    }
}
