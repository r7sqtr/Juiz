//! A PostgreSQL session over the extended query protocol with text results, so every value arrives in the
//! server's own rendering, and each statement reports its column types, source columns and command tag.

use std::collections::HashMap;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use juiz_core::{
    CellValue, ConnectionConfiguration, DatabaseError, DatabaseKind, ErrorKind, QueryEvent, ResultColumn, SqlDialect,
    StatementSummary, TlsMode,
};
use fallible_iterator::FallibleIterator;
use postgres_protocol::authentication::md5_hash;
use postgres_protocol::authentication::sasl::{self, ChannelBinding, ScramSha256};
use postgres_protocol::message::backend::{DataRowBody, ErrorFields, Message, RowDescriptionBody};
use postgres_protocol::message::frontend;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::session::{self, EventSink, ROW_BATCH, Session};
use crate::{Canceller as AnyCanceller, Connection, RouteCheck, postgres_types, tls};

/// SQLSTATE `query_canceled`.
const QUERY_CANCELED: &str = "57014";
/// Format code for text values.
const TEXT_FORMAT: i16 = 0;
/// How many bytes of `COPY` data are gathered before they are handed on or written to the server.
const COPY_CHUNK: usize = 256 * 1024;

trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

pub(crate) async fn connect(
    configuration: &ConnectionConfiguration,
    route: Option<RouteCheck>,
) -> Result<Connection, DatabaseError> {
    session::ensure_route(route.as_ref())?;
    let (wire, startup) = with_timeout(configuration.connect_timeout, open(configuration)).await?;
    let server_version = startup.parameters.get("server_version").cloned().unwrap_or_default();
    let standard_conforming_strings = startup.parameters.get("standard_conforming_strings").map(String::as_str) != Some("off");
    let dialect = SqlDialect::new(DatabaseKind::PostgreSql, !standard_conforming_strings);
    let jobs = session::spawn(PostgresSession { wire: Some(wire) }, DatabaseKind::PostgreSql);
    let canceller =
        Canceller { configuration: configuration.clone(), process_id: startup.process_id, secret_key: startup.secret_key, route };
    Ok(Connection::assemble(DatabaseKind::PostgreSql, server_version, dialect, false, jobs, AnyCanceller::Postgres(canceller)))
}

async fn with_timeout<T>(
    timeout: Duration,
    future: impl Future<Output = Result<T, DatabaseError>>,
) -> Result<T, DatabaseError> {
    tokio::time::timeout(timeout, future).await.unwrap_or_else(|_| {
        Err(DatabaseError::new(
            ErrorKind::TimedOut,
            format!("Timed out connecting to the server after {} seconds.", timeout.as_secs_f64()),
        ))
    })
}

struct Startup {
    process_id: i32,
    secret_key: i32,
    parameters: HashMap<String, String>,
}

/// Connects, negotiates TLS, and signs in, returning once the server is ready for the first statement.
async fn open(configuration: &ConnectionConfiguration) -> Result<(Wire, Startup), DatabaseError> {
    let mut wire = dial(configuration).await?;
    let mut parameters = vec![("user", configuration.username.as_str()), ("client_encoding", "UTF8"), ("application_name", "Juiz")];
    if let Some(database) = configuration.database.as_deref().filter(|database| !database.is_empty()) {
        parameters.push(("database", database));
    }
    frontend::startup_message(parameters, &mut wire.write).map_err(encode_error)?;
    wire.flush().await?;
    authenticate(&mut wire, configuration).await?;

    let mut startup = Startup { process_id: 0, secret_key: 0, parameters: HashMap::new() };
    loop {
        match wire.receive().await? {
            Message::BackendKeyData(body) => {
                startup.process_id = body.process_id();
                startup.secret_key = body.secret_key();
            }
            Message::ParameterStatus(body) => {
                if let (Ok(name), Ok(value)) = (body.name(), body.value()) {
                    startup.parameters.insert(name.to_owned(), value.to_owned());
                }
            }
            Message::NoticeResponse(_) => {}
            Message::ReadyForQuery(_) => return Ok((wire, startup)),
            Message::ErrorResponse(body) => return Err(server_error(body.fields())),
            _ => return Err(unexpected_message()),
        }
    }
}

