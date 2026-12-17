//! The catalog queries for PostgreSQL. They name the schema of every table, function and type, because a schema on the
//! user's `search_path` could otherwise put its own in front of the server's.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use juiz_core::{
    ColumnDefinition, ColumnSource, DatabaseError, ForeignKeyDefinition, IndexDefinition, ResultColumn, SchemaObject,
    SchemaObjectKind, TableReference, TriggerDefinition, grouped_column_names, grouped_foreign_keys, sorted_schema_objects,
};

use crate::Connection;
use crate::catalog::text;

pub(crate) async fn databases(connection: &Connection) -> Result<Vec<String>, DatabaseError> {
    let rows = connection
        .query_rows("SELECT datname FROM pg_catalog.pg_database WHERE datallowconn AND NOT datistemplate ORDER BY datname")
        .await?;
    Ok(rows.iter().filter_map(|row| text(row, 0)).collect())
}

pub(crate) async fn current_database(connection: &Connection) -> Result<Option<String>, DatabaseError> {
    Ok(connection.query_rows("SELECT pg_catalog.current_database()").await?.first().and_then(|row| text(row, 0)))
}

pub(crate) async fn schemas(connection: &Connection) -> Result<Vec<String>, DatabaseError> {
    let rows = connection
        .query_rows(
            "SELECT nspname FROM pg_catalog.pg_namespace
             WHERE nspname OPERATOR(pg_catalog.!~) '^pg_' AND nspname <> 'information_schema'
             ORDER BY nspname",
        )
        .await?;
    Ok(rows.iter().filter_map(|row| text(row, 0)).collect())
}

pub(crate) async fn objects(connection: &Connection, schema: &str) -> Result<Vec<SchemaObject>, DatabaseError> {
    let namespace = connection.dialect().string_literal(schema);
    let relations = connection
        .query_rows(&format!(
            "SELECT c.relname, c.relkind::pg_catalog.text, c.reltuples::bigint::pg_catalog.text
             FROM pg_catalog.pg_class c
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = {namespace} AND c.relkind IN ('r', 'p', 'f', 'v', 'm')
             ORDER BY c.relname"
        ))
        .await?;
    let routines = connection
        .query_rows(&format!(
            "SELECT p.proname, p.prokind::pg_catalog.text, p.oid::pg_catalog.text
             FROM pg_catalog.pg_proc p
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname = {namespace} AND p.prokind IN ('f', 'p')
             ORDER BY p.proname"
        ))
        .await?;

    let mut objects = Vec::with_capacity(relations.len() + routines.len());
    for row in relations.iter().filter(|row| row.len() == 3) {
        let (Some(name), Some(relkind)) = (text(row, 0), text(row, 1)) else { continue };
        let kind = if relkind == "v" || relkind == "m" { SchemaObjectKind::View } else { SchemaObjectKind::Table };
        let mut object = SchemaObject::new(name, kind, schema);
        object.estimated_rows = text(row, 2).and_then(|rows| rows.parse::<i64>().ok()).filter(|rows| *rows >= 0);
        objects.push(object);
    }
    for row in routines.iter().filter(|row| row.len() == 3) {
        let (Some(name), Some(prokind)) = (text(row, 0), text(row, 1)) else { continue };
        let kind = if prokind == "p" { SchemaObjectKind::Procedure } else { SchemaObjectKind::Function };
        let mut object = SchemaObject::new(name, kind, schema);
        object.routine_key = text(row, 2);
        objects.push(object);
    }
    Ok(sorted_schema_objects(objects))
}

pub(crate) async fn columns(connection: &Connection, table: &TableReference) -> Result<Vec<ColumnDefinition>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT a.attname,
                    pg_catalog.format_type(a.atttypid, a.atttypmod),
                    (NOT a.attnotnull)::pg_catalog.text,
                    pg_catalog.pg_get_expr(d.adbin, d.adrelid),
                    COALESCE(a.attnum OPERATOR(pg_catalog.=) ANY (i.indkey), false)::pg_catalog.text,
                    pg_catalog.col_description(c.oid, a.attnum)
             FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
             LEFT JOIN pg_catalog.pg_index i ON i.indrelid = c.oid AND i.indisprimary
             WHERE {} AND c.relname = {}
               AND a.attnum > 0 AND NOT a.attisdropped
             ORDER BY a.attnum",
            schema_condition(connection, table, "n.nspname"),
            connection.dialect().string_literal(&table.name)
        ))
        .await?;
    Ok(rows
        .iter()
        .filter(|row| row.len() == 6)
        .filter_map(|row| {
            Some(ColumnDefinition {
                name: text(row, 0)?,
                type_name: text(row, 1)?,
                is_nullable: text(row, 2).as_deref() == Some("true"),
                default_value: text(row, 3),
                is_primary_key: text(row, 4).as_deref() == Some("true"),
                extra: None,
                comment: text(row, 5),
                collation: None,
            })
        })
        .collect())
}

