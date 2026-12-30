//! What can be done to screenshots in the library, from the grid's context
//! menu, the editor or the keyboard.

use std::path::{Path, PathBuf};

use eframe::egui;
use pixelpouch_library::{Kind, Rgb, Screenshot};

use crate::icons::{Icon, icon};
use crate::library_labels::{self, CategoryPick, Labels};
use crate::share::Share;

/// Undoes the last delete.
pub const UNDO: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);

/// What opening a video in the system's player is called.
pub const PLAY_ELSEWHERE: &str = "Open in another player";

/// Something the user asked of one or more screenshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Open the screenshot or video with this id in the editor. From the
    /// library, a video starts to play.
    Open(i64),
    /// Open this video in the system's player.
    PlayElsewhere(Screenshot),
    /// Copy them, or save copies.
    Share(Share, Vec<Screenshot>),
    /// Ask which part of this video to keep, in a new one.
    Trim(Screenshot),
    /// Ask how to save this video as a GIF.
    SaveGif(Screenshot),
    /// Copy the text recognised in the screenshot with this id.
    CopyText(i64),
    Reveal(Vec<Screenshot>),
    /// Asks for confirmation first.
    Delete(Vec<Screenshot>),
    /// Bring back what was deleted last.
    UndoDelete,
    /// Star (`true`) or unstar them.
    Favourite(Vec<Screenshot>, bool),
    /// Put the screenshots with these ids in a category, or in none.
    SetCategory(Vec<i64>, Option<i64>),
    /// Ask for a new category's name, then put them in it.
    NewCategory(Vec<i64>),
    /// Open the tag editor on them.
    EditTags(Vec<i64>),
    /// Tag them, making the tag if none has this name.
    AddTag(Vec<i64>, String),
    /// Take a tag off them.
    RemoveTag(Vec<i64>, i64),
    /// Change a category or tag itself, or the rules.
    Label(LabelAction),
}

/// A change to the categories, tags or rules themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelAction {
    /// Make one, and put these screenshots in it (category) or give them
    /// it (tag).
    Create {
        kind: Kind,
        name: String,
        assign: Vec<i64>,
    },
    Rename(Kind, i64, String),
    Recolor(Kind, i64, Rgb),
    /// Merge the first into the second.
    Merge(Kind, i64, i64),
    /// Asks for confirmation first.
    AskDelete(Kind, i64),
    Delete(Kind, i64),
    SetRule(String, i64),
    RemoveRule(String),
}

/// An entry of the context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    Open,
    PlayElsewhere,
    Share(Share),
    Trim,
    SaveGif,
    Reveal,
    Favourite,
    /// Put them in this category, or none.
    Category(Option<i64>),
    NewCategory,
    Tags,
    Delete,
}

impl MenuItem {
    /// The command for this entry, on the selection; `clicked` is the
    /// screenshot the menu was opened on, which is in `selected`.
    pub fn command(self, clicked: &Screenshot, selected: Vec<Screenshot>) -> Command {
        match self {
            Self::Open => Command::Open(clicked.id),
            Self::PlayElsewhere => Command::PlayElsewhere(clicked.clone()),
            Self::Share(share) => Command::Share(share, selected),
            Self::Trim => Command::Trim(clicked.clone()),
            Self::SaveGif => Command::SaveGif(clicked.clone()),
            Self::Reveal => Command::Reveal(selected),
            Self::Delete => Command::Delete(selected),
            // As the entry says, which goes by the one clicked.
            Self::Favourite => Command::Favourite(selected, !clicked.favourite),
            Self::Category(c) => Command::SetCategory(ids(&selected), c),
            Self::NewCategory => Command::NewCategory(ids(&selected)),
            Self::Tags => Command::EditTags(ids(&selected)),
        }
    }
}

fn ids(items: &[Screenshot]) -> Vec<i64> {
    items.iter().map(|s| s.id).collect()
}

/// An entry of a context menu; returns whether it was clicked.
pub fn entry(ui: &mut egui::Ui, image: Icon, label: &str, shortcut: &str) -> bool {
    ui.add(egui::Button::new((icon(image), label)).shortcut_text(shortcut))
        .clicked()
}

