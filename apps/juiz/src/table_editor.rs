use std::collections::{BTreeSet, HashMap, HashSet};

use juiz_core::change_set::{ChangeSet, EditedValue, RowKey};
use juiz_core::{CellValue, ColumnDefinition, QueryResult, SchemaObject, SchemaObjectKind};

/// A cell of a grid, by row and column index of what the grid shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GridCell {
    pub row: usize,
    pub column: usize,
}

impl GridCell {
    pub fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }
}

/// How a grid row differs from the loaded page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridRowState {
    Normal,
    Inserted,
    Deleted,
}

/// How the grid marks pending edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridOverlay {
    pub row_states: Vec<GridRowState>,
    pub edited_cells: HashSet<GridCell>,
    pub default_cells: HashSet<GridCell>,
    pub read_only_columns: HashSet<usize>,
}

/// What a grid row stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GridRowTarget {
    Existing { page_index: usize, key: Option<RowKey> },
    Inserted(u64),
}

/// The rows the grid shows: the loaded page with pending edits applied, followed by inserted rows.
#[derive(Clone, Debug)]
pub struct GridSnapshot {
    pub result: QueryResult,
    pub overlay: Option<GridOverlay>,
    pub targets: Vec<GridRowTarget>,
}

/// Pending edits of the open table, or of an editable query result, and whether it can be edited at all.
#[derive(Clone, Debug, Default)]
pub struct TableEditor {
    changes: Option<ChangeSet>,
    read_only_reason: Option<&'static str>,
    read_only_label: Option<&'static str>,
    read_only_columns: HashSet<String>,
    revision: u64,
    undo_stack: Vec<ChangeSet>,
    redo_stack: Vec<ChangeSet>,
}

const UNDO_LIMIT: usize = 200;

impl TableEditor {
    /// The uncommitted changes, when the table can be edited.
    pub fn changes(&self) -> Option<&ChangeSet> {
        self.changes.as_ref()
    }

