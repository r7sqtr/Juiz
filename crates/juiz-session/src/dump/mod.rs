//! Dumps and restores written in Juiz itself, over the session's own connections: plain SQL files in the
//! style of mysqldump and pg_dump, and restores that stream such files, including ones those tools wrote.

mod literal;
mod mysql;
mod output;
mod pending_file;
mod postgres;
mod restore;
mod script;

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use juiz_core::{DatabaseError, DatabaseKind};
use juiz_db::Connection;
use tokio::sync::Notify;

use crate::DatabaseSession;
use output::Output;
pub use pending_file::PendingFile;

/// Lets the user stop a dump or restore that is running.
#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub(crate) async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// Tables of the dumped database or schema, by their unquoted names: every table, or the ones named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableSet {
    All,
    Only(HashSet<String>),
}

impl TableSet {
    pub fn none() -> Self {
        TableSet::Only(HashSet::new())
    }

    pub fn contains(&self, name: &str) -> bool {
        match self {
            TableSet::All => true,
            TableSet::Only(names) => names.contains(name),
        }
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, TableSet::Only(names) if names.is_empty())
    }
}

/// The kinds of objects besides tables that a dump writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DumpObjectKind {
    /// PostgreSQL enums, composite types and domains, with the extensions the schema uses.
    Types,
    /// PostgreSQL sequences no table of the schema owns. Sequences a table owns go with the table.
    Sequences,
    /// Functions and procedures.
    Routines,
    Views,
    /// Triggers of the tables whose structure is written, and on PostgreSQL of the views when views are written.
    Triggers,
    /// MySQL events.
    Events,
}

impl DumpObjectKind {
    pub const ALL: [DumpObjectKind; 6] =
        [DumpObjectKind::Types, DumpObjectKind::Sequences, DumpObjectKind::Routines, DumpObjectKind::Views, DumpObjectKind::Triggers, DumpObjectKind::Events];

    /// The kinds a dump of a `kind` database writes, in the order the file has them.
    pub fn available(kind: DatabaseKind) -> &'static [DumpObjectKind] {
        match kind {
            DatabaseKind::MySql => &[DumpObjectKind::Views, DumpObjectKind::Routines, DumpObjectKind::Triggers, DumpObjectKind::Events],
            DatabaseKind::PostgreSql => &[DumpObjectKind::Types, DumpObjectKind::Sequences, DumpObjectKind::Routines, DumpObjectKind::Views, DumpObjectKind::Triggers],
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            DumpObjectKind::Types => "Types and extensions",
            DumpObjectKind::Sequences => "Sequences",
            DumpObjectKind::Routines => "Functions and procedures",
            DumpObjectKind::Views => "Views",
            DumpObjectKind::Triggers => "Triggers",
            DumpObjectKind::Events => "Events",
        }
    }

    /// Whether objects of the kind have data of their own: the current values of sequences.
    pub fn has_data(self) -> bool {
        self == DumpObjectKind::Sequences
    }
}

/// What a dump writes: the structure and the rows of each table, and the kinds of other objects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DumpSelection {
    /// Tables whose CREATE TABLE is written, with their indexes, constraints and comments, and on PostgreSQL the
    /// sequences they own.
    pub table_structure: TableSet,
    /// Tables whose rows are written, and on PostgreSQL the values of the sequences they own.
    pub table_data: TableSet,
    /// Kinds of objects whose definitions are written.
    pub object_structure: HashSet<DumpObjectKind>,
    /// Kinds of objects whose data is written; only [`DumpObjectKind::has_data`] kinds have any.
    pub object_data: HashSet<DumpObjectKind>,
}

impl DumpSelection {
    /// Every table's structure and rows, and every other object.
    pub fn everything() -> Self {
        Self { table_structure: TableSet::All, table_data: TableSet::All, object_structure: DumpObjectKind::ALL.into(), object_data: DumpObjectKind::ALL.into() }
    }

    /// Every definition and no data.
    pub fn structure_only() -> Self {
        Self { table_structure: TableSet::All, table_data: TableSet::none(), object_structure: DumpObjectKind::ALL.into(), object_data: HashSet::new() }
    }

    /// Every table's rows and the values of sequences, and no definitions.
    pub fn data_only() -> Self {
        Self { table_structure: TableSet::none(), table_data: TableSet::All, object_structure: HashSet::new(), object_data: DumpObjectKind::ALL.into() }
    }

    pub fn writes_structure(&self, kind: DumpObjectKind) -> bool {
        self.object_structure.contains(&kind)
    }

    pub fn writes_data(&self, kind: DumpObjectKind) -> bool {
        kind.has_data() && self.object_data.contains(&kind)
    }

