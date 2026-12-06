//! Find-in-grid state for the rows already loaded into one grid, as `GridSearch.swift` keeps it.

use std::collections::HashSet;

use juiz_core::CellValue;
use juiz_core::result_tools::{CellPosition, SEARCH_LIMIT, search_matches};

/// What the find bar says about the matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindStatus {
    /// Nothing to search for yet.
    Blank,
    NoMatches,
    /// The current match, counted from 1, and how many there are.
    Match { index: usize, count: usize },
}

/// The search text and the cells it matches, in result coordinates.
#[derive(Clone, Debug, Default)]
pub struct FindState {
    visible: bool,
    text: String,
    matches: Vec<CellPosition>,
    match_set: HashSet<CellPosition>,
    current: Option<usize>,
}

impl FindState {
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn has_matches(&self) -> bool {
        !self.matches.is_empty()
    }

    pub fn current_match(&self) -> Option<CellPosition> {
        self.current.and_then(|index| self.matches.get(index).copied())
    }

    /// Whether the cell at `row` and result column `column` matches the search.
    pub fn is_match(&self, row: usize, column: usize) -> bool {
        self.visible && !self.match_set.is_empty() && self.match_set.contains(&CellPosition::new(row, column))
    }

    pub fn is_current(&self, row: usize, column: usize) -> bool {
        self.visible && self.current_match() == Some(CellPosition::new(row, column))
    }

    pub fn status(&self) -> FindStatus {
        if self.text.trim().is_empty() {
            return FindStatus::Blank;
        }
        match self.current {
            Some(index) => FindStatus::Match { index: index + 1, count: self.matches.len() },
            None => FindStatus::NoMatches,
        }
    }

    /// Opens the bar and searches `rows` for the text already typed.
    pub fn show(&mut self, rows: &[Vec<CellValue>]) {
        self.visible = true;
        self.refresh(rows);
    }

    pub fn hide(&mut self) {
        self.visible = false;
        self.matches.clear();
        self.match_set.clear();
        self.current = None;
    }

    /// Searches `rows` for new text, starting from the first match.
    pub fn set_text(&mut self, text: &str, rows: &[Vec<CellValue>]) {
        if self.text == text {
            return;
        }
        self.text = text.to_string();
        self.current = None;
        self.refresh(rows);
    }

    /// Searches `rows` again, keeping the current match when it still matches.
    pub fn refresh(&mut self, rows: &[Vec<CellValue>]) {
        let previous = self.current_match();
        self.matches = if self.visible { search_matches(rows, &self.text, SEARCH_LIMIT) } else { Vec::new() };
        self.match_set = self.matches.iter().copied().collect();
        self.current = match previous.and_then(|previous| self.matches.iter().position(|position| *position == previous)) {
            Some(index) => Some(index),
            None if self.matches.is_empty() => None,
            None => Some(0),
        };
    }

    /// Moves to the next match, wrapping around after the last.
    pub fn next(&mut self) -> Option<CellPosition> {
        if self.matches.is_empty() {
            return None;
        }
        self.current = Some(self.current.map_or(0, |index| (index + 1) % self.matches.len()));
        self.current_match()
    }

    /// Moves to the previous match, wrapping around before the first.
    pub fn previous(&mut self) -> Option<CellPosition> {
        if self.matches.is_empty() {
            return None;
        }
        let count = self.matches.len();
        self.current = Some(self.current.map_or(count - 1, |index| (index + count - 1) % count));
        self.current_match()
    }
}

#[cfg(test)]
mod tests {
    use juiz_core::CellValue;
    use juiz_core::result_tools::CellPosition;

    use super::{FindState, FindStatus};

    fn rows() -> Vec<Vec<CellValue>> {
        let text = |value: &str| CellValue::Text(value.into());
        vec![vec![text("apple"), text("Banana")], vec![CellValue::Null, text("APPLE pie")], vec![text("ｱｯﾌﾟﾙ"), text("cherry")]]
    }

    #[test]
    fn finds_matches_and_wraps_around() {
        let rows = rows();
        let mut find = FindState::default();
        find.show(&rows);
        assert_eq!(find.status(), FindStatus::Blank);
        find.set_text("apple", &rows);
        assert_eq!(find.status(), FindStatus::Match { index: 1, count: 2 });
        assert!(find.is_current(0, 0));
        assert!(find.is_match(1, 1));
        assert!(!find.is_match(0, 1));
        assert_eq!(find.next(), Some(CellPosition::new(1, 1)));
        assert_eq!(find.next(), Some(CellPosition::new(0, 0)));
        assert_eq!(find.previous(), Some(CellPosition::new(1, 1)));
        find.set_text("zzz", &rows);
        assert_eq!(find.status(), FindStatus::NoMatches);
        assert_eq!(find.next(), None);
    }

    #[test]
    fn keeps_the_current_match_when_rows_change() {
        let mut rows = rows();
        let mut find = FindState::default();
        find.show(&rows);
        find.set_text("apple", &rows);
        find.next();
        rows.insert(0, vec![CellValue::Text("apple tart".into()), CellValue::Null]);
        rows.remove(1);
        find.refresh(&rows);
        assert_eq!(find.current_match(), Some(CellPosition::new(1, 1)));
        assert_eq!(find.status(), FindStatus::Match { index: 2, count: 2 });
    }

    #[test]
    fn hiding_clears_the_highlights() {
        let rows = rows();
        let mut find = FindState::default();
        find.show(&rows);
        find.set_text("cherry", &rows);
        assert!(find.is_match(2, 1));
        find.hide();
        assert!(!find.is_match(2, 1));
        assert!(!find.is_current(2, 1));
        find.show(&rows);
        assert!(find.is_current(2, 1));
    }
}