/// Opens the TCP connection and, unless TLS is disabled, upgrades it after the server agrees to TLS.
async fn dial(configuration: &ConnectionConfiguration) -> Result<Wire, DatabaseError> {
    let mut tcp = TcpStream::connect((configuration.host.as_str(), configuration.port)).await.map_err(|error| {
        DatabaseError::new(
            ErrorKind::ConnectionFailed,
            format!("Could not connect to {}:{}: {error}", configuration.host, configuration.port),
        )
    })?;
    let _ = tcp.set_nodelay(true);
    let stays_local = tcp.peer_addr().is_ok_and(|peer| peer.ip().to_canonical().is_loopback());
    if configuration.tls_mode == TlsMode::Disabled {
        return Ok(Wire::new(Box::new(tcp), if stays_local { Protection::Trusted } else { Protection::Exposed }));
    }
    let mut request = BytesMut::new();
    frontend::ssl_request(&mut request);
    tcp.write_all(&request).await.map_err(io_error)?;
    let mut answer = [0u8; 1];
    tcp.read_exact(&mut answer).await.map_err(io_error)?;
    if answer[0] != b'S' {
        return Err(DatabaseError::new(ErrorKind::InsecureConnection, "TLS was required, but the server does not support it."));
    }
    let connector = tls::connector(configuration).await?;
    let stream = connector.connect(tls::server_name(configuration)?, tcp).await.map_err(|error| tls::tls_error(&error))?;
    let protection = if configuration.tls_mode == TlsMode::VerifyFull || stays_local { Protection::Trusted } else { Protection::Unverified };
    Ok(Wire::new(Box::new(stream), protection))
}

/// How far a SCRAM sign-in has come. Once it has started, only its successful end may complete the sign-in: the
/// exchange is what proves that the server knows the password, and a server that skips it may be an impostor.
enum Scram {
    NotStarted,
    Exchanging(ScramSha256),
    Verified,
}

async fn authenticate(wire: &mut Wire, configuration: &ConnectionConfiguration) -> Result<(), DatabaseError> {
    let password = || {
        configuration.password.as_deref().ok_or_else(|| {
            DatabaseError::new(ErrorKind::ConnectionFailed, "The server asked for a password, but none was given.")
        })
    };
    let mut scram = Scram::NotStarted;
    loop {
        match wire.receive().await? {
            Message::AuthenticationOk if !matches!(scram, Scram::Exchanging(_)) => return Ok(()),
            Message::AuthenticationOk => return Err(unproven_server()),
            Message::AuthenticationCleartextPassword | Message::AuthenticationMd5Password(_) | Message::AuthenticationSasl(_)
                if !matches!(scram, Scram::NotStarted) =>
            {
                return Err(unproven_server());
            }
            Message::AuthenticationCleartextPassword => {
                match wire.protection {
                    Protection::Exposed => {
                        return Err(DatabaseError::new(
                            ErrorKind::InsecureConnection,
                            "The server asked for the password in plain text over an unencrypted connection, so it was not sent. Turn on TLS for this connection.",
                        ));
                    }
                    Protection::Unverified => return Err(unverified_server()),
                    Protection::Trusted => {}
                }
                frontend::password_message(password()?.as_bytes(), &mut wire.write).map_err(encode_error)?;
                wire.flush().await?;
            }
            Message::AuthenticationMd5Password(_) if wire.protection == Protection::Unverified => return Err(unverified_server()),
            Message::AuthenticationMd5Password(body) => {
                let hash = md5_hash(configuration.username.as_bytes(), password()?.as_bytes(), body.salt());
                frontend::password_message(hash.as_bytes(), &mut wire.write).map_err(encode_error)?;
                wire.flush().await?;
            }
            Message::AuthenticationSasl(body) => {
                let offers_scram = body.mechanisms().any(|mechanism| Ok(mechanism == sasl::SCRAM_SHA_256)).map_err(parse_error)?;
                if !offers_scram {
                    return Err(unsupported_authentication());
                }
                let exchange = ScramSha256::new(password()?.as_bytes(), ChannelBinding::unsupported());
                frontend::sasl_initial_response(sasl::SCRAM_SHA_256, exchange.message(), &mut wire.write).map_err(encode_error)?;
                wire.flush().await?;
                scram = Scram::Exchanging(exchange);
            }
            Message::AuthenticationSaslContinue(body) => {
                let Scram::Exchanging(exchange) = &mut scram else {
                    return Err(unexpected_message());
                };
                exchange.update(body.data()).map_err(authentication_error)?;
                frontend::sasl_response(exchange.message(), &mut wire.write).map_err(encode_error)?;
                wire.flush().await?;
            }
            Message::AuthenticationSaslFinal(body) => {
                let Scram::Exchanging(exchange) = &mut scram else {
                    return Err(unexpected_message());
                };
                exchange.finish(body.data()).map_err(authentication_error)?;
                scram = Scram::Verified;
            }
            Message::NoticeResponse(_) => {}
            Message::ErrorResponse(body) => return Err(server_error(body.fields())),
            Message::AuthenticationGss
            | Message::AuthenticationGssContinue(_)
            | Message::AuthenticationKerberosV5
            | Message::AuthenticationScmCredential
            | Message::AuthenticationSspi => return Err(unsupported_authentication()),
            _ => return Err(unexpected_message()),
        }
    }
}