    fn writes_any_structure(&self) -> bool {
        !self.table_structure.is_empty() || !self.object_structure.is_empty()
    }
}

/// A table a dump can write, listed for choosing what to dump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DumpableTable {
    /// The unquoted name, as [`TableSet`] holds it.
    pub name: String,
    /// Whether the table keeps rows of its own: PostgreSQL partitioned tables keep theirs in their partitions.
    pub holds_rows: bool,
}

/// The database a dump reads or a restore writes, and on PostgreSQL the schema a dump covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DumpTarget {
    pub kind: DatabaseKind,
    pub database: String,
    /// The PostgreSQL schema to dump. Unused on MySQL and by restores.
    pub schema: Option<String>,
}

/// How far a dump or restore has got, updated as it runs and read by the screen.
#[derive(Clone, Default)]
pub struct TransferProgress {
    state: Arc<ProgressState>,
}

#[derive(Default)]
struct ProgressState {
    object: Mutex<String>,
    rows: AtomicU64,
    bytes: AtomicU64,
    total_bytes: AtomicU64,
}

/// A reading of [`TransferProgress`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgressSnapshot {
    /// The table being dumped. Empty for restores.
    pub object: String,
    /// Rows dumped so far.
    pub rows: u64,
    /// Bytes written by a dump, or read from the file by a restore.
    pub bytes: u64,
    /// The size of the file a restore reads. Zero for dumps.
    pub total_bytes: u64,
}

impl TransferProgress {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        ProgressSnapshot {
            object: self.state.object.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            rows: self.state.rows.load(Ordering::Relaxed),
            bytes: self.state.bytes.load(Ordering::Relaxed),
            total_bytes: self.state.total_bytes.load(Ordering::Relaxed),
        }
    }

    fn set_object(&self, name: &str) {
        let mut object = self.state.object.lock().unwrap_or_else(PoisonError::into_inner);
        object.clear();
        object.push_str(name);
    }

    fn add_rows(&self, rows: u64) {
        self.state.rows.fetch_add(rows, Ordering::Relaxed);
    }

    fn add_bytes(&self, bytes: u64) {
        self.state.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn set_bytes(&self, bytes: u64) {
        self.state.bytes.store(bytes, Ordering::Relaxed);
    }

    fn set_total_bytes(&self, bytes: u64) {
        self.state.total_bytes.store(bytes, Ordering::Relaxed);
    }
}

/// Objects a dump leaves out, listed at the top of the file and on the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Omission {
    /// What was left out, as an English plural such as `materialized views`.
    pub kind: &'static str,
    /// The objects' names, when they are known.
    pub names: Vec<String>,
}

impl fmt::Display for Omission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.names.is_empty() {
            return formatter.write_str(self.kind);
        }
        write!(formatter, "{}: {}", self.kind, self.names.join(", "))
    }
}

/// What a finished dump wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DumpReport {
    pub bytes: u64,
    pub tables: usize,
    pub rows: u64,
    pub omissions: Vec<Omission>,
}

/// What a finished restore ran.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub bytes: u64,
    pub statements: u64,
    /// Rows loaded with `COPY ... FROM stdin`.
    pub copied_rows: u64,
}

/// A file a restore cannot read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsupportedFile {
    /// A pg_dump custom-format archive, which starts with `PGDMP`.
    PostgresArchive,
    /// A gzip, bzip2, xz or zstd compressed file.
    Compressed,
}

/// Why a dump or restore did not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DumpError {
    Cancelled,
    /// Reading or writing the file failed.
    Io(String),
    /// Connecting, or a query the dump runs, failed.
    Database(DatabaseError),
    /// A statement of the restored file failed. `line` is where the statement starts, 1-based.
    Statement { line: u64, statement: String, error: DatabaseError },
    /// The restored file is not a plain SQL script.
    UnsupportedFile(UnsupportedFile),
    /// The restored file uses a psql command that cannot be followed, such as `\connect` to another database.
    UnsupportedCommand { line: u64, command: String },
    /// The restored MySQL file selects, creates or drops a database other than the one restored to, or one whose name
    /// cannot be read, in the statement that starts on `line`. Nothing was run.
    OtherDatabase { line: u64, statement: String },
    /// The server is too old for the dump.
    UnsupportedServer(String),
}

