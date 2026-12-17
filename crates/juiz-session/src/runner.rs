use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use juiz_core::{CellValue, DatabaseError, ErrorKind, QueryEvent, ResultColumn, StatementSummary};
use juiz_db::Connection;
use juiz_sql::SqlStatement;
use tokio::sync::mpsc;

static NEXT_RESULT_ID: AtomicU64 = AtomicU64::new(1);

/// One result set, or one failed statement, from a script run.
#[derive(Clone, Debug)]
pub struct StatementResult {
    pub id: u64,
    /// Position of the statement in the script, 0-based.
    pub statement_index: usize,
    pub statement: SqlStatement,
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<CellValue>>,
    pub summary: Option<StatementSummary>,
    pub duration: Duration,
    /// The server had more rows than the runner keeps; the query was stopped on the server.
    pub is_truncated: bool,
    pub error: Option<DatabaseError>,
}

impl StatementResult {
    fn new(statement_index: usize, statement: SqlStatement, duration: Duration) -> Self {
        Self {
            id: NEXT_RESULT_ID.fetch_add(1, Ordering::Relaxed),
            statement_index,
            statement,
            columns: Vec::new(),
            rows: Vec::new(),
            summary: None,
            duration,
            is_truncated: false,
            error: None,
        }
    }

    pub fn has_result_set(&self) -> bool {
        !self.columns.is_empty()
    }
}

#[derive(Default)]
struct RunnerState {
    is_running: bool,
    cancel_requested: bool,
    type_names: HashMap<u32, String>,
}

/// Runs the statements of a script one after another on a connection.
pub struct QueryRunner {
    connection: Connection,
    row_limit: usize,
    guard: Option<String>,
    state: Arc<Mutex<RunnerState>>,
}

impl QueryRunner {
    pub const DEFAULT_ROW_LIMIT: usize = 10_000;

    pub fn new(connection: Connection, row_limit: usize) -> Self {
        Self { connection, row_limit, guard: None, state: Arc::new(Mutex::new(RunnerState::default())) }
    }

    /// Runs `sql` before every statement, and no statement after it fails. Keeps a read-only session read-only even if
    /// a statement before it changed the session.
    pub fn guarded_by(mut self, sql: Option<String>) -> Self {
        self.guard = sql;
        self
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn row_limit(&self) -> usize {
        self.row_limit
    }

    pub fn is_running(&self) -> bool {
        self.lock().is_running
    }

    /// Sends one [`StatementResult`] per result set to `results`. Stops after the first error or a cancellation.
    pub async fn run(&self, statements: Vec<SqlStatement>, results: mpsc::UnboundedSender<StatementResult>) {
        {
            let mut state = self.lock();
            state.is_running = true;
            state.cancel_requested = false;
        }
        for (index, statement) in statements.into_iter().enumerate() {
            if self.is_cancel_requested() || results.is_closed() {
                break;
            }
            if let Some(guard) = &self.guard
                && let Err(error) = self.connection.execute(guard).await
            {
                let mut result = StatementResult::new(index, statement, Duration::ZERO);
                let message = format!("Not run: the connection could not be made read-only. {}", error.message);
                result.error = Some(DatabaseError::new(ErrorKind::ConnectionFailed, message));
                let _ = results.send(result);
                break;
            }
            if !self.execute(statement, index, &results).await {
                break;
            }
        }
        self.lock().is_running = false;
    }

    /// Asks the server to stop the running statement. Remaining statements are skipped.
    pub async fn cancel(&self) {
        let should_cancel = {
            let mut state = self.lock();
            if state.is_running {
                state.cancel_requested = true;
            }
            state.is_running
        };
        if should_cancel {
            let _ = self.connection.cancel_current_query().await;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunnerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_cancel_requested(&self) -> bool {
        self.lock().cancel_requested
    }

    async fn execute(&self, statement: SqlStatement, index: usize, results: &mpsc::UnboundedSender<StatementResult>) -> bool {
        let started = Instant::now();
        let mut columns: Vec<ResultColumn> = Vec::new();
        let mut rows: Vec<Vec<CellValue>> = Vec::new();
        let mut is_truncated = false;
        let mut events = self.connection.stream(&statement.text, Some(self.row_limit));

        while let Some(event) = events.recv().await {
            match event {
                Ok(QueryEvent::Columns(result_columns)) => {
                    columns = result_columns;
                    rows = Vec::new();
                    is_truncated = false;
                }
                Ok(QueryEvent::Rows(batch)) => {
                    if is_truncated {
                        continue;
                    }
                    let room = self.row_limit.saturating_sub(rows.len());
                    let arrived = batch.len();
                    rows.extend(batch.into_iter().take(room));
                    if arrived > room {
                        is_truncated = true;
                        let _ = self.connection.cancel_current_query().await;
                    }
                }
                Ok(QueryEvent::Completed(summary)) => {
                    let mut result = StatementResult::new(index, statement.clone(), started.elapsed());
                    result.columns = self.named_types(std::mem::take(&mut columns)).await;
                    result.rows = std::mem::take(&mut rows);
                    result.summary = Some(summary);
                    result.is_truncated = is_truncated;
                    is_truncated = false;
                    let _ = results.send(result);
                }
                Err(error) => {
                    if is_truncated && error.kind == ErrorKind::Cancelled && !self.is_cancel_requested() {
                        let mut result = StatementResult::new(index, statement, started.elapsed());
                        result.columns = self.named_types(columns).await;
                        result.rows = rows;
                        result.is_truncated = true;
                        let _ = results.send(result);
                        return true;
                    }
                    let reported = if self.is_cancel_requested() {
                        let mut cancelled = DatabaseError::new(ErrorKind::Cancelled, "The query was cancelled.");
                        cancelled.code = error.code;
                        cancelled
                    } else {
                        error
                    };
                    let mut result = StatementResult::new(index, statement, started.elapsed());
                    result.error = Some(reported);
                    let _ = results.send(result);
                    return false;
                }
            }
        }
        true
    }

    /// Replaces placeholder names such as `OID 16386` with the server's type names.
    async fn named_types(&self, mut columns: Vec<ResultColumn>) -> Vec<ResultColumn> {
        let unnamed: Vec<u32> = columns.iter().filter(|column| column.type_name.starts_with("OID ")).filter_map(|column| column.type_oid).collect();
        if unnamed.is_empty() {
            return columns;
        }
        let missing: Vec<u32> = {
            let state = self.lock();
            unnamed.iter().copied().filter(|oid| !state.type_names.contains_key(oid)).collect()
        };
        if !missing.is_empty()
            && let Ok(fetched) = self.connection.type_names(&missing).await
        {
            let mut state = self.lock();
            for (oid, name) in fetched {
                state.type_names.entry(oid).or_insert(name);
            }
        }
        let state = self.lock();
        for column in &mut columns {
            if column.type_name.starts_with("OID ")
                && let Some(name) = column.type_oid.and_then(|oid| state.type_names.get(&oid))
            {
                column.type_name = name.clone();
            }
        }
        columns
    }
}
