use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{CellValue, DatabaseError, DatabaseKind, SqlDialect, TableReference};

/// A value entered in the grid.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EditedValue {
    Null,
    Text(String),
    /// The column's default. Only meaningful for inserted rows and `SET column = DEFAULT`.
    Default,
}

impl EditedValue {
    fn matches(&self, original: &CellValue) -> bool {
        match (self, original) {
            (EditedValue::Null, CellValue::Null) => true,
            (EditedValue::Text(edited), CellValue::Text(current)) => edited == current,
            _ => false,
        }
    }
}

/// A loaded row, identified by the primary-key values it had when it was read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RowKey {
    pub values: BTreeMap<String, CellValue>,
}

impl RowKey {
    pub fn new(values: BTreeMap<String, CellValue>) -> Self {
        Self { values }
    }
}

impl<K: Into<String>> FromIterator<(K, CellValue)> for RowKey {
    fn from_iter<I: IntoIterator<Item = (K, CellValue)>>(iter: I) -> Self {
        Self { values: iter.into_iter().map(|(column, value)| (column.into(), value)).collect() }
    }
}

/// What a [`ChangeStatement`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeStatementKind {
    Delete,
    Update,
    Insert,
    /// ALTER TABLE, CREATE INDEX and similar, from the structure view.
    Schema,
}

/// One statement produced from a change set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeStatement {
    pub kind: ChangeStatementKind,
    pub sql: String,
}

impl ChangeStatement {
    pub fn new(kind: ChangeStatementKind, sql: impl Into<String>) -> Self {
        Self { kind, sql: sql.into() }
    }

    /// Updates and deletes target one row by primary key; anything else means the row changed underneath us.
    pub fn expects_single_row(&self) -> bool {
        matches!(self.kind, ChangeStatementKind::Update | ChangeStatementKind::Delete)
    }
}

static NEXT_INSERTION_ID: AtomicU64 = AtomicU64::new(1);

/// A row added in the grid but not written yet. Columns missing from `values` take their default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InsertedRow {
    pub id: u64,
    pub values: HashMap<String, EditedValue>,
}

/// Edits to one table that have not been written yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeSet {
    table: TableReference,
    primary_key: Vec<String>,
    columns: Vec<String>,
    updates: HashMap<RowKey, HashMap<String, EditedValue>>,
    update_order: Vec<RowKey>,
    deletions: Vec<RowKey>,
    insertions: Vec<InsertedRow>,
}

impl ChangeSet {
    /// An empty change set. `columns` lists every column of the table, in display order.
    pub fn new(table: TableReference, primary_key: Vec<String>, columns: Vec<String>) -> Self {
        Self {
            table,
            primary_key,
            columns,
            updates: HashMap::new(),
            update_order: Vec::new(),
            deletions: Vec::new(),
            insertions: Vec::new(),
        }
    }

    pub fn table(&self) -> &TableReference {
        &self.table
    }

    pub fn primary_key(&self) -> &[String] {
        &self.primary_key
    }

    /// Every column of the table, in display order.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// New values per edited row, keyed by column.
    pub fn updates(&self) -> &HashMap<RowKey, HashMap<String, EditedValue>> {
        &self.updates
    }

    pub fn deletions(&self) -> &[RowKey] {
        &self.deletions
    }

