//! The cursor through GDI, which draws it onto black and white.
#![allow(unsafe_code)]

use std::ptr::NonNull;

use image::RgbImage;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetObjectW, HBITMAP, HDC, HGDIOBJ,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, HCURSOR, HICON,
    ICONINFO, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO,
    IDC_PERSON, IDC_PIN, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
    IDC_UPARROW, IDC_WAIT, LoadCursorW,
};
use windows::core::Owned;
use windows_registry::CURRENT_USER;

use crate::{Cursor, Error};

impl From<windows::core::Error> for Error {
    fn from(e: windows::core::Error) -> Self {
        Self(e.into())
    }
}

pub fn current() -> Result<Option<Cursor>, Error> {
    let mut info = CURSORINFO {
        cbSize: size_of_u32::<CURSORINFO>(),
        ..Default::default()
    };
    // SAFETY: `info` lives through the call and says how large it is.
    unsafe { GetCursorInfo(&raw mut info)? };
    // Touch and pen input suppress the cursor, which is another flag.
    if info.flags != CURSOR_SHOWING || info.hCursor.is_invalid() {
        return Ok(None);
    }
    let icon = HICON(info.hCursor.0);
    let shape = Shape::of(icon)?;
    let scale = enlargement(info.hCursor);
    Ok(Some(Cursor {
        x: f64::from(info.ptScreenPos.x) - f64::from(shape.hot_spot.0) * scale,
        y: f64::from(info.ptScreenPos.y) - f64::from(shape.hot_spot.1) * scale,
        width: f64::from(shape.width) * scale,
        height: f64::from(shape.height) * scale,
        on_black: draw(icon, &shape, 0)?,
        on_white: draw(icon, &shape, 255)?,
    }))
}

/// How much larger the cursor is on the screen than its picture. That is so
/// for Windows's own ones when the user has made the mouse pointer larger in
/// the settings. What the scale of the display does is in the picture already.
fn enlargement(cursor: HCURSOR) -> f64 {
    const NORMAL_SIZE: u32 = 32;
    let size = CURRENT_USER
        .open(r"Control Panel\Cursors")
        .and_then(|key| key.get_u32("CursorBaseSize"))
        .unwrap_or(NORMAL_SIZE);
    if size <= NORMAL_SIZE || !is_from_windows(cursor) {
        return 1.0;
    }
    f64::from(size) / f64::from(NORMAL_SIZE)
}

fn is_from_windows(cursor: HCURSOR) -> bool {
    [
        IDC_ARROW,
        IDC_IBEAM,
        IDC_HAND,
        IDC_WAIT,
        IDC_APPSTARTING,
        IDC_CROSS,
        IDC_NO,
        IDC_HELP,
        IDC_SIZEALL,
        IDC_SIZENS,
        IDC_SIZEWE,
        IDC_SIZENESW,
        IDC_SIZENWSE,
        IDC_UPARROW,
        IDC_PIN,
        IDC_PERSON,
    ]
    .into_iter()
    // SAFETY: these names are valid, and the cursors shared, so they are not
    // to be freed.
    .any(|name| unsafe { LoadCursorW(None, name) }.is_ok_and(|c| c == cursor))
}

#[derive(Debug)]
struct Shape {
    width: i32,
    height: i32,
    hot_spot: (u32, u32),
}

impl Shape {
    fn of(icon: HICON) -> Result<Self, Error> {
        let mut info = ICONINFO::default();
        // SAFETY: `info` lives through the call. The bitmaps it gives are
        // ours to delete, which `Owned` does.
        let (mask, color) = unsafe {
            GetIconInfo(icon, &raw mut info)?;
            (Owned::new(info.hbmMask), Owned::new(info.hbmColor))
        };
        // Without colours, the mask holds two pictures, one above the other.
        let (bitmap, pictures) = if color.is_invalid() {
            (*mask, 2)
        } else {
            (*color, 1)
        };
        let mut size = BITMAP::default();
        // SAFETY: `size` is as large as it says.
        let read = unsafe {
            GetObjectW(
                bitmap.into(),
                size_of_u32::<BITMAP>().cast_signed(),
                Some((&raw mut size).cast()),
            )
        };
        if read == 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        Ok(Self {
            width: size.bmWidth,
            height: size.bmHeight / pictures,
            hot_spot: (info.xHotspot, info.yHotspot),
        })
    }
}

/// A device context in memory, with a bitmap to draw on.
#[derive(Debug)]
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    pixels: NonNull<u8>,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Result<Self, Error> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of_u32::<BITMAPINFOHEADER>(),
                biWidth: width,
                // Negative: the first row is the top one.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = std::ptr::null_mut();
        // SAFETY: the arguments live through the calls, and what they make is
        // deleted in `drop`, or here if the second one fails.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(windows::core::Error::from_thread().into());
            }
            let bitmap = CreateDIBSection(
                Some(dc),
                &raw const info,
                DIB_RGB_COLORS,
                &raw mut pixels,
                None,
                0,
            );
            match (bitmap, NonNull::new(pixels.cast())) {
                (Ok(bitmap), Some(pixels)) => Ok(Self {
                    dc,
                    bitmap,
                    before: SelectObject(dc, bitmap.into()),
                    pixels,
                }),
                (bitmap, _) => {
                    let _ = DeleteDC(dc);
                    Err(bitmap.map_or_else(Error::from, |_| Error::new("no memory for it")))
                }
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: both are ours, and a bitmap can only be deleted while it
        // isn't selected.
        unsafe {
            SelectObject(self.dc, self.before);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The cursor on a grey background.
fn draw(icon: HICON, shape: &Shape, background: u8) -> Result<RgbImage, Error> {
    let (Ok(width), Ok(height)) = (u32::try_from(shape.width), u32::try_from(shape.height)) else {
        return Err(Error::new("its size is wrong"));
    };
    let canvas = Canvas::new(shape.width, shape.height)?;
    let len = width as usize * height as usize * 4;
    // SAFETY: the bitmap has four bytes for each pixel and lives as long as
    // `canvas`. GDI doesn't touch it outside of the call to draw, once flushed.
    let pixels = unsafe {
        canvas.pixels.write_bytes(background, len);
        DrawIconEx(
            canvas.dc,
            0,
            0,
            icon,
            shape.width,
            shape.height,
            0,
            None,
            DI_NORMAL,
        )?;
        let _ = GdiFlush();
        std::slice::from_raw_parts(canvas.pixels.as_ptr(), len)
    };
    let rgb = pixels.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]);
    RgbImage::from_raw(width, height, rgb.collect())
        .ok_or_else(|| Error::new("its picture is incomplete"))
}

#[allow(clippy::cast_possible_truncation)] // a few dozen bytes
const fn size_of_u32<T>() -> u32 {
    size_of::<T>() as u32
}
