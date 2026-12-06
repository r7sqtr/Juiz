//! Decides whether a query result can be edited like a table: every column read from a table must come from
//! the same table, and that table's primary key must be in the result.

use std::collections::HashSet;
use std::fmt;

use crate::{ColumnDefinition, ColumnSource, TableReference};

/// Why a query result cannot be edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadOnlyReason {
    /// No column was read straight from a table (only expressions, or a result the server does not trace).
    NoTable,
    /// Columns come from more than one table, as with a JOIN.
    SeveralTables,
    NoPrimaryKey,
    /// The table has a primary key, but not all of its columns are in the result.
    PrimaryKeyNotSelected,
}

impl fmt::Display for ReadOnlyReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            ReadOnlyReason::NoTable => "Read-only: the columns are not read straight from a table.",
            ReadOnlyReason::SeveralTables => "Read-only: the columns come from more than one table.",
            ReadOnlyReason::NoPrimaryKey => "Read-only: the table has no primary key, so rows cannot be identified safely.",
            ReadOnlyReason::PrimaryKeyNotSelected => "Read-only: add the table's primary key columns to the SELECT to edit.",
        })
    }
}

impl std::error::Error for ReadOnlyReason {}

/// The outcome of [`plan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Editability {
    /// `column_names` gives the table column for each result column, or a placeholder from `read_only_names`
    /// for expressions and repeated columns.
    Editable { table: TableReference, column_names: Vec<String>, read_only_names: HashSet<String> },
    ReadOnly(ReadOnlyReason),
}

/// The single table the sourced columns come from.
pub fn source_table(sources: &[Option<ColumnSource>]) -> Result<TableReference, ReadOnlyReason> {
    let mut found: Option<TableReference> = None;
    for table in sources.iter().flatten().map(ColumnSource::table_reference) {
        match &found {
            None => found = Some(table),
            Some(first) if *first != table => return Err(ReadOnlyReason::SeveralTables),
            Some(_) => {}
        }
    }
    found.ok_or(ReadOnlyReason::NoTable)
}

/// Maps each result column to a column of `table`, or explains why the result stays read-only.
pub fn plan(sources: &[Option<ColumnSource>], table: &TableReference, table_columns: &[ColumnDefinition]) -> Editability {
    let primary_key: Vec<&str> = table_columns.iter().filter(|column| column.is_primary_key).map(|column| column.name.as_str()).collect();
    if primary_key.is_empty() {
        return Editability::ReadOnly(ReadOnlyReason::NoPrimaryKey);
    }
    let known: HashSet<&str> = table_columns.iter().map(|column| column.name.as_str()).collect();
    let mut used: HashSet<&str> = HashSet::new();
    let mut names = Vec::with_capacity(sources.len());
    let mut read_only = HashSet::new();
    for (index, source) in sources.iter().enumerate() {
        match source {
            Some(source)
                if source.table_reference() == *table && known.contains(source.column.as_str()) && !used.contains(source.column.as_str()) =>
            {
                used.insert(source.column.as_str());
                names.push(source.column.clone());
            }
            _ => {
                let placeholder = format!("\u{1}expression{index}");
                names.push(placeholder.clone());
                read_only.insert(placeholder);
            }
        }
    }
    if !primary_key.iter().all(|column| used.contains(column)) {
        return Editability::ReadOnly(ReadOnlyReason::PrimaryKeyNotSelected);
    }
    Editability::Editable { table: table.clone(), column_names: names, read_only_names: read_only }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TableReference {
        TableReference::new(Some("app".into()), "people")
    }

    fn columns() -> Vec<ColumnDefinition> {
        vec![
            ColumnDefinition { name: "id".into(), type_name: "int".into(), is_nullable: false, is_primary_key: true, ..ColumnDefinition::default() },
            ColumnDefinition { name: "name".into(), type_name: "text".into(), is_nullable: true, is_primary_key: false, ..ColumnDefinition::default() },
        ]
    }

    fn source(column: &str) -> Option<ColumnSource> {
        source_in(column, "people")
    }

    fn source_in(column: &str, table: &str) -> Option<ColumnSource> {
        Some(ColumnSource { schema: Some("app".into()), table: table.into(), column: column.into() })
    }

    #[test]
    fn maps_aliases_and_expressions_to_table_columns() {
        let sources = vec![source("name"), source("id"), None, source("id")];

        let Editability::Editable { table: found, column_names: names, read_only_names: read_only } = plan(&sources, &table(), &columns()) else {
            panic!("expected an editable result");
        };
        assert_eq!(found, table());
        assert_eq!(names[0], "name");
        assert_eq!(names[1], "id");
        assert_eq!(read_only, HashSet::from([names[2].clone(), names[3].clone()]));
    }

    #[test]
    fn refuses_results_without_the_whole_key_or_from_several_tables() {
        let without_key: Vec<ColumnDefinition> = columns().into_iter().map(|column| ColumnDefinition { is_primary_key: false, ..column }).collect();

        assert_eq!(plan(&[source("name")], &table(), &columns()), Editability::ReadOnly(ReadOnlyReason::PrimaryKeyNotSelected));
        assert_eq!(plan(&[source("id")], &table(), &without_key), Editability::ReadOnly(ReadOnlyReason::NoPrimaryKey));
        assert_eq!(source_table(&[source("id"), source_in("id", "orders")]), Err(ReadOnlyReason::SeveralTables));
        assert_eq!(source_table(&[None, None]), Err(ReadOnlyReason::NoTable));
        assert_eq!(source_table(&[None, source("id")]), Ok(table()));
    }
}
