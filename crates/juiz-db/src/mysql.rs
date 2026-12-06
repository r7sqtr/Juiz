use std::time::Duration;

use juiz_core::{
    CellValue, ColumnSource, ConnectionConfiguration, DatabaseError, DatabaseKind, ErrorKind, QueryEvent, ResultColumn,
    SqlDialect, StatementSummary, TlsMode,
};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{Column, Conn, DriverError, OptsBuilder, Row, SslOpts, Value};

use crate::session::{self, EventSink, ROW_BATCH, Session};
use crate::{BatchError, Bytes, Canceller as AnyCanceller, Connection, tls};

/// The character set number MySQL reports for binary strings.
const BINARY_CHARSET: u16 = 63;
/// `ER_QUERY_INTERRUPTED`, sent when `KILL QUERY` stops a statement.
const QUERY_INTERRUPTED: u16 = 1317;

pub(crate) async fn connect(configuration: &ConnectionConfiguration) -> Result<Connection, DatabaseError> {
    let mut conn = open_raw(configuration).await?;
    match identify(&mut conn, configuration).await {
        Ok((thread_id, version, sql_mode)) => {
            let dialect = SqlDialect::new(DatabaseKind::MySql, !sql_mode.to_uppercase().contains("NO_BACKSLASH_ESCAPES"));
            let is_mariadb = version.contains("MariaDB");
            let jobs = session::spawn(MySqlSession { conn: Some(conn) }, DatabaseKind::MySql);
            let canceller = Canceller { configuration: configuration.clone(), thread_id };
            Ok(Connection::assemble(DatabaseKind::MySql, version, dialect, is_mariadb, jobs, AnyCanceller::MySql(canceller)))
        }
        Err(error) => {
            let _ = conn.disconnect().await;
            Err(error)
        }
    }
}

async fn identify(conn: &mut Conn, configuration: &ConnectionConfiguration) -> Result<(u64, String, String), DatabaseError> {
    let identity = first_row(conn, "SELECT CONNECTION_ID(), VERSION(), @@SESSION.sql_mode").await?;
    let (Some(Some(thread_id)), Some(Some(version))) = (identity.first(), identity.get(1)) else {
        return Err(DatabaseError::new(ErrorKind::ProtocolViolation, "The server did not report its connection id and version."));
    };
    let thread_id = thread_id
        .parse::<u64>()
        .map_err(|_| DatabaseError::new(ErrorKind::ProtocolViolation, "The server reported a connection id that is not a number."))?;
    if configuration.tls_mode != TlsMode::Disabled {
        let status = first_row(conn, "SHOW SESSION STATUS LIKE 'Ssl_cipher'").await?;
        if !matches!(status.get(1), Some(Some(cipher)) if !cipher.is_empty()) {
            return Err(DatabaseError::new(ErrorKind::InsecureConnection, "TLS was required, but the server did not encrypt the connection."));
        }
    }
    let sql_mode = identity.get(2).cloned().flatten().unwrap_or_default();
    Ok((thread_id, version.clone(), sql_mode))
}

async fn first_row(conn: &mut Conn, sql: &str) -> Result<Vec<Option<String>>, DatabaseError> {
    let row: Option<Row> = conn.query_first(sql).await.map_err(map_error)?;
    Ok(row.map(|row| row.unwrap().into_iter().map(|value| value_text(value).text()).collect()).unwrap_or_default())
}

async fn open_raw(configuration: &ConnectionConfiguration) -> Result<Conn, DatabaseError> {
    let options = OptsBuilder::default()
        .ip_or_hostname(configuration.host.clone())
        .tcp_port(configuration.port)
        .user(Some(configuration.username.clone()))
        .pass(configuration.password.clone())
        .db_name(configuration.database.clone().filter(|database| !database.is_empty()))
        .prefer_socket(false)
        .client_found_rows(true)
        .ssl_opts(ssl_options(configuration));
    match tokio::time::timeout(configuration.connect_timeout, Conn::new(options)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(error)) => Err(map_error(error)),
        Err(_) => Err(timed_out(configuration.connect_timeout)),
    }
}

fn ssl_options(configuration: &ConnectionConfiguration) -> Option<SslOpts> {
    match configuration.tls_mode {
        TlsMode::Disabled => None,
        TlsMode::Required => {
            tls::install_default_provider();
            Some(SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true))
        }
        TlsMode::VerifyFull => {
            tls::install_default_provider();
            let roots = tls::native_roots().iter().map(|root| root.as_ref().into()).collect();
            Some(
                SslOpts::default()
                    .with_disable_built_in_roots(true)
                    .with_root_certs(roots)
                    .with_danger_tls_hostname_override(configuration.tls_host_name().map(str::to_owned)),
            )
        }
    }
}

fn timed_out(timeout: Duration) -> DatabaseError {
    DatabaseError::new(ErrorKind::TimedOut, format!("Timed out connecting to the server after {} seconds.", timeout.as_secs_f64()))
}

