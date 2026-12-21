//! Which display server the app runs under.
//!
//! Wayland does not let applications read the screen or look at other
//! windows, so captures there go through the desktop portal
//! ([`crate::portal`]) instead of the [`crate::CaptureBackend`].

/// The kind of desktop session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayServer {
    /// A Wayland session (also when X11 apps run in it through Xwayland).
    Wayland,
    /// A plain X11 session.
    X11,
    /// Windows or macOS.
    Native,
}

impl DisplayServer {
    /// The session this process runs in, read from the environment.
    #[must_use]
    pub fn current() -> Self {
        if !cfg!(target_os = "linux") {
            return Self::Native;
        }
        let var = |name| std::env::var(name).ok();
        detect(
            var("XDG_SESSION_TYPE").as_deref(),
            var("WAYLAND_DISPLAY").as_deref(),
        )
    }

    #[must_use]
    pub const fn is_wayland(self) -> bool {
        matches!(self, Self::Wayland)
    }
}

/// `XDG_SESSION_TYPE` is set by the login manager; `WAYLAND_DISPLAY` covers
/// compositors started without one (e.g. from a TTY). Either means
/// Wayland, even if `DISPLAY` is also set for Xwayland.
fn detect(session_type: Option<&str>, wayland_display: Option<&str>) -> DisplayServer {
    let wayland = session_type.is_some_and(|t| t.eq_ignore_ascii_case("wayland"))
        || wayland_display.is_some_and(|d| !d.is_empty());
    if wayland {
        DisplayServer::Wayland
    } else {
        DisplayServer::X11
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_type_or_socket_means_wayland() {
        assert_eq!(detect(Some("wayland"), None), DisplayServer::Wayland);
        assert_eq!(detect(Some("Wayland"), Some("")), DisplayServer::Wayland);
        assert_eq!(detect(None, Some("wayland-0")), DisplayServer::Wayland);
        assert_eq!(
            detect(Some("tty"), Some("wayland-1")),
            DisplayServer::Wayland
        );
    }

    #[test]
    fn everything_else_is_x11() {
        assert_eq!(detect(Some("x11"), None), DisplayServer::X11);
        assert_eq!(detect(None, None), DisplayServer::X11);
        assert_eq!(detect(Some("x11"), Some("")), DisplayServer::X11);
    }
}
