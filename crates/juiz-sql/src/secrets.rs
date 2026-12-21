//! Hiding passwords in SQL before it is kept or shown, such as in the query history.

use std::borrow::Cow;
use std::ops::Range;

use juiz_core::DatabaseKind;

use crate::lexer::{Lexeme, LexemeKind, LexicalRules, lexemes};

const MASK: &str = "'***'";

/// `sql`, which may hold several statements, with each string that gives a password replaced by `'***'` and
/// everything else unchanged: passwords of users, of replication sources and of foreign servers, and connection
/// strings. A string that is not closed is replaced up to the end of the text. Passwords compared with a column, as
/// in `WHERE password = '...'`, are data and stay.
///
/// The server's string escapes are not known here, so text is hidden when either reading makes it a password.
pub fn redacted(sql: &str, kind: DatabaseKind) -> Cow<'_, str> {
    let mut secrets = secret_ranges(sql, kind);
    if secrets.is_empty() {
        return Cow::Borrowed(sql);
    }
    secrets.sort_by_key(|range| (range.start, range.end));
    let mut output = String::with_capacity(sql.len());
    let mut written = 0;
    let mut secrets = secrets.into_iter().peekable();
    while let Some(mut secret) = secrets.next() {
        while let Some(next) = secrets.next_if(|next| next.start < secret.end) {
            secret.end = secret.end.max(next.end);
        }
        output.push_str(&sql[written..secret.start]);
        output.push_str(MASK);
        written = secret.end;
    }
    output.push_str(&sql[written..]);
    Cow::Owned(output)
}

/// Whether `sql` gives `'***'`, the text [`redacted`] puts in place of a password, as a password: it was restored
/// from saved SQL whose password was hidden, and running it would set the password to those three characters.
pub fn holds_hidden_password(sql: &str, kind: DatabaseKind) -> bool {
    secret_ranges(sql, kind).into_iter().any(|range| &sql[range] == MASK)
}

/// The byte ranges of the strings in `sql` that give a password, read with either string escape setting.
fn secret_ranges(sql: &str, kind: DatabaseKind) -> Vec<Range<usize>> {
    let mut secrets = Vec::new();
    let default = LexicalRules { opens_executable_comments: true, ..LexicalRules::new(kind, kind == DatabaseKind::MySql) };
    collect(sql, 0, default, true, &mut secrets);
    if sql.contains('\\') {
        collect(sql, 0, LexicalRules { backslash_escapes: !default.backslash_escapes, ..default }, true, &mut secrets);
        if let Some(ansi) = default.with_ansi_quotes(sql) {
            collect(sql, 0, ansi, true, &mut secrets);
        }
    }
    secrets
}

/// Adds the ranges of the passwords in `sql`, which starts at `offset` in the whole text, to `secrets`. With
/// `looks_inside`, comments and dollar-quoted bodies are searched as SQL of their own.
fn collect(sql: &str, offset: usize, rules: LexicalRules, looks_inside: bool, secrets: &mut Vec<Range<usize>>) {
    let mut context = Context::default();
    for lexeme in lexemes(sql, rules) {
        let text = &sql[lexeme.range.clone()];
        match lexeme.kind {
            LexemeKind::Whitespace | LexemeKind::ExecutableComment => {}
            LexemeKind::LineComment | LexemeKind::BlockComment => {
                if looks_inside {
                    collect_inside(sql, &lexeme, offset, rules, secrets);
                }
            }
            LexemeKind::String => {
                let is_secret = context.is_secret(&sql[lexeme.content.clone()]);
                if is_secret {
                    secrets.push(offset + lexeme.range.start..offset + lexeme.range.end);
                } else if looks_inside && text.starts_with('$') {
                    collect_inside(sql, &lexeme, offset, rules, secrets);
                }
                context.push(Item::Text { is_secret });
            }
            LexemeKind::Word => context.word(text.to_uppercase()),
            LexemeKind::QuotedName => context.push(Item::Word(sql[lexeme.content].to_uppercase())),
            LexemeKind::Number => context.push(Item::Number),
            LexemeKind::Symbol => context.symbol(text.as_bytes()[0]),
        }
    }
}

fn collect_inside(sql: &str, lexeme: &Lexeme, offset: usize, rules: LexicalRules, secrets: &mut Vec<Range<usize>>) {
    let content = lexeme.content.clone();
    collect(&sql[content.clone()], offset + content.start, rules, false, secrets);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    /// A word or quoted name, upper-cased.
    Word(String),
    Text { is_secret: bool },
    Number,
    Symbol(u8),
}