/// Stops the statement running on one session by sending its cancel key on a new connection.
pub(crate) struct Canceller {
    configuration: ConnectionConfiguration,
    process_id: i32,
    secret_key: i32,
    route: Option<RouteCheck>,
}

impl Canceller {
    pub(crate) async fn cancel(&self) -> Result<(), DatabaseError> {
        session::ensure_route(self.route.as_ref())?;
        with_timeout(self.configuration.connect_timeout, async {
            let mut stream = dial(&self.configuration).await?.stream;
            let mut request = BytesMut::new();
            frontend::cancel_request(self.process_id, self.secret_key, &mut request);
            stream.write_all(&request).await.map_err(io_error)?;
            stream.flush().await.map_err(io_error)?;
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest).await;
            Ok(())
        })
        .await
    }
}

/// Buffered framing of protocol messages over a plain or TLS stream.
struct Wire {
    stream: Box<dyn Transport>,
    read: BytesMut,
    write: BytesMut,
    broken: bool,
    protection: Protection,
}

/// How far a connection keeps the password from others on the way to the server, which decides the sign-ins it
/// takes part in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protection {
    /// The traffic leaves this computer unencrypted.
    Exposed,
    /// The traffic leaves this computer encrypted for a server whose certificate was not checked, which any server
    /// on the way can stand in for.
    Unverified,
    /// The traffic stays on this computer, as through a tunnel, or goes to a server whose certificate was checked.
    Trusted,
}

impl Wire {
    fn new(stream: Box<dyn Transport>, protection: Protection) -> Self {
        Self { stream, read: BytesMut::with_capacity(16 * 1024), write: BytesMut::with_capacity(1024), broken: false, protection }
    }

    async fn flush(&mut self) -> Result<(), DatabaseError> {
        let outcome = async {
            self.stream.write_all(&self.write).await?;
            self.stream.flush().await
        }
        .await;
        self.write.clear();
        outcome.map_err(|error| {
            self.broken = true;
            io_error(error)
        })
    }

    async fn receive(&mut self) -> Result<Message, DatabaseError> {
        loop {
            match Message::parse(&mut self.read) {
                Ok(Some(message)) => return Ok(message),
                Ok(None) => {}
                Err(error) => {
                    self.broken = true;
                    return Err(DatabaseError::new(ErrorKind::ProtocolViolation, error.to_string()));
                }
            }
            if self.read.capacity() == self.read.len() {
                self.read.reserve(16 * 1024);
            }
            match self.stream.read_buf(&mut self.read).await {
                Ok(0) => {
                    self.broken = true;
                    return Err(DatabaseError::new(ErrorKind::ConnectionFailed, "The server closed the connection."));
                }
                Ok(_) => {}
                Err(error) => {
                    self.broken = true;
                    return Err(io_error(error));
                }
            }
        }
    }
}

