//! Ports of `MySQLIntegrationTests`, run against MySQL 8.4 and MariaDB 11.4.

mod common;

use std::time::{Duration, Instant};

use juiz_core::{CellValue, ConnectionConfiguration, DatabaseKind, ErrorKind, QueryEvent, TlsMode};
use juiz_db::{Bytes, Connection};
use common::text;

fn servers() -> Vec<(&'static str, ConnectionConfiguration, bool)> {
    vec![("MySQL 8.4", common::mysql(), false), ("MariaDB 11.4", common::mariadb(), true)]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_server_version() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, is_mariadb) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        assert_eq!(connection.server_version().contains("MariaDB"), is_mariadb, "{name}");
        assert_eq!(connection.is_mariadb(), is_mariadb, "{name}");
        assert_eq!(connection.kind(), DatabaseKind::MySql);
        assert!(connection.dialect().backslash_escapes, "{name}");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renders_values_as_server_text() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let result = connection.execute("SELECT * FROM type_samples ORDER BY id").await.unwrap().remove(0);
        let index = |column: &str| result.columns.iter().position(|candidate| candidate.name == column).unwrap();
        let value = |row: usize, column: &str| result.rows[row][index(column)].clone();

        assert_eq!(result.rows.len(), 3, "{name}");
        assert_eq!(value(0, "c_tinyint"), text("-128"), "{name}");
        assert_eq!(value(0, "c_bigint_unsigned"), text("18446744073709551615"), "{name}");
        assert_eq!(value(0, "c_decimal"), text("12345678901234.123456"), "{name}");
        assert_eq!(value(0, "c_double"), text("1.5"), "{name}");
        assert_eq!(value(0, "c_bit"), CellValue::Binary(vec![0xA5]), "{name}");
        assert_eq!(value(0, "c_text"), text("日本語テキスト🦌"), "{name}");
        assert_eq!(value(0, "c_blob"), CellValue::Binary(vec![0x00, 0xFF, 0x10]), "{name}");
        assert_eq!(value(0, "c_date"), text("2026-11-17"), "{name}");
        assert_eq!(value(0, "c_datetime"), text("2026-11-17 12:34:56.789012"), "{name}");
        assert_eq!(value(0, "c_time"), text("-12:34:56"), "{name}");
        assert_eq!(value(0, "c_year"), text("2026"), "{name}");
        assert_eq!(value(0, "c_enum"), text("b"), "{name}");
        assert_eq!(value(0, "c_set"), text("x,y"), "{name}");
        assert_eq!(value(0, "c_json"), text(r#"{"key": [1, 2, 3]}"#), "{name}");
        assert_eq!(value(1, "c_varchar"), CellValue::Null, "{name}");
        assert_eq!(value(2, "c_date"), text("0000-00-00"), "{name}");
        assert_eq!(value(2, "c_datetime"), text("0000-00-00 00:00:00.000000"), "{name}");

        let type_of = |column: &str| result.columns[index(column)].type_name.clone();
        assert_eq!(type_of("c_bigint_unsigned"), "BIGINT UNSIGNED", "{name}");
        assert_eq!(type_of("c_varchar"), "VARCHAR", "{name}");
        assert_eq!(type_of("c_text"), "TEXT", "{name}");
        assert_eq!(type_of("c_blob"), "BLOB", "{name}");

        let source = result.columns[index("c_text")].source.clone().unwrap();
        assert_eq!((source.schema.as_deref(), source.table.as_str(), source.column.as_str()), (Some("juiz_test"), "type_samples", "c_text"));
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reports_affected_rows() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        connection.execute("CREATE TEMPORARY TABLE scratch (id INT)").await.unwrap();
        let inserted = connection.execute("INSERT INTO scratch VALUES (1), (2), (3)").await.unwrap();
        let deleted = connection.execute("DELETE FROM scratch WHERE id > 1").await.unwrap();
        let unchanged = connection.execute("UPDATE scratch SET id = 1 WHERE id = 1").await.unwrap();

        assert_eq!(inserted[0].summary.affected_rows, Some(3), "{name}");
        assert_eq!(deleted[0].summary.affected_rows, Some(2), "{name}");
        assert_eq!(unchanged[0].summary.affected_rows, Some(1), "{name}: matched rows count as affected");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn returns_every_result_of_stored_procedure() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let results = connection.execute("CALL two_results()").await.unwrap();

        assert_eq!(results.iter().filter(|result| result.has_result_set()).count(), 2, "{name}");
        assert_eq!(results[0].rows, vec![vec![text("1")]], "{name}");
        assert_eq!(results[1].rows, vec![vec![text("two"), text("2")]], "{name}");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maps_server_errors_and_stays_usable() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let error = connection.execute("SELEC 1").await.unwrap_err();

        assert_eq!(error.kind, ErrorKind::Server, "{name}");
        assert_eq!(error.code.as_deref(), Some("1064"), "{name}");
        assert_eq!(common::rows(&connection, "SELECT 1").await, vec![vec![text("1")]], "{name}");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancels_running_statement() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let started = Instant::now();
        let running = tokio::spawn({
            let connection = connection.clone();
            async move { connection.execute("SELECT SLEEP(30)").await }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        connection.cancel_current_query().await.unwrap();

        let outcome = running.await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(10), "{name}");
        match outcome {
            Ok(results) => assert_eq!(results[0].rows, vec![vec![text("1")]], "{name}"),
            Err(error) => assert_eq!(error.kind, ErrorKind::Cancelled, "{name}"),
        }
        assert_eq!(common::rows(&connection, "SELECT 2").await, vec![vec![text("2")]], "{name}");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_scan_reports_cancelled() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let running = tokio::spawn({
            let connection = connection.clone();
            async move {
                connection
                    .execute(
                        "SELECT SUM(a.n + b.n + c.n + d.n + e.n + f.n + g.n + h.n + i.n)
                         FROM digits a, digits b, digits c, digits d, digits e, digits f, digits g, digits h, digits i",
                    )
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        connection.cancel_current_query().await.unwrap();

        let error = running.await.unwrap().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled, "{name}");
        assert_eq!(error.code.as_deref(), Some("1317"), "{name}");
        connection.close().await.unwrap();
    }
}

/// The bytes the server has received on `connection`'s session, counting four bytes of header per packet.
async fn bytes_received(connection: &Connection) -> u64 {
    common::rows(connection, "SHOW SESSION STATUS LIKE 'Bytes_received'").await[0][1].text().unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_batches_of_statements_and_counts_their_results() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let batch = |sql: &'static str| connection.execute_batch_raw(Bytes::from_static(sql.as_bytes()));
        connection.execute("CREATE TEMPORARY TABLE scratch (id INT PRIMARY KEY)").await.unwrap();

        let sql = "INSERT INTO scratch VALUES (1);INSERT INTO scratch VALUES (2);SELECT * FROM scratch;CALL two_results()";
        let (before, reading) = (bytes_received(&connection).await, bytes_received(&connection).await);
        let ran = batch(sql).await;
        let received = bytes_received(&connection).await - reading;
        assert_eq!(ran, Ok(6), "{name}: three statements and the procedure's two result sets and its status");
        assert_eq!(received - (reading - before), sql.len() as u64 + 5, "{name}: the batch was not sent as one packet");

        let error = batch("INSERT INTO scratch VALUES (3);INSERT INTO scratch VALUES (3);INSERT INTO scratch VALUES (4)").await.unwrap_err();
        assert_eq!((error.completed, error.error.code.as_deref()), (1, Some("1062")), "{name}: {error}");
        let first = batch("SELEC 1;INSERT INTO scratch VALUES (5)").await.unwrap_err();
        assert_eq!((first.completed, first.error.code.as_deref()), (0, Some("1064")), "{name}: {first}");
        let ids = common::rows(&connection, "SELECT id FROM scratch ORDER BY id").await;
        assert_eq!(ids, vec![vec![text("1")], vec![text("2")], vec![text("3")]], "{name}: the statements after a failure ran");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_large_results_in_batches() {
    if !common::enabled() {
        return;
    }
    let sql = "SELECT a.n + b.n * 10 + c.n * 100 + d.n * 1000 + e.n * 10000 AS n FROM digits a, digits b, digits c, digits d, digits e";
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let started = Instant::now();
        let mut receiver = connection.stream(sql, None);
        let (mut row_count, mut batch_count) = (0, 0);
        while let Some(event) = receiver.recv().await {
            if let QueryEvent::Rows(rows) = event.unwrap() {
                row_count += rows.len();
                batch_count += 1;
            }
        }

        assert_eq!(row_count, 100_000, "{name}");
        assert!(batch_count > 1, "{name}");
        println!("[juiz-db] {name}: streamed 100000 rows in {batch_count} batches, {:?}", started.elapsed());
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn converts_at_most_one_row_past_the_limit() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let mut receiver = connection.stream("SELECT a.n FROM digits a, digits b, digits c", Some(10));
        let mut events = Vec::new();
        while let Some(event) = receiver.recv().await {
            events.push(event.unwrap());
        }
        let results = juiz_core::QueryResult::collect(events);

        assert_eq!(results.len(), 1, "{name}");
        assert_eq!(results[0].rows.len(), 11, "{name}");
        assert_eq!(common::rows(&connection, "SELECT 4").await, vec![vec![text("4")]], "{name}");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abandoned_stream_leaves_connection_usable() {
    if !common::enabled() {
        return;
    }
    for (name, configuration, _) in servers() {
        let connection = Connection::connect(&configuration).await.unwrap();
        let mut receiver = connection.stream("SELECT a.n FROM digits a, digits b, digits c, digits d, digits e", None);
        while let Some(event) = receiver.recv().await {
            if matches!(event.unwrap(), QueryEvent::Rows(_)) {
                break;
            }
        }
        drop(receiver);

        assert_eq!(common::rows(&connection, "SELECT 3").await, vec![vec![text("3")]], "{name}");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_over_tls() {
    if !common::enabled() {
        return;
    }
    for (name, mut configuration, _) in servers() {
        configuration.tls_mode = TlsMode::Required;
        let connection = Connection::connect(&configuration).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        let rows = common::rows(&connection, "SHOW SESSION STATUS LIKE 'Ssl_cipher'").await;

        assert!(rows.first().and_then(|row| row.last()).is_some_and(|cipher| *cipher != text("")), "{name}");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejects_wrong_password() {
    if !common::enabled() {
        return;
    }
    let mut configuration = common::mysql();
    configuration.password = Some("definitely-wrong".into());

    let error = Connection::connect(&configuration).await.unwrap_err();
    assert_eq!(error.code.as_deref(), Some("1045"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fails_fast_on_closed_port() {
    if !common::enabled() {
        return;
    }
    let configuration = common::configuration(DatabaseKind::MySql, 1);
    let started = Instant::now();

    let error = Connection::connect(&configuration).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(6));
    assert!(matches!(error.kind, ErrorKind::ConnectionFailed | ErrorKind::TimedOut));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn statements_after_close_fail() {
    if !common::enabled() {
        return;
    }
    let connection = Connection::connect(&common::mysql()).await.unwrap();
    connection.close().await.unwrap();

    let error = connection.execute("SELECT 1").await.unwrap_err();
    assert_eq!(error.kind, ErrorKind::ConnectionFailed);
}
