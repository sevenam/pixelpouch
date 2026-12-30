//! Persistent user settings, stored as TOML in the platform config directory.
//!
//! Loading never fails hard: a missing file yields defaults, and an unreadable or corrupt file is
//! moved aside (`settings.toml.bak`) and replaced by defaults, so the app always starts.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{APP_NAME, Error, Result};

/// Current on-disk schema version. Bump when a change needs an explicit migration.
pub const SETTINGS_VERSION: u32 = 2;

const FILE_NAME: &str = "settings.toml";

/// Image format used when saving captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    /// Lossless PNG (default).
    #[default]
    Png,
    /// Lossy JPEG.
    Jpeg,
    /// WebP (lossless).
    Webp,
}

impl ImageFormat {
    /// All formats, in display order.
    pub const ALL: [Self; 3] = [Self::Png, Self::Jpeg, Self::Webp];

    /// Human-readable label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WebP",
        }
    }

    /// File extension without the leading dot.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }
}

/// The colours of the windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Light or dark, whichever the system uses (default).
    #[default]
    System,
    /// Dark text on a light background.
    Light,
    /// Light text on a dark background.
    Dark,
}

impl Theme {
    /// All themes, in display order.
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// Human-readable label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "Same as the system",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// Global hotkey bindings, as accelerator strings (e.g. `"Ctrl+Shift+4"`).
///
/// An empty string means "unbound". Parsing and registration happen in the capture layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Start a region capture.
    pub capture_region: String,
    /// Capture the window under the cursor.
    pub capture_window: String,
    /// Capture the full screen.
    pub capture_fullscreen: String,
    /// Capture the last region again. Unbound at first, so that it doesn't
    /// take a combination from another app.
    pub capture_last_region: String,
    /// Record a region, a window or the full screen, or stop recording.
    /// Unbound at first, for the same reason.
    pub record_region: String,
    pub record_window: String,
    pub record_fullscreen: String,
    /// Windows: also start a region capture with the Print Screen key,
    /// taking it over from the Snipping Tool.
    pub print_screen: bool,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            capture_region: "Ctrl+Shift+4".to_owned(),
            capture_window: "Ctrl+Shift+5".to_owned(),
            capture_fullscreen: "Ctrl+Shift+3".to_owned(),
            capture_last_region: String::new(),
            record_region: String::new(),
            record_window: String::new(),
            record_fullscreen: String::new(),
            print_screen: false,
        }
    }
}

/// A rectangle on the screen, in the units monitors are laid out in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// The part of an area that is on one monitor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenPart {
    /// The monitor's name.
    pub monitor: String,
    /// Where the part is on the screen.
    pub area: ScreenArea,
}

/// The area that was selected last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRegion {
    pub area: ScreenArea,
    /// What each monitor showed of it, to notice when they have changed.
    pub parts: Vec<ScreenPart>,
}

/// How large the main window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSize {
    /// Without its frame, in points, when it isn't maximized.
    pub width: u32,
    pub height: u32,
    /// It fills the screen, and has the size above when that ends.
    pub maximized: bool,
}

impl Default for WindowSize {
    fn default() -> Self {
        Self {
            width: 1100,
            height: 720,
            maximized: true,
        }
    }
}

/// What happens around a capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)] // independent on/off user options
pub struct CaptureOptions {
    /// Include the mouse cursor in captures.
    pub include_cursor: bool,
    /// Copy the capture to the clipboard after saving it.
    pub copy_to_clipboard: bool,
    /// Open the capture in the editor after saving it.
    pub open_editor: bool,
    /// Region capture: capture as soon as the mouse button is released
    /// (default), instead of keeping the selection adjustable until Enter is pressed.
    pub confirm_on_release: bool,
    /// Briefly flash the captured area to show that the capture was taken.
    pub flash: bool,
    /// Seconds to wait before a capture, for getting the screen ready.
    pub delay: u32,
    /// Have what the computer plays in recordings.
    pub record_sound: bool,
    /// Have the microphone in recordings.
    pub record_microphone: bool,
}

