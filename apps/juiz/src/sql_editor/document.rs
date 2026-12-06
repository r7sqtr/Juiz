//! The text that every view of one query tab shows, and its undo history.
//!
//! The views (one per pane) each keep their own copy of the text inside the editor component. This document is
//! the copy they agree on: an edit made in one view is recorded here and then applied to the others, and undo and
//! redo are worked out here so that they behave the same from either view.

use std::ops::Range;

/// The most undo steps kept.
const UNDO_LIMIT: usize = 1000;

/// One replacement: the UTF-8 byte range it replaces in the text it is applied to, and the text put there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub range: Range<usize>,
    pub text: String,
}

impl TextEdit {
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        Self { range, text: text.into() }
    }

    /// Applies the edit to `text`. Returns `false`, leaving `text` unchanged, when the range does not fit it or
    /// splits a character.
    pub fn apply(&self, text: &mut String) -> bool {
        if !self.fits(text) {
            return false;
        }
        text.replace_range(self.range.clone(), &self.text);
        true
    }

    /// Whether the range lies inside `text` on character boundaries.
    pub fn fits(&self, text: &str) -> bool {
        self.range.start <= self.range.end
            && self.range.end <= text.len()
            && text.is_char_boundary(self.range.start)
            && text.is_char_boundary(self.range.end)
    }

    /// The edit that undoes this one, given the text this one is applied to.
    fn inverted(&self, before: &str) -> TextEdit {
        TextEdit::new(self.range.start..self.range.start + self.text.len(), &before[self.range.clone()])
    }

    /// Where the inserted text ends once the edit is applied.
    fn end_after(&self) -> usize {
        self.range.start + self.text.len()
    }
}

/// Applies `edits` one after another to a copy of `text`. `None` when one of them does not fit.
pub fn apply_all(text: &str, edits: &[TextEdit]) -> Option<String> {
    let mut result = text.to_string();
    edits.iter().all(|edit| edit.apply(&mut result)).then_some(result)
}

/// The smallest single edit that turns `old` into `new`, or `None` when they are equal.
pub fn diff(old: &str, new: &str) -> Option<TextEdit> {
    if old == new {
        return None;
    }
    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();
    let mut prefix = old_bytes.iter().zip(new_bytes).take_while(|(left, right)| left == right).count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let longest_suffix = old.len().min(new.len()) - prefix;
    let mut suffix = old_bytes
        .iter()
        .rev()
        .zip(new_bytes.iter().rev())
        .take(longest_suffix)
        .take_while(|(left, right)| left == right)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    Some(TextEdit::new(prefix..old.len() - suffix, &new[prefix..new.len() - suffix]))
}

/// Where `offset` ends up after `edit`: it stays before the edit, moves with the text after it, and goes to the end
/// of the new text when the edit replaced the text around it.
pub fn adjust_offset(offset: usize, edit: &TextEdit) -> usize {
    if offset <= edit.range.start {
        offset
    } else if offset >= edit.range.end {
        offset - edit.range.len() + edit.text.len()
    } else {
        edit.end_after()
    }
}

/// Where a selection ends up after `edits`, applied in order.
pub fn adjust_range(range: Range<usize>, edits: &[TextEdit]) -> Range<usize> {
    edits.iter().fold(range, |range, edit| {
        let start = adjust_offset(range.start, edit);
        let end = adjust_offset(range.end, edit).max(start);
        start..end
    })
}

/// How a step was made, which decides whether the next edit joins it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepKind {
    /// Characters typed one after another on one line.
    Typing,
    /// Text removed with Backspace or Delete, one piece after another.
    Deleting,
    /// Anything else: a newline, a replacement, a paste, a format, several ranges at once.
    Other,
}

/// One undo step: the edits that made it and the edits that take it back, each in the order they are applied.
#[derive(Clone, Debug)]
struct Step {
    edits: Vec<TextEdit>,
    inverse: Vec<TextEdit>,
    kind: StepKind,
}

impl Step {
    fn new(edits: Vec<TextEdit>, before: &str) -> Option<Self> {
        let mut text = before.to_string();
        let mut inverse = Vec::with_capacity(edits.len());
        for edit in &edits {
            if !edit.fits(&text) {
                return None;
            }
            inverse.push(edit.inverted(&text));
            edit.apply(&mut text);
        }
        inverse.reverse();
        let kind = match edits.as_slice() {
            [edit] if edit.range.is_empty() && !edit.text.is_empty() && !edit.text.contains(['\n', '\r']) => StepKind::Typing,
            [edit] if !edit.range.is_empty() && edit.text.is_empty() => StepKind::Deleting,
            _ => StepKind::Other,
        };
        Some(Self { edits, inverse, kind })
    }

