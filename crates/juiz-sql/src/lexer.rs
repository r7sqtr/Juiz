//! Cutting SQL into strings, quoted names, comments, words and symbols the way the server's own lexer does.
//! The statement splitter, the read-only check, the raw filter check and the password masking share it.

use std::ops::Range;

use juiz_core::{DatabaseKind, SqlDialect};

/// The server settings that decide where strings and comments end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LexicalRules {
    pub(crate) kind: DatabaseKind,
    /// Whether `\` escapes in strings: MySQL without `NO_BACKSLASH_ESCAPES`, PostgreSQL with
    /// `standard_conforming_strings = off`. PostgreSQL's `E'...'` strings have escapes either way.
    pub(crate) backslash_escapes: bool,
    /// Whether `"..."` is a name on MySQL, as with `ANSI_QUOTES`. It always is on PostgreSQL.
    pub(crate) ansi_quotes: bool,
    /// Whether the text inside MySQL's `/*!...*/` is cut up as SQL instead of being skipped as one comment.
    pub(crate) opens_executable_comments: bool,
}

impl LexicalRules {
    pub(crate) fn new(kind: DatabaseKind, backslash_escapes: bool) -> Self {
        Self { kind, backslash_escapes, ansi_quotes: false, opens_executable_comments: false }
    }

    /// The same rules on a MySQL server with `ANSI_QUOTES`, when that would read `sql` differently.
    pub(crate) fn with_ansi_quotes(self, sql: &str) -> Option<Self> {
        (self.kind == DatabaseKind::MySql && sql.contains('"')).then_some(Self { ansi_quotes: true, ..self })
    }
}

