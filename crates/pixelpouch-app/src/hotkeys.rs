//! Global hotkeys: parsing the bindings from settings, spotting conflicts,
//! and registering them with the OS.
//!
//! On Wayland the shortcuts go to the desktop through the `GlobalShortcuts`
//! portal ([`crate::portal_shortcuts`]); where it is missing, X11 key grabs
//! (which only see keys while an Xwayland app has focus) are the fallback.

use std::str::FromStr as _;

use global_hotkey::GlobalHotKeyManager;
use global_hotkey::hotkey::{Code, HotKey};
use pixelpouch_capture::DisplayServer;
use pixelpouch_core::settings::Hotkeys;

use crate::app::CaptureKind;
use crate::events::EventSender;
use crate::portal_shortcuts::{self, PortalShortcuts};

/// One configurable binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Region,
    Window,
    FullScreen,
    LastRegion,
    /// These also stop a recording.
    RecordRegion,
    RecordWindow,
    RecordFullScreen,
    /// The Print Screen key on Windows, for a region capture.
    PrintScreen,
}

impl Slot {
    pub const ALL: [Self; 8] = [
        Self::Region,
        Self::Window,
        Self::FullScreen,
        Self::LastRegion,
        Self::RecordRegion,
        Self::RecordWindow,
        Self::RecordFullScreen,
        Self::PrintScreen,
    ];

    /// Whether this system can do what it is for.
    pub fn is_supported(self) -> bool {
        match self {
            Self::PrintScreen => cfg!(windows),
            _ => pixelpouch_record::is_supported() || !self.capture_kind().records(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Region => "Capture region",
            Self::Window => "Capture window",
            Self::FullScreen => "Capture full screen",
            Self::LastRegion => "Capture last region",
            Self::RecordRegion => "Record region",
            Self::RecordWindow => "Record window",
            Self::RecordFullScreen => "Record full screen",
            Self::PrintScreen => "Print Screen",
        }
    }

    pub fn capture_kind(self) -> CaptureKind {
        match self {
            Self::Region | Self::PrintScreen => CaptureKind::Region,
            Self::Window => CaptureKind::Window,
            Self::FullScreen => CaptureKind::FullScreen,
            Self::LastRegion => CaptureKind::LastRegion,
            Self::RecordRegion => CaptureKind::RecordRegion,
            Self::RecordWindow => CaptureKind::RecordWindow,
            Self::RecordFullScreen => CaptureKind::RecordFullScreen,
        }
    }

    pub(crate) fn index(self) -> usize {
        self as usize
    }

    /// The accelerator text for this slot; empty when unbound.
    fn binding(self, keys: &Hotkeys) -> &str {
        if !self.is_supported() {
            return "";
        }
        match self {
            Self::Region => &keys.capture_region,
            Self::Window => &keys.capture_window,
            Self::FullScreen => &keys.capture_fullscreen,
            Self::LastRegion => &keys.capture_last_region,
            Self::RecordRegion => &keys.record_region,
            Self::RecordWindow => &keys.record_window,
            Self::RecordFullScreen => &keys.record_fullscreen,
            Self::PrintScreen if keys.print_screen => "PrintScreen",
            Self::PrintScreen => "",
        }
    }
}

/// How a binding fared.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Unbound,
    Active,
    /// The text is not a shortcut.
    Invalid(String),
    /// The same shortcut as an earlier slot.
    Duplicate(Slot),
    /// The OS refused it, usually because another app holds it.
    Refused(String),
    /// Waiting for the desktop to register it (Wayland).
    Pending,
    /// The desktop has it bound to this trigger (Wayland).
    Desktop(String),
}

impl Status {
    /// A message for the settings screen, `None` when all is well.
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::Unbound | Self::Active | Self::Pending | Self::Desktop(_) => None,
            Self::Invalid(e) => Some(format!("Not a valid shortcut: {e}")),
            Self::Duplicate(other) => Some(format!("Already used for “{}”", other.label())),
            Self::Refused(e) => Some(e.clone()),
        }
    }
}

