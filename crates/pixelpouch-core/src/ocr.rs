//! Text recognised in a screenshot, as the OCR engines report it and the
//! library stores it.

use serde::{Deserialize, Serialize};

/// A word and where it is in the image, in pixels from the top left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Compact", into = "Compact")]
pub struct RecognizedWord {
    pub text: String,
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// Words are stored as arrays: a full page has hundreds of them.
type Compact = (String, u32, u32, u32, u32);

impl From<Compact> for RecognizedWord {
    fn from((text, left, top, width, height): Compact) -> Self {
        Self {
            text,
            left,
            top,
            width,
            height,
        }
    }
}

impl From<RecognizedWord> for Compact {
    fn from(w: RecognizedWord) -> Self {
        (w.text, w.left, w.top, w.width, w.height)
    }
}

/// All the text in an image, in reading order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RecognizedText {
    pub lines: Vec<Vec<RecognizedWord>>,
}

impl RecognizedText {
    /// The text alone, one line of it per line; empty if there is none.
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = String::new();
        for line in self.lines.iter().filter(|l| !l.is_empty()) {
            if !text.is_empty() {
                text.push('\n');
            }
            let mut previous = None;
            for word in line {
                // Engines report each Chinese or Japanese character as a
                // word, but those aren't written with spaces between them.
                let joined = previous.is_some_and(is_unspaced)
                    && word.text.chars().next().is_some_and(is_unspaced);
                if previous.is_some() && !joined {
                    text.push(' ');
                }
                text.push_str(&word.text);
                previous = word.text.chars().next_back();
            }
        }
        text
    }
}

/// Whether `c` is of a script written without spaces between words: kana,
/// Han, and their punctuation and full-width forms.
fn is_unspaced(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ff9f}' | '\u{20000}'..='\u{3ffff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(words: &[&str]) -> Vec<RecognizedWord> {
        words
            .iter()
            .map(|w| ((*w).to_owned(), 1, 2, 3, 4).into())
            .collect()
    }

    #[test]
    fn text_has_a_line_per_line() {
        let text = RecognizedText {
            lines: vec![line(&["Total:", "42"]), vec![], line(&["Paid"])],
        };
        assert_eq!(text.text(), "Total: 42\nPaid");
        assert_eq!(RecognizedText::default().text(), "");
    }

    #[test]
    fn no_spaces_between_chinese_or_japanese_characters() {
        let text = RecognizedText {
            lines: vec![line(&["設", "定", "を", "Save", "する"])],
        };
        assert_eq!(text.text(), "設定を Save する");
    }
}
