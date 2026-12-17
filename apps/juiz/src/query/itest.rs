//! Runs a script, plans result editing and commits an edit against the docker test databases. Runs only with
//! `JUIZ_ITEST=1`.

use std::collections::HashSet;
use std::time::Duration;

use juiz_core::change_set::{ChangeSet, EditedValue};
use juiz_core::{CellValue, ConnectionConfiguration, DatabaseKind, QueryResult, ResultColumn};
use juiz_db::{ApplyError, CheckedStatement, Connection};
use juiz_session::{QueryRunner, StatementResult};
use juiz_sql::splitter::split;
use tokio::sync::mpsc;

use super::logic::{apply_committed, history_entries, preferred_result};
use super::tab::{EditPlan, plan_result_editing};
use crate::table_editor::{GridCell, TableEditor, holds_binary};

fn password() -> String {
    let path = std::env::var("JUIZ_TEST_DB_PASSWORD_FILE").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../docker/secrets/test-db-password").to_string());
    std::fs::read_to_string(path).map(|contents| contents.trim().to_string()).unwrap_or_default()
}

fn configuration(kind: DatabaseKind, port: u16) -> ConnectionConfiguration {
    let mut configuration = ConnectionConfiguration::new(kind, "127.0.0.1", "juiz");
    configuration.port = port;
    configuration.password = Some(password());
    configuration.database = Some("juiz_test".into());
    configuration.connect_timeout = Duration::from_secs(5);
    configuration
}

async fn run(connection: &Connection, script: &str) -> Vec<StatementResult> {
    let statements = split(script, connection.kind(), connection.dialect().backslash_escapes);
    let runner = QueryRunner::new(connection.clone(), 1_000);
    let (sender, mut receiver) = mpsc::unbounded_channel();
    runner.run(statements, sender).await;
    let mut results = Vec::new();
    while let Some(result) = receiver.recv().await {
        results.push(result);
    }
    results
}

#[tokio::test]
async fn runs_a_script_then_edits_and_commits_its_result() {
    if std::env::var("JUIZ_ITEST").as_deref() != Ok("1") {
        return;
    }
    for (kind, port) in [(DatabaseKind::MySql, 33084), (DatabaseKind::MySql, 33114), (DatabaseKind::PostgreSql, 54318)] {
        let connection = Connection::connect(&configuration(kind, port)).await.unwrap_or_else(|error| panic!("port {port}: {error}"));
        let table = format!("query_itest_{}_{port}", std::process::id());
        let script = format!(
            "DROP TABLE IF EXISTS {table};\nCREATE TABLE {table} (id INT PRIMARY KEY, name VARCHAR(20));\nINSERT INTO {table} VALUES (1, 'Ann'), (2, 'Bob');\nSELECT id, name, id + 1 AS next FROM {table} ORDER BY id;"
        );
        let statements = split(&script, kind, connection.dialect().backslash_escapes);
        let results = run(&connection, &script).await;

        assert!(results.iter().all(|result| result.error.is_none()), "port {port}: {:?}", results.iter().find_map(|result| result.error.clone()));
        let selected = preferred_result(&results).and_then(|id| results.iter().find(|result| result.id == id)).unwrap_or_else(|| panic!("port {port}: no result"));
        assert!(selected.has_result_set(), "port {port}");
        assert_eq!(selected.rows.len(), 2, "port {port}");
        let entries = history_entries(&statements, &results, Some("juiz_test"), connection.kind());
        assert_eq!(entries.len(), 4, "port {port}");
        assert!(entries.iter().all(|entry| entry.succeeded), "port {port}");

        let plan = plan_result_editing(connection.clone(), selected.columns.clone()).await.unwrap_or_else(|error| panic!("port {port}: {error}"));
        let EditPlan::Editable { table: reference, column_names, read_only_names, table_columns } = plan else {
            panic!("port {port}: expected an editable result, got {plan:?}");
        };
        assert_eq!(reference.name, table, "port {port}");
        assert_eq!(&column_names[..2], &["id".to_string(), "name".to_string()], "port {port}");
        assert!(read_only_names.contains(&column_names[2]), "port {port}");

        let primary_key = table_columns.iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect();
        let names = table_columns.iter().map(|column| column.name.clone()).collect();
        let read_only: HashSet<String> = table_columns.iter().filter(|column| holds_binary(&column.type_name)).map(|column| column.name.clone()).chain(read_only_names).collect();
        let mut editor = TableEditor::default();
        editor.reset_for_result(ChangeSet::new(reference.clone(), primary_key, names), read_only);
        let columns: Vec<ResultColumn> = selected.columns.iter().zip(&column_names).map(|(column, name)| ResultColumn::new(name.clone(), column.type_name.clone())).collect();
        let page = QueryResult { columns, rows: selected.rows.clone(), summary: Default::default() };
        let snapshot = editor.snapshot(&page);
        assert!(!editor.can_edit(GridCell::new(0, 2), &snapshot), "port {port}: the expression column must stay read-only");
        editor.set_value(EditedValue::Text("Anna".into()), GridCell::new(0, 1), &snapshot, &page);
        let changes = editor.changes().cloned().unwrap_or_else(|| panic!("port {port}: no changes"));
        let checked: Vec<CheckedStatement> = changes
            .statements(&connection.dialect())
            .iter()
            .map(|statement| CheckedStatement { sql: statement.sql.clone(), expects_single_row: statement.expects_single_row() })
            .collect();
        connection.apply_checked(&checked).await.map_err(ApplyError::into_database_error).unwrap_or_else(|error| panic!("port {port}: {error}"));

        let committed = apply_committed(&selected.rows, &changes, &column_names);
        assert_eq!(committed[0][1], CellValue::Text("Anna".into()), "port {port}");
        let stored = connection.execute(&format!("SELECT name FROM {table} WHERE id = 1")).await.unwrap_or_else(|error| panic!("port {port}: {error}"));
        assert_eq!(stored.first().and_then(|result| result.rows.first()).and_then(|row| row.first()), Some(&CellValue::Text("Anna".into())), "port {port}");

        let _ = connection.execute(&format!("DROP TABLE {table}")).await;
        let _ = connection.close().await;
    }
}
