//! Typing into a text object: the cursor, what is selected, and what an
//! input method is composing.

use std::ops::Range;

use cosmic_text::{Affinity, Cursor, Motion};

use crate::geometry::{Point, Rect};
use crate::text::Text;

/// Where to move the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// By what is seen as one character, in the order of the text.
    Previous,
    Next,
    /// The same as it looks, which differs where text runs from right to
    /// left.
    Left,
    Right,
    WordLeft,
    WordRight,
    PreviousWord,
    NextWord,
    Up,
    Down,
    LineStart,
    LineEnd,
    Start,
    End,
}

/// The state of typing into a text object.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Typing {
    /// The object's place in the document's list.
    pub index: usize,
    cursor: Cursor,
    /// The other end of what is selected.
    anchor: Cursor,
    /// Where the cursor would like to be when it goes up or down.
    column: Option<f32>,
    /// The part of the text that an input method can still change.
    composing: Option<Range<usize>>,
}

impl Typing {
    pub fn new(index: usize, cursor: Cursor) -> Self {
        Self {
            index,
            cursor,
            anchor: cursor,
            column: None,
            composing: None,
        }
    }

    /// What is selected, in bytes.
    fn selection(&self, text: &Text) -> Range<usize> {
        let (a, b) = (text.offset(self.anchor), text.offset(self.cursor));
        a.min(b)..a.max(b)
    }

    pub fn is_composing(&self) -> bool {
        self.composing.is_some()
    }

    /// Whether the next character starts a word, after a space or a line.
    pub fn is_after_space(&self, text: &Text) -> bool {
        let range = self.composing.clone();
        let start = range.unwrap_or_else(|| self.selection(text)).start;
        let before = text.as_str()[..start].chars().next_back();
        before.is_some_and(char::is_whitespace)
    }