    /// Joins `next`, made right after this step, when it continues the same typing or deleting.
    fn absorb(&mut self, next: &Step) -> bool {
        if self.kind != next.kind {
            return false;
        }
        let ([last], [edit], [last_inverse]) = (self.edits.as_mut_slice(), next.edits.as_slice(), self.inverse.as_mut_slice()) else {
            return false;
        };
        let removed = next.inverse.first().map(|inverse| inverse.text.as_str()).unwrap_or_default();
        match self.kind {
            StepKind::Typing if edit.range.start == last.end_after() => {
                last.text.push_str(&edit.text);
                last_inverse.range.end = last.end_after();
                true
            }
            StepKind::Deleting if edit.range.end == last.range.start => {
                last.range.start = edit.range.start;
                last_inverse.range = edit.range.start..edit.range.start;
                last_inverse.text.insert_str(0, removed);
                true
            }
            StepKind::Deleting if edit.range.start == last.range.start => {
                last.range.end += edit.range.len();
                last_inverse.text.push_str(removed);
                true
            }
            _ => false,
        }
    }
}

/// Undo and redo steps. Typing on one line, and deleting piece by piece, join the step before them until something
/// else happens.
#[derive(Clone, Debug, Default)]
pub struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    joinable: bool,
}

impl History {
    /// Records `edits`, applied in order to `before`. Returns `false` when they do not fit it.
    pub fn record(&mut self, edits: Vec<TextEdit>, before: &str) -> bool {
        let Some(step) = Step::new(edits, before) else {
            return false;
        };
        self.redo.clear();
        let joined = self.joinable && self.undo.last_mut().is_some_and(|last| last.absorb(&step));
        self.joinable = step.kind != StepKind::Other;
        if !joined {
            self.undo.push(step);
            if self.undo.len() > UNDO_LIMIT {
                self.undo.remove(0);
            }
        }
        true
    }

    /// Takes back the last step: the edits to apply, in order.
    pub fn undo(&mut self) -> Option<Vec<TextEdit>> {
        let step = self.undo.pop()?;
        let edits = step.inverse.clone();
        self.redo.push(step);
        self.joinable = false;
        Some(edits)
    }

    /// Makes the last undone step again: the edits to apply, in order.
    pub fn redo(&mut self) -> Option<Vec<TextEdit>> {
        let step = self.redo.pop()?;
        let edits = step.edits.clone();
        self.undo.push(step);
        self.joinable = false;
        Some(edits)
    }

    /// Makes the next edit a step of its own.
    pub fn break_joining(&mut self) {
        self.joinable = false;
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.joinable = false;
    }
}

/// The text the views agree on, a revision that changes with every edit, and the undo history.
#[derive(Clone, Debug, Default)]
pub struct Document {
    text: String,
    revision: u64,
    history: History,
}

impl Document {
    #[cfg(test)]
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into(), revision: 0, history: History::default() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Changes whenever the text does.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Applies `edits` in order and records them as an undo step. Returns `false`, changing nothing, when they do
    /// not fit the text.
    pub fn edit(&mut self, edits: Vec<TextEdit>) -> bool {
        let Some(text) = apply_all(&self.text, &edits) else {
            return false;
        };
        if !self.history.record(edits, &self.text) {
            return false;
        }
        self.text = text;
        self.revision += 1;
        true
    }

    /// Replaces the whole text and forgets the history, as when a file is loaded into the tab.
    pub fn reset(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.revision += 1;
        self.history.clear();
    }

    /// Takes back the last step. Returns the edits applied, in order, and where the cursor goes: the end of the
    /// text the last of them put back.
    pub fn undo(&mut self) -> Option<(Vec<TextEdit>, usize)> {
        let edits = self.history.undo()?;
        self.replay(edits)
    }

    /// Makes the last undone step again, like [`Self::undo`].
    pub fn redo(&mut self) -> Option<(Vec<TextEdit>, usize)> {
        let edits = self.history.redo()?;
        self.replay(edits)
    }

    pub fn break_joining(&mut self) {
        self.history.break_joining();
    }

    fn replay(&mut self, edits: Vec<TextEdit>) -> Option<(Vec<TextEdit>, usize)> {
        let text = apply_all(&self.text, &edits)?;
        let cursor = edits.last().map(TextEdit::end_after).unwrap_or_default();
        self.text = text;
        self.revision += 1;
        Some((edits, cursor))
    }
}

/// The edits an editor view reported, each as the range it replaced and the text it put there, checked against
/// `before`. `None` when they do not fit it.
pub fn edits_in_order(before: &str, reported: Vec<(Range<usize>, String)>) -> Option<(Vec<TextEdit>, String)> {
    let mut text = before.to_string();
    let mut edits = Vec::with_capacity(reported.len());
    for (range, inserted) in reported {
        let edit = TextEdit::new(range, inserted);
        if !edit.apply(&mut text) {
            return None;
        }
        edits.push(edit);
    }
    Some((edits, text))
}

#[cfg(test)]
mod tests {
    use super::{Document, TextEdit, adjust_range, diff, edits_in_order};

