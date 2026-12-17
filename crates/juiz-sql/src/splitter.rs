//! Splitting a script into statements the way the engine's command-line client would.
//!
//! Delimiters inside string literals, quoted identifiers, comments and PostgreSQL dollar-quoted bodies are
//! ignored. MySQL's `DELIMITER` client command is honored.

use std::ops::Range;

use juiz_core::DatabaseKind;

use crate::lexer::{LexemeKind, LexicalRules, is_whitespace, lexeme_at};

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

struct Scanner<'a> {
    bytes: &'a [u8],
    rules: LexicalRules,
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
            rules: LexicalRules::new(kind, backslash_escapes),
            index: 0,
            delimiter: b";".to_vec(),
            statement_start: 0,
            has_content: false,
            result: Vec::new(),
        }
    }

    fn statements(mut self) -> Vec<SqlStatement> {
        while self.index < self.bytes.len() {
            if self.rules.kind == DatabaseKind::MySql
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

            let Some(lexeme) = lexeme_at(self.bytes, self.index, self.rules) else {
                break;
            };
            match lexeme.kind {
                LexemeKind::Whitespace | LexemeKind::LineComment | LexemeKind::BlockComment | LexemeKind::ExecutableComment => {
                    self.index = lexeme.range.end;
                }
                LexemeKind::String | LexemeKind::QuotedName => {
                    self.has_content = true;
                    self.index = lexeme.range.end;
                }
                LexemeKind::Word | LexemeKind::Number | LexemeKind::Symbol => {
                    self.has_content = true;
                    self.index = (lexeme.range.start + 1..lexeme.range.end)
                        .find(|&position| self.matches(&self.delimiter, position))
                        .unwrap_or(lexeme.range.end);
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
        match before.iter().rposition(|&unit| !is_blank(unit)) {
            None => true,
            Some(position) => matches!(before[position], b'\n' | b'\r'),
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
        while position < self.bytes.len() && self.bytes[position] != b'\n' {
            position += 1;
        }
        self.index = position;
        Some(token)
    }

    fn matches(&self, pattern: &[u8], position: usize) -> bool {
        self.bytes.get(position..position + pattern.len()) == Some(pattern)
    }
}

fn is_blank(unit: u8) -> bool {
    unit == b' ' || unit == b'\t'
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
    fn keeps_dollar_signs_inside_postgresql_names() {
        let script = "SELECT a$$$ FROM t; SELECT b$$$";
        assert_eq!(texts(script, DatabaseKind::PostgreSql, false), ["SELECT a$$$ FROM t", "SELECT b$$$"]);
    }

    #[test]
    fn ends_postgresql_line_comments_at_a_carriage_return() {
        assert_eq!(texts("SELECT 1 -- a;\r; SELECT 2", DatabaseKind::PostgreSql, false), ["SELECT 1 -- a;", "SELECT 2"]);
    }

    #[test]
    fn finds_custom_delimiters_right_after_words_and_symbols() {
        let script = "DELIMITER $$\nBEGIN SELECT 1; END$$\nSELECT (2)$$\nDELIMITER //\nSELECT 3//SELECT 4";
        assert_eq!(mysql_texts(script), ["BEGIN SELECT 1; END", "SELECT (2)", "SELECT 3", "SELECT 4"]);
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
