//! Connections to MySQL, MariaDB and PostgreSQL servers: statements with streamed text results, cancellation,
//! transactional writes, PostgreSQL `COPY` in both directions, and the catalog queries behind the sidebar and
//! the structure view.

mod catalog;
mod mysql;
mod mysql_catalog;
mod postgres;
mod postgres_catalog;
mod postgres_types;
mod session;
mod tls;

use std::future::Future;
use std::sync::Arc;

pub use bytes::Bytes;
use juiz_core::{
    CellValue, ConnectionConfiguration, DatabaseError, DatabaseKind, ErrorKind, QueryEvent, QueryResult, RowFilter,
    SqlDialect, TablePageRequest, TableReference,
};
use tokio::sync::{mpsc, oneshot};

use crate::session::{EventSink, Job};

/// How many events a [`Connection::stream`] receiver buffers before the connection waits for the reader.
const EVENT_BUFFER: usize = 16;

/// Tells whether the route to a server, such as an SSH tunnel, is still open.
pub type RouteCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// A statement for [`Connection::apply_checked`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedStatement {
    pub sql: String,
    /// Whether the statement must change exactly one row, as an UPDATE or DELETE of one edited row must.
    pub expects_single_row: bool,
}

/// Why [`Connection::apply_checked`] wrote nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyError {
    /// The statement at `index` failed, or starting or committing the transaction failed when `index` is `None`.
    Failed { index: Option<usize>, error: DatabaseError },
    /// The statement at `index` changed `affected_rows` rows instead of exactly one.
    Conflict { index: usize, affected_rows: Option<u64> },
}

impl ApplyError {
    /// The error as a [`DatabaseError`], describing a conflict as a server error.
    pub fn into_database_error(self) -> DatabaseError {
        match self {
            ApplyError::Failed { error, .. } => error,
            ApplyError::Conflict { affected_rows, .. } => {
                let matched = affected_rows.map_or_else(|| "?".to_string(), |rows| rows.to_string());
                DatabaseError::new(
                    ErrorKind::Server,
                    format!("The row was changed or deleted by someone else (rows matched: {matched}). Nothing was saved."),
                )
            }
        }
    }
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.clone().into_database_error(), formatter)
    }
}

impl std::error::Error for ApplyError {}

/// Why [`Connection::execute_batch_raw`] stopped before the end of its statements.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchError {
    /// How many results the server sent before the error. When every statement of the batch returns one result,
    /// this is the index of the statement that failed.
    pub completed: usize,
    pub error: DatabaseError,
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, formatter)
    }
}

impl std::error::Error for BatchError {}

/// An open session with a MySQL, MariaDB or PostgreSQL server.
///
/// Clones share the session. Statements run one at a time in the order they were submitted; the session is
/// closed by [`Connection::close`] or when the last clone is dropped.
#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
}

struct Inner {
    kind: DatabaseKind,
    server_version: String,
    dialect: SqlDialect,
    is_mariadb: bool,
    jobs: mpsc::UnboundedSender<Job>,
    canceller: Canceller,
}

enum Canceller {
    MySql(mysql::Canceller),
    Postgres(postgres::Canceller),
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("kind", &self.inner.kind)
            .field("server_version", &self.inner.server_version)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Opens a session as `configuration` describes, honouring its TLS mode and connect timeout.
    pub async fn connect(configuration: &ConnectionConfiguration) -> Result<Connection, DatabaseError> {
        Self::open(configuration, None).await
    }

    /// Like [`Connection::connect`], for a server reached through a tunnel. Once `is_route_open` returns `false`, the
    /// session makes no further connection, so [`Connection::cancel_current_query`] fails instead of signing in to
    /// whatever answers on the tunnel's address by then.
    pub async fn connect_through(
        configuration: &ConnectionConfiguration,
        is_route_open: RouteCheck,
    ) -> Result<Connection, DatabaseError> {
        Self::open(configuration, Some(is_route_open)).await
    }

    async fn open(configuration: &ConnectionConfiguration, route: Option<RouteCheck>) -> Result<Connection, DatabaseError> {
        match configuration.kind {
            DatabaseKind::MySql => mysql::connect(configuration, route).await,
            DatabaseKind::PostgreSql => postgres::connect(configuration, route).await,
        }
    }

    fn assemble(
        kind: DatabaseKind,
        server_version: String,
        dialect: SqlDialect,
        is_mariadb: bool,
        jobs: mpsc::UnboundedSender<Job>,
        canceller: Canceller,
    ) -> Connection {
        Connection { inner: Arc::new(Inner { kind, server_version, dialect, is_mariadb, jobs, canceller }) }
    }

