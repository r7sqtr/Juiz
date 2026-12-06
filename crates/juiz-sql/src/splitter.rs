//! Splitting a script into statements the way the engine's command-line client would.
//!
//! Delimiters inside string literals, quoted identifiers, comments and PostgreSQL dollar-quoted bodies are
//! ignored. MySQL's `DELIMITER` client command is honored.

use std::ops::Range;

use juiz_core::DatabaseKind;

/// One statement of a script, with its place in the editor text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SqlStatement {
    pub text: String,
    /// UTF-8 byte range of `text` in the script.
    pub range: Range<usize>,
}

/// Splits a script into statements, trimmed of surrounding whitespace. Parts holding only comments and
/// whitespace are dropped.
pub fn split(script: &str, kind: DatabaseKind, backslash_escapes: bool) -> Vec<SqlStatement> {
    Scanner::new(script, kind, backslash_escapes).statements()
}

/// The statement the cursor is in, or the closest one before it when the cursor sits between statements.
/// `location` is a UTF-8 byte offset into the script.
pub fn statement_at(location: usize, statements: &[SqlStatement]) -> Option<&SqlStatement> {
    statements
        .iter()
        .find(|statement| statement.range.start <= location && location <= statement.range.end)
        .or_else(|| statements.iter().rev().find(|statement| statement.range.end < location))
        .or_else(|| statements.first())
}

const QUOTE: u8 = b'\'';
const DOUBLE_QUOTE: u8 = b'"';
const BACKTICK: u8 = b'`';
const DASH: u8 = b'-';
const HASH: u8 = b'#';
const SLASH: u8 = b'/';
const STAR: u8 = b'*';
const DOLLAR: u8 = b'$';
const BACKSLASH: u8 = b'\\';
const SPACE: u8 = b' ';
const TAB: u8 = b'\t';
const NEWLINE: u8 = b'\n';
const CARRIAGE_RETURN: u8 = b'\r';

struct Scanner<'a> {
    bytes: &'a [u8],
    kind: DatabaseKind,
    backslash_escapes: bool,
    index: usize,
    delimiter: Vec<u8>,
    statement_start: usize,
    has_content: bool,
    result: Vec<SqlStatement>,
}

impl<'a> Scanner<'a> {
    fn new(script: &'a str, kind: DatabaseKind, backslash_escapes: bool) -> Self {
        Self {
            bytes: script.as_bytes(),
            kind,
            backslash_escapes,
            index: 0,
            delimiter: b";".to_vec(),
            statement_start: 0,
            has_content: false,
            result: Vec::new(),
        }
    }

    fn statements(mut self) -> Vec<SqlStatement> {
        while self.index < self.bytes.len() {
            if self.kind == DatabaseKind::MySql
                && !self.has_content
                && self.is_at_line_start()
                && let Some(delimiter) = self.delimiter_command()
            {
                self.delimiter = delimiter;
                self.statement_start = self.index;
                continue;
            }
            if self.matches(&self.delimiter, self.index) {
                self.finish_statement(self.index);
                self.index += self.delimiter.len();
                self.statement_start = self.index;
                continue;
            }

            let current = self.bytes[self.index];
            match current {
                QUOTE => {
                    let escapes = self.backslash_escapes || (self.kind == DatabaseKind::PostgreSql && self.is_escape_string_prefix());
                    self.skip_quoted(QUOTE, escapes);
                }
                DOUBLE_QUOTE => self.skip_quoted(DOUBLE_QUOTE, self.kind == DatabaseKind::MySql && self.backslash_escapes),
                BACKTICK if self.kind == DatabaseKind::MySql => self.skip_quoted(BACKTICK, false),
                DASH if self.is_line_comment_start() => self.skip_to_line_end(),
                HASH if self.kind == DatabaseKind::MySql => self.skip_to_line_end(),
                SLASH if self.peek(self.index + 1) == Some(STAR) => self.skip_block_comment(),
                DOLLAR if self.kind == DatabaseKind::PostgreSql => match self.dollar_quote_tag() {
                    Some(tag) => self.skip_dollar_quoted(&tag),
                    None => {
                        self.has_content = true;
                        self.index += 1;
                    }
                },
                _ => {
                    if !is_whitespace(current) {
                        self.has_content = true;
                    }
                    self.index += 1;
                }
            }
        }
        self.finish_statement(self.bytes.len());
        self.result
    }

    fn finish_statement(&mut self, end: usize) {
        let has_content = std::mem::replace(&mut self.has_content, false);
        if !has_content {
            return;
        }
        let end = end.min(self.bytes.len());
        let mut start = self.statement_start.min(end);
        let mut finish = end;
        while start < finish && is_whitespace(self.bytes[start]) {
            start += 1;
        }
        while finish > start && is_whitespace(self.bytes[finish - 1]) {
            finish -= 1;
        }
        if finish <= start {
            return;
        }
        let text = String::from_utf8_lossy(&self.bytes[start..finish]).into_owned();
        self.result.push(SqlStatement { text, range: start..finish });
    }

