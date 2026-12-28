use std::collections::VecDeque;
use std::ops::{Add, Range, Sub};

const UNDO_LIMIT: usize = 200;
const UNDO_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Position {
    bytes: usize,
    chars: usize,
    utf16: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Undo {
    inserted: Range<usize>,
    removed: Box<str>,
    cursor: Position,
    end: Position,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct History {
    edits: VecDeque<Undo>,
    bytes: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    text: String,
    cursor: Position,
    end: Position,
    undo: History,
}

impl Draft {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn split_at_cursor(&self) -> (&str, &str) {
        self.text.split_at(self.cursor.bytes)
    }

    pub fn into_text(self) -> String {
        self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor.chars
    }

    pub fn cursor_utf16(&self) -> usize {
        self.cursor.utf16
    }

    pub fn utf16_len(&self) -> usize {
        self.end.utf16
    }

    pub fn replace(&mut self, text: String) {
        let previous = std::mem::replace(&mut self.text, text);
        self.undo
            .record(0..self.text.len(), previous, self.cursor, self.end);
        self.end = Position::measure(self.text.chars());
        self.cursor = self.end;
    }

    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.replace(String::new());
        }
    }

    pub fn insert(&mut self, insertion: &str) {
        let after = self.cursor + Position::measure(insertion.chars());
        self.splice(self.cursor, self.cursor, insertion, after);
    }

    pub fn backspace(&mut self) {
        let start = self.at_char(self.cursor.chars.saturating_sub(1));
        self.splice(start, self.cursor, "", start);
    }

    pub fn delete(&mut self) {
        let end = self.at_char(self.cursor.chars + 1);
        self.splice(self.cursor, end, "", self.cursor);
    }

    pub fn delete_word(&mut self) {
        let before = &self.text[..self.cursor.bytes];
        let keep = before
            .trim_end()
            .trim_end_matches(|c: char| !c.is_whitespace());
        let start = self.cursor - Position::measure(before[keep.len()..].chars());
        self.splice(start, self.cursor, "", start);
    }

    pub fn move_by(&mut self, delta: isize) {
        self.cursor = self.at_char(self.cursor.chars.saturating_add_signed(delta));
    }

    pub fn move_to_line(&mut self, start: bool) {
        self.cursor = if start {
            self.cursor
                - Position::measure(
                    self.text[..self.cursor.bytes]
                        .chars()
                        .rev()
                        .take_while(|&c| c != '\n'),
                )
        } else {
            self.cursor
                + Position::measure(
                    self.text[self.cursor.bytes..]
                        .chars()
                        .take_while(|&c| c != '\n'),
                )
        };
    }

    pub fn move_to_edge(&mut self, start: bool) {
        self.cursor = if start { Position::default() } else { self.end };
    }

    pub fn drop_before_cursor(&mut self) {
        let start = Position::default();
        self.splice(start, self.cursor, "", start);
    }

    pub fn delete_to_end(&mut self) {
        self.splice(self.cursor, self.end, "", self.cursor);
    }

    pub fn replace_chars(&mut self, start: usize, end: usize, insertion: &str, cursor: usize) {
        let from = self.at_char(start);
        let to = self.at_char(end.max(start));
        let after = from + Position::measure(insertion.chars());
        self.splice(from, to, insertion, after);
        self.cursor = self.at_char(cursor);
    }

    pub fn apply_native_edit(
        &mut self,
        from_utf16: usize,
        to_utf16: usize,
        replacement: &str,
        cursor_utf16: usize,
        expected_len_utf16: usize,
    ) -> bool {
        if expected_len_utf16 != self.utf16_len()
            || from_utf16 > to_utf16
            || to_utf16 > expected_len_utf16
        {
            return false;
        }
        let Some(start) = self.at_utf16(from_utf16) else {
            return false;
        };
        let Some(end) = start.seek_utf16(&self.text[start.bytes..], to_utf16) else {
            return false;
        };
        let after = start + Position::measure(replacement.chars());
        let cursor = if cursor_utf16 < from_utf16 {
            self.at_utf16(cursor_utf16)
        } else if cursor_utf16 < after.utf16 {
            start.seek_utf16(replacement, cursor_utf16)
        } else {
            after.seek_utf16(&self.text[end.bytes..], cursor_utf16)
        };
        let Some(cursor) = cursor else {
            return false;
        };
        self.splice(start, end, replacement, after);
        self.cursor = cursor;
        true
    }

    pub fn undo(&mut self) {
        if let Some(edit) = self.undo.pop() {
            if edit.inserted.len() == self.text.len() && !edit.removed.is_empty() {
                self.text = edit.removed.into_string();
            } else {
                self.text.replace_range(edit.inserted, &edit.removed);
            }
            self.cursor = edit.cursor;
            self.end = edit.end;
        }
    }

    fn at_char(&self, target: usize) -> Position {
        if target >= self.end.chars {
            self.end
        } else if target < self.cursor.chars {
            self.cursor
                - Position::measure(
                    self.text[..self.cursor.bytes]
                        .chars()
                        .rev()
                        .take(self.cursor.chars - target),
                )
        } else {
            self.cursor
                + Position::measure(
                    self.text[self.cursor.bytes..]
                        .chars()
                        .take(target - self.cursor.chars),
                )
        }
    }

    fn at_utf16(&self, target: usize) -> Option<Position> {
        if target == self.end.utf16 {
            return Some(self.end);
        }
        let base = if target < self.cursor.utf16 {
            Position::default()
        } else {
            self.cursor
        };
        base.seek_utf16(&self.text[base.bytes..], target)
    }

    fn splice(&mut self, start: Position, end: Position, replacement: &str, after: Position) {
        if start != end || !replacement.is_empty() {
            let range = start.bytes..end.bytes;
            self.undo.record(
                start.bytes..after.bytes,
                &self.text[range.clone()],
                self.cursor,
                self.end,
            );
            self.text.replace_range(range, replacement);
            self.end = self.end - end + after;
        }
        self.cursor = after;
    }
}

