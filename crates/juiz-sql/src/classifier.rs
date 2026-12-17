//! Telling statements that only read data from those that may write.
//!
//! The check cuts the statement up the way the server's lexer does and looks at its keywords and at calls of
//! built-in functions known to change something, such as `set_config` or `nextval`. It errs on the side of a
//! write: text in MySQL's `/*!...*/` comments, unclosed strings and comments, and text that server versions or
//! settings read differently all count as possible writes. Functions defined in the database can still write
//! unseen; read-only sessions on the server cover those.

use juiz_core::{DatabaseKind, SqlDialect};

use crate::lexer::{LexemeKind, LexicalRules, lexemes};

/// Whether a statement only reads data whichever way the server treats `\` in strings. Anything not recognized as
/// a read is treated as a possible write. Use [`is_read_only_in`] when the server's setting is known.
pub fn is_read_only(sql: &str, kind: DatabaseKind) -> bool {
    [true, false].into_iter().all(|backslash_escapes| is_read_only_in(sql, &SqlDialect::new(kind, backslash_escapes)))
}

/// Whether a statement only reads data on a server with the string escapes of `dialect`. Anything not recognized
/// as a read is treated as a possible write.
pub fn is_read_only_in(sql: &str, dialect: &SqlDialect) -> bool {
    let rules = LexicalRules::from(dialect);
    let reads = |pieces: &[Piece]| pieces.split(|piece| *piece == Piece::Symbol(b';')).all(|statement| only_reads(statement, dialect.kind));
    pieces(sql, rules).is_ok_and(|pieces| reads(&pieces))
        && rules.with_ansi_quotes(sql).is_none_or(|rules| match pieces(sql, rules) {
            Ok(pieces) => reads(&pieces),
            Err(unreadable) => unreadable == Unreadable::Refused,
        })
}

/// A part of a statement that matters to the check. Words and quoted names are upper-cased.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Word(String),
    Name(String),
    Value,
    Symbol(u8),
}

impl Piece {
    fn is_word(&self, word: &str) -> bool {
        matches!(self, Piece::Word(text) if text == word)
    }

    fn is_any_word(&self, words: &[&str]) -> bool {
        matches!(self, Piece::Word(text) if words.contains(&text.as_str()))
    }

    /// Whether this is `ANALYZE` or `ANALYSE`, which PostgreSQL also takes in double quotes as an EXPLAIN option.
    fn is_analyze(&self) -> bool {
        matches!(self, Piece::Word(text) | Piece::Name(text) if text == "ANALYZE" || text == "ANALYSE")
    }
}

/// Why a text was not cut into pieces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unreadable {
    /// It is one statement with an unclosed string or comment, which the server refuses as a whole.
    Refused,
    /// It may run something the pieces would not show.
    Doubtful,
}