    /// Why the table cannot be edited, as English source text.
    pub fn read_only_reason(&self) -> Option<&'static str> {
        self.read_only_reason
    }

    /// A few words for the lock label in the table header, such as "No primary key", as English source text.
    pub fn read_only_label(&self) -> Option<&'static str> {
        self.read_only_label
    }

    /// Goes up whenever the changes or the edited table change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_editable(&self) -> bool {
        self.changes.is_some()
    }

    pub fn has_changes(&self) -> bool {
        self.changes.as_ref().is_some_and(|changes| !changes.is_empty())
    }

    pub fn pending_count(&self) -> usize {
        self.changes.as_ref().map_or(0, ChangeSet::changed_row_count)
    }

    pub fn can_undo(&self) -> bool {
        self.is_editable() && !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        self.is_editable() && !self.redo_stack.is_empty()
    }

    /// Steps back one edit of the uncommitted changes.
    pub fn undo(&mut self) {
        let (Some(current), Some(previous)) = (self.changes.take(), self.undo_stack.pop()) else {
            return;
        };
        self.redo_stack.push(current);
        self.changes = Some(previous);
        self.revision += 1;
    }

    pub fn redo(&mut self) {
        if self.changes.is_none() || self.redo_stack.is_empty() {
            return;
        }
        let (Some(current), Some(next)) = (self.changes.take(), self.redo_stack.pop()) else {
            return;
        };
        self.undo_stack.push(current);
        self.changes = Some(next);
        self.revision += 1;
    }

    /// Starts editing `object`, or nothing. `extra_read_only_columns` names grid columns that are not table columns,
    /// such as expressions in a query result.
    pub fn reset(&mut self, object: Option<&SchemaObject>, columns: &[ColumnDefinition], read_only_safe_mode: bool, extra_read_only_columns: &HashSet<String>) {
        self.changes = None;
        self.read_only_reason = None;
        self.read_only_label = None;
        self.read_only_columns.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.revision += 1;
        let Some(object) = object.filter(|object| object.holds_rows()) else {
            return;
        };
        if read_only_safe_mode {
            self.read_only_reason = Some("Read-only: this connection's safe mode is Read-only. Change it from the connection button in the toolbar to edit.");
            self.read_only_label = Some("Safe mode: Read-only");
            return;
        }
        if object.kind != SchemaObjectKind::Table {
            self.read_only_reason = Some("Views are read-only.");
            self.read_only_label = Some("This is a view");
            return;
        }
        let primary_key: Vec<String> = columns.iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect();
        if primary_key.is_empty() {
            self.read_only_reason = Some("Read-only: this table has no primary key, so rows cannot be identified safely.");
            self.read_only_label = Some("No primary key");
            return;
        }
        self.read_only_columns = columns
            .iter()
            .filter(|column| holds_binary(&column.type_name))
            .map(|column| column.name.clone())
            .chain(extra_read_only_columns.iter().cloned())
            .collect();
        self.changes = Some(ChangeSet::new(object.table_reference(), primary_key, columns.iter().map(|column| column.name.clone()).collect()));
    }

    /// Starts editing a query result whose editability was planned elsewhere.
    pub fn reset_for_result(&mut self, changes: ChangeSet, read_only_columns: HashSet<String>) {
        self.reset(None, &[], false, &HashSet::new());
        self.read_only_columns = read_only_columns;
        self.changes = Some(changes);
    }

    /// Stops editing with a reason shown to the user, as English source text.
    pub fn make_read_only(&mut self, reason: &'static str, label: &'static str) {
        self.reset(None, &[], false, &HashSet::new());
        self.read_only_reason = Some(reason);
        self.read_only_label = Some(label);
    }

    /// Throws away the uncommitted changes. This can be undone.
    pub fn discard(&mut self) {
        self.mutate(|changes| {
            *changes = ChangeSet::new(changes.table().clone(), changes.primary_key().to_vec(), changes.columns().to_vec());
        });
    }

    /// Starts over with no changes and nothing to undo, after a commit or when leaving the page.
    pub fn clear(&mut self) {
        let Some(changes) = &self.changes else {
            return;
        };
        self.changes = Some(ChangeSet::new(changes.table().clone(), changes.primary_key().to_vec(), changes.columns().to_vec()));
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.revision += 1;
    }

    fn mutate(&mut self, body: impl FnOnce(&mut ChangeSet)) {
        let Some(before) = self.changes.clone() else {
            return;
        };
        let mut updated = before.clone();
        body(&mut updated);
        if updated == before {
            return;
        }
        self.undo_stack.push(before);
        if self.undo_stack.len() > UNDO_LIMIT {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        self.changes = Some(updated);
        self.revision += 1;
    }

    pub fn snapshot(&self, page: &QueryResult) -> GridSnapshot {
        let names: Vec<String> = page.columns.iter().map(|column| column.name.clone()).collect();
        let Some(changes) = &self.changes else {
            return GridSnapshot {
                result: page.clone(),
                overlay: None,
                targets: (0..page.rows.len()).map(|page_index| GridRowTarget::Existing { page_index, key: None }).collect(),
            };
        };

        let mut rows = Vec::with_capacity(page.rows.len() + changes.insertions().len());
        let mut states = Vec::with_capacity(rows.capacity());
        let mut targets = Vec::with_capacity(rows.capacity());
        let mut edited = HashSet::new();
        let mut defaults = HashSet::new();

        for (page_index, row) in page.rows.iter().enumerate() {
            let key = changes.key(row, &names);
            let mut shown = row.clone();
            if let Some(key) = &key {
                for (column, name) in names.iter().enumerate() {
                    let Some(value) = changes.pending_value(name, key) else {
                        continue;
                    };
                    shown[column] = display(value);
                    edited.insert(GridCell::new(page_index, column));
                    if *value == EditedValue::Default {
                        defaults.insert(GridCell::new(page_index, column));
                    }
                }
            }
            rows.push(shown);
            states.push(if key.as_ref().is_some_and(|key| changes.is_deleted(key)) { GridRowState::Deleted } else { GridRowState::Normal });
            targets.push(GridRowTarget::Existing { page_index, key });
        }

        for insertion in changes.insertions() {
            let row_index = rows.len();
            let mut shown = Vec::with_capacity(names.len());
            for (column, name) in names.iter().enumerate() {
                let value = insertion.values.get(name).cloned().unwrap_or(EditedValue::Default);
                shown.push(display(&value));
                let cell = GridCell::new(row_index, column);
                if value == EditedValue::Default {
                    defaults.insert(cell);
                } else {
                    edited.insert(cell);
                }
            }
            rows.push(shown);
            states.push(GridRowState::Inserted);
            targets.push(GridRowTarget::Inserted(insertion.id));
        }

        let read_only = names.iter().enumerate().filter(|(_, name)| self.read_only_columns.contains(*name)).map(|(index, _)| index).collect();
        GridSnapshot {
            result: QueryResult { columns: page.columns.clone(), rows, summary: page.summary.clone() },
            overlay: Some(GridOverlay { row_states: states, edited_cells: edited, default_cells: defaults, read_only_columns: read_only }),
            targets,
        }
    }

    pub fn can_edit(&self, cell: GridCell, snapshot: &GridSnapshot) -> bool {
        let Some(overlay) = &snapshot.overlay else {
            return false;
        };
        self.is_editable()
            && cell.row < snapshot.targets.len()
            && overlay.row_states[cell.row] != GridRowState::Deleted
            && !overlay.read_only_columns.contains(&cell.column)
    }

    pub fn set_value(&mut self, value: EditedValue, cell: GridCell, snapshot: &GridSnapshot, page: &QueryResult) {
        if !self.can_edit(cell, snapshot) || cell.column >= page.columns.len() {
            return;
        }
        let column = page.columns[cell.column].name.clone();
        match &snapshot.targets[cell.row] {
            GridRowTarget::Existing { page_index, key: Some(key) } => {
                let original = page.rows[*page_index][cell.column].clone();
                let key = key.clone();
                self.mutate(|changes| changes.set_value(value, &column, &key, &original));
            }
            GridRowTarget::Inserted(id) => {
                let id = *id;
                self.mutate(|changes| changes.set_inserted_value(value, &column, id));
            }
            GridRowTarget::Existing { key: None, .. } => {}
        }
    }

    pub fn insert_row(&mut self) {
        self.mutate(|changes| {
            changes.insert_row(HashMap::new());
        });
    }

    /// Copies the shown values of `rows` into new rows. Primary-key and binary columns are left to their defaults.
    pub fn duplicate_rows(&mut self, rows: &BTreeSet<usize>, snapshot: &GridSnapshot) {
        let Some(primary_key) = self.changes.as_ref().map(|changes| changes.primary_key().to_vec()) else {
            return;
        };
        let names: Vec<&str> = snapshot.result.columns.iter().map(|column| column.name.as_str()).collect();
        let read_only_columns = self.read_only_columns.clone();
        self.mutate(|changes| {
            for &row in rows.iter().filter(|row| **row < snapshot.result.rows.len()) {
                let mut values = HashMap::new();
                for (column, name) in names.iter().enumerate() {
                    let is_default = snapshot.overlay.as_ref().is_some_and(|overlay| overlay.default_cells.contains(&GridCell::new(row, column)));
                    if primary_key.iter().any(|key| key == name) || read_only_columns.contains(*name) || is_default {
                        continue;
                    }
                    match &snapshot.result.rows[row][column] {
                        CellValue::Null => {
                            values.insert(name.to_string(), EditedValue::Null);
                        }
                        CellValue::Text(text) => {
                            values.insert(name.to_string(), EditedValue::Text(text.clone()));
                        }
                        CellValue::Binary(_) => {}
                    }
                }
                changes.insert_row(values);
            }
        });
    }

    pub fn delete_rows(&mut self, rows: &BTreeSet<usize>, snapshot: &GridSnapshot) {
        self.mutate(|changes| {
            for &row in rows {
                match snapshot.targets.get(row) {
                    Some(GridRowTarget::Existing { key: Some(key), .. }) => changes.delete_row(key),
                    Some(GridRowTarget::Inserted(id)) => changes.remove_insertion(*id),
                    _ => {}
                }
            }
        });
    }

    pub fn restore_rows(&mut self, rows: &BTreeSet<usize>, snapshot: &GridSnapshot) {
        self.mutate(|changes| {
            for &row in rows {
                if let Some(GridRowTarget::Existing { key: Some(key), .. }) = snapshot.targets.get(row) {
                    changes.restore_row(key);
                }
            }
        });
    }
}