    pub fn kind(&self) -> DatabaseKind {
        self.inner.kind
    }

    /// The version string the server reports, such as `8.4.7`, `11.4.9-MariaDB` or `18.1 (Debian 18.1-1)`.
    pub fn server_version(&self) -> &str {
        &self.inner.server_version
    }

    /// How to spell identifiers and literals for this server, including its string-escaping mode at connect time.
    pub fn dialect(&self) -> SqlDialect {
        self.inner.dialect
    }

    /// Whether a MySQL-protocol server is MariaDB.
    pub fn is_mariadb(&self) -> bool {
        self.inner.is_mariadb
    }

    /// Runs one SQL statement and streams its results. Callers split scripts into statements themselves.
    ///
    /// Each result set arrives as `Columns`, any number of `Rows` batches and `Completed`; a statement without a
    /// result set sends only `Completed`. A failure arrives as the last item. With `Some(limit)`, at most
    /// `limit + 1` rows of each result set are converted and sent, so a caller keeping `limit` rows can tell the
    /// result was cut off; later rows are read from the server and dropped. Dropping the receiver stops
    /// conversion but the statement still runs to completion.
    pub fn stream(&self, sql: &str, row_limit: Option<usize>) -> mpsc::Receiver<Result<QueryEvent, DatabaseError>> {
        let (sender, receiver) = mpsc::channel(EVENT_BUFFER);
        self.submit(Job::Run { sql: sql.to_owned(), row_limit, sink: EventSink::channel(sender) });
        receiver
    }

    /// Runs one SQL statement and collects every result it produces.
    pub async fn execute(&self, sql: &str) -> Result<Vec<QueryResult>, DatabaseError> {
        let mut receiver = self.stream(sql, None);
        let mut events = Vec::new();
        while let Some(event) = receiver.recv().await {
            events.push(event?);
        }
        Ok(QueryResult::collect(events))
    }

    /// The rows of the first result set of `sql`, or no rows when it has none.
    pub async fn query_rows(&self, sql: &str) -> Result<Vec<Vec<CellValue>>, DatabaseError> {
        Ok(self.execute(sql).await?.into_iter().find(QueryResult::has_result_set).map(|result| result.rows).unwrap_or_default())
    }

    /// Runs one statement given as raw bytes and discards any rows it returns. MySQL receives the bytes unchanged,
    /// so scripts holding binary string literals run as written; PostgreSQL statements must be UTF-8.
    pub async fn execute_raw(&self, sql: Vec<u8>) -> Result<(), DatabaseError> {
        let (reply, outcome) = oneshot::channel();
        self.submit(Job::RunDiscarding { sql, reply });
        outcome.await.unwrap_or_else(|_| Err(session::closed_error()))
    }

    /// Sends several MySQL statements joined by `;` in one request and discards any rows they return. The server
    /// runs them in order, each on its own as if sent alone, and stops at the first that fails. Returns how many
    /// results the server sent: one for each statement, and one more for each result set a `CALL` returns. The
    /// bytes reach the server unchanged. PostgreSQL connections refuse batches.
    ///
    /// Do not stop a batch with [`Connection::cancel_current_query`]: when `KILL QUERY` lands between two of its
    /// statements, MariaDB can end the batch without telling the client, and the session then waits forever for the
    /// rest of its results.
    pub async fn execute_batch_raw(&self, sql: Bytes) -> Result<usize, BatchError> {
        let (reply, outcome) = oneshot::channel();
        self.submit(Job::RunBatchDiscarding { sql, reply });
        outcome.await.unwrap_or_else(|_| Err(BatchError { completed: 0, error: session::closed_error() }))
    }

    /// Runs a PostgreSQL `COPY ... TO STDOUT` statement and streams its data in chunks of whole rows, as the server
    /// writes them. A failure arrives as the last item. Dropping the receiver stops nothing on the server; cancel
    /// the statement to end it early.
    pub fn copy_out(&self, sql: &str) -> mpsc::Receiver<Result<Bytes, DatabaseError>> {
        let (sender, receiver) = mpsc::channel(EVENT_BUFFER);
        self.submit(Job::CopyOut { sql: sql.to_owned(), sink: sender });
        receiver
    }

