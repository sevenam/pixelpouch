//! Getting screenshots, and videos, out of PixelPouch as files (#24): copied, saved
//! elsewhere, or dragged into another app.
//!
//! Such a file shows the annotations, and is cropped. The one in the library
//! isn't, so an annotated or cropped screenshot gets a copy that is, in a
//! cache folder outside the library. Whatever was pasted may still refer to
//! it, so it is kept for some days.

use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use eframe::egui;
use pixelpouch_core::settings::ImageFormat;
use pixelpouch_library::image::{Rgba, RgbaImage};
use pixelpouch_library::{Library, Screenshot, layout, png, thumbs};

use crate::events::{Event, EventSender};
use crate::icons::Icon;

/// Saves a copy somewhere.
pub const SAVE_AS: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);

/// How long annotated copies are kept.
const KEEP: Duration = Duration::from_hours(7 * 24);
/// Whether images can be dragged into other apps.
pub const CAN_DRAG: bool = cfg!(any(windows, target_os = "macos"));
/// The longest side of the picture shown while dragging one, in pixels.
#[cfg(any(windows, target_os = "macos"))]
const PREVIEW: u32 = 160;

/// A way to get screenshots out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Share {
    /// Copy the image, or several as files.
    Copy,
    CopyFile,
    CopyPath,
    /// Asks where to.
    SaveAs,
}

impl Share {
    pub fn icon(self) -> Icon {
        match self {
            Self::Copy => Icon::Copy,
            Self::CopyFile => Icon::Files,
            Self::CopyPath => Icon::Link,
            Self::SaveAs => Icon::Save,
        }
    }
}

/// A screenshot to get out.
#[derive(Debug, Clone)]
pub struct Item {
    /// Its file in the library.
    file: PathBuf,
    /// When it was annotated or cropped; `None` if the file shows all there is.
    edited_at: Option<SystemTime>,
    /// What it looks like, if that is known already.
    image: Option<RgbaImage>,
}

impl Item {
    pub fn new(library: &Library, screenshot: &Screenshot) -> Self {
        Self {
            file: library.file_path(screenshot),
            edited_at: screenshot.edited_at,
            image: None,
        }
    }

    /// What is at `file`, as it is.
    pub fn unedited(file: PathBuf) -> Self {
        Self {
            file,
            edited_at: None,
            image: None,
        }
    }

    /// The screenshot at `file` as it is in the editor, which may not be
    /// saved yet: it looks like `image`, and may be `annotated` or cropped.
    pub fn edited(file: PathBuf, annotated: bool, image: RgbaImage) -> Self {
        Self {
            file,
            edited_at: annotated.then(SystemTime::now),
            image: Some(image),
        }
    }

    /// Whether it is a video, which only goes out as the file it is.
    pub fn is_video(&self) -> bool {
        let name = self.file.file_name().unwrap_or_default();
        layout::is_video_name(&name.to_string_lossy())
    }

    /// The extension of its file.
    fn extension(&self) -> &str {
        let extension = self.file.extension();
        extension.and_then(|e| e.to_str()).unwrap_or_default()
    }

    /// What it looks like.
    pub fn render(&self) -> Result<Cow<'_, RgbaImage>, String> {
        match &self.image {
            Some(image) => Ok(Cow::Borrowed(image)),
            None => thumbs::render_source(&self.file)
                .map(Cow::Owned)
                .map_err(|e| e.to_string()),
        }
    }

    fn png(&self) -> Result<Vec<u8>, String> {
        let image = self.render()?;
        png::encode_fast(&image).map_err(|e| e.to_string())
    }

    /// Its file name, without the extension.
    fn stem(&self) -> String {
        self.file
            .file_stem()
            .map_or_else(|| "screenshot".into(), |s| s.to_string_lossy().into_owned())
    }

    /// A file that shows it with its annotations: its own if it has none,
    /// else a copy in `cache`, made if it isn't there already.
    pub fn to_file(&self, cache: &Path) -> Result<PathBuf, String> {
        let Some(edited_at) = self.edited_at else {
            return if self.file.is_file() {
                Ok(self.file.clone())
            } else {
                Err(format!("{} is gone", self.file.display()))
            };
        };
        let since = edited_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        // A folder for each, so that the file can have a name to recognise.
        let copy = cache
            .join(format!("{:016x}-{}", hash(&self.file), since.as_millis()))
            .join(format!("{}.png", self.stem()));
        if !copy.is_file() {
            let bytes = self.png()?;
            write(&copy, &bytes).map_err(|e| e.to_string())?;
        }
        Ok(copy)
    }
}

