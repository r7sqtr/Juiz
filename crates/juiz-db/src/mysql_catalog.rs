use std::collections::BTreeMap;

use juiz_core::{
    ColumnDefinition, DatabaseError, ForeignKeyDefinition, IndexDefinition, SchemaObject, SchemaObjectKind, TableReference,
    TriggerDefinition, grouped_column_names, grouped_foreign_keys, sorted_schema_objects,
};

use crate::Connection;
use crate::catalog::text;

pub(crate) async fn databases(connection: &Connection) -> Result<Vec<String>, DatabaseError> {
    let rows = connection.query_rows("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME").await?;
    Ok(rows.iter().filter_map(|row| text(row, 0)).collect())
}

pub(crate) async fn current_database(connection: &Connection) -> Result<Option<String>, DatabaseError> {
    Ok(connection.query_rows("SELECT DATABASE()").await?.first().and_then(|row| text(row, 0)))
}

pub(crate) async fn objects(connection: &Connection, schema: &str) -> Result<Vec<SchemaObject>, DatabaseError> {
    let database = connection.dialect().string_literal(schema);
    let relations = connection
        .query_rows(&format!(
            "SELECT TABLE_NAME, TABLE_TYPE, TABLE_ROWS
             FROM information_schema.TABLES
             WHERE TABLE_SCHEMA = {database}
             ORDER BY TABLE_NAME"
        ))
        .await?;
    let routines = connection
        .query_rows(&format!(
            "SELECT ROUTINE_NAME, ROUTINE_TYPE
             FROM information_schema.ROUTINES
             WHERE ROUTINE_SCHEMA = {database}
             ORDER BY ROUTINE_NAME"
        ))
        .await?;

    let mut objects = Vec::with_capacity(relations.len() + routines.len());
    for row in relations.iter().filter(|row| row.len() == 3) {
        let (Some(name), Some(table_type)) = (text(row, 0), text(row, 1)) else { continue };
        let kind = if table_type.to_uppercase().contains("VIEW") { SchemaObjectKind::View } else { SchemaObjectKind::Table };
        let mut object = SchemaObject::new(name, kind, schema);
        object.estimated_rows = text(row, 2).and_then(|rows| rows.parse::<i64>().ok());
        objects.push(object);
    }
    for row in routines.iter().filter(|row| row.len() == 2) {
        let (Some(name), Some(routine_type)) = (text(row, 0), text(row, 1)) else { continue };
        let kind =
            if routine_type.eq_ignore_ascii_case("PROCEDURE") { SchemaObjectKind::Procedure } else { SchemaObjectKind::Function };
        objects.push(SchemaObject::new(name, kind, schema));
    }
    Ok(sorted_schema_objects(objects))
}

pub(crate) async fn columns(connection: &Connection, table: &TableReference) -> Result<Vec<ColumnDefinition>, DatabaseError> {
    let dialect = connection.dialect();
    let rows = connection
        .query_rows(&format!(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA, COLUMN_COMMENT, COLLATION_NAME
             FROM information_schema.COLUMNS
             WHERE {} AND TABLE_NAME = {}
             ORDER BY ORDINAL_POSITION",
            schema_condition(connection, table, "TABLE_SCHEMA"),
            dialect.string_literal(&table.name)
        ))
        .await?;
    Ok(rows
        .iter()
        .filter(|row| row.len() == 8)
        .filter_map(|row| {
            Some(ColumnDefinition {
                name: text(row, 0)?,
                type_name: text(row, 1)?,
                is_nullable: text(row, 2).is_some_and(|value| value.eq_ignore_ascii_case("YES")),
                default_value: text(row, 3),
                is_primary_key: text(row, 4).is_some_and(|value| value.eq_ignore_ascii_case("PRI")),
                extra: text(row, 5).filter(|value| !value.is_empty()),
                comment: text(row, 6).filter(|value| !value.is_empty()),
                collation: text(row, 7),
            })
        })
        .collect())
}

pub(crate) async fn column_names(connection: &Connection, schema: &str) -> Result<BTreeMap<String, Vec<String>>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT TABLE_NAME, COLUMN_NAME
             FROM information_schema.COLUMNS
             WHERE TABLE_SCHEMA = {}
             ORDER BY TABLE_NAME, ORDINAL_POSITION",
            connection.dialect().string_literal(schema)
        ))
        .await?;
    Ok(grouped_column_names(&rows))
}

pub(crate) async fn primary_keys(connection: &Connection, schema: &str) -> Result<BTreeMap<String, Vec<String>>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT TABLE_NAME, COLUMN_NAME
             FROM information_schema.KEY_COLUMN_USAGE
             WHERE TABLE_SCHEMA = {} AND CONSTRAINT_NAME = 'PRIMARY'
             ORDER BY TABLE_NAME, ORDINAL_POSITION",
            connection.dialect().string_literal(schema)
        ))
        .await?;
    Ok(grouped_column_names(&rows))
}