/// Parses every slot's binding. Duplicates of an earlier slot are reported
/// rather than registered twice.
pub fn plan(keys: &Hotkeys) -> [(Slot, Result<HotKey, Status>); 8] {
    let mut parsed: Vec<(Slot, HotKey)> = Vec::new();
    Slot::ALL.map(|slot| {
        let text = slot.binding(keys).trim();
        if text.is_empty() {
            return (slot, Err(Status::Unbound));
        }
        let result = match parse(text) {
            Err(e) => Err(Status::Invalid(e)),
            Ok(key) => {
                if let Some((earlier, _)) = parsed.iter().find(|(_, k)| *k == key) {
                    Err(Status::Duplicate(*earlier))
                } else {
                    parsed.push((slot, key));
                    Ok(key)
                }
            }
        };
        (slot, result)
    })
}

/// Parses an accelerator such as `Ctrl+Shift+4`, case-insensitively and
/// with spaces around the `+` allowed.
fn parse(text: &str) -> Result<HotKey, String> {
    let normalised: Vec<&str> = text.split('+').map(str::trim).collect();
    let key = HotKey::from_str(&normalised.join("+")).map_err(|e| e.to_string())?;
    if key.mods.is_empty() && !allowed_alone(key.key) {
        return Err("add a modifier such as Ctrl or Alt".to_owned());
    }
    Ok(key)
}

/// Keys that are fine to grab without a modifier, because nobody types them.
fn allowed_alone(code: Code) -> bool {
    use Code::{
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
        F21, F22, F23, F24, Pause, PrintScreen, ScrollLock,
    };
    matches!(
        code,
        PrintScreen
            | Pause
            | ScrollLock
            | F1
            | F2
            | F3
            | F4
            | F5
            | F6
            | F7
            | F8
            | F9
            | F10
            | F11
            | F12
            | F13
            | F14
            | F15
            | F16
            | F17
            | F18
            | F19
            | F20
            | F21
            | F22
            | F23
            | F24
    )
}

/// The registered hotkeys.
pub struct HotkeyService {
    manager: Option<GlobalHotKeyManager>,
    /// Set while the desktop portal handles the shortcuts (Wayland).
    portal: Option<PortalShortcuts>,
    /// Why hotkeys can't work at all, or how they work, for the settings
    /// screen.
    note: Option<Note>,
    registered: Vec<(Slot, HotKey)>,
    applied: Option<Hotkeys>,
    status: [Status; 8],
}

/// A remark about hotkeys as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// Something limits them; shown as a warning.
    Warning(String),
    /// How they work here.
    Info(String),
}

impl std::fmt::Debug for HotkeyService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HotkeyService")
            .field("portal", &self.portal)
            .field("note", &self.note)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

const DESKTOP_NOTE: &str = "Your desktop handles these shortcuts. PixelPouch suggested the keys \
     below when it first registered them; to change them, use your desktop's keyboard shortcut \
     settings.";

impl HotkeyService {
    /// Connects to the OS, or on Wayland starts registering `keys` with the
    /// desktop portal. Must run on the main thread (macOS, Windows).
    pub fn new(keys: &Hotkeys, sender: &EventSender) -> Self {
        let mut service = Self::unconnected();
        if DisplayServer::current().is_wayland() {
            let shortcuts = plan(keys)
                .into_iter()
                .filter(|(slot, _)| *slot != Slot::PrintScreen)
                .filter_map(|(slot, planned)| match planned {
                    Ok(key) => Some((slot, Some(key))),
                    // Still registered, so it can be bound in the desktop's
                    // settings; only a slot the user emptied is left out.
                    Err(Status::Unbound) if !offered_unbound(slot) => None,
                    Err(_) => Some((slot, None)),
                })
                .collect();
            service.portal = Some(PortalShortcuts::start(shortcuts, sender.clone()));
            service.applied = Some(keys.clone());
            service.refresh();
        } else {
            service.connect_grabs();
        }
        service
    }

    /// Without a connection to the OS, so no hotkey does anything.
    pub fn unconnected() -> Self {
        Self {
            manager: None,
            portal: None,
            note: None,
            registered: Vec::new(),
            applied: None,
            status: Default::default(),
        }
    }

    fn connect_grabs(&mut self) {
        match GlobalHotKeyManager::new() {
            Ok(m) => {
                self.manager = Some(m);
                self.note = wayland_note().map(Note::Warning);
            }
            Err(e) => {
                tracing::warn!(error = %e, "global hotkeys are unavailable");
                self.note = Some(Note::Warning(format!(
                    "Global hotkeys are unavailable: {e}"
                )));
            }
        }
    }