impl fmt::Display for DumpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DumpError::Cancelled => formatter.write_str("Cancelled."),
            DumpError::Io(message) | DumpError::UnsupportedServer(message) => formatter.write_str(message),
            DumpError::Database(error) => error.fmt(formatter),
            DumpError::Statement { line, statement, error } => write!(formatter, "Line {line}: {error}\n{statement}"),
            DumpError::UnsupportedFile(UnsupportedFile::PostgresArchive) => formatter.write_str(
                "This is a pg_dump custom-format archive. Only plain SQL files can be restored; convert it with pg_restore --file=dump.sql first.",
            ),
            DumpError::UnsupportedFile(UnsupportedFile::Compressed) => formatter.write_str("The file is compressed. Decompress it to a plain .sql file first."),
            DumpError::UnsupportedCommand { line, command } => write!(formatter, "Line {line}: the psql command {command} cannot be run here."),
            DumpError::OtherDatabase { line, statement } => write!(
                formatter,
                "Line {line}: the file selects, creates or drops a database other than the one restored to, so nothing was restored.\n{statement}"
            ),
        }
    }
}

impl std::error::Error for DumpError {}

impl From<DatabaseError> for DumpError {
    fn from(error: DatabaseError) -> Self {
        DumpError::Database(error)
    }
}

impl From<std::io::Error> for DumpError {
    fn from(error: std::io::Error) -> Self {
        DumpError::Io(error.to_string())
    }
}

/// The kind of file whose first bytes are `head`, when a restore cannot read it.
pub fn unsupported_file(head: &[u8]) -> Option<UnsupportedFile> {
    if head.starts_with(b"PGDMP") {
        return Some(UnsupportedFile::PostgresArchive);
    }
    let compressed: [&[u8]; 4] = [&[0x1F, 0x8B], b"BZh", &[0xFD, b'7', b'z', b'X', b'Z', 0x00], &[0x28, 0xB5, 0x2F, 0xFD]];
    compressed.iter().any(|magic| head.starts_with(magic)).then_some(UnsupportedFile::Compressed)
}

/// Checks the start of `path` with [`unsupported_file`].
pub fn check_restore_file(path: &Path) -> Result<(), DumpError> {
    use std::io::Read;
    let mut head = [0u8; 8];
    let mut file = std::fs::File::open(path)?;
    let mut read = 0;
    while read < head.len() {
        match file.read(&mut head[read..])? {
            0 => break,
            count => read += count,
        }
    }
    match unsupported_file(&head[..read]) {
        Some(kind) => Err(DumpError::UnsupportedFile(kind)),
        None => Ok(()),
    }
}

/// The PostgreSQL schema a dump of `target` covers.
fn dumped_schema(target: &DumpTarget) -> &str {
    target.schema.as_deref().filter(|schema| !schema.is_empty()).unwrap_or("public")
}

/// The tables a dump of `target` can write, read over a new read-only connection of the session.
pub async fn dumpable_tables(session: &DatabaseSession, password: Option<String>, target: &DumpTarget) -> Result<Vec<DumpableTable>, DumpError> {
    let connection = session.open_connection_to(&target.database, password, Some(true)).await?;
    let outcome = dumpable_tables_with(&connection, target).await;
    let _ = connection.close().await;
    outcome
}

/// The tables a dump of `target` can write, read over `connection`, which must be connected to `target.database`.
pub async fn dumpable_tables_with(connection: &Connection, target: &DumpTarget) -> Result<Vec<DumpableTable>, DumpError> {
    let cancel = CancelToken::new();
    match target.kind {
        DatabaseKind::MySql => mysql::dumpable_tables(connection, &target.database, &cancel).await,
        DatabaseKind::PostgreSql => postgres::dumpable_tables(connection, dumped_schema(target), &cancel).await,
    }
}

/// Dumps `target` to `output` over a new connection of the session, through its tunnel if it has one.
/// A failed or cancelled dump leaves no file behind, and one already at `output` as it was.
pub async fn dump(
    session: &DatabaseSession,
    password: Option<String>,
    target: &DumpTarget,
    selection: &DumpSelection,
    output: &Path,
    progress: &TransferProgress,
    cancel: &CancelToken,
) -> Result<DumpReport, DumpError> {
    let connection = session.open_connection_to(&target.database, password, Some(true)).await?;
    let outcome = dump_with(&connection, target, selection, output, progress, cancel).await;
    let _ = connection.close().await;
    outcome
}

