//! Ports of `ChangeIntegrationTests`, with the statements a change set would generate written out, since the
//! change set itself lives in `juiz-core`.

mod common;

use juiz_core::{ConnectionConfiguration, ErrorKind};
use juiz_db::{ApplyError, CheckedStatement, Connection};
use common::Target;

/// A fresh table holding rows 1–3 for one test.
struct Scratch {
    connection: Connection,
    /// The table's qualified, quoted name.
    name: String,
    target: &'static str,
    configuration: ConnectionConfiguration,
}

impl Scratch {
    async fn rows(&self) -> Vec<Vec<Option<String>>> {
        self.connection
            .query_rows(&format!("SELECT id, label, note FROM {} ORDER BY id", self.name))
            .await
            .unwrap()
            .iter()
            .map(|row| row.iter().map(|cell| cell.text()).collect())
            .collect()
    }

    async fn labels(&self) -> Vec<Option<String>> {
        self.rows().await.into_iter().map(|row| row[1].clone()).collect()
    }
}

/// Runs `body` against a scratch table and drops the table afterwards, even when `body` panics.
async fn with_scratch_table<F, Fut>(target: &Target, body: F)
where
    F: FnOnce(Scratch) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let connection = target.connect().await;
    let name = connection.dialect().qualified_name(&target.table(&common::unique_name("changes")));
    connection
        .execute(&format!("CREATE TABLE {name} (id integer PRIMARY KEY, label varchar(50) NOT NULL, note varchar(50) DEFAULT 'n/a')"))
        .await
        .unwrap();
    connection
        .execute(&format!("INSERT INTO {name} (id, label, note) VALUES (1, 'one', NULL), (2, 'two', NULL), (3, 'three', NULL)"))
        .await
        .unwrap();
    let scratch = Scratch { connection: connection.clone(), name: name.clone(), target: target.name, configuration: target.configuration.clone() };
    let outcome = tokio::spawn(body(scratch)).await;
    connection.execute(&format!("DROP TABLE {name}")).await.unwrap();
    connection.close().await.unwrap();
    if let Err(failure) = outcome {
        std::panic::resume_unwind(failure.into_panic());
    }
}

fn checked(sql: String, expects_single_row: bool) -> CheckedStatement {
    CheckedStatement { sql, expects_single_row }
}

fn labels(values: &[&str]) -> Vec<Option<String>> {
    values.iter().map(|value| Some(value.to_string())).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_updates_inserts_and_deletes_together() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        with_scratch_table(&target, |scratch| async move {
            let name = &scratch.name;
            let note = scratch.connection.dialect().string_literal(r"it's \ fine");
            let statements = vec![
                checked(format!("DELETE FROM {name} WHERE id = '3'"), true),
                checked(format!("UPDATE {name} SET label = 'uno' WHERE id = '1'"), true),
                checked(format!("UPDATE {name} SET note = {note} WHERE id = '2'"), true),
                checked(format!("INSERT INTO {name} (id, label) VALUES ('4', 'four')"), false),
            ];

            scratch.connection.apply_checked(&statements).await.unwrap();

            let expected: Vec<Vec<Option<String>>> = vec![
                vec![Some("1".into()), Some("uno".into()), None],
                vec![Some("2".into()), Some("two".into()), Some(r"it's \ fine".into())],
                vec![Some("4".into()), Some("four".into()), Some("n/a".into())],
            ];
            assert_eq!(scratch.rows().await, expected, "{}", scratch.target);
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rolls_back_everything_when_a_statement_fails() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        with_scratch_table(&target, |scratch| async move {
            let name = &scratch.name;
            let statements = vec![
                format!("UPDATE {name} SET label = 'uno' WHERE id = '1'"),
                format!("INSERT INTO {name} (id, label) VALUES ('2', 'duplicate key')"),
            ];

            let error = scratch.connection.apply(&statements).await.unwrap_err();

            assert_eq!(error.kind, ErrorKind::Server, "{}", scratch.target);
            assert_eq!(scratch.labels().await, labels(&["one", "two", "three"]), "{}", scratch.target);
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detects_rows_deleted_by_someone_else() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        with_scratch_table(&target, |scratch| async move {
            let name = &scratch.name;
            let other = Connection::connect(&scratch.configuration).await.unwrap();
            other.execute(&format!("DELETE FROM {name} WHERE id = 2")).await.unwrap();
            other.close().await.unwrap();
            let statements = vec![
                checked(format!("UPDATE {name} SET label = 'uno' WHERE id = '1'"), true),
                checked(format!("UPDATE {name} SET label = 'dos' WHERE id = '2'"), true),
            ];

            let error = scratch.connection.apply_checked(&statements).await.unwrap_err();

            assert_eq!(error, ApplyError::Conflict { index: 1, affected_rows: Some(0) }, "{}", scratch.target);
            assert_eq!(scratch.labels().await, labels(&["one", "three"]), "{}", scratch.target);
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writing_the_same_value_is_not_a_conflict() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        with_scratch_table(&target, |scratch| async move {
            let statements = vec![checked(format!("UPDATE {} SET label = 'one' WHERE id = 1", scratch.name), true)];

            scratch.connection.apply_checked(&statements).await.unwrap();

            assert_eq!(scratch.labels().await.first().cloned().flatten().as_deref(), Some("one"), "{}", scratch.target);
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn applying_nothing_succeeds() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        connection.apply(&[]).await.unwrap();
        connection.close().await.unwrap();
    }
}