/// Tells the paths of screenshots apart.
fn hash(path: &Path) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

/// Writes a file, instead of any that is there, which stays as it is if this
/// fails.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_with(path, |to| fs::write(to, bytes))
}

/// [`write`], where `make` makes the file.
pub fn write_with(path: &Path, make: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".pixelpouch-{}-{n}.part", std::process::id()));
    let result = make(&tmp).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Where annotated copies go. `None` if the system has no place for them.
pub fn cache_dir() -> Option<PathBuf> {
    let dirs = directories::ProjectDirs::from("", "", pixelpouch_core::APP_NAME)?;
    Some(dirs.cache_dir().join("copies"))
}

/// Makes a new, empty folder there, to remove once it isn't needed any more.
/// [`clean_up`] removes what a crash leaves behind.
pub fn cache_folder() -> io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let cache = cache_dir().ok_or_else(|| io::Error::other("there is no cache folder"))?;
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let folder = cache.join(format!("{}-{n}", std::process::id()));
    if folder.exists() {
        // Of an earlier process with this number.
        fs::remove_dir_all(&folder)?;
    }
    fs::create_dir_all(&folder)?;
    Ok(folder)
}

/// Removes the copies nobody is likely to need any more, in the background.
pub fn clean_up() {
    let Some(cache) = cache_dir() else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("clean-up".into())
        .spawn(move || remove_older(&cache, KEEP));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not remove old copies");
    }
}

fn remove_older(cache: &Path, keep: Duration) {
    // There is no folder until something was copied.
    let Ok(entries) = fs::read_dir(cache) else {
        return;
    };
    for entry in entries.flatten() {
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|at| at.elapsed().unwrap_or_default());
        if age.is_ok_and(|age| age > keep)
            && let Err(e) = fs::remove_dir_all(entry.path())
        {
            tracing::debug!(error = %e, path = %entry.path().display(), "could not remove a copy");
        }
    }
}

/// What came of something done in the background.
#[derive(Debug)]
pub enum Done {
    /// These are ready to be put on the clipboard, as files or, with
    /// `as_text`, as their paths.
    Files {
        files: Vec<PathBuf>,
        videos: usize,
        as_text: bool,
    },
    /// Saved this many, the first of them here.
    Saved {
        count: usize,
        videos: usize,
        first: PathBuf,
    },
    /// What to say instead.
    Failed(String),
}

fn in_background(sender: &EventSender, work: impl FnOnce() -> Done + Send + 'static) {
    let to = sender.clone();
    let spawned = std::thread::Builder::new()
        .name("share".into())
        .spawn(move || to.send(Event::Shared(work())));
    if let Err(e) = spawned {
        sender.send(Event::Shared(Done::Failed(format!("Could not copy: {e}"))));
    }
}

/// Finds or makes the files for `items`; they arrive as [`Done::Files`].
pub fn prepare_files(sender: &EventSender, items: Vec<Item>, as_text: bool) {
    in_background(sender, move || {
        let Some(cache) = cache_dir() else {
            return Done::Failed("Could not copy: there is no cache folder".into());
        };
        match items.iter().map(|i| i.to_file(&cache)).collect() {
            Ok(files) => Done::Files {
                files,
                videos: videos(&items),
                as_text,
            },
            Err(e) => Done::Failed(format!("Could not copy: {e}")),
        }
    });
}

