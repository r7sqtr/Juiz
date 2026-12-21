//! Running a SQL file statement by statement while a blocking thread reads and splits it. MySQL restores send runs
//! of INSERT and REPLACE statements to the server several to a request.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::ops::Range;
use std::path::Path;

use juiz_core::{DatabaseError, DatabaseKind, ErrorKind, SqlDialect};
use juiz_db::{BatchError, Bytes, Connection};
use juiz_sql::database_change::database_change;
use tokio::sync::mpsc;

use super::script::{Item, Splitter, too_long};
use super::{CancelToken, DumpError, RestoreReport, TransferProgress, unless_cancelled};

/// How many split statements and data blocks may wait to be run.
const QUEUE: usize = 32;
/// The longest statement text shown with an error.
const PREVIEW: usize = 200;
/// The most bytes of INSERT and REPLACE statements a MySQL restore sends in one request.
const BATCH_BYTES: usize = 1024 * 1024;
/// The most statements a MySQL restore sends in one request. A cancelled restore waits for the request it sent
/// last, and a megabyte of one-row INSERTs takes MySQL several seconds when each commit waits for the disk.
const BATCH_STATEMENTS: usize = 1000;
/// Room kept below the server's `max_allowed_packet` in a request holding several statements.
const PACKET_MARGIN: usize = 4096;
/// The most bytes a line or a statement of the file may have, as much as either server accepts in one request. It
/// keeps a file without line ends or with an unclosed quote from filling the memory.
const LONGEST: usize = 1024 * 1024 * 1024;

pub(super) async fn run(connection: &Connection, database: &str, input: &Path, progress: &TransferProgress, cancel: &CancelToken) -> Result<RestoreReport, DumpError> {
    let size = std::fs::metadata(input)?.len();
    progress.set_total_bytes(size);
    progress.set_bytes(0);
    let kind = connection.kind();
    let dialect = connection.dialect();
    let splitter = || Splitter::new(kind, database, dialect.backslash_escapes).with_statement_limit(LONGEST);
    if kind == DatabaseKind::MySql {
        let (file, splitter, database, scan_cancel) = (File::open(input)?, splitter(), database.to_string(), cancel.clone());
        let scan = tokio::task::spawn_blocking(move || check_databases(file, splitter, LONGEST, &database, &dialect, &scan_cancel));
        unless_cancelled(cancel, scan).await?.map_err(|error| DumpError::Io(error.to_string()))??;
    }
    let file = File::open(input)?;
    let splitter = splitter();
    let (sender, mut items) = mpsc::channel(QUEUE);
    let reading_progress = progress.clone();
    let reader = tokio::task::spawn_blocking(move || read(file, splitter, LONGEST, sender, reading_progress));

    let transactional = kind == DatabaseKind::PostgreSql;
    let outcome = async {
        let mut batch = None;
        if transactional {
            unless_cancelled(cancel, connection.execute("BEGIN")).await??;
        } else {
            batch = batch_limit(connection).await.map(Batch::new);
        }
        let report = execute(connection, &mut items, batch, cancel).await?;
        if transactional {
            unless_cancelled(cancel, connection.execute("COMMIT")).await??;
        }
        Ok::<RestoreReport, DumpError>(report)
    }
    .await;
    drop(items);
    let _ = reader.await;
    match outcome {
        Ok(report) => Ok(RestoreReport { bytes: size, ..report }),
        Err(error) => {
            if error == DumpError::Cancelled {
                let _ = connection.cancel_current_query().await;
            }
            if transactional {
                let _ = connection.execute("ROLLBACK").await;
            }
            Err(error)
        }
    }
}

/// How many bytes of statements a MySQL restore may send in one request: [`BATCH_BYTES`], less when the server's
/// `max_allowed_packet` is smaller. `None` when the connection does not run several statements per request.
async fn batch_limit(connection: &Connection) -> Option<usize> {
    if connection.execute_batch_raw(Bytes::from_static(b"DO 1;DO 1")).await != Ok(2) {
        return None;
    }
    let rows = connection.query_rows("SELECT @@max_allowed_packet").await.ok()?;
    let packet = rows.first()?.first()?.text()?.trim().parse::<usize>().ok()?;
    Some(BATCH_BYTES.min(packet.saturating_sub(PACKET_MARGIN))).filter(|limit| *limit > 0)
}

