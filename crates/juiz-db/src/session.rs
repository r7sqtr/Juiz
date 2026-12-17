use std::future::Future;

use bytes::Bytes;
use juiz_core::{DatabaseError, DatabaseKind, ErrorKind, QueryEvent, QueryResult};
use tokio::sync::{mpsc, oneshot};

use crate::{ApplyError, BatchError, CheckedStatement, RouteCheck};

/// Rows are sent to readers in batches of this size.
pub(crate) const ROW_BATCH: usize = 500;

/// A server session that runs one statement at a time.
pub(crate) trait Session: Send + 'static {
    /// Runs one statement, sending its events to `sink`. A failure is returned rather than sent.
    fn run(
        &mut self,
        sql: &str,
        row_limit: Option<usize>,
        sink: &mut EventSink,
    ) -> impl Future<Output = Result<(), DatabaseError>> + Send;

    /// Runs one statement given as raw bytes and discards any rows it returns.
    fn run_discarding(&mut self, sql: Vec<u8>) -> impl Future<Output = Result<(), DatabaseError>> + Send;

    /// Runs several statements sent in one request and discards any rows they return. Returns how many results
    /// arrived, or how many arrived before the error that stopped the rest.
    fn run_batch_discarding(&mut self, sql: Bytes) -> impl Future<Output = Result<usize, BatchError>> + Send {
        let _ = sql;
        async { Err(BatchError { completed: 0, error: batch_unsupported() }) }
    }

    /// Runs a `COPY ... TO STDOUT` statement and sends its data to `sink` in chunks of whole rows.
    fn copy_out(
        &mut self,
        sql: &str,
        sink: &mpsc::Sender<Result<Bytes, DatabaseError>>,
    ) -> impl Future<Output = Result<(), DatabaseError>> + Send {
        let _ = (sql, sink);
        async { Err(copy_unsupported()) }
    }

    /// Runs a `COPY ... FROM STDIN` statement fed from `data` until it closes, or aborts the copy when `data`
    /// sends an error message. Returns the number of rows copied.
    fn copy_in(
        &mut self,
        sql: &str,
        data: &mut mpsc::Receiver<Result<Bytes, String>>,
    ) -> impl Future<Output = Result<u64, DatabaseError>> + Send {
        let _ = (sql, data);
        async { Err(copy_unsupported()) }
    }

    fn close(self) -> impl Future<Output = Result<(), DatabaseError>> + Send;
}

/// Work for the task that owns a session.
pub(crate) enum Job {
    Run { sql: String, row_limit: Option<usize>, sink: EventSink },
    Apply { statements: Vec<CheckedStatement>, reply: oneshot::Sender<Result<(), ApplyError>> },
    RunDiscarding { sql: Vec<u8>, reply: oneshot::Sender<Result<(), DatabaseError>> },
    RunBatchDiscarding { sql: Bytes, reply: oneshot::Sender<Result<usize, BatchError>> },
    CopyOut { sql: String, sink: mpsc::Sender<Result<Bytes, DatabaseError>> },
    CopyIn { sql: String, data: mpsc::Receiver<Result<Bytes, String>>, reply: oneshot::Sender<Result<u64, DatabaseError>> },
    Close { reply: oneshot::Sender<Result<(), DatabaseError>> },
}

impl Job {
    /// Answers a job that can no longer run because the session is closed.
    pub(crate) fn reject(self) {
        match self {
            Job::Run { sink, .. } => sink.reject(closed_error()),
            Job::Apply { reply, .. } => {
                let _ = reply.send(Err(ApplyError::Failed { index: None, error: closed_error() }));
            }
            Job::RunDiscarding { reply, .. } => {
                let _ = reply.send(Err(closed_error()));
            }
            Job::RunBatchDiscarding { reply, .. } => {
                let _ = reply.send(Err(BatchError { completed: 0, error: closed_error() }));
            }
            Job::CopyOut { sink, .. } => {
                let _ = sink.try_send(Err(closed_error()));
            }
            Job::CopyIn { reply, .. } => {
                let _ = reply.send(Err(closed_error()));
            }
            Job::Close { reply } => {
                let _ = reply.send(Ok(()));
            }
        }
    }
}

pub(crate) fn closed_error() -> DatabaseError {
    DatabaseError::new(ErrorKind::ConnectionFailed, "The connection is closed.")
}

/// Fails when `route` says the tunnel to the server is gone. Another program may hold its address by now.
pub(crate) fn ensure_route(route: Option<&RouteCheck>) -> Result<(), DatabaseError> {
    if route.is_none_or(|is_open| is_open()) {
        return Ok(());
    }
    Err(DatabaseError::new(ErrorKind::ConnectionFailed, "The SSH or AWS tunnel stopped."))
}

fn copy_unsupported() -> DatabaseError {
    DatabaseError::new(ErrorKind::Server, "COPY is only available on PostgreSQL.")
}

fn batch_unsupported() -> DatabaseError {
    DatabaseError::new(ErrorKind::Server, "Batches of statements are only available on MySQL.")
}

/// Where a running statement sends its events: a reader's channel, or a list the session task collects itself.
pub(crate) struct EventSink {
    target: Target,
}

