//! MP4 files, which are made of boxes: a size, a name of four letters, and
//! contents, which can be more boxes.

use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

use crate::{Info, MAX_PARTS, invalid};

#[derive(Debug, Clone, Copy)]
struct Part {
    name: [u8; 4],
    /// Where its contents are in the file.
    start: u64,
    end: u64,
}

/// The boxes between two places in a file. Fails if one goes on after the
/// end, as when the rest of the file isn't there yet.
fn parts<R: Read + Seek>(file: &mut R, mut at: u64, end: u64) -> io::Result<Vec<Part>> {
    let mut found = Vec::new();
    while at < end {
        if found.len() >= MAX_PARTS {
            return Err(invalid("too many boxes"));
        }
        file.seek(SeekFrom::Start(at))?;
        let mut header = 8;
        let size = u64::from(u32::from_be_bytes(read(file)?));
        let name = read(file)?;
        let size = match size {
            // To the end.
            0 => end - at,
            1 => {
                header = 16;
                u64::from_be_bytes(read(file)?)
            }
            size => size,
        };
        let next = at.checked_add(size).filter(|n| *n <= end && size >= header);
        let next = next.ok_or_else(|| invalid("the file isn't complete, or no video"))?;
        found.push(Part {
            name,
            start: at + header,
            end: next,
        });
        at = next;
    }
    Ok(found)
}

