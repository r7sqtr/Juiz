use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::{CellValue, TableReference};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SchemaObjectKind {
    Table,
    View,
    Function,
    Procedure,
}

impl SchemaObjectKind {
    pub const ALL: [SchemaObjectKind; 4] = [SchemaObjectKind::Table, SchemaObjectKind::View, SchemaObjectKind::Function, SchemaObjectKind::Procedure];

    pub fn raw_value(self) -> &'static str {
        match self {
            SchemaObjectKind::Table => "table",
            SchemaObjectKind::View => "view",
            SchemaObjectKind::Function => "function",
            SchemaObjectKind::Procedure => "procedure",
        }
    }
}

/// An entry in the sidebar.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SchemaObject {
    pub name: String,
    pub kind: SchemaObjectKind,
    /// The schema on PostgreSQL, the database on MySQL.
    pub schema: String,
    /// Planner estimate of the row count, when the server keeps one.
    pub estimated_rows: Option<i64>,
    /// An engine-specific key that tells overloaded routines apart (the function OID on PostgreSQL).
    pub routine_key: Option<String>,
}

impl SchemaObject {
    pub fn new(name: impl Into<String>, kind: SchemaObjectKind, schema: impl Into<String>) -> Self {
        Self { name: name.into(), kind, schema: schema.into(), estimated_rows: None, routine_key: None }
    }

    pub fn id(&self) -> String {
        format!("{}:{}.{}#{}", self.kind.raw_value(), self.schema, self.name, self.routine_key.as_deref().unwrap_or(""))
    }

    pub fn table_reference(&self) -> TableReference {
        TableReference::new(Some(self.schema.clone()), self.name.clone())
    }

    pub fn holds_rows(&self) -> bool {
        matches!(self.kind, SchemaObjectKind::Table | SchemaObjectKind::View)
    }
}

/// A column as the catalog describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnDefinition {
    pub name: String,
    /// The type as the server spells it, such as `varchar(50)` or `timestamp with time zone`.
    pub type_name: String,
    pub is_nullable: bool,
    /// The default as the catalog reports it. On MySQL a string default is unquoted.
    pub default_value: Option<String>,
    pub is_primary_key: bool,
    /// MySQL's `EXTRA`, such as `auto_increment` or `on update CURRENT_TIMESTAMP`.
    pub extra: Option<String>,
    pub comment: Option<String>,
    /// MySQL's collation for text columns.
    pub collation: Option<String>,
}