/// The context menu's entries, for the screenshot it was opened on;
/// returns the one picked.
pub fn menu(ui: &mut egui::Ui, clicked: &Screenshot, labels: &Labels) -> Option<MenuItem> {
    let mut picked = None;
    let (image, open) = if clicked.is_video() {
        (Icon::Play, "Play")
    } else {
        (Icon::Pencil, "Open")
    };
    if entry(ui, image, open, "Enter") {
        picked = Some(MenuItem::Open);
    }
    if clicked.is_video() && entry(ui, Icon::ExternalLink, PLAY_ELSEWHERE, "") {
        picked = Some(MenuItem::PlayElsewhere);
    }
    if clicked.is_video() && entry(ui, Icon::Scissors, "Trim…", "") {
        picked = Some(MenuItem::Trim);
    }
    ui.separator();
    for (label, shortcut, share) in [
        ("Copy", "Ctrl+C", Share::Copy),
        ("Copy as file", "", Share::CopyFile),
        ("Copy path", "", Share::CopyPath),
        ("Save as…", "Ctrl+S", Share::SaveAs),
    ] {
        // Copying a video does that already.
        if clicked.is_video() && share == Share::CopyFile {
            continue;
        }
        if entry(ui, share.icon(), label, shortcut) {
            picked = Some(MenuItem::Share(share));
        }
    }
    if clicked.is_video() && entry(ui, Icon::Film, "Save as GIF…", "") {
        picked = Some(MenuItem::SaveGif);
    }
    if entry(ui, Icon::FolderOpen, reveal_label(), "") {
        picked = Some(MenuItem::Reveal);
    }
    let (star, favourite) = if clicked.favourite {
        (Icon::StarOff, "Remove from favourites")
    } else {
        (Icon::Star, "Add to favourites")
    };
    if entry(ui, star, favourite, "F") {
        picked = Some(MenuItem::Favourite);
    }
    ui.separator();
    ui.menu_button(
        (icon(Icon::Folder), "Category"),
        |ui| match library_labels::category_menu(ui, labels, clicked.category) {
            Some(CategoryPick::Set(c)) => picked = Some(MenuItem::Category(c)),
            Some(CategoryPick::New) => picked = Some(MenuItem::NewCategory),
            None => {}
        },
    );
    if entry(ui, Icon::Tag, "Tags…", "T") {
        picked = Some(MenuItem::Tags);
    }
    ui.separator();
    if entry(ui, Icon::Trash2, "Delete…", "Del") {
        picked = Some(MenuItem::Delete);
    }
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
    if !files.is_empty() {
        in_background(move || reveal_blocking(&files));
    }
}

/// Opens `folder` in the system file manager, and makes it if it isn't there.
/// Runs in the background; failures are only logged.
pub fn open_folder(folder: PathBuf) {
    in_background(move || {
        std::fs::create_dir_all(&folder)?;
        open_blocking(&folder)
    });
}

/// Opens `video` in the player the system has for it. Runs in the background;
/// `on_failure` is told why if that isn't possible.
pub fn play(video: PathBuf, on_failure: impl FnOnce(String) + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("play".into())
        .spawn(move || {
            // Doesn't wait for the player to end.
            let result = if video.is_file() {
                open::that_detached(&video)
            } else {
                Err(std::io::Error::other("the file is gone"))
            };
            if let Err(e) = result {
                on_failure(e.to_string());
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not open a video");
    }
}

fn in_background(show: impl FnOnce() -> std::io::Result<()> + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("reveal".into())
        .spawn(move || {
            if let Err(e) = show() {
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
            "{} failed: {status}",
            command.get_program().display()
        )))
    }
}

#[cfg(target_os = "macos")]
fn reveal_blocking(files: &[PathBuf]) -> std::io::Result<()> {
    run(std::process::Command::new("open").arg("-R").args(files))
}

#[cfg(target_os = "macos")]
fn open_blocking(folder: &Path) -> std::io::Result<()> {
    run(std::process::Command::new("open").arg(folder))
}

#[cfg(windows)]
fn open_blocking(folder: &Path) -> std::io::Result<()> {
    // Its exit code is 1 even when it worked, so it isn't checked.
    std::process::Command::new("explorer")
        .arg(folder)
        .status()?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn open_blocking(folder: &Path) -> std::io::Result<()> {
    run(std::process::Command::new("xdg-open").arg(folder))
}

#[cfg(windows)]
fn reveal_blocking(files: &[PathBuf]) -> std::io::Result<()> {
    // Explorer selects one file per window; show the first. Its exit code
    // is 1 even when it worked, so it isn't checked.
    use std::os::windows::process::CommandExt as _;
    std::process::Command::new("explorer")
        .raw_arg(select_arg(&files[0]))
        .status()?;
    Ok(())
}

/// Explorer's argument for selecting `file`. Only the path may be quoted:
/// `Command::arg` would quote all of it when the path has a space, and then
/// Explorer opens the Documents folder instead. It does that for paths with
/// forward slashes too.
#[cfg(windows)]
fn select_arg(file: &Path) -> std::ffi::OsString {
    let mut arg = std::ffi::OsString::from("/select,\"");
    // Collecting the components turns every separator into a backslash.
    arg.push(file.components().collect::<PathBuf>());
    arg.push("\"");
    arg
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
        open_blocking(files[0].parent().unwrap_or(Path::new("/")))?;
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn explorer_gets_only_the_path_quoted() {
        assert_eq!(
            select_arg(Path::new(r"C:\Users\A B/Pictures\x,y.png")),
            r#"/select,"C:\Users\A B\Pictures\x,y.png""#
        );
    }
}