pub(crate) async fn column_names(connection: &Connection, schema: &str) -> Result<BTreeMap<String, Vec<String>>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT c.relname, a.attname
             FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = {}
               AND c.relkind IN ('r', 'p', 'f', 'v', 'm')
               AND a.attnum > 0 AND NOT a.attisdropped
             ORDER BY c.relname, a.attnum",
            connection.dialect().string_literal(schema)
        ))
        .await?;
    Ok(grouped_column_names(&rows))
}

pub(crate) async fn primary_keys(connection: &Connection, schema: &str) -> Result<BTreeMap<String, Vec<String>>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT c.relname, a.attname
             FROM pg_catalog.pg_index i
             JOIN pg_catalog.pg_class c ON c.oid = i.indrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum OPERATOR(pg_catalog.=) ANY (i.indkey)
             WHERE i.indisprimary AND n.nspname = {}
             ORDER BY c.relname, pg_catalog.array_position(i.indkey::smallint[], a.attnum)",
            connection.dialect().string_literal(schema)
        ))
        .await?;
    Ok(grouped_column_names(&rows))
}

pub(crate) async fn type_names(connection: &Connection, oids: &[u32]) -> Result<HashMap<u32, String>, DatabaseError> {
    if oids.is_empty() {
        return Ok(HashMap::new());
    }
    let list: Vec<String> = oids.iter().collect::<BTreeSet<_>>().into_iter().map(u32::to_string).collect();
    let rows = connection
        .query_rows(&format!(
            "SELECT oid::pg_catalog.text, pg_catalog.format_type(oid, NULL)
             FROM pg_catalog.pg_type
             WHERE oid = ANY ('{{{}}}'::pg_catalog.oid[])",
            list.join(",")
        ))
        .await?;
    Ok(rows
        .iter()
        .filter(|row| row.len() == 2)
        .filter_map(|row| Some((text(row, 0)?.parse::<u32>().ok()?, text(row, 1)?)))
        .collect())
}

pub(crate) async fn column_sources(
    connection: &Connection,
    columns: &[ResultColumn],
) -> Result<Vec<Option<ColumnSource>>, DatabaseError> {
    let pairs: BTreeSet<String> = columns
        .iter()
        .filter_map(|column| Some(format!("({}, {})", column.source_table_oid?, column.source_column_number?)))
        .collect();
    if pairs.is_empty() {
        return Ok(vec![None; columns.len()]);
    }
    let rows = connection
        .query_rows(&format!(
            "SELECT c.oid::pg_catalog.text, a.attnum::pg_catalog.text, n.nspname, c.relname, a.attname
             FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE (a.attrelid::bigint, a.attnum::integer) IN ({})",
            pairs.into_iter().collect::<Vec<_>>().join(", ")
        ))
        .await?;
    let mut found: HashMap<String, ColumnSource> = HashMap::new();
    for row in rows.iter().filter(|row| row.len() == 5) {
        let (Some(oid), Some(number), Some(schema), Some(table), Some(column)) =
            (text(row, 0), text(row, 1), text(row, 2), text(row, 3), text(row, 4))
        else {
            continue;
        };
        found.insert(format!("{oid}/{number}"), ColumnSource { schema: Some(schema), table, column });
    }
    Ok(columns
        .iter()
        .map(|column| {
            let (table, number) = (column.source_table_oid?, column.source_column_number?);
            found.get(&format!("{table}/{number}")).cloned()
        })
        .collect())
}

