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
    /// The words of which the middle is in this part of the image. They keep
    /// their places.
    #[must_use]
    pub fn within(mut self, left: u32, top: u32, width: u32, height: u32) -> Self {
        let is_in = |at: u32, size: u32, from: u32, length: u32| {
            // Doubled, so that it is a whole number.
            let middle = 2 * u64::from(at) + u64::from(size);
            let from = u64::from(from);
            (2 * from..2 * (from + u64::from(length))).contains(&middle)
        };
        for line in &mut self.lines {
            line.retain(|w| {
                is_in(w.left, w.width, left, width) && is_in(w.top, w.height, top, height)
            });
        }
        self.lines.retain(|l| !l.is_empty());
        self
    }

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
    fn a_part_has_the_words_that_are_mostly_in_it() {
        let word = |text: &str, left, top| (text.to_owned(), left, top, 40, 10).into();
        let text = RecognizedText {
            lines: vec![
                vec![word("above", 0, 0)],
                vec![word("a", 0, 50), word("b", 50, 50), word("c", 100, 50)],
            ],
        };
        // Half of "a" is left of it, and a little of "c" right of it.
        assert_eq!(text.clone().within(20, 40, 110, 30).text(), "a b c");
        assert_eq!(text.clone().within(21, 40, 99, 30).text(), "b");
        assert_eq!(text.within(500, 500, 9, 9), RecognizedText::default());
    }

    #[test]
    fn no_spaces_between_chinese_or_japanese_characters() {
        let text = RecognizedText {
            lines: vec![line(&["設", "定", "を", "Save", "する"])],
        };
        assert_eq!(text.text(), "設定を Save する");
    }
}