enum Target {
    Channel(mpsc::Sender<Result<QueryEvent, DatabaseError>>),
    Collect(Vec<QueryEvent>),
    Detached,
}

impl EventSink {
    pub(crate) fn channel(sender: mpsc::Sender<Result<QueryEvent, DatabaseError>>) -> Self {
        Self { target: Target::Channel(sender) }
    }

    fn collector() -> Self {
        Self { target: Target::Collect(Vec::new()) }
    }

    /// A sink nobody reads, so rows are not converted.
    pub(crate) fn detached() -> Self {
        Self { target: Target::Detached }
    }

    /// Whether anyone still reads the events. Rows need not be converted once this is false.
    pub(crate) fn is_listening(&self) -> bool {
        !matches!(self.target, Target::Detached)
    }

    pub(crate) async fn send(&mut self, event: QueryEvent) {
        let delivered = match &mut self.target {
            Target::Channel(sender) => sender.send(Ok(event)).await.is_ok(),
            Target::Collect(events) => {
                events.push(event);
                true
            }
            Target::Detached => true,
        };
        if !delivered {
            self.target = Target::Detached;
        }
    }

    /// Sends a batch of rows unless it is empty, leaving `rows` empty.
    pub(crate) async fn send_rows(&mut self, rows: &mut Vec<Vec<juiz_core::CellValue>>) {
        if rows.is_empty() {
            return;
        }
        let batch = std::mem::replace(rows, Vec::with_capacity(ROW_BATCH));
        self.send(QueryEvent::Rows(batch)).await;
    }

    async fn fail(&mut self, error: DatabaseError) {
        if let Target::Channel(sender) = &self.target {
            let _ = sender.send(Err(error)).await;
        }
    }

    fn reject(self, error: DatabaseError) {
        if let Target::Channel(sender) = self.target {
            let _ = sender.try_send(Err(error));
        }
    }

    fn into_results(self) -> Vec<QueryResult> {
        match self.target {
            Target::Collect(events) => QueryResult::collect(events),
            _ => Vec::new(),
        }
    }
}

/// Starts the task that owns `session` and runs submitted jobs in order until it is closed or every sender is gone.
pub(crate) fn spawn<S: Session>(session: S, kind: DatabaseKind) -> mpsc::UnboundedSender<Job> {
    let (sender, receiver) = mpsc::unbounded_channel();
    tokio::spawn(work(session, kind, receiver));
    sender
}

async fn work<S: Session>(mut session: S, kind: DatabaseKind, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(job) = jobs.recv().await {
        match job {
            Job::Run { sql, row_limit, mut sink } => {
                if let Err(error) = session.run(&sql, row_limit, &mut sink).await {
                    sink.fail(error).await;
                }
            }
            Job::Apply { statements, reply } => {
                let _ = reply.send(apply(&mut session, kind, &statements).await);
            }
            Job::RunDiscarding { sql, reply } => {
                let _ = reply.send(session.run_discarding(sql).await);
            }
            Job::RunBatchDiscarding { sql, reply } => {
                let _ = reply.send(session.run_batch_discarding(sql).await);
            }
            Job::CopyOut { sql, sink } => {
                if let Err(error) = session.copy_out(&sql, &sink).await {
                    let _ = sink.send(Err(error)).await;
                }
            }
            Job::CopyIn { sql, mut data, reply } => {
                let _ = reply.send(session.copy_in(&sql, &mut data).await);
            }
            Job::Close { reply } => {
                jobs.close();
                let _ = reply.send(session.close().await);
                while let Ok(job) = jobs.try_recv() {
                    job.reject();
                }
                return;
            }
        }
    }
    let _ = session.close().await;
}

async fn collect<S: Session>(session: &mut S, sql: &str) -> Result<Vec<QueryResult>, DatabaseError> {
    let mut sink = EventSink::collector();
    session.run(sql, None, &mut sink).await?;
    Ok(sink.into_results())
}

async fn apply<S: Session>(session: &mut S, kind: DatabaseKind, statements: &[CheckedStatement]) -> Result<(), ApplyError> {
    if statements.is_empty() {
        return Ok(());
    }
    let begin = match kind {
        DatabaseKind::MySql => "START TRANSACTION",
        DatabaseKind::PostgreSql => "BEGIN",
    };
    collect(session, begin).await.map_err(|error| ApplyError::Failed { index: None, error })?;
    let outcome = write_and_commit(session, statements).await;
    if outcome.is_err() {
        let _ = collect(session, "ROLLBACK").await;
    }
    outcome
}

async fn write_and_commit<S: Session>(session: &mut S, statements: &[CheckedStatement]) -> Result<(), ApplyError> {
    for (index, statement) in statements.iter().enumerate() {
        let results = collect(session, &statement.sql).await.map_err(|error| ApplyError::Failed { index: Some(index), error })?;
        if statement.expects_single_row {
            let affected_rows = results.last().and_then(|result| result.summary.affected_rows);
            if affected_rows != Some(1) {
                return Err(ApplyError::Conflict { index, affected_rows });
            }
        }
    }
    collect(session, "COMMIT").await.map_err(|error| ApplyError::Failed { index: None, error })?;
    Ok(())
}