/// Stops the statement running on one session with `KILL QUERY` from a second connection.
pub(crate) struct Canceller {
    configuration: ConnectionConfiguration,
    thread_id: u64,
}

impl Canceller {
    pub(crate) async fn cancel(&self) -> Result<(), DatabaseError> {
        let mut killer = open_raw(&self.configuration).await?;
        let outcome = killer.query_drop(format!("KILL QUERY {}", self.thread_id)).await.map_err(map_error);
        let _ = killer.disconnect().await;
        outcome
    }
}

struct MySqlSession {
    conn: Option<Conn>,
}

impl Session for MySqlSession {
    async fn run(&mut self, sql: &str, row_limit: Option<usize>, sink: &mut EventSink) -> Result<(), DatabaseError> {
        let conn = self.conn.as_mut().ok_or_else(session::closed_error)?;
        let mut result = conn.query_iter(sql).await.map_err(map_error)?;
        loop {
            let Some(columns) = result.columns() else {
                result.next().await.map_err(map_error)?;
                return Ok(());
            };
            if columns.is_empty() {
                let affected_rows = result.affected_rows();
                sink.send(QueryEvent::Completed(StatementSummary { affected_rows: Some(affected_rows), command_tag: None })).await;
                result.next().await.map_err(map_error)?;
                continue;
            }
            sink.send(QueryEvent::Columns(columns.iter().map(result_column).collect())).await;
            let mut batch = Vec::with_capacity(ROW_BATCH);
            let mut rows_in_result = 0usize;
            loop {
                let row = match result.next().await {
                    Ok(Some(row)) => row,
                    Ok(None) => break,
                    Err(error) => {
                        sink.send_rows(&mut batch).await;
                        return Err(map_error(error));
                    }
                };
                rows_in_result += 1;
                if !sink.is_listening() || row_limit.is_some_and(|limit| rows_in_result > limit.saturating_add(1)) {
                    continue;
                }
                batch.push(row.unwrap().into_iter().zip(columns.iter()).map(|(value, column)| cell_value(column, value)).collect());
                if batch.len() >= ROW_BATCH {
                    sink.send_rows(&mut batch).await;
                }
            }
            sink.send_rows(&mut batch).await;
            sink.send(QueryEvent::Completed(StatementSummary::default())).await;
        }
    }

    async fn run_discarding(&mut self, sql: Vec<u8>) -> Result<(), DatabaseError> {
        let conn = self.conn.as_mut().ok_or_else(session::closed_error)?;
        conn.query_drop(sql).await.map_err(map_error)
    }

    async fn run_batch_discarding(&mut self, sql: Bytes) -> Result<usize, BatchError> {
        let failed = |completed: usize, error: mysql_async::Error| BatchError { completed, error: map_error(error) };
        let conn = self.conn.as_mut().ok_or_else(|| BatchError { completed: 0, error: session::closed_error() })?;
        let mut result = conn.query_iter(sql.as_ref()).await.map_err(|error| failed(0, error))?;
        let mut completed = 0;
        loop {
            if result.columns().is_none() {
                return match result.next().await {
                    Ok(_) => Ok(completed),
                    Err(error) => Err(failed(completed, error)),
                };
            }
            loop {
                match result.next().await {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(error) => return Err(failed(completed, error)),
                }
            }
            completed += 1;
        }
    }

    async fn close(mut self) -> Result<(), DatabaseError> {
        match self.conn.take() {
            Some(conn) => conn.disconnect().await.map_err(map_error),
            None => Ok(()),
        }
    }
}

fn cell_value(column: &Column, value: Value) -> CellValue {
    match value {
        Value::Bytes(bytes) if holds_raw_bytes(column) => CellValue::Binary(bytes),
        other => value_text(other),
    }
}

fn value_text(value: Value) -> CellValue {
    match value {
        Value::NULL => CellValue::Null,
        Value::Bytes(bytes) => {
            CellValue::Text(String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()))
        }
        Value::Int(number) => CellValue::Text(number.to_string()),
        Value::UInt(number) => CellValue::Text(number.to_string()),
        Value::Float(number) => CellValue::Text(number.to_string()),
        Value::Double(number) => CellValue::Text(number.to_string()),
        Value::Date(year, month, day, hour, minute, second, micros) => {
            CellValue::Text(format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{micros:06}"))
        }
        Value::Time(negative, days, hours, minutes, seconds, micros) => {
            let sign = if negative { "-" } else { "" };
            let hours = u32::from(hours) + days * 24;
            CellValue::Text(format!("{sign}{hours:02}:{minutes:02}:{seconds:02}.{micros:06}"))
        }
    }
}

fn holds_raw_bytes(column: &Column) -> bool {
    match column.column_type() {
        ColumnType::MYSQL_TYPE_BIT | ColumnType::MYSQL_TYPE_GEOMETRY => true,
        ColumnType::MYSQL_TYPE_VARCHAR
        | ColumnType::MYSQL_TYPE_VAR_STRING
        | ColumnType::MYSQL_TYPE_STRING
        | ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB => column.character_set() == BINARY_CHARSET,
        _ => false,
    }
}