    fn typed(document: &mut Document, at: usize, text: &str) {
        assert!(document.edit(vec![TextEdit::new(at..at, text)]));
    }

    fn deleted(document: &mut Document, range: std::ops::Range<usize>) {
        assert!(document.edit(vec![TextEdit::new(range, "")]));
    }

    #[test]
    fn typing_on_one_line_is_one_undo_step() {
        let mut document = Document::new("");
        typed(&mut document, 0, "S");
        typed(&mut document, 1, "E");
        typed(&mut document, 2, "L");
        assert_eq!(document.text(), "SEL");
        let (edits, cursor) = document.undo().unwrap();
        assert_eq!(edits, vec![TextEdit::new(0..3, "")]);
        assert_eq!(cursor, 0);
        assert_eq!(document.text(), "");
        assert!(document.undo().is_none());
        let (_, cursor) = document.redo().unwrap();
        assert_eq!(document.text(), "SEL");
        assert_eq!(cursor, 3);
    }

    #[test]
    fn a_newline_or_a_jump_starts_a_new_step() {
        let mut document = Document::new("");
        typed(&mut document, 0, "ab");
        typed(&mut document, 2, "\n");
        typed(&mut document, 3, "c");
        typed(&mut document, 0, "x");
        document.undo();
        assert_eq!(document.text(), "ab\nc");
        document.undo();
        assert_eq!(document.text(), "ab\n");
        document.undo();
        assert_eq!(document.text(), "ab");
        document.undo();
        assert_eq!(document.text(), "");
    }

    #[test]
    fn backspace_and_forward_delete_join_and_restore_the_text() {
        let mut document = Document::new("SELECT 1");
        deleted(&mut document, 7..8);
        deleted(&mut document, 6..7);
        deleted(&mut document, 5..6);
        assert_eq!(document.text(), "SELEC");
        let (edits, cursor) = document.undo().unwrap();
        assert_eq!(edits, vec![TextEdit::new(5..5, "T 1")]);
        assert_eq!(cursor, 8);
        assert_eq!(document.text(), "SELECT 1");

        let mut document = Document::new("abcdef");
        deleted(&mut document, 1..2);
        deleted(&mut document, 1..2);
        assert_eq!(document.text(), "adef");
        document.undo();
        assert_eq!(document.text(), "abcdef");
    }

    #[test]
    fn an_edit_after_undo_drops_the_redo_steps() {
        let mut document = Document::new("");
        typed(&mut document, 0, "a");
        document.undo();
        typed(&mut document, 0, "b");
        assert!(document.redo().is_none());
        assert_eq!(document.text(), "b");
    }

    #[test]
    fn several_edits_undo_together_in_reverse() {
        let mut document = Document::new("one two");
        assert!(document.edit(vec![TextEdit::new(4..7, "2"), TextEdit::new(0..3, "1")]));
        assert_eq!(document.text(), "1 2");
        document.undo();
        assert_eq!(document.text(), "one two");
        document.redo();
        assert_eq!(document.text(), "1 2");
    }

    #[test]
    fn edits_that_do_not_fit_change_nothing() {
        let mut document = Document::new("é");
        assert!(!document.edit(vec![TextEdit::new(1..1, "x")]));
        assert!(!document.edit(vec![TextEdit::new(0..9, "")]));
        assert_eq!(document.text(), "é");
        assert_eq!(document.revision(), 0);
        assert!(document.undo().is_none());
    }

    #[test]
    fn diff_finds_the_changed_part_on_character_boundaries() {
        assert_eq!(diff("abc", "abc"), None);
        assert_eq!(diff("SELECT 1", "SELECT 12"), Some(TextEdit::new(8..8, "2")));
        assert_eq!(diff("aXb", "ab"), Some(TextEdit::new(1..2, "")));
        assert_eq!(diff("日本", "日米"), Some(TextEdit::new(3..6, "米")));
        assert_eq!(diff("aaa", "aaaa"), Some(TextEdit::new(3..3, "a")));
    }

    #[test]
    fn selections_follow_edits_elsewhere() {
        let edit = TextEdit::new(2..4, "xyz");
        assert_eq!(adjust_range(0..1, std::slice::from_ref(&edit)), 0..1);
        assert_eq!(adjust_range(5..6, std::slice::from_ref(&edit)), 6..7);
        assert_eq!(adjust_range(3..3, std::slice::from_ref(&edit)), 5..5);
        assert_eq!(adjust_range(2..2, &[TextEdit::new(2..2, "ab")]), 2..2);
    }

    #[test]
    fn reported_edits_are_checked_in_order() {
        let (edits, text) = edits_in_order("ab", vec![(1..1, "X".into()), (3..3, "Y".into())]).unwrap();
        assert_eq!(text, "aXbY");
        assert_eq!(edits.len(), 2);
        assert!(edits_in_order("ab", vec![(5..5, "X".into())]).is_none());
    }
}
