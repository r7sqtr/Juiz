//! PostgreSQL dumps of one schema in the layout of pg_dump's plain format, read from the catalog and the
//! `pg_get_*` functions inside one REPEATABLE READ transaction, with table data streamed by `COPY ... TO STDOUT`.

use std::collections::{HashMap, HashSet};

use juiz_core::CellValue;
use juiz_db::Connection;

use super::literal::postgres_string;
use super::{CancelToken, DumpError, DumpObjectKind, DumpSelection, DumpSummary, DumpableTable, Omission, Output, TransferProgress, comment_line, dependency_order, heading, unless_cancelled};

/// The oldest server whose catalog the dump reads: `prokind`, `conparentid` and stored partitions.
const OLDEST_SERVER: i64 = 110_000;

const SETTINGS: &str = "\
SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;
";

struct Table {
    oid: String,
    /// The name qualified with the schema and quoted where needed, as statements use it.
    name: String,
    /// The unquoted name, as [`super::TableSet`] holds it.
    relname: String,
    kind: String,
    unlogged: bool,
    is_partition: bool,
    parent_oids: Vec<String>,
    parents: Option<String>,
    bound: Option<String>,
    partition_key: Option<String>,
    options: Option<String>,
}

impl Table {
    fn is_partitioned(&self) -> bool {
        self.kind == "p"
    }

    /// `ALTER TABLE ONLY` for plain tables; partitioned tables need the change to reach their partitions.
    fn alter(&self) -> String {
        if self.is_partitioned() { format!("ALTER TABLE {}", self.name) } else { format!("ALTER TABLE ONLY {}", self.name) }
    }
}

struct Column {
    number: String,
    name: String,
    type_name: String,
    not_null: bool,
    default: Option<String>,
    identity: String,
    generated: String,
    collation: Option<String>,
    local: bool,
}

struct Sequence {
    oid: String,
    name: String,
    type_name: String,
    start: String,
    increment: String,
    minimum: String,
    maximum: String,
    cache: String,
    cycle: bool,
    owned_by: Option<String>,
    identity_of: Option<String>,
    /// The OID of the table that owns the sequence through a serial or identity column.
    owner_oid: Option<String>,
}

impl Sequence {
    fn options(&self) -> String {
        format!(
            "START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {} CACHE {}{}",
            self.start,
            self.increment,
            self.minimum,
            self.maximum,
            self.cache,
            if self.cycle { " CYCLE" } else { "" }
        )
    }
}

struct Constraint {
    table_oid: String,
    name: String,
    kind: String,
    definition: String,
    validated: bool,
}

/// The tables of `schema` a dump writes: plain and partitioned tables, partitions included.
pub(super) async fn dumpable_tables(connection: &Connection, schema: &str, cancel: &CancelToken) -> Result<Vec<DumpableTable>, DumpError> {
    let name = connection.dialect().string_literal(schema);
    let found = rows(connection, &format!("SELECT n.oid, pg_catalog.current_setting('server_version_num')::integer FROM pg_catalog.pg_namespace n WHERE n.nspname = {name}"), cancel).await?;
    if found.is_empty() {
        return Err(missing_schema(schema));
    }
    let namespace = cell(&found, 0, 0);
    let version = cell(&found, 0, 1).parse::<i64>().unwrap_or(0);
    let catalog = Catalog { connection, namespace: &namespace, version, cancel };
    Ok(catalog.tables().await?.into_iter().map(|table| DumpableTable { holds_rows: !table.is_partitioned(), name: table.relname }).collect())
}

fn missing_schema(schema: &str) -> DumpError {
    DumpError::Database(juiz_core::DatabaseError::new(juiz_core::ErrorKind::Server, format!("The schema \"{schema}\" does not exist.")))
}