fn result_column(column: &Column) -> ResultColumn {
    let table = column.org_table_str();
    let name = column.org_name_str();
    let source = (!table.is_empty() && !name.is_empty()).then(|| {
        let schema = column.schema_str();
        ColumnSource {
            schema: (!schema.is_empty()).then(|| schema.into_owned()),
            table: table.into_owned(),
            column: name.into_owned(),
        }
    });
    ResultColumn { name: column.name_str().into_owned(), type_name: type_name(column), source, ..ResultColumn::default() }
}

fn type_name(column: &Column) -> String {
    let binary = column.character_set() == BINARY_CHARSET;
    let base = match column.column_type() {
        ColumnType::MYSQL_TYPE_TINY => "TINYINT",
        ColumnType::MYSQL_TYPE_SHORT => "SMALLINT",
        ColumnType::MYSQL_TYPE_INT24 => "MEDIUMINT",
        ColumnType::MYSQL_TYPE_LONG => "INT",
        ColumnType::MYSQL_TYPE_LONGLONG => "BIGINT",
        ColumnType::MYSQL_TYPE_FLOAT => "FLOAT",
        ColumnType::MYSQL_TYPE_DOUBLE => "DOUBLE",
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => "DECIMAL",
        ColumnType::MYSQL_TYPE_BIT => "BIT",
        ColumnType::MYSQL_TYPE_YEAR => "YEAR",
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE => "DATE",
        ColumnType::MYSQL_TYPE_TIME | ColumnType::MYSQL_TYPE_TIME2 => "TIME",
        ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_DATETIME2 => "DATETIME",
        ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_TIMESTAMP2 => "TIMESTAMP",
        ColumnType::MYSQL_TYPE_JSON => "JSON",
        ColumnType::MYSQL_TYPE_ENUM => "ENUM",
        ColumnType::MYSQL_TYPE_SET => "SET",
        ColumnType::MYSQL_TYPE_GEOMETRY => "GEOMETRY",
        ColumnType::MYSQL_TYPE_NULL => "NULL",
        ColumnType::MYSQL_TYPE_VARCHAR | ColumnType::MYSQL_TYPE_VAR_STRING => {
            if binary {
                "VARBINARY"
            } else {
                "VARCHAR"
            }
        }
        ColumnType::MYSQL_TYPE_STRING => {
            if binary {
                "BINARY"
            } else {
                "CHAR"
            }
        }
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB => {
            if binary {
                "BLOB"
            } else {
                "TEXT"
            }
        }
        ColumnType::MYSQL_TYPE_VECTOR => "VECTOR",
        ColumnType::MYSQL_TYPE_TYPED_ARRAY => "TYPED_ARRAY",
        ColumnType::MYSQL_TYPE_UNKNOWN => "UNKNOWN",
    };
    if column.flags().contains(ColumnFlags::UNSIGNED_FLAG) { format!("{base} UNSIGNED") } else { base.to_string() }
}

pub(crate) fn map_error(error: mysql_async::Error) -> DatabaseError {
    match error {
        mysql_async::Error::Server(server) => {
            let kind = if server.code == QUERY_INTERRUPTED { ErrorKind::Cancelled } else { ErrorKind::Server };
            DatabaseError::new(kind, server.message).with_code(server.code.to_string())
        }
        mysql_async::Error::Driver(DriverError::ConnectionClosed) => {
            DatabaseError::new(ErrorKind::ConnectionFailed, "The connection was closed.")
        }
        mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer) => {
            DatabaseError::new(ErrorKind::InsecureConnection, "TLS was required, but the server does not support it.")
        }
        mysql_async::Error::Driver(
            error @ (DriverError::PacketOutOfOrder | DriverError::UnexpectedPacket { .. } | DriverError::PacketTooLarge),
        ) => DatabaseError::new(ErrorKind::ProtocolViolation, error.to_string()),
        other => DatabaseError::new(ErrorKind::ConnectionFailed, other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_interrupted_queries_to_cancelled() {
        let error = map_error(mysql_async::Error::Server(mysql_async::ServerError {
            code: 1317,
            message: "Query execution was interrupted".into(),
            state: "70100".into(),
        }));
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(error.code.as_deref(), Some("1317"));
    }

    #[test]
    fn maps_syntax_errors_to_server_errors_with_code() {
        let error = map_error(mysql_async::Error::Server(mysql_async::ServerError {
            code: 1064,
            message: "You have an error in your SQL syntax".into(),
            state: "42000".into(),
        }));
        assert_eq!(error.kind, ErrorKind::Server);
        assert_eq!(error.code.as_deref(), Some("1064"));
    }

    #[test]
    fn renders_binary_protocol_values_as_text() {
        assert_eq!(value_text(Value::Time(true, 1, 2, 3, 4, 5)), CellValue::Text("-26:03:04.000005".into()));
        assert_eq!(value_text(Value::NULL), CellValue::Null);
        assert_eq!(value_text(Value::Bytes(vec![0xE6, 0x97, 0xA5])), CellValue::Text("日".into()));
    }
}