/// INSERT and REPLACE statements of a MySQL restore waiting to be sent to the server in one request, joined by
/// `;`. The server runs each on its own with autocommit, as if it were sent alone, and stops at the first that
/// fails; the statements after it in the request do not run.
///
/// A request already sent is never stopped with `KILL QUERY`: when the kill lands between two of its statements,
/// MariaDB ends the request without telling the client, which then waits for results that never come. A restore
/// cancelled while a request runs waits for all of its statements to finish instead.
struct Batch {
    /// The most bytes one request may hold.
    limit: usize,
    sql: Vec<u8>,
    /// Where each statement starts in the file, and its bytes in `sql`.
    statements: Vec<(u64, Range<usize>)>,
}

impl Batch {
    fn new(limit: usize) -> Self {
        Self { limit, sql: Vec::new(), statements: Vec::new() }
    }

    /// Whether `sql` may wait in a batch: an INSERT or REPLACE statement that fits in a request by itself and was
    /// split at a `;`, so the server sees it as one statement.
    fn accepts(&self, sql: &[u8], default_delimiter: bool) -> bool {
        default_delimiter && sql.len() <= self.limit && is_insert(sql)
    }

    /// Adds the statement `sql` that starts on `line`, first sending the statements waiting when it does not fit
    /// with them or they number [`BATCH_STATEMENTS`]. Returns how many statements were sent.
    async fn add(&mut self, connection: &Connection, sql: Vec<u8>, line: u64, cancel: &CancelToken) -> Result<u64, DumpError> {
        let mut sent = 0;
        if !self.sql.is_empty() && (self.sql.len() + 1 + sql.len() > self.limit || self.statements.len() >= BATCH_STATEMENTS) {
            sent = self.send(connection, cancel).await?;
        }
        let start = if self.sql.is_empty() {
            self.sql = sql;
            0
        } else {
            self.sql.push(b';');
            let start = self.sql.len();
            self.sql.extend_from_slice(&sql);
            start
        };
        self.statements.push((line, start..self.sql.len()));
        Ok(sent)
    }

    /// Sends the statements waiting, a single one as it would be sent without batching, and waits for several to
    /// finish even when the restore is cancelled meanwhile. Returns how many ran.
    async fn send(&mut self, connection: &Connection, cancel: &CancelToken) -> Result<u64, DumpError> {
        let statements = std::mem::take(&mut self.statements);
        let sql = std::mem::take(&mut self.sql);
        match statements.as_slice() {
            [] => return Ok(0),
            [(line, _)] => {
                run_alone(connection, sql, *line, cancel).await?;
                return Ok(1);
            }
            _ => {}
        }
        let sql = Bytes::from(sql);
        let failed = |index: usize, error: DatabaseError| {
            let (line, range) = &statements[index.min(statements.len() - 1)];
            DumpError::Statement { line: *line, statement: preview(&sql[range.clone()]), error }
        };
        let outcome = connection.execute_batch_raw(sql.clone()).await;
        if cancel.is_cancelled() {
            return Err(DumpError::Cancelled);
        }
        match outcome {
            Ok(completed) if completed == statements.len() => Ok(completed as u64),
            Ok(completed) => Err(failed(
                completed,
                DatabaseError::new(ErrorKind::ProtocolViolation, format!("The server answered {} statements sent together with {completed} results.", statements.len())),
            )),
            Err(BatchError { completed, error }) => Err(failed(completed, error)),
        }
    }
}

/// Runs one statement in a request of its own.
async fn run_alone(connection: &Connection, sql: Vec<u8>, line: u64, cancel: &CancelToken) -> Result<(), DumpError> {
    let statement = preview(&sql);
    unless_cancelled(cancel, connection.execute_raw(sql)).await?.map_err(|error| DumpError::Statement { line, statement, error })
}

/// Whether `sql` is an INSERT or REPLACE statement.
fn is_insert(sql: &[u8]) -> bool {
    let word = first_word(sql);
    word.eq_ignore_ascii_case(b"insert") || word.eq_ignore_ascii_case(b"replace")
}

