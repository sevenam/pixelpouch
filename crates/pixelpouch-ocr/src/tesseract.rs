//! Tesseract, through its command-line program, so PixelPouch neither links
//! to it nor needs it to be there.

use std::io::Write as _;
use std::process::{Command, Stdio};

use image::{GrayImage, RgbaImage};

use crate::prepare::prepare;
use crate::{Error, OcrEngine, RecognizedText, RecognizedWord, Result};

const PROGRAM: &str = "tesseract";
/// Words Tesseract is less sure of than this, in percent, are left out;
/// they are mostly icons and pictures.
const MIN_CONFIDENCE: f32 = 30.0;
/// Each language makes recognition slower, so with more installed than this
/// (a distribution's package of all of them) only English is used.
const MAX_LANGUAGES: usize = 4;

#[derive(Debug)]
pub struct Tesseract {
    /// What to recognise, as its `-l` option takes it: `eng+deu`.
    languages: String,
}

impl Tesseract {
    /// Looks for the program and the languages installed for it.
    pub fn find() -> Result<Self> {
        let output = Command::new(PROGRAM)
            .arg("--list-langs")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                Error::NoOcrEngine(if e.kind() == std::io::ErrorKind::NotFound {
                    "Tesseract is not installed. Install the package tesseract-ocr (or \
                     tesseract), then restart PixelPouch."
                        .to_owned()
                } else {
                    format!("Tesseract could not be started: {e}")
                })
            })?;
        let languages = languages(&String::from_utf8_lossy(&output.stdout)).ok_or_else(|| {
            Error::NoOcrEngine(
                "Tesseract has no languages installed. Install one, such as the package \
                     tesseract-ocr-eng (or tesseract-data-eng), then restart PixelPouch."
                    .to_owned(),
            )
        })?;
        Ok(Self { languages })
    }
}

/// Picks languages from `--list-langs`' output: a heading, then one each line.
fn languages(list: &str) -> Option<String> {
    let mut found: Vec<&str> = list
        .lines()
        .skip(1)
        .map(str::trim)
        // Data for finding the page's orientation and equations.
        .filter(|l| !l.is_empty() && !matches!(*l, "osd" | "equ"))
        .collect();
    // The first one counts most.
    found.sort_by_key(|l| *l != "eng");
    if found.len() > MAX_LANGUAGES {
        found.truncate(1);
    }
    (!found.is_empty()).then(|| found.join("+"))
}

impl OcrEngine for Tesseract {
    fn name(&self) -> &'static str {
        "Tesseract"
    }

    fn recognize(&self, image: &RgbaImage) -> Result<RecognizedText> {
        let (gray, scale) = prepare(image);
        let failed = |e: std::io::Error| Error::Ocr(e.to_string());
        let mut child = Command::new(PROGRAM)
            .args(["stdin", "stdout", "-l", &self.languages, "tsv"])
            // One core is enough for something nobody is waiting for.
            .env("OMP_THREAD_LIMIT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        // It reads all of the image before it writes anything. If it gives
        // up earlier, its own message says more than the broken pipe.
        let written = child
            .stdin
            .take()
            .map_or(Ok(()), |mut stdin| stdin.write_all(&pgm(&gray)));
        let output = child.wait_with_output().map_err(failed)?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            return Err(Error::Ocr(format!("{}: {}", output.status, message.trim())));
        }
        written.map_err(failed)?;
        Ok(parse_tsv(&String::from_utf8_lossy(&output.stdout), scale))
    }
}

/// The image as a PGM file, which is just a header and the pixels.
fn pgm(image: &GrayImage) -> Vec<u8> {
    let mut file = format!("P5 {} {} 255\n", image.width(), image.height()).into_bytes();
    file.extend_from_slice(image.as_raw());
    file
}

/// Reads Tesseract's table: `level page block paragraph line word left top
/// width height confidence text`, where level 5 is words. Places are in an
/// image `scale` times larger than the screenshot.
fn parse_tsv(tsv: &str, scale: u32) -> RecognizedText {
    let mut lines: Vec<Vec<RecognizedWord>> = Vec::new();
    let mut current = None;
    for row in tsv.lines() {
        let columns: Vec<&str> = row.splitn(12, '\t').collect();
        let [
            "5",
            page,
            block,
            paragraph,
            line,
            _,
            left,
            top,
            width,
            height,
            confidence,
            text,
        ] = columns[..]
        else {
            continue;
        };
        let confident = confidence.parse().is_ok_and(|c: f32| c >= MIN_CONFIDENCE);
        if !confident || text.trim().is_empty() {
            continue;
        }
        let pixels = |s: &str| s.parse::<u32>().map(|n| n / scale);
        let (Ok(left), Ok(top), Ok(width), Ok(height)) =
            (pixels(left), pixels(top), pixels(width), pixels(height))
        else {
            continue;
        };
        let word = RecognizedWord {
            text: text.trim().to_owned(),
            left,
            top,
            width,
            height,
        };
        let of = Some((page, block, paragraph, line));
        match lines.last_mut() {
            Some(line) if current == of => line.push(word),
            _ => lines.push(vec![word]),
        }
        current = of;
    }
    RecognizedText { lines }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_are_picked_from_the_list() {
        let list = |langs: &str| languages(&format!("List of available languages (9):\n{langs}"));
        assert_eq!(list("eng\nosd\n").as_deref(), Some("eng"));
        assert_eq!(list("deu\neng\nosd").as_deref(), Some("eng+deu"));
        assert_eq!(list("deu\n").as_deref(), Some("deu"));
        assert_eq!(list("afr\namh\nara\neng\nita\nosd").as_deref(), Some("eng"));
        assert_eq!(list("osd\n"), None);
        assert_eq!(languages(""), None);
    }

    #[test]
    fn words_are_read_from_the_table() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   1\t1\t0\t0\t0\t0\t0\t0\t200\t100\t-1\t\n\
                   5\t1\t1\t1\t1\t1\t20\t70\t172\t28\t91.68\tTotal:\n\
                   5\t1\t1\t1\t1\t2\t200\t70\t40\t28\t96\t42\n\
                   5\t1\t1\t1\t1\t3\t250\t70\t40\t28\t4.5\t=<\n\
                   5\t1\t1\t1\t1\t4\t290\t70\t40\t28\t95\t \n\
                   5\t1\t1\t1\t2\t1\t20\t100\t60\t28\t90\tPaid\n";
        let found = parse_tsv(tsv, 2);
        assert_eq!(found.text(), "Total: 42\nPaid");
        let total = &found.lines[0][0];
        assert_eq!(
            (total.left, total.top, total.width, total.height),
            (10, 35, 86, 14)
        );
    }
}