const DATA_MODIFYING: &[&str] = &["INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "UPSERT"];
const ANALYZED_STATEMENTS: &[&str] = &["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "MERGE", "VALUES", "TABLE", "REPLACE"];
const PLAN_OPTIONS: &[&str] = &[
    "ANALYZE", "ANALYSE", "VERBOSE", "COSTS", "SETTINGS", "GENERIC_PLAN", "BUFFERS", "SERIALIZE", "NONE", "BINARY", "WAL", "TIMING",
    "SUMMARY", "MEMORY", "FORMAT", "TEXT", "XML", "JSON", "YAML", "TREE", "TRADITIONAL", "EXTENDED", "PARTITIONS", "ON", "OFF", "TRUE",
    "FALSE",
];

/// PostgreSQL functions that change data, settings, other sessions or files, or that run SQL given as text.
const POSTGRES_SIDE_EFFECTS: &[&str] = &[
    "SET_CONFIG", "NEXTVAL", "SETVAL", "PG_TERMINATE_BACKEND", "PG_CANCEL_BACKEND", "PG_RELOAD_CONF", "PG_ROTATE_LOGFILE",
    "PG_ROTATE_LOGFILE_V2", "PG_PROMOTE", "PG_NOTIFY", "PG_LOGICAL_EMIT_MESSAGE", "PG_LOG_BACKEND_MEMORY_CONTEXTS", "PG_SWITCH_WAL",
    "PG_SWITCH_XLOG", "PG_CREATE_RESTORE_POINT", "PG_START_BACKUP", "PG_STOP_BACKUP", "PG_BACKUP_START", "PG_BACKUP_STOP",
    "PG_WAL_REPLAY_PAUSE", "PG_WAL_REPLAY_RESUME", "PG_CREATE_PHYSICAL_REPLICATION_SLOT", "PG_CREATE_LOGICAL_REPLICATION_SLOT",
    "PG_COPY_PHYSICAL_REPLICATION_SLOT", "PG_COPY_LOGICAL_REPLICATION_SLOT", "PG_DROP_REPLICATION_SLOT", "PG_REPLICATION_SLOT_ADVANCE",
    "PG_SYNC_REPLICATION_SLOTS", "PG_REPLICATION_ORIGIN_CREATE", "PG_REPLICATION_ORIGIN_DROP", "PG_REPLICATION_ORIGIN_ADVANCE",
    "PG_REPLICATION_ORIGIN_SESSION_SETUP", "PG_REPLICATION_ORIGIN_SESSION_RESET", "PG_REPLICATION_ORIGIN_XACT_SETUP",
    "PG_REPLICATION_ORIGIN_XACT_RESET", "PG_IMPORT_SYSTEM_COLLATIONS", "PG_EXTENSION_CONFIG_DUMP", "PG_STAT_STATEMENTS_RESET",
    "PG_FILE_WRITE", "PG_FILE_SYNC", "PG_FILE_RENAME", "PG_FILE_UNLINK", "LO_CREAT", "LO_CREATE", "LO_UNLINK", "LO_IMPORT", "LO_EXPORT",
    "LO_FROM_BYTEA", "LO_PUT", "LO_TRUNCATE", "LO_TRUNCATE64", "LOWRITE", "BRIN_SUMMARIZE_NEW_VALUES", "BRIN_SUMMARIZE_RANGE",
    "BRIN_DESUMMARIZE_RANGE", "GIN_CLEAN_PENDING_LIST", "QUERY_TO_XML", "QUERY_TO_XMLSCHEMA", "QUERY_TO_XML_AND_XMLSCHEMA", "TS_STAT",
];
const POSTGRES_SIDE_EFFECT_PREFIXES: &[&str] =
    &["DBLINK", "PG_WRITE_", "PG_STAT_RESET", "PG_LOGICAL_SLOT_GET_", "PG_RESTORE_", "PG_CLEAR_", "CROSSTAB"];

/// MySQL and MariaDB functions that change sequences, keys, replication or rules, or that run programs: the
/// `lib_mysqludf_sys` functions, Aurora's Lambda calls and those of the servers' plugins.
const MYSQL_SIDE_EFFECTS: &[&str] = &[
    "SYS_EXEC", "SYS_EVAL", "SYS_SET", "LAMBDA_SYNC", "LAMBDA_ASYNC", "NEXTVAL", "SETVAL", "KEYRING_KEY_GENERATE", "KEYRING_KEY_STORE",
    "KEYRING_KEY_REMOVE", "SET_FIREWALL_MODE", "LOAD_REWRITE_RULES", "FLUSH_REWRITE_RULES", "MASKING_DICTIONARY_TERM_ADD",
    "MASKING_DICTIONARY_TERM_REMOVE", "MASKING_DICTIONARY_REMOVE", "VERSION_TOKENS_SET", "VERSION_TOKENS_EDIT", "VERSION_TOKENS_DELETE",
];
const MYSQL_SIDE_EFFECT_PREFIXES: &[&str] =
    &["GROUP_REPLICATION_", "ASYNCHRONOUS_CONNECTION_FAILOVER_", "AUDIT_LOG_", "MYSQL_FIREWALL_", "AUDIT_API_MESSAGE_"];

fn only_reads(pieces: &[Piece], kind: DatabaseKind) -> bool {
    if calls_side_effect(pieces, kind) {
        return false;
    }
    let start = pieces.iter().position(|piece| *piece != Piece::Symbol(b'(')).unwrap_or(pieces.len());
    let pieces = &pieces[start..];
    let first = match pieces.first() {
        None => return true,
        Some(Piece::Word(first)) => first.as_str(),
        Some(_) => return false,
    };
    match first {
        "SELECT" => !contains_into(pieces) && !contains_locking_clause(pieces) && !contains_nested_write(pieces, kind),
        "WITH" | "VALUES" | "TABLE" => !contains_into(pieces) && !contains_locking_clause(pieces) && !contains_write(pieces),
        "EXPLAIN" => !pieces.iter().any(Piece::is_analyze) || analyzes_read(&pieces[1..], kind),
        "DESCRIBE" | "DESC" if pieces.iter().any(Piece::is_analyze) => analyzes_read(&pieces[1..], kind),
        "DESCRIBE" | "DESC" => !contains_into(pieces) && !contains_write(pieces),
        "ANALYZE" if kind == DatabaseKind::MySql && !pieces.get(1).is_some_and(|piece| piece.is_word("TABLE")) => analyzes_read(&pieces[1..], kind),
        "SHOW" | "USE" => true,
        _ => false,
    }
}

/// Whether the statement that comes after the options of a plan, and runs to measure it, is a read.
fn analyzes_read(pieces: &[Piece], kind: DatabaseKind) -> bool {
    let Some(start) = pieces.iter().position(|piece| piece.is_any_word(ANALYZED_STATEMENTS)) else {
        return false;
    };
    let (options, statement) = pieces.split_at(start);
    let are_known = options.iter().all(|piece| match piece {
        Piece::Word(option) | Piece::Name(option) => PLAN_OPTIONS.contains(&option.as_str()),
        Piece::Value | Piece::Symbol(_) => true,
    });
    are_known && only_reads(statement, kind)
}

fn contains_into(pieces: &[Piece]) -> bool {
    pieces.iter().any(|piece| piece.is_word("INTO"))
}

fn contains_write(pieces: &[Piece]) -> bool {
    pieces.iter().any(|piece| piece.is_any_word(DATA_MODIFYING))
}

/// Whether a PostgreSQL query has an INSERT, UPDATE, DELETE or MERGE in parentheses. On MySQL those can only be
/// functions such as `INSERT('abc', 1, 1, 'x')`.
fn contains_nested_write(pieces: &[Piece], kind: DatabaseKind) -> bool {
    kind == DatabaseKind::PostgreSql && pieces.windows(2).any(|pair| pair[0] == Piece::Symbol(b'(') && pair[1].is_any_word(DATA_MODIFYING))
}

fn contains_locking_clause(pieces: &[Piece]) -> bool {
    pieces.windows(2).any(|pair| {
        (pair[0].is_word("FOR") && pair[1].is_any_word(&["UPDATE", "SHARE", "NO", "KEY"])) || (pair[0].is_word("LOCK") && pair[1].is_word("IN"))
    })
}

fn calls_side_effect(pieces: &[Piece], kind: DatabaseKind) -> bool {
    let (names, prefixes) = match kind {
        DatabaseKind::PostgreSql => (POSTGRES_SIDE_EFFECTS, POSTGRES_SIDE_EFFECT_PREFIXES),
        DatabaseKind::MySql => (MYSQL_SIDE_EFFECTS, MYSQL_SIDE_EFFECT_PREFIXES),
    };
    let calls_listed = pieces.windows(2).any(|pair| match &pair[0] {
        Piece::Word(name) | Piece::Name(name) if pair[1] == Piece::Symbol(b'(') => {
            names.contains(&name.as_str()) || prefixes.iter().any(|prefix| name.starts_with(prefix))
        }
        _ => false,
    });
    calls_listed || (kind == DatabaseKind::MySql && advances_sequence(pieces))
}

/// Whether MariaDB's `NEXT VALUE FOR s` or `s.nextval` is in `pieces`.
fn advances_sequence(pieces: &[Piece]) -> bool {
    pieces.windows(3).any(|words| words[0].is_word("NEXT") && words[1].is_word("VALUE") && words[2].is_word("FOR"))
        || pieces.windows(2).any(|pair| pair[0] == Piece::Symbol(b'.') && pair[1].is_word("NEXTVAL"))
}

/// The words, names, values and symbols of `sql` without comments.
fn pieces(sql: &str, rules: LexicalRules) -> Result<Vec<Piece>, Unreadable> {
    if sql.contains('\0') {
        return Err(Unreadable::Doubtful);
    }
    let mut pieces = Vec::new();
    for lexeme in lexemes(sql, rules) {
        if lexeme.kind == LexemeKind::ExecutableComment || !lexeme.is_certain {
            return Err(Unreadable::Doubtful);
        }
        if !lexeme.is_closed {
            let is_single = !pieces.contains(&Piece::Symbol(b';'));
            return Err(if is_single { Unreadable::Refused } else { Unreadable::Doubtful });
        }
        let text = &sql[lexeme.range.clone()];
        pieces.push(match lexeme.kind {
            LexemeKind::Whitespace | LexemeKind::LineComment | LexemeKind::BlockComment | LexemeKind::ExecutableComment => continue,
            LexemeKind::String | LexemeKind::Number => Piece::Value,
            LexemeKind::QuotedName if rules.kind == DatabaseKind::PostgreSql && has_unicode_prefix(&pieces, &sql[..lexeme.range.start]) => {
                return Err(Unreadable::Doubtful);
            }
            LexemeKind::QuotedName => Piece::Name(sql[lexeme.content].to_uppercase()),
            LexemeKind::Word => Piece::Word(text.to_uppercase()),
            LexemeKind::Symbol => Piece::Symbol(text.as_bytes()[0]),
        });
    }
    Ok(pieces)
}

/// Whether the `U&` of PostgreSQL's `U&"..."`, whose escapes can spell any name, comes right before a quoted name.
fn has_unicode_prefix(pieces: &[Piece], before: &str) -> bool {
    matches!(pieces, [.., Piece::Word(prefix), Piece::Symbol(b'&')] if prefix == "U") && before.ends_with('&')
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

    const MYSQL: SqlDialect = SqlDialect { kind: DatabaseKind::MySql, backslash_escapes: true };
    const MYSQL_WITHOUT_ESCAPES: SqlDialect = SqlDialect { kind: DatabaseKind::MySql, backslash_escapes: false };
    const POSTGRES: SqlDialect = SqlDialect { kind: DatabaseKind::PostgreSql, backslash_escapes: false };

    fn missed_writes<'a>(cases: &[&'a str], dialect: SqlDialect) -> Vec<&'a str> {
        cases.iter().copied().filter(|sql| is_read_only_in(sql, &dialect) || is_read_only(sql, dialect.kind)).collect()
    }

    #[test]
    fn flags_writes_mysql_runs_from_comments_and_after_reads() {
        let cases = [
            "/*! INSERT INTO t VALUES */ (1)",
            "SELECT 1 /*! INTO OUTFILE '/x' */",
            "SELECT 1 /*!50000 INTO OUTFILE '/x' */",
            "/*M! INSERT INTO t VALUES */ (1)",
            "/*! SET SESSION transaction_read_only = */ 0",
            "/*!40101 SET NAMES utf8 */",
            "TABLE t INTO OUTFILE '/x'",
            "VALUES ROW(1) INTO OUTFILE '/x'",
            "DESC ANALYZE INSERT INTO t VALUES (1)",
            "DESCRIBE ANALYZE FORMAT=TREE DELETE FROM t",
            "DESC INSERT INTO t VALUES (1)",
            "SELECT 1 --\u{1}'\nINTO OUTFILE '/x' -- '",
            "SELECT 1 --\u{7f}'\nINTO OUTFILE '/x' -- '",
            "SELECT /*+ QB_NAME(`*/`) */ 1 INTO OUTFILE '/x' -- `",
            "SELECT $$ ' $$ INTO OUTFILE '/x' -- '",
            "SELECT 1; DELETE FROM t",
            "EXPLAIN ANALYZE CREATE TABLE a AS SELECT 1",
            "SELECT 'unclosed",
            "SELECT 1 /* unclosed",
            "SELECT 1 -- \0; DELETE FROM t",
        ];

        assert_eq!(missed_writes(&cases, MYSQL), Vec::<&str>::new());
    }

    #[test]
    fn follows_the_backslash_mode_of_the_server() {
        let hidden = r"SELECT '\' INTO OUTFILE '/x'";
        assert!(!is_read_only_in(hidden, &MYSQL_WITHOUT_ESCAPES));
        assert!(!is_read_only(hidden, DatabaseKind::MySql));
        let quoted = r"SELECT 'it\'s; DELETE FROM t'";
        assert!(is_read_only_in(quoted, &MYSQL));
        assert!(!is_read_only_in(quoted, &MYSQL_WITHOUT_ESCAPES));
        assert!(!is_read_only(quoted, DatabaseKind::MySql));
        assert!(is_read_only_in(r"SELECT 'C:\'", &POSTGRES));
        assert!(!is_read_only_in(r"SELECT 'C:\'", &SqlDialect::new(DatabaseKind::PostgreSql, true)));
    }

    #[test]
    fn counts_double_quoted_text_as_names_too_on_mysql() {
        assert!(!is_read_only_in(r#"SELECT "\" INTO OUTFILE '/x' -- ""#, &MYSQL));
        assert!(!is_read_only_in(r#"SELECT "\"; DELETE FROM t; SELECT ""#, &MYSQL));
        assert!(!is_read_only_in(r#"SELECT "sys_exec"('id')"#, &MYSQL));
        assert!(is_read_only_in(r#"SELECT "{\"a\": 1}", "it\"s" FROM t"#, &MYSQL));
    }

    #[test]
    fn flags_writes_hidden_by_postgresql_lexing() {
        let cases = [
            r"WITH a AS (SELECT '\'), b AS (INSERT INTO t VALUES (1) RETURNING *) SELECT '1'",
            "WITH a AS (SELECT 1) -- x\rINSERT INTO t VALUES (1)",
            "EXPLAIN --x\rANALYZE INSERT INTO t VALUES (1)",
            "WITH a AS (SELECT 1) /* /* */ ' */ INSERT INTO t SELECT 1 -- '",
            "WITH a$$ AS (INSERT INTO t VALUES (1) RETURNING *), b$$ AS (SELECT 1) SELECT 1",
            "EXPLAIN (\"analyze\") INSERT INTO t VALUES (1)",
            "EXPLAIN (U&\"an\\0061lyze\") INSERT INTO t VALUES (1)",
            "EXPLAIN ANALYZE CREATE TABLE a AS SELECT 1",
            "EXPLAIN (ANALYZE) EXECUTE p((SELECT 1))",
            "WITH a AS (SELECT E'a'\n'\\''), b AS (INSERT INTO t VALUES (1) RETURNING *) SELECT 1 -- '",
            "SELECT * FROM (INSERT INTO t VALUES (1) RETURNING *) AS a",
            "TABLE t FOR UPDATE",
            "ANALYZE t (a)",
        ];

        assert_eq!(missed_writes(&cases, POSTGRES), Vec::<&str>::new());
    }

    #[test]
    fn flags_functions_with_side_effects() {
        let postgres = [
            "SELECT set_config('default_transaction_read_only','off',false)",
            "SELECT pg_terminate_backend(1)",
            "SELECT \"pg_catalog\" . \"set_config\" /* c */ ('a','b',false)",
            "SELECT pg_catalog.nextval('s')",
            "SELECT U&\"!0073et_config\" UESCAPE '!' ('a','b',false)",
            "WITH a AS (SELECT setval('s', 1)) SELECT * FROM a",
            "VALUES (lo_unlink(1))",
            "SELECT * FROM dblink_exec('c', 'DELETE FROM t')",
            "EXPLAIN ANALYZE SELECT pg_cancel_backend(1)",
            "SELECT pg_logical_emit_message(true, 'a', 'b')",
            "SELECT pg_write_anything('a')",
        ];
        assert_eq!(missed_writes(&postgres, POSTGRES), Vec::<&str>::new());
        let mysql = [
            "SELECT sys_exec('id')",
            "SELECT `mysql`.`lambda_sync`('a', 'b')",
            "SELECT NEXTVAL(s)",
            "SELECT NEXT VALUE FOR s",
            "SHOW TABLES WHERE sys_eval('id')",
        ];
        assert_eq!(missed_writes(&mysql, MYSQL), Vec::<&str>::new());
    }

    #[test]
    fn keeps_recognizing_reads_next_to_the_flagged_ones() {
        let postgres = [
            "SELECT pg_read_file('a'), pg_advisory_lock(1), current_setting('a')",
            "SELECT nextval FROM t WHERE set_config = 1",
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT 'json') SELECT 1",
            "EXPLAIN (analyze on) (SELECT \"a\" FROM t)",
            "EXPLAIN INSERT INTO t VALUES (1)",
            "SELECT menu&\"a\" FROM t",
            "SELECT E'it\\'s' -- done",
            "SELECT $1, $a$INSERT$a$;",
            "/* nothing */ -- here",
        ];
        for sql in postgres {
            assert!(is_read_only_in(sql, &POSTGRES), "{sql}");
        }
        let mysql = [
            "SELECT /*+ MAX_EXECUTION_TIME(1000) */ 1;",
            "SELECT REPLACE(a, 'x', 'y'), INSERT('abc', 1, 1, 'x') FROM t",
            "DESC ANALYZE SELECT 1",
            "# nothing",
        ];
        for sql in mysql {
            assert!(is_read_only_in(sql, &MYSQL), "{sql}");
        }
    }
}
