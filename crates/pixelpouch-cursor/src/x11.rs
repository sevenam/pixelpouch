//! The cursor through the `XFixes` extension.

use image::{Rgb, RgbImage};
use x11rb::protocol::xfixes::ConnectionExt as _;

use crate::{Cursor, Error};

pub fn current() -> Result<Option<Cursor>, Error> {
    let cursor = read().map_err(Error::new)?;
    // Programs hide it by making it see-through.
    let hidden = cursor.on_black.pixels().all(|p| p.0 == [0; 3])
        && cursor.on_white.pixels().all(|p| p.0 == [255; 3]);
    Ok((!hidden).then_some(cursor))
}

fn read() -> Result<Cursor, Box<dyn std::error::Error + Send + Sync>> {
    let (conn, _) = x11rb::connect(None)?;
    conn.xfixes_query_version(5, 0)?.reply()?;
    let reply = conn.xfixes_get_cursor_image()?.reply()?;
    let (width, height) = (u32::from(reply.width), u32::from(reply.height));
    let picture = |white| {
        let mut pixels = reply.cursor_image.iter();
        RgbImage::from_fn(width, height, |_, _| {
            on(*pixels.next().unwrap_or(&0), white)
        })
    };
    Ok(Cursor {
        x: f64::from(reply.x) - f64::from(reply.xhot),
        y: f64::from(reply.y) - f64::from(reply.yhot),
        width: width.into(),
        height: height.into(),
        on_black: picture(false),
        on_white: picture(true),
    })
}

/// A pixel 0xAARRGGBB, with the colours multiplied by the alpha already, on
/// black or white.
fn on(argb: u32, white: bool) -> Rgb<u8> {
    let [a, r, g, b] = argb.to_be_bytes();
    let behind = if white { 255 - a } else { 0 };
    Rgb([r, g, b].map(|c| c.saturating_add(behind)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn see_through_pixels_let_the_background_shine_through() {
        assert_eq!(on(0, false), Rgb([0; 3]));
        assert_eq!(on(0, true), Rgb([255; 3]));
        assert_eq!(on(0xFF10_2030, false), Rgb([0x10, 0x20, 0x30]));
        assert_eq!(on(0xFF10_2030, true), Rgb([0x10, 0x20, 0x30]));
        assert_eq!(on(0x8040_0000, false), Rgb([0x40, 0, 0]));
        assert_eq!(on(0x8040_0000, true), Rgb([0xBF, 0x7F, 0x7F]));
    }
}
