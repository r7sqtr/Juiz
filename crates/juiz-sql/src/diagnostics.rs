//! Checks on SQL while it is being typed, without sending it to the server: unclosed quotes, comments and
//! parentheses, misplaced commas and conditions, writes without WHERE, and, when a catalog is given, tables and
//! `alias.column` names that do not exist.

use std::collections::HashSet;
use std::ops::Range;

use juiz_core::DatabaseKind;

use crate::completion::SqlCompletionCatalog;
use crate::formatter::{Token, TokenKind, is_keyword, tokens};
use crate::scope::{References, SqlScope, eq_ignore_case, identifier, references};

/// How serious a [`SqlDiagnostic`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SqlDiagnosticSeverity {
    /// The statement will not run as written.
    Error,
    /// A name the catalog does not know, or a statement that changes every row; it may still be intended.
    Warning,
}

/// A problem found in SQL while it is being typed.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SqlDiagnostic {
    /// UTF-8 byte range in the script.
    pub range: Range<usize>,
    pub severity: SqlDiagnosticSeverity,
    /// The English message; the app translates it.
    pub message: String,
}

const CLAUSE_WORDS: &[&str] = &[
    "FROM", "WHERE", "GROUP", "ORDER", "HAVING", "LIMIT", "OFFSET", "UNION", "INTERSECT", "EXCEPT", "JOIN", "LEFT", "RIGHT", "INNER", "OUTER",
    "CROSS", "FULL", "ON", "SET", "VALUES", "RETURNING", "WINDOW",
];
const CONDITION_WORDS: &[&str] = &["WHERE", "ON", "HAVING", "AND", "OR"];
const TIME_UNITS: &[&str] = &["MICROSECOND", "SECOND", "MINUTE", "HOUR", "DAY", "WEEK", "MONTH", "QUARTER", "YEAR", "EPOCH", "DOW", "DOY"];
const ROW_VARIABLES: &[&str] = &["NEW", "OLD", "EXCLUDED"];
const BARE_WORDS: &[&str] = &[
    "UNKNOWN",
    "CURRENT_USER",
    "SESSION_USER",
    "USER",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "CURRENT_TIME",
    "CURRENT_SCHEMA",
    "CURRENT_CATALOG",
    "CURRENT_ROLE",
];

/// Problems in `text`, ordered by position. Name checks run only when `catalog` lists at least one table.
pub fn check(text: &str, kind: DatabaseKind, catalog: Option<&SqlCompletionCatalog>) -> Vec<SqlDiagnostic> {
    let all_tokens = tokens(text, kind);
    let mut diagnostics = lexical(&all_tokens);
    let statements = split(without_comments(&all_tokens));
    let defined = defined_names(&statements);
    for statement in &statements {
        diagnostics.extend(parentheses(statement));
        diagnostics.extend(structure(statement, kind));
        if let Some(write) = unfiltered_write(statement) {
            let message = if upper(Some(write)) == "DELETE" {
                "DELETE without WHERE. Every row will be deleted."
            } else {
                "UPDATE without WHERE. Every row will change."
            };
            diagnostics.push(diagnostic(write, SqlDiagnosticSeverity::Warning, message));
        }
        if let Some(catalog) = catalog
            && !catalog.tables.is_empty()
        {
            diagnostics.extend(names(statement, catalog, &defined));
        }
    }
    diagnostics.sort_by_key(|diagnostic| diagnostic.range.start);
    diagnostics
}

/// `"UPDATE"` or `"DELETE"` when a statement in `sql` changes every row of its table because it has no WHERE.
pub fn unfiltered_write_keyword(sql: &str, kind: DatabaseKind) -> Option<&'static str> {
    let all_tokens = tokens(sql, kind);
    split(without_comments(&all_tokens))
        .iter()
        .find_map(|statement| unfiltered_write(statement))
        .map(|write| if upper(Some(write)) == "DELETE" { "DELETE" } else { "UPDATE" })
}

/// The first word of `sql` in upper case, past comments.
pub fn first_keyword(sql: &str, kind: DatabaseKind) -> Option<String> {
    without_comments(&tokens(sql, kind)).first().map(|token| upper(Some(token)))
}

