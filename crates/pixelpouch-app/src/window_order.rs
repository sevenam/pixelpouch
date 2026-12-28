//! Shows the main window again without bringing it to the front, which egui
//! can't: its command to show a window raises and focuses it too.
//!
//! What it takes differs per system. On Wayland apps have no say in this.

use eframe::CreationContext;

/// The main window, as the system knows it.
#[derive(Debug, Clone, Copy)]
pub struct MainWindowHandle {
    #[cfg(windows)]
    window: isize,
    #[cfg(target_os = "linux")]
    window: u32,
}

impl MainWindowHandle {
    #[cfg(any(windows, target_os = "linux"))]
    pub fn new(cc: &CreationContext<'_>) -> Option<Self> {
        use eframe::wgpu::rwh::{HasWindowHandle as _, RawWindowHandle};

        let window = match cc.window_handle().ok()?.as_raw() {
            #[cfg(windows)]
            RawWindowHandle::Win32(handle) => handle.hwnd.get(),
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok()?,
            #[cfg(target_os = "linux")]
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return None,
        };
        Some(Self { window })
    }

    #[cfg(target_os = "macos")]
    #[allow(clippy::unnecessary_wraps)] // as on the other systems
    pub fn new(_cc: &CreationContext<'_>) -> Option<Self> {
        Some(Self {})
    }
}

/// Windows keeps a hidden window's place among the others, so it only has to
/// be hidden and shown without winit, which would activate it.
#[cfg(windows)]
impl MainWindowHandle {
    /// Until [`Self::show_in_place`], winit takes the window for visible.
    pub fn hide_in_place(self) {
        pixelpouch_cloak::hide(self.window);
    }

    pub fn show_in_place(self) {
        pixelpouch_cloak::show_in_place(self.window);
    }
}

#[cfg(target_os = "macos")]
impl MainWindowHandle {
    /// Shows the window behind all others.
    #[allow(clippy::unused_self)] // as on the other systems
    pub fn show_at_back(self) {
        crate::macos::show_at_back(pixelpouch_core::APP_NAME);
    }
}

#[cfg(target_os = "linux")]
impl MainWindowHandle {
    /// Whether the window manager is to focus the window when it is shown.
    pub fn focus_when_shown(self, focus: bool) {
        if let Err(e) = self.try_focus_when_shown(focus) {
            tracing::debug!(error = %e, "could not tell whether to focus the window");
        }
    }

    fn try_focus_when_shown(self, focus: bool) -> Result<(), Box<dyn std::error::Error>> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
        use x11rb::wrapper::ConnectionExt as _;

        let (conn, _) = x11rb::connect(None)?;
        let user_time = conn.intern_atom(false, b"_NET_WM_USER_TIME")?.reply()?.atom;
        if focus {
            conn.delete_property(self.window, user_time)?.check()?;
        } else {
            // By convention 0 means that nobody asked for the window.
            conn.change_property32(
                PropMode::REPLACE,
                self.window,
                user_time,
                AtomEnum::CARDINAL,
                &[0],
            )?
            .check()?;
        }
        Ok(())
    }

    /// Puts the window behind all others.
    pub fn lower(self) {
        if let Err(e) = self.try_lower() {
            tracing::debug!(error = %e, "could not lower the window");
        }
    }

    fn try_lower(self) -> Result<(), Box<dyn std::error::Error>> {
        use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt as _, StackMode};

        let (conn, _) = x11rb::connect(None)?;
        let below = ConfigureWindowAux::new().stack_mode(StackMode::BELOW);
        conn.configure_window(self.window, &below)?.check()?;
        Ok(())
    }
}