pub(super) async fn dump(
    connection: &Connection,
    database: &str,
    schema: &str,
    selection: &DumpSelection,
    output: &mut Output,
    progress: &TransferProgress,
    cancel: &CancelToken,
) -> Result<DumpSummary, DumpError> {
    let version = cell(&rows(connection, "SELECT pg_catalog.current_setting('server_version_num')::integer", cancel).await?, 0, 0).parse::<i64>().unwrap_or(0);
    if version < OLDEST_SERVER {
        return Err(DumpError::UnsupportedServer("Dumps need PostgreSQL 11 or later.".into()));
    }
    for statement in [
        "SELECT pg_catalog.set_config('search_path', '', false)",
        "SET standard_conforming_strings = on",
        "SET extra_float_digits = 3",
        "SET DateStyle = ISO",
        "SET IntervalStyle = postgres",
        "SET statement_timeout = 0",
        "SET idle_in_transaction_session_timeout = 0",
        "BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY",
    ] {
        run(connection, statement, cancel).await?;
    }
    let about = rows(
        connection,
        &format!(
            "SELECT n.oid, format('%I', n.nspname), current_setting('server_version'), to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') FROM pg_namespace n WHERE n.nspname = {}",
            postgres_string(schema)
        ),
        cancel,
    )
    .await?;
    if about.is_empty() {
        return Err(missing_schema(schema));
    }
    let namespace = cell(&about, 0, 0);
    let schema_name = cell(&about, 0, 1);
    let server = cell(&about, 0, 2);
    let dumped_at = cell(&about, 0, 3);
    let catalog = Catalog { connection, namespace: &namespace, version, cancel };

    let tables = catalog.tables().await?;
    let mut columns = catalog.columns().await?;
    let sequences = catalog.sequences().await?;
    let constraints = catalog.constraints().await?;
    let omissions = catalog.omissions().await?;
    let structured: HashSet<&str> = tables.iter().filter(|table| selection.table_structure.contains(&table.relname)).map(|table| table.oid.as_str()).collect();
    let copied: HashSet<&str> = tables.iter().filter(|table| !table.is_partitioned() && selection.table_data.contains(&table.relname)).map(|table| table.oid.as_str()).collect();
    let written: Vec<&Table> = tables.iter().filter(|table| structured.contains(table.oid.as_str()) || copied.contains(table.oid.as_str())).collect();
    for names in written.chunks(200) {
        let list = names.iter().map(|table| table.name.as_str()).collect::<Vec<_>>().join(", ");
        run(connection, &format!("LOCK TABLE {list} IN ACCESS SHARE MODE"), cancel).await?;
    }
    let sequence_structure = |sequence: &Sequence| match owning_table(sequence, &tables) {
        Some(table) => structured.contains(table),
        None => selection.writes_structure(DumpObjectKind::Sequences),
    };
    let sequence_data = |sequence: &Sequence| match owning_table(sequence, &tables) {
        Some(table) => copied.contains(table),
        None => selection.writes_data(DumpObjectKind::Sequences),
    };
    let writes_views = selection.writes_structure(DumpObjectKind::Views);
    let writes_triggers = selection.writes_structure(DumpObjectKind::Triggers);

    output.push_str("--\n-- PostgreSQL database dump\n--\n\n");
    output.push_str(&comment_line(&format!("Juiz dump of schema {schema_name} in database {} (server {server})", quoted_name(database))));
    output.push_str(&comment_line(&format!("Dumped at {dumped_at} UTC")));
    output.push_str(&comment_line("Not included:"));
    for omission in &omissions {
        output.push_str(&comment_line(&format!("  {omission}")));
    }
    output.push_str("\n");
    output.push_str(SETTINGS);

    let identity_sequences: HashMap<&str, &Sequence> = sequences.iter().filter_map(|sequence| sequence.identity_of.as_deref().map(|key| (key, sequence))).collect();
    if selection.writes_any_structure() {
        output.push_str(&format!("\nCREATE SCHEMA IF NOT EXISTS {schema_name};\n"));
    }
    if selection.writes_structure(DumpObjectKind::Types) {
        for (extension, extension_schema, outside) in catalog.extensions().await? {
            if outside {
                output.push_str(&format!("\nCREATE SCHEMA IF NOT EXISTS {extension_schema};\n"));
            }
            output.push_str(&format!("\nCREATE EXTENSION IF NOT EXISTS {extension} WITH SCHEMA {extension_schema};\n"));
        }
        for statement in catalog.types().await? {
            output.push_str(&format!("\n{statement}\n"));
        }
    }
    for sequence in sequences.iter().filter(|sequence| sequence.identity_of.is_none() && sequence_structure(sequence)) {
        output.push_str(&format!("\nCREATE SEQUENCE {} AS {} {};\n", sequence.name, sequence.type_name, sequence.options()));
    }
    let functions = if selection.writes_structure(DumpObjectKind::Routines) { catalog.functions().await? } else { Vec::new() };
    for (definition, _) in functions.iter().filter(|(_, late)| !late) {
        output.push_str(&format!("\n{};\n", definition.trim_end()));
    }
    let order: Vec<String> = tables.iter().filter(|table| structured.contains(table.oid.as_str())).map(|table| table.oid.clone()).collect();
    let parents: HashMap<String, Vec<String>> = tables.iter().map(|table| (table.oid.clone(), table.parent_oids.clone())).collect();
    let by_oid: HashMap<&str, &Table> = tables.iter().map(|table| (table.oid.as_str(), table)).collect();
    for oid in dependency_order(&order, &parents) {
        let Some(table) = by_oid.get(oid.as_str()) else {
            continue;
        };
        let table_columns = columns.remove(&table.oid).unwrap_or_default();
        let checks: Vec<&Constraint> = constraints.iter().filter(|constraint| constraint.table_oid == table.oid && constraint.kind == "c" && constraint.validated && !table.is_partition).collect();
        output.push_str(&format!("\n{}\n", create_table(table, &table_columns, &checks, &identity_sequences)));
        columns.insert(table.oid.clone(), table_columns);
        output.flush_if_full().await?;
    }
    for sequence in sequences.iter().filter(|sequence| sequence.identity_of.is_none() && sequence_structure(sequence)) {
        if let Some(owner) = &sequence.owned_by {
            output.push_str(&format!("\nALTER SEQUENCE {} OWNED BY {owner};\n", sequence.name));
        }
    }
    if writes_views {
        for (name, definition, options) in catalog.views().await? {
            let with = options.map(|options| format!(" WITH ({options})")).unwrap_or_default();
            output.push_str(&format!("\nCREATE VIEW {name}{with} AS\n{}\n", terminated(&definition)));
        }
    }
    for (definition, _) in functions.iter().filter(|(_, late)| *late) {
        output.push_str(&format!("\n{};\n", definition.trim_end()));
    }

    let mut total_rows = 0;
    for table in tables.iter().filter(|table| copied.contains(table.oid.as_str())) {
        if cancel.is_cancelled() {
            return Err(DumpError::Cancelled);
        }
        progress.set_object(&table.name);
        let names: Vec<&str> = columns.get(&table.oid).map(|columns| columns.iter().filter(|column| column.generated.is_empty()).map(|column| column.name.as_str()).collect()).unwrap_or_default();
        let list = if names.is_empty() { String::new() } else { format!(" ({})", names.join(", ")) };
        output.push_str(&heading(&format!("Data for {}", table.name)));
        output.push_str(&format!("COPY {}{list} FROM stdin;\n", table.name));
        total_rows += copy_rows(connection, &format!("COPY {}{list} TO STDOUT", table.name), output, progress, cancel).await?;
        output.push_str("\\.\n");
    }
    progress.set_object("");
    for sequence in sequences.iter().filter(|sequence| sequence_data(sequence)) {
        let state = rows(connection, &format!("SELECT last_value, is_called FROM {}", sequence.name), cancel).await?;
        output.push_str(&format!(
            "\nSELECT pg_catalog.setval({}, {}, {});\n",
            postgres_string(&sequence.name),
            cell(&state, 0, 0),
            if cell(&state, 0, 1) == "t" { "true" } else { "false" }
        ));
    }

    if !structured.is_empty() {
        let post_data: [fn(&Constraint, &Table) -> bool; 2] = [
            |constraint: &Constraint, _: &Table| matches!(constraint.kind.as_str(), "p" | "u" | "x"),
            |constraint: &Constraint, table: &Table| constraint.kind == "c" && (!constraint.validated || table.is_partition),
        ];
        for belongs in post_data {
            for constraint in &constraints {
                if let Some(table) = by_oid.get(constraint.table_oid.as_str()).filter(|table| structured.contains(table.oid.as_str()))
                    && belongs(constraint, table)
                {
                    output.push_str(&format!("\n{}\n    ADD CONSTRAINT {} {};\n", table.alter(), constraint.name, constraint.definition));
                }
            }
        }
        for (table_oid, definition, partitioned) in catalog.indexes().await? {
            if !structured.contains(table_oid.as_str()) {
                continue;
            }
            let definition = if partitioned { definition.replacen(" ON ONLY ", " ON ", 1) } else { definition };
            output.push_str(&format!("\n{};\n", definition));
        }
        for constraint in constraints.iter().filter(|constraint| constraint.kind == "f") {
            if let Some(table) = by_oid.get(constraint.table_oid.as_str()).filter(|table| structured.contains(table.oid.as_str())) {
                output.push_str(&format!("\n{}\n    ADD CONSTRAINT {} {};\n", table.alter(), constraint.name, constraint.definition));
            }
        }
    }
    if writes_triggers && (!structured.is_empty() || writes_views) {
        for trigger in catalog.triggers().await? {
            let written = if trigger.on_view { writes_views } else { structured.contains(trigger.relation_oid.as_str()) };
            if !written {
                continue;
            }
            output.push_str(&format!("\n{};\n", trigger.definition));
            let state = match trigger.enabled.as_str() {
                "D" => Some("DISABLE TRIGGER"),
                "A" => Some("ENABLE ALWAYS TRIGGER"),
                "R" => Some("ENABLE REPLICA TRIGGER"),
                _ => None,
            };
            if let Some(state) = state {
                output.push_str(&format!("ALTER TABLE {} {state} {};\n", trigger.relation, trigger.name));
            }
        }
    }
    if selection.writes_any_structure() {
        let written_sequences: HashSet<&str> = sequences.iter().filter(|sequence| sequence_structure(sequence)).map(|sequence| sequence.oid.as_str()).collect();
        let comment_written = |owner: &CommentOwner, oid: &str| match owner {
            CommentOwner::Schema => true,
            CommentOwner::Table => structured.contains(oid),
            CommentOwner::View => writes_views,
            CommentOwner::Sequence => written_sequences.contains(oid),
            CommentOwner::Routine => selection.writes_structure(DumpObjectKind::Routines),
            CommentOwner::Type => selection.writes_structure(DumpObjectKind::Types),
            CommentOwner::TableTrigger => writes_triggers && structured.contains(oid),
            CommentOwner::ViewTrigger => writes_triggers && writes_views,
        };
        let comments: Vec<String> = catalog.comments().await?.into_iter().filter(|(_, owner, oid)| comment_written(owner, oid)).map(|(comment, _, _)| comment).collect();
        if !comments.is_empty() {
            output.push_str("\n");
            for comment in comments {
                output.push_str(&format!("{comment}\n"));
            }
        }
    }
    output.push_str("\n--\n-- PostgreSQL database dump complete\n--\n");
    run(connection, "COMMIT", cancel).await?;
    let dumped_tables = written.iter().filter(|table| !table.is_partitioned()).count();
    Ok(DumpSummary { tables: dumped_tables, rows: total_rows, omissions })
}