pub(crate) async fn indexes(connection: &Connection, table: &TableReference) -> Result<Vec<IndexDefinition>, DatabaseError> {
    let rows = connection
        .query_rows(&format!(
            "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME, INDEX_TYPE
             FROM information_schema.STATISTICS
             WHERE {} AND TABLE_NAME = {}
             ORDER BY INDEX_NAME = 'PRIMARY' DESC, INDEX_NAME, SEQ_IN_INDEX",
            schema_condition(connection, table, "TABLE_SCHEMA"),
            connection.dialect().string_literal(&table.name)
        ))
        .await?;
    let mut indexes: Vec<IndexDefinition> = Vec::new();
    for row in rows.iter().filter(|row| row.len() == 4) {
        let Some(name) = text(row, 0) else { continue };
        let column = text(row, 2).unwrap_or_else(|| "(expression)".to_string());
        if let Some(last) = indexes.last_mut().filter(|last| last.name == name) {
            last.columns.push(column);
        } else {
            let is_primary = name == "PRIMARY";
            indexes.push(IndexDefinition {
                name,
                columns: vec![column],
                is_unique: text(row, 1).as_deref() == Some("0"),
                is_primary,
                method: text(row, 3),
                belongs_to_constraint: is_primary,
            });
        }
    }
    Ok(indexes)
}

pub(crate) async fn foreign_keys(connection: &Connection, table: &TableReference) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
    let condition = format!(
        "{} AND k.TABLE_NAME = {}",
        schema_condition(connection, table, "k.TABLE_SCHEMA"),
        connection.dialect().string_literal(&table.name)
    );
    foreign_keys_where(connection, &condition, table.schema.as_deref()).await
}

pub(crate) async fn foreign_keys_in_schema(connection: &Connection, schema: &str) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
    let condition = format!("k.TABLE_SCHEMA = {}", connection.dialect().string_literal(schema));
    foreign_keys_where(connection, &condition, Some(schema)).await
}

async fn foreign_keys_where(
    connection: &Connection,
    condition: &str,
    schema: Option<&str>,
) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
    let schema = match schema {
        Some(schema) => schema.to_owned(),
        None => current_database(connection).await?.unwrap_or_default(),
    };
    let rows = connection
        .query_rows(&format!(
            "SELECT k.TABLE_NAME, k.CONSTRAINT_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA, k.REFERENCED_TABLE_NAME,
                    k.REFERENCED_COLUMN_NAME, r.UPDATE_RULE, r.DELETE_RULE
             FROM information_schema.KEY_COLUMN_USAGE k
             JOIN information_schema.REFERENTIAL_CONSTRAINTS r
               ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME
             WHERE {condition} AND k.REFERENCED_TABLE_NAME IS NOT NULL
             ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION"
        ))
        .await?;
    Ok(grouped_foreign_keys(&rows, &schema))
}

pub(crate) async fn triggers(connection: &Connection, table: &TableReference) -> Result<Vec<TriggerDefinition>, DatabaseError> {
    let dialect = connection.dialect();
    let rows = connection
        .query_rows(&format!(
            "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION, ACTION_STATEMENT
             FROM information_schema.TRIGGERS
             WHERE {} AND EVENT_OBJECT_TABLE = {}
             ORDER BY ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORDER",
            schema_condition(connection, table, "EVENT_OBJECT_SCHEMA"),
            dialect.string_literal(&table.name)
        ))
        .await?;
    Ok(rows
        .iter()
        .filter(|row| row.len() == 4)
        .filter_map(|row| {
            let (name, timing, event) = (text(row, 0)?, text(row, 1)?, text(row, 2)?);
            let definition = format!(
                "CREATE TRIGGER {} {timing} {event} ON {} FOR EACH ROW {}",
                dialect.quote_identifier(&name),
                dialect.qualified_name(table),
                text(row, 3).unwrap_or_default()
            );
            Some(TriggerDefinition { name, timing, event, definition })
        })
        .collect())
}

pub(crate) async fn definition(connection: &Connection, object: &SchemaObject) -> Result<Option<String>, DatabaseError> {
    let (keyword, column) = match object.kind {
        SchemaObjectKind::Table => ("TABLE", 1),
        SchemaObjectKind::View => ("VIEW", 1),
        SchemaObjectKind::Function => ("FUNCTION", 2),
        SchemaObjectKind::Procedure => ("PROCEDURE", 2),
    };
    let sql = format!("SHOW CREATE {keyword} {}", connection.dialect().qualified_name(&object.table_reference()));
    Ok(connection.query_rows(&sql).await?.first().and_then(|row| text(row, column)))
}

fn schema_condition(connection: &Connection, table: &TableReference, column: &str) -> String {
    match &table.schema {
        Some(schema) => format!("{column} = {}", connection.dialect().string_literal(schema)),
        None => format!("{column} = DATABASE()"),
    }
}