    /// Picks up what the desktop portal reported. Call on
    /// [`crate::events::Event::ShortcutsChanged`].
    pub fn refresh(&mut self) {
        let Some(portal) = &self.portal else {
            return;
        };
        let keys = self.applied.clone().unwrap_or_default();
        let state = portal.state();
        if let portal_shortcuts::State::Unavailable(reason) = &state {
            tracing::info!(%reason, "falling back to X11 key grabs");
            self.portal = None;
            self.applied = None;
            self.connect_grabs();
            self.apply(&keys);
            return;
        }
        self.note = Some(Note::Info(DESKTOP_NOTE.to_owned()));
        for slot in Slot::ALL {
            let suggested = !slot.binding(&keys).trim().is_empty();
            let wanted = match slot {
                Slot::PrintScreen => false,
                // Registered without a key; see `new`.
                _ if offered_unbound(slot) => true,
                _ => suggested,
            };
            self.status[slot.index()] = match &state {
                _ if !wanted => Status::Unbound,
                portal_shortcuts::State::Connecting => Status::Pending,
                portal_shortcuts::State::Bound(bound) => {
                    match bound.iter().find(|(s, _)| *s == slot) {
                        Some((_, trigger)) if !trigger.is_empty() => {
                            Status::Desktop(trigger.clone())
                        }
                        _ if !suggested => Status::Unbound,
                        _ => Status::Refused(
                            "No key assigned; set one in your desktop's keyboard settings"
                                .to_owned(),
                        ),
                    }
                }
                portal_shortcuts::State::Failed(e) | portal_shortcuts::State::Unavailable(e) => {
                    Status::Refused(e.clone())
                }
            };
        }
    }

    /// Whether the desktop owns the bindings, so editing them here does
    /// nothing.
    pub fn managed_by_desktop(&self) -> bool {
        self.portal.is_some()
    }

    /// Registers `keys`, replacing what was registered before. Does nothing
    /// when they haven't changed, or while the desktop portal handles them.
    pub fn apply(&mut self, keys: &Hotkeys) {
        if self.applied.as_ref() == Some(keys) || self.portal.is_some() {
            return;
        }
        self.applied = Some(keys.clone());
        let Some(manager) = &self.manager else {
            return;
        };
        for (slot, key) in self.registered.drain(..) {
            if let Err(e) = manager.unregister(key) {
                tracing::warn!(slot = ?slot, error = %e, "could not release hotkey");
            }
        }
        for (slot, planned) in plan(keys) {
            let status = match planned {
                Err(status) => status,
                Ok(key) => match manager.register(key) {
                    Ok(()) => {
                        self.registered.push((slot, key));
                        Status::Active
                    }
                    Err(global_hotkey::Error::AlreadyRegistered(_)) => {
                        Status::Refused("In use by another application".to_owned())
                    }
                    Err(e) => Status::Refused(format!("Could not register: {e}")),
                },
            };
            if let Some(problem) = status.problem() {
                tracing::warn!(slot = ?slot, binding = slot.binding(keys), problem, "hotkey not active");
            } else if status == Status::Active {
                tracing::info!(slot = ?slot, binding = slot.binding(keys), "hotkey registered");
            }
            self.status[slot.index()] = status;
        }
    }

    /// The capture a pressed hotkey stands for.
    pub fn capture_for(&self, id: u32) -> Option<CaptureKind> {
        self.registered
            .iter()
            .find(|(_, key)| key.id() == id)
            .map(|(slot, _)| slot.capture_kind())
    }

    pub fn status(&self, slot: Slot) -> &Status {
        &self.status[slot.index()]
    }

    /// A remark about hotkeys as a whole, if any.
    pub fn note(&self) -> Option<&Note> {
        self.note.as_ref()
    }

    /// Whether any binding needs the user's attention.
    pub fn has_problems(&self) -> bool {
        self.status.iter().any(|s| s.problem().is_some())
    }
}

/// Whether the desktop's settings list it also if there is no key for it yet.
fn offered_unbound(slot: Slot) -> bool {
    slot.is_supported() && (slot == Slot::LastRegion || slot.capture_kind().records())
}

/// X11 key grabs don't reach Wayland apps; say how to bind a shortcut there.
fn wayland_note() -> Option<String> {
    DisplayServer::current().is_wayland().then(|| {
        "Your desktop has no global shortcuts portal, so these hotkeys only work while an X11 \
         app has focus. To capture from anywhere, add a keyboard shortcut in your desktop \
         settings that runs `pixelpouch --capture-region` (or `--capture-window`, \
         `--capture-fullscreen`, `--capture-last-region`)."
            .to_owned()
    })
}