/// Words that begin a statement inside a routine body.
const STATEMENT_OPENERS: &[&str] = &["BEGIN", "THEN", "ELSE", "DO", "LOOP"];

/// How many items before a string tell whether it is a password.
const RECENT_ITEMS: usize = 4;

/// What has been read of the current statement, as far as it tells passwords from other strings.
#[derive(Default)]
struct Context {
    first: Option<String>,
    /// The last [`RECENT_ITEMS`] items, newest last.
    recent: Vec<Item>,
    /// After CREATE or ALTER.
    defines: bool,
    /// After `IDENTIFIED BY`, `IDENTIFIED WITH` or `IDENTIFIED VIA`.
    identifies: bool,
    /// In the `PASSWORD ... =` part of a SET statement.
    sets_password: bool,
    calls: Vec<Call>,
}

/// An open parenthesis.
struct Call {
    /// The word before it, upper-cased.
    name: String,
    argument: usize,
    /// Whether a string of the current argument is a connection string with a password.
    holds_password: bool,
}

impl Context {
    fn push(&mut self, item: Item) {
        if self.recent.len() >= RECENT_ITEMS {
            self.recent.remove(0);
        }
        self.recent.push(item);
    }

    fn start_statement(&mut self) {
        let calls = std::mem::take(&mut self.calls);
        *self = Self { calls, ..Self::default() };
    }

    fn word(&mut self, word: String) {
        if STATEMENT_OPENERS.contains(&word.as_str()) {
            self.start_statement();
            return;
        }
        match word.as_str() {
            "CREATE" | "ALTER" => self.defines = true,
            "BY" | "WITH" | "VIA" if self.last_word() == Some("IDENTIFIED") => self.identifies = true,
            _ => {}
        }
        if self.first.as_deref() == Some("SET") && (self.recent.last() == Some(&Item::Symbol(b',')) || self.last_word() == Some("SET")) {
            self.sets_password = word == "PASSWORD";
        }
        if self.first.is_none() {
            self.first = Some(word.clone());
        }
        self.push(Item::Word(word));
    }

    fn symbol(&mut self, symbol: u8) {
        match symbol {
            b';' => {
                self.calls.clear();
                self.start_statement();
                return;
            }
            b'(' => {
                let name = self.last_word().unwrap_or_default().to_string();
                self.calls.push(Call { name, argument: 0, holds_password: false });
            }
            b')' => {
                self.calls.pop();
            }
            b',' => {
                if let Some(call) = self.calls.last_mut() {
                    call.argument += 1;
                    call.holds_password = false;
                }
            }
            _ => {}
        }
        self.push(Item::Symbol(symbol));
    }

    fn last_word(&self) -> Option<&str> {
        match self.recent.last() {
            Some(Item::Word(word)) => Some(word),
            _ => None,
        }
    }

    /// Whether the string with `content` that comes next gives a password.
    fn is_secret(&mut self, content: &str) -> bool {
        if self.is_connection_secret(content) {
            return true;
        }
        match self.recent.last() {
            Some(Item::Text { is_secret }) => *is_secret,
            Some(Item::Word(word)) => match word.as_str() {
                "BY" | "AS" | "USING" | "PASSWORD" if self.identifies => true,
                "REPLACE" if self.identifies || self.sets_password => true,
                "CONNECTION" if self.defines => true,
                "TO" => self.assigns_password(1),
                name => self.defines && names_password(name),
            },
            Some(Item::Symbol(b'(')) => self.calls.last().is_some_and(|call| matches!(call.name.as_str(), "PASSWORD" | "OLD_PASSWORD")),
            Some(Item::Symbol(b'=')) => {
                let has_colon = self.recent.iter().rev().nth(1) == Some(&Item::Symbol(b':'));
                self.assigns_password(if has_colon { 2 } else { 1 })
            }
            _ => false,
        }
    }

    /// Whether the item `back` items before the last one is a setting or option that takes a password.
    fn assigns_password(&self, back: usize) -> bool {
        if self.sets_password {
            return true;
        }
        let Some(Item::Word(target)) = self.recent.iter().rev().nth(back) else {
            return false;
        };
        match self.first.as_deref() {
            Some("SET" | "CHANGE" | "START") => names_password(target),
            _ => self.defines && target == "CONNECTION",
        }
    }