fn without_comments<'a>(tokens: &[Token<'a>]) -> Vec<Token<'a>> {
    tokens.iter().filter(|token| !matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment)).copied().collect()
}

/// The UPDATE or DELETE keyword of a statement that has no WHERE at the top level.
fn unfiltered_write<'t, 'a>(tokens: &'t [Token<'a>]) -> Option<&'t Token<'a>> {
    let first = tokens.first()?;
    if !matches!(upper(Some(first)).as_str(), "UPDATE" | "DELETE") {
        return None;
    }
    let mut depth = 0i64;
    for token in tokens {
        if token.kind == TokenKind::Punctuation && token.text == "(" {
            depth += 1;
        } else if token.kind == TokenKind::Punctuation && token.text == ")" {
            depth -= 1;
        } else if depth == 0 && upper(Some(token)) == "WHERE" {
            return None;
        }
    }
    Some(first)
}

fn range(token: &Token<'_>) -> Range<usize> {
    token.start..token.start + token.text.len().max(1)
}

fn diagnostic(token: &Token<'_>, severity: SqlDiagnosticSeverity, message: impl Into<String>) -> SqlDiagnostic {
    SqlDiagnostic { range: range(token), severity, message: message.into() }
}

fn upper(token: Option<&Token<'_>>) -> String {
    token.filter(|token| token.kind == TokenKind::Word).map(Token::upper).unwrap_or_default()
}

fn lexical(tokens: &[Token<'_>]) -> Vec<SqlDiagnostic> {
    tokens
        .iter()
        .filter_map(|token| match token.kind {
            TokenKind::String | TokenKind::QuotedIdentifier => {
                let quote = token.text.chars().next().filter(|quote| matches!(quote, '\'' | '"' | '`'))?;
                let closed = token.text.chars().count() >= 2 && token.text.ends_with(quote);
                (!closed).then(|| diagnostic(token, SqlDiagnosticSeverity::Error, "This quote is not closed."))
            }
            TokenKind::BlockComment => {
                let closed = token.text.ends_with("*/") && token.text.chars().count() >= 4;
                (!closed).then(|| diagnostic(token, SqlDiagnosticSeverity::Error, "This comment is not closed."))
            }
            _ => None,
        })
        .collect()
}

fn split<'a>(tokens: Vec<Token<'a>>) -> Vec<Vec<Token<'a>>> {
    let mut statements: Vec<Vec<Token<'a>>> = vec![Vec::new()];
    for token in tokens {
        if token.kind == TokenKind::Punctuation && token.text == ";" {
            statements.push(Vec::new());
        } else if let Some(statement) = statements.last_mut() {
            statement.push(token);
        }
    }
    statements.retain(|statement| !statement.is_empty());
    statements
}

fn parentheses(tokens: &[Token<'_>]) -> Vec<SqlDiagnostic> {
    let mut open: Vec<&Token<'_>> = Vec::new();
    let mut diagnostics = Vec::new();
    for token in tokens.iter().filter(|token| token.kind == TokenKind::Punctuation) {
        if token.text == "(" {
            open.push(token);
        } else if token.text == ")" && open.pop().is_none() {
            diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Error, "This parenthesis has no opening one."));
        }
    }
    diagnostics.extend(open.into_iter().map(|token| diagnostic(token, SqlDiagnosticSeverity::Error, "This parenthesis is not closed.")));
    diagnostics
}

