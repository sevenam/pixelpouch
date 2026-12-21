//! Global hotkeys: parsing the bindings from settings, spotting conflicts,
//! and registering them with the OS.

use std::str::FromStr as _;

use global_hotkey::GlobalHotKeyManager;
use global_hotkey::hotkey::{Code, HotKey};
use pixelpouch_core::settings::Hotkeys;

use crate::app::CaptureKind;

/// One configurable binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Region,
    Window,
    FullScreen,
    /// The Print Screen key on Windows, for a region capture.
    PrintScreen,
}

impl Slot {
    pub const ALL: [Self; 4] = [
        Self::Region,
        Self::Window,
        Self::FullScreen,
        Self::PrintScreen,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Region => "Capture region",
            Self::Window => "Capture window",
            Self::FullScreen => "Capture full screen",
            Self::PrintScreen => "Print Screen",
        }
    }

    pub fn capture_kind(self) -> CaptureKind {
        match self {
            Self::Region | Self::PrintScreen => CaptureKind::Region,
            Self::Window => CaptureKind::Window,
            Self::FullScreen => CaptureKind::FullScreen,
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    /// The accelerator text for this slot; empty when unbound.
    fn binding(self, keys: &Hotkeys) -> &str {
        match self {
            Self::Region => &keys.capture_region,
            Self::Window => &keys.capture_window,
            Self::FullScreen => &keys.capture_fullscreen,
            Self::PrintScreen if cfg!(windows) && keys.print_screen => "PrintScreen",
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
}

impl Status {
    /// A message for the settings screen, `None` when all is well.
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::Unbound | Self::Active => None,
            Self::Invalid(e) => Some(format!("Not a valid shortcut: {e}")),
            Self::Duplicate(other) => Some(format!("Already used for “{}”", other.label())),
            Self::Refused(e) => Some(e.clone()),
        }
    }
}

/// Parses every slot's binding. Duplicates of an earlier slot are reported
/// rather than registered twice.
pub fn plan(keys: &Hotkeys) -> [(Slot, Result<HotKey, Status>); 4] {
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
    /// Why hotkeys can't work at all, for the settings screen.
    unavailable: Option<String>,
    registered: Vec<(Slot, HotKey)>,
    applied: Option<Hotkeys>,
    status: [Status; 4],
}

impl std::fmt::Debug for HotkeyService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HotkeyService")
            .field("unavailable", &self.unavailable)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl HotkeyService {
    /// Connects to the OS. Must run on the main thread (macOS, Windows).
    pub fn new() -> Self {
        let (manager, unavailable) = match GlobalHotKeyManager::new() {
            Ok(m) => (Some(m), wayland_note()),
            Err(e) => {
                tracing::warn!(error = %e, "global hotkeys are unavailable");
                (None, Some(format!("Global hotkeys are unavailable: {e}")))
            }
        };
        Self {
            manager,
            unavailable,
            registered: Vec::new(),
            applied: None,
            status: Default::default(),
        }
    }

    /// Registers `keys`, replacing what was registered before. Does nothing
    /// when they haven't changed.
    pub fn apply(&mut self, keys: &Hotkeys) {
        if self.applied.as_ref() == Some(keys) {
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

    /// Why hotkeys may not work at all.
    pub fn unavailable(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// Whether any binding needs the user's attention.
    pub fn has_problems(&self) -> bool {
        self.status.iter().any(|s| s.problem().is_some())
    }
}

/// X11 key grabs don't reach Wayland apps; say how to bind a shortcut there.
fn wayland_note() -> Option<String> {
    let wayland = cfg!(target_os = "linux")
        && std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t.eq_ignore_ascii_case("wayland"));
    wayland.then(|| {
        "On Wayland these hotkeys only work while an X11 app has focus. To capture from \
         anywhere, add a keyboard shortcut in your desktop settings that runs \
         `pixelpouch --capture region` (or `window`, `fullscreen`)."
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
            print_screen: false,
        }
    }

    #[test]
    fn defaults_parse_and_do_not_clash() {
        for (slot, result) in plan(&Hotkeys::default()) {
            if slot == Slot::PrintScreen {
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
        let [region, window, fullscreen, _] = plan(&keys("Ctrl+Shift+", "Hyper+Q", "A"));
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
        let [region, window, fullscreen, _] =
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
    fn print_screen_maps_to_region_capture() {
        assert_eq!(Slot::PrintScreen.capture_kind(), CaptureKind::Region);
    }
}