/// The first word of `sql`, after a `/*!NNNNN` or `/*M!NNNNN` version comment that opens it.
fn first_word(sql: &[u8]) -> &[u8] {
    let mut rest = sql;
    for opening in [b"/*!".as_slice(), b"/*M!"] {
        if let Some(inside) = rest.strip_prefix(opening) {
            rest = &inside[inside.iter().take_while(|byte| byte.is_ascii_digit()).count()..];
            break;
        }
    }
    let start = rest.iter().position(|byte| !byte.is_ascii_whitespace()).unwrap_or(rest.len());
    let rest = &rest[start..];
    &rest[..rest.iter().take_while(|byte| byte.is_ascii_alphabetic()).count()]
}

/// Reads `file` line by line into `splitter` and sends what it splits off, until the file ends or the receiver
/// goes away. A line of more than `line_limit` bytes ends the reading with an error.
fn read(file: impl Read, splitter: Splitter, line_limit: usize, sender: mpsc::Sender<Result<Item, DumpError>>, progress: TransferProgress) {
    let outcome = split_file(file, splitter, line_limit, |bytes| progress.set_bytes(bytes), |item| Ok(sender.blocking_send(Ok(item)).is_ok()));
    if let Err(error) = outcome {
        let _ = sender.blocking_send(Err(error));
    }
}

/// Reads all of `file` before anything runs, failing at the first statement that selects, creates or drops a
/// database other than `database`, or one whose database cannot be read. A MySQL restore cannot be rolled back, so
/// a file that would write outside the database the user confirmed must not start.
fn check_databases(file: impl Read, splitter: Splitter, line_limit: usize, database: &str, dialect: &SqlDialect, cancel: &CancelToken) -> Result<(), DumpError> {
    split_file(file, splitter, line_limit, |_| {}, |item| {
        if cancel.is_cancelled() {
            return Err(DumpError::Cancelled);
        }
        if let Item::Statement { sql, line } = &item
            && database_change(&String::from_utf8_lossy(sql), dialect).is_some_and(|change| change.database() != Some(database))
        {
            return Err(DumpError::OtherDatabase { line: *line, statement: preview(sql) });
        }
        Ok(true)
    })
}

/// Reads `file` line by line into `splitter` and hands what it splits off to `take`, telling `read` how many
/// bytes were read after each line, until the file ends or `take` returns `false`. A line of more than
/// `line_limit` bytes ends the reading with an error.
fn split_file(
    file: impl Read,
    mut splitter: Splitter,
    line_limit: usize,
    mut read: impl FnMut(u64),
    mut take: impl FnMut(Item) -> Result<bool, DumpError>,
) -> Result<(), DumpError> {
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let mut line = Vec::with_capacity(64 * 1024);
    let mut items = Vec::new();
    let mut bytes = 0u64;
    let mut number = 0u64;
    loop {
        line.clear();
        number += 1;
        match reader.by_ref().take((line_limit as u64).saturating_add(1)).read_until(b'\n', &mut line)? {
            0 => break,
            count if count > line_limit => return Err(too_long("line", number, line_limit)),
            count => bytes += count as u64,
        }
        splitter.push_line(&line, &mut items)?;
        for item in items.drain(..) {
            if !take(item)? {
                return Ok(());
            }
        }
        read(bytes);
    }
    splitter.finish(&mut items);
    for item in items.drain(..) {
        if !take(item)? {
            return Ok(());
        }
    }
    Ok(())
}