/// The OID of the table of `tables` that owns `sequence`, if one does. A sequence owned by a table of another
/// schema counts as one no table owns.
fn owning_table<'a>(sequence: &'a Sequence, tables: &[Table]) -> Option<&'a str> {
    sequence.owner_oid.as_deref().filter(|oid| tables.iter().any(|table| table.oid == *oid))
}

/// Streams one table's `COPY ... TO STDOUT` into the file. Returns the number of rows.
async fn copy_rows(connection: &Connection, sql: &str, output: &mut Output, progress: &TransferProgress, cancel: &CancelToken) -> Result<u64, DumpError> {
    let mut chunks = connection.copy_out(sql);
    let mut count = 0u64;
    while let Some(chunk) = unless_cancelled(cancel, chunks.recv()).await? {
        let chunk = chunk?;
        let rows = chunk.iter().filter(|&&byte| byte == b'\n').count() as u64;
        output.push_owned(chunk).await?;
        count += rows;
        progress.add_rows(rows);
    }
    Ok(count)
}

fn create_table(table: &Table, columns: &[Column], checks: &[&Constraint], identity_sequences: &HashMap<&str, &Sequence>) -> String {
    let persistence = if table.unlogged { "UNLOGGED " } else { "" };
    let mut sql = format!("CREATE {persistence}TABLE {}", table.name);
    if table.is_partition {
        sql.push_str(&format!(" PARTITION OF {} {}", table.parents.as_deref().unwrap_or_default(), table.bound.as_deref().unwrap_or_default()));
    } else {
        let inherits = table.parents.is_some();
        let mut lines: Vec<String> =
            columns.iter().filter(|column| column.local || !inherits).map(|column| column_definition(table, column, identity_sequences)).collect();
        lines.extend(checks.iter().map(|constraint| format!("CONSTRAINT {} {}", constraint.name, constraint.definition)));
        if lines.is_empty() {
            sql.push_str(" (\n)");
        } else {
            sql.push_str(&format!(" (\n    {}\n)", lines.join(",\n    ")));
        }
        if let Some(parents) = &table.parents {
            sql.push_str(&format!("\nINHERITS ({parents})"));
        }
    }
    if let Some(key) = &table.partition_key {
        sql.push_str(&format!("\nPARTITION BY {key}"));
    }
    if let Some(options) = &table.options {
        sql.push_str(&format!("\nWITH ({options})"));
    }
    sql.push(';');
    sql
}

fn column_definition(table: &Table, column: &Column, identity_sequences: &HashMap<&str, &Sequence>) -> String {
    let mut definition = format!("{} {}", column.name, column.type_name);
    if let Some(collation) = &column.collation {
        definition.push_str(&format!(" COLLATE {collation}"));
    }
    match (column.generated.as_str(), &column.default) {
        ("s", Some(expression)) => definition.push_str(&format!(" GENERATED ALWAYS AS ({expression}) STORED")),
        ("v", Some(expression)) => definition.push_str(&format!(" GENERATED ALWAYS AS ({expression}) VIRTUAL")),
        (_, Some(default)) => definition.push_str(&format!(" DEFAULT {default}")),
        _ => {}
    }
    if matches!(column.identity.as_str(), "a" | "d") {
        let kind = if column.identity == "a" { "ALWAYS" } else { "BY DEFAULT" };
        definition.push_str(&format!(" GENERATED {kind} AS IDENTITY"));
        if let Some(sequence) = identity_sequences.get(format!("{}:{}", table.oid, column.number).as_str()) {
            definition.push_str(&format!(" (SEQUENCE NAME {} {})", sequence.name, sequence.options()));
        }
    }
    if column.not_null {
        definition.push_str(" NOT NULL");
    }
    definition
}