    fn is_at_line_start(&self) -> bool {
        let before = &self.bytes[..self.index];
        match before.iter().rposition(|&unit| unit != SPACE && unit != TAB) {
            None => true,
            Some(position) => before[position] == NEWLINE || before[position] == CARRIAGE_RETURN,
        }
    }

    fn delimiter_command(&mut self) -> Option<Vec<u8>> {
        const KEYWORD: &[u8] = b"delimiter";
        let mut position = self.index;
        while position < self.bytes.len() && is_blank(self.bytes[position]) {
            position += 1;
        }
        if position + KEYWORD.len() >= self.bytes.len() {
            return None;
        }
        if !self.bytes[position..position + KEYWORD.len()].eq_ignore_ascii_case(KEYWORD) {
            return None;
        }
        position += KEYWORD.len();
        if !is_blank(self.bytes[position]) {
            return None;
        }
        while position < self.bytes.len() && is_blank(self.bytes[position]) {
            position += 1;
        }
        let token_start = position;
        while position < self.bytes.len() && !is_whitespace(self.bytes[position]) {
            position += 1;
        }
        if position == token_start {
            return None;
        }
        let token = self.bytes[token_start..position].to_vec();
        while position < self.bytes.len() && self.bytes[position] != NEWLINE {
            position += 1;
        }
        self.index = position;
        Some(token)
    }

    fn skip_quoted(&mut self, closing: u8, backslash_escapes: bool) {
        self.has_content = true;
        self.index += 1;
        while self.index < self.bytes.len() {
            let current = self.bytes[self.index];
            if backslash_escapes && current == BACKSLASH {
                self.index += 2;
                continue;
            }
            if current == closing {
                if self.peek(self.index + 1) == Some(closing) {
                    self.index += 2;
                    continue;
                }
                self.index += 1;
                return;
            }
            self.index += 1;
        }
    }

    fn skip_to_line_end(&mut self) {
        while self.index < self.bytes.len() && self.bytes[self.index] != NEWLINE {
            self.index += 1;
        }
    }

    fn skip_block_comment(&mut self) {
        self.index += 2;
        let mut depth = 1;
        while self.index < self.bytes.len() {
            if self.kind == DatabaseKind::PostgreSql && self.bytes[self.index] == SLASH && self.peek(self.index + 1) == Some(STAR) {
                depth += 1;
                self.index += 2;
                continue;
            }
            if self.bytes[self.index] == STAR && self.peek(self.index + 1) == Some(SLASH) {
                depth -= 1;
                self.index += 2;
                if depth == 0 {
                    return;
                }
                continue;
            }
            self.index += 1;
        }
    }

    fn dollar_quote_tag(&self) -> Option<Vec<u8>> {
        if self.index > 0 && is_identifier_unit(self.bytes[self.index - 1]) {
            return None;
        }
        let mut position = self.index + 1;
        if self.peek(position).is_some_and(|first| first.is_ascii_digit()) {
            return None;
        }
        while self.peek(position).is_some_and(is_identifier_unit) {
            position += 1;
        }
        if self.peek(position) != Some(DOLLAR) {
            return None;
        }
        Some(self.bytes[self.index..=position].to_vec())
    }

    fn skip_dollar_quoted(&mut self, tag: &[u8]) {
        self.has_content = true;
        self.index += tag.len();
        while self.index < self.bytes.len() {
            if self.matches(tag, self.index) {
                self.index += tag.len();
                return;
            }
            self.index += 1;
        }
    }

    fn is_line_comment_start(&self) -> bool {
        if self.peek(self.index + 1) != Some(DASH) {
            return false;
        }
        if self.kind != DatabaseKind::MySql {
            return true;
        }
        match self.peek(self.index + 2) {
            None => true,
            Some(next) => is_whitespace(next) || next < 0x20,
        }
    }

    fn is_escape_string_prefix(&self) -> bool {
        if self.index == 0 || !matches!(self.bytes[self.index - 1], b'E' | b'e') {
            return false;
        }
        self.index < 2 || !is_identifier_unit(self.bytes[self.index - 2])
    }

    fn matches(&self, pattern: &[u8], position: usize) -> bool {
        self.bytes.get(position..position + pattern.len()) == Some(pattern)
    }

    fn peek(&self, position: usize) -> Option<u8> {
        self.bytes.get(position).copied()
    }
}

fn is_blank(unit: u8) -> bool {
    unit == SPACE || unit == TAB
}

fn is_whitespace(unit: u8) -> bool {
    matches!(unit, SPACE | TAB | NEWLINE | CARRIAGE_RETURN | 0x0C | 0x0B)
}