fn display(value: &EditedValue) -> CellValue {
    match value {
        EditedValue::Null => CellValue::Null,
        EditedValue::Text(text) => CellValue::Text(text.clone()),
        EditedValue::Default => CellValue::Text("DEFAULT".into()),
    }
}

/// Whether a column of this type holds bytes the grid cannot edit as text.
pub fn holds_binary(type_name: &str) -> bool {
    let lowered = type_name.to_lowercase();
    ["blob", "binary", "bytea", "geometry", "point", "polygon", "linestring"].iter().any(|kind| lowered.contains(kind)) || lowered.starts_with("bit")
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashSet};

    use juiz_core::change_set::EditedValue;
    use juiz_core::{CellValue, ColumnDefinition, QueryResult, ResultColumn, SchemaObject, SchemaObjectKind};

    use super::{GridCell, GridRowState, TableEditor, holds_binary};

    fn column(name: &str, type_name: &str, primary: bool) -> ColumnDefinition {
        ColumnDefinition { name: name.into(), type_name: type_name.into(), is_primary_key: primary, ..ColumnDefinition::default() }
    }

    fn page() -> QueryResult {
        QueryResult {
            columns: vec![ResultColumn::new("id", "int"), ResultColumn::new("name", "varchar"), ResultColumn::new("photo", "blob")],
            rows: vec![
                vec![CellValue::Text("1".into()), CellValue::Text("Ann".into()), CellValue::Null],
                vec![CellValue::Text("2".into()), CellValue::Text("Bob".into()), CellValue::Null],
            ],
            ..QueryResult::default()
        }
    }

    fn editor() -> TableEditor {
        let mut editor = TableEditor::default();
        let object = SchemaObject::new("people", SchemaObjectKind::Table, "app");
        editor.reset(Some(&object), &[column("id", "int", true), column("name", "varchar(20)", false), column("photo", "blob", false)], false, &HashSet::new());
        editor
    }

    #[test]
    fn explains_why_tables_cannot_be_edited() {
        let mut editor = TableEditor::default();
        let object = SchemaObject::new("people", SchemaObjectKind::Table, "app");
        editor.reset(Some(&object), &[column("name", "text", false)], false, &HashSet::new());
        assert_eq!(editor.read_only_label(), Some("No primary key"));
        editor.reset(Some(&object), &[column("id", "int", true)], true, &HashSet::new());
        assert_eq!(editor.read_only_label(), Some("Safe mode: Read-only"));
        let view = SchemaObject::new("v", SchemaObjectKind::View, "app");
        editor.reset(Some(&view), &[column("id", "int", true)], false, &HashSet::new());
        assert_eq!(editor.read_only_label(), Some("This is a view"));
        assert!(!editor.is_editable());
    }

    #[test]
    fn shows_edits_inserts_and_deletes_in_the_snapshot() {
        let mut editor = editor();
        let page = page();
        let snapshot = editor.snapshot(&page);
        editor.set_value(EditedValue::Text("Anna".into()), GridCell::new(0, 1), &snapshot, &page);
        editor.insert_row();
        let snapshot = editor.snapshot(&page);
        editor.delete_rows(&BTreeSet::from([1]), &snapshot);
        let snapshot = editor.snapshot(&page);
        let overlay = snapshot.overlay.as_ref().unwrap();
        assert_eq!(snapshot.result.rows[0][1], CellValue::Text("Anna".into()));
        assert_eq!(overlay.row_states, vec![GridRowState::Normal, GridRowState::Deleted, GridRowState::Inserted]);
        assert!(overlay.edited_cells.contains(&GridCell::new(0, 1)));
        assert!(overlay.default_cells.contains(&GridCell::new(2, 0)));
        assert_eq!(snapshot.result.rows[2][0], CellValue::Text("DEFAULT".into()));
        assert!(overlay.read_only_columns.contains(&2));
        assert!(!editor.can_edit(GridCell::new(1, 1), &snapshot));
        assert!(!editor.can_edit(GridCell::new(0, 2), &snapshot));
        assert_eq!(editor.pending_count(), 3);
    }

    #[test]
    fn undo_and_redo_step_through_edits() {
        let mut editor = editor();
        let page = page();
        let snapshot = editor.snapshot(&page);
        editor.set_value(EditedValue::Null, GridCell::new(1, 1), &snapshot, &page);
        editor.insert_row();
        assert!(editor.can_undo());
        editor.undo();
        assert_eq!(editor.pending_count(), 1);
        editor.undo();
        assert!(!editor.has_changes());
        editor.redo();
        assert_eq!(editor.pending_count(), 1);
        editor.discard();
        assert!(!editor.has_changes());
        editor.undo();
        assert_eq!(editor.pending_count(), 1);
        editor.clear();
        assert!(!editor.can_undo());
    }

    #[test]
    fn duplicates_rows_without_keys_or_binary_values() {
        let mut editor = editor();
        let page = page();
        let snapshot = editor.snapshot(&page);
        editor.duplicate_rows(&BTreeSet::from([0]), &snapshot);
        let inserted = &editor.changes().unwrap().insertions()[0];
        assert_eq!(inserted.values.get("name"), Some(&EditedValue::Text("Ann".into())));
        assert!(!inserted.values.contains_key("id"));
        assert!(!inserted.values.contains_key("photo"));
    }

    #[test]
    fn recognizes_binary_types() {
        assert!(holds_binary("LONGBLOB"));
        assert!(holds_binary("bit(1)"));
        assert!(holds_binary("bytea"));
        assert!(!holds_binary("varchar(10)"));
    }
}
