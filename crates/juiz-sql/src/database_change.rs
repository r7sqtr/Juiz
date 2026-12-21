//! Reading which database a MySQL statement selects, creates or drops, the way the server's lexer reads it.

use juiz_core::{DatabaseKind, SqlDialect};

use crate::lexer::{LexemeKind, LexicalRules, lexeme_at};

/// A MySQL statement that chooses the database later statements run in, or creates or drops one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DatabaseChange {
    /// `USE name`.
    Use(String),
    /// `CREATE DATABASE` or `CREATE SCHEMA`, with or without `IF NOT EXISTS`.
    Create(String),
    /// `DROP DATABASE` or `DROP SCHEMA`, with or without `IF EXISTS`.
    Drop(String),
    /// One of these statements whose database cannot be read for certain, such as a name in double quotes, which
    /// is a string or a name depending on `ANSI_QUOTES`, or text after the name of a `USE`.
    Unreadable,
}

impl DatabaseChange {
    /// The database the statement names, unless it could not be read.
    pub fn database(&self) -> Option<&str> {
        match self {
            DatabaseChange::Use(name) | DatabaseChange::Create(name) | DatabaseChange::Drop(name) => Some(name),
            DatabaseChange::Unreadable => None,
        }
    }
}

/// What the single statement `sql` does to the server's databases. `None` when it is none of the statements of
/// [`DatabaseChange`], and always on PostgreSQL, where a session stays in the database it connected to. Comments
/// are skipped, and the text of MySQL's `/*!...*/` comments is read, as the server runs it.
pub fn database_change(sql: &str, dialect: &SqlDialect) -> Option<DatabaseChange> {
    if dialect.kind != DatabaseKind::MySql {
        return None;
    }
    let mut tokens = Tokens::new(sql, LexicalRules { opens_executable_comments: true, ..LexicalRules::from(dialect) });
    let creates = match tokens.next()? {
        Token::Word { upper, .. } if upper == "USE" => {
            let Some(name) = tokens.next().and_then(Token::into_name) else {
                return Some(DatabaseChange::Unreadable);
            };
            let ends_there = tokens.all(|token| token == Token::Symbol(b';'));
            return Some(if ends_there { DatabaseChange::Use(name) } else { DatabaseChange::Unreadable });
        }
        Token::Word { upper, .. } if upper == "CREATE" => true,
        Token::Word { upper, .. } if upper == "DROP" => false,
        _ => return None,
    };
    match tokens.next()? {
        Token::Word { upper, .. } if upper == "DATABASE" || upper == "SCHEMA" => {}
        Token::Doubtful => return Some(DatabaseChange::Unreadable),
        _ => return None,
    }
    let condition: &[&str] = if creates { &["IF", "NOT", "EXISTS"] } else { &["IF", "EXISTS"] };
    let mut name = tokens.next();
    if name.as_ref().is_some_and(|token| token.is_word(condition[0])) {
        if !condition[1..].iter().all(|word| tokens.next().is_some_and(|token| token.is_word(word))) {
            return Some(DatabaseChange::Unreadable);
        }
        name = tokens.next();
    }
    Some(match name.and_then(Token::into_name) {
        Some(name) if creates => DatabaseChange::Create(name),
        Some(name) => DatabaseChange::Drop(name),
        None => DatabaseChange::Unreadable,
    })
}

/// A piece of a statement other than whitespace and comments.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word { text: String, upper: String },
    /// A name in backquotes, or in double quotes under `ANSI_QUOTES`, without its quotes.
    Name(String),
    Symbol(u8),
    /// A string, a number, or a piece that the server may end elsewhere.
    Other,
    /// A piece that does not end before the text does or that server versions read differently.
    Doubtful,
}

impl Token {
    fn is_word(&self, word: &str) -> bool {
        matches!(self, Token::Word { upper, .. } if upper == word)
    }

    fn into_name(self) -> Option<String> {
        match self {
            Token::Word { text, .. } => Some(text),
            Token::Name(name) => Some(name),
            _ => None,
        }
    }
}

/// The tokens of a statement in order. The `*/` that ends a `/*!...*/` comment is skipped like its opening.
struct Tokens<'a> {
    sql: &'a str,
    rules: LexicalRules,
    index: usize,
    in_executable_comment: bool,
}