struct PostgresSession {
    wire: Option<Wire>,
}

impl Session for PostgresSession {
    async fn run(&mut self, sql: &str, row_limit: Option<usize>, sink: &mut EventSink) -> Result<(), DatabaseError> {
        let wire = self.wire.as_mut().filter(|wire| !wire.broken).ok_or_else(session::closed_error)?;
        wire.write.extend_from_slice(&extended_query(sql)?);
        wire.flush().await?;

        let mut failure: Option<DatabaseError> = None;
        let mut refused_copy = false;
        let mut has_columns = false;
        let mut rows_in_result = 0usize;
        let mut batch = Vec::with_capacity(ROW_BATCH);
        loop {
            let message = match wire.receive().await {
                Ok(message) => message,
                Err(error) => return Err(failure.unwrap_or(error)),
            };
            match message {
                Message::RowDescription(body) => {
                    let columns = result_columns(&body)?;
                    has_columns = !columns.is_empty();
                    rows_in_result = 0;
                    if has_columns {
                        sink.send(QueryEvent::Columns(columns)).await;
                    }
                }
                Message::DataRow(body) => {
                    rows_in_result += 1;
                    if !has_columns || !sink.is_listening() || row_limit.is_some_and(|limit| rows_in_result > limit.saturating_add(1)) {
                        continue;
                    }
                    batch.push(cells(&body)?);
                    if batch.len() >= ROW_BATCH {
                        sink.send_rows(&mut batch).await;
                    }
                }
                Message::CommandComplete(body) => {
                    sink.send_rows(&mut batch).await;
                    let tag = body.tag().map_err(parse_error)?.to_owned();
                    let summary = StatementSummary { affected_rows: affected_rows(&tag), command_tag: Some(tag) };
                    sink.send(QueryEvent::Completed(summary)).await;
                }
                Message::EmptyQueryResponse => sink.send(QueryEvent::Completed(StatementSummary::default())).await,
                Message::ErrorResponse(body) => {
                    sink.send_rows(&mut batch).await;
                    let mut error = server_error(body.fields());
                    if refused_copy {
                        error.kind = ErrorKind::Server;
                    }
                    failure = Some(error);
                }
                Message::CopyInResponse(_) => {
                    refused_copy = true;
                    frontend::copy_fail("Juiz does not send COPY data.", &mut wire.write).map_err(encode_error)?;
                    frontend::sync(&mut wire.write);
                    wire.flush().await?;
                }
                Message::ReadyForQuery(_) => break,
                Message::ParseComplete
                | Message::BindComplete
                | Message::NoData
                | Message::CloseComplete
                | Message::PortalSuspended
                | Message::ParameterDescription(_)
                | Message::ParameterStatus(_)
                | Message::NoticeResponse(_)
                | Message::NotificationResponse(_)
                | Message::CopyOutResponse(_)
                | Message::CopyData(_)
                | Message::CopyDone => {}
                _ => {
                    wire.broken = true;
                    return Err(unexpected_message());
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }

    async fn run_discarding(&mut self, sql: Vec<u8>) -> Result<(), DatabaseError> {
        let sql = String::from_utf8(sql).map_err(|_| DatabaseError::new(ErrorKind::Server, "The statement is not valid UTF-8."))?;
        self.run(&sql, None, &mut EventSink::detached()).await
    }

    async fn copy_out(&mut self, sql: &str, sink: &mpsc::Sender<Result<Bytes, DatabaseError>>) -> Result<(), DatabaseError> {
        let wire = self.wire.as_mut().filter(|wire| !wire.broken).ok_or_else(session::closed_error)?;
        frontend::query(sql, &mut wire.write).map_err(encode_error)?;
        wire.flush().await?;

        let mut failure: Option<DatabaseError> = None;
        let mut started = false;
        let mut listening = true;
        let mut chunk = BytesMut::with_capacity(COPY_CHUNK);
        loop {
            let message = match wire.receive().await {
                Ok(message) => message,
                Err(error) => return Err(failure.unwrap_or(error)),
            };
            match message {
                Message::CopyOutResponse(_) => started = true,
                Message::CopyData(body) => {
                    if listening {
                        chunk.extend_from_slice(body.data());
                        if chunk.len() >= COPY_CHUNK {
                            let full = std::mem::replace(&mut chunk, BytesMut::with_capacity(COPY_CHUNK)).freeze();
                            listening = sink.send(Ok(full)).await.is_ok();
                        }
                    }
                }
                Message::CommandComplete(_) => {
                    if listening && !chunk.is_empty() {
                        listening = sink.send(Ok(std::mem::take(&mut chunk).freeze())).await.is_ok();
                    }
                }
                Message::ErrorResponse(body) => failure = Some(server_error(body.fields())),
                Message::CopyInResponse(_) => {
                    frontend::copy_fail("Juiz does not send COPY data here.", &mut wire.write).map_err(encode_error)?;
                    wire.flush().await?;
                }
                Message::ReadyForQuery(_) => break,
                Message::CopyDone
                | Message::RowDescription(_)
                | Message::DataRow(_)
                | Message::EmptyQueryResponse
                | Message::ParameterStatus(_)
                | Message::NoticeResponse(_)
                | Message::NotificationResponse(_) => {}
                _ => {
                    wire.broken = true;
                    return Err(unexpected_message());
                }
            }
        }
        match failure {
            Some(error) => Err(error),
            None if !started => Err(DatabaseError::new(ErrorKind::Server, "The statement is not a COPY ... TO STDOUT.")),
            None => Ok(()),
        }
    }

    async fn copy_in(&mut self, sql: &str, data: &mut mpsc::Receiver<Result<Bytes, String>>) -> Result<u64, DatabaseError> {
        let wire = self.wire.as_mut().filter(|wire| !wire.broken).ok_or_else(session::closed_error)?;
        frontend::query(sql, &mut wire.write).map_err(encode_error)?;
        wire.flush().await?;

        let mut failure: Option<DatabaseError> = None;
        loop {
            match wire.receive().await? {
                Message::CopyInResponse(_) => break,
                Message::ErrorResponse(body) => failure = Some(server_error(body.fields())),
                Message::ReadyForQuery(_) => {
                    return Err(failure.unwrap_or_else(|| DatabaseError::new(ErrorKind::Server, "The statement is not a COPY ... FROM STDIN.")));
                }
                Message::CopyOutResponse(_)
                | Message::CopyData(_)
                | Message::CopyDone
                | Message::RowDescription(_)
                | Message::DataRow(_)
                | Message::CommandComplete(_)
                | Message::EmptyQueryResponse
                | Message::ParameterStatus(_)
                | Message::NoticeResponse(_)
                | Message::NotificationResponse(_) => {}
                _ => {
                    wire.broken = true;
                    return Err(unexpected_message());
                }
            }
        }

        let mut aborted: Option<String> = None;
        while failure.is_none() {
            match data.recv().await {
                Some(Ok(bytes)) => {
                    frontend::CopyData::new(bytes).map_err(encode_error)?.write(&mut wire.write);
                    if wire.write.len() >= COPY_CHUNK {
                        wire.flush().await?;
                        failure = pending_error(wire).await?;
                    }
                }
                Some(Err(message)) => {
                    aborted = Some(message);
                    break;
                }
                None => break,
            }
        }
        if failure.is_none() {
            match &aborted {
                Some(message) => frontend::copy_fail(message, &mut wire.write).map_err(encode_error)?,
                None => frontend::copy_done(&mut wire.write),
            }
            wire.flush().await?;
        }

        let mut rows = 0;
        loop {
            let message = match wire.receive().await {
                Ok(message) => message,
                Err(error) => return Err(failure.unwrap_or(error)),
            };
            match message {
                Message::CommandComplete(body) => rows = body.tag().ok().and_then(affected_rows).unwrap_or(0),
                Message::ErrorResponse(body) => {
                    if failure.is_none() {
                        failure = Some(server_error(body.fields()));
                    }
                }
                Message::ReadyForQuery(_) => break,
                Message::ParameterStatus(_) | Message::NoticeResponse(_) | Message::NotificationResponse(_) => {}
                _ => {
                    wire.broken = true;
                    return Err(unexpected_message());
                }
            }
        }
        failure.map_or(Ok(rows), Err)
    }

    async fn close(mut self) -> Result<(), DatabaseError> {
        let Some(mut wire) = self.wire.take().filter(|wire| !wire.broken) else {
            return Ok(());
        };
        frontend::terminate(&mut wire.write);
        let outcome = wire.flush().await;
        let _ = wire.stream.shutdown().await;
        outcome
    }
}

/// The error the server has already sent during a `COPY FROM STDIN`, read without waiting. Notices are skipped.
async fn pending_error(wire: &mut Wire) -> Result<Option<DatabaseError>, DatabaseError> {
    loop {
        match tokio::time::timeout(Duration::ZERO, wire.receive()).await {
            Err(_) => return Ok(None),
            Ok(Ok(Message::ErrorResponse(body))) => return Ok(Some(server_error(body.fields()))),
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(error),
        }
    }
}

/// Parse, Bind with text results, Describe, Execute and Sync for one statement on the unnamed portal.
fn extended_query(sql: &str) -> Result<BytesMut, DatabaseError> {
    let mut buffer = BytesMut::with_capacity(sql.len() + 64);
    frontend::parse("", sql, std::iter::empty(), &mut buffer).map_err(encode_error)?;
    frontend::bind(
        "",
        "",
        std::iter::empty(),
        std::iter::empty::<()>(),
        |_, _| Ok(postgres_protocol::IsNull::No),
        Some(TEXT_FORMAT),
        &mut buffer,
    )
    .map_err(|_| DatabaseError::new(ErrorKind::ProtocolViolation, "Could not encode the statement."))?;
    frontend::describe(b'P', "", &mut buffer).map_err(encode_error)?;
    frontend::execute("", 0, &mut buffer).map_err(encode_error)?;
    frontend::sync(&mut buffer);
    Ok(buffer)
}

fn result_columns(body: &RowDescriptionBody) -> Result<Vec<ResultColumn>, DatabaseError> {
    body.fields()
        .map(|field| {
            let type_oid = field.type_oid();
            Ok(ResultColumn {
                name: field.name().to_owned(),
                type_name: postgres_types::known_name(type_oid).map_or_else(|| format!("OID {type_oid}"), str::to_owned),
                type_oid: Some(type_oid),
                source: None,
                source_table_oid: Some(field.table_oid()).filter(|oid| *oid != 0),
                source_column_number: Some(field.column_id()).filter(|number| *number != 0),
            })
        })
        .collect()
        .map_err(parse_error)
}

fn cells(body: &DataRowBody) -> Result<Vec<CellValue>, DatabaseError> {
    let buffer = body.buffer();
    body.ranges()
        .map(|range| {
            Ok(match range {
                Some(range) => CellValue::Text(String::from_utf8_lossy(&buffer[range]).into_owned()),
                None => CellValue::Null,
            })
        })
        .collect()
        .map_err(parse_error)
}

/// The row count of a command tag such as `UPDATE 3`, for the commands whose count means rows changed.
fn affected_rows(tag: &str) -> Option<u64> {
    let mut words = tag.split(' ');
    let command = words.next()?;
    let count = words.next_back()?.parse::<u64>().ok()?;
    matches!(command, "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "COPY").then_some(count)
}

fn server_error(mut fields: ErrorFields<'_>) -> DatabaseError {
    let mut code: Option<String> = None;
    let mut message: Option<String> = None;
    let mut position: Option<usize> = None;
    while let Ok(Some(field)) = fields.next() {
        match field.type_() {
            b'C' => code = Some(String::from_utf8_lossy(field.value_bytes()).into_owned()),
            b'M' => message = Some(String::from_utf8_lossy(field.value_bytes()).into_owned()),
            b'P' => position = std::str::from_utf8(field.value_bytes()).ok().and_then(|value| value.parse().ok()),
            _ => {}
        }
    }
    let kind = if code.as_deref() == Some(QUERY_CANCELED) { ErrorKind::Cancelled } else { ErrorKind::Server };
    let mut error = DatabaseError::new(kind, message.unwrap_or_else(|| "The server reported an error.".to_string()));
    error.code = code;
    error.position = position;
    error
}

fn io_error(error: std::io::Error) -> DatabaseError {
    DatabaseError::new(ErrorKind::ConnectionFailed, error.to_string())
}

fn encode_error(error: std::io::Error) -> DatabaseError {
    DatabaseError::new(ErrorKind::ProtocolViolation, format!("Could not encode a message: {error}"))
}

fn parse_error(error: std::io::Error) -> DatabaseError {
    DatabaseError::new(ErrorKind::ProtocolViolation, format!("Could not read a message from the server: {error}"))
}

fn unexpected_message() -> DatabaseError {
    DatabaseError::new(ErrorKind::ProtocolViolation, "The server sent an unexpected message.")
}

fn unsupported_authentication() -> DatabaseError {
    DatabaseError::new(ErrorKind::ConnectionFailed, "The server asked for an authentication method Juiz does not support.")
}

fn unverified_server() -> DatabaseError {
    DatabaseError::new(
        ErrorKind::InsecureConnection,
        "The server asked for the password in a form that it can read or test, but its certificate is not verified, so another server may be answering in its place. The password was not sent. Choose to verify the certificate, or connect through an SSH or AWS tunnel.",
    )
}

fn unproven_server() -> DatabaseError {
    DatabaseError::new(
        ErrorKind::InsecureConnection,
        "The server did not prove that it knows the password, so Juiz stopped signing in. Another server may be answering in its place.",
    )
}

fn authentication_error(error: std::io::Error) -> DatabaseError {
    DatabaseError::new(ErrorKind::ConnectionFailed, format!("Password authentication failed: {error}"))
}

#[cfg(test)]
mod tests {
    use tokio::io::DuplexStream;

    use super::*;

    const OK: i32 = 0;
    const CLEARTEXT: i32 = 3;
    const MD5: i32 = 5;
    const SASL: i32 = 10;
    const SASL_CONTINUE: i32 = 11;

    fn authentication_request(code: i32, data: &[u8]) -> Vec<u8> {
        let mut message = vec![b'R'];
        message.extend_from_slice(&i32::try_from(8 + data.len()).unwrap().to_be_bytes());
        message.extend_from_slice(&code.to_be_bytes());
        message.extend_from_slice(data);
        message
    }

    fn sasl_request() -> Vec<u8> {
        authentication_request(SASL, b"SCRAM-SHA-256\0\0")
    }

    fn configuration() -> ConnectionConfiguration {
        let mut configuration = ConnectionConfiguration::new(DatabaseKind::PostgreSql, "db", "u");
        configuration.password = Some("secret".into());
        configuration
    }

    fn client(protection: Protection) -> (Wire, DuplexStream) {
        let (client, server) = tokio::io::duplex(4096);
        (Wire::new(Box::new(client), protection), server)
    }

    /// Signs in to a server that sends `messages` whatever the client answers. Returns the outcome and what the
    /// client sent.
    async fn sign_in(protection: Protection, messages: &[Vec<u8>]) -> (Result<(), DatabaseError>, Vec<u8>) {
        let (mut wire, mut server) = client(protection);
        server.write_all(&messages.concat()).await.unwrap();
        let outcome = authenticate(&mut wire, &configuration()).await;
        drop(wire);
        let mut sent = Vec::new();
        server.read_to_end(&mut sent).await.unwrap();
        (outcome, sent)
    }

    #[tokio::test]
    async fn accepts_servers_that_need_no_password() {
        let (outcome, sent) = sign_in(Protection::Exposed, &[authentication_request(OK, b"")]).await;

        assert_eq!(outcome, Ok(()));
        assert!(sent.is_empty());
    }

    #[tokio::test]
    async fn refuses_to_skip_the_server_proof_of_a_scram_sign_in() {
        for shortcut in [
            authentication_request(OK, b""),
            authentication_request(CLEARTEXT, b""),
            authentication_request(MD5, &[1, 2, 3, 4]),
            sasl_request(),
        ] {
            let (outcome, sent) = sign_in(Protection::Trusted, &[sasl_request(), shortcut.clone()]).await;

            assert_eq!(outcome.unwrap_err(), unproven_server(), "{shortcut:?}");
            assert!(!sent.windows(6).any(|window| window == b"secret"));
        }
    }

    #[tokio::test]
    async fn refuses_a_scram_sign_in_that_ends_before_the_server_signature() {
        let (mut wire, mut server) = client(Protection::Trusted);
        let impostor = tokio::spawn(async move {
            server.write_all(&sasl_request()).await.unwrap();
            let mut buffer = vec![0; 1024];
            let count = server.read(&mut buffer).await.unwrap();
            let request = String::from_utf8_lossy(&buffer[..count]).into_owned();
            let nonce = request.rsplit("r=").next().unwrap().to_owned();
            let challenge = format!("r={nonce}server,s=c2FsdHNhbHQ=,i=4096");
            server.write_all(&authentication_request(SASL_CONTINUE, challenge.as_bytes())).await.unwrap();
            let answered = server.read(&mut buffer).await.unwrap();
            server.write_all(&authentication_request(OK, b"")).await.unwrap();
            answered
        });

        assert_eq!(authenticate(&mut wire, &configuration()).await, Err(unproven_server()));
        assert!(impostor.await.unwrap() > 0);
    }

    #[tokio::test]
    async fn sends_a_cleartext_password_only_over_protected_connections() {
        let messages = [authentication_request(CLEARTEXT, b""), authentication_request(OK, b"")];

        for protection in [Protection::Exposed, Protection::Unverified] {
            let (outcome, sent) = sign_in(protection, &messages).await;
            assert_eq!(outcome.unwrap_err().kind, ErrorKind::InsecureConnection, "{protection:?}");
            assert!(sent.is_empty(), "{protection:?}");
        }

        let (outcome, sent) = sign_in(Protection::Trusted, &messages).await;
        assert_eq!(outcome, Ok(()));
        assert!(sent.windows(6).any(|window| window == b"secret"));
    }

    #[tokio::test]
    async fn answers_md5_requests_only_from_servers_that_cannot_be_impostors_on_the_way() {
        let messages = [authentication_request(MD5, &[1, 2, 3, 4]), authentication_request(OK, b"")];

        let (outcome, sent) = sign_in(Protection::Unverified, &messages).await;
        assert_eq!(outcome, Err(unverified_server()));
        assert!(sent.is_empty());

        for protection in [Protection::Exposed, Protection::Trusted] {
            let (outcome, sent) = sign_in(protection, &messages).await;
            assert_eq!(outcome, Ok(()), "{protection:?}");
            assert!(sent.starts_with(b"p"), "{protection:?}");
        }
    }

    #[tokio::test]
    async fn cancelling_fails_once_the_tunnel_is_gone() {
        let route: RouteCheck = std::sync::Arc::new(|| false);
        let canceller = Canceller { configuration: configuration(), process_id: 1, secret_key: 2, route: Some(route) };

        assert_eq!(canceller.cancel().await.unwrap_err().message, "The SSH or AWS tunnel stopped.");
    }

    #[test]
    fn counts_rows_only_for_writes() {
        assert_eq!(affected_rows("INSERT 0 3"), Some(3));
        assert_eq!(affected_rows("UPDATE 0"), Some(0));
        assert_eq!(affected_rows("DELETE 12"), Some(12));
        assert_eq!(affected_rows("MERGE 2"), Some(2));
        assert_eq!(affected_rows("SELECT 5"), None);
        assert_eq!(affected_rows("CREATE TABLE"), None);
        assert_eq!(affected_rows(""), None);
    }
}
