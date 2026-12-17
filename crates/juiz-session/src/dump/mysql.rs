//! MySQL and MariaDB dumps in the layout of mysqldump `--single-transaction`: tables with their rows in
//! multi-row INSERTs, then routines, views, triggers and events.

use std::collections::{HashMap, HashSet};

use juiz_core::{CellValue, ErrorKind, QueryEvent, QueryResult};
use juiz_db::Connection;

use super::literal::{ValueStyle, body_delimiter, mysql_identifier, mysql_string, push_mysql_value, without_definer};
use super::{CancelToken, DumpError, DumpObjectKind, DumpSelection, DumpSummary, DumpableTable, Omission, Output, TransferProgress, comment_line, dependency_order, heading, unless_cancelled};

/// INSERT statements end once they reach about this size, as mysqldump's default `net_buffer_length` does.
const STATEMENT_SIZE: usize = 1024 * 1024;

const HEADER: &str = "\
/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;
/*!40101 SET @OLD_CHARACTER_SET_RESULTS=@@CHARACTER_SET_RESULTS */;
/*!40101 SET @OLD_COLLATION_CONNECTION=@@COLLATION_CONNECTION */;
/*!50503 SET NAMES utf8mb4 */;
/*!40103 SET @OLD_TIME_ZONE=@@TIME_ZONE */;
/*!40103 SET TIME_ZONE='+00:00' */;
/*!40014 SET @OLD_UNIQUE_CHECKS=@@UNIQUE_CHECKS, UNIQUE_CHECKS=0 */;
/*!40014 SET @OLD_FOREIGN_KEY_CHECKS=@@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS=0 */;
/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;
/*!40111 SET @OLD_SQL_NOTES=@@SQL_NOTES, SQL_NOTES=0 */;
";

const FOOTER: &str = "\
/*!40103 SET TIME_ZONE=@OLD_TIME_ZONE */;
/*!40101 SET SQL_MODE=@OLD_SQL_MODE */;
/*!40014 SET FOREIGN_KEY_CHECKS=@OLD_FOREIGN_KEY_CHECKS */;
/*!40014 SET UNIQUE_CHECKS=@OLD_UNIQUE_CHECKS */;
/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;
/*!40101 SET CHARACTER_SET_RESULTS=@OLD_CHARACTER_SET_RESULTS */;
/*!40101 SET COLLATION_CONNECTION=@OLD_COLLATION_CONNECTION */;
/*!40111 SET SQL_NOTES=@OLD_SQL_NOTES */;
";