impl CaptureOptions {
    /// The delays to choose from, in seconds.
    pub const DELAYS: [u32; 5] = [0, 1, 3, 5, 10];

    /// Human-readable label of a delay.
    #[must_use]
    pub fn delay_label(seconds: u32) -> String {
        match seconds {
            0 => "No delay".to_owned(),
            1 => "1 second".to_owned(),
            _ => format!("{seconds} seconds"),
        }
    }
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            include_cursor: false,
            copy_to_clipboard: true,
            open_editor: false,
            confirm_on_release: true,
            flash: true,
            delay: 0,
            record_sound: false,
            record_microphone: false,
        }
    }
}

/// What GIFs made from videos are like, as last chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GifOptions {
    /// Their width in pixels, unless the video is smaller; 0 for the size of
    /// the video.
    pub width: u32,
    /// Pictures a second; see [`GifOptions::rate`].
    pub rate: u32,
}

impl GifOptions {
    /// The widths to choose from, besides that of the video.
    pub const WIDTHS: [u32; 7] = [1920, 1280, 960, 800, 640, 480, 320];
    /// How many pictures a second to choose from. Some programs show GIFs
    /// with more than 25 too slowly.
    pub const RATES: [u32; 5] = [5, 10, 15, 20, 25];

    /// Pictures a second, brought into the range of [`GifOptions::RATES`].
    #[must_use]
    pub fn rate(&self) -> u32 {
        self.rate.clamp(5, 25)
    }

    /// The size of a GIF of a video that has this one.
    #[must_use]
    pub fn size(&self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.width == 0 || self.width >= width {
            return (width, height);
        }
        let scaled = u64::from(height) * u64::from(self.width) + u64::from(width) / 2;
        let height = u32::try_from(scaled / u64::from(width)).unwrap_or(u32::MAX);
        (self.width, height.max(1))
    }
}

impl Default for GifOptions {
    fn default() -> Self {
        Self {
            width: 800,
            rate: 10,
        }
    }
}

/// How videos are played, as last chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackOptions {
    /// How loud they are, in percent; see [`PlaybackOptions::loudness`].
    pub volume: u8,
    pub muted: bool,
}

impl PlaybackOptions {
    /// How loud they are to be now, from 0 to 1.
    #[must_use]
    pub fn loudness(&self) -> f32 {
        if self.muted {
            return 0.0;
        }
        // Ears notice changes less the louder it is.
        (f32::from(self.volume.min(100)) / 100.0).powi(2)
    }
}

impl Default for PlaybackOptions {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
        }
    }
}

/// What the library grid is ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    /// When the screenshot was taken (default).
    #[default]
    Captured,
    /// The application it was taken from.
    SourceApp,
    /// When it was last edited; one never edited counts as edited when it
    /// was taken.
    Edited,
    /// Its file name.
    Name,
    /// The size of its file.
    FileSize,
    /// The name of its category.
    Category,
}

impl SortBy {
    /// All orders, in display order.
    pub const ALL: [Self; 6] = [
        Self::Captured,
        Self::Category,
        Self::SourceApp,
        Self::Edited,
        Self::Name,
        Self::FileSize,
    ];

    /// Human-readable label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Captured => "Date taken",
            Self::SourceApp => "Source app",
            Self::Edited => "Last edited",
            Self::Name => "Name",
            Self::FileSize => "File size",
            Self::Category => "Category",
        }
    }

    /// The direction this order is usually wanted in: newest and largest
    /// first, names A to Z.
    #[must_use]
    pub fn descending_by_default(self) -> bool {
        matches!(self, Self::Captured | Self::Edited | Self::FileSize)
    }
}

/// How the library grid is split into groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    /// One run of screenshots, no headers (default).
    #[default]
    None,
    /// The day it was taken, in the local time zone.
    Day,
    /// The month it was taken, in the local time zone.
    Month,
    /// The application it was taken from.
    SourceApp,
    /// Its category.
    Category,
}

