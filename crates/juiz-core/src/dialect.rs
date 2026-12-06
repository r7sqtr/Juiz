use std::sync::atomic::{AtomicU64, Ordering};

use crate::DatabaseKind;

/// A table, view, or other relation, optionally qualified by its schema (the database on MySQL).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TableReference {
    pub schema: Option<String>,
    pub name: String,
}

impl TableReference {
    pub fn new(schema: Option<String>, name: impl Into<String>) -> Self {
        Self { schema, name: name.into() }
    }
}

/// Comparison operators offered in the filter bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilterOperator {
    Equals,
    NotEquals,
    LessThan,
    LessThanOrEqual,
    GreaterThan,
    GreaterThanOrEqual,
    Contains,
    BeginsWith,
    IsIn,
    IsNull,
    IsNotNull,
}

impl FilterOperator {
    pub const ALL: [FilterOperator; 11] = [
        FilterOperator::Equals,
        FilterOperator::NotEquals,
        FilterOperator::LessThan,
        FilterOperator::LessThanOrEqual,
        FilterOperator::GreaterThan,
        FilterOperator::GreaterThanOrEqual,
        FilterOperator::Contains,
        FilterOperator::BeginsWith,
        FilterOperator::IsIn,
        FilterOperator::IsNull,
        FilterOperator::IsNotNull,
    ];

    pub fn needs_value(self) -> bool {
        !matches!(self, FilterOperator::IsNull | FilterOperator::IsNotNull)
    }

    /// The symbol shown for comparisons that have one; word operators are named by the app in the user's language.
    pub fn symbol(self) -> Option<&'static str> {
        match self {
            FilterOperator::Equals => Some("="),
            FilterOperator::NotEquals => Some("≠"),
            FilterOperator::LessThan => Some("<"),
            FilterOperator::LessThanOrEqual => Some("≤"),
            FilterOperator::GreaterThan => Some(">"),
            FilterOperator::GreaterThanOrEqual => Some("≥"),
            _ => None,
        }
    }
}

static NEXT_FILTER_ID: AtomicU64 = AtomicU64::new(1);

/// One condition of the filter bar, such as `name contains "abc"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnFilter {
    pub id: u64,
    pub column: String,
    pub comparison: FilterOperator,
    pub value: String,
}

impl ColumnFilter {
    pub fn new(column: impl Into<String>, comparison: FilterOperator, value: impl Into<String>) -> Self {
        Self { id: NEXT_FILTER_ID.fetch_add(1, Ordering::Relaxed), column: column.into(), comparison, value: value.into() }
    }
}

/// How rows of a table are narrowed down.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RowFilter {
    #[default]
    None,
    /// Conditions joined with AND.
    Conditions(Vec<ColumnFilter>),
    /// A WHERE clause typed by the user, used as is.
    RawWhere(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnSort {
    pub column: String,
    pub ascending: bool,
}

/// One page of a table, as the data grid asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TablePageRequest {
    pub table: TableReference,
    pub filter: RowFilter,
    pub sort: Option<ColumnSort>,
    /// Columns to order by when no sort is chosen, so pages stay stable. Usually the primary key.
    pub fallback_order: Vec<String>,
    pub limit: usize,
    pub offset: usize,
}

impl TablePageRequest {
    pub fn new(table: TableReference) -> Self {
        Self { table, filter: RowFilter::None, sort: None, fallback_order: Vec::new(), limit: 300, offset: 0 }
    }
}

/// Engine-specific SQL spelling: identifier quoting, string literals, and the statements the browser runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SqlDialect {
    pub kind: DatabaseKind,
    /// Whether the server treats `\` as an escape character inside string literals
    /// (MySQL without `NO_BACKSLASH_ESCAPES`, PostgreSQL with `standard_conforming_strings = off`).
    pub backslash_escapes: bool,
}

impl SqlDialect {
    pub fn new(kind: DatabaseKind, backslash_escapes: bool) -> Self {
        Self { kind, backslash_escapes }
    }

    pub fn quote_identifier(&self, name: &str) -> String {
        match self.kind {
            DatabaseKind::MySql => format!("`{}`", name.replace('`', "``")),
            DatabaseKind::PostgreSql => format!("\"{}\"", name.replace('"', "\"\"")),
        }
    }