    pub fn insertions(&self) -> &[InsertedRow] {
        &self.insertions
    }

    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.deletions.is_empty() && self.insertions.is_empty()
    }

    /// Rows touched: edited, deleted or inserted.
    pub fn changed_row_count(&self) -> usize {
        self.updates.len() + self.deletions.len() + self.insertions.len()
    }

    /// The key of a row read with `row_columns`, or `None` when a key column is missing.
    pub fn key(&self, row: &[CellValue], row_columns: &[String]) -> Option<RowKey> {
        let mut values = BTreeMap::new();
        for column in &self.primary_key {
            let index = row_columns.iter().position(|name| name == column)?;
            values.insert(column.clone(), row.get(index)?.clone());
        }
        Some(RowKey { values })
    }

    pub fn pending_value(&self, column: &str, row: &RowKey) -> Option<&EditedValue> {
        self.updates.get(row)?.get(column)
    }

    pub fn is_deleted(&self, row: &RowKey) -> bool {
        self.deletions.contains(row)
    }

    /// Stages a new value for an existing row. Setting the original value back removes the change.
    pub fn set_value(&mut self, value: EditedValue, column: &str, row: &RowKey, original: &CellValue) {
        if self.is_deleted(row) {
            return;
        }
        let mut columns_for_row = self.updates.get(row).cloned().unwrap_or_default();
        if value.matches(original) {
            columns_for_row.remove(column);
        } else {
            columns_for_row.insert(column.to_string(), value);
        }
        if columns_for_row.is_empty() {
            self.updates.remove(row);
            self.update_order.retain(|key| key != row);
        } else {
            if !self.updates.contains_key(row) {
                self.update_order.push(row.clone());
            }
            self.updates.insert(row.clone(), columns_for_row);
        }
    }

    pub fn delete_row(&mut self, row: &RowKey) {
        self.updates.remove(row);
        self.update_order.retain(|key| key != row);
        if !self.deletions.contains(row) {
            self.deletions.push(row.clone());
        }
    }

    pub fn restore_row(&mut self, row: &RowKey) {
        self.deletions.retain(|key| key != row);
    }

    /// Adds a row and returns its id; columns not in `values` take their default.
    pub fn insert_row(&mut self, values: HashMap<String, EditedValue>) -> u64 {
        let id = NEXT_INSERTION_ID.fetch_add(1, Ordering::Relaxed);
        self.insertions.push(InsertedRow { id, values });
        id
    }

    pub fn set_inserted_value(&mut self, value: EditedValue, column: &str, insertion: u64) {
        let Some(row) = self.insertions.iter_mut().find(|row| row.id == insertion) else {
            return;
        };
        if value == EditedValue::Default {
            row.values.remove(column);
        } else {
            row.values.insert(column.to_string(), value);
        }
    }

    pub fn remove_insertion(&mut self, id: u64) {
        self.insertions.retain(|row| row.id != id);
    }

    /// The statements that write these changes: deletes, then updates, then inserts.
    pub fn statements(&self, dialect: &SqlDialect) -> Vec<ChangeStatement> {
        let target = dialect.qualified_name(&self.table);
        let mut statements = Vec::new();

        for row in &self.deletions {
            statements.push(ChangeStatement::new(ChangeStatementKind::Delete, format!("DELETE FROM {target} WHERE {}", self.key_condition(row, dialect))));
        }

        for row in &self.update_order {
            let Some(changed) = self.updates.get(row).filter(|changed| !changed.is_empty()) else {
                continue;
            };
            let assignments: Vec<String> = self
                .columns
                .iter()
                .filter_map(|column| changed.get(column).map(|value| format!("{} = {}", dialect.quote_identifier(column), edited_literal(value, dialect))))
                .collect();
            statements.push(ChangeStatement::new(
                ChangeStatementKind::Update,
                format!("UPDATE {target} SET {} WHERE {}", assignments.join(", "), self.key_condition(row, dialect)),
            ));
        }

        for insertion in &self.insertions {
            let provided: Vec<(&String, &EditedValue)> = self
                .columns
                .iter()
                .filter_map(|column| insertion.values.get(column).filter(|value| **value != EditedValue::Default).map(|value| (column, value)))
                .collect();
            let sql = if provided.is_empty() {
                match dialect.kind {
                    DatabaseKind::MySql => format!("INSERT INTO {target} () VALUES ()"),
                    DatabaseKind::PostgreSql => format!("INSERT INTO {target} DEFAULT VALUES"),
                }
            } else {
                let names: Vec<String> = provided.iter().map(|(column, _)| dialect.quote_identifier(column)).collect();
                let values: Vec<String> = provided.iter().map(|(_, value)| edited_literal(value, dialect)).collect();
                format!("INSERT INTO {target} ({}) VALUES ({})", names.join(", "), values.join(", "))
            };
            statements.push(ChangeStatement::new(ChangeStatementKind::Insert, sql));
        }
        statements
    }

    fn key_condition(&self, row: &RowKey, dialect: &SqlDialect) -> String {
        let conditions: Vec<String> = self
            .primary_key
            .iter()
            .map(|column| match row.values.get(column) {
                None | Some(CellValue::Null) => format!("{} IS NULL", dialect.quote_identifier(column)),
                Some(value) => format!("{} = {}", dialect.quote_identifier(column), dialect.literal(value)),
            })
            .collect();
        conditions.join(" AND ")
    }
}