/// Dumps `target` over `connection`, which must be connected to `target.database` and used by nothing else.
pub async fn dump_with(
    connection: &Connection,
    target: &DumpTarget,
    selection: &DumpSelection,
    output: &Path,
    progress: &TransferProgress,
    cancel: &CancelToken,
) -> Result<DumpReport, DumpError> {
    if cancel.is_cancelled() {
        return Err(DumpError::Cancelled);
    }
    let mut file = Output::create(output, progress.clone())?;
    let written = match target.kind {
        DatabaseKind::MySql => mysql::dump(connection, &target.database, selection, &mut file, progress, cancel).await,
        DatabaseKind::PostgreSql => postgres::dump(connection, &target.database, dumped_schema(target), selection, &mut file, progress, cancel).await,
    };
    let summary = match written {
        Ok(summary) => summary,
        Err(error) => {
            if error == DumpError::Cancelled {
                let _ = connection.cancel_current_query().await;
            }
            let _ = connection.execute("ROLLBACK").await;
            file.abandon().await;
            return Err(error);
        }
    };
    let bytes = file.finish().await?;
    Ok(DumpReport { bytes, tables: summary.tables, rows: summary.rows, omissions: summary.omissions })
}

/// Runs the plain SQL file `input` against `target.database` over a new connection of the session. PostgreSQL
/// restores run in one transaction and are rolled back when they fail or are cancelled; MySQL restores keep what
/// ran before the failure, or before the cancellation, which first lets the INSERT statements already sent to the
/// server together finish.
pub async fn restore(
    session: &DatabaseSession,
    password: Option<String>,
    target: &DumpTarget,
    input: &Path,
    progress: &TransferProgress,
    cancel: &CancelToken,
) -> Result<RestoreReport, DumpError> {
    check_restore_file(input)?;
    let connection = session.open_connection_to(&target.database, password, Some(false)).await?;
    let outcome = restore_with(&connection, &target.database, input, progress, cancel).await;
    let _ = connection.close().await;
    outcome
}

/// Restores `input` over `connection`, which must be connected to `database` and used by nothing else.
pub async fn restore_with(
    connection: &Connection,
    database: &str,
    input: &Path,
    progress: &TransferProgress,
    cancel: &CancelToken,
) -> Result<RestoreReport, DumpError> {
    check_restore_file(input)?;
    restore::run(connection, database, input, progress, cancel).await
}

/// `text` with a space for every line break and other control character. Names may hold them, and a comment ends at
/// the first one.
fn single_line(text: &str) -> String {
    text.replace(|character: char| character.is_control() || matches!(character, '\u{2028}' | '\u{2029}'), " ")
}

/// A `--` comment holding `text`, which may include names from the database, on one line.
fn comment_line(text: &str) -> String {
    format!("-- {}\n", single_line(text))
}

/// The comment above a part of the dump, set off by empty lines.
fn heading(text: &str) -> String {
    format!("\n--\n{}--\n\n", comment_line(text))
}

/// What a dump of one engine wrote, before the file is closed.
struct DumpSummary {
    tables: usize,
    rows: u64,
    omissions: Vec<Omission>,
}

/// `items` ordered so each comes after the ones it depends on, keeping the given order where dependencies allow.
/// Dependencies on items not in the list are ignored; items in a cycle keep their given order.
fn dependency_order<K: Clone + Eq + Hash>(items: &[K], dependencies: &HashMap<K, Vec<K>>) -> Vec<K> {
    let positions: HashMap<&K, usize> = items.iter().enumerate().map(|(position, item)| (item, position)).collect();
    let mut waiting_on = vec![0usize; items.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); items.len()];
    for (position, item) in items.iter().enumerate() {
        let mut counted = HashSet::new();
        for need in dependencies.get(item).into_iter().flatten() {
            if let Some(&needed) = positions.get(need)
                && needed != position
                && counted.insert(needed)
            {
                waiting_on[position] += 1;
                dependents[needed].push(position);
            }
        }
    }
    let mut ready: BinaryHeap<Reverse<usize>> = (0..items.len()).filter(|&position| waiting_on[position] == 0).map(Reverse).collect();
    let mut placed = vec![false; items.len()];
    let mut ordered = Vec::with_capacity(items.len());
    loop {
        let next = match ready.pop() {
            Some(Reverse(position)) => position,
            None => match placed.iter().position(|done| !done) {
                Some(position) => position,
                None => break,
            },
        };
        if placed[next] {
            continue;
        }
        placed[next] = true;
        ordered.push(items[next].clone());
        for &dependent in &dependents[next] {
            waiting_on[dependent] = waiting_on[dependent].saturating_sub(1);
            if waiting_on[dependent] == 0 && !placed[dependent] {
                ready.push(Reverse(dependent));
            }
        }
    }
    ordered
}

