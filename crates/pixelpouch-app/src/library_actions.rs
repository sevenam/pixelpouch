//! What can be done to screenshots in the library, from the grid's context
//! menu, the viewer or the keyboard.

#[cfg(not(any(target_os = "macos", windows)))]
use std::path::Path;
use std::path::PathBuf;

use eframe::egui;
use pixelpouch_library::Screenshot;

/// Something the user asked of one or more screenshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Open the screenshot with this id in the viewer.
    View(i64),
    OpenInEditor(Screenshot),
    Copy(Vec<Screenshot>),
    Reveal(Vec<Screenshot>),
    /// Asks for confirmation first.
    Delete(Vec<Screenshot>),
    /// Star (`true`) or unstar them.
    Favourite(Vec<Screenshot>, bool),
}

/// An entry of the context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    View,
    Editor,
    Copy,
    Reveal,
    Favourite,
    Delete,
}

impl MenuItem {
    /// The command for this entry, on the selection; `clicked` is the
    /// screenshot the menu was opened on, which is in `selected`.
    pub fn command(self, clicked: &Screenshot, selected: Vec<Screenshot>) -> Command {
        match self {
            Self::View => Command::View(clicked.id),
            Self::Editor => Command::OpenInEditor(clicked.clone()),
            Self::Copy => Command::Copy(selected),
            Self::Reveal => Command::Reveal(selected),
            Self::Delete => Command::Delete(selected),
            // As the entry says, which goes by the one clicked.
            Self::Favourite => Command::Favourite(selected, !clicked.favourite),
        }
    }
}

/// The context menu's entries, for a screenshot that is a favourite or
/// not; returns the one picked.
pub fn menu(ui: &mut egui::Ui, favourite: bool) -> Option<MenuItem> {
    let mut picked = None;
    let mut entry = |ui: &mut egui::Ui, item, label: &str, shortcut: &str| {
        let button = egui::Button::new(label).shortcut_text(shortcut);
        if ui.add(button).clicked() {
            picked = Some(item);
        }
    };
    entry(ui, MenuItem::View, "Open", "Enter");
    entry(ui, MenuItem::Editor, "Open in editor", "");
    ui.separator();
    entry(ui, MenuItem::Copy, "Copy", "Ctrl+C");
    entry(ui, MenuItem::Reveal, reveal_label(), "");
    entry(
        ui,
        MenuItem::Favourite,
        if favourite {
            "Remove from favourites"
        } else {
            "Add to favourites"
        },
        "F",
    );
    ui.add_enabled(false, egui::Button::new("Tag…"))
        .on_disabled_hover_text("Tags are coming with categories and tags (#15).");
    ui.separator();
    entry(ui, MenuItem::Delete, "Delete…", "Del");
    picked
}

/// Whether Ctrl+C (or the Copy key) was pressed; egui turns it into a copy
/// event rather than a key press.
pub fn copy_requested(ui: &egui::Ui) -> bool {
    ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
}

fn reveal_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Reveal in Finder"
    } else if cfg!(windows) {
        "Show in Explorer"
    } else {
        "Show in file manager"
    }
}

/// Shows `files` in the system file manager, selected where it can do that.
/// Runs in the background; failures are only logged.
pub fn reveal(files: Vec<PathBuf>) {
    if files.is_empty() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("reveal".into())
        .spawn(move || {
            if let Err(e) = reveal_blocking(&files) {
                tracing::warn!(error = %e, "could not open the file manager");
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not open the file manager");
    }
}

#[cfg(not(windows))]
fn run(command: &mut std::process::Command) -> std::io::Result<()> {
    let status = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "{command:?} failed: {status}"
        )))
    }
}

#[cfg(target_os = "macos")]
fn reveal_blocking(files: &[PathBuf]) -> std::io::Result<()> {
    run(std::process::Command::new("open").arg("-R").args(files))
}

#[cfg(windows)]
fn reveal_blocking(files: &[PathBuf]) -> std::io::Result<()> {
    // Explorer selects one file per window; show the first. Its exit code
    // is 1 even when it worked, so it isn't checked.
    let mut arg = std::ffi::OsString::from("/select,");
    arg.push(&files[0]);
    std::process::Command::new("explorer").arg(arg).status()?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn reveal_blocking(files: &[PathBuf]) -> std::io::Result<()> {
    // The FileManager1 D-Bus interface opens the folders with the files
    // selected (Nautilus, Dolphin, Nemo, Thunar, …); without it, open the
    // folder.
    let uris = files.iter().map(|f| file_uri(f)).collect::<Vec<_>>();
    let shown = run(std::process::Command::new("dbus-send")
        .args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:{}", uris.join(",")))
        .arg("string:"));
    if let Err(e) = shown {
        tracing::debug!(error = %e, "no FileManager1; opening the folder");
        let folder = files[0].parent().unwrap_or(Path::new("/"));
        run(std::process::Command::new("xdg-open").arg(folder))?;
    }
    Ok(())
}

/// A `file://` URI for an absolute path, percent-encoding all but the
/// characters that are safe in a path. A comma is encoded too, as
/// `dbus-send` splits arrays on it.
#[cfg(not(any(target_os = "macos", windows)))]
fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[cfg(all(test, not(any(target_os = "macos", windows))))]
mod tests {
    use super::*;

    #[test]
    fn file_uris_are_percent_encoded() {
        assert_eq!(
            file_uri(Path::new("/home/a b/2026/x,y_é.png")),
            "file:///home/a%20b/2026/x%2Cy_%C3%A9.png"
        );
    }
}