impl GroupBy {
    /// All groupings, in display order.
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Day,
        Self::Month,
        Self::Category,
        Self::SourceApp,
    ];

    /// Human-readable label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Day => "Day",
            Self::Month => "Month",
            Self::SourceApp => "Source app",
            Self::Category => "Category",
        }
    }
}

/// Reads a value, or its default if it isn't one this build knows (an
/// order added by a newer PixelPouch), rather than calling the whole file
/// corrupt.
fn known_or_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = toml::Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

/// How the library is browsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibraryView {
    /// Width of a grid thumbnail, in points; see [`LibraryView::THUMBNAIL_SIZES`].
    pub thumbnail_size: u32,
    /// The editor shows its details panel.
    pub show_details: bool,
    /// The editor shows the newest screenshots at its bottom.
    pub show_recent: bool,
    /// What the grid is ordered by.
    #[serde(deserialize_with = "known_or_default")]
    pub sort: SortBy,
    /// Largest, newest or Z first.
    pub descending: bool,
    /// How the grid is grouped.
    #[serde(deserialize_with = "known_or_default")]
    pub group: GroupBy,
}

impl LibraryView {
    /// The range the thumbnail size can be set in.
    pub const THUMBNAIL_SIZES: std::ops::RangeInclusive<u32> = 96..=384;

    /// The thumbnail size, brought into [`LibraryView::THUMBNAIL_SIZES`].
    #[must_use]
    pub fn thumbnail_size(&self) -> u32 {
        self.thumbnail_size
            .clamp(*Self::THUMBNAIL_SIZES.start(), *Self::THUMBNAIL_SIZES.end())
    }
}

impl Default for LibraryView {
    fn default() -> Self {
        Self {
            thumbnail_size: 176,
            show_details: true,
            show_recent: true,
            sort: SortBy::default(),
            descending: true,
            group: GroupBy::default(),
        }
    }
}

/// How new annotations look, as last chosen in the editor.
///
/// Sizes are in pixels of the screenshot, colours `#rrggbb` or `#rrggbbaa`.
/// `None` is what was never chosen; the editor picks something then, by the
/// size of the screenshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnnotationLooks {
    /// Of lines and letters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Width of lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    /// Arrowheads are two lines instead of a solid triangle.
    pub open_head: bool,
    /// Arrows have a head at both ends.
    pub double_head: bool,
    /// The colour boxes are filled with, if they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<String>,
    /// How round the corners of boxes are.
    pub corner: u16,
    /// The colour of highlights.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight: Option<String>,
    /// The squares of pixelated areas.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<u16>,
    /// Font size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_size: Option<u16>,
    /// Text is bold.
    pub bold: bool,
    /// The colour of the line around letters, if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_outline: Option<String>,
    /// The colour of the box behind text, if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_background: Option<String>,
}

/// All user settings.
#[allow(clippy::struct_excessive_bools)] // unrelated switches
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Schema version of the file this was loaded from.
    pub version: u32,
    /// Folder holding the screenshot library.
    pub library_dir: PathBuf,
    /// The library folder that was open last. If that is this one and it is
    /// gone, its drive may not be connected, so no new library is made there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_library: Option<PathBuf>,
    /// The screenshot that was in the editor last, as its path in the
    /// library, to open there again at the next start.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_viewed: Option<String>,
    /// The area that was selected last, to capture it again.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_or_default"
    )]
    pub last_region: Option<LastRegion>,
    /// How large the main window was last, to open it like that again.
    #[serde(deserialize_with = "known_or_default")]
    pub window: WindowSize,
    /// macOS was asked to let PixelPouch record the screen. It shows its own
    /// dialog about that the first time only.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub screen_access_asked: bool,
    /// The colours of the windows.
    #[serde(deserialize_with = "known_or_default")]
    pub theme: Theme,
    /// Format for newly saved captures.
    pub image_format: ImageFormat,
    /// Global hotkeys.
    pub hotkeys: Hotkeys,
    /// Launch PixelPouch when the user logs in.
    pub start_with_os: bool,
    /// Look for a newer version once a day.
    pub check_for_updates: bool,
    /// Recognise the text in screenshots, so they can be found by it.
    pub recognize_text: bool,
    /// Capture behaviour.
    pub capture: CaptureOptions,
    /// Library browsing.
    pub library: LibraryView,
    /// How new annotations look.
    pub annotations: AnnotationLooks,
    /// What GIFs are like.
    #[serde(deserialize_with = "known_or_default")]
    pub gif: GifOptions,
    /// How videos are played.
    #[serde(deserialize_with = "known_or_default")]
    pub playback: PlaybackOptions,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            library_dir: default_library_dir(),
            last_library: None,
            last_viewed: None,
            last_region: None,
            window: WindowSize::default(),
            screen_access_asked: false,
            theme: Theme::default(),
            image_format: ImageFormat::default(),
            hotkeys: Hotkeys::default(),
            start_with_os: false,
            check_for_updates: true,
            recognize_text: true,
            capture: CaptureOptions::default(),
            library: LibraryView::default(),
            annotations: AnnotationLooks::default(),
            gif: GifOptions::default(),
            playback: PlaybackOptions::default(),
        }
    }
}

