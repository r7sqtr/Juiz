//! Completion while typing SQL: the word under the cursor and the tables, columns, JOIN conditions,
//! functions and keywords that fit there.

use std::collections::{BTreeMap, HashSet};

use juiz_core::{DatabaseKind, ForeignKeyDefinition, natural_compare};

use crate::scope::{SqlScope, eq_ignore_case, function_signatures};

/// The number of suggestions the editor asks for by default.
pub const DEFAULT_SUGGESTION_LIMIT: usize = 100;

/// Keywords offered by completion.
pub const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "LIKE",
    "BETWEEN",
    "EXISTS",
    "INSERT",
    "INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "OUTER",
    "CROSS",
    "ON",
    "USING",
    "GROUP",
    "BY",
    "ORDER",
    "ASC",
    "DESC",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "DISTINCT",
    "AS",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "UNION",
    "ALL",
    "WITH",
    "RETURNING",
    "CREATE",
    "ALTER",
    "DROP",
    "TABLE",
    "VIEW",
    "INDEX",
    "PRIMARY",
    "KEY",
    "FOREIGN",
    "REFERENCES",
    "DEFAULT",
    "CONSTRAINT",
    "UNIQUE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "TRUNCATE",
    "EXPLAIN",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "COALESCE",
    "CAST",
    "TRUE",
    "FALSE",
];

/// Names offered while typing SQL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlCompletionCatalog {
    pub tables: Vec<String>,
    /// Column names keyed by table name.
    pub columns_by_table: BTreeMap<String, Vec<String>>,
    /// Foreign keys between the tables, for suggesting JOIN conditions.
    pub foreign_keys: Vec<ForeignKeyDefinition>,
}

impl SqlCompletionCatalog {
    /// The columns of a table, matching its name case-insensitively when there is no exact match.
    pub(crate) fn columns_of(&self, table: &str) -> &[String] {
        self.columns_by_table
            .get(table)
            .or_else(|| self.columns_by_table.iter().find(|(name, _)| eq_ignore_case(name, table)).map(|(_, columns)| columns))
            .map_or(&[], Vec::as_slice)
    }
}

/// What a completion item inserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SqlCompletionItemKind {
    Table,
    Column,
    Keyword,
    Function,
    /// A JOIN condition built from a foreign key.
    Join,
}

/// One entry of the completion list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SqlCompletionItem {
    pub label: String,
    pub kind: SqlCompletionItemKind,
    /// For columns, the table or alias they belong to; for functions, the signature; for JOIN conditions, the
    /// foreign key name.
    pub detail: Option<String>,
    /// What to insert when it differs from the label, such as `COUNT(` for a function.
    pub insert_text: Option<String>,
}

impl SqlCompletionItem {
    pub fn new(label: impl Into<String>, kind: SqlCompletionItemKind) -> Self {
        Self { label: label.into(), kind, detail: None, insert_text: None }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_insert_text(mut self, insert_text: impl Into<String>) -> Self {
        self.insert_text = Some(insert_text.into());
        self
    }
}

/// The word under the cursor, and the table name before a dot if there is one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SqlCompletionContext {
    /// UTF-8 byte offset where the word being typed starts.
    pub word_start: usize,
    pub prefix: String,
    pub qualifier: Option<String>,
}

