//! Frames through the `ffmpeg` program, so PixelPouch neither links to it nor
//! needs it to be there.

use std::ffi::OsString;
use std::io::Read as _;
use std::path::Path;
use std::process::{ChildStdout, Command, Stdio};
use std::time::Duration;

use image::{ImageFormat, RgbaImage};

use crate::pictures::{Cut, Take};
use crate::sound::{Frame, Hear, PIECE, SAMPLE_RATE};

pub fn frame(path: &Path, at: Duration) -> Result<RgbaImage, String> {
    // Not taken for another protocol, whatever it is called.
    let mut file = OsString::from("file:");
    file.push(path);
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file"])
        .args(["-ss", &format!("{:.3}", at.as_secs_f64()), "-i"])
        .arg(file)
        .args(["-map", "0:v:0", "-frames:v", "1"])
        .args(["-f", "image2pipe", "-c:v", "png", "-"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| not_started(&e))?;
    if !output.status.success() || output.stdout.is_empty() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg: {}: {}", output.status, message.trim()));
    }
    image::load_from_memory_with_format(&output.stdout, ImageFormat::Png)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|e| e.to_string())
}

fn not_started(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        "ffmpeg is not installed".to_owned()
    } else {
        format!("ffmpeg could not be started: {error}")
    }
}

/// `ffmpeg`, reading the video at `path` from this time on.
fn reading(path: &Path, start: Duration, end: Option<Duration>) -> Command {
    let mut file = OsString::from("file:");
    file.push(path);
    let mut command = Command::new("ffmpeg");
    command
        .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file"])
        .args(["-ss", &format!("{:.3}", start.as_secs_f64())]);
    if let Some(end) = end {
        let length = end.saturating_sub(start).as_secs_f64();
        command.args(["-t", &format!("{length:.3}")]);
    }
    command.arg("-i").arg(file);
    command
}

/// Runs `command` until `read` has read enough of what it writes, which it
/// says by returning `false`, or there is no more.
fn run(
    mut command: Command,
    mut read: impl FnMut(&mut ChildStdout) -> std::io::Result<bool>,
) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| not_started(&e))?;
    // Read meanwhile, as it would wait if nobody did.
    let errors = child.stderr.take().map(|mut errors| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = errors.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).trim().to_owned()
        })
    });
    let mut output = child.stdout.take().ok_or("ffmpeg has no output")?;
    let enough = loop {
        match read(&mut output) {
            Ok(true) => {}
            Ok(false) => break true,
            Err(_) => break false,
        }
    };
    drop(output);
    if enough {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let message = errors.and_then(|e| e.join().ok()).unwrap_or_default();
    if enough || status.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg: {status}: {message}"))
    }
}

/// See [`crate::pictures::pictures`].
pub fn pictures(path: &Path, cut: &Cut, take: Take<'_>) -> Result<(), String> {
    let (width, height) = cut.size;
    let mut command = reading(path, cut.start, cut.end);
    command
        .args(["-map", "0:v:0", "-vf"])
        .arg(format!(
            "fps={}:start_time=0,scale={width}:{height}:flags=lanczos",
            cut.rate
        ))
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"]);
    // One that stays is handed over as one. Not for too long at once, as
    // someone may be waiting for it.
    let most = (cut.rate / 10).max(1);
    let (mut held, mut times) = (RgbaImage::new(width, height), 0);
    let mut picture = held.clone();
    // It may round to one more at the end.
    let mut left = cut.count().unwrap_or(u32::MAX);
    let mut more = true;
    let result = run(command, |output| {
        output.read_exact(&mut picture)?;
        if times > 0 && (times == most || picture != held) {
            more = take(&held, std::mem::take(&mut times));
        }
        if times == 0 {
            std::mem::swap(&mut held, &mut picture);
        }
        times += 1;
        left -= 1;
        Ok(more && left > 0)
    });
    if more && times > 0 {
        take(&held, times);
    }
    result
}

/// See [`crate::sound::sound`].
pub fn sound(path: &Path, start: Duration, take: Hear<'_>) -> Result<(), String> {
    let mut command = reading(path, start, None);
    command
        .args(["-map", "0:a:0", "-ac", "2", "-af"])
        // Silence where there is none, also at the start.
        .arg(format!("aresample={SAMPLE_RATE}:async=1:first_pts=0"))
        .args(["-f", "f32le", "-"]);
    let mut bytes = vec![0; PIECE * size_of::<Frame>()];
    run(command, |output| {
        // The last piece may be shorter.
        let mut length = 0;
        while length < bytes.len() {
            match output.read(&mut bytes[length..])? {
                0 => break,
                read => length += read,
            }
        }
        let frames: Vec<Frame> = bytes[..length]
            .chunks_exact(size_of::<Frame>())
            .map(|b| {
                [
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                ]
            })
            .collect();
        if frames.is_empty() {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(take(frames))
    })
}