fn structure(tokens: &[Token<'_>], kind: DatabaseKind) -> Vec<SqlDiagnostic> {
    let mut diagnostics = Vec::new();
    let is_clause = |position: usize| {
        position < tokens.len()
            && CLAUSE_WORDS.contains(&upper(Some(&tokens[position])).as_str())
            && tokens.get(position + 1).is_none_or(|next| next.text != "(")
    };
    for (index, token) in tokens.iter().enumerate() {
        let previous = index.checked_sub(1).map(|before| &tokens[before]);
        let next = tokens.get(index + 1);
        let previous_text = previous.map(|token| token.text);
        let next_text = next.map(|token| token.text);
        let word = upper(Some(token));
        if next_text == Some("(") && token.kind == TokenKind::Word {
            continue;
        }
        if token.kind == TokenKind::Punctuation && token.text == "," {
            if next.is_none() || next_text == Some(")") || next_text == Some(",") || is_clause(index + 1) {
                diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Error, "This comma has nothing after it."));
            }
            if previous.is_none() || previous_text == Some("(") {
                diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Error, "This comma has nothing before it."));
            }
        } else if CONDITION_WORDS.contains(&word.as_str()) {
            if (word == "AND" || word == "OR")
                && (previous.is_none()
                    || previous_text == Some("(")
                    || previous_text == Some(",")
                    || CONDITION_WORDS.contains(&upper(previous).as_str()))
            {
                diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Error, format!("{word} has no condition before it.")));
                continue;
            }
            let next_word = upper(next);
            if next.is_none()
                || next_text == Some(")")
                || (is_clause(index + 1) && next_word != "ON")
                || matches!(next_word.as_str(), "WHERE" | "HAVING")
            {
                diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Error, format!("{word} has no condition after it.")));
            }
        } else if word == "FROM" || word == "JOIN" {
            let target = upper(next);
            if next.is_none()
                || next_text == Some(")")
                || next_text == Some(",")
                || (is_clause(index + 1) && target != "LEFT" && target != "RIGHT")
            {
                diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Error, format!("{word} has no table after it.")));
            }
        } else if word == "SELECT" && kind == DatabaseKind::MySql && upper(next) == "FROM" {
            diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Error, "SELECT has no columns."));
        }
    }
    diagnostics
}

/// Tables the script creates and CTE names, which the catalog does not know yet, lower-cased.
fn defined_names(statements: &[Vec<Token<'_>>]) -> HashSet<String> {
    let mut names = HashSet::new();
    for tokens in statements {
        for (index, token) in tokens.iter().enumerate() {
            let word = upper(Some(token));
            if (word == "TABLE" || word == "VIEW") && index > 0 {
                let mut position = index + 1;
                while position < tokens.len() && matches!(upper(Some(&tokens[position])).as_str(), "IF" | "NOT" | "EXISTS") {
                    position += 1;
                }
                if position + 2 < tokens.len() && tokens[position + 1].text == "." {
                    position += 2;
                }
                if let Some(name) = tokens.get(position).and_then(identifier) {
                    names.insert(name.to_lowercase());
                }
            }
            let names_common_table_expression = index + 2 < tokens.len()
                && upper(Some(&tokens[index + 1])) == "AS"
                && tokens[index + 2].text == "("
                && (index == 0 || matches!(upper(Some(&tokens[index - 1])).as_str(), "WITH" | "RECURSIVE") || tokens[index - 1].text == ",");
            if names_common_table_expression && let Some(name) = identifier(token) {
                names.insert(name.to_lowercase());
            }
        }
    }
    names
}

fn names(tokens: &[Token<'_>], catalog: &SqlCompletionCatalog, defined: &HashSet<String>) -> Vec<SqlDiagnostic> {
    let mut diagnostics = Vec::new();
    let references = references(tokens);
    let tables: HashSet<String> = catalog.tables.iter().map(|table| table.to_lowercase()).collect();
    let mut qualifiers: HashSet<String> = references.derived_aliases.iter().map(|alias| alias.to_lowercase()).collect();
    qualifiers.extend(defined.iter().cloned());
    qualifiers.extend(tables.iter().cloned());
    let mut table_tokens: HashSet<usize> = HashSet::new();
    for (binding, token) in &references.tables {
        table_tokens.insert(token.start);
        qualifiers.insert(binding.table.to_lowercase());
        if let Some(alias) = &binding.alias {
            qualifiers.insert(alias.to_lowercase());
        }
        if let Some(schema) = &binding.schema {
            qualifiers.insert(schema.to_lowercase());
        }
        let lowered = binding.table.to_lowercase();
        let is_system = lowered.starts_with("pg_") || lowered == "dual" || lowered.starts_with("information_schema");
        if binding.schema.is_none() && !is_system && !tables.contains(&lowered) && !defined.contains(&lowered) {
            diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Warning, format!("There is no table named {}.", binding.table)));
        }
    }
    let scope = SqlScope { bindings: references.tables.iter().map(|(binding, _)| binding.clone()).collect(), previous_word: None };

    for index in 0..tokens.len() {
        if !(index + 2 < tokens.len() && tokens[index + 1].text == ".") {
            continue;
        }
        let (Some(qualifier), Some(column)) = (identifier(&tokens[index]), identifier(&tokens[index + 2])) else {
            continue;
        };
        if table_tokens.contains(&tokens[index + 2].start) || table_tokens.contains(&tokens[index].start) {
            continue;
        }
        if tokens.get(index + 3).is_some_and(|after| after.text == "(" || after.text == ".") {
            continue;
        }
        if index > 0 && tokens[index - 1].text == "." {
            continue;
        }
        if ROW_VARIABLES.contains(&qualifier.to_uppercase().as_str()) {
            continue;
        }
        let table = scope.table_named(&qualifier).map(str::to_string).or_else(|| tables.contains(&qualifier.to_lowercase()).then(|| qualifier.clone()));
        let Some(table) = table else {
            if !qualifiers.contains(&qualifier.to_lowercase()) && !references.tables.is_empty() {
                diagnostics.push(diagnostic(
                    &tokens[index],
                    SqlDiagnosticSeverity::Warning,
                    format!("{qualifier} is not a table or alias in this statement."),
                ));
            }
            continue;
        };
        let columns = catalog.columns_of(&table);
        if !columns.is_empty() && !columns.iter().any(|known| eq_ignore_case(known, &column)) {
            diagnostics.push(diagnostic(&tokens[index + 2], SqlDiagnosticSeverity::Warning, format!("{table} has no column named {column}.")));
        }
    }

    diagnostics.extend(unqualified_columns(tokens, &references, catalog));
    diagnostics
}

