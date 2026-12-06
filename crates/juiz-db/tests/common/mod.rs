//! The docker test databases from `docker/compose.yaml`. Tests run only with `JUIZ_ITEST=1`.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use juiz_core::{CellValue, ConnectionConfiguration, DatabaseKind, TableReference};
use juiz_db::Connection;

pub const MYSQL_PORT: u16 = 33084;
pub const MARIADB_PORT: u16 = 33114;
pub const POSTGRES_PORT: u16 = 54318;

/// Whether the integration tests should run.
pub fn enabled() -> bool {
    std::env::var("JUIZ_ITEST").as_deref() == Ok("1")
}

/// The test password, read from `docker/secrets/test-db-password` or `JUIZ_TEST_DB_PASSWORD_FILE`.
pub fn password() -> String {
    let path = std::env::var("JUIZ_TEST_DB_PASSWORD_FILE")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../docker/secrets/test-db-password").to_string());
    std::fs::read_to_string(path).map(|contents| contents.trim().to_string()).unwrap_or_default()
}

pub fn configuration(kind: DatabaseKind, port: u16) -> ConnectionConfiguration {
    let mut configuration = ConnectionConfiguration::new(kind, "127.0.0.1", "juiz");
    configuration.port = port;
    configuration.password = Some(password());
    configuration.database = Some("juiz_test".into());
    configuration.connect_timeout = Duration::from_secs(5);
    configuration
}

pub fn mysql() -> ConnectionConfiguration {
    configuration(DatabaseKind::MySql, MYSQL_PORT)
}

pub fn mariadb() -> ConnectionConfiguration {
    configuration(DatabaseKind::MySql, MARIADB_PORT)
}

pub fn postgres() -> ConnectionConfiguration {
    configuration(DatabaseKind::PostgreSql, POSTGRES_PORT)
}

/// One database the browse and change tests run against, with the names its fixtures use.
pub struct Target {
    pub name: &'static str,
    pub configuration: ConnectionConfiguration,
    pub schema: &'static str,
    pub other_schema: &'static str,
    pub procedure: &'static str,
    pub odd_table: &'static str,
}

impl Target {
    pub async fn connect(&self) -> Connection {
        Connection::connect(&self.configuration).await.unwrap_or_else(|error| panic!("{}: could not connect: {error}", self.name))
    }

    pub fn table(&self, name: &str) -> TableReference {
        TableReference::new(Some(self.schema.to_string()), name)
    }

    pub fn is_mysql(&self) -> bool {
        self.configuration.kind == DatabaseKind::MySql
    }
}

pub fn targets() -> Vec<Target> {
    vec![
        Target {
            name: "MySQL 8.4",
            configuration: mysql(),
            schema: "juiz_test",
            other_schema: "juiz_other",
            procedure: "two_results",
            odd_table: "odd`name",
        },
        Target {
            name: "MariaDB 11.4",
            configuration: mariadb(),
            schema: "juiz_test",
            other_schema: "juiz_other",
            procedure: "two_results",
            odd_table: "odd`name",
        },
        Target {
            name: "PostgreSQL 18",
            configuration: postgres(),
            schema: "public",
            other_schema: "other_schema",
            procedure: "noop_procedure",
            odd_table: "odd\"name",
        },
    ]
}

pub fn text(value: &str) -> CellValue {
    CellValue::Text(value.to_string())
}

/// The rows of the first result of `sql`.
pub async fn rows(connection: &Connection, sql: &str) -> Vec<Vec<CellValue>> {
    connection.execute(sql).await.unwrap().into_iter().next().map(|result| result.rows).unwrap_or_default()
}

/// A table name no other test run uses.
pub fn unique_name(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.subsec_nanos()).unwrap_or(0);
    format!("{prefix}_{}_{nanos:x}_{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}