impl Settings {
    /// Parses settings from TOML, filling in defaults for missing fields and migrating old
    /// schema versions.
    pub fn from_toml(text: &str) -> Result<Self> {
        let mut settings: Self = toml::from_str(text)?;
        settings.migrate();
        Ok(settings)
    }

    /// Serialises settings to TOML.
    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Upgrades settings loaded from an older schema to [`SETTINGS_VERSION`].
    fn migrate(&mut self) {
        if self.version > SETTINGS_VERSION {
            tracing::warn!(
                found = self.version,
                supported = SETTINGS_VERSION,
                "settings file is from a newer PixelPouch; unknown fields are ignored"
            );
        }
        if self.version < 2 {
            // Version 2 turned this on by default. Version 1 files always contain the old default,
            // so `false` there doesn't mean the user chose it.
            self.capture.confirm_on_release = true;
        }
        self.version = SETTINGS_VERSION;
    }
}

/// Default library folder: `<Pictures>/PixelPouch`, falling back to the home directory and
/// finally the current directory.
#[must_use]
pub fn default_library_dir() -> PathBuf {
    let base = directories::UserDirs::new().and_then(|dirs| {
        dirs.picture_dir()
            .map(Path::to_path_buf)
            .or_else(|| Some(dirs.home_dir().to_path_buf()))
    });
    base.unwrap_or_default().join(APP_NAME)
}