impl ColumnDefinition {
    /// Generated (computed) columns cannot be changed from the structure view.
    pub fn is_generated(&self) -> bool {
        self.extra.as_deref().is_some_and(|extra| {
            let lowered = extra.to_lowercase();
            lowered.contains("generated") && !lowered.contains("default_generated")
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexDefinition {
    pub name: String,
    /// Column names in index order; expressions appear as written by the server.
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    /// The access method, such as BTREE, HASH or gin.
    pub method: Option<String>,
    /// Whether a PRIMARY KEY or UNIQUE constraint owns the index, so it cannot be dropped as an index.
    pub belongs_to_constraint: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForeignKeyDefinition {
    pub name: String,
    pub table: TableReference,
    pub columns: Vec<String>,
    pub referenced_table: TableReference,
    pub referenced_columns: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
}

impl ForeignKeyDefinition {
    pub fn id(&self) -> String {
        format!("{}.{}.{}", self.table.schema.as_deref().unwrap_or(""), self.table.name, self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerDefinition {
    pub name: String,
    /// BEFORE, AFTER or INSTEAD OF.
    pub timing: String,
    /// INSERT, UPDATE, DELETE or TRUNCATE, joined with OR.
    pub event: String,
    pub definition: String,
}

/// Groups foreign key rows of (table, name, column, referenced schema, referenced table, referenced column,
/// on update, on delete), one row per column pair in order, into foreign keys.
pub fn grouped_foreign_keys(rows: &[Vec<CellValue>], schema: &str) -> Vec<ForeignKeyDefinition> {
    let mut keys: Vec<ForeignKeyDefinition> = Vec::new();
    for row in rows.iter().filter(|row| row.len() == 8) {
        let (Some(table), Some(name), Some(column), Some(referenced_table), Some(referenced_column)) =
            (row[0].text(), row[1].text(), row[2].text(), row[4].text(), row[5].text())
        else {
            continue;
        };
        let source = TableReference::new(Some(schema.to_string()), table);
        if let Some(last) = keys.last_mut().filter(|last| last.name == name && last.table == source) {
            last.columns.push(column);
            last.referenced_columns.push(referenced_column);
        } else {
            keys.push(ForeignKeyDefinition {
                name,
                table: source,
                columns: vec![column],
                referenced_table: TableReference::new(Some(row[3].text().unwrap_or_else(|| schema.to_string())), referenced_table),
                referenced_columns: vec![referenced_column],
                on_update: row[6].text().unwrap_or_default(),
                on_delete: row[7].text().unwrap_or_default(),
            });
        }
    }
    keys
}

/// Groups two-column rows of (table, column) into column lists keyed by table, keeping row order within a table.
pub fn grouped_column_names(rows: &[Vec<CellValue>]) -> BTreeMap<String, Vec<String>> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows.iter().filter(|row| row.len() >= 2) {
        if let (Some(table), Some(column)) = (row[0].text(), row[1].text()) {
            grouped.entry(table).or_default().push(column);
        }
    }
    grouped
}

/// Sidebar order: tables, views, functions, procedures, each by name with numbers compared by value.
pub fn sorted_schema_objects(mut objects: Vec<SchemaObject>) -> Vec<SchemaObject> {
    objects.sort_by(|left, right| left.kind.cmp(&right.kind).then_with(|| natural_compare(&left.name, &right.name)));
    objects
}

/// Compares text the way Finder does: case-insensitively, with runs of digits compared as numbers.
pub fn natural_compare(left: &str, right: &str) -> Ordering {
    let mut left_chars = left.chars().peekable();
    let mut right_chars = right.chars().peekable();
    loop {
        match (left_chars.peek().copied(), right_chars.peek().copied()) {
            (None, None) => return left.cmp(right),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let mut left_number = String::new();
                while let Some(digit) = left_chars.peek().copied().filter(char::is_ascii_digit) {
                    left_number.push(digit);
                    left_chars.next();
                }
                let mut right_number = String::new();
                while let Some(digit) = right_chars.peek().copied().filter(char::is_ascii_digit) {
                    right_number.push(digit);
                    right_chars.next();
                }
                let left_trimmed = left_number.trim_start_matches('0');
                let right_trimmed = right_number.trim_start_matches('0');
                let ordering = left_trimmed.len().cmp(&right_trimmed.len()).then_with(|| left_trimmed.cmp(right_trimmed));
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            (Some(a), Some(b)) => {
                let ordering = a.to_lowercase().cmp(b.to_lowercase());
                if ordering != Ordering::Equal {
                    return ordering;
                }
                left_chars.next();
                right_chars.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_by_kind_then_name() {
        let objects = vec![
            SchemaObject::new("zeta", SchemaObjectKind::Function, "s"),
            SchemaObject::new("beta", SchemaObjectKind::Table, "s"),
            SchemaObject::new("alpha", SchemaObjectKind::View, "s"),
            SchemaObject::new("table10", SchemaObjectKind::Table, "s"),
            SchemaObject::new("table2", SchemaObjectKind::Table, "s"),
        ];
        let names: Vec<String> = sorted_schema_objects(objects).into_iter().map(|object| object.name).collect();
        assert_eq!(names, ["beta", "table2", "table10", "alpha", "zeta"]);
    }

    #[test]
    fn groups_foreign_key_rows_by_name() {
        let text = |value: &str| CellValue::Text(value.to_string());
        let rows = vec![
            vec![text("items"), text("fk_order"), text("order_id"), text("app"), text("orders"), text("id"), text("NO ACTION"), text("CASCADE")],
            vec![text("items"), text("fk_order"), text("line"), text("app"), text("orders"), text("line"), text("NO ACTION"), text("CASCADE")],
        ];
        let keys = grouped_foreign_keys(&rows, "app");
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].columns, ["order_id", "line"]);
        assert_eq!(keys[0].referenced_columns, ["id", "line"]);
        assert_eq!(keys[0].on_delete, "CASCADE");
    }
}