/// Waits for `future` unless the dump or restore is cancelled first.
async fn unless_cancelled<T>(cancel: &CancelToken, future: impl Future<Output = T>) -> Result<T, DumpError> {
    tokio::select! {
        value = future => Ok(value),
        _ = cancel.cancelled() => Err(DumpError::Cancelled),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_files_it_cannot_restore() {
        assert_eq!(unsupported_file(b"PGDMP\x01\x10"), Some(UnsupportedFile::PostgresArchive));
        assert_eq!(unsupported_file(&[0x1F, 0x8B, 0x08]), Some(UnsupportedFile::Compressed));
        assert_eq!(unsupported_file(&[0x28, 0xB5, 0x2F, 0xFD, 0x00]), Some(UnsupportedFile::Compressed));
        assert_eq!(unsupported_file(b"-- MySQL dump"), None);
        assert_eq!(unsupported_file(b""), None);
    }

    #[test]
    fn comments_stay_on_one_line() {
        let name = "a\nSELECT 1;\r\nSELECT 2;\rSELECT 3;\u{0B}\u{85}\u{2028}\u{2029}\0b";
        assert_eq!(comment_line(name), "-- a SELECT 1;  SELECT 2; SELECT 3;     b\n");
        for kind in [DatabaseKind::MySql, DatabaseKind::PostgreSql] {
            let script = format!("{}{}SELECT 4;\n", comment_line(name), heading(&format!("Data for {name}")));
            let mut splitter = script::Splitter::new(kind, "shop", true);
            let mut items = Vec::new();
            for line in script.split_inclusive('\n') {
                splitter.push_line(line.as_bytes(), &mut items).unwrap();
            }
            splitter.finish(&mut items);
            assert_eq!(items, [script::Item::Statement { sql: b"SELECT 4".to_vec(), line: 7 }], "{kind:?}");
        }
    }

    #[test]
    fn dumps_write_names_into_comments_only_through_the_helpers() {
        for source in [include_str!("mysql.rs"), include_str!("postgres.rs")] {
            let code = source.split("#[cfg(test)]").next().unwrap();
            for text in code.lines().filter(|line| !line.trim_start().starts_with("//")).flat_map(|line| line.split('"').skip(1).step_by(2)) {
                assert!(!(text.contains("-- ") && text.contains('{')), "{text}");
            }
        }
    }

    #[test]
    fn selections_name_what_a_dump_writes() {
        let some = TableSet::Only(HashSet::from(["orders".to_string()]));
        assert!(some.contains("orders") && !some.contains("events") && !some.is_empty());
        assert!(TableSet::All.contains("anything") && !TableSet::All.is_empty() && TableSet::none().is_empty());
        let everything = DumpSelection::everything();
        assert!(everything.writes_data(DumpObjectKind::Sequences) && !everything.writes_data(DumpObjectKind::Views));
        assert!(!DumpSelection::data_only().writes_any_structure() && DumpSelection::data_only().writes_data(DumpObjectKind::Sequences));
        assert!(!DumpSelection::structure_only().writes_data(DumpObjectKind::Sequences) && DumpSelection::structure_only().table_data.is_empty());
        assert!(DumpObjectKind::available(DatabaseKind::MySql).contains(&DumpObjectKind::Events));
        assert!(!DumpObjectKind::available(DatabaseKind::PostgreSql).contains(&DumpObjectKind::Events));
    }

    #[test]
    fn orders_items_after_their_dependencies() {
        let items = vec!["a", "b", "c", "d"];
        let dependencies = HashMap::from([("a", vec!["c"]), ("c", vec!["d", "missing"]), ("b", vec!["b"])]);
        assert_eq!(dependency_order(&items, &dependencies), ["b", "d", "c", "a"]);
        let cycle = HashMap::from([("a", vec!["b"]), ("b", vec!["a"])]);
        assert_eq!(dependency_order(&["a", "b", "c"], &cycle), ["c", "a", "b"]);
    }

    #[test]
    fn explains_errors_with_the_line() {
        let error = DumpError::Statement { line: 12, statement: "INSERT INTO t VALUES (1)".into(), error: DatabaseError::new(juiz_core::ErrorKind::Server, "boom") };
        assert_eq!(error.to_string(), "Line 12: boom\nINSERT INTO t VALUES (1)");
        assert_eq!(DumpError::UnsupportedCommand { line: 3, command: "\\i other.sql".into() }.to_string(), "Line 3: the psql command \\i other.sql cannot be run here.");
    }

    #[tokio::test]
    async fn cancelling_wakes_waiters() {
        let cancel = CancelToken::new();
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            stopper.cancel();
        });
        let outcome = unless_cancelled(&cancel, tokio::time::sleep(std::time::Duration::from_secs(30))).await;
        assert_eq!(outcome, Err(DumpError::Cancelled));
    }
}
