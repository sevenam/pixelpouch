//! Handing out a picture on Linux, where the program that put something on
//! the clipboard has to stay around for as long as it is there.

use image::RgbaImage;
use wl_clipboard_rs::copy::{MimeType, Options, Source};
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{self, ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xproto::ConnectionExt as _;

use crate::Clipboard;

/// Puts `image` on the clipboard, runs `ready`, and returns once something
/// else is copied. An error means that it didn't get there.
pub fn hold(image: RgbaImage, ready: impl FnOnce()) -> Result<(), String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let png = pixelpouch_library::png::encode_fast(&image).map_err(|e| e.to_string())?;
        let mut options = Options::new();
        options.foreground(true);
        let png = Source::Bytes(png.into());
        match options.prepare_copy(png, MimeType::Specific("image/png".to_owned())) {
            Ok(copy) => {
                drop(image);
                ready();
                if let Err(e) = copy.serve() {
                    tracing::debug!(error = %e, "stopped handing out the picture");
                }
                return Ok(());
            }
            // GNOME has no way to do this without a window, but it shares
            // the X11 clipboard.
            Err(e) => tracing::debug!(error = %e, "using the X11 clipboard"),
        }
    }
    hold_x11(image, ready)
}

fn hold_x11(image: RgbaImage, ready: impl FnOnce()) -> Result<(), String> {
    let watch = Watch::new().map_err(|e| format!("can't watch the clipboard ({e})"))?;
    let mut clipboard = Clipboard::default();
    clipboard.copy_image(&image)?;
    drop(image);
    ready();
    if let Err(e) = watch.until_replaced() {
        tracing::debug!(error = %e, "the X server is gone");
    }
    Ok(())
}

type XResult<T> = Result<T, Box<dyn std::error::Error>>;

/// Sees the X11 clipboard change hands.
struct Watch(x11rb::rust_connection::RustConnection);

impl Watch {
    /// Sees changes from here on.
    fn new() -> XResult<Self> {
        let (connection, screen) = x11rb::connect(None)?;
        connection
            .extension_information(xfixes::X11_EXTENSION_NAME)?
            .ok_or("no XFIXES extension")?;
        connection.xfixes_query_version(5, 0)?.reply()?;
        let selection = connection.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        let root = connection.setup().roots[screen].root;
        connection
            .xfixes_select_selection_input(
                root,
                selection,
                SelectionEventMask::SET_SELECTION_OWNER
                    | SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | SelectionEventMask::SELECTION_CLIENT_CLOSE,
            )?
            .check()?;
        Ok(Self(connection))
    }

    /// Waits until someone has the clipboard after the first who did, which
    /// is this program.
    fn until_replaced(&self) -> XResult<()> {
        let mut seen = false;
        loop {
            if let Event::XfixesSelectionNotify(_) = self.0.wait_for_event()?
                && std::mem::replace(&mut seen, true)
            {
                return Ok(());
            }
        }
    }
}
