//! The cursor through `AppKit`.
#![allow(unsafe_code)]
// Apple would have programs use ScreenCaptureKit instead, which is about
// pictures of the whole screen.
#![allow(deprecated)]

use image::{ImageFormat, Rgb, RgbImage, RgbaImage};
use objc2::AnyThread as _;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSCursor, NSImage};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGCursorIsVisible, CGEvent};
use objc2_foundation::NSDictionary;

use crate::{Cursor, Error};

/// Pixels to a point on the sharpest screens there are.
const DENSITY: f64 = 2.0;

pub fn current() -> Result<Option<Cursor>, Error> {
    if !CGCursorIsVisible() {
        return Ok(None);
    }
    let Some(cursor) = NSCursor::currentSystemCursor() else {
        return Ok(None);
    };
    let event = CGEvent::new(None).ok_or_else(|| Error::new("its position is not known"))?;
    let position = CGEvent::location(Some(&event));
    let hot_spot = cursor.hotSpot();
    let image = cursor.image();
    let size = image.size();
    let pixels = pixels(&image).ok_or_else(|| Error::new("it has no picture"))?;
    let on = |background: u8| {
        RgbImage::from_fn(pixels.width(), pixels.height(), |x, y| {
            let [r, g, b, a] = pixels.get_pixel(x, y).0;
            Rgb([r, g, b].map(|c| blend(c, a, background)))
        })
    };
    Ok(Some(Cursor {
        x: position.x - hot_spot.x,
        y: position.y - hot_spot.y,
        width: size.width,
        height: size.height,
        on_black: on(0),
        on_white: on(255),
    }))
}

fn blend(color: u8, alpha: u8, background: u8) -> u8 {
    let (c, a, b) = (u32::from(color), u32::from(alpha), u32::from(background));
    #[allow(clippy::cast_possible_truncation)] // at most 255
    let blended = ((c * a + b * (255 - a) + 127) / 255) as u8;
    blended
}

/// The picture in the variant for sharp screens.
fn pixels(image: &NSImage) -> Option<RgbaImage> {
    let size = image.size();
    let mut wanted = CGRect::new(
        CGPoint::ZERO,
        CGSize::new(size.width * DENSITY, size.height * DENSITY),
    );
    // SAFETY: `wanted` lives through the call, and there are no hints.
    let picture =
        unsafe { image.CGImageForProposedRect_context_hints(&raw mut wanted, None, None) }?;
    let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &picture);
    // SAFETY: there are no properties whose type could be wrong.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    image::load_from_memory_with_format(&png.to_vec(), ImageFormat::Png)
        .ok()
        .map(|i| i.to_rgba8())
}
