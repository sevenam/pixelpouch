//! Events reaching the app from outside its window: global hotkeys, the tray
//! menu and other PixelPouch processes.
//!
//! They arrive on other threads, often while the main window is hidden, so
//! each one is queued and the UI woken with [`egui::Context::request_repaint`];
//! eframe then calls `App::logic`, which drains the queue.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use eframe::egui;
use pixelpouch_core::selection::{self, Answer};

use crate::app::{CaptureKind, Section};
use crate::library_location::MoveNews;
use crate::library_upkeep::News;
use crate::share::Done;

/// Something the user asked the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Capture(CaptureKind),
    /// Wait this many seconds before captures from now on.
    Delay(u32),
    /// Bring the main window to the front.
    Show,
    /// Show the main window at this section.
    Open(Section),
    /// Show the screenshot with this id, which another program added to the
    /// library.
    Saved(i64),
    Quit,
}

impl Request {
    /// Text form used between instances, one request per line.
    #[must_use]
    pub fn to_wire(self) -> String {
        match self {
            Self::Capture(CaptureKind::Region) => "capture region",
            Self::Capture(CaptureKind::Window) => "capture window",
            Self::Capture(CaptureKind::FullScreen) => "capture fullscreen",
            Self::Capture(CaptureKind::LastRegion) => "capture last-region",
            Self::Capture(CaptureKind::RecordRegion) => "capture record-region",
            Self::Capture(CaptureKind::RecordWindow) => "capture record-window",
            Self::Capture(CaptureKind::RecordFullScreen) => "capture record-fullscreen",
            Self::Delay(seconds) => return format!("delay {seconds}"),
            Self::Show => "show",
            Self::Open(Section::Library) => "open library",
            Self::Open(Section::Editor) => "open editor",
            Self::Open(Section::Settings) => "open settings",
            Self::Saved(id) => return pixelpouch_core::instance::saved_line(id),
            Self::Quit => "quit",
        }
        .to_owned()
    }

    /// Parses [`Request::to_wire`]'s output.
    #[must_use]
    pub fn from_wire(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let request = match (words.next()?, words.next()) {
            ("capture", Some(kind)) => Self::Capture(CaptureKind::from_name(kind)?),
            ("delay", Some(seconds)) => Self::Delay(seconds.parse().ok()?),
            ("show", None) => Self::Show,
            ("open", Some("library")) => Self::Open(Section::Library),
            ("open", Some("editor")) => Self::Open(Section::Editor),
            ("open", Some("settings")) => Self::Open(Section::Settings),
            ("saved", Some(id)) => Self::Saved(id.parse().ok()?),
            ("quit", None) => Self::Quit,
            _ => return None,
        };
        words.next().is_none().then_some(request)
    }
}

/// Another program that waits for the user to select something.
#[derive(Debug)]
pub struct Caller {
    id: u64,
    tx: mpsc::Sender<Answer>,
}

impl Caller {
    /// The caller, and where its answer comes in.
    pub fn new() -> (Self, mpsc::Receiver<Answer>) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (tx, rx) = mpsc::channel();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        (Self { id, tx }, rx)
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn answer(self, answer: Answer) {
        // It may be gone by now.
        let _ = self.tx.send(answer);
    }
}

/// An event waiting for the UI thread.
#[derive(Debug)]
pub enum Event {
    Request(Request),
    /// Have the user select something for another program.
    Select(selection::Request, Caller),
    /// The program with this [`Caller::id`] no longer waits, or is done
    /// recording what was selected.
    CallerGone(u64),
    /// A global hotkey with this id was pressed.
    Hotkey(u32),
    /// A tray menu item was chosen.
    Menu(tray_icon::menu::MenuId),
    /// The desktop portal registered or changed the global shortcuts.
    ShortcutsChanged,
    /// The library writer finished saving a capture.
    Saved(Box<pixelpouch_library::SaveResult>),
    /// The text in this screenshot was read; `None` if only how the text
    /// reader is doing changed.
    TextRead(Option<i64>),
    /// The thread that looks after the library's folder has something to say.
    Upkeep(News),
    /// Copying or saving screenshots in the background is done.
    Shared(Done),
    /// A GIF was made from a video, or that failed or was cancelled.
    GifSaved(crate::gif_export::Saved),
    /// The same for trimming a video.
    Trimmed(Box<crate::video_trim::Trimmed>),
    /// Looking for a newer version got further.
    Updates(crate::updates::Status),
    /// The user has allowed PixelPouch to record the screen (macOS).
    ScreenAllowed,
    /// The recorder is done with its file.
    RecordingEnded,
    /// A recording is in the library, or why it isn't.
    RecordingSaved(Box<crate::recording::Saved>),
    /// Moving the library to another folder got further.
    Move(Box<MoveNews>),
}

/// Hands events to the UI thread and wakes it.
#[derive(Debug, Clone)]
pub struct EventSender {
    tx: mpsc::Sender<Event>,
    ctx: egui::Context,
}

impl EventSender {
    pub fn send(&self, event: Event) {
        // The receiver only goes away when the app is shutting down.
        if self.tx.send(event).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

/// Creates the queue: senders for the event sources, the receiver for the app.
pub fn channel(ctx: &egui::Context) -> (EventSender, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    (
        EventSender {
            tx,
            ctx: ctx.clone(),
        },
        rx,
    )
}

/// Forwards global hotkey presses and tray events to `sender`.
pub fn forward_system_events(sender: &EventSender) {
    let hotkeys = sender.clone();
    global_hotkey::GlobalHotKeyEvent::set_event_handler(Some(
        move |event: global_hotkey::GlobalHotKeyEvent| {
            if event.state() == global_hotkey::HotKeyState::Pressed {
                hotkeys.send(Event::Hotkey(event.id()));
            }
        },
    ));

    let menu = sender.clone();
    tray_icon::menu::MenuEvent::set_event_handler(Some(std::sync::Arc::new(
        move |event: tray_icon::menu::MenuEvent| {
            menu.send(Event::Menu(event.id));
        },
    )));

    let tray = sender.clone();
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| {
        // A plain left click on the icon opens the window; the menu is on
        // the right button.
        if let tray_icon::TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } = event
        {
            tray.send(Event::Request(Request::Show));
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format_round_trips() {
        let all = [
            Request::Capture(CaptureKind::Region),
            Request::Capture(CaptureKind::Window),
            Request::Capture(CaptureKind::FullScreen),
            Request::Capture(CaptureKind::LastRegion),
            Request::Capture(CaptureKind::RecordRegion),
            Request::Capture(CaptureKind::RecordWindow),
            Request::Capture(CaptureKind::RecordFullScreen),
            Request::Delay(3),
            Request::Show,
            Request::Open(Section::Library),
            Request::Open(Section::Editor),
            Request::Open(Section::Settings),
            Request::Saved(42),
            Request::Quit,
        ];
        for request in all {
            assert_eq!(Request::from_wire(&request.to_wire()), Some(request));
        }
    }

    #[test]
    fn junk_is_rejected() {
        for line in [
            "",
            "capture",
            "capture everything",
            "delay soon",
            "show me",
            "open",
            "quit now",
        ] {
            assert_eq!(Request::from_wire(line), None, "{line:?}");
        }
    }

    #[test]
    fn surrounding_whitespace_is_ignored() {
        assert_eq!(Request::from_wire("  show \r"), Some(Request::Show));
    }
}
