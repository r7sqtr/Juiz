//! Port of `StructureIntegrationTests.appliesColumnAndIndexChanges`: the statements of
//! `juiz_core::schema_change::SchemaChange` run against every test database.

mod common;

use juiz_core::schema_change::{ColumnDraft, SchemaChange, TableChange};
use juiz_core::{ColumnDefinition, TableReference};
use juiz_db::Connection;
use common::Target;

async fn apply(connection: &Connection, table: &TableReference, change: SchemaChange) {
    for sql in change.statements(table, &connection.dialect()) {
        connection.execute(&sql).await.unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

async fn column_names(connection: &Connection, table: &TableReference) -> Vec<String> {
    connection.columns(table).await.unwrap().into_iter().map(|column| column.name).collect()
}

async fn column(connection: &Connection, table: &TableReference, name: &str) -> ColumnDefinition {
    connection.columns(table).await.unwrap().into_iter().find(|column| column.name == name).unwrap_or_else(|| panic!("no column {name}"))
}

async fn change_columns_and_indexes(target_name: &'static str, connection: Connection, table: TableReference) {
    apply(&connection, &table, SchemaChange::AddColumn(ColumnDraft::new("score", "INT", false, Some("0".into()), Some("points".into())))).await;
    let added = column(&connection, &table, "score").await;
    assert!(!added.is_nullable, "{target_name}");
    assert_eq!(added.comment.as_deref(), Some("points"), "{target_name}");

    let label = column(&connection, &table, "label").await;
    let draft = ColumnDraft::new("title", "VARCHAR(40)", true, Some("'none'".into()), None);
    apply(&connection, &table, SchemaChange::ModifyColumn { original: label, draft }).await;
    assert_eq!(column_names(&connection, &table).await, ["id", "title", "score"], "{target_name}");

    let index = SchemaChange::AddIndex { name: "structure_scratch_title".into(), columns: vec!["title".into(), "score".into()], is_unique: false };
    apply(&connection, &table, index).await;
    let indexes = connection.indexes(&table).await.unwrap();
    assert!(
        indexes.iter().any(|index| index.name == "structure_scratch_title" && index.columns == ["title", "score"]),
        "{target_name}: {indexes:?}"
    );
    apply(&connection, &table, SchemaChange::DropIndex("structure_scratch_title".into())).await;
    apply(&connection, &table, SchemaChange::DropColumn("score".into())).await;
    assert_eq!(connection.indexes(&table).await.unwrap().len(), 1, "{target_name}");
    assert_eq!(column_names(&connection, &table).await, ["id", "title"], "{target_name}");
}

async fn run_on(target: &Target) {
    let connection = target.connect().await;
    let table = target.table("structure_scratch");
    let name = connection.dialect().qualified_name(&table);
    connection.execute(&format!("DROP TABLE IF EXISTS {name}")).await.unwrap();
    connection.execute(&format!("CREATE TABLE {name} (id INT PRIMARY KEY, label VARCHAR(20))")).await.unwrap();

    let outcome = tokio::spawn(change_columns_and_indexes(target.name, connection.clone(), table)).await;

    connection.execute(&format!("DROP TABLE IF EXISTS {name}")).await.unwrap();
    connection.close().await.unwrap();
    if let Err(failure) = outcome {
        std::panic::resume_unwind(failure.into_panic());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn applies_column_and_index_changes() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        run_on(&target).await;
    }
}

async fn table_names(connection: &Connection, schema: &str) -> Vec<String> {
    connection.objects(schema).await.unwrap().into_iter().map(|object| object.name).collect()
}

async fn rename_and_drop(target: &Target) {
    let connection = target.connect().await;
    let table = target.table("table_change_scratch");
    let renamed = target.table("table_change_renamed");
    for reference in [&table, &renamed] {
        connection.execute(&format!("DROP TABLE IF EXISTS {}", connection.dialect().qualified_name(reference))).await.unwrap();
    }
    connection.execute(&format!("CREATE TABLE {} (id INT PRIMARY KEY, label VARCHAR(20))", connection.dialect().qualified_name(&table))).await.unwrap();

    connection.apply(&TableChange::Rename(renamed.name.clone()).statements(&table, &connection.dialect())).await.unwrap_or_else(|error| panic!("{}: {error}", target.name));
    let names = table_names(&connection, target.schema).await;
    assert!(names.contains(&renamed.name) && !names.contains(&table.name), "{}: {names:?}", target.name);
    assert_eq!(column_names(&connection, &renamed).await, ["id", "label"], "{}", target.name);

    connection.apply(&TableChange::Drop.statements(&renamed, &connection.dialect())).await.unwrap_or_else(|error| panic!("{}: {error}", target.name));
    let names = table_names(&connection, target.schema).await;
    assert!(!names.contains(&renamed.name) && !names.contains(&table.name), "{}: {names:?}", target.name);
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn renames_and_drops_tables() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        rename_and_drop(&target).await;
    }
}
