use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use juiz_core::{DatabaseKind, TlsMode};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use url::Url;

const USER_ENCODED: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b':')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

const HOST_ENCODED: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'\\')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

const PATH_ENCODED: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b';')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

const TLS_OPTIONS: [&str; 4] = ["sslmode", "ssl-mode", "ssl", "tls"];

/// Why a pasted URL could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
}

impl ParseError {
    fn new(message: &str) -> Self {
        Self { message: message.to_string() }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

/// A database URL such as `postgresql://app@db.internal:5432/shop?sslmode=require`.
/// Displayed without the password.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionUrl {
    /// `postgresql`, `postgres`, `mysql` or `mariadb`.
    pub scheme: String,
    pub username: String,
    pub password: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub database: Option<String>,
    pub tls_mode: Option<TlsMode>,
}

impl ConnectionUrl {
    pub fn new(
        scheme: impl Into<String>,
        username: impl Into<String>,
        password: Option<String>,
        host: impl Into<String>,
        port: Option<u16>,
        database: Option<String>,
    ) -> Self {
        Self {
            scheme: scheme.into(),
            username: username.into(),
            password,
            host: host.into(),
            port,
            database,
            tls_mode: None,
        }
    }

    pub fn with_tls_mode(self, tls_mode: TlsMode) -> Self {
        Self { tls_mode: Some(tls_mode), ..self }
    }

    /// The scheme written for an engine: `postgresql`, `mysql` or `mariadb`.
    pub fn scheme_for(kind: DatabaseKind, is_maria_db: bool) -> &'static str {
        match kind {
            DatabaseKind::PostgreSql => "postgresql",
            DatabaseKind::MySql if is_maria_db => "mariadb",
            DatabaseKind::MySql => "mysql",
        }
    }

    pub fn kind(&self) -> DatabaseKind {
        if self.scheme == "postgresql" || self.scheme == "postgres" {
            DatabaseKind::PostgreSql
        } else {
            DatabaseKind::MySql
        }
    }

    pub fn is_maria_db(&self) -> bool {
        self.scheme == "mariadb"
    }

    /// Reads a URL. The scheme decides the engine; `sslmode` (PostgreSQL) or `ssl-mode` (MySQL) sets TLS. A setting
    /// that falls back to plain text, such as `prefer`, requires TLS here; one that is not known is an error.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let url = Url::parse(text.trim())
            .map_err(|_| ParseError::new("This is not a URL. Paste one such as postgresql://user@host:5432/database."))?;
        let scheme = url.scheme().to_ascii_lowercase();
        if !matches!(scheme.as_str(), "postgresql" | "postgres" | "mysql" | "mariadb") {
            return Err(ParseError::new("Use a postgresql://, mysql:// or mariadb:// URL."));
        }
        let host = url.host_str().map(decoded).filter(|host| !host.is_empty());
        let Some(host) = host else {
            return Err(ParseError::new("The URL has no host."));
        };
        let host = match host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')) {
            Some(inner) => inner.to_string(),
            None => host,
        };
        let path = decoded(url.path());
        let database = path.strip_prefix('/').unwrap_or(&path).to_string();
        let options: HashMap<String, String> =
            url.query_pairs().map(|(name, value)| (name.to_lowercase(), value.to_lowercase())).collect();
        let tls_mode = TLS_OPTIONS
            .iter()
            .find_map(|name| options.get(*name))
            .map(|value| tls_mode(value).ok_or_else(|| ParseError::new(&format!("The TLS setting \"{value}\" in the URL is not known."))))
            .transpose()?;
        Ok(Self {
            scheme,
            username: decoded(url.username()),
            password: url.password().map(decoded),
            host,
            port: url.port(),
            database: if database.is_empty() { None } else { Some(database) },
            tls_mode,
        })
    }
}

impl FromStr for ConnectionUrl {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl fmt::Display for ConnectionUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}://", self.scheme)?;
        if !self.username.is_empty() {
            write!(formatter, "{}@", utf8_percent_encode(&self.username, USER_ENCODED))?;
        }
        if self.host.contains(':') {
            write!(formatter, "[{}]", self.host)?;
        } else {
            write!(formatter, "{}", utf8_percent_encode(&self.host, HOST_ENCODED))?;
        }
        if let Some(port) = self.port {
            write!(formatter, ":{port}")?;
        }
        if let Some(database) = self.database.as_deref().filter(|database| !database.is_empty()) {
            write!(formatter, "/{}", utf8_percent_encode(database, PATH_ENCODED))?;
        }
        if let Some(option) = self.tls_mode.and_then(|mode| tls_option(self.kind(), mode)) {
            write!(formatter, "?{option}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for ConnectionUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let password = if self.password.is_some() { "<redacted>" } else { "none" };
        write!(formatter, "{self} tls={:?} password={password}", self.tls_mode)
    }
}

fn decoded(text: &str) -> String {
    percent_decode_str(text).decode_utf8_lossy().into_owned()
}

fn tls_mode(sslmode: &str) -> Option<TlsMode> {
    match sslmode {
        "disable" | "disabled" | "false" => Some(TlsMode::Disabled),
        "require" | "required" | "true" | "prefer" | "preferred" | "allow" => Some(TlsMode::Required),
        "verify-full" | "verify_identity" | "verify-ca" | "verify_ca" => Some(TlsMode::VerifyFull),
        _ => None,
    }
}

fn tls_option(kind: DatabaseKind, mode: TlsMode) -> Option<&'static str> {
    match (kind, mode) {
        (_, TlsMode::Disabled) => None,
        (DatabaseKind::PostgreSql, TlsMode::Required) => Some("sslmode=require"),
        (DatabaseKind::PostgreSql, TlsMode::VerifyFull) => Some("sslmode=verify-full"),
        (DatabaseKind::MySql, TlsMode::Required) => Some("ssl-mode=REQUIRED"),
        (DatabaseKind::MySql, TlsMode::VerifyFull) => Some("ssl-mode=VERIFY_IDENTITY"),
    }
}
