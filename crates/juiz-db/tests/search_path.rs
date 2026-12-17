//! The PostgreSQL catalog queries with a schema in front of `pg_catalog` that holds tables, functions, operators and
//! types of the same names. They run only with `JUIZ_ITEST=1`.

mod common;

use juiz_core::{SchemaObjectKind, TableReference};
use juiz_db::Connection;

async fn run(connection: &Connection, sql: &str) {
    connection.execute(sql).await.unwrap_or_else(|error| panic!("{sql}\n{error}"));
}

/// Everything the sidebar and the structure view read about the schema `itest_path`. The server writes the schema of a
/// type that the search path hides, so `pg_catalog.text` counts as `text`.
async fn described(connection: &Connection) -> String {
    let table = TableReference::new(Some("itest_path".into()), "child");
    let objects = connection.objects("itest_path").await.unwrap();
    let mut definitions = Vec::new();
    for object in objects.iter().filter(|object| object.kind != SchemaObjectKind::Table) {
        definitions.push(connection.definition(object).await.unwrap());
    }
    format!(
        "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{objects:?}\n{definitions:?}",
        connection.databases().await.unwrap(),
        connection.current_database().await.unwrap(),
        connection.schemas().await.unwrap(),
        connection.columns(&table).await.unwrap(),
        connection.column_names("itest_path").await.unwrap(),
        connection.indexes(&table).await.unwrap(),
        connection.foreign_keys(&table).await.unwrap(),
        connection.triggers(&table).await.unwrap(),
    )
    .replace("pg_catalog.text", "text")
}

async fn compare(connection: Connection) {
    let expected = described(&connection).await;
    assert!(expected.contains("child") && expected.contains("parent_id") && expected.contains("child_parent_fk"), "{expected}");
    let names = connection.type_names(&[23, 1043]).await.unwrap();
    assert_eq!(names.len(), 2);
    for sql in [
        "CREATE TABLE itest_shadow.pg_class AS SELECT * FROM pg_catalog.pg_class LIMIT 0",
        "CREATE TABLE itest_shadow.pg_namespace AS SELECT * FROM pg_catalog.pg_namespace LIMIT 0",
        "CREATE TABLE itest_shadow.pg_type (oid oid)",
        "CREATE DOMAIN itest_shadow.text AS pg_catalog.text CHECK (false)",
        "CREATE FUNCTION itest_shadow.format_type(oid, integer) RETURNS text LANGUAGE sql AS $$ SELECT 'shadowed'::pg_catalog.text $$",
        "CREATE FUNCTION itest_shadow.current_database() RETURNS name LANGUAGE sql AS $$ SELECT 'shadowed'::name $$",
        "CREATE FUNCTION itest_shadow.never(name, text) RETURNS boolean LANGUAGE sql AS $$ SELECT false $$",
        "CREATE OPERATOR itest_shadow.!~ (LEFTARG = name, RIGHTARG = text, FUNCTION = itest_shadow.never)",
        "SET search_path = itest_shadow, pg_catalog",
    ] {
        run(&connection, sql).await;
    }
    assert_eq!(described(&connection).await, expected);
    assert_eq!(connection.type_names(&[23, 1043]).await.unwrap(), names);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_queries_ignore_names_on_the_search_path() {
    if !common::enabled() {
        return;
    }
    let connection = Connection::connect(&common::postgres()).await.unwrap();
    for sql in [
        "DROP SCHEMA IF EXISTS itest_path, itest_shadow CASCADE",
        "CREATE SCHEMA itest_shadow",
        "CREATE SCHEMA itest_path",
        "CREATE TABLE itest_path.parent (a integer, b text, PRIMARY KEY (a, b))",
        "CREATE TABLE itest_path.child (id integer PRIMARY KEY, parent_id integer, parent_b text DEFAULT 'x', CONSTRAINT child_parent_fk FOREIGN KEY (parent_id, parent_b) REFERENCES itest_path.parent (a, b))",
        "CREATE INDEX child_lower ON itest_path.child (lower(parent_b), parent_id)",
        "CREATE VIEW itest_path.shown AS SELECT id FROM itest_path.child",
        "CREATE FUNCTION itest_path.touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$",
        "CREATE TRIGGER child_touch BEFORE INSERT ON itest_path.child FOR EACH ROW EXECUTE FUNCTION itest_path.touch()",
    ] {
        run(&connection, sql).await;
    }

    let outcome = tokio::spawn(compare(connection.clone())).await;

    run(&connection, "DROP SCHEMA IF EXISTS itest_path, itest_shadow CASCADE").await;
    connection.close().await.unwrap();
    if let Err(failure) = outcome {
        std::panic::resume_unwind(failure.into_panic());
    }
}