/// Unknown bare column names in WHERE, checked only for single-table statements without subqueries.
fn unqualified_columns(tokens: &[Token<'_>], references: &References<'_>, catalog: &SqlCompletionCatalog) -> Vec<SqlDiagnostic> {
    let [(binding, _)] = references.tables.as_slice() else {
        return Vec::new();
    };
    let first_start = tokens.first().map(|token| token.start);
    if !references.derived_aliases.is_empty() || tokens.iter().any(|token| upper(Some(token)) == "SELECT" && Some(token.start) != first_start) {
        return Vec::new();
    }
    let columns: HashSet<String> = catalog.columns_of(&binding.table).iter().map(|column| column.to_lowercase()).collect();
    if columns.is_empty() {
        return Vec::new();
    }
    let alias = binding.alias.as_ref().map(|alias| alias.to_lowercase());
    let mut diagnostics = Vec::new();
    let mut in_where = false;
    for (index, token) in tokens.iter().enumerate() {
        let word = upper(Some(token));
        if word == "WHERE" {
            in_where = true;
            continue;
        }
        if CLAUSE_WORDS.contains(&word.as_str()) {
            in_where = false;
        }
        if !in_where
            || token.kind != TokenKind::Word
            || is_keyword(&word)
            || TIME_UNITS.contains(&word.as_str())
            || BARE_WORDS.contains(&word.as_str())
        {
            continue;
        }
        let Some(name) = identifier(token) else {
            continue;
        };
        let previous = index.checked_sub(1).map_or("", |before| tokens[before].text);
        let next = tokens.get(index + 1).map_or("", |after| after.text);
        if previous == "." || previous == "::" || next == "." || next == "(" || previous.to_uppercase() == "COLLATE" {
            continue;
        }
        let lowered = name.to_lowercase();
        if !columns.contains(&lowered) && alias.as_ref() != Some(&lowered) {
            diagnostics.push(diagnostic(token, SqlDiagnosticSeverity::Warning, format!("{} has no column named {name}.", binding.table)));
        }
    }
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> SqlCompletionCatalog {
        SqlCompletionCatalog {
            tables: vec!["users".into(), "orders".into()],
            columns_by_table: [
                ("users".to_string(), vec!["id".to_string(), "name".to_string()]),
                ("orders".to_string(), vec!["id".to_string(), "user_id".to_string(), "total".to_string()]),
            ]
            .into(),
            foreign_keys: Vec::new(),
        }
    }

    fn messages(sql: &str, kind: DatabaseKind, catalog: Option<&SqlCompletionCatalog>) -> Vec<String> {
        check(sql, kind, catalog).into_iter().map(|diagnostic| diagnostic.message).collect()
    }

    fn mysql_messages(sql: &str) -> Vec<String> {
        messages(sql, DatabaseKind::MySql, None)
    }

    #[test]
    fn accepts_valid_statements() {
        let sql = [
            "WITH recent AS (SELECT * FROM orders WHERE total > 0)",
            "SELECT u.name, COUNT(*) FROM users u JOIN recent r ON r.user_id = u.id",
            "WHERE u.id BETWEEN 1 AND 10 AND LEFT(u.name, 1) = 'a' AND u.created_at < NOW() - INTERVAL 1 DAY",
            "GROUP BY u.name ORDER BY 2 DESC;",
            "CREATE TEMPORARY TABLE scratch AS SELECT id FROM users;",
            "INSERT INTO scratch SELECT id FROM orders ON DUPLICATE KEY UPDATE id = VALUES(id);",
            "SELECT * FROM users WHERE name = 'x' FOR UPDATE;",
        ]
        .join("\n");

        assert_eq!(messages(&sql, DatabaseKind::MySql, Some(&catalog())), ["users has no column named created_at."]);
    }

    #[test]
    fn finds_unclosed_quotes_parentheses_and_comments() {
        assert_eq!(mysql_messages("SELECT 'abc FROM users"), ["This quote is not closed."]);
        assert_eq!(mysql_messages("SELECT (1 + 2 FROM users"), ["This parenthesis is not closed."]);
        assert_eq!(mysql_messages("SELECT 1) FROM users"), ["This parenthesis has no opening one."]);
        assert_eq!(mysql_messages("SELECT 1 /* note"), ["This comment is not closed."]);
    }

    #[test]
    fn finds_misplaced_commas_and_conditions() {
        assert_eq!(mysql_messages("SELECT a, FROM users"), ["This comma has nothing after it."]);
        assert_eq!(mysql_messages("SELECT * FROM users WHERE AND id = 1"), ["AND has no condition before it."]);
        assert_eq!(mysql_messages("SELECT * FROM users WHERE ORDER BY id"), ["WHERE has no condition after it."]);
        assert_eq!(mysql_messages("SELECT * FROM WHERE id = 1"), ["FROM has no table after it."]);
        assert_eq!(mysql_messages("SELECT FROM users"), ["SELECT has no columns."]);
        assert!(messages("SELECT FROM users", DatabaseKind::PostgreSql, None).is_empty());
    }

    #[test]
    fn warns_about_writes_without_where() {
        assert_eq!(mysql_messages("UPDATE users SET name = 'x'"), ["UPDATE without WHERE. Every row will change."]);
        assert_eq!(mysql_messages("DELETE FROM users"), ["DELETE without WHERE. Every row will be deleted."]);
        assert!(mysql_messages("UPDATE users SET name = (SELECT name FROM orders WHERE id = 1) WHERE id = 2").is_empty());
        assert_eq!(
            mysql_messages("UPDATE users SET name = (SELECT name FROM orders WHERE id = 1)"),
            ["UPDATE without WHERE. Every row will change."]
        );
        assert_eq!(unfiltered_write_keyword("SELECT 1; DELETE FROM users;", DatabaseKind::PostgreSql), Some("DELETE"));
        assert_eq!(unfiltered_write_keyword("DELETE FROM users WHERE id = 1", DatabaseKind::MySql), None);
    }

    #[test]
    fn warns_about_unknown_tables_and_columns() {
        let found = check("SELECT o.amount, x.id FROM orders o JOIN customers c ON c.id = o.user_id", DatabaseKind::PostgreSql, Some(&catalog()));

        assert_eq!(
            found.iter().map(|diagnostic| diagnostic.message.as_str()).collect::<Vec<_>>(),
            ["orders has no column named amount.", "x is not a table or alias in this statement.", "There is no table named customers."]
        );
        assert!(found.iter().all(|diagnostic| diagnostic.severity == SqlDiagnosticSeverity::Warning));
        assert_eq!(found[0].range, 9..15);
        assert_eq!(messages("SELECT * FROM users WHERE nam = 1", DatabaseKind::MySql, Some(&catalog())), ["users has no column named nam."]);
        assert!(messages("SELECT * FROM pg_stat_activity", DatabaseKind::PostgreSql, Some(&catalog())).is_empty());
    }
}