/// The word being typed at `location`, a UTF-8 byte offset into `text`. A location past the end is treated as
/// the end, and one inside a character as the start of that character.
pub fn context(text: &str, location: usize) -> SqlCompletionContext {
    let units = text.as_bytes();
    let mut cursor = location.min(units.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let mut start = cursor;
    while start > 0 && is_word_unit(units[start - 1]) {
        start -= 1;
    }
    let prefix = String::from_utf8_lossy(&units[start..cursor]).into_owned();

    let mut qualifier = None;
    if start > 0 && units[start - 1] == b'.' {
        let mut qualifier_start = start - 1;
        while qualifier_start > 0 && is_word_unit(units[qualifier_start - 1]) {
            qualifier_start -= 1;
        }
        if qualifier_start < start - 1 {
            qualifier = Some(String::from_utf8_lossy(&units[qualifier_start..start - 1]).into_owned());
        }
    }
    SqlCompletionContext { word_start: start, prefix, qualifier }
}

/// Candidates for `context` without looking at the rest of the statement.
pub fn suggestions(context: &SqlCompletionContext, catalog: &SqlCompletionCatalog, limit: usize) -> Vec<SqlCompletionItem> {
    suggestions_in(context, "", None, catalog, limit)
}

/// Candidates for `context` in `text`. After a dot: columns of the table or alias before it. After `ON`: JOIN
/// conditions from foreign keys. Otherwise columns of the statement's tables first, then tables, other columns,
/// functions (when `kind` is given) and keywords. Nothing but JOIN conditions is offered without a prefix.
pub fn suggestions_in(
    context: &SqlCompletionContext,
    text: &str,
    kind: Option<DatabaseKind>,
    catalog: &SqlCompletionCatalog,
    limit: usize,
) -> Vec<SqlCompletionItem> {
    let prefix = context.prefix.to_lowercase();
    let matches_prefix = |candidate: &str| candidate.to_lowercase().starts_with(&prefix);
    let scope = SqlScope::analyze(text, context.word_start, kind.unwrap_or(DatabaseKind::MySql));

    if let Some(qualifier) = &context.qualifier {
        let table = scope.table_named(qualifier).unwrap_or(qualifier);
        return catalog
            .columns_of(table)
            .iter()
            .filter(|column| matches_prefix(column))
            .take(limit)
            .map(|column| SqlCompletionItem::new(column, SqlCompletionItemKind::Column).with_detail(table))
            .collect();
    }

    let mut items = Vec::new();
    if scope.previous_word.as_deref() == Some("ON") {
        items.extend(join_conditions(&scope, catalog).into_iter().filter(|item| matches_prefix(&item.label)));
    }
    if prefix.is_empty() {
        items.truncate(limit);
        return items;
    }

    let mut seen_columns = HashSet::new();
    for binding in &scope.bindings {
        for column in catalog.columns_of(&binding.table).iter().filter(|column| matches_prefix(column)) {
            if seen_columns.insert(column.to_lowercase()) {
                items.push(SqlCompletionItem::new(column, SqlCompletionItemKind::Column).with_detail(binding.name()));
            }
        }
    }

    let mut tables: Vec<&String> = catalog.tables.iter().filter(|table| matches_prefix(table)).collect();
    tables.sort_by(|left, right| natural_compare(left, right));
    items.extend(tables.into_iter().map(|table| SqlCompletionItem::new(table, SqlCompletionItemKind::Table)));

    for (table, columns) in &catalog.columns_by_table {
        for column in columns.iter().filter(|column| matches_prefix(column)) {
            if seen_columns.insert(column.to_lowercase()) {
                items.push(SqlCompletionItem::new(column, SqlCompletionItemKind::Column).with_detail(table));
            }
        }
    }

    if let Some(kind) = kind {
        items.extend(function_signatures(kind).into_iter().filter(|function| matches_prefix(function.name)).map(|function| {
            SqlCompletionItem::new(function.name, SqlCompletionItemKind::Function)
                .with_detail(function.signature)
                .with_insert_text(function.insert_text())
        }));
    }

    items.extend(
        KEYWORDS
            .iter()
            .filter(|keyword| matches_prefix(keyword) && keyword.to_lowercase() != prefix)
            .map(|keyword| SqlCompletionItem::new(*keyword, SqlCompletionItemKind::Keyword)),
    );

    items.truncate(limit);
    items
}

/// `child.fk = parent.key` conditions between the table just joined and the other tables of the statement.
fn join_conditions(scope: &SqlScope, catalog: &SqlCompletionCatalog) -> Vec<SqlCompletionItem> {
    let Some((joined, others)) = scope.bindings.split_last() else {
        return Vec::new();
    };
    let mut items: Vec<SqlCompletionItem> = Vec::new();
    for other in others {
        for key in &catalog.foreign_keys {
            let pairs = key.columns.iter().zip(&key.referenced_columns);
            let condition = if eq_ignore_case(&key.table.name, &joined.table) && eq_ignore_case(&key.referenced_table.name, &other.table) {
                Some(
                    pairs
                        .map(|(column, referenced)| format!("{}.{column} = {}.{referenced}", joined.name(), other.name()))
                        .collect::<Vec<_>>()
                        .join(" AND "),
                )
            } else if eq_ignore_case(&key.table.name, &other.table) && eq_ignore_case(&key.referenced_table.name, &joined.table) {
                Some(
                    pairs
                        .map(|(column, referenced)| format!("{}.{referenced} = {}.{column}", joined.name(), other.name()))
                        .collect::<Vec<_>>()
                        .join(" AND "),
                )
            } else {
                None
            };
            if let Some(condition) = condition
                && !items.iter().any(|item| item.label == condition)
            {
                items.push(SqlCompletionItem::new(condition, SqlCompletionItemKind::Join).with_detail(&key.name));
            }
        }
    }
    items
}

fn is_word_unit(unit: u8) -> bool {
    unit.is_ascii_alphanumeric() || unit == b'_' || unit == b'$' || unit >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> SqlCompletionCatalog {
        SqlCompletionCatalog {
            tables: vec!["users".into(), "user_roles".into(), "orders".into()],
            columns_by_table: [
                ("users".to_string(), vec!["id".to_string(), "name".to_string(), "updated_at".to_string()]),
                ("orders".to_string(), vec!["id".to_string(), "user_id".to_string(), "total".to_string()]),
            ]
            .into(),
            foreign_keys: Vec::new(),
        }
    }

    fn labels(context: &SqlCompletionContext) -> Vec<String> {
        suggestions(context, &catalog(), DEFAULT_SUGGESTION_LIMIT).into_iter().map(|item| item.label).collect()
    }

    fn typed(word_start: usize, prefix: &str, qualifier: Option<&str>) -> SqlCompletionContext {
        SqlCompletionContext { word_start, prefix: prefix.into(), qualifier: qualifier.map(String::from) }
    }

    #[test]
    fn finds_word_and_qualifier_before_cursor() {
        assert_eq!(context("SELECT u.na", 11), typed(9, "na", Some("u")));
        assert_eq!(context("SELECT * FROM us", 16), typed(14, "us", None));
        assert!(context("SELECT ", 7).prefix.is_empty());
    }

    #[test]
    fn offers_tables_then_columns_then_keywords() {
        let labels = labels(&typed(0, "u", None));

        let first_two: HashSet<&str> = labels.iter().take(2).map(String::as_str).collect();
        assert_eq!(first_two, HashSet::from(["user_roles", "users"]));
        assert!(labels.iter().any(|label| label == "updated_at"));
        assert!(labels.iter().any(|label| label == "user_id"));
        assert!(labels.iter().any(|label| label == "UPDATE"));
        let position = |wanted: &str| labels.iter().position(|label| label == wanted);
        assert!(position("updated_at").zip(position("UPDATE")).is_some_and(|(column, keyword)| column < keyword));
    }

    #[test]
    fn limits_to_columns_of_qualifying_table() {
        assert_eq!(labels(&typed(0, "", Some("ORDERS"))), ["id", "user_id", "total"]);
    }

    #[test]
    fn offers_nothing_without_prefix() {
        assert!(suggestions(&typed(0, "", None), &catalog(), DEFAULT_SUGGESTION_LIMIT).is_empty());
    }

    #[test]
    fn lists_shared_column_names_once() {
        let labels = labels(&typed(0, "id", None));

        assert_eq!(labels.iter().filter(|label| *label == "id").count(), 1);
    }
}
