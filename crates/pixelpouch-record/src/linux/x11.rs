//! The pictures on X11: reads the screen again and again, through memory
//! shared with the X server if it can.

use image::RgbaImage;
use memmap2::MmapMut;
use pixelpouch_capture::Rect;
use x11rb::connection::Connection as _;
use x11rb::protocol::screensaver::ConnectionExt as _;
use x11rb::protocol::shm::{ConnectionExt as _, Seg};
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder, Window};
use x11rb::rust_connection::RustConnection;

use super::failed;
use crate::painted::Screen;
use crate::picture::{Turn, copy_turned};
use crate::{Error, Result};

pub struct Desktop {
    connection: RustConnection,
    root: Window,
    area: Rect,
    /// Where the X server puts the pictures; `None` if it has to send them.
    shared: Option<(Seg, MmapMut)>,
    /// The last picture, as it came.
    last: Vec<u8>,
}

impl Desktop {
    /// Records the part of `area` that is on the desktop.
    pub fn new(area: Rect) -> Result<Self> {
        let what = "could not record the screen";
        let (connection, screen) = x11rb::connect(None).map_err(failed(what))?;
        let screen = &connection.setup().roots[screen];
        let root = screen.root;
        // What the pictures are like is the same everywhere but on very old
        // or odd screens.
        let format = connection
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == screen.root_depth);
        if !matches!(screen.root_depth, 24 | 32)
            || format.is_none_or(|f| f.bits_per_pixel != 32)
            || connection.setup().image_byte_order != ImageOrder::LSB_FIRST
        {
            let depth = screen.root_depth;
            return Err(Error::Recording(format!(
                "{what}: its colour depth is {depth}"
            )));
        }
        let desktop = Rect::new(
            0,
            0,
            screen.width_in_pixels.into(),
            screen.height_in_pixels.into(),
        );
        let area = area
            .intersection(&desktop)
            .ok_or(Error::RegionOutsideDesktop)?;
        // Undone when the connection ends.
        let awake = connection
            .screensaver_query_version(1, 1)
            .and_then(|_| connection.screensaver_suspend(1))
            .map(drop);
        if let Err(e) = awake {
            tracing::debug!(error = %e, "can't keep the screen on");
        }
        let shared = share(&connection, area.width * area.height * 4)
            .inspect_err(|e| tracing::info!(error = %e, "recording without shared memory"))
            .ok();
        Ok(Self {
            connection,
            root,
            area,
            shared,
            last: Vec::new(),
        })
    }

    pub fn area(&self) -> Rect {
        self.area
    }
}

/// Memory both can use, which goes with the connection.
fn share(
    connection: &RustConnection,
    size: u32,
) -> std::result::Result<(Seg, MmapMut), Box<dyn std::error::Error>> {
    connection.shm_query_version()?.reply()?;
    let segment = connection.generate_id()?;
    let made = connection
        .shm_create_segment(segment, size, false)?
        .reply()?;
    // SAFETY: only the X server writes to it, and only while it is asked for a
    // picture, when nothing here refers to it.
    let memory = unsafe { MmapMut::map_mut(&made.shm_fd) }?;
    if memory.len() < size as usize {
        return Err("there is too little of it".into());
    }
    Ok((segment, memory))
}

impl Screen for Desktop {
    fn update(&mut self, image: &mut RgbaImage) -> Result<bool> {
        let gone = "could not read the screen";
        let too_large = |_| Error::Recording(format!("{gone}: it is too large"));
        let Rect {
            x,
            y,
            width,
            height,
        } = self.area;
        let position = (
            i16::try_from(x).map_err(too_large)?,
            i16::try_from(y).map_err(too_large)?,
        );
        let size = (
            u16::try_from(width).map_err(too_large)?,
            u16::try_from(height).map_err(too_large)?,
        );
        let format = ImageFormat::Z_PIXMAP;
        let sent;
        let picture = if let Some((segment, memory)) = &self.shared {
            self.connection
                .shm_get_image(
                    self.root,
                    position.0,
                    position.1,
                    size.0,
                    size.1,
                    u32::MAX,
                    format.into(),
                    *segment,
                    0,
                )
                .map_err(failed(gone))?
                .reply()
                .map_err(failed(gone))?;
            &memory[..]
        } else {
            sent = self
                .connection
                .get_image(
                    format,
                    self.root,
                    position.0,
                    position.1,
                    size.0,
                    size.1,
                    u32::MAX,
                )
                .map_err(failed(gone))?
                .reply()
                .map_err(failed(gone))?
                .data;
            &sent[..]
        };
        let pitch = width as usize * 4;
        let picture = picture
            .get(..pitch * height as usize)
            .ok_or_else(|| Error::Recording(format!("{gone}: the picture is incomplete")))?;
        if picture == self.last {
            return Ok(false);
        }
        self.last.clear();
        self.last.extend_from_slice(picture);
        copy_turned(
            &self.last,
            pitch,
            Turn::None,
            image,
            Rect::new(0, 0, width, height),
        );
        Ok(true)
    }
}