pub(crate) async fn indexes(connection: &Connection, table: &TableReference) -> Result<Vec<IndexDefinition>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT i.relname, ix.indisunique::pg_catalog.text, ix.indisprimary::pg_catalog.text, am.amname,
                    (SELECT pg_catalog.string_agg(pg_catalog.pg_get_indexdef(ix.indexrelid, k, true), pg_catalog.chr(31) ORDER BY k)
                     FROM pg_catalog.generate_series(1, ix.indnkeyatts) k),
                    EXISTS (SELECT 1 FROM pg_catalog.pg_constraint con
                            WHERE con.conindid = ix.indexrelid AND con.conrelid = ix.indrelid AND con.contype IN ('p', 'u', 'x'))::pg_catalog.text
             FROM pg_catalog.pg_index ix
             JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
             JOIN pg_catalog.pg_class i ON i.oid = ix.indexrelid
             JOIN pg_catalog.pg_am am ON am.oid = i.relam
             WHERE {} AND t.relname = {}
             ORDER BY ix.indisprimary DESC, i.relname",
            schema_condition(connection, table, "n.nspname"),
            connection.dialect().string_literal(&table.name)
        ))
        .await?;
    Ok(rows
        .iter()
        .filter(|row| row.len() == 6)
        .filter_map(|row| {
            Some(IndexDefinition {
                name: text(row, 0)?,
                columns: text(row, 4)
                    .map(|columns| columns.split('\u{1F}').filter(|column| !column.is_empty()).map(str::to_owned).collect())
                    .unwrap_or_default(),
                is_unique: text(row, 1).as_deref() == Some("true"),
                is_primary: text(row, 2).as_deref() == Some("true"),
                method: text(row, 3),
                belongs_to_constraint: text(row, 5).as_deref() == Some("true"),
            })
        })
        .collect())
}

pub(crate) async fn foreign_keys(connection: &Connection, table: &TableReference) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
    let condition = format!(
        "{} AND src.relname = {}",
        schema_condition(connection, table, "sn.nspname"),
        connection.dialect().string_literal(&table.name)
    );
    foreign_keys_where(connection, &condition, table.schema.as_deref()).await
}

pub(crate) async fn foreign_keys_in_schema(connection: &Connection, schema: &str) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
    let condition = format!("sn.nspname = {}", connection.dialect().string_literal(schema));
    foreign_keys_where(connection, &condition, Some(schema)).await
}

async fn foreign_keys_where(
    connection: &Connection,
    condition: &str,
    schema: Option<&str>,
) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
    let schema = match schema {
        Some(schema) => schema.to_owned(),
        None => connection
            .query_rows("SELECT pg_catalog.current_schema()")
            .await?
            .first()
            .and_then(|row| text(row, 0))
            .unwrap_or_else(|| "public".to_string()),
    };
    let rows = connection
        .query_rows(&format!(
            "SELECT src.relname, con.conname, cols.local, rn.nspname, ref.relname, cols.remote,
                    CASE con.confupdtype WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' WHEN 'd' THEN 'SET DEFAULT' WHEN 'r' THEN 'RESTRICT' ELSE 'NO ACTION' END,
                    CASE con.confdeltype WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' WHEN 'd' THEN 'SET DEFAULT' WHEN 'r' THEN 'RESTRICT' ELSE 'NO ACTION' END
             FROM pg_catalog.pg_constraint con
             JOIN pg_catalog.pg_class src ON src.oid = con.conrelid
             JOIN pg_catalog.pg_namespace sn ON sn.oid = src.relnamespace
             JOIN pg_catalog.pg_class ref ON ref.oid = con.confrelid
             JOIN pg_catalog.pg_namespace rn ON rn.oid = ref.relnamespace
             CROSS JOIN LATERAL (
                 SELECT la.attname AS local, ra.attname AS remote, k.ord
                 FROM ROWS FROM (pg_catalog.unnest(con.conkey), pg_catalog.unnest(con.confkey)) WITH ORDINALITY AS k(local_num, remote_num, ord)
                 JOIN pg_catalog.pg_attribute la ON la.attrelid = con.conrelid AND la.attnum = k.local_num
                 JOIN pg_catalog.pg_attribute ra ON ra.attrelid = con.confrelid AND ra.attnum = k.remote_num
             ) cols
             WHERE con.contype = 'f' AND {condition}
             ORDER BY src.relname, con.conname, cols.ord"
        ))
        .await?;
    Ok(grouped_foreign_keys(&rows, &schema))
}

pub(crate) async fn triggers(connection: &Connection, table: &TableReference) -> Result<Vec<TriggerDefinition>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT tg.tgname, tg.tgtype::int::pg_catalog.text, pg_catalog.pg_get_triggerdef(tg.oid, true)
             FROM pg_catalog.pg_trigger tg
             JOIN pg_catalog.pg_class c ON c.oid = tg.tgrelid
             JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             WHERE NOT tg.tgisinternal AND {} AND c.relname = {}
             ORDER BY tg.tgname",
            schema_condition(connection, table, "n.nspname"),
            connection.dialect().string_literal(&table.name)
        ))
        .await?;
    Ok(rows
        .iter()
        .filter(|row| row.len() == 3)
        .filter_map(|row| {
            let name = text(row, 0)?;
            let trigger_type = text(row, 1)?.parse::<i64>().ok()?;
            let timing = if trigger_type & 64 != 0 {
                "INSTEAD OF"
            } else if trigger_type & 2 != 0 {
                "BEFORE"
            } else {
                "AFTER"
            };
            let events: Vec<&str> = [(4, "INSERT"), (16, "UPDATE"), (8, "DELETE"), (32, "TRUNCATE")]
                .into_iter()
                .filter(|(bit, _)| trigger_type & bit != 0)
                .map(|(_, event)| event)
                .collect();
            Some(TriggerDefinition {
                name,
                timing: timing.to_string(),
                event: events.join(" OR "),
                definition: text(row, 2).unwrap_or_default(),
            })
        })
        .collect())
}