/// A trigger on a table or view of the schema.
struct Trigger {
    /// The table or view, qualified and quoted.
    relation: String,
    relation_oid: String,
    on_view: bool,
    /// `pg_get_triggerdef`.
    definition: String,
    name: String,
    /// `pg_trigger.tgenabled`.
    enabled: String,
}

/// What a comment is on, which decides whether the dump writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommentOwner {
    Schema,
    /// A table, or a column, constraint or index of one.
    Table,
    /// A view or a column of one.
    View,
    Sequence,
    Routine,
    Type,
    TableTrigger,
    ViewTrigger,
}

impl CommentOwner {
    fn parse(tag: &str) -> Option<Self> {
        Some(match tag {
            "schema" => CommentOwner::Schema,
            "table" => CommentOwner::Table,
            "view" => CommentOwner::View,
            "sequence" => CommentOwner::Sequence,
            "routine" => CommentOwner::Routine,
            "type" => CommentOwner::Type,
            "table_trigger" => CommentOwner::TableTrigger,
            "view_trigger" => CommentOwner::ViewTrigger,
            _ => return None,
        })
    }
}

/// Reads the schema's objects from the catalog, inside the dump's transaction.
struct Catalog<'a> {
    connection: &'a Connection,
    namespace: &'a str,
    version: i64,
    cancel: &'a CancelToken,
}

