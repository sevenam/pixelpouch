//! Explains the macOS permission to record the screen, and helps to give it.
//!
//! What a running app may do is settled when it first asks (see
//! [`permission`]). To notice that the user has allowed it, a second,
//! short-lived PixelPouch is started to ask anew; this one then has to restart.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui;
use pixelpouch_capture::permission;

use crate::events::{Event, EventSender};

/// Has PixelPouch only tell, by its exit code, whether it may capture the
/// screen. Not in the usage text.
pub const CHECK_FLAG: &str = "--check-screen-access";

/// How often to look whether the user has allowed it: often at first, and then
/// less, as each time takes a new process.
const POLL: Duration = Duration::from_secs(1);
const SLOW_POLL: Duration = Duration::from_secs(10);
const OFTEN_FOR: Duration = Duration::from_mins(2);

/// The list of apps that may record the screen, in System Settings.
const SETTINGS_PANE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

/// What was chosen in the [`Guide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    NotNow,
    Restart,
}

/// Whether PixelPouch may record the screen, and the dialog about that.
#[derive(Debug)]
pub struct ScreenAccess {
    pub allowed: bool,
    pub guide: Option<Guide>,
}

impl ScreenAccess {
    /// Starts with the dialog if the permission is missing.
    pub fn new(sender: &EventSender) -> Self {
        let mut access = Self {
            allowed: true,
            guide: None,
        };
        if !access.check(sender) {
            tracing::info!("not allowed to record the screen");
        }
        access
    }

    /// Whether the screen can be captured now. Opens the dialog if not.
    pub fn check(&mut self, sender: &EventSender) -> bool {
        self.allowed = permission::granted();
        if !self.allowed {
            self.guide.get_or_insert_with(|| Guide::new(sender));
        }
        self.allowed
    }

    /// The user has given the permission, which usually takes a restart to
    /// have an effect.
    pub fn was_allowed(&mut self) {
        self.allowed = permission::granted();
        tracing::info!(now = self.allowed, "allowed to record the screen");
        if self.allowed {
            self.guide = None;
        } else if let Some(guide) = &mut self.guide {
            guide.allowed = true;
        }
    }
}

/// The dialog that explains the permission.
#[derive(Debug)]
pub struct Guide {
    /// It was given, and PixelPouch has to restart to use it.
    allowed: bool,
    /// macOS was asked to show its own dialog, just now.
    prompted: bool,
    sender: EventSender,
    /// Looks out for the permission being given, once the user went to do
    /// that. Dropping it stops the thread.
    watcher: Option<mpsc::Sender<()>>,
}

impl Guide {
    fn new(sender: &EventSender) -> Self {
        Self {
            allowed: false,
            prompted: false,
            sender: sender.clone(),
            watcher: None,
        }
    }

