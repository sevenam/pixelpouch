//! Copying a picture so that it can be pasted after this program has ended.

use pixelpouch_capture::RgbaImage;

/// The command that does [`hold`], followed by the width and height. Not one
/// of [`crate::args::Command`], or shells would complete it.
#[cfg(target_os = "linux")]
const HOLD: &str = "hold-clipboard";

/// What [`hold`] answers when the picture can be pasted.
#[cfg(target_os = "linux")]
const READY: &str = "ready";

/// Other systems keep what is on the clipboard themselves.
#[cfg(not(target_os = "linux"))]
pub fn copy(image: &RgbaImage) -> anyhow::Result<()> {
    pixelpouch_clipboard::Clipboard::default()
        .copy_image(image)
        .map_err(anyhow::Error::msg)
}

/// Leaves a process behind that hands out the picture until something else is
/// copied, as `wl-copy` and `xclip` do.
#[cfg(target_os = "linux")]
pub fn copy(image: &RgbaImage) -> anyhow::Result<()> {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    use anyhow::Context as _;

    let program = match crate::programs::app_image() {
        Some(path) => path,
        None => std::env::current_exe()?,
    };
    let mut holder = Command::new(program)
        .arg0("pixelpouch-cli")
        .arg(HOLD)
        .args([image.width().to_string(), image.height().to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // `Ctrl+C` in the terminal is not for it, and it keeps no folder
        // from being unmounted.
        .process_group(0)
        .current_dir("/")
        .spawn()
        .context("could not start the process that keeps it")?;
    // If it ends early, its answer says more than a broken pipe.
    let sent = holder
        .stdin
        .take()
        .map_or(Ok(()), |mut pipe| pipe.write_all(image.as_raw()));
    let mut answer = String::new();
    if let Some(pipe) = holder.stdout.take() {
        BufReader::new(pipe).read_line(&mut answer)?;
    }
    match answer.trim() {
        READY => Ok(()),
        "" => {
            sent?;
            anyhow::bail!("the process that keeps it ended")
        }
        problem => anyhow::bail!(problem.to_owned()),
    }
}

/// Does [`hold`] if that is what this process was started for.
#[cfg(target_os = "linux")]
pub fn hold_if_asked() -> Option<anyhow::Result<()>> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != HOLD {
        return None;
    }
    let mut size = || args.next()?.to_str()?.parse().ok();
    let (width, height) = (size()?, size()?);
    Some(hold(width, height))
}

/// Puts the picture on stdin, as RGBA, on the clipboard, says so (or what
/// went wrong) in a line on stdout, and keeps it there until something else is copied.
#[cfg(target_os = "linux")]
fn hold(width: u32, height: u32) -> anyhow::Result<()> {
    use std::io::Read as _;

    use anyhow::Context as _;

    let mut pixels = Vec::new();
    std::io::stdin().lock().read_to_end(&mut pixels)?;
    let image = RgbaImage::from_raw(width, height, pixels).context("the picture is incomplete")?;
    let answer = |text: &str| crate::print(format!("{}\n", text.replace('\n', " ")).as_bytes());
    let result = pixelpouch_clipboard::hold(image, || {
        if let Err(e) = answer(READY) {
            tracing::debug!(error = %e, "nobody waits");
        }
    });
    if let Err(e) = result {
        answer(&e)?;
    }
    Ok(())
}
