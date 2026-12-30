//! `WebM` files, which are made of EBML elements: an id, a size, and contents,
//! which can be more elements. Ids are written here with their length marker,
//! as the Matroska specification does.

use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

use crate::{Info, MAX_PARTS, invalid};

const HEADER: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
const SEGMENT: u64 = 0x1853_8067;
const SEGMENT_INFO: u64 = 0x1549_A966;
/// Nanoseconds to one step of the times in the file.
const TIMESTAMP_SCALE: u64 = 0x2A_D7B1;
const DURATION: u64 = 0x4489;
const TRACKS: u64 = 0x1654_AE6B;
const TRACK: u64 = 0xAE;
const VIDEO: u64 = 0xE0;
const TRACK_TYPE: u64 = 0x83;
/// The type of a track with sound.
const SOUND: u64 = 2;
const PIXEL_WIDTH: u64 = 0xB0;
const PIXEL_HEIGHT: u64 = 0xBA;
/// The video itself.
const CLUSTER: u64 = 0x1F43_B675;

#[derive(Debug, Clone, Copy)]
struct Element {
    id: u64,
    /// Where its contents are in the file.
    start: u64,
    end: u64,
}

/// Whether a file is EBML; reads it from its start.
pub fn is_ebml<R: Read + Seek>(file: &mut R) -> io::Result<bool> {
    let mut start = Vec::new();
    file.seek(SeekFrom::Start(0))?;
    file.by_ref().take(4).read_to_end(&mut start)?;
    Ok(start == HEADER)
}

/// Reads a number that says itself how long it is. `None` as a size if it
/// isn't known.
fn varint(file: &mut impl Read, keep_marker: bool) -> io::Result<Option<u64>> {
    let mut first = [0];
    file.read_exact(&mut first)?;
    let length = first[0].leading_zeros() as usize;
    if length > 7 {
        return Err(invalid("a number is too long"));
    }
    let mut rest = [0; 7];
    file.read_exact(&mut rest[..length])?;
    let marker = 0x80 >> length;
    let first = if keep_marker {
        first[0]
    } else {
        first[0] & !marker
    };
    let value = rest[..length]
        .iter()
        .fold(u64::from(first), |n, b| (n << 8) | u64::from(*b));
    let unknown = (1 << (7 * (length + 1))) - 1;
    Ok((keep_marker || value != unknown).then_some(value))
}

/// The elements between two places in a file, up to the first cluster. Fails
/// if one goes on after the end, as when the rest of the file isn't there yet.
fn elements<R: Read + Seek>(file: &mut R, mut at: u64, end: u64) -> io::Result<Vec<Element>> {
    let mut found = Vec::new();
    while at < end {
        if found.len() >= MAX_PARTS {
            return Err(invalid("too many elements"));
        }
        file.seek(SeekFrom::Start(at))?;
        let id = varint(file, true)?.unwrap_or_default();
        if id == CLUSTER {
            break;
        }
        let size = varint(file, false)?;
        let start = file.stream_position()?;
        // One of unknown size, as in live video, goes on to the end.
        let next = size.map_or(Some(end), |s| start.checked_add(s));
        let next = next
            .filter(|n| *n <= end)
            .ok_or_else(|| invalid("the file isn't complete, or no video"))?;
        found.push(Element {
            id,
            start,
            end: next,
        });
        at = next;
    }
    Ok(found)
}