    /// Sends [`Event::ScreenAllowed`] once the user has given the permission.
    fn watch(&mut self) {
        let (watcher, stopped) = mpsc::channel();
        let sender = self.sender.clone();
        let started = Instant::now();
        let spawned = std::thread::Builder::new()
            .name("screen-access".to_owned())
            .spawn(move || {
                let wait = || {
                    let often = started.elapsed() < OFTEN_FOR;
                    stopped.recv_timeout(if often { POLL } else { SLOW_POLL })
                };
                while wait() == Err(mpsc::RecvTimeoutError::Timeout) {
                    if allowed_anew() {
                        sender.send(Event::ScreenAllowed);
                        break;
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "could not look out for the screen recording permission");
        }
        self.watcher = Some(watcher);
    }

    /// Draws the dialog. `asked` is whether macOS has been asked for the
    /// permission before.
    pub fn show(&mut self, ctx: &egui::Context, asked: &mut bool) -> Option<Answer> {
        // Unlike other dialogs, a click next to it doesn't close it: that is
        // how one gets back here from System Settings.
        egui::Modal::new(egui::Id::unique("screen-access"))
            .show(ctx, |ui| {
                ui.set_max_width(440.0);
                let answer = if self.allowed {
                    restart_ui(ui)
                } else {
                    self.explain_ui(ui, asked)
                };
                let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
                answer.or(escape.then_some(Answer::NotNow))
            })
            .inner
    }

    fn explain_ui(&mut self, ui: &mut egui::Ui, asked: &mut bool) -> Option<Answer> {
        ui.heading("Allow PixelPouch to record the screen");
        ui.add_space(4.0);
        ui.label(
            "macOS needs your permission before an app can take screenshots. PixelPouch only \
             looks at the screen when you take one, and keeps your screenshots on this computer.",
        );
        ui.add_space(8.0);
        ui.label(
            "1. Choose Open System Settings below. The first time, macOS shows a message where \
             you choose it again.",
        );
        ui.label(
            "2. In the list under Screen & System Audio Recording (Screen Recording on older \
             versions of macOS), turn on PixelPouch.",
        );
        ui.label("3. When macOS offers to quit and reopen PixelPouch, choose that.");
        ui.add_space(4.0);
        ui.collapsing("PixelPouch isn't in the list, or is on already", |ui| {
            ui.label("If it isn't in the list, add it with the plus button below the list.");
            ui.label(
                "If it is on already, that can be for an earlier version of PixelPouch. Select \
                 it, remove it with the minus button, and choose Open System Settings here again.",
            );
        });
        ui.add_space(8.0);
        let answer = ui
            .horizontal(|ui| {
                if ui.button("Open System Settings").clicked() {
                    permission::request();
                    self.watch();
                    // Its dialog opens System Settings too, and would end up
                    // behind that if both were opened.
                    self.prompted = !std::mem::replace(asked, true);
                    if !self.prompted {
                        open_settings();
                    }
                }
                ui.button("Not now").clicked().then_some(Answer::NotNow)
            })
            .inner;
        if self.prompted {
            ui.weak("If macOS shows no message, choose Open System Settings once more.");
        }
        answer
    }
}

fn restart_ui(ui: &mut egui::Ui) -> Option<Answer> {
    ui.heading("PixelPouch may record the screen now");
    ui.add_space(4.0);
    ui.label("It has to restart once before it can take screenshots.");
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let restart = ui.button("Restart PixelPouch").clicked();
        let later = ui.button("Later").clicked();
        if restart {
            Some(Answer::Restart)
        } else {
            later.then_some(Answer::NotNow)
        }
    })
    .inner
}

/// Opens the list of apps in System Settings.
fn open_settings() {
    let opened = Command::new("open").arg(SETTINGS_PANE).spawn();
    if let Err(e) = opened {
        tracing::warn!(error = %e, "could not open System Settings");
    }
}

/// Whether a PixelPouch started now may capture the screen.
fn allowed_anew() -> bool {
    let check = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg(CHECK_FLAG)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    });
    match check {
        Ok(status) => status.success(),
        Err(e) => {
            tracing::warn!(error = %e, "could not check the screen recording permission");
            false
        }
    }
}

/// Starts PixelPouch again as soon as this process has ended, which is up to
/// the caller.
pub fn start_again_after_exit() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(r#"while kill -0 "$0" 2>/dev/null; do sleep 0.1; done; exec "$@""#)
        .arg(std::process::id().to_string());
    // macOS gives permissions to the app, so it has to be opened as one.
    match bundle(&exe) {
        Some(app) => command.arg("open").arg(app),
        None => command.arg(&exe),
    };
    command.stdin(Stdio::null()).spawn().map(drop)
}

/// The app bundle that `exe` is in.
fn bundle(exe: &Path) -> Option<&Path> {
    exe.ancestors()
        .find(|dir| dir.extension().is_some_and(|e| e == "app"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundle_is_found() {
        let exe = Path::new("/Applications/PixelPouch.app/Contents/MacOS/pixelpouch");
        assert_eq!(bundle(exe), Some(Path::new("/Applications/PixelPouch.app")));
        assert_eq!(bundle(Path::new("/src/target/debug/pixelpouch")), None);
    }
}