impl History {
    fn record(
        &mut self,
        inserted: Range<usize>,
        removed: impl AsRef<str> + Into<Box<str>>,
        cursor: Position,
        end: Position,
    ) {
        let size = removed.as_ref().len();
        if size > UNDO_BYTES {
            self.edits.clear();
            self.bytes = 0;
            return;
        }
        while self.edits.len() >= UNDO_LIMIT || self.bytes + size > UNDO_BYTES {
            if let Some(oldest) = self.edits.pop_front() {
                self.bytes -= oldest.removed.len();
            }
        }
        self.edits.push_back(Undo {
            inserted,
            removed: removed.into(),
            cursor,
            end,
        });
        self.bytes += size;
    }

    fn pop(&mut self) -> Option<Undo> {
        let edit = self.edits.pop_back()?;
        self.bytes -= edit.removed.len();
        Some(edit)
    }
}

impl Position {
    fn measure(chars: impl Iterator<Item = char>) -> Self {
        chars.fold(Self::default(), Self::advance)
    }

    fn advance(self, c: char) -> Self {
        Self {
            bytes: self.bytes + c.len_utf8(),
            chars: self.chars + 1,
            utf16: self.utf16 + c.len_utf16(),
        }
    }

    fn seek_utf16(mut self, text: &str, target: usize) -> Option<Self> {
        let mut chars = text.chars();
        while self.utf16 < target {
            self = self.advance(chars.next()?);
        }
        (self.utf16 == target).then_some(self)
    }
}

impl Add for Position {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self {
            bytes: self.bytes + rhs.bytes,
            chars: self.chars + rhs.chars,
            utf16: self.utf16 + rhs.utf16,
        }
    }
}

impl Sub for Position {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self {
            bytes: self.bytes - rhs.bytes,
            chars: self.chars - rhs.chars,
            utf16: self.utf16 - rhs.utf16,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Draft;

    #[test]
    fn cursor_and_edits_are_codepoint_based() {
        let mut draft = Draft::new();
        draft.insert("a😀b");
        assert_eq!(draft.cursor_utf16(), 4);
        draft.move_by(-1);
        draft.insert("界");
        assert_eq!(draft.text(), "a😀界b");
        draft.backspace();
        assert_eq!(draft.text(), "a😀b");
    }