    pub fn qualified_name(&self, table: &TableReference) -> String {
        match table.schema.as_deref().filter(|schema| !schema.is_empty()) {
            Some(schema) => format!("{}.{}", self.quote_identifier(schema), self.quote_identifier(&table.name)),
            None => self.quote_identifier(&table.name),
        }
    }

    pub fn string_literal(&self, value: &str) -> String {
        let mut escaped = if self.backslash_escapes { value.replace('\\', "\\\\") } else { value.to_string() };
        escaped = escaped.replace('\'', "''");
        format!("'{escaped}'")
    }

    /// `SELECT *` for one page of a table.
    pub fn select_page(&self, request: &TablePageRequest) -> String {
        format!("{} LIMIT {} OFFSET {}", self.select_all(request), request.limit, request.offset)
    }

    /// `SELECT *` with the page's filter and order but no limit, for exporting every matching row.
    pub fn select_all(&self, request: &TablePageRequest) -> String {
        let mut sql = format!("SELECT * FROM {}", self.qualified_name(&request.table));
        if let Some(condition) = self.where_clause(&request.filter) {
            sql.push_str(" WHERE ");
            sql.push_str(&condition);
        }
        if let Some(sort) = &request.sort {
            sql.push_str(" ORDER BY ");
            sql.push_str(&self.quote_identifier(&sort.column));
            sql.push_str(if sort.ascending { " ASC" } else { " DESC" });
        } else if !request.fallback_order.is_empty() {
            let columns: Vec<String> = request.fallback_order.iter().map(|column| self.quote_identifier(column)).collect();
            sql.push_str(" ORDER BY ");
            sql.push_str(&columns.join(", "));
        }
        sql
    }

    /// `SELECT COUNT(*)` with the same filter as the page.
    pub fn count_rows(&self, table: &TableReference, filter: &RowFilter) -> String {
        let mut sql = format!("SELECT COUNT(*) FROM {}", self.qualified_name(table));
        if let Some(condition) = self.where_clause(filter) {
            sql.push_str(" WHERE ");
            sql.push_str(&condition);
        }
        sql
    }

    /// The condition for `filter`, or `None` when it does not restrict anything.
    pub fn where_clause(&self, filter: &RowFilter) -> Option<String> {
        match filter {
            RowFilter::None => None,
            RowFilter::RawWhere(clause) => {
                let trimmed = clause.trim();
                (!trimmed.is_empty()).then(|| format!("({trimmed})"))
            }
            RowFilter::Conditions(conditions) => {
                if conditions.is_empty() {
                    return None;
                }
                let parts: Vec<String> = conditions.iter().map(|condition| self.condition(condition)).collect();
                Some(parts.join(" AND "))
            }
        }
    }

    fn condition(&self, filter: &ColumnFilter) -> String {
        let column = self.quote_identifier(&filter.column);
        let value = || self.string_literal(&filter.value);
        match filter.comparison {
            FilterOperator::Equals => format!("{column} = {}", value()),
            FilterOperator::NotEquals => format!("{column} <> {}", value()),
            FilterOperator::LessThan => format!("{column} < {}", value()),
            FilterOperator::LessThanOrEqual => format!("{column} <= {}", value()),
            FilterOperator::GreaterThan => format!("{column} > {}", value()),
            FilterOperator::GreaterThanOrEqual => format!("{column} >= {}", value()),
            FilterOperator::Contains => self.like(&column, &format!("%{}%", escape_like_wildcards(&filter.value))),
            FilterOperator::BeginsWith => self.like(&column, &format!("{}%", escape_like_wildcards(&filter.value))),
            FilterOperator::IsNull => format!("{column} IS NULL"),
            FilterOperator::IsNotNull => format!("{column} IS NOT NULL"),
            FilterOperator::IsIn => {
                let values: Vec<String> = filter
                    .value
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(|item| self.string_literal(item))
                    .collect();
                if values.is_empty() { "1 = 0".to_string() } else { format!("{column} IN ({})", values.join(", ")) }
            }
        }
    }

    fn like(&self, column: &str, pattern: &str) -> String {
        let subject = match self.kind {
            DatabaseKind::PostgreSql => format!("CAST({column} AS text)"),
            DatabaseKind::MySql => column.to_string(),
        };
        format!("{subject} LIKE {} ESCAPE {}", self.string_literal(pattern), self.string_literal("\\"))
    }
}