/// Runs the statements of `items`, sending INSERT and REPLACE statements through `batch` when there is one.
async fn execute(
    connection: &Connection,
    items: &mut mpsc::Receiver<Result<Item, DumpError>>,
    mut batch: Option<Batch>,
    cancel: &CancelToken,
) -> Result<RestoreReport, DumpError> {
    let mut report = RestoreReport::default();
    let mut default_delimiter = true;
    while let Some(item) = unless_cancelled(cancel, items.recv()).await? {
        let item = match item {
            Ok(item) => item,
            Err(error) => {
                if let Some(batch) = &mut batch {
                    batch.send(connection, cancel).await?;
                }
                return Err(error);
            }
        };
        match item {
            Item::Statement { sql, line } => {
                if let Some(batch) = &mut batch {
                    if batch.accepts(&sql, default_delimiter) {
                        report.statements += batch.add(connection, sql, line, cancel).await?;
                        continue;
                    }
                    report.statements += batch.send(connection, cancel).await?;
                }
                run_alone(connection, sql, line, cancel).await?;
                report.statements += 1;
            }
            Item::Delimiter(delimiter) => default_delimiter = delimiter == b";",
            Item::CopyStart { sql, line } => {
                let statement = preview(&sql);
                let failed = |error: DatabaseError| DumpError::Statement { line, statement: statement.clone(), error };
                let sql = String::from_utf8(sql).map_err(|_| failed(DatabaseError::new(ErrorKind::Server, "The statement is not valid UTF-8.")))?;
                report.copied_rows += copy(connection, &sql, items, cancel).await.map_err(|error| match error {
                    CopyError::Server(error) => failed(error),
                    CopyError::Other(error) => error,
                })?;
                report.statements += 1;
            }
            Item::CopyData(_) | Item::CopyEnd => {}
        }
    }
    if let Some(batch) = &mut batch {
        report.statements += batch.send(connection, cancel).await?;
    }
    Ok(report)
}

enum CopyError {
    Server(DatabaseError),
    Other(DumpError),
}

/// Runs one `COPY ... FROM stdin` with the data blocks that follow it, up to its end marker.
async fn copy(connection: &Connection, sql: &str, items: &mut mpsc::Receiver<Result<Item, DumpError>>, cancel: &CancelToken) -> Result<u64, CopyError> {
    let (data, receiver) = mpsc::channel::<Result<Bytes, String>>(8);
    let copying = connection.copy_in(sql, receiver);
    let mut data = Some(data);
    let mut problem: Option<DumpError> = None;
    loop {
        let next = match unless_cancelled(cancel, items.recv()).await {
            Ok(next) => next,
            Err(error) => {
                problem = Some(error);
                break;
            }
        };
        match next {
            None | Some(Ok(Item::CopyEnd)) => break,
            Some(Ok(Item::CopyData(block))) => {
                if let Some(sender) = &data {
                    match unless_cancelled(cancel, sender.send(Ok(Bytes::from(block)))).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => data = None,
                        Err(error) => {
                            problem = Some(error);
                            break;
                        }
                    }
                }
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => {
                problem = Some(error);
                break;
            }
        }
    }
    if let (Some(problem), Some(sender)) = (&problem, &data) {
        let _ = sender.try_send(Err(problem.to_string()));
    }
    drop(data);
    if let Some(problem) = problem {
        return Err(CopyError::Other(problem));
    }
    match unless_cancelled(cancel, copying).await {
        Ok(Ok(rows)) => Ok(rows),
        Ok(Err(error)) => Err(CopyError::Server(error)),
        Err(error) => Err(CopyError::Other(error)),
    }
}

/// The start of a statement on one line, for error messages.
fn preview(sql: &[u8]) -> String {
    let head = String::from_utf8_lossy(&sql[..sql.len().min(PREVIEW * 4)]);
    let single_line = head.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() > PREVIEW || sql.len() > PREVIEW * 4 {
        format!("{}…", single_line.chars().take(PREVIEW).collect::<String>())
    } else {
        single_line
    }
}

#[cfg(test)]
mod tests {
    use juiz_core::DatabaseKind;
    use tokio::sync::mpsc;

    use super::super::script::{Item, Splitter, too_long};
    use juiz_core::SqlDialect;

    use super::super::{CancelToken, DumpError, TransferProgress};
    use super::{Batch, check_databases, is_insert, preview, read};

    fn check_mysql(script: &str, cancel: &CancelToken) -> Result<(), DumpError> {
        let splitter = Splitter::new(DatabaseKind::MySql, "shop", true);
        check_databases(script.as_bytes(), splitter, 1024, "shop", &SqlDialect::new(DatabaseKind::MySql, true), cancel)
    }

