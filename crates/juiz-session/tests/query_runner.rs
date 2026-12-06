//! Ports of `QueryRunnerIntegrationTests`, run against every test database.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use juiz_core::{ErrorKind, QueryEvent};
use juiz_db::Connection;
use juiz_session::{QueryRunner, StatementResult};
use juiz_sql::splitter;
use common::text;
use tokio::sync::mpsc;

fn statements(script: &str, connection: &Connection) -> Vec<juiz_sql::SqlStatement> {
    splitter::split(script, connection.kind(), connection.dialect().backslash_escapes)
}

async fn collect(mut receiver: mpsc::UnboundedReceiver<StatementResult>) -> Vec<StatementResult> {
    let mut results = Vec::new();
    while let Some(result) = receiver.recv().await {
        results.push(result);
    }
    results
}

async fn run(script: &str, connection: &Connection, row_limit: usize) -> Vec<StatementResult> {
    let (sender, receiver) = mpsc::unbounded_channel();
    QueryRunner::new(connection.clone(), row_limit).run(statements(script, connection), sender).await;
    collect(receiver).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_statements_in_order() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for target in common::targets() {
        let connection = target.connect().await;

        let results = run(
            "CREATE TEMPORARY TABLE qr (id integer); INSERT INTO qr VALUES (1), (2); SELECT id FROM qr ORDER BY id",
            &connection,
            QueryRunner::DEFAULT_ROW_LIMIT,
        )
        .await;

        assert_eq!(results.len(), 3, "{}", target.name);
        assert_eq!(results.iter().map(|result| result.statement_index).collect::<Vec<_>>(), [0, 1, 2], "{}", target.name);
        assert_eq!(results[1].summary.as_ref().and_then(|summary| summary.affected_rows), Some(2), "{}", target.name);
        assert_eq!(results[2].rows, vec![vec![text("1")], vec![text("2")]], "{}", target.name);
        assert!(results.iter().all(|result| result.error.is_none()), "{}: {:?}", target.name, results.iter().map(|result| &result.error).collect::<Vec<_>>());
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_at_first_error() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for target in common::targets() {
        let connection = target.connect().await;

        let results = run("SELECT 1; SELEC 2; SELECT 3", &connection, QueryRunner::DEFAULT_ROW_LIMIT).await;

        assert_eq!(results.len(), 2, "{}", target.name);
        assert!(results[0].error.is_none(), "{}", target.name);
        assert_eq!(results[1].error.as_ref().map(|error| error.kind), Some(ErrorKind::Server), "{}", target.name);
        assert_eq!(results[1].statement.text, "SELEC 2", "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn truncates_large_results_and_keeps_connection_usable() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for target in common::targets() {
        let connection = target.connect().await;
        let script = if target.is_mysql() {
            "SELECT a.n FROM digits a, digits b, digits c, digits d, digits e"
        } else {
            "SELECT g FROM generate_series(1, 1000000) AS g"
        };

        let started = Instant::now();
        let results = run(script, &connection, 1_000).await;
        let duration = started.elapsed();

        assert_eq!(results.len(), 1, "{}", target.name);
        assert_eq!(results[0].rows.len(), 1_000, "{}", target.name);
        assert!(results[0].is_truncated, "{}", target.name);
        assert!(results[0].error.is_none(), "{}: {:?}", target.name, results[0].error);
        assert!(duration < Duration::from_secs(10), "{}: {duration:?}", target.name);
        assert_eq!(connection.query_rows("SELECT 7").await.unwrap(), vec![vec![text("7")]], "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_converts_only_one_row_past_the_limit() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for target in common::targets() {
        let connection = target.connect().await;
        let script =
            if target.is_mysql() { "SELECT a.n FROM digits a, digits b, digits c" } else { "SELECT g FROM generate_series(1, 1000) AS g" };
        let mut row_count = 0;
        let mut is_completed = false;

        let mut events = connection.stream(script, Some(10));
        while let Some(event) = events.recv().await {
            match event.unwrap_or_else(|error| panic!("{}: {error}", target.name)) {
                QueryEvent::Rows(batch) => row_count += batch.len(),
                QueryEvent::Completed(_) => is_completed = true,
                QueryEvent::Columns(_) => {}
            }
        }

        assert_eq!(row_count, 11, "{}", target.name);
        assert!(is_completed, "{}", target.name);
        assert_eq!(connection.query_rows("SELECT 7").await.unwrap(), vec![vec![text("7")]], "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_skips_remaining_statements() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for target in common::targets() {
        let connection = target.connect().await;
        let sleep = if target.is_mysql() { "SELECT SLEEP(30)" } else { "SELECT pg_sleep(30)" };
        let statements = statements(&format!("{sleep}; SELECT 2"), &connection);
        let runner = Arc::new(QueryRunner::new(connection.clone(), QueryRunner::DEFAULT_ROW_LIMIT));

        let (sender, receiver) = mpsc::unbounded_channel();
        let running = Arc::clone(&runner);
        let collecting = tokio::spawn(async move {
            let (_, results) = tokio::join!(running.run(statements, sender), collect(receiver));
            results
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        runner.cancel().await;
        let started = Instant::now();
        let results = collecting.await.unwrap();
        let duration = started.elapsed();

        assert!(duration < Duration::from_secs(10), "{}: {duration:?}", target.name);
        assert_eq!(results.len(), 1, "{}", target.name);
        assert_eq!(results[0].statement_index, 0, "{}", target.name);
        assert_eq!(connection.query_rows("SELECT 3").await.unwrap(), vec![vec![text("3")]], "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn names_postgresql_enum_columns() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let connection = common::targets().remove(2).connect().await;

    let results = run("SELECT c_mood FROM type_samples WHERE id = 1", &connection, QueryRunner::DEFAULT_ROW_LIMIT).await;

    assert_eq!(results.first().and_then(|result| result.columns.first()).map(|column| column.type_name.as_str()), Some("mood"));
    assert_eq!(results.first().map(|result| result.rows.clone()), Some(vec![vec![text("happy")]]));
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn returns_every_result_set_of_stored_procedure() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let connection = common::targets().remove(0).connect().await;

    let results = run("CALL two_results()", &connection, QueryRunner::DEFAULT_ROW_LIMIT).await;

    assert_eq!(results.iter().filter(|result| result.has_result_set()).count(), 2);
    assert!(results.iter().all(|result| result.statement_index == 0 && result.error.is_none()), "{results:?}");
    connection.close().await.unwrap();
}