impl From<&SqlDialect> for LexicalRules {
    fn from(dialect: &SqlDialect) -> Self {
        Self::new(dialect.kind, dialect.backslash_escapes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LexemeKind {
    Whitespace,
    LineComment,
    BlockComment,
    /// MySQL's `/*!...*/` and MariaDB's `/*M!...*/`, whose text the server runs. With
    /// [`LexicalRules::opens_executable_comments`], only the opening.
    ExecutableComment,
    String,
    QuotedName,
    Word,
    /// A run of digits. Letters after it are a word of their own.
    Number,
    /// One byte that is none of the above.
    Symbol,
}

/// One piece of SQL. Lexemes follow each other without gaps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lexeme {
    pub(crate) kind: LexemeKind,
    /// UTF-8 byte range in the SQL, with quotes, comment marks and an `E` prefix.
    pub(crate) range: Range<usize>,
    /// The part between the quotes or comment marks; the whole range for other kinds.
    pub(crate) content: Range<usize>,
    /// Whether a string, quoted name or block comment ends before the SQL does.
    pub(crate) is_closed: bool,
    /// Whether every server version ends the piece here.
    pub(crate) is_certain: bool,
}

impl Lexeme {
    fn plain(kind: LexemeKind, range: Range<usize>) -> Self {
        Self { kind, content: range.clone(), range, is_closed: true, is_certain: true }
    }
}

/// The lexemes of `sql` in order.
pub(crate) fn lexemes(sql: &str, rules: LexicalRules) -> impl Iterator<Item = Lexeme> + '_ {
    let mut index = 0;
    std::iter::from_fn(move || {
        let lexeme = lexeme_at(sql.as_bytes(), index, rules)?;
        index = lexeme.range.end;
        Some(lexeme)
    })
}

/// The lexeme that starts at `start`, which must be where the one before it ends. `None` at the end of `bytes`.
pub(crate) fn lexeme_at(bytes: &[u8], start: usize, rules: LexicalRules) -> Option<Lexeme> {
    let unit = *bytes.get(start)?;
    let next = bytes.get(start + 1).copied();
    let mysql = rules.kind == DatabaseKind::MySql;
    Some(match unit {
        _ if is_whitespace(unit) => Lexeme::plain(LexemeKind::Whitespace, start..scan(bytes, start, is_whitespace)),
        b'\'' => quoted(bytes, start, start, LexemeKind::String, rules.backslash_escapes),
        b'"' if mysql && !rules.ansi_quotes => quoted(bytes, start, start, LexemeKind::String, rules.backslash_escapes),
        b'"' => quoted(bytes, start, start, LexemeKind::QuotedName, false),
        b'`' if mysql => quoted(bytes, start, start, LexemeKind::QuotedName, false),
        b'-' if next == Some(b'-') && (!mysql || bytes.get(start + 2).is_none_or(|after| *after <= b' ' || *after == 0x7F)) => {
            line_comment(bytes, start, start + 2, mysql)
        }
        b'#' if mysql => line_comment(bytes, start, start + 1, mysql),
        b'/' if next == Some(b'*') => block_comment(bytes, start, rules),
        b'$' if !mysql => dollar_quoted(bytes, start).unwrap_or_else(|| Lexeme::plain(LexemeKind::Symbol, start..start + 1)),
        _ if unit.is_ascii_digit() => Lexeme::plain(LexemeKind::Number, start..scan(bytes, start, |unit| unit.is_ascii_digit())),
        _ if is_identifier_unit(unit) || unit == b'$' => word(bytes, start, mysql),
        _ => Lexeme::plain(LexemeKind::Symbol, start..start + 1),
    })
}

fn word(bytes: &[u8], start: usize, mysql: bool) -> Lexeme {
    let end = scan(bytes, start, |unit| is_identifier_unit(unit) || unit == b'$');
    let text = &bytes[start..end];
    if !mysql && bytes.get(end) == Some(&b'\'') {
        match text {
            b"e" | b"E" => return escape_string(bytes, start, end),
            b"b" | b"B" | b"x" | b"X" => return quoted(bytes, start, end, LexemeKind::String, false),
            _ => {}
        }
    }
    let may_open_dollar_quotes = mysql && text.starts_with(b"$") && text.iter().filter(|&&unit| unit == b'$').count() > 1;
    Lexeme { is_certain: !may_open_dollar_quotes, ..Lexeme::plain(LexemeKind::Word, start..end) }
}

/// The quoted piece whose opening quote is at `quote`, at or after `start`.
fn quoted(bytes: &[u8], start: usize, quote: usize, kind: LexemeKind, escapes: bool) -> Lexeme {
    let (end, is_closed) = quoted_end(bytes, quote, escapes);
    Lexeme { kind, range: start..end, content: quote + 1..if is_closed { end - 1 } else { end }, is_closed, is_certain: true }
}

/// Where the quoted piece opened at `quote` ends, and whether its closing quote is there.
fn quoted_end(bytes: &[u8], quote: usize, escapes: bool) -> (usize, bool) {
    let closing = bytes[quote];
    let mut index = quote + 1;
    while let Some(&unit) = bytes.get(index) {
        if escapes && unit == b'\\' {
            index += 2;
        } else if unit != closing {
            index += 1;
        } else if bytes.get(index + 1) == Some(&closing) {
            index += 2;
        } else {
            return (index + 1, true);
        }
    }
    (bytes.len(), false)
}

/// PostgreSQL's `E'...'` with the parts that continue it after a line break, which keep its escapes.
fn escape_string(bytes: &[u8], start: usize, quote: usize) -> Lexeme {
    let mut lexeme = quoted(bytes, start, quote, LexemeKind::String, true);
    while lexeme.is_closed
        && let Some(next) = continued_string(bytes, lexeme.range.end)
    {
        let part = quoted(bytes, next, next, LexemeKind::String, true);
        lexeme.range.end = part.range.end;
        lexeme.content.end = part.content.end;
        lexeme.is_closed = part.is_closed;
    }
    lexeme
}

fn continued_string(bytes: &[u8], end: usize) -> Option<usize> {
    let mut index = end;
    let mut saw_newline = false;
    loop {
        match *bytes.get(index)? {
            b'\n' | b'\r' => {
                saw_newline = true;
                index += 1;
            }
            unit if is_whitespace(unit) => index += 1,
            b'-' if bytes.get(index + 1) == Some(&b'-') => index = line_end(bytes, index, false),
            b'\'' if saw_newline => return Some(index),
            _ => return None,
        }
    }
}

fn line_comment(bytes: &[u8], start: usize, content: usize, mysql: bool) -> Lexeme {
    let end = line_end(bytes, start, mysql);
    Lexeme { content: content.min(end)..end, ..Lexeme::plain(LexemeKind::LineComment, start..end) }
}

/// PostgreSQL ends line comments at either line break, MySQL only at a line feed.
fn line_end(bytes: &[u8], start: usize, mysql: bool) -> usize {
    scan(bytes, start, |unit| unit != b'\n' && (mysql || unit != b'\r'))
}

fn block_comment(bytes: &[u8], start: usize, rules: LexicalRules) -> Lexeme {
    let mysql = rules.kind == DatabaseKind::MySql;
    let mark = &bytes[start + 2..];
    let executable = match mark {
        [b'!', ..] if mysql => Some(start + 3),
        [b'M', b'!', ..] if mysql => Some(start + 4),
        _ => None,
    };
    if let Some(after_mark) = executable.filter(|_| rules.opens_executable_comments) {
        return Lexeme::plain(LexemeKind::ExecutableComment, start..scan(bytes, after_mark, |unit| unit.is_ascii_digit()));
    }
    let mut index = start + 2;
    let mut depth = 1usize;
    while depth > 0 && index < bytes.len() {
        match (bytes[index], bytes.get(index + 1)) {
            (b'*', Some(b'/')) => {
                depth -= 1;
                index += 2;
            }
            (b'/', Some(b'*')) if !mysql => {
                depth += 1;
                index += 2;
            }
            _ => index += 1,
        }
    }
    let is_closed = depth == 0;
    let content = start + 2..if is_closed { index - 2 } else { index };
    let is_hint = mysql && mark.starts_with(b"+");
    Lexeme {
        kind: if executable.is_some() { LexemeKind::ExecutableComment } else { LexemeKind::BlockComment },
        is_closed,
        is_certain: !is_hint || !ends_inside_quotes(&bytes[content.clone()]),
        range: start..index,
        content,
    }
}

/// Whether a quote opened in `text` is still open at its end.
fn ends_inside_quotes(text: &[u8]) -> bool {
    text.iter()
        .fold(None, |open, &unit| match open {
            Some(quote) if quote == unit => None,
            None if matches!(unit, b'\'' | b'"' | b'`') => Some(unit),
            _ => open,
        })
        .is_some()
}

/// PostgreSQL's `$tag$...$tag$` at `start`, or `None` when the `$` opens none, as in `$1`.
fn dollar_quoted(bytes: &[u8], start: usize) -> Option<Lexeme> {
    if bytes.get(start + 1).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let tag_end = scan(bytes, start + 1, is_identifier_unit);
    if bytes.get(tag_end) != Some(&b'$') {
        return None;
    }
    let tag = &bytes[start..=tag_end];
    let body = tag_end + 1;
    let closing = bytes[body..].windows(tag.len()).position(|window| window == tag).map(|offset| body + offset);
    Some(Lexeme {
        kind: LexemeKind::String,
        range: start..closing.map_or(bytes.len(), |closing| closing + tag.len()),
        content: body..closing.unwrap_or(bytes.len()),
        is_closed: closing.is_some(),
        is_certain: true,
    })
}

fn scan(bytes: &[u8], start: usize, continues: impl Fn(u8) -> bool) -> usize {
    bytes[start..].iter().position(|&unit| !continues(unit)).map_or(bytes.len(), |offset| start + offset)
}

pub(crate) fn is_whitespace(unit: u8) -> bool {
    matches!(unit, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}

/// Letters, digits, `_` and every byte of a non-ASCII character.
fn is_identifier_unit(unit: u8) -> bool {
    unit.is_ascii_alphanumeric() || unit == b'_' || unit >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(sql: &str, kind: DatabaseKind, backslash_escapes: bool) -> Vec<(LexemeKind, &str)> {
        lexemes(sql, LexicalRules::new(kind, backslash_escapes))
            .filter(|lexeme| lexeme.kind != LexemeKind::Whitespace)
            .map(|lexeme| (lexeme.kind, &sql[lexeme.range]))
            .collect()
    }

    #[test]
    fn lexemes_cover_the_text_without_gaps() {
        let samples = [
            "SELECT 'a\\", "/*", "/*/", "--", "$", "$a", "$$", "$$x", "E'", "x'", "'", "\"", "`", "/*!", "/*M!5", "日本🦌 '🦌\\", "'\\🦌", "a$b$c",
            "1a$$b$$", "\u{0}",
        ];
        for sql in samples {
            for kind in DatabaseKind::ALL {
                for escapes in [true, false] {
                    let mut end = 0;
                    for lexeme in lexemes(sql, LexicalRules::new(kind, escapes)) {
                        assert_eq!(lexeme.range.start, end, "{sql}");
                        assert!(lexeme.range.end > end && sql.get(lexeme.range.clone()).is_some() && sql.get(lexeme.content).is_some(), "{sql}");
                        end = lexeme.range.end;
                    }
                    assert_eq!(end, sql.len(), "{sql}");
                }
            }
        }
    }

    #[test]
    fn continues_escape_strings_after_line_breaks() {
        let sql = "E'a' -- note\n  '\\'' x";
        assert_eq!(shown(sql, DatabaseKind::PostgreSql, false), [(LexemeKind::String, "E'a' -- note\n  '\\''"), (LexemeKind::Word, "x")]);
        assert_eq!(shown("E'a' '\\' x", DatabaseKind::PostgreSql, false).len(), 3);
    }

    #[test]
    fn reads_bit_strings_without_escapes() {
        assert_eq!(shown("B'\\' x", DatabaseKind::PostgreSql, true), [(LexemeKind::String, "B'\\'"), (LexemeKind::Word, "x")]);
    }

    #[test]
    fn ends_line_comments_where_the_server_does() {
        assert_eq!(shown("--x\ry", DatabaseKind::PostgreSql, false), [(LexemeKind::LineComment, "--x"), (LexemeKind::Word, "y")]);
        assert_eq!(shown("-- x\ry", DatabaseKind::MySql, true), [(LexemeKind::LineComment, "-- x\ry")]);
        assert_eq!(shown("--\u{1}x", DatabaseKind::MySql, true), [(LexemeKind::LineComment, "--\u{1}x")]);
        assert_eq!(shown("--x", DatabaseKind::MySql, true).len(), 3);
    }

    #[test]
    fn doubts_hints_that_end_inside_a_quote_and_dollar_quotes_on_mysql() {
        let doubtful = |sql: &str| lexemes(sql, LexicalRules::new(DatabaseKind::MySql, true)).any(|lexeme| !lexeme.is_certain);
        assert!(doubtful("SELECT /*+ QB_NAME(`*/`) */ 1"));
        assert!(doubtful("SELECT $$ ' $$"));
        assert!(!doubtful("SELECT /*+ QB_NAME(`q`) */ $a, b$$ FROM t"));
    }
}