fn edited_literal(value: &EditedValue, dialect: &SqlDialect) -> String {
    match value {
        EditedValue::Null => "NULL".to_string(),
        EditedValue::Text(text) => dialect.string_literal(text),
        EditedValue::Default => "DEFAULT".to_string(),
    }
}

impl SqlDialect {
    /// A literal for a value read from the server, including binary values.
    pub fn literal(&self, value: &CellValue) -> String {
        match value {
            CellValue::Null => "NULL".to_string(),
            CellValue::Text(text) => self.string_literal(text),
            CellValue::Binary(bytes) => {
                let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                match self.kind {
                    DatabaseKind::MySql => format!("X'{hex}'"),
                    DatabaseKind::PostgreSql => format!("decode('{hex}', 'hex')"),
                }
            }
        }
    }
}

/// Why writing a change set failed. Nothing was written in either case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeApplyError {
    /// An update or delete matched a different number of rows than one.
    Conflict { statement: ChangeStatement, affected_rows: Option<u64> },
    Failed { statement: ChangeStatement, error: DatabaseError },
}

impl fmt::Display for ChangeApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChangeApplyError::Conflict { statement, affected_rows } => {
                let matched = affected_rows.map_or_else(|| "?".to_string(), |count| count.to_string());
                write!(formatter, "The row was changed or deleted by someone else (rows matched: {matched}). Nothing was saved.\n{}", statement.sql)
            }
            ChangeApplyError::Failed { statement, error } => write!(formatter, "{error}\nNothing was saved.\n{}", statement.sql),
        }
    }
}