#[cfg(test)]
mod tests {
    use global_hotkey::hotkey::Modifiers;

    use super::*;

    fn keys(region: &str, window: &str, fullscreen: &str) -> Hotkeys {
        Hotkeys {
            capture_region: region.to_owned(),
            capture_window: window.to_owned(),
            capture_fullscreen: fullscreen.to_owned(),
            capture_last_region: String::new(),
            print_screen: false,
            ..Hotkeys::default()
        }
    }

    #[test]
    fn defaults_parse_and_do_not_clash() {
        for (slot, result) in plan(&Hotkeys::default()) {
            if matches!(slot, Slot::LastRegion | Slot::PrintScreen) || slot.capture_kind().records()
            {
                assert_eq!(result, Err(Status::Unbound));
            } else {
                assert!(result.is_ok(), "{slot:?}: {result:?}");
            }
        }
    }

    #[test]
    fn accepts_loose_spelling() {
        let key = parse("ctrl + shift + 4").expect("parse");
        assert_eq!(
            key,
            HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Digit4)
        );
    }

    #[test]
    fn empty_bindings_are_unbound() {
        let [region, window, ..] = plan(&keys("", "  ", "Ctrl+Shift+3"));
        assert_eq!(region.1, Err(Status::Unbound));
        assert_eq!(window.1, Err(Status::Unbound));
    }

    #[test]
    fn invalid_bindings_are_reported() {
        let [region, window, fullscreen, ..] = plan(&keys("Ctrl+Shift+", "Hyper+Q", "A"));
        assert!(matches!(region.1, Err(Status::Invalid(_))));
        assert!(matches!(window.1, Err(Status::Invalid(_))));
        // A bare letter would swallow typing everywhere.
        assert!(matches!(fullscreen.1, Err(Status::Invalid(_))));
    }

    #[test]
    fn bare_function_keys_are_allowed() {
        let [region, ..] = plan(&keys("F9", "", ""));
        assert!(region.1.is_ok());
    }

    #[test]
    fn duplicates_point_at_the_first_use() {
        let [region, window, fullscreen, ..] =
            plan(&keys("Ctrl+Shift+4", "ctrl+shift+4", "Shift+Ctrl+4"));
        assert!(region.1.is_ok());
        assert_eq!(window.1, Err(Status::Duplicate(Slot::Region)));
        assert_eq!(fullscreen.1, Err(Status::Duplicate(Slot::Region)));
    }

    #[test]
    fn print_screen_is_windows_only() {
        let keys = Hotkeys {
            print_screen: true,
            ..Hotkeys::default()
        };
        let [.., (_, print_screen)] = plan(&keys);
        if cfg!(windows) {
            assert_eq!(print_screen, Ok(HotKey::new(None, Code::PrintScreen)));
        } else {
            assert_eq!(print_screen, Err(Status::Unbound));
        }
    }

    #[test]
    fn the_last_region_can_be_bound() {
        let mut keys = Hotkeys {
            capture_last_region: "Ctrl+Shift+6".to_owned(),
            ..Hotkeys::default()
        };
        let (slot, planned) = plan(&keys)[Slot::LastRegion.index()].clone();
        assert_eq!(slot.capture_kind(), CaptureKind::LastRegion);
        assert!(planned.is_ok());
        keys.capture_last_region = keys.capture_region.clone();
        let (_, planned) = plan(&keys)[Slot::LastRegion.index()].clone();
        assert_eq!(planned, Err(Status::Duplicate(Slot::Region)));
    }

    #[test]
    fn recording_can_be_bound_where_it_is_possible() {
        let keys = Hotkeys {
            record_region: "Ctrl+Shift+7".to_owned(),
            ..Hotkeys::default()
        };
        let (_, planned) = plan(&keys)[Slot::RecordRegion.index()].clone();
        assert_eq!(planned.is_ok(), pixelpouch_record::is_supported());
    }

    #[test]
    fn slots_are_in_the_order_of_their_index() {
        for (i, slot) in Slot::ALL.into_iter().enumerate() {
            assert_eq!(slot.index(), i);
        }
    }

    #[test]
    fn print_screen_maps_to_region_capture() {
        assert_eq!(Slot::PrintScreen.capture_kind(), CaptureKind::Region);
    }
}