impl Catalog<'_> {
    async fn query(&self, sql: &str) -> Result<Vec<Vec<CellValue>>, DumpError> {
        rows(self.connection, sql, self.cancel).await
    }

    async fn tables(&self) -> Result<Vec<Table>, DumpError> {
        let sql = tables_sql(self.namespace);
        Ok(self
            .query(&sql)
            .await?
            .iter()
            .map(|row| Table {
                oid: text(row, 0),
                name: text(row, 1),
                relname: text(row, 10),
                kind: text(row, 2),
                unlogged: flag(row, 3),
                is_partition: flag(row, 4),
                parent_oids: optional(row, 5).map(|oids| oids.split(',').map(str::to_string).collect()).unwrap_or_default(),
                parents: optional(row, 6),
                bound: optional(row, 7),
                partition_key: optional(row, 8),
                options: optional(row, 9),
            })
            .collect())
    }

    /// Each table's columns by table OID, in column order.
    async fn columns(&self) -> Result<HashMap<String, Vec<Column>>, DumpError> {
        let generated = if self.version >= 120_000 { "a.attgenerated" } else { "''" };
        let sql = format!(
            "SELECT a.attrelid, quote_ident(a.attname), format_type(a.atttypid, a.atttypmod), a.attnotnull, \
               pg_get_expr(d.adbin, d.adrelid), a.attidentity, {generated}, \
               CASE WHEN a.attcollation <> 0 AND a.attcollation <> t.typcollation THEN \
                 (SELECT format('%I.%I', cn.nspname, co.collname) FROM pg_collation co JOIN pg_namespace cn ON cn.oid = co.collnamespace WHERE co.oid = a.attcollation) END, \
               a.attislocal, a.attnum \
             FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_type t ON t.oid = a.atttypid \
               LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE c.relnamespace = {} AND c.relkind IN ('r', 'p') AND a.attnum > 0 AND NOT a.attisdropped \
             ORDER BY a.attrelid, a.attnum",
            self.namespace
        );
        let mut columns: HashMap<String, Vec<Column>> = HashMap::new();
        for row in self.query(&sql).await? {
            columns.entry(text(&row, 0)).or_default().push(Column {
                number: text(&row, 9),
                name: text(&row, 1),
                type_name: text(&row, 2),
                not_null: flag(&row, 3),
                default: optional(&row, 4),
                identity: text(&row, 5),
                generated: text(&row, 6),
                collation: optional(&row, 7),
                local: flag(&row, 8),
            });
        }
        Ok(columns)
    }

    async fn sequences(&self) -> Result<Vec<Sequence>, DumpError> {
        let sql = format!(
            "SELECT format('%I.%I', n.nspname, c.relname), format_type(s.seqtypid, NULL), s.seqstart, s.seqincrement, s.seqmin, s.seqmax, s.seqcache, s.seqcycle, \
               (SELECT format('%I.%I.%I', tn.nspname, tc.relname, a.attname) FROM pg_depend d JOIN pg_class tc ON tc.oid = d.refobjid \
                  JOIN pg_namespace tn ON tn.oid = tc.relnamespace JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid \
                  WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.refclassid = 'pg_class'::regclass AND d.deptype = 'a' LIMIT 1), \
               (SELECT d.refobjid::text || ':' || d.refobjsubid::text FROM pg_depend d \
                  WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.refclassid = 'pg_class'::regclass AND d.deptype = 'i' LIMIT 1), \
               (SELECT d.refobjid::text FROM pg_depend d \
                  WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.refclassid = 'pg_class'::regclass AND d.deptype IN ('a', 'i') LIMIT 1), \
               c.oid \
             FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relnamespace = {} AND {} \
             ORDER BY c.relname",
            self.namespace,
            not_extension_member("pg_class", "c.oid")
        );
        Ok(self
            .query(&sql)
            .await?
            .iter()
            .map(|row| Sequence {
                oid: text(row, 11),
                name: text(row, 0),
                type_name: text(row, 1),
                start: text(row, 2),
                increment: text(row, 3),
                minimum: text(row, 4),
                maximum: text(row, 5),
                cache: text(row, 6),
                cycle: flag(row, 7),
                owned_by: optional(row, 8),
                identity_of: optional(row, 9),
                owner_oid: optional(row, 10),
            })
            .collect())
    }

    async fn constraints(&self) -> Result<Vec<Constraint>, DumpError> {
        let sql = format!(
            "SELECT con.conrelid, quote_ident(con.conname), con.contype, pg_get_constraintdef(con.oid), con.convalidated \
             FROM pg_constraint con JOIN pg_class c ON c.oid = con.conrelid \
             WHERE c.relnamespace = {} AND c.relkind IN ('r', 'p') AND con.contype IN ('p', 'u', 'c', 'f', 'x') AND con.conislocal AND con.conparentid = 0 \
             ORDER BY c.relname, con.conname",
            self.namespace
        );
        Ok(self
            .query(&sql)
            .await?
            .iter()
            .map(|row| Constraint { table_oid: text(row, 0), name: text(row, 1), kind: text(row, 2), definition: text(row, 3), validated: flag(row, 4) })
            .collect())
    }

    /// Extensions the schema's tables use or that live in the schema, with their schema and whether it is
    /// another schema than the dumped one.
    async fn extensions(&self) -> Result<Vec<(String, String, bool)>, DumpError> {
        let namespace = self.namespace;
        let sql = format!(
            "SELECT quote_ident(e.extname), quote_ident(n.nspname), e.extnamespace <> {namespace} AND n.nspname <> 'public' \
             FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace \
             WHERE e.extname <> 'plpgsql' AND (e.extnamespace = {namespace} \
               OR EXISTS (SELECT 1 FROM pg_depend x JOIN pg_type t ON t.oid = x.objid JOIN pg_attribute a ON a.atttypid IN (t.oid, t.typarray) \
                   JOIN pg_class c ON c.oid = a.attrelid \
                   WHERE x.classid = 'pg_type'::regclass AND x.refclassid = 'pg_extension'::regclass AND x.refobjid = e.oid AND x.deptype = 'e' \
                     AND c.relnamespace = {namespace} AND a.attnum > 0 AND NOT a.attisdropped) \
               OR EXISTS (SELECT 1 FROM pg_depend x JOIN pg_depend f ON f.classid = 'pg_proc'::regclass AND f.objid = x.refobjid \
                   JOIN pg_attrdef ad ON ad.oid = x.objid JOIN pg_class c ON c.oid = ad.adrelid \
                   WHERE x.classid = 'pg_attrdef'::regclass AND x.refclassid = 'pg_proc'::regclass \
                     AND f.refclassid = 'pg_extension'::regclass AND f.refobjid = e.oid AND f.deptype = 'e' AND c.relnamespace = {namespace})) \
             ORDER BY e.extname"
        );
        Ok(self.query(&sql).await?.iter().map(|row| (text(row, 0), text(row, 1), flag(row, 2))).collect())
    }

    /// `CREATE TYPE` and `CREATE DOMAIN` statements for enums, composite types and domains, in creation order.
    async fn types(&self) -> Result<Vec<String>, DumpError> {
        let sql = format!(
            "SELECT t.typtype, format('%I.%I', n.nspname, t.typname), \
               CASE t.typtype \
                 WHEN 'e' THEN (SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid) \
                 WHEN 'c' THEN (SELECT string_agg(format('%I %s', a.attname, format_type(a.atttypid, a.atttypmod)), ', ' ORDER BY a.attnum) \
                                FROM pg_attribute a WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped) \
                 ELSE format_type(t.typbasetype, t.typtypmod) END, \
               t.typnotnull, t.typdefault, \
               (SELECT string_agg(format('CONSTRAINT %I %s', con.conname, pg_get_constraintdef(con.oid)), ' ' ORDER BY con.conname) \
                  FROM pg_constraint con WHERE con.contypid = t.oid AND con.contype = 'c'), \
               CASE WHEN t.typtype = 'd' AND t.typcollation <> 0 AND t.typcollation <> (SELECT b.typcollation FROM pg_type b WHERE b.oid = t.typbasetype) THEN \
                 (SELECT format('%I.%I', cn.nspname, co.collname) FROM pg_collation co JOIN pg_namespace cn ON cn.oid = co.collnamespace WHERE co.oid = t.typcollation) END \
             FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
             WHERE t.typnamespace = {} AND {} \
               AND (t.typtype IN ('e', 'd') OR (t.typtype = 'c' AND (SELECT r.relkind FROM pg_class r WHERE r.oid = t.typrelid) = 'c')) \
             ORDER BY t.oid",
            self.namespace,
            not_extension_member("pg_type", "t.oid")
        );
        Ok(self
            .query(&sql)
            .await?
            .iter()
            .map(|row| {
                let name = text(row, 1);
                let body = text(row, 2);
                match text(row, 0).as_str() {
                    "e" => format!("CREATE TYPE {name} AS ENUM ({body});"),
                    "c" => format!("CREATE TYPE {name} AS ({body});"),
                    _ => {
                        let mut domain = format!("CREATE DOMAIN {name} AS {body}");
                        if let Some(collation) = optional(row, 6) {
                            domain.push_str(&format!(" COLLATE {collation}"));
                        }
                        if let Some(default) = optional(row, 4) {
                            domain.push_str(&format!(" DEFAULT {default}"));
                        }
                        if flag(row, 3) {
                            domain.push_str(" NOT NULL");
                        }
                        if let Some(checks) = optional(row, 5) {
                            domain.push_str(&format!(" {checks}"));
                        }
                        domain.push(';');
                        domain
                    }
                }
            })
            .collect())
    }

    /// Functions and procedures with `pg_get_functiondef`, and whether each must wait until tables and views
    /// exist: SQL-standard bodies are checked when created, and signatures may use a table's row type.
    async fn functions(&self) -> Result<Vec<(String, bool)>, DumpError> {
        let atomic = if self.version >= 140_000 { "p.prosqlbody IS NOT NULL" } else { "false" };
        let sql = format!(
            "SELECT pg_get_functiondef(p.oid), {atomic} OR EXISTS ( \
               SELECT 1 FROM pg_depend d JOIN pg_type t ON t.oid = d.refobjid \
                 JOIN pg_class r ON r.oid IN (t.typrelid, (SELECT e.typrelid FROM pg_type e WHERE e.oid = t.typelem)) \
               WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.refclassid = 'pg_type'::regclass AND r.relkind IN ('r', 'p', 'v', 'm', 'f')) \
             FROM pg_proc p WHERE p.pronamespace = {} AND p.prokind IN ('f', 'p') AND {} \
             ORDER BY p.proname, p.oid",
            self.namespace,
            not_extension_member("pg_proc", "p.oid")
        );
        Ok(self.query(&sql).await?.iter().map(|row| (text(row, 0), flag(row, 1))).collect())
    }

    /// Views as name, `pg_get_viewdef` and options, ordered so views come after the views they read.
    async fn views(&self) -> Result<Vec<(String, String, Option<String>)>, DumpError> {
        let sql = format!(
            "SELECT c.oid, format('%I.%I', n.nspname, c.relname), pg_get_viewdef(c.oid), array_to_string(c.reloptions, ', ') \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relnamespace = {} AND c.relkind = 'v' AND {} ORDER BY c.relname",
            self.namespace,
            not_extension_member("pg_class", "c.oid")
        );
        let views = self.query(&sql).await?;
        let dependencies_sql = format!(
            "SELECT DISTINCT r.ev_class, d.refobjid FROM pg_depend d JOIN pg_rewrite r ON r.oid = d.objid JOIN pg_class v ON v.oid = r.ev_class \
             WHERE d.classid = 'pg_rewrite'::regclass AND d.refclassid = 'pg_class'::regclass AND d.refobjid <> r.ev_class \
               AND v.relnamespace = {} AND v.relkind = 'v'",
            self.namespace
        );
        let mut dependencies: HashMap<String, Vec<String>> = HashMap::new();
        for row in self.query(&dependencies_sql).await? {
            dependencies.entry(text(&row, 0)).or_default().push(text(&row, 1));
        }
        let order: Vec<String> = views.iter().map(|row| text(row, 0)).collect();
        let by_oid: HashMap<String, &Vec<CellValue>> = views.iter().map(|row| (text(row, 0), row)).collect();
        Ok(dependency_order(&order, &dependencies)
            .iter()
            .filter_map(|oid| by_oid.get(oid))
            .map(|row| (text(row, 1), text(row, 2), optional(row, 3)))
            .collect())
    }

    /// Indexes that no constraint creates, as their table's OID, `pg_get_indexdef` and whether the table is partitioned.
    async fn indexes(&self) -> Result<Vec<(String, String, bool)>, DumpError> {
        let sql = format!(
            "SELECT c.oid, pg_get_indexdef(i.indexrelid), c.relkind = 'p' \
             FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid JOIN pg_class c ON c.oid = i.indrelid \
             WHERE c.relnamespace = {} AND c.relkind IN ('r', 'p') \
               AND NOT EXISTS (SELECT 1 FROM pg_constraint con WHERE con.conindid = i.indexrelid AND con.contype IN ('p', 'u', 'x')) \
               AND NOT EXISTS (SELECT 1 FROM pg_inherits inh WHERE inh.inhrelid = i.indexrelid) \
             ORDER BY c.relname, ic.relname",
            self.namespace
        );
        Ok(self.query(&sql).await?.iter().map(|row| (text(row, 0), text(row, 1), flag(row, 2))).collect())
    }

    async fn triggers(&self) -> Result<Vec<Trigger>, DumpError> {
        let not_cloned = if self.version >= 130_000 { "t.tgparentid = 0" } else { "true" };
        let sql = format!(
            "SELECT format('%I.%I', n.nspname, c.relname), pg_get_triggerdef(t.oid, false), quote_ident(t.tgname), t.tgenabled, c.oid, c.relkind = 'v' \
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE c.relnamespace = {} AND c.relkind IN ('r', 'p', 'v') AND NOT t.tgisinternal AND {not_cloned} \
             ORDER BY c.relname, t.tgname",
            self.namespace
        );
        Ok(self
            .query(&sql)
            .await?
            .iter()
            .map(|row| Trigger { relation: text(row, 0), definition: text(row, 1), name: text(row, 2), enabled: text(row, 3), relation_oid: text(row, 4), on_view: flag(row, 5) })
            .collect())
    }

    /// `COMMENT ON` statements for the schema and its objects, each with what owns it and that owner's OID: the
    /// table for comments on its columns, constraints, indexes and triggers.
    async fn comments(&self) -> Result<Vec<(String, CommentOwner, String)>, DumpError> {
        let namespace = self.namespace;
        let sql = format!(
            "SELECT format('COMMENT ON SCHEMA %I IS %L;', n.nspname, d.description), 'schema', n.oid::text FROM pg_description d JOIN pg_namespace n ON n.oid = d.objoid \
               WHERE d.classoid = 'pg_namespace'::regclass AND n.oid = {namespace} \
             UNION ALL \
             SELECT format('COMMENT ON %s %I.%I IS %L;', CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'S' THEN 'SEQUENCE' ELSE 'TABLE' END, n.nspname, c.relname, d.description), \
                 CASE c.relkind WHEN 'v' THEN 'view' WHEN 'S' THEN 'sequence' ELSE 'table' END, c.oid::text \
               FROM pg_description d JOIN pg_class c ON c.oid = d.objoid JOIN pg_namespace n ON n.oid = c.relnamespace \
               WHERE d.classoid = 'pg_class'::regclass AND d.objsubid = 0 AND c.relnamespace = {namespace} AND c.relkind IN ('r', 'p', 'v', 'S') \
             UNION ALL \
             SELECT format('COMMENT ON INDEX %I.%I IS %L;', n.nspname, c.relname, d.description), 'table', ix.indrelid::text \
               FROM pg_description d JOIN pg_class c ON c.oid = d.objoid JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_index ix ON ix.indexrelid = c.oid \
               WHERE d.classoid = 'pg_class'::regclass AND d.objsubid = 0 AND c.relnamespace = {namespace} AND c.relkind IN ('i', 'I') \
             UNION ALL \
             SELECT format('COMMENT ON COLUMN %I.%I.%I IS %L;', n.nspname, c.relname, a.attname, d.description), CASE c.relkind WHEN 'v' THEN 'view' ELSE 'table' END, c.oid::text \
               FROM pg_description d JOIN pg_class c ON c.oid = d.objoid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = d.objsubid \
               WHERE d.classoid = 'pg_class'::regclass AND d.objsubid > 0 AND c.relnamespace = {namespace} AND c.relkind IN ('r', 'p', 'v') \
             UNION ALL \
             SELECT format('COMMENT ON %s %I.%I(%s) IS %L;', CASE p.prokind WHEN 'p' THEN 'PROCEDURE' ELSE 'FUNCTION' END, \
                 n.nspname, p.proname, pg_get_function_identity_arguments(p.oid), d.description), 'routine', p.oid::text \
               FROM pg_description d JOIN pg_proc p ON p.oid = d.objoid JOIN pg_namespace n ON n.oid = p.pronamespace \
               WHERE d.classoid = 'pg_proc'::regclass AND p.pronamespace = {namespace} AND p.prokind IN ('f', 'p') AND {proc_member} \
             UNION ALL \
             SELECT format('COMMENT ON %s %I.%I IS %L;', CASE t.typtype WHEN 'd' THEN 'DOMAIN' ELSE 'TYPE' END, n.nspname, t.typname, d.description), 'type', t.oid::text \
               FROM pg_description d JOIN pg_type t ON t.oid = d.objoid JOIN pg_namespace n ON n.oid = t.typnamespace \
               WHERE d.classoid = 'pg_type'::regclass AND t.typnamespace = {namespace} AND {type_member} \
                 AND (t.typtype IN ('e', 'd') OR (t.typtype = 'c' AND (SELECT r.relkind FROM pg_class r WHERE r.oid = t.typrelid) = 'c')) \
             UNION ALL \
             SELECT format('COMMENT ON CONSTRAINT %I ON %I.%I IS %L;', con.conname, n.nspname, c.relname, d.description), 'table', c.oid::text \
               FROM pg_description d JOIN pg_constraint con ON con.oid = d.objoid JOIN pg_class c ON c.oid = con.conrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
               WHERE d.classoid = 'pg_constraint'::regclass AND c.relnamespace = {namespace} AND c.relkind IN ('r', 'p') \
             UNION ALL \
             SELECT format('COMMENT ON TRIGGER %I ON %I.%I IS %L;', t.tgname, n.nspname, c.relname, d.description), \
                 CASE c.relkind WHEN 'v' THEN 'view_trigger' ELSE 'table_trigger' END, c.oid::text \
               FROM pg_description d JOIN pg_trigger t ON t.oid = d.objoid JOIN pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
               WHERE d.classoid = 'pg_trigger'::regclass AND c.relnamespace = {namespace} AND NOT t.tgisinternal",
            proc_member = not_extension_member("pg_proc", "p.oid"),
            type_member = not_extension_member("pg_type", "t.oid"),
        );
        Ok(self.query(&sql).await?.iter().filter_map(|row| Some((text(row, 0), CommentOwner::parse(&text(row, 1))?, text(row, 2)))).collect())
    }

    /// What the schema holds that the dump does not write.
    async fn omissions(&self) -> Result<Vec<Omission>, DumpError> {
        let namespace = self.namespace;
        let sql = format!(
            "SELECT 1, string_agg(quote_ident(relname), ', ' ORDER BY relname) FROM pg_class c WHERE relnamespace = {namespace} AND relkind = 'm' AND {class_member} \
             UNION ALL SELECT 2, string_agg(quote_ident(relname), ', ' ORDER BY relname) FROM pg_class c WHERE relnamespace = {namespace} AND relkind = 'f' AND {class_member} \
             UNION ALL SELECT 3, string_agg(format('%I on %I', p.polname, c.relname), ', ' ORDER BY c.relname, p.polname) \
               FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid WHERE c.relnamespace = {namespace} \
             UNION ALL SELECT 4, string_agg(quote_ident(relname), ', ' ORDER BY relname) FROM pg_class WHERE relnamespace = {namespace} AND (relrowsecurity OR relforcerowsecurity) \
             UNION ALL SELECT 5, string_agg(quote_ident(proname), ', ' ORDER BY proname) FROM pg_proc p WHERE pronamespace = {namespace} AND prokind IN ('a', 'w') AND {proc_member} \
             UNION ALL SELECT 6, string_agg(format('%I on %I', r.rulename, c.relname), ', ' ORDER BY c.relname, r.rulename) \
               FROM pg_rewrite r JOIN pg_class c ON c.oid = r.ev_class WHERE c.relnamespace = {namespace} AND r.rulename <> '_RETURN' \
             UNION ALL SELECT 7, string_agg(quote_ident(stxname), ', ' ORDER BY stxname) FROM pg_statistic_ext WHERE stxnamespace = {namespace} \
             UNION ALL SELECT 8, string_agg(quote_ident(collname), ', ' ORDER BY collname) FROM pg_collation o WHERE collnamespace = {namespace} AND {collation_member} \
             UNION ALL SELECT 9, string_agg(oprname, ', ' ORDER BY oprname) FROM pg_operator o WHERE oprnamespace = {namespace} AND {operator_member} \
             UNION ALL SELECT 10, string_agg(name, ', ' ORDER BY name) FROM ( \
                 SELECT quote_ident(cfgname) AS name FROM pg_ts_config WHERE cfgnamespace = {namespace} \
                 UNION ALL SELECT quote_ident(dictname) FROM pg_ts_dict WHERE dictnamespace = {namespace}) AS search \
             UNION ALL SELECT 11, string_agg(quote_ident(typname), ', ' ORDER BY typname) FROM pg_type t \
               WHERE typnamespace = {namespace} AND (typtype = 'r' OR (typtype = 'b' AND typcategory <> 'A')) AND {type_member} \
             UNION ALL SELECT 12, CASE WHEN count(*) > 0 THEN count(*)::text END FROM pg_largeobject_metadata \
             ORDER BY 1",
            class_member = not_extension_member("pg_class", "c.oid"),
            proc_member = not_extension_member("pg_proc", "p.oid"),
            collation_member = not_extension_member("pg_collation", "o.oid"),
            operator_member = not_extension_member("pg_operator", "o.oid"),
            type_member = not_extension_member("pg_type", "t.oid"),
        );
        let kinds = [
            "materialized views",
            "foreign tables",
            "row-level security policies",
            "row-level security settings",
            "aggregate and window functions",
            "rules",
            "extended statistics",
            "collations",
            "operators",
            "text search configurations and dictionaries",
            "range and base types",
            "large objects",
        ];
        let mut omissions = vec![Omission { kind: "owners and privileges (GRANT/REVOKE)", names: Vec::new() }];
        for row in self.query(&sql).await? {
            let index = text(&row, 0).parse::<usize>().unwrap_or(0);
            if let (Some(kind), Some(names)) = (index.checked_sub(1).and_then(|index| kinds.get(index)), optional(&row, 1)) {
                omissions.push(Omission { kind, names: names.split(", ").map(str::to_string).collect() });
            }
        }
        Ok(omissions)
    }
}