    pub fn selected<'a>(&self, text: &'a Text) -> &'a str {
        &text.as_str()[self.selection(text)]
    }

    fn put(&mut self, text: &Text, offset: usize) {
        self.cursor = text.cursor(offset);
        self.anchor = self.cursor;
        self.column = None;
    }

    /// Puts `new` in place of what is being composed or selected.
    pub fn insert(&mut self, text: &mut Text, new: &str) {
        let range = self.composing.take();
        let range = range.unwrap_or_else(|| self.selection(text));
        let end = text.replace(range, new);
        self.put(text, end);
    }

    /// Shows what an input method is composing, instead of what it was.
    pub fn compose(&mut self, text: &mut Text, new: &str) {
        if new.is_empty() && self.composing.is_none() {
            // Sent now and then without need; it must not remove what is
            // selected.
            return;
        }
        let range = self.composing.take();
        let range = range.unwrap_or_else(|| self.selection(text));
        let start = range.start;
        let end = text.replace(range, new);
        self.put(text, end);
        self.composing = (start < end).then_some(start..end);
    }

    /// Removes what is selected, or else what is between the cursor and
    /// where `step` leads.
    pub fn erase(&mut self, text: &mut Text, step: Step) {
        self.composing = None;
        if self.selection(text).is_empty() {
            self.go(text, step, true);
        }
        self.insert(text, "");
    }

    /// Moves the cursor; with `extend`, what it passes is selected.
    pub fn go(&mut self, text: &Text, step: Step, extend: bool) {
        self.composing = None;
        let selection = self.selection(text);
        let is_rtl = text.run_of(self.cursor).is_some_and(|(run, _)| run.rtl);
        if !extend && !selection.is_empty() && matches!(step, Step::Left | Step::Right) {
            // To that end of what was selected.
            let first = (step == Step::Left) != is_rtl;
            return self.put(
                text,
                if first {
                    selection.start
                } else {
                    selection.end
                },
            );
        }
        let column = self.column.take();
        self.cursor = match step {
            Step::Previous => text.step(self.cursor, Motion::Previous),
            Step::Next => text.step(self.cursor, Motion::Next),
            Step::Left => text.step(self.cursor, Motion::Left),
            Step::Right => text.step(self.cursor, Motion::Right),
            Step::WordLeft => text.step(self.cursor, Motion::LeftWord),
            Step::WordRight => text.step(self.cursor, Motion::RightWord),
            Step::PreviousWord => text.step(self.cursor, Motion::PreviousWord),
            Step::NextWord => text.step(self.cursor, Motion::NextWord),
            Step::Up | Step::Down => {
                let caret = text.caret(self.cursor);
                let x = column.unwrap_or(caret.min.x);
                self.column = Some(x);
                let down = if step == Step::Up { -1.0 } else { 1.0 };
                let y = caret.center().y + down * caret.height();
                let area = text.caret(text.cursor(0)).min.y..=text.last_line();
                if y < *area.start() {
                    text.cursor(0)
                } else if y > *area.end() {
                    text.cursor(text.as_str().len())
                } else {
                    text.hit(Point::new(x, y))
                }
            }
            Step::LineStart | Step::LineEnd => {
                let ends = text.run_of(self.cursor).and_then(|(run, _)| {
                    let start = run.glyphs.iter().map(|g| g.start).min()?;
                    let end = run.glyphs.iter().map(|g| g.end).max()?;
                    Some((start, end))
                });
                let (start, end) = ends.unwrap_or_default();
                let line = self.cursor.line;
                if step == Step::LineStart {
                    Cursor::new_with_affinity(line, start, Affinity::After)
                } else {
                    Cursor::new(line, end)
                }
            }
            Step::Start => text.cursor(0),
            Step::End => text.cursor(text.as_str().len()),
        };
        if !extend {
            self.anchor = self.cursor;
        }
    }

    /// Puts the cursor where the pointer is.
    pub fn point(&mut self, text: &Text, p: Point, extend: bool) {
        self.composing = None;
        self.column = None;
        self.cursor = text.hit(p);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    /// Selects the word the cursor is at.
    pub fn select_word(&mut self, text: &Text) {
        let end = text.step(self.cursor, Motion::NextWord);
        // Not the start of the next line.
        if end.line == self.cursor.line {
            self.cursor = end;
        }
        self.anchor = text.step(self.cursor, Motion::PreviousWord);
        if self.anchor.line != self.cursor.line {
            self.anchor = self.cursor;
        }
    }

    pub fn select_all(&mut self, text: &Text) {
        self.go(text, Step::Start, false);
        self.go(text, Step::End, true);
    }

    pub fn caret(&self, text: &Text) -> Rect {
        text.caret(self.cursor)
    }

    /// The boxes behind what is selected.
    pub fn selected_boxes(&self, text: &Text) -> Vec<Rect> {
        let (from, to) = if self.anchor < self.cursor {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        };
        text.boxes(from, to)
    }

    /// The boxes behind what is being composed.
    pub fn composing_boxes(&self, text: &Text) -> Vec<Rect> {
        let boxes = |r: &Range<usize>| text.boxes(text.cursor(r.start), text.cursor(r.end));
        self.composing.as_ref().map(boxes).unwrap_or_default()
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // of whole numbers
mod tests {
    use super::*;
    use crate::text::Lettering;

    fn start(text: &str, wrap: Option<f32>) -> (Typing, Text) {
        let look = Lettering {
            size: 20.0,
            bold: false,
            outline: None,
            background: None,
        };
        let text = Text::new(Point::new(50.0, 50.0), text, look, wrap);
        (Typing::new(0, text.cursor(0)), text)
    }

    fn at(typing: &Typing, text: &Text) -> usize {
        text.offset(typing.cursor)
    }

    #[test]
    fn typing_replaces_what_is_selected() {
        let (mut t, mut text) = start("", None);
        t.insert(&mut text, "one two");
        t.go(&text, Step::PreviousWord, true);
        assert_eq!(t.selected(&text), "two");
        t.insert(&mut text, "2\r\n3\u{7}");
        assert_eq!(text.as_str(), "one 2\n3");
        t.erase(&mut text, Step::Previous);
        t.erase(&mut text, Step::Previous);
        assert_eq!(text.as_str(), "one 2");
        t.erase(&mut text, Step::PreviousWord);
        t.go(&text, Step::Start, false);
        t.erase(&mut text, Step::Next);
        assert_eq!(text.as_str(), "ne ");
        t.select_all(&text);
        t.erase(&mut text, Step::Next);
        assert_eq!(text.as_str(), "");
    }

    #[test]
    fn what_is_seen_as_one_character_is_erased_whole() {
        // An accent of its own, and a family joined from three people.
        for one in ["e\u{301}", "👩\u{200d}👩\u{200d}👧"] {
            let (mut t, mut text) = start("a", None);
            t.go(&text, Step::End, false);
            t.insert(&mut text, one);
            t.erase(&mut text, Step::Previous);
            assert_eq!(text.as_str(), "a");
        }
    }

    #[test]
    fn composing_replaces_itself_until_it_is_done() {
        let (mut t, mut text) = start("ab", None);
        t.go(&text, Step::Next, false);
        for part in ["n", "ni", "你"] {
            t.compose(&mut text, part);
            assert!(t.is_composing());
            assert_eq!(text.as_str(), format!("a{part}b"));
            assert_eq!(t.composing_boxes(&text).len(), 1);
        }
        t.insert(&mut text, "你");
        assert!(!t.is_composing());
        assert_eq!((text.as_str(), at(&t, &text)), ("a你b", 4));
        // Given up.
        t.compose(&mut text, "x");
        t.compose(&mut text, "");
        assert_eq!(text.as_str(), "a你b");
        // One that is empty from the start leaves the selection alone.
        t.select_all(&text);
        t.compose(&mut text, "");
        assert_eq!(t.selected(&text), "a你b");
    }

    #[test]
    fn up_and_down_keep_the_column() {
        let (mut t, text) = start("wwwwww\ni\nwwwwww", None);
        for _ in 0..4 {
            t.go(&text, Step::Next, false);
        }
        let x = t.caret(&text).min.x;
        t.go(&text, Step::Down, false);
        assert_eq!(at(&t, &text), 8);
        t.go(&text, Step::Down, false);
        assert_eq!((at(&t, &text), t.caret(&text).min.x), (13, x));
        t.go(&text, Step::Down, false);
        assert_eq!(at(&t, &text), text.as_str().len());
        t.go(&text, Step::Start, false);
        t.go(&text, Step::Up, false);
        assert_eq!(at(&t, &text), 0);
    }

    #[test]
    fn a_broken_line_has_two_ends() {
        let (mut t, text) = start("hello world", Some(70.0));
        assert_eq!(text.frame().height(), 52.0);
        t.go(&text, Step::LineEnd, false);
        let end = at(&t, &text);
        assert!((5..=6).contains(&end) && t.caret(&text).min.y == 50.0);
        t.go(&text, Step::End, false);
        t.go(&text, Step::LineStart, false);
        assert_eq!(at(&t, &text), 6);
        let caret = t.caret(&text);
        assert_eq!((caret.min.x, caret.min.y), (50.0, 76.0));
    }

    #[test]
    fn an_empty_last_line_can_be_typed_in() {
        let (mut t, text) = start("a\n\n", None);
        t.go(&text, Step::End, false);
        assert_eq!(t.caret(&text).min, Point::new(50.0, 102.0));
        assert_eq!(text.frame().height(), 78.0);
    }

    #[test]
    fn right_to_left_text_is_at_the_right() {
        // Needs no glyphs for it: the direction comes from the characters.
        for wrap in [None, Some(400.0)] {
            let (mut t, text) = start("a long line\nשלום", wrap);
            let right = text.frame().max.x;
            t.go(&text, Step::End, false);
            let end = t.caret(&text).min.x;
            t.go(&text, Step::LineStart, false);
            let start = t.caret(&text).min.x;
            assert!((start - right).abs() <= 1.0, "{start} {right}");
            assert!(end < start);
            // Left is forward here.
            t.go(&text, Step::Left, false);
            assert!(t.caret(&text).min.x < start);
            assert_eq!(at(&t, &text), 14);
        }
    }

    #[test]
    fn the_pointer_finds_what_it_is_on() {
        let (mut t, text) = start("hello\nworld", None);
        t.point(&text, Point::new(0.0, 0.0), false);
        assert_eq!(at(&t, &text), 0);
        t.point(&text, Point::new(900.0, 900.0), true);
        assert_eq!(t.selected(&text), "hello\nworld");
        assert_eq!(t.selected_boxes(&text).len(), 2);
        t.point(&text, Point::new(900.0, 60.0), false);
        assert_eq!(at(&t, &text), 5);
        t.select_word(&text);
        assert_eq!(t.selected(&text), "hello");
    }
}