fn escape_like_wildcards(value: &str) -> String {
    value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mysql() -> SqlDialect {
        SqlDialect::new(DatabaseKind::MySql, true)
    }

    fn mysql_no_backslash() -> SqlDialect {
        SqlDialect::new(DatabaseKind::MySql, false)
    }

    fn postgres() -> SqlDialect {
        SqlDialect::new(DatabaseKind::PostgreSql, false)
    }

    #[test]
    fn quotes_identifiers_containing_quote_characters() {
        assert_eq!(mysql().quote_identifier("odd`name"), "`odd``name`");
        assert_eq!(postgres().quote_identifier(r#"odd"name"#), r#""odd""name""#);
        assert_eq!(postgres().qualified_name(&TableReference::new(Some("public".into()), "t")), r#""public"."t""#);
    }

    #[test]
    fn escapes_string_literals_for_the_server_mode() {
        assert_eq!(mysql().string_literal(r"it's a \ test"), r"'it''s a \\ test'");
        assert_eq!(mysql_no_backslash().string_literal(r"it's a \ test"), r"'it''s a \ test'");
        assert_eq!(postgres().string_literal(r"it's a \ test"), r"'it''s a \ test'");
    }

    #[test]
    fn builds_page_query_with_sort_and_paging() {
        let mut request = TablePageRequest::new(TableReference::new(Some("app".into()), "users"));
        request.sort = Some(ColumnSort { column: "created_at".into(), ascending: false });
        request.fallback_order = vec!["id".into()];
        request.offset = 600;
        assert_eq!(mysql().select_page(&request), "SELECT * FROM `app`.`users` ORDER BY `created_at` DESC LIMIT 300 OFFSET 600");
    }

    #[test]
    fn orders_by_fallback_columns_without_sort() {
        let mut request = TablePageRequest::new(TableReference::new(None, "items"));
        request.fallback_order = vec!["order_id".into(), "line_no".into()];
        assert_eq!(postgres().select_page(&request), r#"SELECT * FROM "items" ORDER BY "order_id", "line_no" LIMIT 300 OFFSET 0"#);
    }

    #[test]
    fn joins_conditions_with_and() {
        let filter = RowFilter::Conditions(vec![
            ColumnFilter::new("status", FilterOperator::Equals, "active"),
            ColumnFilter::new("deleted_at", FilterOperator::IsNull, ""),
            ColumnFilter::new("id", FilterOperator::IsIn, "1, 2,,3"),
        ]);
        assert_eq!(mysql().where_clause(&filter).unwrap(), "`status` = 'active' AND `deleted_at` IS NULL AND `id` IN ('1', '2', '3')");
    }

    #[test]
    fn escapes_wildcards_in_contains() {
        let filter = RowFilter::Conditions(vec![ColumnFilter::new("label", FilterOperator::Contains, r"100%_\")]);
        assert_eq!(mysql().where_clause(&filter).unwrap(), r"`label` LIKE '%100\\%\\_\\\\%' ESCAPE '\\'");
        assert_eq!(postgres().where_clause(&filter).unwrap(), r#"CAST("label" AS text) LIKE '%100\%\_\\%' ESCAPE '\'"#);
    }

    #[test]
    fn wraps_raw_where_and_ignores_blank() {
        assert_eq!(mysql().where_clause(&RowFilter::RawWhere(" a = 1 OR b = 2 ".into())).unwrap(), "(a = 1 OR b = 2)");
        assert_eq!(mysql().where_clause(&RowFilter::RawWhere("   ".into())), None);
        assert_eq!(mysql().where_clause(&RowFilter::Conditions(vec![])), None);
    }

    #[test]
    fn empty_in_list_matches_nothing() {
        let filter = RowFilter::Conditions(vec![ColumnFilter::new("id", FilterOperator::IsIn, " , ")]);
        assert_eq!(mysql().where_clause(&filter).unwrap(), "1 = 0");
    }

    #[test]
    fn count_uses_same_filter() {
        let filter = RowFilter::Conditions(vec![ColumnFilter::new("n", FilterOperator::GreaterThan, "10")]);
        assert_eq!(
            postgres().count_rows(&TableReference::new(Some("public".into()), "numbers"), &filter),
            r#"SELECT COUNT(*) FROM "public"."numbers" WHERE "n" > '10'"#
        );
    }
}