/// The query for the tables of the schema with the OID `namespace`. It also runs under the user's `search_path`, for
/// listing what can be dumped, so it names the schema of every table, function and type.
fn tables_sql(namespace: &str) -> String {
    format!(
        "SELECT c.oid, pg_catalog.format('%I.%I', n.nspname, c.relname), c.relkind, c.relpersistence = 'u', c.relispartition, \
           (SELECT pg_catalog.string_agg(i.inhparent::pg_catalog.text, ',' ORDER BY i.inhseqno) FROM pg_catalog.pg_inherits i WHERE i.inhrelid = c.oid), \
           (SELECT pg_catalog.string_agg(pg_catalog.format('%I.%I', pn.nspname, pc.relname), ', ' ORDER BY i.inhseqno) FROM pg_catalog.pg_inherits i \
              JOIN pg_catalog.pg_class pc ON pc.oid = i.inhparent JOIN pg_catalog.pg_namespace pn ON pn.oid = pc.relnamespace WHERE i.inhrelid = c.oid), \
           CASE WHEN c.relispartition THEN pg_catalog.pg_get_expr(c.relpartbound, c.oid) END, \
           CASE WHEN c.relkind = 'p' THEN pg_catalog.pg_get_partkeydef(c.oid) END, \
           pg_catalog.array_to_string(c.reloptions, ', '), c.relname \
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relnamespace = '{namespace}'::pg_catalog.oid AND c.relkind IN ('r', 'p') AND {} \
         ORDER BY c.relname",
        not_extension_member("pg_class", "c.oid")
    )
}