    /// Whether the next string belongs to a `dblink` connection string with a password.
    fn is_connection_secret(&mut self, content: &str) -> bool {
        let is_named = self.recent.last() == Some(&Item::Symbol(b'>'));
        let Some(call) = self.calls.iter_mut().rev().find(|call| call.name.starts_with("DBLINK")) else {
            return false;
        };
        if call.argument == 0 || is_named || call.name.starts_with("DBLINK_CONNECT") {
            let lower = content.to_ascii_lowercase();
            call.holds_password |= (lower.contains("password") && lower.contains('=')) || lower.contains("://");
        }
        call.holds_password
    }
}

fn names_password(name: &str) -> bool {
    name.ends_with("PASSWORD") || name.ends_with("PASSWD")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(kind: DatabaseKind, cases: &[(&str, &str)]) {
        for (sql, expected) in cases {
            assert_eq!(redacted(sql, kind), *expected, "{sql}");
        }
    }

    #[test]
    fn hides_mysql_passwords() {
        check(
            DatabaseKind::MySql,
            &[
                ("CREATE USER 'a'@'%' IDENTIFIED BY 'p;w' COMMENT 'kept'", "CREATE USER 'a'@'%' IDENTIFIED BY '***' COMMENT 'kept'"),
                ("create user a identified by \"pw\", b identified by 'it''s'", "create user a identified by '***', b identified by '***'"),
                (
                    "ALTER USER a IDENTIFIED WITH 'caching_sha2_password' BY 'n' REPLACE 'o'",
                    "ALTER USER a IDENTIFIED WITH 'caching_sha2_password' BY '***' REPLACE '***'",
                ),
                ("ALTER USER a IDENTIFIED WITH mysql_native_password AS '*94BD'", "ALTER USER a IDENTIFIED WITH mysql_native_password AS '***'"),
                ("GRANT ALL ON *.* TO a IDENTIFIED BY PASSWORD '*94BD'", "GRANT ALL ON *.* TO a IDENTIFIED BY PASSWORD '***'"),
                ("SET PASSWORD FOR 'a'@'h' = 'n' REPLACE 'o'", "SET PASSWORD FOR 'a'@'h' = '***' REPLACE '***'"),
                ("SET PASSWORD = PASSWORD('n')", "SET PASSWORD = PASSWORD('***')"),
                (
                    "CHANGE MASTER TO MASTER_USER='u', MASTER_PASSWORD='p', MASTER_HOST='h'",
                    "CHANGE MASTER TO MASTER_USER='u', MASTER_PASSWORD='***', MASTER_HOST='h'",
                ),
                (
                    "CHANGE REPLICATION SOURCE TO SOURCE_PASSWORD = 'p' FOR CHANNEL 'c'; START REPLICA USER='u' PASSWORD='p'",
                    "CHANGE REPLICATION SOURCE TO SOURCE_PASSWORD = '***' FOR CHANNEL 'c'; START REPLICA USER='u' PASSWORD='***'",
                ),
                (
                    "CREATE SERVER s FOREIGN DATA WRAPPER mysql OPTIONS (USER 'u', PASSWORD 'p', HOST 'h')",
                    "CREATE SERVER s FOREIGN DATA WRAPPER mysql OPTIONS (USER 'u', PASSWORD '***', HOST 'h')",
                ),
                ("CREATE TABLE f (id INT) ENGINE=FEDERATED CONNECTION='mysql://u:p@h/d/t'", "CREATE TABLE f (id INT) ENGINE=FEDERATED CONNECTION='***'"),
                ("/*!50000 CREATE USER a IDENTIFIED BY 'p' */; SELECT 1", "/*!50000 CREATE USER a IDENTIFIED BY '***' */; SELECT 1"),
                ("-- CREATE USER a IDENTIFIED BY 'p'\nSELECT 1", "-- CREATE USER a IDENTIFIED BY '***'\nSELECT 1"),
                ("CREATE PROCEDURE p() BEGIN SET PASSWORD = 'p'; END", "CREATE PROCEDURE p() BEGIN SET PASSWORD = '***'; END"),
            ],
        );
    }

    #[test]
    fn hides_postgresql_passwords() {
        check(
            DatabaseKind::PostgreSql,
            &[
                ("CREATE ROLE a LOGIN PASSWORD 'p' VALID UNTIL '2030-01-01'", "CREATE ROLE a LOGIN PASSWORD '***' VALID UNTIL '2030-01-01'"),
                ("ALTER USER a WITH ENCRYPTED PASSWORD E'p\\'w'", "ALTER USER a WITH ENCRYPTED PASSWORD '***'"),
                ("ALTER USER a PASSWORD $x$p'w$x$; SELECT 'b'", "ALTER USER a PASSWORD '***'; SELECT 'b'"),
                ("ALTER USER a PASSWORD 'p'\n'w'", "ALTER USER a PASSWORD '***'\n'***'"),
                (
                    "CREATE USER MAPPING FOR u SERVER s OPTIONS (user 'bob', password 'p')",
                    "CREATE USER MAPPING FOR u SERVER s OPTIONS (user 'bob', password '***')",
                ),
                ("ALTER SERVER s OPTIONS (SET \"password\" 'p', ADD host 'h')", "ALTER SERVER s OPTIONS (SET \"password\" '***', ADD host 'h')"),
                (
                    "CREATE SUBSCRIPTION s CONNECTION 'host=h password=p' PUBLICATION p WITH (slot_name = 'n')",
                    "CREATE SUBSCRIPTION s CONNECTION '***' PUBLICATION p WITH (slot_name = 'n')",
                ),
                ("SELECT dblink_connect('c', 'host=h password=p')", "SELECT dblink_connect('c', '***')"),
                ("SELECT * FROM dblink('postgresql://u:p@h/d', 'SELECT 1') AS t(a int)", "SELECT * FROM dblink('***', 'SELECT 1') AS t(a int)"),
                ("SELECT dblink_exec('host=h password=' || 'p', 'SELECT 1')", "SELECT dblink_exec('***' || '***', 'SELECT 1')"),
                ("DO $$ BEGIN CREATE ROLE a PASSWORD 'p'; END $$", "DO $$ BEGIN CREATE ROLE a PASSWORD '***'; END $$"),
            ],
        );
    }

    #[test]
    fn hides_unclosed_passwords_to_the_end() {
        assert_eq!(redacted("ALTER USER a IDENTIFIED BY 'p; SELECT 1", DatabaseKind::MySql), "ALTER USER a IDENTIFIED BY '***'");
        assert_eq!(redacted("ALTER USER a PASSWORD $$p", DatabaseKind::PostgreSql), "ALTER USER a PASSWORD '***'");
    }

    #[test]
    fn finds_passwords_that_were_hidden() {
        for (sql, kind) in [
            ("ALTER USER a IDENTIFIED BY '***'", DatabaseKind::MySql),
            ("SELECT 1; CREATE USER b IDENTIFIED BY '***'", DatabaseKind::MySql),
            ("ALTER ROLE a PASSWORD '***'", DatabaseKind::PostgreSql),
            ("DO $$ BEGIN CREATE ROLE a PASSWORD '***'; END $$", DatabaseKind::PostgreSql),
        ] {
            assert!(holds_hidden_password(sql, kind), "{sql}");
        }
        for (sql, kind) in [
            ("ALTER USER a IDENTIFIED BY 'p'", DatabaseKind::MySql),
            ("SELECT '***'", DatabaseKind::MySql),
            ("UPDATE t SET note = '***'", DatabaseKind::PostgreSql),
            ("ALTER ROLE a PASSWORD '****'", DatabaseKind::PostgreSql),
        ] {
            assert!(!holds_hidden_password(sql, kind), "{sql}");
        }
    }

    #[test]
    fn hides_passwords_in_either_escape_mode() {
        assert_eq!(redacted(r"ALTER USER a IDENTIFIED BY 'ab\'cd'", DatabaseKind::MySql), "ALTER USER a IDENTIFIED BY '***'");
        let hidden = redacted(r"SELECT 'C:\'; ALTER USER a IDENTIFIED BY 'secret'", DatabaseKind::MySql);
        assert_eq!(hidden, r"SELECT 'C:\'; ALTER USER a IDENTIFIED BY '***'");
        let hidden = redacted(r"SELECT 'it\'s'; ALTER USER a PASSWORD 'secret'", DatabaseKind::PostgreSql);
        assert_eq!(hidden, r"SELECT 'it\'s'; ALTER USER a PASSWORD '***'");
    }

    #[test]
    fn leaves_everything_else_as_it_is() {
        for kind in DatabaseKind::ALL {
            for sql in [
                "",
                "SELECT * FROM users WHERE password = 'x' AND name IN ('a', 'b')",
                "INSERT INTO users (name, password) VALUES ('a', 'b')",
                "UPDATE users SET password = 'x' WHERE id = 1",
                "SELECT identified AS 'x', '日本🦌' -- don't",
                "SELECT dblink('c', 'SELECT 1')",
                "SET password_encryption = 'scram-sha-256'",
                "CREATE TABLE t (password varchar(10) DEFAULT 'x' COMMENT 'y')",
                "SELECT 'unclosed",
            ] {
                assert!(matches!(redacted(sql, kind), Cow::Borrowed(text) if text == sql), "{sql}");
            }
        }
    }
}
