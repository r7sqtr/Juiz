use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The database engines Juiz can talk to. MariaDB servers use [`DatabaseKind::MySql`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DatabaseKind {
    #[serde(rename = "mysql")]
    MySql,
    #[serde(rename = "postgresql")]
    PostgreSql,
}

impl DatabaseKind {
    pub const ALL: [DatabaseKind; 2] = [DatabaseKind::MySql, DatabaseKind::PostgreSql];

    /// The port the engine listens on when the user does not specify one.
    pub fn default_port(self) -> u16 {
        match self {
            DatabaseKind::MySql => 3306,
            DatabaseKind::PostgreSql => 5432,
        }
    }

    /// The name stored in saved connections: `mysql` or `postgresql`.
    pub fn raw_value(self) -> &'static str {
        match self {
            DatabaseKind::MySql => "mysql",
            DatabaseKind::PostgreSql => "postgresql",
        }
    }
}

/// How a connection protects its traffic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TlsMode {
    /// Plain TCP.
    #[default]
    #[serde(rename = "disabled")]
    Disabled,
    /// Encrypted, without checking the server certificate. The connection fails if the server does not offer TLS.
    #[serde(rename = "required")]
    Required,
    /// Encrypted, with the server certificate and host name verified against the system trust store.
    #[serde(rename = "verifyFull")]
    VerifyFull,
}

/// Everything a driver needs to open one connection.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionConfiguration {
    pub kind: DatabaseKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub database: Option<String>,
    pub tls_mode: TlsMode,
    /// The host name to verify the server certificate against when it differs from `host`,
    /// for example when connecting through an SSH tunnel on `127.0.0.1`.
    pub tls_server_name: Option<String>,
    /// A PEM file of certificate authorities that [`TlsMode::VerifyFull`] trusts besides the system trust store.
    pub tls_ca_file: Option<String>,
    pub connect_timeout: Duration,
}

impl ConnectionConfiguration {
    /// A configuration with the engine's default port, no password, no database, no TLS and a ten-second timeout.
    pub fn new(kind: DatabaseKind, host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            kind,
            host: host.into(),
            port: kind.default_port(),
            username: username.into(),
            password: None,
            database: None,
            tls_mode: TlsMode::Disabled,
            tls_server_name: None,
            tls_ca_file: None,
            connect_timeout: Duration::from_secs(10),
        }
    }

    /// The name to send in TLS SNI and to verify the certificate against, or `None` when that would be an IP address.
    pub fn tls_host_name(&self) -> Option<&str> {
        let name = self.tls_server_name.as_deref().unwrap_or(&self.host);
        if name.parse::<IpAddr>().is_ok() { None } else { Some(name) }
    }
}

impl fmt::Debug for ConnectionConfiguration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let password = if self.password.is_some() { "<redacted>" } else { "none" };
        write!(
            formatter,
            "{}://{}@{}:{}/{} tls={:?} password={}",
            self.kind.raw_value(),
            self.username,
            self.host,
            self.port,
            self.database.as_deref().unwrap_or(""),
            self.tls_mode,
            password
        )
    }
}

impl fmt::Display for ConnectionConfiguration {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, formatter)
    }
}

/// What went wrong, normalized across engines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    ConnectionFailed,
    TimedOut,
    InsecureConnection,
    Server,
    Cancelled,
    ProtocolViolation,
}

/// An error reported by a driver, normalized across engines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseError {
    pub kind: ErrorKind,
    pub message: String,
    /// MySQL error number or PostgreSQL SQLSTATE.
    pub code: Option<String>,
    /// 1-based character offset of the error in the statement, when the server reports one.
    pub position: Option<usize>,
}

impl DatabaseError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), code: None, position: None }
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    pub fn with_position(mut self, position: usize) -> Self {
        self.position = Some(position);
        self
    }
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.code {
            Some(code) => write!(formatter, "[{code}] {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

impl std::error::Error for DatabaseError {}

/// A single value in a result grid, kept in the server's own text rendering.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CellValue {
    Null,
    Text(String),
    Binary(Vec<u8>),
}

impl CellValue {
    /// The text shown in a grid cell: `NULL`, the text, or `0x` and uppercase hex for binary values.
    pub fn display_string(&self) -> String {
        match self {
            CellValue::Null => "NULL".to_string(),
            CellValue::Text(text) => text.clone(),
            CellValue::Binary(bytes) => {
                let mut hex = String::with_capacity(2 + bytes.len() * 2);
                hex.push_str("0x");
                for byte in bytes {
                    hex.push_str(&format!("{byte:02X}"));
                }
                hex
            }
        }
    }

    /// The value as text, or `None` for SQL NULL. Binary values are read as UTF-8, replacing invalid bytes.
    pub fn text(&self) -> Option<String> {
        match self {
            CellValue::Null => None,
            CellValue::Text(text) => Some(text.clone()),
            CellValue::Binary(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, CellValue::Null)
    }
}

/// The table column a result column was read from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ColumnSource {
    pub schema: Option<String>,
    pub table: String,
    pub column: String,
}

impl ColumnSource {
    pub fn table_reference(&self) -> crate::TableReference {
        crate::TableReference::new(self.schema.clone(), self.table.clone())
    }
}

/// Column metadata of a result set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ResultColumn {
    pub name: String,
    pub type_name: String,
    /// PostgreSQL type OID, used to look up names of types the driver does not know.
    pub type_oid: Option<u32>,
    /// Where MySQL says the column came from; `None` for expressions.
    pub source: Option<ColumnSource>,
    /// The table OID and attribute number PostgreSQL reports for columns read straight from a table.
    pub source_table_oid: Option<u32>,
    pub source_column_number: Option<i16>,
}

