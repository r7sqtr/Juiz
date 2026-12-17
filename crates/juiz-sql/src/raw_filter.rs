//! Checking a WHERE clause typed by the user before it is put into a statement.

use std::fmt;

use juiz_core::SqlDialect;

use crate::classifier::is_read_only_in;
use crate::lexer::{LexemeKind, LexicalRules, lexemes};

/// Why a typed WHERE clause cannot be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RawFilterProblem {
    /// It holds a `;` outside strings, names and comments.
    Semicolon,
    /// A string, quoted name or dollar quote does not end.
    UnclosedQuote,
    UnclosedComment,
    /// It closes a parenthesis it did not open, or leaves one open.
    UnbalancedParentheses,
    /// It ends in a line comment, which would swallow the rest of the statement.
    TrailingComment,
    /// It holds a MySQL `/*!...*/` comment, whose text the server runs.
    ExecutableComment,
    /// Server versions read part of it differently.
    Ambiguous,
    /// The statement with the clause may change data.
    NotReadOnly,
}

impl fmt::Display for RawFilterProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            RawFilterProblem::Semicolon => "The condition cannot contain a semicolon.",
            RawFilterProblem::UnclosedQuote => "A quote in the condition is not closed.",
            RawFilterProblem::UnclosedComment => "A comment in the condition is not closed.",
            RawFilterProblem::UnbalancedParentheses => "The parentheses in the condition do not match.",
            RawFilterProblem::TrailingComment => "The condition cannot end with a comment that runs to the end of the line.",
            RawFilterProblem::ExecutableComment => "The condition cannot contain a /*! */ comment.",
            RawFilterProblem::Ambiguous => "The condition contains text that servers read in different ways.",
            RawFilterProblem::NotReadOnly => "The condition may change data. Only conditions that read data can be used.",
        })
    }
}

impl std::error::Error for RawFilterProblem {}

/// Checks that `clause` stays inside the parentheses [`SqlDialect::where_clause`] puts around it and that the
/// statement with it is a single read. A blank clause passes, since it filters nothing.
pub fn check_raw_filter(clause: &str, dialect: &SqlDialect) -> Result<(), RawFilterProblem> {
    let clause = clause.trim();
    if clause.is_empty() {
        return Ok(());
    }
    let rules = LexicalRules::from(dialect);
    examine(clause, rules)?;
    if let Some(rules) = rules.with_ansi_quotes(clause) {
        match examine(clause, rules) {
            Ok(()) | Err(RawFilterProblem::UnclosedQuote) => {}
            Err(problem) => return Err(problem),
        }
    }
    if is_read_only_in(&format!("SELECT * FROM t WHERE ({clause})"), dialect) { Ok(()) } else { Err(RawFilterProblem::NotReadOnly) }
}

fn examine(clause: &str, rules: LexicalRules) -> Result<(), RawFilterProblem> {
    if clause.contains('\0') {
        return Err(RawFilterProblem::Ambiguous);
    }
    let mut depth = 0usize;
    for lexeme in lexemes(clause, rules) {
        match lexeme.kind {
            LexemeKind::ExecutableComment => return Err(RawFilterProblem::ExecutableComment),
            LexemeKind::BlockComment if !lexeme.is_closed => return Err(RawFilterProblem::UnclosedComment),
            _ if !lexeme.is_closed => return Err(RawFilterProblem::UnclosedQuote),
            _ if !lexeme.is_certain => return Err(RawFilterProblem::Ambiguous),
            LexemeKind::LineComment if lexeme.range.end == clause.len() => return Err(RawFilterProblem::TrailingComment),
            LexemeKind::Symbol => match clause.as_bytes()[lexeme.range.start] {
                b';' => return Err(RawFilterProblem::Semicolon),
                b'(' => depth += 1,
                b')' => depth = depth.checked_sub(1).ok_or(RawFilterProblem::UnbalancedParentheses)?,
                _ => {}
            },
            _ => {}
        }
    }
    if depth == 0 { Ok(()) } else { Err(RawFilterProblem::UnbalancedParentheses) }
}

#[cfg(test)]
mod tests {
    use juiz_core::DatabaseKind;

    use super::*;

    fn mysql(clause: &str) -> Result<(), RawFilterProblem> {
        check_raw_filter(clause, &SqlDialect::new(DatabaseKind::MySql, true))
    }

    fn postgres(clause: &str) -> Result<(), RawFilterProblem> {
        check_raw_filter(clause, &SqlDialect::new(DatabaseKind::PostgreSql, false))
    }

    #[test]
    fn accepts_ordinary_conditions() {
        let clauses = [
            "",
            "  ",
            "a = 1 OR (b = 2 AND c IN (1, 2))",
            "name LIKE '%;)--%'",
            "a = 1 /* note; */",
            "a = 1 -- note\nAND b = 2",
            "id IN (SELECT id FROM o)",
            "`odd;)` = 1",
            r#"d = "it\"s""#,
        ];
        for clause in clauses {
            assert_eq!(mysql(clause), Ok(()), "{clause}");
        }
        for clause in [r"path = 'C:\'", "\"odd;)\" = 1", "body = $$;)$$", "a = 1 /* /* ; */ ) */", "data->>'k' = 'v'"] {
            assert_eq!(postgres(clause), Ok(()), "{clause}");
        }
    }

    #[test]
    fn refuses_clauses_that_leave_their_parentheses() {
        for (clause, problem) in [
            ("1 = 1; DELETE FROM t", RawFilterProblem::Semicolon),
            ("1 = 1;", RawFilterProblem::Semicolon),
            ("1 = 1) OR (1 = 1", RawFilterProblem::UnbalancedParentheses),
            ("(1 = 1", RawFilterProblem::UnbalancedParentheses),
            ("a = 'x", RawFilterProblem::UnclosedQuote),
            (r"a = 'x\'", RawFilterProblem::UnclosedQuote),
            ("a = 1 /* x", RawFilterProblem::UnclosedComment),
            ("a = 1 -- x", RawFilterProblem::TrailingComment),
            ("a = 1 --", RawFilterProblem::TrailingComment),
            ("a = 1 # x\n", RawFilterProblem::TrailingComment),
            ("a = 1 /*! ) INTO OUTFILE '/x' */", RawFilterProblem::ExecutableComment),
            ("a = sys_exec('id')", RawFilterProblem::NotReadOnly),
            ("a = \"\\\") UNION SELECT 1 -- \"", RawFilterProblem::UnbalancedParentheses),
            ("a = $$ ' $$", RawFilterProblem::Ambiguous),
            ("a = 1\0", RawFilterProblem::Ambiguous),
        ] {
            assert_eq!(mysql(clause), Err(problem), "{clause}");
        }
        assert_eq!(postgres("a = 1 --x\r) UNION (SELECT 1"), Err(RawFilterProblem::UnbalancedParentheses));
        assert_eq!(postgres("set_config('a', 'b', false) = 'b'"), Err(RawFilterProblem::NotReadOnly));
        let no_escapes = SqlDialect::new(DatabaseKind::MySql, false);
        assert_eq!(check_raw_filter(r"a = '\'; DELETE FROM t -- '", &no_escapes), Err(RawFilterProblem::Semicolon));
    }
}