    /// Runs a PostgreSQL `COPY ... FROM STDIN` statement and sends it everything `data` yields until the sender is
    /// dropped. Sending an error message instead aborts the copy, which then fails with that message. The statement
    /// is queued at once; the returned future resolves with the number of rows copied.
    pub fn copy_in(
        &self,
        sql: &str,
        data: mpsc::Receiver<Result<Bytes, String>>,
    ) -> impl Future<Output = Result<u64, DatabaseError>> + Send + 'static {
        let (reply, outcome) = oneshot::channel();
        self.submit(Job::CopyIn { sql: sql.to_owned(), data, reply });
        async move { outcome.await.unwrap_or_else(|_| Err(session::closed_error())) }
    }

    /// Asks the server to abort the statement running on this session: `KILL QUERY` over a second connection on
    /// MySQL, a cancel request with the session's key on PostgreSQL.
    pub async fn cancel_current_query(&self) -> Result<(), DatabaseError> {
        match &self.inner.canceller {
            Canceller::MySql(canceller) => canceller.cancel().await,
            Canceller::Postgres(canceller) => canceller.cancel().await,
        }
    }

    /// Closes the session after the statements already submitted. Later statements fail with
    /// [`ErrorKind::ConnectionFailed`].
    pub async fn close(&self) -> Result<(), DatabaseError> {
        let (reply, outcome) = oneshot::channel();
        if self.inner.jobs.send(Job::Close { reply }).is_err() {
            return Ok(());
        }
        outcome.await.unwrap_or(Ok(()))
    }

    /// Checks `sql`, a statement built by [`Connection::dialect`] with `filter` in it, before it runs. A WHERE clause
    /// typed by the user must stay inside the parentheses around it and only read data, as
    /// [`juiz_sql::check_raw_filter`] tells; a MySQL server must also accept the whole as one statement, because the
    /// session would run several. Other filters pass. [`Connection::fetch_page`] and [`Connection::count_rows`] check
    /// their statements themselves.
    pub async fn check_filtered_sql(&self, sql: &str, filter: &RowFilter) -> Result<(), DatabaseError> {
        let RowFilter::RawWhere(clause) = filter else { return Ok(()) };
        if clause.trim().is_empty() {
            return Ok(());
        }
        juiz_sql::check_raw_filter(clause, &self.dialect())
            .map_err(|problem| DatabaseError::new(ErrorKind::Server, problem.to_string()))?;
        match self.kind() {
            DatabaseKind::MySql => mysql::ensure_single_statement(self, sql).await,
            DatabaseKind::PostgreSql => Ok(()),
        }
    }

    /// One page of a table for the data grid. A typed WHERE clause is checked by [`Connection::check_filtered_sql`].
    pub async fn fetch_page(&self, request: &TablePageRequest) -> Result<QueryResult, DatabaseError> {
        let sql = self.dialect().select_page(request);
        self.check_filtered_sql(&sql, &request.filter).await?;
        let results = self.execute(&sql).await?;
        Ok(results.into_iter().find(QueryResult::has_result_set).unwrap_or_default())
    }

    /// The exact number of rows matching `filter`. A typed WHERE clause is checked by
    /// [`Connection::check_filtered_sql`].
    pub async fn count_rows(&self, table: &TableReference, filter: &RowFilter) -> Result<i64, DatabaseError> {
        let sql = self.dialect().count_rows(table, filter);
        self.check_filtered_sql(&sql, filter).await?;
        let rows = self.query_rows(&sql).await?;
        rows.first()
            .and_then(|row| row.first())
            .and_then(CellValue::text)
            .and_then(|text| text.trim().parse::<i64>().ok())
            .ok_or_else(|| DatabaseError::new(ErrorKind::ProtocolViolation, "The server did not return a row count."))
    }

    /// Runs `statements` in one transaction, rolling back and returning the first error.
    pub async fn apply(&self, statements: &[String]) -> Result<(), DatabaseError> {
        let checked: Vec<CheckedStatement> =
            statements.iter().map(|sql| CheckedStatement { sql: sql.clone(), expects_single_row: false }).collect();
        self.apply_checked(&checked).await.map_err(ApplyError::into_database_error)
    }

    /// Runs `statements` in one transaction. Rolls back when a statement fails or when a statement that expects
    /// a single row changes any other number of rows. No other statement of this connection runs in between.
    pub async fn apply_checked(&self, statements: &[CheckedStatement]) -> Result<(), ApplyError> {
        let (reply, outcome) = oneshot::channel();
        self.submit(Job::Apply { statements: statements.to_vec(), reply });
        outcome.await.unwrap_or_else(|_| Err(ApplyError::Failed { index: None, error: session::closed_error() }))
    }

    fn submit(&self, job: Job) {
        if let Err(mpsc::error::SendError(job)) = self.inner.jobs.send(job) {
            job.reject();
        }
    }
}