fn videos(items: &[Item]) -> usize {
    items.iter().filter(|i| i.is_video()).count()
}

/// Where to save copies. The format is for images only.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    File(PathBuf, ImageFormat),
    /// Under their own names, in this format.
    Folder(PathBuf, ImageFormat),
}

/// Asks where to save `items`, and does so in the background. `format` is
/// the one offered first.
pub fn save_as(sender: &EventSender, items: Vec<Item>, format: ImageFormat) {
    let target = match items.as_slice() {
        [] => return,
        [video] if video.is_video() => {
            let extension = video.extension();
            rfd::FileDialog::new()
                .set_title("Save a copy")
                .set_file_name(format!("{}.{extension}", video.stem()))
                .add_filter("Video", &[extension])
                .save_file()
                .map(|path| {
                    let has_it = path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case(extension));
                    let path = if has_it {
                        path
                    } else {
                        with_extension(&path, extension)
                    };
                    Target::File(path, format)
                })
        }
        [one] => {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save a copy")
                .set_file_name(format!("{}.{}", one.stem(), format.extension()));
            let others = ImageFormat::ALL.into_iter().filter(|f| *f != format);
            for f in std::iter::once(format).chain(others) {
                dialog = dialog.add_filter(f.label(), extensions(f));
            }
            dialog.save_file().map(|path| match format_of(&path) {
                Some(format) => Target::File(path, format),
                None => Target::File(with_extension(&path, format.extension()), format),
            })
        }
        _ => rfd::FileDialog::new()
            .set_title(format!("Save {} copies in a folder", items.len()))
            .pick_folder()
            .map(|dir| Target::Folder(dir, format)),
    };
    // Otherwise it was cancelled.
    if let Some(target) = target {
        in_background(sender, move || match save(&items, &target) {
            Ok(first) => Done::Saved {
                count: items.len(),
                videos: videos(&items),
                first,
            },
            Err(e) => Done::Failed(format!("Could not save: {e}")),
        });
    }
}

/// The extensions files of a format have, the usual one first.
fn extensions(format: ImageFormat) -> &'static [&'static str] {
    match format {
        ImageFormat::Png => &["png"],
        ImageFormat::Jpeg => &["jpg", "jpeg"],
        ImageFormat::Webp => &["webp"],
    }
}

/// The format a file name asks for.
fn format_of(path: &Path) -> Option<ImageFormat> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    ImageFormat::ALL
        .into_iter()
        .find(|f| extensions(*f).contains(&extension.as_str()))
}

/// `path` with an extension at its end, also if it seems to have another.
/// The dialog didn't ask about replacing that file, so it is one that
/// doesn't exist yet.
pub fn with_extension(path: &Path, extension: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    unused(path.parent().unwrap_or(Path::new("")), &name, extension)
}

/// A file in `dir` that doesn't exist yet, called `stem` or nearly so.
fn unused(dir: &Path, stem: &str, extension: &str) -> PathBuf {
    let mut path = dir.join(format!("{stem}.{extension}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}).{extension}"));
        n += 1;
    }
    path
}

/// Saves copies, and returns where the first one is.
fn save(items: &[Item], target: &Target) -> Result<PathBuf, String> {
    let mut first = None;
    for item in items {
        let (path, format) = match target {
            Target::File(path, format) => (path.clone(), *format),
            Target::Folder(dir, format) => {
                let extension = if item.is_video() {
                    item.extension()
                } else {
                    format.extension()
                };
                (unused(dir, &item.stem(), extension), *format)
            }
        };
        // What the library has is as it was taken, for good.
        if let (Ok(to), Ok(own)) = (path.canonicalize(), item.file.canonicalize())
            && to == own
        {
            return Err("that is the file in the library itself; pick another name".into());
        }
        let written = if item.is_video() {
            write_with(&path, |to| fs::copy(&item.file, to).map(|_| ()))
        } else {
            write(&path, &encode(item.render()?.into_owned(), format)?)
        };
        written.map_err(|e| {
            tracing::warn!(error = %e, "could not write a copy");
            format!("{}: {e}", path.display())
        })?;
        first.get_or_insert(path);
    }
    first.ok_or_else(|| "there is nothing to save".into())
}