pub(crate) async fn definition(connection: &Connection, object: &SchemaObject) -> Result<Option<String>, DatabaseError> {
    let sql = match object.kind {
        SchemaObjectKind::Function | SchemaObjectKind::Procedure => {
            let Some(oid) = object.routine_key.as_deref().and_then(|key| key.parse::<u32>().ok()) else {
                return Ok(None);
            };
            format!("SELECT pg_catalog.pg_get_functiondef({oid})")
        }
        SchemaObjectKind::View => {
            let dialect = connection.dialect();
            format!(
                "SELECT pg_catalog.pg_get_viewdef(c.oid, true)
                 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname = {} AND c.relname = {}",
                dialect.string_literal(&object.schema),
                dialect.string_literal(&object.name)
            )
        }
        SchemaObjectKind::Table => return Ok(None),
    };
    Ok(connection.query_rows(&sql).await?.first().and_then(|row| text(row, 0)))
}

fn schema_condition(connection: &Connection, table: &TableReference, column: &str) -> String {
    match &table.schema {
        Some(schema) => format!("{column} = {}", connection.dialect().string_literal(schema)),
        None => format!("{column} = pg_catalog.current_schema()"),
    }
}

#[cfg(test)]
mod tests {
    const KEYWORDS: [&str; 13] = ["AND", "ANY", "BY", "COALESCE", "EXISTS", "FROM", "IN", "LATERAL", "ORDER", "OPERATOR", "ROWS", "WHERE", "cols"];
    const KEYWORD_TYPES: [&str; 4] = ["bigint", "int", "integer", "smallint"];

    fn is_word(character: char) -> bool {
        character.is_alphanumeric() || character == '_'
    }

    /// The places in `sql` where the user's `search_path` would decide which table, function or type is meant.
    fn unqualified_names(sql: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut start = 0;
        while let Some(offset) = sql[start..].find(is_word) {
            start += offset;
            let rest = &sql[start..];
            let end = rest.find(|character| !is_word(character)).unwrap_or(rest.len());
            let (word, after) = rest.split_at(end);
            let before = &sql[..start];
            let is_qualified = before.ends_with('.');
            let is_alias = before.ends_with(" AS ");
            let names_table = (before.ends_with("FROM ") || before.ends_with("JOIN ")) && !KEYWORDS.contains(&word) && !after.starts_with('(');
            let calls_function = after.starts_with('(') && !KEYWORDS.contains(&word) && !is_alias;
            let names_type = before.ends_with("::") && !KEYWORD_TYPES.contains(&word);
            if (!is_qualified && !before.ends_with('\'') && (names_table || calls_function || names_type)) && word != "pg_catalog" {
                found.push(word.to_string());
            }
            start += end;
        }
        found
    }

    #[test]
    fn finds_names_the_search_path_would_resolve() {
        assert_eq!(
            unqualified_names("SELECT format_type(a, 1)::text FROM pg_class c JOIN pg_catalog.pg_type t ON lower(x) = ANY (y)"),
            ["format_type", "text", "pg_class", "lower"]
        );
        assert!(unqualified_names("SELECT pg_catalog.lower(x)::pg_catalog.text, y::bigint FROM pg_catalog.pg_class").is_empty());
    }

    #[test]
    fn catalog_queries_do_not_depend_on_the_search_path() {
        let source = include_str!("postgres_catalog.rs").split("#[cfg(test)]").next().unwrap();
        let queries: Vec<&str> = source.split('"').skip(1).step_by(2).filter(|text| text.contains("SELECT") || text.contains("pg_")).collect();

        assert!(queries.len() >= 15, "{}", queries.len());
        for query in queries {
            assert!(unqualified_names(query).is_empty(), "{:?} in {query}", unqualified_names(query));
            assert!(!query.contains("~ '") && !query.contains("= ANY(") && !query.contains(" LIKE "), "{query}");
        }
    }
}
