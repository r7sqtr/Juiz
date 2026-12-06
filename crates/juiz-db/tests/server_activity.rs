//! Port of `ServerActivityIntegrationTests`, run against every test database.

mod common;

use std::time::{Duration, Instant};

use juiz_core::DatabaseKind;
use juiz_core::server_activity::{self, ServerProcess};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lists_and_cancels_another_connections_query() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let kind = target.configuration.kind;
        let busy = target.connect().await;
        let watcher = target.connect().await;
        let busy_id = busy
            .query_rows(server_activity::own_id_sql(kind))
            .await
            .unwrap()
            .first()
            .and_then(|row| row.first())
            .and_then(|cell| cell.text())
            .and_then(|text| text.parse::<i64>().ok())
            .unwrap_or_else(|| panic!("{}: no connection id", target.name));
        let sleeper = busy.clone();
        let sleep = if kind == DatabaseKind::MySql { "SELECT SLEEP(20)" } else { "SELECT pg_sleep(20)" };
        let sleeping = tokio::spawn(async move { sleeper.execute(sleep).await });

        let mut found: Option<ServerProcess> = None;
        for _ in 0..50 {
            let rows = watcher.query_rows(server_activity::list_sql(kind)).await.unwrap();
            found = server_activity::processes(&rows).into_iter().find(|process| process.id == busy_id && !process.is_idle());
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let process = found.unwrap_or_else(|| panic!("{}: the busy connection was not listed as running", target.name));
        assert!(process.query.to_lowercase().contains("sleep"), "{}: {}", target.name, process.query);

        watcher.execute(&server_activity::cancel_sql(kind, busy_id)).await.unwrap();
        let started = Instant::now();
        let outcome = sleeping.await.unwrap();
        let duration = started.elapsed();
        assert!(duration < Duration::from_secs(10), "{}: {duration:?}", target.name);
        if kind == DatabaseKind::PostgreSql {
            assert!(outcome.is_err(), "{}: the cancelled query succeeded", target.name);
        }

        busy.close().await.unwrap();
        watcher.close().await.unwrap();
    }
}
