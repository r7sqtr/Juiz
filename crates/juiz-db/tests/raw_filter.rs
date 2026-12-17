//! Typed WHERE clauses against the docker test databases: what runs, what is refused before it reaches the server,
//! and what the server itself refuses. They run only with `JUIZ_ITEST=1`.

mod common;

use juiz_core::{RowFilter, TablePageRequest, TableReference};
use juiz_db::Connection;

async fn ids(connection: &Connection, table: &TableReference, clause: &str) -> Vec<String> {
    let request = TablePageRequest { filter: RowFilter::RawWhere(clause.into()), ..TablePageRequest::new(table.clone()) };
    let page = connection.fetch_page(&request).await.unwrap_or_else(|error| panic!("{clause}: {error}"));
    assert_eq!(connection.count_rows(table, &request.filter).await.unwrap(), page.rows.len() as i64, "{clause}");
    page.rows.iter().map(|row| row[0].text().unwrap()).collect()
}

async fn check_filters(name: &str, connection: &Connection, table: &TableReference) {
    let backslash = connection.dialect().string_literal(r"b\c");
    assert_eq!(ids(connection, table, "note = 'it''s; (fine'").await, ["1"], "{name}");
    assert_eq!(ids(connection, table, &format!("note = {backslash}")).await, ["2"], "{name}");
    assert_eq!(ids(connection, table, "id IN (1, 2) /* both */ AND (id > 1 OR id < 1)").await, ["2"], "{name}");

    for clause in ["1 = 1); SELECT (1", "1 = 1) OR (1 = 1", "id = 1 -- x", "note = 'x", "id = 1 /*"] {
        let filter = RowFilter::RawWhere(clause.into());
        assert!(connection.count_rows(table, &filter).await.is_err(), "{name}: {clause}");
    }
    if connection.kind() == juiz_core::DatabaseKind::MySql {
        let filter = RowFilter::RawWhere("1 = 1".into());
        for sql in ["SELECT 1; SELECT 2", r"SELECT '\\'; SELECT 2"] {
            let error = connection.check_filtered_sql(sql, &filter).await.unwrap_err();
            assert_eq!(error.code.as_deref(), Some("1064"), "{name}: {sql}: {error}");
        }
        connection.check_filtered_sql("SELECT 1", &filter).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn typed_filters_stay_in_their_statement() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let table = target.table(&common::unique_name("itest_filter"));
        let name = connection.dialect().qualified_name(&table);
        let backslash = connection.dialect().string_literal(r"b\c");
        connection.execute(&format!("CREATE TABLE {name} (id INT PRIMARY KEY, note VARCHAR(40))")).await.unwrap();
        connection.execute(&format!("INSERT INTO {name} VALUES (1, 'it''s; (fine'), (2, {backslash})")).await.unwrap();

        let checked = connection.clone();
        let (target_name, checked_table) = (target.name, table.clone());
        let outcome = tokio::spawn(async move { check_filters(target_name, &checked, &checked_table).await }).await;

        connection.execute(&format!("DROP TABLE {name}")).await.unwrap();
        connection.close().await.unwrap();
        if let Err(failure) = outcome {
            std::panic::resume_unwind(failure.into_panic());
        }
    }
}