fn is_identifier_unit(unit: u8) -> bool {
    unit.is_ascii_alphanumeric() || unit == b'_' || unit >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(script: &str, kind: DatabaseKind, backslash_escapes: bool) -> Vec<String> {
        split(script, kind, backslash_escapes).into_iter().map(|statement| statement.text).collect()
    }

    fn mysql_texts(script: &str) -> Vec<String> {
        texts(script, DatabaseKind::MySql, true)
    }

    #[test]
    fn splits_on_semicolons_and_trims_whitespace() {
        assert_eq!(mysql_texts("SELECT 1;\n  SELECT 2 ;\n\nSELECT 3"), ["SELECT 1", "SELECT 2", "SELECT 3"]);
    }

    #[test]
    fn ignores_delimiters_in_strings_identifiers_and_comments() {
        let script = ["SELECT 'a;b', \"c;d\", `e;f` FROM t; -- x; y", "# mysql; comment", "/* block; comment */ SELECT 2;"].join("\n");

        assert_eq!(
            mysql_texts(&script),
            ["SELECT 'a;b', \"c;d\", `e;f` FROM t", "-- x; y\n# mysql; comment\n/* block; comment */ SELECT 2"]
        );
    }

    #[test]
    fn handles_doubled_quotes() {
        assert_eq!(mysql_texts("SELECT 'it''s; fine'; SELECT 2"), ["SELECT 'it''s; fine'", "SELECT 2"]);
    }

    #[test]
    fn follows_backslash_escape_mode() {
        assert_eq!(texts(r"SELECT 'a\';b'; SELECT 2", DatabaseKind::MySql, true), [r"SELECT 'a\';b'", "SELECT 2"]);
        assert_eq!(texts(r"SELECT 'a\'; SELECT 2", DatabaseKind::MySql, false), [r"SELECT 'a\'", "SELECT 2"]);
    }

    #[test]
    fn requires_space_after_double_dash_on_mysql() {
        assert_eq!(texts("SELECT 1--1; SELECT 2", DatabaseKind::MySql, true), ["SELECT 1--1", "SELECT 2"]);
        assert_eq!(texts("SELECT 1--1; SELECT 2", DatabaseKind::PostgreSql, false), ["SELECT 1--1; SELECT 2"]);
    }

    #[test]
    fn keeps_dollar_quoted_bodies_together() {
        let script = [
            "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END; $$;",
            "DO $body$ BEGIN PERFORM 1; END $body$;",
            "SELECT $1::int;",
        ]
        .join("\n");

        let statements = texts(&script, DatabaseKind::PostgreSql, false);

        assert_eq!(statements.len(), 3);
        assert!(statements[0].ends_with("END; $$"));
        assert_eq!(statements[1], "DO $body$ BEGIN PERFORM 1; END $body$");
        assert_eq!(statements[2], "SELECT $1::int");
    }

    #[test]
    fn handles_nested_block_comments_on_postgresql() {
        let script = "/* a /* b; */ c; */ SELECT 1; SELECT 2";
        assert_eq!(texts(script, DatabaseKind::PostgreSql, false).last().map(String::as_str), Some("SELECT 2"));
        assert_eq!(texts(script, DatabaseKind::PostgreSql, false).len(), 2);
    }

    #[test]
    fn honors_mysql_delimiter_command() {
        let script = [
            "DELIMITER //",
            "CREATE PROCEDURE p()",
            "BEGIN",
            "  SELECT 1;",
            "  SELECT 2;",
            "END //",
            "DELIMITER ;",
            "CALL p();",
        ]
        .join("\n");

        let statements = mysql_texts(&script);

        assert_eq!(statements.len(), 2);
        assert!(statements[0].starts_with("CREATE PROCEDURE p()"));
        assert!(statements[0].ends_with("END"));
        assert_eq!(statements[1], "CALL p()");
    }

    #[test]
    fn skips_comment_only_tail() {
        assert_eq!(mysql_texts("SELECT 1; -- trailing note"), ["SELECT 1"]);
    }

    #[test]
    fn reports_utf8_byte_ranges_after_non_ascii_text() {
        let script = "SELECT '日本🦌';\nSELECT 2";

        let statements = split(script, DatabaseKind::MySql, true);

        assert_eq!(statements.len(), 2);
        assert_eq!(&script[statements[1].range.clone()], "SELECT 2");
        assert_eq!(&script[statements[0].range.clone()], "SELECT '日本🦌'");
        assert_eq!(statements[0].range, 0..19);
        assert_eq!(statements[1].range, 21..29);
    }

    #[test]
    fn finds_statement_at_cursor() {
        let script = "SELECT 1;\n\nSELECT 2;";
        let statements = split(script, DatabaseKind::MySql, true);
        let text_at = |location: usize| statement_at(location, &statements).map(|statement| statement.text.as_str());

        assert_eq!(text_at(3), Some("SELECT 1"));
        assert_eq!(text_at(10), Some("SELECT 1"));
        assert_eq!(text_at(12), Some("SELECT 2"));
        assert_eq!(text_at(script.len()), Some("SELECT 2"));
    }
}