impl<'a> Tokens<'a> {
    fn new(sql: &'a str, rules: LexicalRules) -> Self {
        Self { sql, rules, index: 0, in_executable_comment: false }
    }
}

impl Iterator for Tokens<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        let bytes = self.sql.as_bytes();
        loop {
            let lexeme = lexeme_at(bytes, self.index, self.rules)?;
            self.index = lexeme.range.end;
            if !lexeme.is_closed || !lexeme.is_certain || bytes[lexeme.range.clone()].contains(&0) {
                self.index = bytes.len();
                return Some(Token::Doubtful);
            }
            let text = &self.sql[lexeme.range.clone()];
            return Some(match lexeme.kind {
                LexemeKind::Whitespace | LexemeKind::LineComment | LexemeKind::BlockComment => continue,
                LexemeKind::ExecutableComment => {
                    self.in_executable_comment = true;
                    continue;
                }
                LexemeKind::Symbol if self.in_executable_comment && text == "*" && bytes.get(self.index) == Some(&b'/') => {
                    self.index += 1;
                    self.in_executable_comment = false;
                    continue;
                }
                LexemeKind::Symbol => Token::Symbol(text.as_bytes()[0]),
                LexemeKind::Word => Token::Word { text: text.to_string(), upper: text.to_ascii_uppercase() },
                LexemeKind::QuotedName => {
                    let quote = &text[..1];
                    Token::Name(self.sql[lexeme.content].replace(&quote.repeat(2), quote))
                }
                LexemeKind::String | LexemeKind::Number => Token::Other,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(sql: &str) -> Option<DatabaseChange> {
        database_change(sql, &SqlDialect::new(DatabaseKind::MySql, true))
    }

    fn used(name: &str) -> Option<DatabaseChange> {
        Some(DatabaseChange::Use(name.into()))
    }

    #[test]
    fn reads_the_database_of_a_use_past_comments() {
        assert_eq!(change("USE shop"), used("shop"));
        assert_eq!(change("use `my``db`;"), used("my`db"));
        assert_eq!(change("USE/**/prod"), used("prod"));
        assert_eq!(change("USE prod -- USE staging\n"), used("prod"));
        assert_eq!(change("USE prod /* USE staging */"), used("prod"));
        assert_eq!(change("USE warehouse -- note"), used("warehouse"));
        assert_eq!(change("# note\nUSE warehouse"), used("warehouse"));
        assert_eq!(change("/*!40000 USE `shop` */;"), used("shop"));
    }

    #[test]
    fn refuses_a_use_it_cannot_read_for_certain() {
        for sql in ["USE", "USE \"shop\"", "USE 'shop'", "USE shop staging", "USE shop; DELETE FROM t", "USE `shop", "USE shop /* open"] {
            assert_eq!(change(sql), Some(DatabaseChange::Unreadable), "{sql}");
        }
    }

    #[test]
    fn reads_databases_created_and_dropped() {
        assert_eq!(change("CREATE DATABASE /*!32312 IF NOT EXISTS*/ `shop` /*!40100 DEFAULT CHARACTER SET utf8mb4 */"), Some(DatabaseChange::Create("shop".into())));
        assert_eq!(change("create schema other"), Some(DatabaseChange::Create("other".into())));
        assert_eq!(change("/*!40000 DROP DATABASE IF EXISTS `other`*/"), Some(DatabaseChange::Drop("other".into())));
        assert_eq!(change("DROP SCHEMA IF other"), Some(DatabaseChange::Unreadable));
        assert_eq!(change("CREATE DATABASE 'x'"), Some(DatabaseChange::Unreadable));
    }

    #[test]
    fn leaves_other_statements_alone() {
        for sql in ["SELECT 'USE other'", "CREATE TABLE t (id int)", "DROP TABLE t", "/* USE other */ SELECT 1", "INSERT INTO t VALUES ('USE x')", "", "user_count"] {
            assert_eq!(change(sql), None, "{sql}");
        }
        assert_eq!(database_change("USE other", &SqlDialect::new(DatabaseKind::PostgreSql, false)), None);
    }
}