/// A table, view or sequence of the database.
struct Relation {
    name: String,
    kind: RelationKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RelationKind {
    Table,
    VersionedTable,
    View,
    Sequence,
}

/// A routine, trigger or event, with the statement that creates it.
struct Program {
    kind: &'static str,
    name: String,
    sql_mode: String,
    time_zone: Option<String>,
    create: String,
}

/// The tables, versioned tables and MariaDB sequences of `database`, which a dump writes as tables.
pub(super) async fn dumpable_tables(connection: &Connection, database: &str, cancel: &CancelToken) -> Result<Vec<DumpableTable>, DumpError> {
    Ok(relations(connection, &mysql_string(database), cancel)
        .await?
        .into_iter()
        .filter(|relation| relation.kind != RelationKind::View)
        .map(|relation| DumpableTable { name: relation.name, holds_rows: true })
        .collect())
}

/// The tables, views and sequences of the schema whose string literal is `schema`, by name.
async fn relations(connection: &Connection, schema: &str, cancel: &CancelToken) -> Result<Vec<Relation>, DumpError> {
    Ok(rows(connection, &format!("SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = {schema} ORDER BY TABLE_NAME"), cancel)
        .await?
        .iter()
        .map(|row| Relation {
            name: text(row, 0),
            kind: match text(row, 1).as_str() {
                "VIEW" | "SYSTEM VIEW" => RelationKind::View,
                "SEQUENCE" => RelationKind::Sequence,
                "SYSTEM VERSIONED" => RelationKind::VersionedTable,
                _ => RelationKind::Table,
            },
        })
        .collect())
}

pub(super) async fn dump(
    connection: &Connection,
    database: &str,
    selection: &DumpSelection,
    output: &mut Output,
    progress: &TransferProgress,
    cancel: &CancelToken,
) -> Result<DumpSummary, DumpError> {
    for statement in [
        "SET SESSION sql_mode = ''",
        "SET NAMES utf8mb4",
        "SET SESSION time_zone = '+00:00'",
        "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        "START TRANSACTION WITH CONSISTENT SNAPSHOT",
    ] {
        run(connection, statement, cancel).await?;
    }
    run(connection, &format!("USE {}", mysql_identifier(database)), cancel).await?;
    let schema = mysql_string(database);
    let about = rows(connection, "SELECT VERSION(), DATE_FORMAT(UTC_TIMESTAMP(), '%Y-%m-%d %H:%i:%s'), @@max_allowed_packet", cancel).await?;
    let version = cell(&about, 0, 0);
    let dumped_at = cell(&about, 0, 1);
    let packet_limit = cell(&about, 0, 2).parse::<usize>().unwrap_or(STATEMENT_SIZE * 4);
    let statement_size = STATEMENT_SIZE.min(packet_limit.saturating_sub(16 * 1024)).max(16 * 1024);

    let relations = relations(connection, &schema, cancel).await?;
    let mut columns: HashMap<String, Vec<String>> = HashMap::new();
    for row in rows(connection, &format!("SELECT TABLE_NAME, COLUMN_NAME, EXTRA FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = {schema} ORDER BY TABLE_NAME, ORDINAL_POSITION"), cancel).await? {
        let extra = text(&row, 2).to_ascii_uppercase();
        let computed = ["VIRTUAL GENERATED", "STORED GENERATED", "PERSISTENT GENERATED", "ROW START", "ROW END"].iter().any(|marker| extra.contains(marker));
        if !computed {
            columns.entry(text(&row, 0)).or_default().push(text(&row, 1));
        }
    }

    let mut omissions = vec![Omission { kind: "users and privileges", names: Vec::new() }];
    let versioned: Vec<String> = relations
        .iter()
        .filter(|relation| relation.kind == RelationKind::VersionedTable && selection.table_data.contains(&relation.name))
        .map(|relation| relation.name.clone())
        .collect();
    if !versioned.is_empty() {
        omissions.push(Omission { kind: "history rows of system-versioned tables", names: versioned });
    }
    let mut views = Vec::new();
    if selection.writes_structure(DumpObjectKind::Views) {
        let (read, unreadable) = view_definitions(connection, &relations, cancel).await?;
        views = read;
        if !unreadable.is_empty() {
            omissions.push(Omission { kind: "views whose definition could not be read", names: unreadable });
        }
    }
    let structured_tables: HashSet<&str> =
        relations.iter().filter(|relation| relation.kind != RelationKind::View && selection.table_structure.contains(&relation.name)).map(|relation| relation.name.as_str()).collect();
    let (programs, unreadable, packages) = program_definitions(connection, &schema, selection, &structured_tables, cancel).await?;
    if !unreadable.is_empty() {
        omissions.push(Omission { kind: "routines, triggers and events whose definition could not be read", names: unreadable });
    }
    if !packages.is_empty() {
        omissions.push(Omission { kind: "packages", names: packages });
    }

    output.push_str(&comment_line(&format!("Juiz dump of MySQL database {} (server {version})", mysql_identifier(database))));
    output.push_str(&comment_line(&format!("Dumped at {dumped_at} UTC")));
    output.push_str("-- Not included:\n");
    for omission in &omissions {
        output.push_str(&comment_line(&format!("  {omission}")));
    }
    output.push_str("\n");
    output.push_str(HEADER);

    let mut tables = 0;
    let mut total_rows = 0;
    for relation in relations.iter().filter(|relation| relation.kind != RelationKind::View) {
        let has_structure = structured_tables.contains(relation.name.as_str());
        let has_data = selection.table_data.contains(&relation.name);
        if !has_structure && !has_data {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(DumpError::Cancelled);
        }
        progress.set_object(&relation.name);
        let name = mysql_identifier(&relation.name);
        if has_structure {
            let create = rows(connection, &format!("SHOW CREATE TABLE {name}"), cancel).await?;
            let create = cell(&create, 0, 1);
            output.push_str(&heading(&format!("{} structure for {name}", if relation.kind == RelationKind::Sequence { "Sequence" } else { "Table" })));
            output.push_str(&format!("DROP TABLE IF EXISTS {name};\n{create};\n"));
        }
        if has_data {
            if relation.kind == RelationKind::Sequence {
                let next = rows(connection, &format!("SELECT next_not_cached_value FROM {name}"), cancel).await?;
                output.push_str(&format!("\nSELECT SETVAL({name}, {}, 0);\n", cell(&next, 0, 0)));
            } else if let Some(names) = columns.get(&relation.name) {
                output.push_str(&heading(&format!("Dumping data for table {name}")));
                total_rows += dump_rows(connection, &name, names, statement_size, output, progress, cancel).await?;
            }
        }
        tables += 1;
        output.flush_if_full().await?;
    }

    progress.set_object("");
    for program in programs.iter().filter(|program| program.kind == "PROCEDURE" || program.kind == "FUNCTION") {
        push_program(output, program);
    }
    for (name, create) in &views {
        let name = mysql_identifier(name);
        output.push_str(&heading(&format!("View structure for {name}")));
        output.push_str(&format!("DROP VIEW IF EXISTS {name};\n{};\n", without_definer(create)));
    }
    for program in programs.iter().filter(|program| program.kind == "TRIGGER" || program.kind == "EVENT") {
        push_program(output, program);
    }
    output.push_str("\n");
    output.push_str(FOOTER);
    output.push_str("\n-- Dump completed\n");
    run(connection, "COMMIT", cancel).await?;
    Ok(DumpSummary { tables, rows: total_rows, omissions })
}

/// Streams a table's rows into INSERT statements of about `statement_size` bytes. Returns the number of rows.
async fn dump_rows(
    connection: &Connection,
    table: &str,
    names: &[String],
    statement_size: usize,
    output: &mut Output,
    progress: &TransferProgress,
    cancel: &CancelToken,
) -> Result<u64, DumpError> {
    let column_list = names.iter().map(|name| mysql_identifier(name)).collect::<Vec<_>>().join(",");
    let prefix = format!("INSERT INTO {table} ({column_list}) VALUES ");
    let mut events = connection.stream(&format!("SELECT {column_list} FROM {table}"), None);
    let mut styles: Vec<ValueStyle> = Vec::new();
    let mut statement: Vec<u8> = Vec::new();
    let mut row_text: Vec<u8> = Vec::new();
    let mut count = 0u64;
    while let Some(event) = unless_cancelled(cancel, events.recv()).await? {
        match event? {
            QueryEvent::Columns(columns) => styles = columns.iter().map(|column| ValueStyle::for_type(&column.type_name)).collect(),
            QueryEvent::Rows(batch) => {
                let arrived = batch.len() as u64;
                for row in &batch {
                    row_text.clear();
                    row_text.push(b'(');
                    for (index, value) in row.iter().enumerate() {
                        if index > 0 {
                            row_text.push(b',');
                        }
                        push_mysql_value(&mut row_text, value, styles.get(index).copied().unwrap_or(ValueStyle::Quoted));
                    }
                    row_text.push(b')');
                    if !statement.is_empty() && statement.len() + row_text.len() + 2 > statement_size {
                        statement.extend_from_slice(b";\n");
                        output.push_owned(std::mem::replace(&mut statement, Vec::with_capacity(statement_size + 4096))).await?;
                    }
                    if statement.is_empty() {
                        statement.reserve(statement_size + 4096);
                        statement.extend_from_slice(prefix.as_bytes());
                    } else {
                        statement.push(b',');
                    }
                    statement.extend_from_slice(&row_text);
                }
                count += arrived;
                progress.add_rows(arrived);
            }
            QueryEvent::Completed(_) => {}
        }
    }
    if !statement.is_empty() {
        statement.extend_from_slice(b";\n");
        output.push_owned(statement).await?;
    }
    Ok(count)
}

/// Each view's `CREATE VIEW` statement, ordered so views come after the views they read, and the names of views
/// the server could not show, such as views over dropped tables.
async fn view_definitions(connection: &Connection, relations: &[Relation], cancel: &CancelToken) -> Result<(Vec<(String, String)>, Vec<String>), DumpError> {
    let mut definitions = HashMap::new();
    let mut names = Vec::new();
    let mut unreadable = Vec::new();
    for relation in relations.iter().filter(|relation| relation.kind == RelationKind::View) {
        match unless_cancelled(cancel, connection.query_rows(&format!("SHOW CREATE VIEW {}", mysql_identifier(&relation.name)))).await? {
            Ok(create) => {
                definitions.insert(relation.name.clone(), cell(&create, 0, 1));
                names.push(relation.name.clone());
            }
            Err(error) if error.kind == ErrorKind::Server => unreadable.push(relation.name.clone()),
            Err(error) => return Err(error.into()),
        }
    }
    let dependencies: HashMap<String, Vec<String>> = names
        .iter()
        .map(|name| {
            let create = definitions.get(name).map(String::as_str).unwrap_or_default();
            let body = create.find(" AS ").map_or(create, |position| &create[position..]);
            (name.clone(), names.iter().filter(|other| *other != name && body.contains(&mysql_identifier(other))).cloned().collect())
        })
        .collect();
    let ordered = dependency_order(&names, &dependencies)
        .into_iter()
        .map(|name| {
            let create = definitions.remove(&name).unwrap_or_default();
            (name, create)
        })
        .collect();
    Ok((ordered, unreadable))
}

/// The routines, triggers and events `selection` writes, with their definitions; the names of those whose
/// definition the user may not read; and the names of MariaDB packages. Triggers are those of `structured_tables`.
async fn program_definitions(
    connection: &Connection,
    schema: &str,
    selection: &DumpSelection,
    structured_tables: &HashSet<&str>,
    cancel: &CancelToken,
) -> Result<(Vec<Program>, Vec<String>, Vec<String>), DumpError> {
    let mut listed: Vec<(&'static str, String)> = Vec::new();
    let mut packages = Vec::new();
    if selection.writes_structure(DumpObjectKind::Routines) {
        for row in rows(connection, &format!("SELECT ROUTINE_TYPE, ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {schema} ORDER BY ROUTINE_TYPE DESC, ROUTINE_NAME"), cancel).await? {
            match text(&row, 0).as_str() {
                "PROCEDURE" => listed.push(("PROCEDURE", text(&row, 1))),
                "FUNCTION" => listed.push(("FUNCTION", text(&row, 1))),
                _ => packages.push(text(&row, 1)),
            }
        }
    }
    if selection.writes_structure(DumpObjectKind::Triggers) && !structured_tables.is_empty() {
        let sql = format!("SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {schema} ORDER BY EVENT_OBJECT_TABLE, ACTION_ORDER, TRIGGER_NAME");
        for row in rows(connection, &sql, cancel).await? {
            if structured_tables.contains(text(&row, 1).as_str()) {
                listed.push(("TRIGGER", text(&row, 0)));
            }
        }
    }
    if selection.writes_structure(DumpObjectKind::Events) {
        for row in rows(connection, &format!("SELECT EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {schema} ORDER BY EVENT_NAME"), cancel).await? {
            listed.push(("EVENT", text(&row, 0)));
        }
    }
    packages.dedup();

    let mut programs = Vec::new();
    let mut unreadable = Vec::new();
    for (kind, name) in listed {
        let result = match connection.execute(&format!("SHOW CREATE {kind} {}", mysql_identifier(&name))).await {
            Ok(results) => results.into_iter().find(QueryResult::has_result_set),
            Err(error) if error.kind == ErrorKind::Server => None,
            Err(error) => return Err(error.into()),
        };
        let field = |result: &QueryResult, column: &str| -> Option<String> {
            let index = result.columns.iter().position(|candidate| candidate.name.eq_ignore_ascii_case(column))?;
            result.rows.first()?.get(index)?.text()
        };
        let create_column = match kind {
            "TRIGGER" => "SQL Original Statement",
            "EVENT" => "Create Event",
            "FUNCTION" => "Create Function",
            _ => "Create Procedure",
        };
        match result.as_ref().and_then(|result| field(result, create_column).map(|create| (result, create))) {
            Some((result, create)) => programs.push(Program {
                kind,
                name,
                sql_mode: field(result, "sql_mode").unwrap_or_default(),
                time_zone: (kind == "EVENT").then(|| field(result, "time_zone")).flatten(),
                create,
            }),
            None => unreadable.push(format!("{} {}", kind.to_ascii_lowercase(), name)),
        }
    }
    Ok((programs, unreadable, packages))
}

/// Writes a routine, trigger or event between `DELIMITER` lines, under the `sql_mode` it was created with.
fn push_program(output: &mut Output, program: &Program) {
    let name = mysql_identifier(&program.name);
    let title = format!("{}{}", &program.kind[..1], program.kind[1..].to_ascii_lowercase());
    let create = without_definer(&program.create);
    let delimiter = body_delimiter(&create);
    output.push_str(&heading(&format!("{title} {name}")));
    output.push_str(&format!("DROP {} IF EXISTS {name};\n", program.kind));
    output.push_str(&format!("/*!50003 SET @saved_sql_mode = @@sql_mode */;\n/*!50003 SET sql_mode = {} */;\n", mysql_string(&program.sql_mode)));
    if let Some(time_zone) = &program.time_zone {
        output.push_str(&format!("/*!50106 SET @saved_time_zone = @@time_zone */;\n/*!50106 SET time_zone = {} */;\n", mysql_string(time_zone)));
    }
    output.push_str(&format!("DELIMITER {delimiter}\n{create} {delimiter}\nDELIMITER ;\n"));
    if program.time_zone.is_some() {
        output.push_str("/*!50106 SET time_zone = @saved_time_zone */;\n");
    }
    output.push_str("/*!50003 SET sql_mode = @saved_sql_mode */;\n");
}

async fn run(connection: &Connection, sql: &str, cancel: &CancelToken) -> Result<(), DumpError> {
    unless_cancelled(cancel, connection.execute(sql)).await?.map(|_| ()).map_err(DumpError::Database)
}

async fn rows(connection: &Connection, sql: &str, cancel: &CancelToken) -> Result<Vec<Vec<CellValue>>, DumpError> {
    unless_cancelled(cancel, connection.query_rows(sql)).await?.map_err(DumpError::Database)
}

fn text(row: &[CellValue], index: usize) -> String {
    row.get(index).and_then(CellValue::text).unwrap_or_default()
}

fn cell(rows: &[Vec<CellValue>], row: usize, index: usize) -> String {
    rows.get(row).map(|row| text(row, index)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::super::script::{Item, Splitter};
    use super::*;

    #[tokio::test]
    async fn names_with_line_breaks_add_no_statements() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("dump.sql");
        let mut output = Output::create(&path, TransferProgress::new()).unwrap();
        let program = Program {
            kind: "PROCEDURE",
            name: "p\nCREATE TABLE injected (id INT);\r\n-- ".into(),
            sql_mode: String::new(),
            time_zone: None,
            create: "CREATE PROCEDURE `p`() BEGIN SELECT ';; $$ // ;;;; $$$$ $$$$$$$$'; END".into(),
        };
        push_program(&mut output, &program);
        output.finish().await.unwrap();

        let script = std::fs::read(&path).unwrap();
        let mut splitter = Splitter::new(juiz_core::DatabaseKind::MySql, "shop", true);
        let mut items = Vec::new();
        for line in script.split_inclusive(|byte| *byte == b'\n') {
            splitter.push_line(line, &mut items).unwrap();
        }
        splitter.finish(&mut items);
        let statements: Vec<String> = items
            .into_iter()
            .filter_map(|item| match item {
                Item::Statement { sql, .. } => Some(String::from_utf8(sql).unwrap()),
                _ => None,
            })
            .collect();
        assert_eq!(statements.len(), 5, "{statements:?}");
        assert_eq!(statements[0], format!("DROP PROCEDURE IF EXISTS {}", mysql_identifier(&program.name)));
        assert_eq!(statements[3], program.create);
        assert!(statements.iter().all(|sql| !sql.starts_with("CREATE TABLE")), "{statements:?}");
    }
}