fn read<const N: usize>(file: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Reads four bytes at `offset` in a box.
fn number<R: Read + Seek>(file: &mut R, part: Part, offset: u64) -> io::Result<u32> {
    if part.start + offset + 4 > part.end {
        return Err(invalid("a box is too short"));
    }
    file.seek(SeekFrom::Start(part.start + offset))?;
    Ok(u32::from_be_bytes(read(file)?))
}

pub fn info<R: Read + Seek>(file: &mut R) -> io::Result<Info> {
    let end = file.seek(SeekFrom::End(0))?;
    let top = parts(file, 0, end)?;
    let movie = named(&top, *b"moov").ok_or_else(|| invalid("there is no video in it"))?;
    let movie = parts(file, movie.start, movie.end)?;
    let duration = match named(&movie, *b"mvhd") {
        Some(header) => duration(file, header)?,
        None => None,
    };
    let (mut size, mut sound) = (None, false);
    for track in movie.iter().filter(|p| p.name == *b"trak") {
        let track = parts(file, track.start, track.end)?;
        match kind(file, &track)? {
            Some(kind) if kind == *b"soun" => sound = true,
            Some(kind) if kind == *b"vide" && size.is_none() => size = picture_size(file, &track)?,
            _ => {}
        }
    }
    let (width, height) = size.ok_or_else(|| invalid("there is no video in it"))?;
    Ok(Info {
        width,
        height,
        duration,
        sound,
    })
}

fn named(parts: &[Part], name: [u8; 4]) -> Option<Part> {
    parts.iter().find(|p| p.name == name).copied()
}

fn duration<R: Read + Seek>(file: &mut R, header: Part) -> io::Result<Option<Duration>> {
    // The first byte is the version; 1 has longer numbers.
    let (scale, length) = if number(file, header, 0)? >> 24 == 1 {
        let high = u64::from(number(file, header, 24)?);
        let low = u64::from(number(file, header, 28)?);
        (number(file, header, 20)?, (high << 32) | low)
    } else {
        let length = match number(file, header, 16)? {
            u32::MAX => u64::MAX,
            length => u64::from(length),
        };
        (number(file, header, 12)?, length)
    };
    if scale == 0 || length == 0 || length == u64::MAX {
        return Ok(None);
    }
    let millis = u128::from(length) * 1000 / u128::from(scale);
    Ok(u64::try_from(millis).ok().map(Duration::from_millis))
}

/// What is in a track, in four letters.
fn kind<R: Read + Seek>(file: &mut R, track: &[Part]) -> io::Result<Option<[u8; 4]>> {
    let Some(media) = named(track, *b"mdia") else {
        return Ok(None);
    };
    let media = parts(file, media.start, media.end)?;
    let Some(handler) = named(&media, *b"hdlr") else {
        return Ok(None);
    };
    Ok(Some(number(file, handler, 8)?.to_be_bytes()))
}

/// The size a track of video is shown at.
fn picture_size<R: Read + Seek>(file: &mut R, track: &[Part]) -> io::Result<Option<(u32, u32)>> {
    let Some(header) = named(track, *b"tkhd") else {
        return Ok(None);
    };
    let longer = if number(file, header, 0)? >> 24 == 1 {
        12
    } else {
        0
    };
    // Both have 16 bits after the point.
    let width = number(file, header, longer + 76)? >> 16;
    let height = number(file, header, longer + 80)? >> 16;
    // The matrix that places it; without these two it lies on its side.
    let on_side =
        number(file, header, longer + 40)? == 0 && number(file, header, longer + 56)? == 0;
    let size = if on_side {
        (height, width)
    } else {
        (width, height)
    };
    Ok((width > 0 && height > 0).then_some(size))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn part(name: [u8; 4], contents: &[u8]) -> Vec<u8> {
        let size = u32::try_from(contents.len() + 8).expect("small");
        [&size.to_be_bytes()[..], &name, contents].concat()
    }

    fn numbers(numbers: &[u32]) -> Vec<u8> {
        numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    fn track(kind: [u8; 4], matrix: [u32; 2]) -> Vec<u8> {
        let mut header = [0; 21];
        (header[10], header[14]) = (matrix[0], matrix[1]);
        (header[19], header[20]) = (640 << 16, 360 << 16);
        let handler = [&[0; 8][..], &kind, &[0; 12]].concat();
        let media = part(*b"mdia", &part(*b"hdlr", &handler));
        part(
            *b"trak",
            &[part(*b"tkhd", &numbers(&header)), media].concat(),
        )
    }

    /// A film of 2.5 seconds, with `tracks`.
    fn film(tracks: &[Vec<u8>]) -> Vec<u8> {
        let header = part(*b"mvhd", &numbers(&[0, 0, 0, 600, 1500]));
        let movie = part(*b"moov", &[header, tracks.concat()].concat());
        [part(*b"ftyp", b"isom"), part(*b"mdat", &[7; 99]), movie].concat()
    }

    const UPRIGHT: [u32; 2] = [1 << 16, 1 << 16];

    #[test]
    fn size_and_length_are_found_behind_the_sound() {
        let film = film(&[track(*b"soun", UPRIGHT), track(*b"vide", UPRIGHT)]);
        let info = info(&mut Cursor::new(film)).expect("info");
        assert_eq!((info.width, info.height), (640, 360));
        assert_eq!(info.duration, Some(Duration::from_millis(2500)));
        assert!(info.sound);
    }

    #[test]
    fn one_on_its_side_is_turned() {
        let info = info(&mut Cursor::new(film(&[track(*b"vide", [0, 0])]))).expect("info");
        assert_eq!((info.width, info.height), (360, 640));
        assert!(!info.sound);
    }

    #[test]
    fn long_numbers_are_read() {
        let header = part(*b"mvhd", &numbers(&[1 << 24, 0, 0, 0, 0, 1000, 1, 0, 0, 0]));
        let movie = part(*b"moov", &[header, track(*b"vide", UPRIGHT)].concat());
        let info = info(&mut Cursor::new(movie)).expect("info");
        assert_eq!(info.duration, Some(Duration::from_millis(1 << 32)));
    }

    #[test]
    fn sound_alone_and_unfinished_files_are_refused() {
        assert!(info(&mut Cursor::new(film(&[track(*b"soun", UPRIGHT)]))).is_err());
        let whole = film(&[track(*b"vide", UPRIGHT)]);
        for length in 0..whole.len() {
            assert!(
                info(&mut Cursor::new(&whole[..length])).is_err(),
                "{length}"
            );
        }
    }
}