    #[test]
    fn line_movement_uses_logical_lines() {
        let mut draft = Draft::new();
        draft.insert("one\ntwo");
        draft.move_to_line(true);
        assert_eq!(draft.cursor(), 4);
        draft.move_to_line(false);
        assert_eq!(draft.cursor(), 7);
    }

    #[test]
    fn native_edit_replaces_utf16_range_and_undo_restores() {
        let mut draft = Draft::new();
        draft.insert("a😀b");
        assert!(draft.apply_native_edit(1, 3, "x", 2, 4));
        assert_eq!(draft.text(), "axb");
        draft.undo();
        assert_eq!(draft.text(), "a😀b");
    }

    #[test]
    fn native_cursor_follows_replacement_in_post_edit_units() {
        let mut draft = Draft::new();
        assert!(draft.apply_native_edit(0, 0, "a𐐀b", 3, 0));
        assert_eq!((draft.cursor(), draft.cursor_utf16()), (2, 3));
        assert_eq!(draft.split_at_cursor(), ("a𐐀", "b"));
        assert!(draft.apply_native_edit(1, 3, "界é", 2, 4));
        assert_eq!((draft.text(), draft.cursor()), ("a界éb", 2));
        assert!(draft.apply_native_edit(1, 3, "𐐀", 4, 4));
        assert_eq!((draft.text(), draft.cursor()), ("a𐐀b", 3));
        assert!(draft.apply_native_edit(3, 4, "", 1, 4));
        assert_eq!((draft.text(), draft.cursor()), ("a𐐀", 1));
    }

    #[test]
    fn invalid_native_edits_preserve_text_caret_and_undo() {
        let mut draft = Draft::new();
        draft.insert("a𐐀b");
        draft.move_by(-1);
        let original = draft.clone();
        for (from, to, text, cursor, len) in [
            (1, 3, "x", 2, 3),
            (3, 1, "x", 2, 4),
            (2, 3, "x", 2, 4),
            (1, 2, "x", 2, 4),
            (1, 5, "x", 2, 4),
            (1, 3, "𐐀", 2, 4),
            (0, 1, "", 1, 4),
            (3, 4, "", 2, 4),
            (1, 3, "", 3, 4),
            (0, 0, "", usize::MAX, 4),
        ] {
            assert!(!draft.apply_native_edit(from, to, text, cursor, len));
            assert_eq!(draft, original);
        }
    }

    #[test]
    fn cursor_only_native_edits_do_not_consume_undo() {
        let mut draft = Draft::new();
        draft.insert("é𐐀");
        assert!(draft.apply_native_edit(3, 3, "", 1, 3));
        assert_eq!(draft.cursor(), 1);
        draft.undo();
        assert_eq!((draft.text(), draft.cursor_utf16()), ("", 0));
    }

    #[test]
    fn undo_restores_multibyte_ranges_and_original_caret() {
        let mut draft = Draft::new();
        draft.insert("é 𐐀界 \n尾");
        draft.move_by(-1);
        draft.delete_word();
        assert_eq!((draft.text(), draft.cursor()), ("é 尾", 2));
        draft.replace_chars(0, 2, "𐐀", 1);
        draft.delete_to_end();
        assert_eq!(draft.text(), "𐐀");
        draft.undo();
        assert_eq!((draft.text(), draft.cursor_utf16()), ("𐐀尾", 2));
        draft.undo();
        assert_eq!((draft.text(), draft.cursor()), ("é 尾", 2));
        draft.undo();
        assert_eq!(draft.text(), "é 𐐀界 \n尾");
        assert_eq!(
            (draft.cursor(), draft.cursor_utf16(), draft.utf16_len()),
            (6, 7, 8)
        );
        draft.move_to_edge(true);
        draft.delete();
        draft.move_to_edge(false);
        draft.backspace();
        assert_eq!((draft.text(), draft.cursor_utf16()), (" 𐐀界 \n", 6));
    }

    #[test]
    fn oversized_removal_breaks_the_undo_chain() {
        let mut draft = Draft::new();
        draft.insert(&"a".repeat(super::UNDO_BYTES + 1));
        draft.clear();
        draft.insert("next");
        draft.undo();
        draft.undo();
        assert!(draft.is_empty());
    }
}
