//! Global shortcuts through the desktop portal
//! (`org.freedesktop.portal.GlobalShortcuts`), for Wayland, where apps
//! can't grab keys themselves.
//!
//! The desktop owns the bindings: PixelPouch suggests its configured keys
//! once, when it first registers, and the user can change them in the
//! desktop's settings later. A background thread holds the portal session
//! for the app's lifetime and turns activations into capture requests.

// Only Linux has the portal; elsewhere `start` reports it unavailable.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::sync::{Arc, Mutex, PoisonError};

use global_hotkey::hotkey::{Code, HotKey, Modifiers};

use crate::events::EventSender;
use crate::hotkeys::Slot;

/// Where registering with the portal has got to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum State {
    /// Talking to the portal, or waiting for the user to approve the
    /// shortcuts in the desktop's dialog.
    #[default]
    Connecting,
    /// Registered. Each slot with the trigger the desktop assigned, which
    /// is empty when it assigned none.
    Bound(Vec<(Slot, String)>),
    /// There is no `GlobalShortcuts` portal; X11 key grabs are the fallback.
    Unavailable(String),
    /// The portal is there but registering failed or was declined.
    Failed(String),
}

/// The running portal session.
#[derive(Debug)]
pub struct PortalShortcuts {
    state: Arc<Mutex<State>>,
}

impl PortalShortcuts {
    /// Registers `shortcuts` (slot and suggested key) with the portal in
    /// the background. `sender` gets a [`crate::events::Event::ShortcutsChanged`]
    /// whenever [`Self::state`] changes, and the capture requests.
    pub fn start(shortcuts: Vec<(Slot, Option<HotKey>)>, sender: EventSender) -> Self {
        let state = Arc::new(Mutex::new(State::Connecting));
        imp::spawn(shortcuts, sender, Arc::clone(&state));
        Self { state }
    }

    pub fn state(&self) -> State {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The id a slot is registered under; the desktop remembers bindings by it.
fn shortcut_id(slot: Slot) -> Option<&'static str> {
    match slot {
        Slot::Region => Some("capture-region"),
        Slot::Window => Some("capture-window"),
        Slot::FullScreen => Some("capture-fullscreen"),
        Slot::LastRegion => Some("capture-last-region"),
        Slot::RecordRegion => Some("record-region"),
        Slot::RecordWindow => Some("record-window"),
        Slot::RecordFullScreen => Some("record-fullscreen"),
        Slot::PrintScreen => None,
    }
}

fn slot_for(id: &str) -> Option<Slot> {
    Slot::ALL.into_iter().find(|s| shortcut_id(*s) == Some(id))
}

/// A key in the portal's trigger syntax (the XDG shortcuts spec:
/// `CTRL+SHIFT+4`, modifiers then an XKB key name), or `None` for keys
/// without an obvious name there.
pub fn portal_trigger(key: &HotKey) -> Option<String> {
    let mut parts: Vec<String> = [
        (Modifiers::CONTROL, "CTRL"),
        (Modifiers::ALT, "ALT"),
        (Modifiers::SHIFT, "SHIFT"),
        (Modifiers::META, "LOGO"),
    ]
    .into_iter()
    .filter(|(m, _)| key.mods.intersects(*m))
    .map(|(_, name)| name.to_owned())
    .collect();
    let name = key.key.to_string();
    let keysym = if let Some(digit) = name.strip_prefix("Digit") {
        digit.to_owned()
    } else if let Some(letter) = name.strip_prefix("Key") {
        letter.to_ascii_lowercase()
    } else if name.len() > 1
        && name.starts_with('F')
        && name[1..].chars().all(|c| c.is_ascii_digit())
    {
        name
    } else {
        let named = match key.key {
            Code::PrintScreen => "Print",
            Code::Pause => "Pause",
            Code::ScrollLock => "Scroll_Lock",
            Code::Space => "space",
            Code::Minus => "minus",
            Code::Equal => "equal",
            Code::Insert => "Insert",
            Code::Delete => "Delete",
            Code::Home => "Home",
            Code::End => "End",
            Code::PageUp => "Page_Up",
            Code::PageDown => "Page_Down",
            Code::ArrowUp => "Up",
            Code::ArrowDown => "Down",
            Code::ArrowLeft => "Left",
            Code::ArrowRight => "Right",
            _ => return None,
        };
        named.to_owned()
    };
    parts.push(keysym);
    Some(parts.join("+"))
}

#[cfg(target_os = "linux")]
mod imp {
    use std::sync::{Arc, Mutex, PoisonError};

    use ashpd::desktop::global_shortcuts::{
        BindShortcutsOptions, GlobalShortcuts, NewShortcut, Shortcut,
    };
    use ashpd::desktop::{CreateSessionOptions, ResponseError};
    use futures_util::StreamExt as _;
    use global_hotkey::hotkey::HotKey;

    use super::{State, portal_trigger, shortcut_id, slot_for};
    use crate::events::{Event, EventSender, Request};
    use crate::hotkeys::Slot;

