//! The command line.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use pixelpouch_capture::Rect;
use pixelpouch_core::settings::ImageFormat;

/// Takes screenshots and records the screen from the terminal.
///
/// A screenshot or video is saved to the PixelPouch library, and its path printed.
/// PixelPouch doesn't have to be running, except for selecting by hand, which
/// starts it in the tray.
#[derive(Debug, Parser)]
#[command(name = "pixelpouch-cli", version, after_help = EXIT_CODES)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

const EXIT_CODES: &str = "\
Exit codes: 0 when done, 1 when something went wrong, 2 for wrong arguments,
3 when you cancelled.";

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Capture every monitor, or one of them
    Full {
        /// Only this monitor: its number or name in `pixelpouch-cli monitors`
        #[arg(short, long, value_name = "NUMBER|NAME")]
        monitor: Option<String>,
        #[command(flatten)]
        options: Options,
    },
    /// Capture an area that you select, or a rectangle
    Region {
        /// The rectangle's left and top edge, width and height, in the units
        /// of `pixelpouch-cli monitors` [default: select it by hand]
        #[arg(
            short,
            long,
            value_name = "X,Y,WIDTH,HEIGHT",
            allow_hyphen_values = true
        )]
        rect: Option<Area>,
        #[command(flatten)]
        options: Options,
    },
    /// Capture a window, also if others cover it
    Window {
        /// Its number in `pixelpouch-cli windows`, or (a part of) its title
        /// [default: the active window]
        #[arg(short, long, value_name = "NUMBER|TITLE")]
        window: Option<String>,
        /// Select it by hand
        #[arg(short, long, conflicts_with = "window")]
        select: bool,
        #[command(flatten)]
        options: Options,
    },
    /// Record a video of the screen, until Ctrl+C or `record stop`
    #[command(subcommand)]
    Record(Record),
    /// List the windows, topmost first
    Windows {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// List the monitors
    Monitors {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Print a script that has a shell complete the arguments
    Completions { shell: clap_complete::Shell },
}

/// What to record.
#[derive(Debug, Subcommand)]
pub enum Record {
    /// Record every monitor, or one of them
    Full {
        /// Only this monitor: its number or name in `pixelpouch-cli monitors`
        #[arg(short, long, value_name = "NUMBER|NAME")]
        monitor: Option<String>,
        #[command(flatten)]
        options: RecordOptions,
    },
    /// Record an area that you select, or a rectangle
    Region {
        /// The rectangle's left and top edge, width and height, in the units
        /// of `pixelpouch-cli monitors` [default: select it by hand]
        #[arg(
            short,
            long,
            value_name = "X,Y,WIDTH,HEIGHT",
            allow_hyphen_values = true
        )]
        rect: Option<Area>,
        #[command(flatten)]
        options: RecordOptions,
    },
    /// Record where a window is at the start, with what covers it
    Window {
        /// Its number in `pixelpouch-cli windows`, or (a part of) its title
        /// [default: the active window]
        #[arg(short, long, value_name = "NUMBER|TITLE")]
        window: Option<String>,
        /// Select it by hand
        #[arg(short, long, conflicts_with = "window")]
        select: bool,
        #[command(flatten)]
        options: RecordOptions,
    },
    /// Stop the recording started by another `pixelpouch-cli record`, and
    /// wait until its video is saved
    Stop,
}

/// What applies to every recording.
#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)] // they are flags
pub struct RecordOptions {
    /// Write to this file instead of the library. An existing file is
    /// replaced
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Wait this many seconds first
    #[arg(short, long, value_name = "SECONDS", default_value = "0", value_parser = seconds, hide_default_value = true)]
    pub delay: Duration,
    /// Stop after this many seconds [default: record until stopped]
    #[arg(short = 't', long, value_name = "SECONDS", value_parser = some_seconds)]
    pub duration: Option<Duration>,
    #[command(flatten)]
    pub cursor: Cursor,
    /// Include what the computer plays [default: as in PixelPouch's settings]
    #[arg(long, overrides_with = "no_sound")]
    sound: bool,
    /// Leave out what the computer plays
    #[arg(long, overrides_with = "sound")]
    no_sound: bool,
    /// Include the microphone [default: as in PixelPouch's settings]
    #[arg(long, overrides_with = "no_microphone")]
    microphone: bool,
    /// Leave out the microphone
    #[arg(long, overrides_with = "microphone")]
    no_microphone: bool,
    /// Print JSON about the video instead of only its path
    #[arg(long)]
    pub json: bool,
}

impl RecordOptions {
    /// Whether to record what the computer plays, if that was said.
    pub fn include_sound(&self) -> Option<bool> {
        said(self.sound, self.no_sound)
    }

    /// Whether to record the microphone, if that was said.
    pub fn include_microphone(&self) -> Option<bool> {
        said(self.microphone, self.no_microphone)
    }
}

#[derive(Debug, Args)]
pub struct Cursor {
    /// Include the mouse cursor [default: as in PixelPouch's settings]
    #[arg(long, overrides_with = "no_cursor")]
    cursor: bool,
    /// Leave out the mouse cursor
    #[arg(long, overrides_with = "cursor")]
    no_cursor: bool,
}

impl Cursor {
    /// Whether the mouse cursor is to be in the picture, if that was said.
    pub fn include(&self) -> Option<bool> {
        said(self.cursor, self.no_cursor)
    }
}

/// What a flag and its opposite say. Clap has the last one win.
fn said(yes: bool, no: bool) -> Option<bool> {
    match (yes, no) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    }
}