/// The contents of the first element with this id, as bytes of a number.
fn value<R: Read + Seek>(
    file: &mut R,
    elements: &[Element],
    id: u64,
) -> io::Result<Option<Vec<u8>>> {
    let Some(element) = elements.iter().find(|e| e.id == id) else {
        return Ok(None);
    };
    let length = element.end - element.start;
    if length > 8 {
        return Err(invalid("a number is too long"));
    }
    file.seek(SeekFrom::Start(element.start))?;
    let mut bytes = Vec::new();
    file.by_ref().take(length).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn unsigned<R: Read + Seek>(
    file: &mut R,
    elements: &[Element],
    id: u64,
) -> io::Result<Option<u64>> {
    let bytes = value(file, elements, id)?;
    Ok(bytes.map(|b| b.iter().fold(0, |n, b| (n << 8) | u64::from(*b))))
}

pub fn info<R: Read + Seek>(file: &mut R) -> io::Result<Info> {
    let end = file.seek(SeekFrom::End(0))?;
    let nothing = || invalid("there is no video in it");
    let top = elements(file, 0, end)?;
    let segment = top.iter().find(|e| e.id == SEGMENT).ok_or_else(nothing)?;
    let segment = elements(file, segment.start, segment.end)?;
    let duration = match segment.iter().find(|e| e.id == SEGMENT_INFO) {
        Some(about) => {
            let about = elements(file, about.start, about.end)?;
            let scale = unsigned(file, &about, TIMESTAMP_SCALE)?.unwrap_or(1_000_000);
            duration(value(file, &about, DURATION)?.as_deref(), scale)
        }
        None => None,
    };
    let tracks = segment
        .iter()
        .find(|e| e.id == TRACKS)
        .ok_or_else(nothing)?;
    let (mut shown, mut sound) = (None, false);
    for track in elements(file, tracks.start, tracks.end)? {
        if track.id != TRACK {
            continue;
        }
        let track = elements(file, track.start, track.end)?;
        sound |= unsigned(file, &track, TRACK_TYPE)? == Some(SOUND);
        let Some(video) = track.iter().find(|e| e.id == VIDEO && shown.is_none()) else {
            continue;
        };
        let video = elements(file, video.start, video.end)?;
        let mut side = |id| -> io::Result<Option<u32>> {
            let pixels = unsigned(file, &video, id)?;
            Ok(pixels
                .and_then(|p| u32::try_from(p).ok())
                .filter(|p| *p > 0))
        };
        if let (Some(width), Some(height)) = (side(PIXEL_WIDTH)?, side(PIXEL_HEIGHT)?) {
            shown = Some((width, height));
        }
    }
    let (width, height) = shown.ok_or_else(nothing)?;
    Ok(Info {
        width,
        height,
        duration,
        sound,
    })
}

/// The length from its floating point number, in steps of `scale`.
fn duration(steps: Option<&[u8]>, scale: u64) -> Option<Duration> {
    let steps = match steps? {
        bytes @ [_, _, _, _] => f64::from(f32::from_be_bytes(bytes.try_into().ok()?)),
        bytes => f64::from_be_bytes(bytes.try_into().ok()?),
    };
    #[allow(clippy::cast_precision_loss)]
    let seconds = steps * scale as f64 / 1e9;
    let duration = Duration::try_from_secs_f64(seconds).ok()?;
    // To the millisecond, as in the library.
    let duration = Duration::from_millis(u64::try_from(duration.as_millis()).ok()?);
    (!duration.is_zero()).then_some(duration)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn element(id: u64, contents: &[u8]) -> Vec<u8> {
        let id: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        // A size of two bytes.
        let size = 0x4000 | u16::try_from(contents.len()).expect("small");
        [&id, &size.to_be_bytes()[..], contents].concat()
    }

    /// The parts before the video: 1234.5 ms of 640 × 360.
    fn start() -> Vec<u8> {
        let about = [
            element(TIMESTAMP_SCALE, &1_000_000_u32.to_be_bytes()),
            element(DURATION, &1234.5_f64.to_be_bytes()),
        ];
        let video = [
            element(PIXEL_WIDTH, &640_u16.to_be_bytes()),
            element(PIXEL_HEIGHT, &360_u16.to_be_bytes()),
        ];
        let sound = element(TRACK, &element(TRACK_TYPE, &[2]));
        let video = element(TRACK, &element(VIDEO, &video.concat()));
        [
            element(SEGMENT_INFO, &about.concat()),
            element(TRACKS, &[sound, video].concat()),
        ]
        .concat()
    }

    fn header() -> Vec<u8> {
        element(0x1A45_DFA3, &[0; 5])
    }

    #[test]
    fn size_and_length_are_found_behind_the_sound() {
        let segment = element(SEGMENT, &[start(), element(CLUSTER, &[1; 50])].concat());
        let mut file = Cursor::new([header(), segment].concat());
        assert!(is_ebml(&mut file).expect("read"));
        let found = info(&mut file).expect("info");
        assert_eq!((found.width, found.height), (640, 360));
        assert_eq!(found.duration, Some(Duration::from_millis(1234)));
        assert!(found.sound);
        let whole = file.into_inner();
        for length in 0..whole.len() {
            let mut part = Cursor::new(&whole[..length]);
            assert!(info(&mut part).is_err(), "{length}");
        }
    }

    #[test]
    fn live_video_has_no_known_size() {
        let segment = [&SEGMENT.to_be_bytes()[4..], &[0xFF], &start()].concat();
        let file = [header(), segment, vec![0x1F, 0x43, 0xB6, 0x75, 0xFF, 1, 2]].concat();
        let found = info(&mut Cursor::new(file)).expect("info");
        assert_eq!((found.width, found.height), (640, 360));
    }

    #[test]
    fn odd_lengths_are_unknown() {
        assert_eq!(duration(None, 1), None);
        for steps in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            assert_eq!(duration(Some(&steps.to_be_bytes()), 1_000_000), None);
        }
        assert_eq!(
            duration(Some(&2000_f32.to_be_bytes()), 1_000_000),
            Some(Duration::from_secs(2))
        );
    }
}