/// Loads and saves [`Settings`] at a fixed path.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    /// Store at the platform config directory (e.g. `%APPDATA%\PixelPouch\config\settings.toml`
    /// on Windows, `~/.config/pixelpouch/settings.toml` on Linux).
    pub fn platform() -> Result<Self> {
        let dirs = directories::ProjectDirs::from("", "", APP_NAME).ok_or(Error::NoConfigDir)?;
        Ok(Self::at(dirs.config_dir().join(FILE_NAME)))
    }

    /// Store at an explicit file path.
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Path of the settings file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads settings; the defaults if there is no file yet. Unlike
    /// [`Self::load_or_default`], fails on a corrupt file and leaves it alone.
    pub fn load(&self) -> Result<Settings> {
        match fs::read_to_string(&self.path) {
            Ok(text) => Settings::from_toml(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Loads settings, falling back to defaults when the file is missing or corrupt.
    ///
    /// A corrupt file is renamed to `settings.toml.bak` so the user's data isn't lost and the
    /// next save doesn't overwrite it silently.
    #[must_use]
    pub fn load_or_default(&self) -> Settings {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(path = %self.path.display(), "no settings file, using defaults");
                return Settings::default();
            }
            Err(e) => {
                tracing::warn!(path = %self.path.display(), error = %e, "cannot read settings, using defaults");
                return Settings::default();
            }
        };

        match Settings::from_toml(&text) {
            Ok(settings) => settings,
            Err(e) => {
                let backup = self.backup_path();
                tracing::warn!(
                    path = %self.path.display(),
                    backup = %backup.display(),
                    error = %e,
                    "corrupt settings file, moved aside and using defaults"
                );
                if let Err(e) = fs::rename(&self.path, &backup) {
                    tracing::warn!(error = %e, "failed to back up corrupt settings file");
                }
                Settings::default()
            }
        }
    }

    /// Saves settings atomically (write to a temp file, then rename over the old one).
    pub fn save(&self, settings: &Settings) -> Result<()> {
        let text = settings.to_toml()?;
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("toml.tmp");
        {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    fn backup_path(&self) -> PathBuf {
        self.path.with_extension("toml.bak")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, SettingsStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = SettingsStore::at(dir.path().join("nested").join(FILE_NAME));
        (dir, store)
    }

    #[test]
    fn missing_file_gives_defaults() {
        let (_dir, store) = store();
        assert_eq!(store.load_or_default(), Settings::default());
    }

    #[test]
    fn round_trips_through_disk() {
        let (_dir, store) = store();
        let settings = Settings {
            library_dir: PathBuf::from("/tmp/shots"),
            theme: Theme::Light,
            image_format: ImageFormat::Jpeg,
            start_with_os: true,
            hotkeys: Hotkeys {
                capture_region: "Alt+R".to_owned(),
                capture_last_region: "Alt+L".to_owned(),
                ..Hotkeys::default()
            },
            last_region: Some(LastRegion {
                area: ScreenArea {
                    x: -20,
                    y: 10,
                    width: 300,
                    height: 200,
                },
                parts: vec![ScreenPart {
                    monitor: "DP-1".to_owned(),
                    area: ScreenArea {
                        x: 0,
                        y: 10,
                        width: 280,
                        height: 200,
                    },
                }],
            }),
            window: WindowSize {
                width: 900,
                height: 600,
                maximized: false,
            },
            capture: CaptureOptions {
                include_cursor: true,
                copy_to_clipboard: false,
                open_editor: true,
                confirm_on_release: false,
                flash: false,
                delay: 5,
                record_sound: true,
                record_microphone: true,
            },
            library: LibraryView {
                thumbnail_size: 240,
                show_details: false,
                show_recent: false,
                sort: SortBy::FileSize,
                descending: false,
                group: GroupBy::Month,
            },
            annotations: AnnotationLooks {
                color: Some("#2f80ed".to_owned()),
                width: Some(9),
                bold: true,
                ..AnnotationLooks::default()
            },
            ..Settings::default()
        };
        store.save(&settings).expect("save");
        assert_eq!(store.load_or_default(), settings);
    }

    #[test]
    fn corrupt_file_falls_back_and_is_backed_up() {
        let (_dir, store) = store();
        fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
        fs::write(store.path(), "this is = = not toml").expect("write");

        assert_eq!(store.load_or_default(), Settings::default());
        assert!(!store.path().exists());
        assert!(store.backup_path().exists());
    }

    #[test]
    fn wrong_types_count_as_corrupt() {
        let (_dir, store) = store();
        fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
        fs::write(store.path(), "image_format = 42").expect("write");
        assert_eq!(store.load_or_default(), Settings::default());
    }

    #[test]
    fn missing_fields_use_defaults() {
        let settings = Settings::from_toml("start_with_os = true\n[capture]\nopen_editor = true\n")
            .expect("parse");
        assert!(settings.start_with_os);
        assert!(settings.capture.open_editor);
        assert_eq!(
            settings.capture.copy_to_clipboard,
            CaptureOptions::default().copy_to_clipboard
        );
        assert_eq!(settings.hotkeys, Hotkeys::default());
        assert_eq!(settings.version, SETTINGS_VERSION);
    }

    #[test]
    fn version_1_files_get_confirm_on_release_turned_on_once() {
        let old = "version = 1\n[capture]\nopen_editor = true\nconfirm_on_release = false\n";
        let mut settings = Settings::from_toml(old).expect("parse");
        assert!(settings.capture.confirm_on_release);
        assert!(settings.capture.open_editor, "other options are kept");
        assert_eq!(settings.version, SETTINGS_VERSION);

        // Turning it off afterwards sticks.
        settings.capture.confirm_on_release = false;
        let saved = settings.to_toml().expect("serialise");
        let reloaded = Settings::from_toml(&saved).expect("parse");
        assert!(!reloaded.capture.confirm_on_release);
    }

    #[test]
    fn the_window_is_maximized_until_its_size_is_known() {
        for text in ["", "window = 5\n", "[window]\nwidth = -3\n"] {
            let settings = Settings::from_toml(text).expect("parse");
            assert_eq!(settings.window, WindowSize::default());
            assert!(settings.window.maximized);
        }
    }

    #[test]
    fn a_strange_last_region_is_forgotten() {
        let settings =
            Settings::from_toml("start_with_os = true\nlast_region = \"left\"\n").expect("parse");
        assert!(settings.start_with_os, "the rest of the file is kept");
        assert_eq!(settings.last_region, None);
    }

    #[test]
    fn newer_version_is_tolerated() {
        let settings = Settings::from_toml("version = 99\nfuture_option = 1\n").expect("parse");
        assert_eq!(settings.version, SETTINGS_VERSION);
    }

    #[test]
    fn thumbnail_size_is_kept_in_range() {
        let settings = Settings::from_toml("[library]\nthumbnail_size = 5000\n").expect("parse");
        assert_eq!(settings.library.thumbnail_size(), 384);
        assert!(settings.library.show_details);
        assert!(settings.library.show_recent);
    }

    #[test]
    fn videos_are_as_loud_as_chosen() {
        let playback = PlaybackOptions::default();
        assert!((playback.loudness() - 1.0).abs() < 1e-6);
        let loudness = |volume, muted| PlaybackOptions { volume, muted }.loudness();
        assert!((loudness(50, false) - 0.25).abs() < 1e-6);
        assert!((loudness(250, false) - 1.0).abs() < 1e-6, "never louder");
        assert!(loudness(100, true) < 1e-6 && loudness(0, false) < 1e-6);
    }

    #[test]
    fn gifs_keep_the_shape_of_the_video() {
        let gif = GifOptions::default();
        assert_eq!(gif.size((1920, 1080)), (800, 450));
        assert_eq!(gif.size((640, 480)), (640, 480), "never larger");
        assert_eq!(gif.size((3000, 1)), (800, 1));
        let own = GifOptions { width: 0, rate: 90 };
        assert_eq!(own.size((1920, 1080)), (1920, 1080));
        assert_eq!(own.rate(), 25);
    }

    #[test]
    fn unknown_sort_and_group_fall_back_to_defaults() {
        let settings = Settings::from_toml(
            "start_with_os = true\n[library]\nsort = \"colour\"\ngroup = 7\ndescending = false\n",
        )
        .expect("parse");
        assert!(settings.start_with_os, "the rest of the file is kept");
        assert_eq!(settings.library.sort, SortBy::Captured);
        assert_eq!(settings.library.group, GroupBy::None);
        assert!(!settings.library.descending);
        let settings = Settings::from_toml("[library]\nsort = \"source_app\"\ngroup = \"day\"\n")
            .expect("parse");
        assert_eq!(settings.library.sort, SortBy::SourceApp);
        assert_eq!(settings.library.group, GroupBy::Day);
        let settings =
            Settings::from_toml("[library]\nsort = \"category\"\ngroup = \"category\"\n")
                .expect("parse");
        assert_eq!(settings.library.sort, SortBy::Category);
        assert_eq!(settings.library.group, GroupBy::Category);
    }

    #[test]
    fn theme_follows_the_system_unless_chosen() {
        let theme = |text| Settings::from_toml(text).expect("parse").theme;
        assert_eq!(theme("start_with_os = true\n"), Theme::System);
        assert_eq!(theme("theme = \"light\"\n"), Theme::Light);
        assert_eq!(theme("theme = \"dark\"\n"), Theme::Dark);
        assert_eq!(theme("theme = \"sepia\"\n"), Theme::System);
    }

    #[test]
    fn default_library_dir_ends_with_app_name() {
        assert!(default_library_dir().ends_with(APP_NAME));
    }
}