/// What applies to every capture.
#[derive(Debug, Args)]
pub struct Options {
    /// Write to this file instead of the library, or to stdout with `-`. An
    /// existing file is replaced
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,
    /// Image format [default: the one in PixelPouch's settings; with
    /// --output, the one of the file's name, or else png]
    #[arg(short, long)]
    pub format: Option<Format>,
    /// Wait this many seconds first
    #[arg(short, long, value_name = "SECONDS", default_value = "0", value_parser = seconds, hide_default_value = true)]
    pub delay: Duration,
    #[command(flatten)]
    pub cursor: Cursor,
    /// Also copy it to the clipboard
    #[arg(short, long)]
    pub clipboard: bool,
    /// Print JSON about the capture instead of only its path
    #[arg(long)]
    pub json: bool,
}

impl Options {
    /// Whether the image itself goes to stdout.
    pub fn to_stdout(&self) -> bool {
        self.output.as_ref().is_some_and(|p| p.as_os_str() == "-")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Png,
    #[value(alias = "jpeg")]
    Jpg,
    Webp,
}

impl From<Format> for ImageFormat {
    fn from(format: Format) -> Self {
        match format {
            Format::Png => Self::Png,
            Format::Jpg => Self::Jpeg,
            Format::Webp => Self::Webp,
        }
    }
}

/// A rectangle written as `x,y,width,height`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area(pub Rect);

impl FromStr for Area {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let parts: Vec<&str> = text.split(',').map(str::trim).collect();
        let [x, y, width, height] = parts.as_slice() else {
            return Err("give four numbers: x,y,width,height".to_owned());
        };
        let position = |s: &str| s.parse().map_err(|_| format!("{s:?} is not a position"));
        let size = |s: &str| match s.parse() {
            Ok(0) | Err(_) => Err(format!("{s:?} is not a size")),
            Ok(size) => Ok(size),
        };
        Ok(Self(Rect::new(
            position(x)?,
            position(y)?,
            size(width)?,
            size(height)?,
        )))
    }
}

fn seconds(text: &str) -> Result<Duration, String> {
    text.parse()
        .ok()
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
        .ok_or_else(|| "not a number of seconds".to_owned())
}

/// Like [`seconds`], but not none.
fn some_seconds(text: &str) -> Result<Duration, String> {
    seconds(text).and_then(|d| {
        if d.is_zero() {
            Err("a video can't be that short".to_owned())
        } else {
            Ok(d)
        }
    })
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn areas_are_parsed() {
        let area = |s: &str| s.parse::<Area>().map(|a| a.0);
        assert_eq!(area("1,2,30,40"), Ok(Rect::new(1, 2, 30, 40)));
        assert_eq!(area("-10, -20, 5, 6"), Ok(Rect::new(-10, -20, 5, 6)));
        for bad in ["", "1,2,3", "1,2,3,4,5", "1,2,0,4", "1,2,-3,4", "a,2,3,4"] {
            assert!(area(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_rectangle_may_start_with_a_minus() {
        let cli = Cli::try_parse_from(["", "region", "--rect", "-5,0,1,1"]).expect("parse");
        assert!(matches!(
            cli.command,
            Command::Region { rect: Some(Area(r)), .. } if r.x == -5
        ));
    }

    #[test]
    fn a_window_is_named_or_selected() {
        assert!(Cli::try_parse_from(["", "window", "--select"]).is_ok());
        assert!(Cli::try_parse_from(["", "window", "--select", "-w", "x"]).is_err());
    }

    #[test]
    fn the_last_word_on_the_cursor_counts() {
        let cursor = |args: &[&str]| {
            let cli = Cli::try_parse_from([&["", "full"], args].concat()).expect("parse");
            let Command::Full { options, .. } = cli.command else {
                panic!("not full");
            };
            options.cursor.include()
        };
        assert_eq!(cursor(&[]), None);
        assert_eq!(cursor(&["--cursor"]), Some(true));
        assert_eq!(cursor(&["--no-cursor"]), Some(false));
        assert_eq!(cursor(&["--cursor", "--no-cursor"]), Some(false));
        assert_eq!(cursor(&["--no-cursor", "--cursor"]), Some(true));
    }

    #[test]
    fn sound_is_said_apart_from_the_microphone() {
        let sounds = |args: &[&str]| {
            let cli = Cli::try_parse_from([&["", "record", "full"], args].concat());
            let Command::Record(Record::Full { options, .. }) = cli.expect("parse").command else {
                panic!("not full");
            };
            (options.include_sound(), options.include_microphone())
        };
        assert_eq!(sounds(&[]), (None, None));
        assert_eq!(sounds(&["--sound"]), (Some(true), None));
        assert_eq!(
            sounds(&["--microphone", "--no-sound"]),
            (Some(false), Some(true))
        );
        assert_eq!(
            sounds(&["--microphone", "--no-microphone"]),
            (None, Some(false))
        );
    }

    #[test]
    fn a_video_has_a_length() {
        assert_eq!(some_seconds("0.5"), Ok(Duration::from_millis(500)));
        for bad in ["0", "-1", "long"] {
            assert!(some_seconds(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn delays_are_seconds() {
        assert_eq!(seconds("1.5"), Ok(Duration::from_millis(1500)));
        for bad in ["-1", "soon", "inf", "NaN"] {
            assert!(seconds(bad).is_err(), "{bad:?}");
        }
    }
}