    #[test]
    fn refuses_files_that_leave_the_database_restored_to() {
        let check = |script: &str| check_mysql(script, &CancelToken::new());
        let other = |line: u64, statement: &str| Err(DumpError::OtherDatabase { line, statement: statement.into() });
        assert_eq!(check("CREATE DATABASE /*!32312 IF NOT EXISTS*/ `shop`;\nUSE `shop`;\nINSERT INTO t VALUES ('USE other');\n"), Ok(()));
        assert_eq!(check("INSERT INTO t VALUES (1);\nUSE `shop_live`;\nINSERT INTO t VALUES (2);\n"), other(2, "USE `shop_live`"));
        assert_eq!(check("USE SHOP;\n"), other(1, "USE SHOP"));
        assert_eq!(check("SELECT 1;\n/*!40000 DROP DATABASE IF EXISTS `other`*/;\n"), other(2, "/*!40000 DROP DATABASE IF EXISTS `other`*/"));
        assert_eq!(check("CREATE SCHEMA other;\n"), other(1, "CREATE SCHEMA other"));
        assert_eq!(check("USE \"shop\";\n"), other(1, "USE \"shop\""));
        assert_eq!(check("DELIMITER ;;\nUSE other;;\n"), other(2, "USE other"));
    }

    #[test]
    fn stops_checking_a_file_when_cancelled() {
        let cancel = CancelToken::new();
        cancel.cancel();
        assert_eq!(check_mysql("SELECT 1;\n", &cancel), Err(DumpError::Cancelled));
    }

    fn read_with_limits(script: &str, line: usize, statement: usize) -> Vec<Result<Item, DumpError>> {
        let (sender, mut receiver) = mpsc::channel(64);
        let splitter = Splitter::new(DatabaseKind::PostgreSql, "shop", false).with_statement_limit(statement);
        read(script.as_bytes(), splitter, line, sender, TransferProgress::new());
        std::iter::from_fn(|| receiver.blocking_recv()).collect()
    }

    #[test]
    fn stops_at_lines_and_statements_longer_than_the_limits() {
        let statement = |sql: &str, line: u64| Ok(Item::Statement { sql: sql.into(), line });
        assert_eq!(read_with_limits("SELECT 1;\nSELECT 2;", 10, 9), [statement("SELECT 1", 1), statement("SELECT 2", 2)]);
        assert_eq!(read_with_limits("SELECT 1;\nSELECT 2222;\nSELECT 3;\n", 10, 100), [statement("SELECT 1", 1), Err(too_long("line", 2, 10))]);
        assert_eq!(read_with_limits("SELECT 1;\nSELECT\n 2,\n 3;\n", 10, 9), [statement("SELECT 1", 1), Err(too_long("statement", 2, 9))]);
        let copied = read_with_limits("COPY t FROM stdin;\n1234567890123456789\n\\.\n", 19, 19);
        assert_eq!(copied.last(), Some(&Err(too_long("line", 2, 19))));
    }

    #[test]
    fn previews_statements_on_one_short_line() {
        assert_eq!(preview(b"INSERT INTO t\n  VALUES (1)"), "INSERT INTO t VALUES (1)");
        let long = format!("INSERT INTO t VALUES {}", "(1),".repeat(500));
        let shown = preview(long.as_bytes());
        assert!(shown.ends_with('…') && shown.chars().count() == 201, "{shown}");
    }

    #[test]
    fn batches_only_inserts_split_at_semicolons_that_fit_in_a_request() {
        for sql in ["INSERT INTO `t` VALUES (1)", "insert\tignore into t values (1)", "REPLACE INTO t VALUES (1)", "/*!40000 INSERT INTO t VALUES (1) */"] {
            assert!(is_insert(sql.as_bytes()), "{sql}");
        }
        for sql in ["INSERTED", "UPDATE t SET a = 1", "CALL p()", "/*!40000 ALTER TABLE `t` DISABLE KEYS */", "LOCK TABLES `t` WRITE", "SELECT 'INSERT'"] {
            assert!(!is_insert(sql.as_bytes()), "{sql}");
        }
        let batch = Batch::new(40);
        assert!(batch.accepts(b"INSERT INTO t VALUES (1)", true));
        assert!(!batch.accepts(b"INSERT INTO t VALUES (1)", false), "a statement split at another delimiter may hold several");
        assert!(!batch.accepts(b"INSERT INTO t VALUES (1), (2), (3), (4), (5)", true), "longer than a request");
        assert!(!batch.accepts(b"SET NAMES utf8mb4", true));
    }
}