fn encode(mut image: RgbaImage, format: ImageFormat) -> Result<Vec<u8>, String> {
    if format == ImageFormat::Jpeg {
        // It has no transparency; what is below would show in any colour.
        for p in image.pixels_mut() {
            *p = on_white(*p);
        }
    }
    layout::encode(&image, format).map_err(|e| e.to_string())
}

fn on_white(color: Rgba<u8>) -> Rgba<u8> {
    let Rgba([.., alpha]) = color;
    let alpha = u32::from(alpha);
    let mut mixed = Rgba(color.0.map(|c| {
        #[allow(clippy::cast_possible_truncation)] // a mean of bytes
        let mixed = ((u32::from(c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        mixed
    }));
    mixed[3] = u8::MAX;
    mixed
}

/// Lets the user drop `item` in another app, as a file. The mouse button has
/// to be down. On Windows this returns once it is up again.
#[cfg(any(windows, target_os = "macos"))]
pub fn drag(frame: &eframe::Frame, item: &Item) -> Result<(), String> {
    let cache = cache_dir().ok_or("there is no cache folder")?;
    let file = item.to_file(&cache)?;
    let image = item.render()?;
    let preview = thumbs::downscale(&image, PREVIEW)
        .and_then(|small| png::encode_fast(&small))
        .map_err(|e| e.to_string())?;
    drag::start_drag(
        frame,
        drag::DragItem::Files(vec![file]),
        drag::Image::Raw(preview),
        |result, _| tracing::debug!(?result, "dragged out"),
        drag::Options::default(),
    )
    .map_err(|e| e.to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn drag(_frame: &eframe::Frame, _item: &Item) -> Result<(), String> {
    Err("this isn't possible on this system".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgba<u8> = Rgba([200, 0, 0, 255]);
    const BLUE: Rgba<u8> = Rgba([0, 0, 200, 255]);

    /// A screenshot file, all red.
    fn original(dir: &Path) -> PathBuf {
        let file = dir.join("2026-12-22_App.png");
        RgbaImage::from_pixel(8, 6, RED).save(&file).expect("save");
        file
    }

    fn blue() -> RgbaImage {
        RgbaImage::from_pixel(8, 6, BLUE)
    }

    #[test]
    fn a_file_shows_the_annotations() {
        let dir = tempfile::tempdir().expect("a folder");
        let cache = dir.path().join("cache");
        let file = original(dir.path());

        // Without any, the screenshot's own file does.
        let plain = Item::edited(file.clone(), false, blue());
        assert_eq!(plain.to_file(&cache), Ok(file.clone()));
        assert!(!cache.exists());

        let edited = Item::edited(file.clone(), true, blue());
        let copy = edited.to_file(&cache).expect("a copy");
        assert!(copy.starts_with(&cache));
        assert_eq!(copy.file_name(), file.file_name());
        assert_eq!(thumbs::read_image(&copy).expect("read"), blue());
        // The same one again, until it is edited again.
        assert_eq!(edited.to_file(&cache), Ok(copy.clone()));
        let mut later = edited;
        later.edited_at = later.edited_at.map(|t| t + Duration::from_secs(1));
        assert_ne!(later.to_file(&cache), Ok(copy));
        assert_eq!(
            thumbs::read_image(&file).expect("read").get_pixel(0, 0),
            &RED
        );
    }

    #[test]
    fn a_missing_file_is_not_copied() {
        let dir = tempfile::tempdir().expect("a folder");
        let gone = Item::edited(dir.path().join("gone.png"), false, blue());
        assert!(gone.to_file(dir.path()).is_err());
    }

    #[test]
    fn only_old_copies_are_removed() {
        let dir = tempfile::tempdir().expect("a folder");
        let copy = Item::edited(original(dir.path()), true, blue())
            .to_file(&dir.path().join("cache"))
            .expect("a copy");
        remove_older(&dir.path().join("cache"), Duration::from_mins(1));
        assert!(copy.exists());
        std::thread::sleep(Duration::from_millis(20));
        remove_older(&dir.path().join("cache"), Duration::ZERO);
        assert!(!copy.exists());
    }

    #[test]
    fn copies_are_saved_in_every_format() {
        let dir = tempfile::tempdir().expect("a folder");
        let item = Item::edited(original(dir.path()), true, blue());
        for format in ImageFormat::ALL {
            let to = dir.path().join(format!("out.{}", format.extension()));
            assert_eq!(format_of(&to), Some(format));
            let target = Target::File(to.clone(), format);
            assert_eq!(save(std::slice::from_ref(&item), &target), Ok(to.clone()));
            let Rgba([r, g, b, _]) = *thumbs::read_image(&to).expect("read").get_pixel(3, 3);
            assert!(
                r < 8 && g < 8 && b.abs_diff(200) < 8,
                "{format:?}: {r} {g} {b}"
            );
        }
    }

    #[test]
    fn the_screenshot_itself_is_not_replaced() {
        let dir = tempfile::tempdir().expect("a folder");
        let file = original(dir.path());
        let item = Item::edited(file.clone(), true, blue());
        let target = Target::File(file.clone(), ImageFormat::Png);
        assert!(save(&[item], &target).is_err());
        assert_eq!(
            thumbs::read_image(&file).expect("read").get_pixel(0, 0),
            &RED
        );
    }

    #[test]
    fn several_are_saved_side_by_side() {
        let dir = tempfile::tempdir().expect("a folder");
        let item = Item::edited(original(dir.path()), true, blue());
        let out = dir.path().join("out");
        fs::create_dir(&out).expect("a folder");
        let target = Target::Folder(out.clone(), ImageFormat::Png);
        save(&[item.clone(), item], &target).expect("save");
        assert!(out.join("2026-12-22_App.png").is_file());
        assert!(out.join("2026-12-22_App (2).png").is_file());
    }

    #[test]
    fn videos_are_saved_as_they_are() {
        let dir = tempfile::tempdir().expect("a folder");
        let file = dir.path().join("talk.MP4");
        fs::write(&file, "a video").expect("write");
        let video = Item {
            file: file.clone(),
            edited_at: None,
            image: None,
        };
        let picture = Item::edited(original(dir.path()), true, blue());
        assert!(video.is_video() && !picture.is_video());
        assert_eq!(videos(&[video.clone(), picture.clone()]), 1);
        let out = dir.path().join("out");
        let target = Target::Folder(out.clone(), ImageFormat::Webp);
        save(&[video.clone(), picture], &target).expect("save");
        assert_eq!(fs::read(out.join("talk.MP4")).expect("read"), b"a video");
        assert!(out.join("2026-12-22_App.webp").is_file());

        let target = Target::File(file.clone(), ImageFormat::Png);
        assert!(save(&[video], &target).is_err(), "it is the same file");
        assert_eq!(fs::read(&file).expect("read"), b"a video");
    }

    #[test]
    fn a_name_without_an_extension_gets_one() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("v1.2");
        assert_eq!(format_of(&path), None);
        let with = with_extension(&path, "webp");
        assert_eq!(with, dir.path().join("v1.2.webp"));
        fs::write(&with, "x").expect("write");
        assert_eq!(
            with_extension(&path, "webp"),
            dir.path().join("v1.2 (2).webp")
        );
        assert_eq!(format_of(Path::new("a.JPEG")), Some(ImageFormat::Jpeg));
    }

    #[test]
    fn what_is_see_through_gets_white_in_a_jpeg() {
        assert_eq!(on_white(Rgba([0, 0, 0, 0])), Rgba([255, 255, 255, 255]));
        assert_eq!(on_white(RED), RED);
        assert_eq!(on_white(Rgba([0, 0, 0, 51])), Rgba([204, 204, 204, 255]));
    }
}
