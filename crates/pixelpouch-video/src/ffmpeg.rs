//! Frames through the `ffmpeg` program, so PixelPouch neither links to it nor
//! needs it to be there.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use image::{ImageFormat, RgbaImage};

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
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "ffmpeg is not installed".to_owned()
            } else {
                format!("ffmpeg could not be started: {e}")
            }
        })?;
    if !output.status.success() || output.stdout.is_empty() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg: {}: {}", output.status, message.trim()));
    }
    image::load_from_memory_with_format(&output.stdout, ImageFormat::Png)
        .map(image::DynamicImage::into_rgba8)
        .map_err(|e| e.to_string())
}