impl std::error::Error for ChangeApplyError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    fn mysql() -> SqlDialect {
        SqlDialect::new(DatabaseKind::MySql, true)
    }

    fn postgres() -> SqlDialect {
        SqlDialect::new(DatabaseKind::PostgreSql, false)
    }

    fn columns() -> Vec<String> {
        vec!["id".into(), "label".into(), "note".into()]
    }

    fn changes() -> ChangeSet {
        ChangeSet::new(TableReference::new(Some("app".into()), "items"), vec!["id".into()], columns())
    }

    fn key(id: &str) -> RowKey {
        RowKey::from_iter([("id", CellValue::Text(id.into()))])
    }

    fn text(value: &str) -> CellValue {
        CellValue::Text(value.into())
    }

    fn edited(value: &str) -> EditedValue {
        EditedValue::Text(value.into())
    }

    fn sql(statements: Vec<ChangeStatement>) -> Vec<String> {
        statements.into_iter().map(|statement| statement.sql).collect()
    }

    #[test]
    fn builds_key_from_primary_key_columns() {
        let set = changes();

        assert_eq!(set.key(&[text("7"), text("x"), CellValue::Null], &columns()), Some(key("7")));
        assert_eq!(set.key(&[text("x")], &["label".to_string()]), None);
    }

    #[test]
    fn writes_update_with_escaped_values_and_original_key() {
        let mut set = changes();
        set.set_value(edited("it's"), "label", &key("1"), &text("one"));
        set.set_value(EditedValue::Null, "note", &key("1"), &text("n"));

        assert_eq!(
            set.statements(&mysql()),
            [ChangeStatement::new(ChangeStatementKind::Update, "UPDATE `app`.`items` SET `label` = 'it''s', `note` = NULL WHERE `id` = '1'")]
        );
    }

    #[test]
    fn editing_the_primary_key_still_targets_the_original_row() {
        let mut set = changes();
        set.set_value(edited("99"), "id", &key("1"), &text("1"));

        assert_eq!(sql(set.statements(&postgres())), [r#"UPDATE "app"."items" SET "id" = '99' WHERE "id" = '1'"#]);
    }

    #[test]
    fn restoring_the_original_value_removes_the_change() {
        let mut set = changes();
        set.set_value(edited("uno"), "label", &key("1"), &text("one"));
        set.set_value(edited("one"), "label", &key("1"), &text("one"));

        assert!(set.is_empty());
        assert!(set.statements(&mysql()).is_empty());
    }

    #[test]
    fn deleting_drops_pending_updates_of_that_row() {
        let mut set = changes();
        set.set_value(edited("uno"), "label", &key("1"), &text("one"));
        set.delete_row(&key("1"));
        set.set_value(edited("ignored"), "label", &key("1"), &text("one"));

        assert_eq!(set.statements(&mysql()), [ChangeStatement::new(ChangeStatementKind::Delete, "DELETE FROM `app`.`items` WHERE `id` = '1'")]);

        set.restore_row(&key("1"));
        assert!(set.is_empty());
    }

    #[test]
    fn uses_every_key_column_of_composite_keys() {
        let mut set = ChangeSet::new(
            TableReference::new(None, "order_items"),
            vec!["order_id".into(), "line_no".into()],
            vec!["order_id".into(), "line_no".into(), "sku".into()],
        );
        set.delete_row(&RowKey::from_iter([("order_id", text("1")), ("line_no", text("2"))]));

        assert_eq!(sql(set.statements(&postgres())), [r#"DELETE FROM "order_items" WHERE "order_id" = '1' AND "line_no" = '2'"#]);
    }

    #[test]
    fn inserts_only_provided_columns() {
        let mut set = changes();
        let id = set.insert_row(HashMap::from([("label".to_string(), edited("new")), ("note".to_string(), EditedValue::Default)]));
        set.set_inserted_value(EditedValue::Null, "note", id);

        assert_eq!(sql(set.statements(&mysql())), ["INSERT INTO `app`.`items` (`label`, `note`) VALUES ('new', NULL)"]);
    }

    #[test]
    fn inserts_all_defaults_per_dialect() {
        let mut set = changes();
        set.insert_row(HashMap::new());

        assert_eq!(sql(set.statements(&mysql())), ["INSERT INTO `app`.`items` () VALUES ()"]);
        assert_eq!(sql(set.statements(&postgres())), [r#"INSERT INTO "app"."items" DEFAULT VALUES"#]);
    }

    #[test]
    fn removing_an_insertion_leaves_nothing_to_write() {
        let mut set = changes();
        let id = set.insert_row(HashMap::from([("label".to_string(), edited("x"))]));
        set.remove_insertion(id);

        assert!(set.is_empty());
    }

    #[test]
    fn orders_deletes_then_updates_then_inserts() {
        let mut set = changes();
        set.insert_row(HashMap::from([("label".to_string(), edited("c"))]));
        set.set_value(edited("b"), "label", &key("2"), &text("two"));
        set.delete_row(&key("3"));

        let kinds: Vec<ChangeStatementKind> = set.statements(&mysql()).iter().map(|statement| statement.kind).collect();
        assert_eq!(kinds, [ChangeStatementKind::Delete, ChangeStatementKind::Update, ChangeStatementKind::Insert]);
        assert_eq!(set.changed_row_count(), 3);
    }

    #[test]
    fn writes_binary_keys_as_hex_literals() {
        assert_eq!(mysql().literal(&CellValue::Binary(vec![0x0A, 0xFF])), "X'0aff'");
        assert_eq!(postgres().literal(&CellValue::Binary(vec![0x0A, 0xFF])), "decode('0aff', 'hex')");
    }

    #[test]
    fn describes_apply_errors_with_the_statement() {
        let statement = ChangeStatement::new(ChangeStatementKind::Update, "UPDATE t SET a = '1' WHERE id = '1'");
        let conflict = ChangeApplyError::Conflict { statement: statement.clone(), affected_rows: Some(0) };
        let unknown = ChangeApplyError::Conflict { statement: statement.clone(), affected_rows: None };
        let failed = ChangeApplyError::Failed { statement, error: DatabaseError::new(ErrorKind::Server, "boom").with_code("1064") };

        assert_eq!(
            conflict.to_string(),
            "The row was changed or deleted by someone else (rows matched: 0). Nothing was saved.\nUPDATE t SET a = '1' WHERE id = '1'"
        );
        assert!(unknown.to_string().contains("(rows matched: ?)"));
        assert_eq!(failed.to_string(), "[1064] boom\nNothing was saved.\nUPDATE t SET a = '1' WHERE id = '1'");
    }
}
