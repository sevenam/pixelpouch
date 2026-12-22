//! Apple's Vision framework (macOS 10.15 and later).
//!
//! The `unsafe` here is for calls the bindings don't vouch for or don't
//! have. Each is an ordinary method of an object owned by this function and
//! used on this thread only, called with arguments of the documented types.

use std::io::Cursor;

use image::{ImageFormat, RgbaImage};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::NSObjectProtocol as _;
use objc2::{AnyThread as _, msg_send, sel};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSError, NSRange};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRectangleObservation,
    VNRequest, VNRequestTextRecognitionLevel,
};

use crate::{Error, OcrEngine, RecognizedText, RecognizedWord, Result};

#[derive(Debug)]
pub struct Vision;

impl OcrEngine for Vision {
    fn name(&self) -> &'static str {
        "macOS"
    }

    fn recognize(&self, image: &RgbaImage) -> Result<RecognizedText> {
        let mut png = Cursor::new(Vec::new());
        image
            .write_to(&mut png, ImageFormat::Png)
            .map_err(|e| Error::Image(e.to_string()))?;
        // The thread this runs on has no pool of its own.
        autoreleasepool(|_| recognize(&png.into_inner(), image.dimensions()))
            .map_err(|e| Error::Ocr(e.localizedDescription().to_string()))
    }
}

fn recognize(
    png: &[u8],
    size: (u32, u32),
) -> std::result::Result<RecognizedText, Retained<NSError>> {
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setUsesLanguageCorrection(true);
    // Otherwise text under 1/32 of the image's height is skipped.
    request.setMinimumTextHeight(0.0);
    // Since macOS 13; before that it reads English.
    if request.respondsToSelector(sel!(setAutomaticallyDetectsLanguage:)) {
        request.setAutomaticallyDetectsLanguage(true);
    }
    unsafe { request.setPreferBackgroundProcessing(true) };

    let handler = VNImageRequestHandler::initWithData_options(
        VNImageRequestHandler::alloc(),
        &NSData::with_bytes(png),
        &NSDictionary::new(),
    );
    let requests: Retained<NSArray<VNRequest>> =
        NSArray::from_retained_slice(&[Retained::into_super(Retained::into_super(
            request.clone(),
        ))]);
    handler.performRequests_error(&requests)?;

    let lines = request.results().map_or_else(Vec::new, |found| {
        found
            .iter()
            .filter_map(|line| line.topCandidates(1).firstObject())
            .map(|line| words(&line, size))
            .collect()
    });
    Ok(RecognizedText { lines })
}

/// Splits a line at its spaces and asks where each word is.
fn words(line: &VNRecognizedText, size: (u32, u32)) -> Vec<RecognizedWord> {
    let text = line.string().to_string();
    let mut words = Vec::new();
    // Counted in UTF-16 units, as `NSString` does.
    let mut at = 0;
    for part in text.split(' ') {
        let length = part.encode_utf16().count();
        if length > 0 {
            let (left, top, width, height) =
                place(line, NSRange::new(at, length), size).unwrap_or_default();
            words.push(RecognizedWord {
                text: part.to_owned(),
                left,
                top,
                width,
                height,
            });
        }
        at += length + 1;
    }
    words
}

/// Where part of a line is, in pixels: left, top, width and height.
fn place(
    line: &VNRecognizedText,
    range: NSRange,
    (width, height): (u32, u32),
) -> Option<(u32, u32, u32, u32)> {
    let found: std::result::Result<Retained<VNRectangleObservation>, Retained<NSError>> =
        unsafe { msg_send![line, boundingBoxForRange: range, error: _] };
    let at = unsafe { found.ok()?.boundingBox() };
    // From 0 to 1, with the origin at the bottom left.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0 by `as`
    let pixels = |part: f64, of: u32| (part * f64::from(of)).round() as u32;
    Some((
        pixels(at.origin.x, width),
        pixels(1.0 - at.origin.y - at.size.height, height),
        pixels(at.size.width, width),
        pixels(at.size.height, height),
    ))
}
