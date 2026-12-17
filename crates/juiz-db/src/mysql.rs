use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use juiz_core::{
    CellValue, ColumnSource, ConnectionConfiguration, DatabaseError, DatabaseKind, ErrorKind, QueryEvent, ResultColumn,
    SqlDialect, StatementSummary, TlsMode,
};
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::Queryable;
use mysql_async::{Column, Conn, DriverError, OptsBuilder, Row, SslOpts, Value};

use crate::session::{self, EventSink, ROW_BATCH, Session};
use crate::{BatchError, Bytes, Canceller as AnyCanceller, Connection, RouteCheck, tls};

/// The character set number MySQL reports for binary strings.
const BINARY_CHARSET: u16 = 63;
/// `ER_QUERY_INTERRUPTED`, sent when `KILL QUERY` stops a statement.
const QUERY_INTERRUPTED: u16 = 1317;

pub(crate) async fn connect(
    configuration: &ConnectionConfiguration,
    route: Option<RouteCheck>,
) -> Result<Connection, DatabaseError> {
    session::ensure_route(route.as_ref())?;
    let mut conn = open_raw(configuration).await?;
    match identify(&mut conn, configuration).await {
        Ok((thread_id, version, sql_mode)) => {
            let dialect = SqlDialect::new(DatabaseKind::MySql, !sql_mode.to_uppercase().contains("NO_BACKSLASH_ESCAPES"));
            let is_mariadb = version.contains("MariaDB");
            let jobs = session::spawn(MySqlSession { conn: Some(conn) }, DatabaseKind::MySql);
            let canceller = Canceller { configuration: configuration.clone(), thread_id, route };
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
        .ssl_opts(ssl_options(configuration).await?);
    match tokio::time::timeout(configuration.connect_timeout, Conn::new(options)).await {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(error)) => Err(map_error(error)),
        Err(_) => Err(timed_out(configuration.connect_timeout)),
    }
}

/// The server name is always given, because the driver would otherwise verify the certificate against the address it
/// connects to, which is 127.0.0.1 for a tunnel.
async fn ssl_options(configuration: &ConnectionConfiguration) -> Result<Option<SslOpts>, DatabaseError> {
    match configuration.tls_mode {
        TlsMode::Disabled => Ok(None),
        TlsMode::Required => {
            tls::install_default_provider();
            Ok(Some(SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true)))
        }
        TlsMode::VerifyFull => {
            tls::install_default_provider();
            let extra_roots = tls::extra_roots(configuration).await?;
            let roots = tls::native_roots()
                .iter()
                .map(|root| root.as_ref().into())
                .chain(extra_roots.iter().map(|root| root.to_vec().into()))
                .collect();
            let server_name = configuration.tls_server_name.clone().unwrap_or_else(|| configuration.host.clone());
            Ok(Some(
                SslOpts::default()
                    .with_disable_built_in_roots(true)
                    .with_root_certs(roots)
                    .with_danger_tls_hostname_override(Some(server_name)),
            ))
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
    route: Option<RouteCheck>,
}

impl Canceller {
    pub(crate) async fn cancel(&self) -> Result<(), DatabaseError> {
        session::ensure_route(self.route.as_ref())?;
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

/// Has the server parse `sql` with `PREPARE`, which refuses more than one statement, without running it. A plain
/// statement cannot be refused that way, because the driver always asks for `CLIENT_MULTI_STATEMENTS`.
pub(crate) async fn ensure_single_statement(connection: &Connection, sql: &str) -> Result<(), DatabaseError> {
    static NEXT_CHECK: AtomicU64 = AtomicU64::new(1);
    let (prepare, clean_up) = single_statement_check(sql, NEXT_CHECK.fetch_add(1, Ordering::Relaxed));
    let submit = |statements: Vec<String>| -> Vec<_> { statements.iter().map(|statement| connection.stream(statement, None)).collect() };
    let (checks, clean_ups) = (submit(prepare), submit(clean_up));
    let mut outcome = Ok(());
    for mut events in checks {
        while let Some(event) = events.recv().await {
            if let (Ok(()), Err(error)) = (&outcome, event) {
                outcome = Err(error);
            }
        }
    }
    for mut events in clean_ups {
        while events.recv().await.is_some() {}
    }
    outcome
}

/// The statements that prepare `sql` under a name of its own, and those that remove it again. Text with a `\` goes
/// through a variable written in hexadecimal, so that it arrives unchanged in every `sql_mode`.
fn single_statement_check(sql: &str, number: u64) -> (Vec<String>, Vec<String>) {
    let name = format!("juiz_check_{number}");
    let deallocate = format!("DEALLOCATE PREPARE {name}");
    if !sql.contains('\\') {
        return (vec![format!("PREPARE {name} FROM '{}'", sql.replace('\'', "''"))], vec![deallocate]);
    }
    let hexadecimal: String = sql.bytes().map(|byte| format!("{byte:02X}")).collect();
    (
        vec![format!("SET @{name} = CONVERT(X'{hexadecimal}' USING utf8mb4)"), format!("PREPARE {name} FROM @{name}")],
        vec![deallocate, format!("SET @{name} = NULL")],
    )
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
    use juiz_core::{RowFilter, TablePageRequest, TableReference};
    use tokio::sync::mpsc;

    use super::*;
    use crate::session::Job;

    /// A connection whose session fails every statement `fails` picks, and the statements it received.
    fn scripted_connection(fails: fn(&str) -> bool) -> (Connection, tokio::task::JoinHandle<Vec<String>>) {
        let (jobs, mut received) = mpsc::unbounded_channel();
        let configuration = ConnectionConfiguration::new(DatabaseKind::MySql, "127.0.0.1", "u");
        let canceller = AnyCanceller::MySql(Canceller { configuration, thread_id: 1, route: None });
        let dialect = SqlDialect::new(DatabaseKind::MySql, true);
        let connection = Connection::assemble(DatabaseKind::MySql, "8.4.0".into(), dialect, false, jobs, canceller);
        let log = tokio::spawn(async move {
            let mut log = Vec::new();
            while let Some(job) = received.recv().await {
                let Job::Run { sql, .. } = &job else { panic!("unexpected job") };
                log.push(sql.clone());
                if fails(sql) {
                    job.reject();
                }
            }
            log
        });
        (connection, log)
    }

    fn page_where(clause: &str) -> TablePageRequest {
        TablePageRequest { filter: RowFilter::RawWhere(clause.into()), ..TablePageRequest::new(TableReference::new(None, "t")) }
    }

    #[tokio::test]
    async fn runs_a_typed_filter_only_after_the_server_accepted_one_statement() {
        let (connection, log) = scripted_connection(|_| false);
        connection.fetch_page(&page_where("a = 'x'")).await.unwrap();
        drop(connection);
        let log = log.await.unwrap();
        assert_eq!(log.len(), 3);
        assert!(log[0].starts_with("PREPARE juiz_check_") && log[0].ends_with(" FROM 'SELECT * FROM `t` WHERE (a = ''x'') LIMIT 300 OFFSET 0'"), "{log:?}");
        assert!(log[1].starts_with("DEALLOCATE PREPARE juiz_check_"));
        assert_eq!(log[2], "SELECT * FROM `t` WHERE (a = 'x') LIMIT 300 OFFSET 0");

        let (connection, log) = scripted_connection(|sql| sql.starts_with("PREPARE"));
        assert_eq!(connection.fetch_page(&page_where("a = 1")).await.unwrap_err().message, "The connection is closed.");
        assert_eq!(connection.count_rows(&TableReference::new(None, "t"), &RowFilter::RawWhere("a = 1".into())).await.unwrap_err().message, "The connection is closed.");
        drop(connection);
        let log = log.await.unwrap();
        assert_eq!(log.len(), 4);
        assert!(!log.iter().any(|sql| sql.starts_with("SELECT")), "{log:?}");
    }

    #[tokio::test]
    async fn refuses_a_typed_filter_that_leaves_its_place_without_asking_the_server() {
        let (connection, log) = scripted_connection(|_| false);
        for clause in ["1 = 1); SELECT (1", "1 = 1) OR (1 = 1", "1 /*! OR 1 */", "a = 'x", "1 -- x"] {
            assert_eq!(connection.fetch_page(&page_where(clause)).await.unwrap_err().kind, ErrorKind::Server, "{clause}");
            assert!(connection.count_rows(&TableReference::new(None, "t"), &RowFilter::RawWhere(clause.into())).await.is_err());
        }
        connection.fetch_page(&page_where("  ")).await.unwrap();
        drop(connection);
        assert_eq!(log.await.unwrap(), ["SELECT * FROM `t` LIMIT 300 OFFSET 0"]);
    }

    #[test]
    fn prepares_text_with_backslashes_through_a_variable() {
        assert_eq!(
            single_statement_check(r"SELECT '\'", 7),
            (
                vec!["SET @juiz_check_7 = CONVERT(X'53454C45435420275C27' USING utf8mb4)".into(), "PREPARE juiz_check_7 FROM @juiz_check_7".into()],
                vec!["DEALLOCATE PREPARE juiz_check_7".into(), "SET @juiz_check_7 = NULL".into()],
            )
        );
    }

    #[tokio::test]
    async fn connecting_and_cancelling_fail_once_the_tunnel_is_gone() {
        let route: RouteCheck = std::sync::Arc::new(|| false);
        let configuration = ConnectionConfiguration::new(DatabaseKind::MySql, "127.0.0.1", "u");
        let canceller = Canceller { configuration: configuration.clone(), thread_id: 1, route: Some(route.clone()) };

        assert_eq!(canceller.cancel().await.unwrap_err().message, "The SSH or AWS tunnel stopped.");
        assert_eq!(connect(&configuration, Some(route)).await.unwrap_err().message, "The SSH or AWS tunnel stopped.");
    }

    #[tokio::test]
    async fn verifies_the_certificate_against_the_database_host_behind_a_tunnel() {
        let mut configuration = ConnectionConfiguration::new(DatabaseKind::MySql, "127.0.0.1", "u");
        configuration.tls_mode = TlsMode::VerifyFull;
        for name in ["10.0.0.5", "fd00::5", "db.example.com"] {
            configuration.tls_server_name = Some(name.into());
            let options = ssl_options(&configuration).await.unwrap().unwrap();
            assert_eq!(options.tls_hostname_override(), Some(name));
            assert!(rustls::pki_types::ServerName::try_from(name).is_ok());
            assert!(!options.accept_invalid_certs() && !options.skip_domain_validation());
        }
        configuration.tls_server_name = None;
        assert_eq!(ssl_options(&configuration).await.unwrap().unwrap().tls_hostname_override(), Some("127.0.0.1"));
    }

    #[tokio::test]
    async fn refuses_an_unreadable_ca_file() {
        let mut configuration = ConnectionConfiguration::new(DatabaseKind::MySql, "db", "u");
        configuration.tls_ca_file = Some("/nonexistent/juiz-ca.crt".into());
        assert!(ssl_options(&configuration).await.unwrap().is_none());
        configuration.tls_mode = TlsMode::VerifyFull;
        assert!(ssl_options(&configuration).await.unwrap_err().message.contains("Could not read the CA certificate file"));
    }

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
