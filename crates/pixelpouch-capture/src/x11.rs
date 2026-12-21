//! X11 window frames.
//!
//! xcap reports the client area of an X11 window, which leaves out the
//! title bar and borders the window manager draws around it. The window
//! manager publishes their size in `_NET_FRAME_EXTENTS`. Client-side
//! decorated windows (GTK, some Electron apps) draw their own title bar
//! inside the client area, surrounded by a transparent shadow margin that
//! they publish in `_GTK_FRAME_EXTENTS`.
//!
//! xcap also misses titles that are only set as a plain `WM_NAME` string,
//! as xterm and other older X clients do.

use std::error::Error;

use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _};

use crate::geometry::{Rect, WindowInfo};

/// Replaces each window's client bounds with its visible frame, reads
/// whether it is maximized, and fills in missing titles. Leaves the windows alone if there is no X
/// server (e.g. on Wayland without Xwayland).
pub(crate) fn adjust_frames(windows: &mut [WindowInfo]) {
    if windows.is_empty() {
        return;
    }
    if let Err(e) = try_adjust_frames(windows) {
        tracing::debug!(error = %e, "could not read X11 window frames");
    }
}

/// Atoms looked up once per enumeration; 0 when the server does not know
/// one, in which case no window can have that property.
struct Atoms {
    net_frame_extents: Atom,
    gtk_frame_extents: Atom,
    net_wm_state: Atom,
    maximized_vert: Atom,
    maximized_horz: Atom,
    fullscreen: Atom,
}

fn try_adjust_frames(windows: &mut [WindowInfo]) -> Result<(), Box<dyn Error>> {
    let (conn, _) = x11rb::connect(None)?;
    let atom = |name: &str| -> Result<Atom, Box<dyn Error>> {
        Ok(conn.intern_atom(true, name.as_bytes())?.reply()?.atom)
    };
    let atoms = Atoms {
        net_frame_extents: atom("_NET_FRAME_EXTENTS")?,
        gtk_frame_extents: atom("_GTK_FRAME_EXTENTS")?,
        net_wm_state: atom("_NET_WM_STATE")?,
        maximized_vert: atom("_NET_WM_STATE_MAXIMIZED_VERT")?,
        maximized_horz: atom("_NET_WM_STATE_MAXIMIZED_HORZ")?,
        fullscreen: atom("_NET_WM_STATE_FULLSCREEN")?,
    };
    for w in windows {
        let read = |property: Atom, kind: AtomEnum, len: u32| -> Vec<u32> {
            if property == 0 {
                return Vec::new();
            }
            conn.get_property(false, w.id.0, property, kind, 0, len)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|reply| reply.value32().map(Iterator::collect))
                .unwrap_or_default()
        };
        let decorations = extents(&read(atoms.net_frame_extents, AtomEnum::CARDINAL, 4));
        let shadow = extents(&read(atoms.gtk_frame_extents, AtomEnum::CARDINAL, 4));
        w.bounds = frame_bounds(w.bounds, decorations, shadow);

        let state = read(atoms.net_wm_state, AtomEnum::ATOM, 64);
        let has = |a: Atom| a != 0 && state.contains(&a);
        w.is_maximized =
            has(atoms.fullscreen) || (has(atoms.maximized_vert) && has(atoms.maximized_horz));

        if w.title.is_empty() {
            let name = conn
                .get_property(false, w.id.0, AtomEnum::WM_NAME, AtomEnum::ANY, 0, 1024)
                .ok()
                .and_then(|cookie| cookie.reply().ok());
            if let Some(name) = name.filter(|r| r.format == 8) {
                w.title = decode_text(&name.value);
            }
        }
    }
    Ok(())
}

/// `STRING` properties are Latin-1, `UTF8_STRING` and in practice most
/// `COMPOUND_TEXT` ones are UTF-8 (or ASCII, where both agree).
fn decode_text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec())
        .unwrap_or_else(|_| bytes.iter().map(|&b| char::from(b)).collect())
}

/// Left, right, top and bottom, as the window-manager spec orders them.
type Extents = [u32; 4];

fn extents(values: &[u32]) -> Extents {
    match values {
        [l, r, t, b, ..] => [*l, *r, *t, *b],
        _ => [0; 4],
    }
}

/// The client area grown by the decorations and shrunk by the shadow.
fn frame_bounds(client: Rect, decorations: Extents, shadow: Extents) -> Rect {
    let grow = |e: Extents, sign: i64| {
        let [l, r, t, b] = e.map(|v| i64::from(v) * sign);
        (l, r, t, b)
    };
    let (dl, dr, dt, db) = grow(decorations, 1);
    let (sl, sr, st, sb) = grow(shadow, -1);
    let left = i64::from(client.x) - dl - sl;
    let top = i64::from(client.y) - dt - st;
    let right = client.right() + dr + sr;
    let bottom = client.bottom() + db + sb;
    if right <= left || bottom <= top {
        return client;
    }
    Rect::from_edges(left, top, right, bottom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decorations_grow_the_client_area() {
        let client = Rect::new(100, 50, 400, 300);
        assert_eq!(
            frame_bounds(client, [1, 1, 24, 1], [0; 4]),
            Rect::new(99, 26, 402, 325)
        );
    }

    #[test]
    fn client_side_shadows_are_removed() {
        let client = Rect::new(-40, 0, 880, 680);
        assert_eq!(
            frame_bounds(client, [0; 4], [40, 40, 30, 50]),
            Rect::new(0, 30, 800, 600)
        );
    }

    #[test]
    fn titles_decode_as_utf8_or_latin1() {
        assert_eq!(decode_text("Grüße".as_bytes()), "Grüße");
        assert_eq!(decode_text(b"Gr\xfc\xdfe"), "Grüße");
    }

    #[test]
    fn bogus_extents_are_ignored() {
        let client = Rect::new(0, 0, 10, 10);
        assert_eq!(frame_bounds(client, [0; 4], [20, 20, 0, 0]), client);
        assert_eq!(extents(&[1, 2]), [0; 4]);
    }
}