    pub(super) fn spawn(
        shortcuts: Vec<(Slot, Option<HotKey>)>,
        sender: EventSender,
        state: Arc<Mutex<State>>,
    ) {
        let set = {
            let sender = sender.clone();
            move |new: State| {
                *state.lock().unwrap_or_else(PoisonError::into_inner) = new;
                sender.send(Event::ShortcutsChanged);
            }
        };
        let spawned = std::thread::Builder::new()
            .name("global-shortcuts".into())
            .spawn(move || pollster::block_on(run(&shortcuts, &sender, &set)));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "could not start the global shortcuts thread");
        }
    }

    async fn run(shortcuts: &[(Slot, Option<HotKey>)], sender: &EventSender, set: &impl Fn(State)) {
        let portal = match GlobalShortcuts::new().await {
            Ok(portal) => portal,
            Err(e) => {
                tracing::info!(error = %e, "no GlobalShortcuts portal");
                set(State::Unavailable(e.to_string()));
                return;
            }
        };
        if let Err(e) = serve(&portal, shortcuts, sender, set).await {
            let state = match e {
                ashpd::Error::Response(ResponseError::Cancelled) => State::Failed(
                    "The shortcuts were declined in the desktop's dialog. Restart PixelPouch \
                     to be asked again."
                        .to_owned(),
                ),
                ashpd::Error::Response(_) => {
                    State::Failed(format!("The desktop did not register the shortcuts: {e}"))
                }
                // A D-Bus failure: the portal is missing or can't do this.
                e => State::Unavailable(e.to_string()),
            };
            tracing::warn!(?state, "global shortcuts portal");
            set(state);
        }
    }

    /// Registers the shortcuts and forwards activations until the portal
    /// goes away. Errors only come before the shortcuts are bound.
    async fn serve(
        portal: &GlobalShortcuts,
        shortcuts: &[(Slot, Option<HotKey>)],
        sender: &EventSender,
        set: &impl Fn(State),
    ) -> ashpd::Result<()> {
        let session = portal
            .create_session(CreateSessionOptions::default())
            .await?;
        // Subscribe before binding so no early activation is lost.
        let activated = portal.receive_activated().await?.map(Signal::Activated);
        let changed = portal
            .receive_shortcuts_changed()
            .await?
            .map(|c| Signal::Changed(c.shortcuts().to_vec()));
        let new: Vec<NewShortcut> = shortcuts
            .iter()
            .filter_map(|(slot, key)| {
                let id = shortcut_id(*slot)?;
                let trigger = key.as_ref().and_then(portal_trigger);
                Some(NewShortcut::new(id, slot.label()).preferred_trigger(trigger.as_deref()))
            })
            .collect();
        let bound = portal
            .bind_shortcuts(&session, &new, None, BindShortcutsOptions::default())
            .await?
            .response()?;
        tracing::info!(shortcuts = ?bound.shortcuts(), "global shortcuts registered with the desktop");
        set(State::Bound(assigned(bound.shortcuts())));

        // The signal streams end only when the connection does.
        let mut signals = futures_util::stream::select(activated, changed);
        while let Some(signal) = signals.next().await {
            match signal {
                Signal::Activated(a) => {
                    if let Some(slot) = slot_for(a.shortcut_id()) {
                        tracing::debug!(?slot, "global shortcut activated");
                        sender.send(Event::Request(Request::Capture(slot.capture_kind())));
                    }
                }
                Signal::Changed(shortcuts) => {
                    tracing::info!(?shortcuts, "desktop changed the global shortcuts");
                    set(State::Bound(assigned(&shortcuts)));
                }
            }
        }
        // Keep the session open for as long as the signals flow.
        drop(session);
        Ok(())
    }

    enum Signal {
        Activated(ashpd::desktop::global_shortcuts::Activated),
        Changed(Vec<Shortcut>),
    }

    fn assigned(shortcuts: &[Shortcut]) -> Vec<(Slot, String)> {
        shortcuts
            .iter()
            .filter_map(|s| Some((slot_for(s.id())?, s.trigger_description().to_owned())))
            .collect()
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::sync::{Arc, Mutex, PoisonError};

    use global_hotkey::hotkey::HotKey;

    use super::State;
    use crate::events::{Event, EventSender};
    use crate::hotkeys::Slot;

    #[allow(clippy::needless_pass_by_value)] // matches the Linux signature
    pub(super) fn spawn(
        _shortcuts: Vec<(Slot, Option<HotKey>)>,
        sender: EventSender,
        state: Arc<Mutex<State>>,
    ) {
        *state.lock().unwrap_or_else(PoisonError::into_inner) =
            State::Unavailable("only on Linux".to_owned());
        sender.send(Event::ShortcutsChanged);
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use super::*;

    fn trigger(text: &str) -> Option<String> {
        portal_trigger(&HotKey::from_str(text).expect("hotkey"))
    }

    #[test]
    fn triggers_use_the_shortcuts_spec_names() {
        assert_eq!(trigger("Ctrl+Shift+4").as_deref(), Some("CTRL+SHIFT+4"));
        assert_eq!(trigger("Alt+KeyS").as_deref(), Some("ALT+s"));
        assert_eq!(trigger("Super+F9").as_deref(), Some("LOGO+F9"));
        assert_eq!(trigger("PrintScreen").as_deref(), Some("Print"));
        assert_eq!(trigger("Ctrl+Alt+ArrowUp").as_deref(), Some("CTRL+ALT+Up"));
    }

    #[test]
    fn unnamed_keys_have_no_trigger() {
        assert_eq!(trigger("Ctrl+Backquote"), None);
    }

    #[test]
    fn ids_round_trip() {
        for slot in [
            Slot::Region,
            Slot::Window,
            Slot::FullScreen,
            Slot::LastRegion,
        ] {
            assert_eq!(slot_for(shortcut_id(slot).expect("id")), Some(slot));
        }
        assert_eq!(shortcut_id(Slot::PrintScreen), None);
        assert_eq!(slot_for("something-else"), None);
    }
}
