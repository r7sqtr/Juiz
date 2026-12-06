//! Telling statements that only read data from those that may write.
//!
//! The check looks at keywords outside strings, quoted identifiers and comments. It cannot see side effects
//! hidden in functions (for example `SELECT nextval(…)`); read-only sessions on the server cover those.

use juiz_core::DatabaseKind;

/// Whether a statement only reads data. Anything not recognized as a read is treated as a possible write.
pub fn is_read_only(sql: &str, kind: DatabaseKind) -> bool {
    is_read_only_words(&keyword_words(sql, kind))
}

const DATA_MODIFYING: &[&str] = &["INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "UPSERT"];
const EXPLAINED_STATEMENTS: &[&str] = &["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "MERGE", "VALUES", "TABLE", "REPLACE"];
const ANALYZED_STATEMENTS: &[&str] = &["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "REPLACE", "VALUES"];

fn is_read_only_words(words: &[String]) -> bool {
    let start = words.iter().position(|word| word != "(").unwrap_or(words.len());
    let words = &words[start..];
    let Some(first) = words.first() else {
        return true;
    };
    match first.as_str() {
        "SELECT" => !contains_into(words) && !contains_locking_clause(words),
        "WITH" => {
            words.iter().all(|word| !DATA_MODIFYING.contains(&word.as_str())) && !contains_into(words) && !contains_locking_clause(words)
        }
        "EXPLAIN" => {
            let rest = &words[1..];
            if !rest.iter().any(|word| word == "ANALYZE" || word == "ANALYSE") {
                return true;
            }
            match rest.iter().position(|word| EXPLAINED_STATEMENTS.contains(&word.as_str())) {
                Some(statement_start) => is_read_only_words(&rest[statement_start..]),
                None => false,
            }
        }
        "ANALYZE" => {
            let rest = &words[1..];
            match rest.iter().position(|word| ANALYZED_STATEMENTS.contains(&word.as_str())) {
                Some(statement_start) => is_read_only_words(&rest[statement_start..]),
                None => false,
            }
        }
        "SHOW" | "DESCRIBE" | "DESC" | "VALUES" | "TABLE" | "USE" => true,
        _ => false,
    }
}

fn contains_into(words: &[String]) -> bool {
    words.iter().any(|word| word == "INTO")
}

fn contains_locking_clause(words: &[String]) -> bool {
    words.windows(2).any(|pair| {
        (pair[0] == "FOR" && matches!(pair[1].as_str(), "UPDATE" | "SHARE" | "NO" | "KEY")) || (pair[0] == "LOCK" && pair[1] == "IN")
    })
}

/// Upper-cased bare words and opening parentheses of `sql`, skipping literals and comments.
fn keyword_words(sql: &str, kind: DatabaseKind) -> Vec<String> {
    let units = sql.as_bytes();
    let count = units.len();
    let mut words = Vec::new();
    let mut index = 0;

    let skip = |index: &mut usize, closing: u8| {
        *index += 1;
        while *index < count {
            if units[*index] == b'\\' && (closing == b'\'' || (closing == b'"' && kind == DatabaseKind::MySql)) {
                *index += 2;
                continue;
            }
            if units[*index] == closing {
                if *index + 1 < count && units[*index + 1] == closing {
                    *index += 2;
                    continue;
                }
                *index += 1;
                return;
            }
            *index += 1;
        }
    };

    while index < count {
        let unit = units[index];
        match unit {
            b'\'' => skip(&mut index, b'\''),
            b'"' => skip(&mut index, b'"'),
            b'`' if kind == DatabaseKind::MySql => skip(&mut index, b'`'),
            b'-' if is_line_comment(units, index, kind) => skip_to_line_end(units, &mut index),
            b'#' if kind == DatabaseKind::MySql => skip_to_line_end(units, &mut index),
            b'/' if index + 1 < count && units[index + 1] == b'*' => {
                index += 2;
                while index + 1 < count && !(units[index] == b'*' && units[index + 1] == b'/') {
                    index += 1;
                }
                index += 2;
            }
            b'$' if kind == DatabaseKind::PostgreSql => {
                let mut end = index + 1;
                while end < count && is_word_unit(units[end]) && !units[index + 1].is_ascii_digit() {
                    end += 1;
                }
                if end < count && units[end] == b'$' {
                    let tag = &units[index..=end];
                    index = end + 1;
                    while index + tag.len() <= count && &units[index..index + tag.len()] != tag {
                        index += 1;
                    }
                    index += tag.len();
                } else {
                    index += 1;
                }
            }
            b'(' => {
                words.push("(".to_string());
                index += 1;
            }
            _ if is_word_unit(unit) && !unit.is_ascii_digit() => {
                let start = index;
                while index < count && is_word_unit(units[index]) {
                    index += 1;
                }
                words.push(String::from_utf8_lossy(&units[start..index]).to_uppercase());
            }
            _ => index += 1,
        }
    }
    words
}

fn skip_to_line_end(units: &[u8], index: &mut usize) {
    while *index < units.len() && units[*index] != b'\n' {
        *index += 1;
    }
}

/// `--` starts a comment; MySQL additionally requires whitespace or the end of input after it.
fn is_line_comment(units: &[u8], index: usize, kind: DatabaseKind) -> bool {
    if units.get(index + 1) != Some(&b'-') {
        return false;
    }
    if kind != DatabaseKind::MySql {
        return true;
    }
    match units.get(index + 2) {
        None => true,
        Some(next) => matches!(next, b' ' | b'\t' | b'\n' | b'\r'),
    }
}

fn is_word_unit(unit: u8) -> bool {
    unit.is_ascii_alphanumeric() || unit == b'_' || unit >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failures<'a>(cases: &[&'a str], kind: DatabaseKind, expected: bool) -> Vec<&'a str> {
        cases.iter().copied().filter(|sql| is_read_only(sql, kind) != expected).collect()
    }

    #[test]
    fn recognizes_reads() {
        let cases = [
            "SELECT * FROM users",
            "  (SELECT 1) UNION (SELECT 2)",
            "show tables",
            "DESCRIBE users",
            "EXPLAIN SELECT * FROM users",
            "EXPLAIN ANALYZE SELECT * FROM users",
            "EXPLAIN FORMAT=JSON SELECT * FROM users",
            "ANALYZE FORMAT=JSON SELECT * FROM users",
            "WITH recent AS (SELECT * FROM orders) SELECT * FROM recent",
            "VALUES (1), (2)",
            "SELECT 'DELETE FROM users' AS note",
            "SELECT 1 -- UPDATE users SET a = 1",
            "/* DROP TABLE users */ SELECT 1",
            "USE app",
            "",
        ];

        assert_eq!(failures(&cases, DatabaseKind::MySql, true), Vec::<&str>::new());
    }

    #[test]
    fn flags_possible_writes() {
        let cases = [
            "UPDATE users SET name = 'x'",
            "DELETE FROM users",
            "INSERT INTO users VALUES (1)",
            "REPLACE INTO users VALUES (1)",
            "DROP TABLE users",
            "TRUNCATE users",
            "ALTER TABLE users ADD c int",
            "CREATE TABLE t (id int)",
            "SET GLOBAL max_connections = 10",
            "SET SESSION TRANSACTION READ WRITE",
            "SELECT * FROM users FOR UPDATE",
            "SELECT * FROM users LOCK IN SHARE MODE",
            "SELECT id INTO @x FROM users LIMIT 1",
            "EXPLAIN ANALYZE DELETE FROM users",
            "ANALYZE FORMAT=JSON DELETE FROM users",
            "ANALYZE TABLE users",
            "CALL refresh_stats()",
            "GRANT SELECT ON *.* TO someone",
        ];

        assert_eq!(failures(&cases, DatabaseKind::MySql, false), Vec::<&str>::new());
    }

    #[test]
    fn flags_data_modifying_common_table_expressions() {
        let sql = "WITH gone AS (DELETE FROM orders WHERE id < 10 RETURNING *) SELECT count(*) FROM gone";

        assert!(!is_read_only(sql, DatabaseKind::PostgreSql));
    }

    #[test]
    fn ignores_keywords_in_dollar_quoted_text() {
        assert!(is_read_only("SELECT $$DELETE FROM users$$ AS body", DatabaseKind::PostgreSql));
        assert!(!is_read_only("DO $$ BEGIN DELETE FROM users; END $$", DatabaseKind::PostgreSql));
    }

    #[test]
    fn reads_postgresql_plans_with_analyze_of_reads_only() {
        assert!(is_read_only("EXPLAIN (ANALYZE, FORMAT JSON) SELECT * FROM users", DatabaseKind::PostgreSql));
        assert!(!is_read_only("EXPLAIN (ANALYZE, FORMAT JSON) UPDATE users SET a = 1", DatabaseKind::PostgreSql));
        assert!(!is_read_only("ANALYZE users", DatabaseKind::PostgreSql));
    }

    #[test]
    fn treats_select_into_and_locks_as_writes_on_postgresql() {
        assert!(!is_read_only("SELECT * INTO backup FROM users", DatabaseKind::PostgreSql));
        assert!(!is_read_only("SELECT * FROM users FOR NO KEY UPDATE", DatabaseKind::PostgreSql));
    }
}