/// A condition that the object with OID `oid` in catalog `catalog` was not created by an extension.
fn not_extension_member(catalog: &str, oid: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend x \
           WHERE x.classid = 'pg_catalog.{catalog}'::pg_catalog.regclass::pg_catalog.oid AND x.objid = {oid} AND x.deptype = 'e')"
    )
}

/// `definition` ending with a semicolon.
fn terminated(definition: &str) -> String {
    let trimmed = definition.trim_end();
    if trimmed.ends_with(';') { trimmed.to_string() } else { format!("{trimmed};") }
}

fn quoted_name(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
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

fn optional(row: &[CellValue], index: usize) -> Option<String> {
    row.get(index).and_then(CellValue::text).filter(|value| !value.is_empty())
}

fn flag(row: &[CellValue], index: usize) -> bool {
    text(row, index) == "t"
}

fn cell(rows: &[Vec<CellValue>], row: usize, index: usize) -> String {
    rows.get(row).map(|row| text(row, index)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(kind: &str, is_partition: bool, parents: Option<&str>) -> Table {
        Table {
            oid: "16400".into(),
            name: "app.orders".into(),
            relname: "orders".into(),
            kind: kind.into(),
            unlogged: false,
            is_partition,
            parent_oids: Vec::new(),
            parents: parents.map(str::to_string),
            bound: is_partition.then(|| "FOR VALUES FROM (1) TO (10)".into()),
            partition_key: (kind == "p").then(|| "RANGE (id)".into()),
            options: None,
        }
    }

    fn column(name: &str, type_name: &str) -> Column {
        Column { number: "1".into(), name: name.into(), type_name: type_name.into(), not_null: false, default: None, identity: String::new(), generated: String::new(), collation: None, local: true }
    }

    #[test]
    fn writes_create_table_with_identity_generated_columns_and_checks() {
        let sequence = Sequence {
            oid: "16399".into(),
            name: "app.orders_id_seq".into(),
            type_name: "integer".into(),
            start: "1".into(),
            increment: "1".into(),
            minimum: "1".into(),
            maximum: "2147483647".into(),
            cache: "1".into(),
            cycle: false,
            owned_by: None,
            identity_of: Some("16400:1".into()),
            owner_oid: Some("16400".into()),
        };
        let identity = HashMap::from([("16400:1", &sequence)]);
        let mut id = column("id", "integer");
        id.identity = "a".into();
        id.not_null = true;
        let mut total = column("total", "numeric(10,2)");
        total.generated = "s".into();
        total.default = Some("(price * 2::numeric)".into());
        let mut label = column("\"Label\"", "text");
        label.collation = Some("pg_catalog.\"C\"".into());
        label.default = Some("'x'::text".into());
        let check = Constraint { table_oid: "16400".into(), name: "orders_total_check".into(), kind: "c".into(), definition: "CHECK ((total > (0)::numeric))".into(), validated: true };
        let sql = create_table(&table("r", false, None), &[id, total, label], &[&check], &identity);
        assert_eq!(
            sql,
            "CREATE TABLE app.orders (\n    id integer GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME app.orders_id_seq START WITH 1 INCREMENT BY 1 MINVALUE 1 MAXVALUE 2147483647 CACHE 1) NOT NULL,\n    total numeric(10,2) GENERATED ALWAYS AS ((price * 2::numeric)) STORED,\n    \"Label\" text COLLATE pg_catalog.\"C\" DEFAULT 'x'::text,\n    CONSTRAINT orders_total_check CHECK ((total > (0)::numeric))\n);"
        );
    }

    #[test]
    fn writes_partitions_and_inherited_tables() {
        let partition = create_table(&table("r", true, Some("app.parent")), &[column("id", "integer")], &[], &HashMap::new());
        assert_eq!(partition, "CREATE TABLE app.orders PARTITION OF app.parent FOR VALUES FROM (1) TO (10);");
        let parent = create_table(&table("p", false, None), &[column("id", "integer")], &[], &HashMap::new());
        assert_eq!(parent, "CREATE TABLE app.orders (\n    id integer\n)\nPARTITION BY RANGE (id);");
        let mut inherited = column("id", "integer");
        inherited.local = false;
        let child = create_table(&table("r", false, Some("app.base")), &[inherited, column("extra", "text")], &[], &HashMap::new());
        assert_eq!(child, "CREATE TABLE app.orders (\n    extra text\n)\nINHERITS (app.base);");
        assert_eq!(table("p", false, None).alter(), "ALTER TABLE app.orders");
        assert_eq!(table("r", false, None).alter(), "ALTER TABLE ONLY app.orders");
    }

    #[test]
    fn the_table_list_does_not_depend_on_the_search_path() {
        let sql = tables_sql("2200");
        for name in ["pg_class", "pg_namespace", "pg_inherits", "pg_depend", "pg_get_expr(", "pg_get_partkeydef(", "format(", "string_agg(", "array_to_string(", "regclass"] {
            assert!(sql.contains(name), "{name}");
            for (position, _) in sql.match_indices(name) {
                assert!(sql[..position].ends_with("pg_catalog."), "{name} in {sql}");
            }
        }
        assert_eq!(sql.matches("::").count(), sql.matches("::pg_catalog.").count(), "{sql}");
        assert!(sql.contains("c.relnamespace = '2200'::pg_catalog.oid"));
    }

    #[test]
    fn terminates_view_definitions_once() {
        assert_eq!(terminated(" SELECT 1;\n"), " SELECT 1;");
        assert_eq!(terminated(" SELECT 1"), " SELECT 1;");
    }
}
