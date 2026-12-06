//! Ports of `PostgresIntegrationTests`, run against PostgreSQL 18.

mod common;

use std::time::{Duration, Instant};

use juiz_core::{CellValue, DatabaseKind, ErrorKind, QueryEvent, QueryResult, TlsMode};
use juiz_db::Connection;
use common::text;

async fn connect() -> Connection {
    Connection::connect(&common::postgres()).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_server_version() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;

    assert!(connection.server_version().starts_with("18"));
    assert_eq!(connection.kind(), DatabaseKind::PostgreSql);
    assert!(!connection.dialect().backslash_escapes);
    assert!(!connection.is_mariadb());
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renders_values_as_server_text() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    connection.execute("SET TIME ZONE 'UTC'").await.unwrap();
    let result = connection.execute("SELECT * FROM type_samples ORDER BY id").await.unwrap().remove(0);
    let index = |column: &str| result.columns.iter().position(|candidate| candidate.name == column).unwrap();
    let value = |row: usize, column: &str| result.rows[row][index(column)].clone();

    assert_eq!(result.rows.len(), 2);
    assert_eq!(value(0, "c_smallint"), text("-32768"));
    assert_eq!(value(0, "c_bigint"), text("9223372036854775807"));
    assert_eq!(value(0, "c_numeric"), text("12345678901234567890.0123456789"));
    assert_eq!(value(0, "c_double"), text("1.5"));
    assert_eq!(value(0, "c_bool"), text("t"));
    assert_eq!(value(0, "c_text"), text("日本語テキスト🦌"));
    assert_eq!(value(0, "c_bytea"), text(r"\x00ff10"));
    assert_eq!(value(0, "c_date"), text("2026-11-17"));
    assert_eq!(value(0, "c_timestamp"), text("2026-11-17 12:34:56.789012"));
    assert_eq!(value(0, "c_timestamptz"), text("2026-11-17 03:34:56+00"));
    assert_eq!(value(0, "c_interval"), text("1 year 2 mons 3 days 04:05:06"));
    assert_eq!(value(0, "c_uuid"), text("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"));
    assert_eq!(value(0, "c_jsonb"), text(r#"{"key": [1, 2, 3]}"#));
    assert_eq!(value(0, "c_int_array"), text("{1,2,3}"));
    assert_eq!(value(0, "c_text_array"), text(r#"{"a b",NULL,c}"#));
    assert_eq!(value(0, "c_inet"), text("192.168.0.1/24"));
    assert_eq!(value(0, "c_point"), text("(1.5,2)"));
    assert_eq!(value(0, "c_tsrange"), text(r#"["2026-01-01 00:00:00","2026-12-31 23:59:00")"#));
    assert_eq!(value(0, "c_mood"), text("happy"));
    assert_eq!(value(1, "c_text"), CellValue::Null);

    let column = |name: &str| result.columns[index(name)].clone();
    assert_eq!(column("c_bigint").type_name, "BIGINT");
    assert_eq!(column("c_text").type_name, "TEXT");
    assert_eq!(column("c_bigint").type_oid, Some(20));
    assert!(column("c_bigint").source_table_oid.is_some());
    assert_eq!(column("c_bigint").source_column_number, Some(3));

    let mood = column("c_mood");
    assert_eq!(mood.type_name, format!("OID {}", mood.type_oid.unwrap()));
    let names = connection.type_names(&[mood.type_oid.unwrap()]).await.unwrap();
    assert_eq!(names.get(&mood.type_oid.unwrap()).map(String::as_str), Some("mood"));
    println!(
        "[juiz-db] postgres column types: {}",
        result.columns.iter().map(|column| format!("{}={}", column.name, column.type_name)).collect::<Vec<_>>().join(", ")
    );
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn returns_columns_for_empty_result() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    let result = connection.execute("SELECT id, label FROM edit_samples WHERE false").await.unwrap().remove(0);

    assert_eq!(result.columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["id", "label"]);
    assert!(result.rows.is_empty());
    assert_eq!(result.summary.command_tag.as_deref(), Some("SELECT 0"));
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_affected_rows() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    let created = connection.execute("CREATE TEMPORARY TABLE scratch (id integer)").await.unwrap();
    let inserted = connection.execute("INSERT INTO scratch VALUES (1), (2), (3)").await.unwrap();
    let deleted = connection.execute("DELETE FROM scratch WHERE id > 1").await.unwrap();

    assert_eq!(created[0].summary.command_tag.as_deref(), Some("CREATE TABLE"));
    assert_eq!(created[0].summary.affected_rows, None);
    assert_eq!(inserted[0].summary.affected_rows, Some(3));
    assert_eq!(inserted[0].summary.command_tag.as_deref(), Some("INSERT 0 3"));
    assert_eq!(deleted[0].summary.affected_rows, Some(2));
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maps_server_errors_and_stays_usable() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    let error = connection.execute("SELEC 1").await.unwrap_err();

    assert_eq!(error.kind, ErrorKind::Server);
    assert_eq!(error.code.as_deref(), Some("42601"));
    assert_eq!(error.position, Some(1));
    assert_eq!(common::rows(&connection, "SELECT 1").await, vec![vec![text("1")]]);
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancels_running_statement() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    let started = Instant::now();
    let running = tokio::spawn({
        let connection = connection.clone();
        async move { connection.execute("SELECT pg_sleep(30)").await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    connection.cancel_current_query().await.unwrap();

    let outcome = running.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    let error = outcome.expect_err("pg_sleep finished instead of being cancelled");
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(common::rows(&connection, "SELECT 2").await, vec![vec![text("2")]]);
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_large_results_in_batches() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    let started = Instant::now();
    let mut receiver = connection.stream("SELECT g FROM generate_series(1, 1000000) AS g", None);
    let (mut row_count, mut batch_count) = (0, 0);
    while let Some(event) = receiver.recv().await {
        if let QueryEvent::Rows(rows) = event.unwrap() {
            row_count += rows.len();
            batch_count += 1;
        }
    }

    assert_eq!(row_count, 1_000_000);
    assert!(batch_count > 1);
    println!("[juiz-db] postgres: streamed 1000000 rows in {batch_count} batches, {:?}", started.elapsed());
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn converts_at_most_one_row_past_the_limit() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    let mut receiver = connection.stream("SELECT g FROM generate_series(1, 100000) AS g", Some(10));
    let mut events = Vec::new();
    while let Some(event) = receiver.recv().await {
        events.push(event.unwrap());
    }
    let results = QueryResult::collect(events);

    assert_eq!(results[0].rows.len(), 11);
    assert_eq!(results[0].rows.last(), Some(&vec![text("11")]));
    assert_eq!(results[0].summary.command_tag.as_deref(), Some("SELECT 100000"));
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abandoned_stream_leaves_connection_usable() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    let mut receiver = connection.stream("SELECT g FROM generate_series(1, 1000000) AS g", None);
    while let Some(event) = receiver.recv().await {
        if matches!(event.unwrap(), QueryEvent::Rows(_)) {
            break;
        }
    }
    drop(receiver);

    assert_eq!(common::rows(&connection, "SELECT 3").await, vec![vec![text("3")]]);
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_plain_connection_when_tls_is_required() {
    if !common::enabled() {
        return;
    }
    let mut configuration = common::postgres();
    configuration.tls_mode = TlsMode::Required;

    let error = Connection::connect(&configuration).await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::InsecureConnection);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_wrong_password() {
    if !common::enabled() {
        return;
    }
    let mut configuration = common::postgres();
    configuration.password = Some("definitely-wrong".into());

    let error = Connection::connect(&configuration).await.unwrap_err();
    assert_eq!(error.code.as_deref(), Some("28P01"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_copy_from_stdin_and_stays_usable() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    connection.execute("CREATE TEMPORARY TABLE copy_target (id integer)").await.unwrap();

    let error = connection.execute("COPY copy_target FROM STDIN").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::Server);
    assert_eq!(common::rows(&connection, "SELECT 5").await, vec![vec![text("5")]]);
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_statements_it_cannot_encode_and_stays_usable() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;

    let error = connection.execute("SELECT '\0'").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::ProtocolViolation);
    assert_eq!(common::rows(&connection, "SELECT 6").await, vec![vec![text("6")]]);
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn copies_rows_out_and_in() {
    if !common::enabled() {
        return;
    }
    let connection = connect().await;
    connection.execute("CREATE TEMPORARY TABLE copy_source (id integer, note text)").await.unwrap();
    connection
        .execute("INSERT INTO copy_source SELECT n, CASE WHEN n % 7 = 0 THEN NULL ELSE E'tab\\there\\nline ' || n END FROM generate_series(1, 20000) AS n")
        .await
        .unwrap();
    connection.execute("CREATE TEMPORARY TABLE copy_target (id integer, note text)").await.unwrap();

    let mut chunks = connection.copy_out("COPY copy_source (id, note) TO STDOUT");
    let mut copied = Vec::new();
    let mut chunk_count = 0;
    while let Some(chunk) = chunks.recv().await {
        copied.extend_from_slice(&chunk.unwrap());
        chunk_count += 1;
    }
    assert_eq!(copied.iter().filter(|&&byte| byte == b'\n').count(), 20_000);
    assert!(chunk_count > 1, "the rows came in one chunk");
    assert!(copied.starts_with(b"1\ttab\\there\\nline 1\n"));

    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    let copying = connection.copy_in("COPY copy_target (id, note) FROM STDIN", receiver);
    for part in copied.chunks(10_000) {
        sender.send(Ok(juiz_db::Bytes::copy_from_slice(part))).await.unwrap();
    }
    drop(sender);
    assert_eq!(copying.await.unwrap(), 20_000);
    let difference = "SELECT count(*) FROM (SELECT * FROM copy_source EXCEPT ALL SELECT * FROM copy_target) AS missing";
    assert_eq!(common::rows(&connection, difference).await, vec![vec![text("0")]]);
    assert_eq!(common::rows(&connection, "SELECT count(*) FROM copy_target WHERE note IS NULL").await, vec![vec![text("2857")]]);

    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    let failing = connection.copy_in("COPY copy_target (id, note) FROM STDIN", receiver);
    sender.send(Ok(juiz_db::Bytes::from_static(b"not a number\tx\n"))).await.unwrap();
    drop(sender);
    let error = failing.await.unwrap_err();
    assert_eq!(error.code.as_deref(), Some("22P02"), "{error}");

    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    let aborted = connection.copy_in("COPY copy_target (id, note) FROM STDIN", receiver);
    sender.send(Ok(juiz_db::Bytes::from_static(b"1\tx\n"))).await.unwrap();
    sender.send(Err("stopped by the test".into())).await.unwrap();
    let error = aborted.await.unwrap_err();
    assert!(error.message.contains("stopped by the test"), "{error}");

    let error = connection.copy_in("SELECT 1", tokio::sync::mpsc::channel(1).1).await.unwrap_err();
    assert!(error.message.contains("COPY"), "{error}");
    let mut not_copy = connection.copy_out("SELECT 1");
    assert!(not_copy.recv().await.unwrap().is_err());
    assert_eq!(common::rows(&connection, "SELECT count(*) FROM copy_target").await, vec![vec![text("20000")]]);
    connection.close().await.unwrap();
}
