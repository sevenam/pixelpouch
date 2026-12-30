//! Frames through the `ffmpeg` program, so PixelPouch neither links to it nor
//! needs it to be there.

use std::ffi::OsString;
use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use image::{ImageFormat, RgbaImage};

use crate::pictures::{Cut, Take};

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

/// See [`crate::pictures::pictures`].
pub fn pictures(path: &Path, cut: &Cut, take: Take<'_>) -> Result<(), String> {
    let mut file = OsString::from("file:");
    file.push(path);
    let (width, height) = cut.size;
    let mut command = Command::new("ffmpeg");
    command
        .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file"])
        .args(["-ss", &format!("{:.3}", cut.start.as_secs_f64())]);
    if let Some(end) = cut.end {
        let length = end.saturating_sub(cut.start).as_secs_f64();
        command.args(["-t", &format!("{length:.3}")]);
    }
    let mut child = command
        .arg("-i")
        .arg(file)
        .args(["-map", "0:v:0", "-vf"])
        .arg(format!(
            "fps={},scale={width}:{height}:flags=lanczos",
            cut.rate
        ))
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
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
    let mut picture = RgbaImage::new(width, height);
    let count = cut.count().unwrap_or(u32::MAX);
    let mut done = 0;
    let enough = loop {
        // It may round to one more at the end.
        if done == count {
            break true;
        }
        if output.read_exact(&mut picture).is_err() {
            break false;
        }
        done += 1;
        if !take(&picture, 1) {
            break true;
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