impl ResultColumn {
    pub fn new(name: impl Into<String>, type_name: impl Into<String>) -> Self {
        Self { name: name.into(), type_name: type_name.into(), ..Self::default() }
    }
}

/// What the server reported when a statement finished.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatementSummary {
    /// Rows changed by INSERT, UPDATE, DELETE and similar statements; `None` when the server did not report a count.
    pub affected_rows: Option<u64>,
    /// PostgreSQL's command tag such as `UPDATE 3`; `None` for MySQL.
    pub command_tag: Option<String>,
}

/// One step of a streamed query. A result set arrives as `Columns`, any number of `Rows` batches,
/// then `Completed`; a statement without a result set sends only `Completed`.
#[derive(Clone, Debug, PartialEq)]
pub enum QueryEvent {
    Columns(Vec<ResultColumn>),
    Rows(Vec<Vec<CellValue>>),
    Completed(StatementSummary),
}

/// A fully collected statement outcome.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<CellValue>>,
    pub summary: StatementSummary,
}

impl QueryResult {
    pub fn has_result_set(&self) -> bool {
        !self.columns.is_empty()
    }

    /// Collects streamed events into one result per statement outcome, in order.
    pub fn collect(events: impl IntoIterator<Item = QueryEvent>) -> Vec<QueryResult> {
        let mut results = Vec::new();
        let mut current: Option<QueryResult> = None;
        for event in events {
            match event {
                QueryEvent::Columns(columns) => current = Some(QueryResult { columns, ..QueryResult::default() }),
                QueryEvent::Rows(rows) => {
                    if let Some(result) = current.as_mut() {
                        result.rows.extend(rows);
                    }
                }
                QueryEvent::Completed(summary) => {
                    let mut finished = current.take().unwrap_or_default();
                    finished.summary = summary;
                    results.push(finished);
                }
            }
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_null_as_keyword() {
        assert_eq!(CellValue::Null.display_string(), "NULL");
    }

    #[test]
    fn displays_text_verbatim() {
        assert_eq!(CellValue::Text("日本語🦌".into()).display_string(), "日本語🦌");
    }

    #[test]
    fn displays_binary_as_uppercase_hex() {
        assert_eq!(CellValue::Binary(vec![0x00, 0xFF, 0x10]).display_string(), "0x00FF10");
    }

    #[test]
    fn uses_engine_default_port() {
        assert_eq!(ConnectionConfiguration::new(DatabaseKind::MySql, "localhost", "u").port, 3306);
        assert_eq!(ConnectionConfiguration::new(DatabaseKind::PostgreSql, "localhost", "u").port, 5432);
    }

    #[test]
    fn description_never_contains_password() {
        let mut configuration = ConnectionConfiguration::new(DatabaseKind::MySql, "db", "app");
        configuration.password = Some("hunter2".into());
        let text = format!("{configuration:?} {configuration}");
        assert!(!text.contains("hunter2"));
        assert!(text.contains("<redacted>"));
    }

    #[test]
    fn tls_host_name_skips_ip_addresses() {
        let mut configuration = ConnectionConfiguration::new(DatabaseKind::PostgreSql, "127.0.0.1", "u");
        assert_eq!(configuration.tls_host_name(), None);
        configuration.tls_server_name = Some("db.example.com".into());
        assert_eq!(configuration.tls_host_name(), Some("db.example.com"));
    }

    #[test]
    fn collects_each_result_set_and_summary() {
        let results = QueryResult::collect([
            QueryEvent::Columns(vec![ResultColumn::new("a", "INT")]),
            QueryEvent::Rows(vec![vec![CellValue::Text("1".into())], vec![CellValue::Text("2".into())]]),
            QueryEvent::Rows(vec![vec![CellValue::Null]]),
            QueryEvent::Completed(StatementSummary::default()),
            QueryEvent::Completed(StatementSummary { affected_rows: Some(4), command_tag: None }),
        ]);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].columns[0].name, "a");
        assert_eq!(results[0].rows.len(), 3);
        assert!(!results[1].has_result_set());
        assert_eq!(results[1].summary.affected_rows, Some(4));
    }

    #[test]
    fn error_display_includes_code() {
        let error = DatabaseError::new(ErrorKind::Server, "boom").with_code("1064");
        assert_eq!(error.to_string(), "[1064] boom");
    }
}
