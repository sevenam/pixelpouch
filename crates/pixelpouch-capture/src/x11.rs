//! X11 window frames, and capturing covered windows.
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
use std::time::Duration;

use image::RgbaImage;
use x11rb::connection::Connection as _;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, ImageFormat, ImageOrder};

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

/// How long apps get to draw the covered parts of their window again.
const REPAINT_TIME: Duration = Duration::from_millis(300);

/// Captures `window` with its frame, without what covers it.
///
/// X only keeps the covered part of a window when a compositor has it drawn
/// off screen. Without one, this does so for a moment, and the app draws the
/// missing part.
pub(crate) fn capture_window(window: &WindowInfo) -> pixelpouch_core::Result<RgbaImage> {
    try_capture_window(window)
        .map_err(|e| pixelpouch_core::Error::Capture(format!("could not read the window: {e}")))
}

fn try_capture_window(window: &WindowInfo) -> Result<RgbaImage, Box<dyn Error>> {
    let (conn, screen) = x11rb::connect(None)?;
    // The window manager puts the window into one with the frame.
    let mut frame = window.id.0;
    loop {
        let tree = conn.query_tree(frame)?.reply()?;
        if tree.parent == tree.root || tree.parent == x11rb::NONE {
            break;
        }
        frame = tree.parent;
    }

    conn.composite_query_version(0, 4)?.reply()?;
    let compositor = format!("_NET_WM_CM_S{screen}");
    let compositor = conn.intern_atom(false, compositor.as_bytes())?.reply()?;
    let owner = conn.get_selection_owner(compositor.atom)?.reply()?.owner;
    // Ends with the connection.
    conn.composite_redirect_window(frame, Redirect::AUTOMATIC)?
        .check()?;
    if owner == x11rb::NONE {
        std::thread::sleep(REPAINT_TIME);
    }

    let geometry = conn.get_geometry(frame)?.reply()?;
    // The picture includes the border, which starts at the window's position.
    let whole = Rect::new(
        geometry.x.into(),
        geometry.y.into(),
        u32::from(geometry.width) + 2 * u32::from(geometry.border_width),
        u32::from(geometry.height) + 2 * u32::from(geometry.border_width),
    );
    tracing::debug!(?whole, wanted = ?window.bounds, "window drawn off screen");
    let part = window
        .bounds
        .intersection(&whole)
        .ok_or("it moved")?
        .relative_to(whole.origin());
    let pixmap = conn.generate_id()?;
    conn.composite_name_window_pixmap(frame, pixmap)?.check()?;
    let (width, height) = (u16::try_from(part.width)?, u16::try_from(part.height)?);
    let image = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            pixmap,
            i16::try_from(part.x)?,
            i16::try_from(part.y)?,
            width,
            height,
            u32::MAX,
        )?
        .reply()?;
    if !matches!(image.depth, 24 | 32) {
        return Err(format!("its colour depth is {}", image.depth).into());
    }
    let big_endian = conn.setup().image_byte_order == ImageOrder::MSB_FIRST;
    let pixels = to_rgba(&image.data, big_endian, image.depth == 32);
    RgbaImage::from_raw(width.into(), height.into(), pixels)
        .ok_or_else(|| "its picture is incomplete".into())
}

/// Pixels of 32 bits, 0xAARRGGBB, with the colours multiplied by the alpha
/// if it `has_alpha`.
fn to_rgba(data: &[u8], big_endian: bool, has_alpha: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for px in data.as_chunks::<4>().0 {
        let value = if big_endian {
            u32::from_be_bytes(*px)
        } else {
            u32::from_le_bytes(*px)
        };
        let [a, r, g, b] = value.to_be_bytes();
        let a = if has_alpha { a } else { 255 };
        let full = |c: u8| match a {
            0 => 0,
            a => u8::try_from(u32::from(c) * 255 / u32::from(a)).unwrap_or(255),
        };
        out.extend([full(r), full(g), full(b), a]);
    }
    out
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
    fn pixels_become_rgba() {
        let px = 0x8040_2010_u32;
        assert_eq!(to_rgba(&px.to_le_bytes(), false, false), [64, 32, 16, 255]);
        assert_eq!(to_rgba(&px.to_be_bytes(), true, true), [127, 63, 31, 128]);
        assert_eq!(to_rgba(&[0; 4], false, true), [0; 4]);
    }

    #[test]
    fn bogus_extents_are_ignored() {
        let client = Rect::new(0, 0, 10, 10);
        assert_eq!(frame_bounds(client, [0; 4], [20, 20, 0, 0]), client);
        assert_eq!(extents(&[1, 2]), [0; 4]);
    }
}
