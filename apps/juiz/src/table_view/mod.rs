//! The table browser: what the center of a workspace shows in Table mode. A header with the open object's name, row
//! count and actions; then the filter bar, the pending changes, the data grid and the footer with paging; or the
//! structure of the table; or the definition of a routine.

mod change_preview;
pub(crate) mod controls;
#[cfg(all(test, feature = "snapshot"))]
mod dialog_tests;
mod filter_bar;
mod structure;

use std::collections::BTreeSet;
use std::time::Duration;

use juiz_core::change_set::EditedValue;
use juiz_core::result_tools::SelectionStatistics;
use juiz_core::{SchemaObject, SchemaObjectKind};
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use change_preview::{ChangePreview, open_change_preview};
use filter_bar::FilterBar;
use structure::{StructureView, structure_menu};

use crate::assets::icon;
use crate::commands::{CountRowsExactly, DeleteRows, DuplicateRows, Export, Find, ImportCsv, SetCellsDefault, SetCellsEmpty, SetCellsNull};
use crate::grid::{DataGrid, GridData, GridEvent};
use crate::i18n::{tr, trf};
use crate::inspector::{InspectedField, InspectorContent, InspectorEvent, InspectorView, open_json_viewer};
use crate::shell::chrome::Trigger;
use crate::table_editor::{GridCell, GridSnapshot};
use crate::theme::{CODE_FONT, Palette, ground_palette, holder_ground, is_see_through, palette};
use crate::workspace::{CenterView, ContentMode, Workspace, WorkspaceEvent, format_count};

const LOADING_DELAY: Duration = Duration::from_millis(500);
const STATISTICS_FRACTION_DIGITS: usize = 6;

/// Text at the 12-point size of the bars, for button labels that must not shrink with the component theme.
pub(crate) fn caption(text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).child(text.into())
}

/// Read-only SQL in the code editor, which highlights it and lets it be selected and copied.
pub(crate) struct SqlText {
    state: Entity<EditorState>,
    text: String,
}

impl SqlText {
    pub(crate) fn new(text: &str, window: &mut Window, cx: &mut App) -> Self {
        let initial = SharedString::from(text.to_string());
        let state = cx.new(|cx| EditorState::new(window, cx).language("sql").soft_wrap(false).line_number(false).default_value(initial));
        Self { state, text: text.to_string() }
    }

    /// Shows `text`, unless it is already shown.
    pub(crate) fn set(&mut self, text: &str, window: &mut Window, cx: &mut App) {
        if self.text == text {
            return;
        }
        self.text = text.to_string();
        let value = SharedString::from(text.to_string());
        self.state.update(cx, |state, cx| state.set_value(value, window, cx));
    }

    pub(crate) fn element(&self) -> impl IntoElement {
        Editor::new(&self.state).appearance(false).bordered(false).readonly(true).font_family(CODE_FONT).text_size(px(13.)).h_full()
    }
}

/// "12,345 rows" or "About 12,345 rows" for the table header, from the workspace's known row count.
pub fn row_count_description(known: Option<(i64, bool)>) -> Option<SharedString> {
    let (count, is_exact) = known?;
    let count = format_count(count);
    Some(if is_exact { trf("%@ rows", &[&count]) } else { trf("About %@ rows", &[&count]) })
}

/// The rows on this page, such as "1–300", or `None` when the page is empty.
pub fn page_range_text(page_index: usize, page_size: usize, row_count: usize) -> Option<String> {
    if row_count == 0 {
        return None;
    }
    let first = page_index * page_size + 1;
    Some(format!("{}–{}", format_count(first as i64), format_count((first + row_count - 1) as i64)))
}

/// "1 / 42", or "1" when the number of pages is not known.
pub fn pager_text(page: usize, page_count: Option<usize>) -> String {
    match page_count {
        Some(count) => format!("{} / {}", format_count(page as i64), format_count(count as i64)),
        None => format_count(page as i64),
    }
}

/// A decimal number in plain notation, such as `-1234.5678`, with thousands separators and at most six decimals,
/// rounded half up. Text that is not such a number is returned unchanged.
pub fn format_decimal(plain: &str) -> String {
    let (negative, digits) = match plain.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, plain),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return plain.to_string();
    }
    let mut kept: Vec<u8> = whole.bytes().chain(fraction.bytes().take(STATISTICS_FRACTION_DIGITS)).map(|byte| byte - b'0').collect();
    let fraction_length = fraction.len().min(STATISTICS_FRACTION_DIGITS);
    if fraction.as_bytes().get(STATISTICS_FRACTION_DIGITS).is_some_and(|byte| *byte >= b'5') {
        let mut position = kept.len();
        loop {
            if position == 0 {
                kept.insert(0, 1);
                break;
            }
            position -= 1;
            if kept[position] == 9 {
                kept[position] = 0;
            } else {
                kept[position] += 1;
                break;
            }
        }
    }
    let whole_length = kept.len() - fraction_length;
    let whole_digits: String = kept[..whole_length].iter().map(|digit| char::from(b'0' + digit)).collect();
    let fraction_digits: String = kept[whole_length..].iter().map(|digit| char::from(b'0' + digit)).collect();
    let fraction_digits = fraction_digits.trim_end_matches('0');
    let trimmed_whole = whole_digits.trim_start_matches('0');
    let whole_digits = if trimmed_whole.is_empty() { "0" } else { trimmed_whole };
    let mut grouped = String::with_capacity(whole_digits.len() + whole_digits.len() / 3);
    for (index, digit) in whole_digits.chars().enumerate() {
        if index > 0 && (whole_digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let is_zero = whole_digits == "0" && fraction_digits.is_empty();
    let sign = if negative && !is_zero { "-" } else { "" };
    if fraction_digits.is_empty() { format!("{sign}{grouped}") } else { format!("{sign}{grouped}.{fraction_digits}") }
}

/// "6 cells · Sum 163,680 · Avg 32,736" for the table footer; the average is left out when asked.
pub fn statistics_summary(statistics: &SelectionStatistics, include_average: bool) -> String {
    let mut parts = vec![trf("%@ cells", &[&format_count(statistics.cell_count as i64)]).to_string()];
    if let Some(sum) = &statistics.sum {
        parts.push(trf("Sum %@", &[&format_decimal(&sum.to_string())]).to_string());
    }
    if include_average && let Some(average) = &statistics.average {
        parts.push(trf("Avg %@", &[&format_decimal(&average.to_string())]).to_string());
    }
    parts.join(" · ")
}

/// Every total of the selected cells, one per line: count, NULLs, numbers, sum, average, minimum and maximum.
pub fn statistics_details(statistics: &SelectionStatistics) -> Vec<String> {
    let mut lines = vec![trf("%@ cells", &[&format_count(statistics.cell_count as i64)]).to_string()];
    if statistics.null_count > 0 {
        lines.push(trf("%@ NULL", &[&format_count(statistics.null_count as i64)]).to_string());
    }
    if let (Some(sum), Some(average), Some(minimum), Some(maximum)) = (&statistics.sum, &statistics.average, &statistics.minimum, &statistics.maximum) {
        if statistics.numeric_count != statistics.cell_count {
            lines.push(trf("%@ numbers", &[&format_count(statistics.numeric_count as i64)]).to_string());
        }
        lines.push(trf("Sum %@", &[&format_decimal(&sum.to_string())]).to_string());
        lines.push(trf("Avg %@", &[&format_decimal(&average.to_string())]).to_string());
        lines.push(trf("Min %@", &[&format_decimal(&minimum.to_string())]).to_string());
        lines.push(trf("Max %@", &[&format_decimal(&maximum.to_string())]).to_string());
    }
    lines
}

/// What the inspector shows for one row of the table grid.
pub struct RowInspection<'a> {
    pub snapshot: &'a GridSnapshot,
    pub row: usize,
    /// The row's number in the whole table, from 1.
    pub row_number: usize,
    /// The catalog type of each grid column.
    pub type_names: &'a [String],
    /// The open table's name, shown with the row's key values in the subtitle.
    pub table: Option<&'a str>,
    /// The table's primary key columns.
    pub key_columns: &'a [String],
    /// The column of the focused cell, which "Edit" opens when it can be edited.
    pub focused_column: Option<usize>,
}

/// The inspector's content for a row: "Row N", the table and key values, and every field with whether it can be
/// edited. `None` when the row is not in the grid.
pub fn row_inspector_content(inspection: &RowInspection<'_>, can_edit: impl Fn(GridCell) -> bool) -> Option<InspectorContent> {
    let snapshot = inspection.snapshot;
    let values = snapshot.result.rows.get(inspection.row)?;
    let fields: Vec<InspectedField> = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let cell = GridCell::new(inspection.row, index);
            InspectedField {
                index,
                name: snapshot.result.columns.get(index).map(|column| column.name.clone()).unwrap_or_default(),
                type_name: inspection.type_names.get(index).cloned().unwrap_or_default(),
                value: value.clone(),
                cell: Some(cell),
                is_editable: can_edit(cell),
            }
        })
        .collect();
    let subtitle = inspection.table.map(|table| {
        std::iter::once(table.to_string())
            .chain(fields.iter().filter(|field| inspection.key_columns.contains(&field.name)).map(|field| format!("{} {}", field.name, field.value.display_string())))
            .collect::<Vec<_>>()
            .join(" · ")
    });
    let edit_target = inspection
        .focused_column
        .filter(|column| fields.get(*column).is_some_and(|field| field.is_editable))
        .or_else(|| fields.iter().find(|field| field.is_editable).map(|field| field.index));
    Some(InspectorContent { title: trf("Row %@", &[&format_count(inspection.row_number as i64)]).to_string(), subtitle, fields, edit_target })
}

/// The table browser of a workspace. Create it with `cx.new(|cx| TableView::new(workspace, inspector, window, cx))`.
/// While the workspace shows the table, it puts the selected row in the inspector and applies the inspector's edits.
pub struct TableView {
    workspace: Entity<Workspace>,
    inspector: Entity<InspectorView>,
    grid: Entity<DataGrid>,
    filter_bar: Entity<FilterBar>,
    structure: Entity<StructureView>,
    definition: SqlText,
    /// The grid's rows as last handed to the grid, for the inspector.
    snapshot: GridSnapshot,
    shown_object: Option<String>,
    shown_revision: Option<u64>,
    statistics: Option<SelectionStatistics>,
    is_loading_visible: bool,
    loading_task: Option<Task<()>>,
    /// Set when rows were added; the grid selects the workspace's selected row once it has the new rows.
    selects_new_row: bool,
    _subscriptions: Vec<Subscription>,
}

impl TableView {
    pub fn new(workspace: Entity<Workspace>, inspector: Entity<InspectorView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let grid = cx.new(|cx| DataGrid::new(window, cx));
        let filter_bar = cx.new(|cx| FilterBar::new(workspace.clone(), window, cx));
        let structure = cx.new(|cx| StructureView::new(workspace.clone(), window, cx));
        let definition = SqlText::new("", window, cx);
        let subscriptions = vec![
            cx.subscribe(&workspace, |this, _, event: &WorkspaceEvent, cx| {
                if matches!(event, WorkspaceEvent::PageChanged) {
                    this.sync_grid(cx);
                }
            }),
            cx.observe_in(&workspace, window, |this, _, window, cx| this.workspace_changed(window, cx)),
            cx.subscribe_in(&grid, window, Self::on_grid_event),
            cx.subscribe(&inspector, |this, _, event: &InspectorEvent, cx| {
                let InspectorEvent::Edit { cell, value } = event;
                if this.workspace.read(cx).center == CenterView::Table {
                    let (cell, value) = (*cell, value.clone());
                    this.workspace.update(cx, |workspace, cx| workspace.edit(cell, value, cx));
                }
            }),
        ];
        let snapshot = workspace.read(cx).grid();
        let is_production = workspace.read(cx).profile().is_production;
        inspector.update(cx, |inspector, _| inspector.set_production(is_production));
        let mut view = Self {
            workspace,
            inspector,
            grid,
            filter_bar,
            structure,
            definition,
            snapshot,
            shown_object: None,
            shown_revision: None,
            statistics: None,
            is_loading_visible: false,
            loading_task: None,
            selects_new_row: false,
            _subscriptions: subscriptions,
        };
        view.sync_grid(cx);
        view.workspace_changed(window, cx);
        view
    }

    /// Whether the workspace shows a table or view page in Data mode, where row commands apply.
    fn is_table_page(&self, cx: &App) -> bool {
        let workspace = self.workspace.read(cx);
        workspace.center == CenterView::Table && workspace.opened_object().is_some_and(SchemaObject::holds_rows) && workspace.content_mode == ContentMode::Data
    }

    /// Hands the page with its pending edits to the grid, with the saved column layout when the table changed.
    fn sync_grid(&mut self, cx: &mut Context<Self>) {
        let (data, object, layout, dialect, revision) = {
            let workspace = self.workspace.read(cx);
            let object = workspace.opened_object().filter(|object| object.holds_rows()).cloned();
            let snapshot = workspace.grid();
            let data = GridData {
                column_types: (0..snapshot.result.columns.len()).map(|column| workspace.type_name(column)).collect(),
                key_columns: workspace.key_columns(),
                sort: workspace.sort().cloned(),
                row_number_offset: workspace.page_index() * workspace.page_size(),
                editable: workspace.editor.is_editable(),
                snapshot,
            };
            let changed = object.as_ref().map(SchemaObject::id) != self.shown_object;
            let layout = changed.then(|| workspace.column_layout(cx));
            (data, object, layout, workspace.dialect(), workspace.page_revision())
        };
        let reset_scroll = self.shown_revision != Some(revision);
        self.shown_revision = Some(revision);
        self.shown_object = object.as_ref().map(SchemaObject::id);
        self.snapshot = data.snapshot.clone();
        let new_row = if std::mem::take(&mut self.selects_new_row) { self.workspace.read(cx).selected_row } else { None };
        self.grid.update(cx, |grid, cx| {
            if let Some(layout) = layout {
                grid.set_layout(layout, cx);
                grid.set_copy_context(dialect, object.as_ref().map(SchemaObject::table_reference));
            }
            grid.set_data(data, reset_scroll, cx);
            if let Some(row) = new_row {
                grid.select_row(row, cx);
            }
        });
        self.refresh_inspector(cx);
        cx.notify();
    }

    fn workspace_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (definition, is_loading) = {
            let workspace = self.workspace.read(cx);
            let definition = workspace.opened_object().filter(|object| !object.holds_rows()).map(|_| workspace.definition().map(str::to_string).unwrap_or_else(|| tr("Loading…").to_string()));
            (definition, workspace.is_loading())
        };
        if let Some(text) = definition {
            self.definition.set(&text, window, cx);
        }
        self.update_loading(is_loading, cx);
        self.refresh_inspector(cx);
        cx.notify();
    }

    /// Shows "Loading…" only when loading takes longer than half a second.
    fn update_loading(&mut self, is_loading: bool, cx: &mut Context<Self>) {
        if !is_loading {
            self.loading_task = None;
            self.is_loading_visible = false;
            return;
        }
        if self.is_loading_visible || self.loading_task.is_some() {
            return;
        }
        self.loading_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.loading_task = None;
                this.is_loading_visible = this.workspace.read(cx).is_loading();
                cx.notify();
            });
        }));
    }

    fn row_content(&self, row: usize, cx: &App) -> Option<InspectorContent> {
        let workspace = self.workspace.read(cx);
        let type_names: Vec<String> = (0..self.snapshot.result.columns.len()).map(|column| workspace.type_name(column)).collect();
        let key_columns: Vec<String> = workspace.columns().iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect();
        let inspection = RowInspection {
            snapshot: &self.snapshot,
            row,
            row_number: workspace.page_index() * workspace.page_size() + row + 1,
            type_names: &type_names,
            table: workspace.opened_object().map(|object| object.name.as_str()),
            key_columns: &key_columns,
            focused_column: workspace.grid_selected_cells.first().map(|cell| cell.column),
        };
        row_inspector_content(&inspection, |cell| workspace.editor.can_edit(cell, &self.snapshot))
    }

    /// Puts the selected row in the inspector while the workspace shows the table.
    fn refresh_inspector(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        if workspace.center != CenterView::Table {
            return;
        }
        let content = workspace.selected_row.and_then(|row| self.row_content(row, cx));
        self.inspector.update(cx, |inspector, cx| inspector.set_content(content, cx));
    }

    fn sync_selection(&mut self, cx: &mut Context<Self>) {
        let (rows, cells, focused) = {
            let grid = self.grid.read(cx);
            (grid.selected_rows(), grid.selected_cells(), grid.focused_row())
        };
        self.workspace.update(cx, |workspace, _| {
            workspace.grid_selected_rows = rows;
            workspace.grid_selected_cells = cells;
            workspace.selected_row = focused;
        });
        self.refresh_inspector(cx);
        cx.notify();
    }

    fn on_grid_event(&mut self, grid: &Entity<DataGrid>, event: &GridEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            GridEvent::SortRequested(column) => {
                let column = column.clone();
                self.workspace.update(cx, |workspace, cx| workspace.cycle_sort(column, cx));
            }
            GridEvent::Edit { cell, value } => {
                let (cell, value) = (*cell, value.clone());
                self.workspace.update(cx, |workspace, cx| workspace.edit(cell, value, cx));
            }
            GridEvent::SelectionChanged => self.sync_selection(cx),
            GridEvent::StatisticsChanged(statistics) => {
                self.statistics = statistics.clone();
                cx.notify();
            }
            GridEvent::LayoutChanged(layout) => {
                let layout = layout.clone();
                self.workspace.update(cx, |workspace, cx| workspace.save_column_layout(layout, cx));
            }
            GridEvent::ShowJson { row, column } => self.show_json(*row, *column, window, cx),
            GridEvent::InsertRow => {
                self.selects_new_row = true;
                self.workspace.update(cx, |workspace, cx| workspace.insert_row(cx));
            }
            GridEvent::DuplicateRows(rows) => {
                self.selects_new_row = true;
                self.workspace.update(cx, |workspace, cx| workspace.duplicate_rows(rows, cx));
            }
            GridEvent::DeleteRows(rows) => self.workspace.update(cx, |workspace, cx| workspace.delete_rows(rows, cx)),
            GridEvent::RestoreRows(rows) => self.workspace.update(cx, |workspace, cx| workspace.restore_rows(rows, cx)),
            GridEvent::SetCells(value) => {
                let cells = grid.read(cx).selected_cells();
                let value = value.clone();
                self.workspace.update(cx, |workspace, cx| {
                    workspace.grid_selected_cells = cells;
                    workspace.set_selected_cells(value, cx);
                });
            }
            GridEvent::Undo => self.undo(cx),
            GridEvent::Redo => self.redo(cx),
        }
    }

    fn show_json(&mut self, row: usize, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.row_content(row, cx).and_then(|content| content.fields.into_iter().find(|field| field.index == column)) else {
            return;
        };
        let is_production = self.workspace.read(cx).profile().is_production;
        let workspace = self.workspace.downgrade();
        open_json_viewer(field, is_production, window, cx, move |cell, value, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.edit(cell, value, cx));
        });
    }

    /// The rows row commands act on: the grid's selected rows, or the selected row.
    fn target_rows(&self, cx: &App) -> BTreeSet<usize> {
        let workspace = self.workspace.read(cx);
        if workspace.grid_selected_rows.is_empty() { workspace.selected_row.into_iter().collect() } else { workspace.grid_selected_rows.clone() }
    }

    /// Opens the review of the pending edits, as Review and Commit (⌘S) does.
    pub fn review_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        if !workspace.editor.is_editable() || !workspace.editor.has_changes() || workspace.is_committing() {
            return;
        }
        let preview = ChangePreview {
            title: tr("Commit these changes?"),
            message: workspace
                .change_summary()
                .unwrap_or_else(|| tr("These statements run in one transaction. If any of them fails, or an edited row was changed by someone else, nothing is saved.")),
            sql: workspace.change_preview_sql(),
            commit_title: tr("Commit"),
            profile: workspace.profile().clone(),
            database: workspace.confirmation_name(),
            safe_mode: workspace.safe_mode(),
        };
        let committing = self.workspace.clone();
        open_change_preview(
            preview,
            self.workspace.clone(),
            Workspace::is_committing,
            move |window, cx| {
                let writing = committing.update(cx, |workspace, cx| {
                    workspace.set_error(None, cx);
                    workspace.commit_changes(true, cx)
                });
                window
                    .spawn(cx, async move |cx| {
                        if writing.await {
                            let _ = cx.update(|window, cx| window.close_dialog(cx));
                        }
                    })
                    .detach();
            },
            |_, _| {},
            window,
            cx,
        );
    }

    /// Throws away the pending edits. This can be undone.
    pub fn discard_changes(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        if workspace.editor.is_editable() && workspace.editor.has_changes() && !workspace.is_committing() {
            self.workspace.update(cx, |workspace, cx| workspace.discard_changes(cx));
        }
    }

    /// Adds a row to an editable table, showing its data first.
    pub fn add_row(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        if !workspace.editor.is_editable() || !workspace.opened_object().is_some_and(SchemaObject::holds_rows) {
            return;
        }
        self.selects_new_row = true;
        self.workspace.update(cx, |workspace, cx| {
            if workspace.content_mode != ContentMode::Data {
                workspace.show_data(cx);
            }
            workspace.insert_row(cx);
        });
    }

    pub fn duplicate_rows(&mut self, cx: &mut Context<Self>) {
        let rows = self.target_rows(cx);
        if self.workspace.read(cx).editor.is_editable() && !rows.is_empty() {
            self.selects_new_row = true;
            self.workspace.update(cx, |workspace, cx| workspace.duplicate_rows(&rows, cx));
        }
    }

    pub fn delete_rows(&mut self, cx: &mut Context<Self>) {
        let rows = self.target_rows(cx);
        if self.is_table_page(cx) && self.workspace.read(cx).editor.is_editable() && !rows.is_empty() {
            self.workspace.update(cx, |workspace, cx| workspace.delete_rows(&rows, cx));
        }
    }

    /// Sets every selected cell that can be edited to `value`.
    pub fn set_cells(&mut self, value: EditedValue, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        if self.is_table_page(cx) && workspace.editor.is_editable() && !workspace.grid_selected_cells.is_empty() {
            self.workspace.update(cx, |workspace, cx| workspace.set_selected_cells(value, cx));
        }
    }

    pub fn count_rows_exactly(&mut self, cx: &mut Context<Self>) {
        if self.is_table_page(cx) {
            self.workspace.update(cx, |workspace, cx| workspace.count_exactly(cx));
        }
    }

    /// Opens the grid's find bar.
    /// Moves keyboard focus to the grid.
    pub fn focus_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.grid.focus_handle(cx);
        focus.focus(window, cx);
    }

    pub fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_table_page(cx) {
            self.grid.update(cx, |grid, cx| grid.show_find(window, cx));
        }
    }

    pub fn show_data(&mut self, cx: &mut Context<Self>) {
        if self.workspace.read(cx).opened_object().is_some_and(SchemaObject::holds_rows) {
            self.workspace.update(cx, |workspace, cx| workspace.show_data(cx));
        }
    }

    pub fn show_structure(&mut self, cx: &mut Context<Self>) {
        if self.workspace.read(cx).opened_object().is_some_and(SchemaObject::holds_rows) {
            self.workspace.update(cx, |workspace, cx| workspace.show_structure(cx));
        }
    }

    /// Opens the export of the open table's rows.
    pub fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_table_page(cx) {
            return;
        }
        let Some(object) = self.workspace.read(cx).opened_object().cloned() else {
            return;
        };
        crate::transfer::show_export(self.workspace.clone(), crate::transfer::ExportSource::Table(object), window, cx);
    }

    /// Opens the import of a CSV or TSV file into the open table.
    pub fn import_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_table = self.workspace.read(cx).opened_object().is_some_and(|object| object.kind == SchemaObjectKind::Table);
        if self.is_table_page(cx) && is_table {
            crate::transfer::show_import(self.workspace.clone(), window, cx);
        }
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        if self.workspace.read(cx).editor.can_undo() {
            self.workspace.update(cx, |workspace, cx| workspace.undo_edit(cx));
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        if self.workspace.read(cx).editor.can_redo() {
            self.workspace.update(cx, |workspace, cx| workspace.redo_edit(cx));
        }
    }

    fn header(&self, object: &SchemaObject, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        let holds_rows = object.holds_rows();
        let count = holds_rows.then(|| row_count_description(workspace.known_row_count())).flatten();
        let mode = workspace.content_mode;
        let busy = workspace.is_loading() && !workspace.page().columns.is_empty();
        let actions = match (holds_rows, mode) {
            (false, _) => None,
            (true, ContentMode::Data) => Some(self.data_actions(cx)),
            (true, ContentMode::Structure) => Some(self.structure_actions(object, cx)),
        };
        let view = cx.entity().downgrade();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .pl(px(14.))
            .pr(px(10.))
            .h(px(42.))
            .bg(ground_palette(cx).window)
            .border_b_1()
            .border_color(colors.separator)
            .child(div().min_w_0().overflow_hidden().text_ellipsis_middle().whitespace_nowrap().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(object.name.clone()))
            .when_some(count, |header, count| {
                header.child(div().flex_none().whitespace_nowrap().text_size(px(12.)).text_color(colors.secondary).font_features(controls::tabular_digits()).child(count))
            })
            .when(holds_rows, |header| {
                header.child(
                    div().flex_none().ml(px(6.)).child(controls::segmented(
                        "table-content-mode",
                        vec![(ContentMode::Data, tr("Data")), (ContentMode::Structure, tr("Structure"))],
                        mode,
                        move |chosen, _, cx| {
                            let _ = view.update(cx, |this, cx| match chosen {
                                ContentMode::Data => this.show_data(cx),
                                ContentMode::Structure => this.show_structure(cx),
                            });
                        },
                        cx,
                    )),
                )
            })
            .child(div().flex_1().min_w(px(8.)))
            .when(busy, |header| header.child(Spinner::new().xsmall().color(colors.secondary)))
            .children(actions)
            .into_any_element()
    }

    fn data_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        let filter_count = workspace.applied_filter_count();
        let read_only = workspace.editor.read_only_label().map(|label| (tr(label), workspace.editor.read_only_reason().map(tr)));
        let editable = workspace.editor.is_editable();
        let grid_focus = self.grid.read(cx).focus_handle(cx);
        let menu_workspace = self.workspace.clone();
        let menu_grid = self.grid.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child(
                controls::tooltip(controls::push_button("table-filter", cx), tr("Show or hide the filter conditions"))
                    .child(Icon::new(IconName::Frame).path(icon("list-filter")).size(px(14.)))
                    .child(tr("Filter"))
                    .when(filter_count > 0, |button| button.child(controls::badge(filter_count, cx)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.workspace.update(cx, |workspace, cx| {
                            workspace.is_filter_bar_requested = !workspace.is_filter_bar_requested;
                            cx.notify();
                        });
                    })),
            )
            .map(|actions| match read_only {
                Some((label, reason)) => actions.child(read_only_label("table-read-only", label, reason, colors)),
                None if editable => actions.child(
                    controls::tooltip(controls::push_button("table-add-row", cx), tr("Add a row (⌘I)"))
                        .child(Icon::new(IconName::Plus).size(px(12.)))
                        .child(tr("Add Row"))
                        .on_click(cx.listener(|this, _, _, cx| this.add_row(cx))),
                ),
                None => actions,
            })
            .child(more_button("table-more", cx).dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, cx| {
                let workspace = menu_workspace.read(cx);
                let editable = workspace.editor.is_editable();
                let has_rows = !workspace.grid_selected_rows.is_empty() || workspace.selected_row.is_some();
                let has_cells = !workspace.grid_selected_cells.is_empty();
                let is_table = workspace.opened_object().is_some_and(|object| object.kind == SchemaObjectKind::Table);
                let columns_grid = menu_grid.clone();
                menu.action_context(grid_focus.clone())
                    .menu_with_enable(tr("Duplicate Selected Rows"), Box::new(DuplicateRows), editable && has_rows)
                    .menu_with_enable(tr("Delete Selected Rows"), Box::new(DeleteRows), editable && has_rows)
                    .separator()
                    .menu_with_enable(tr("Set Cells to NULL"), Box::new(SetCellsNull), editable && has_cells)
                    .menu_with_enable(tr("Set Cells to Empty String"), Box::new(SetCellsEmpty), editable && has_cells)
                    .menu_with_enable(tr("Set Cells to DEFAULT"), Box::new(SetCellsDefault), editable && has_cells)
                    .separator()
                    .menu(tr("EXPORT"), Box::new(Export))
                    .menu_with_enable(tr("Import CSV"), Box::new(ImportCsv), is_table)
                    .separator()
                    .menu(tr("Count Rows Exactly"), Box::new(CountRowsExactly))
                    .submenu(tr("Show Columns"), window, cx, move |menu, _, cx| column_visibility_menu(&columns_grid, menu, cx))
                    .menu(tr("Find"), Box::new(Find))
            }))
            .into_any_element()
    }

    fn structure_actions(&self, object: &SchemaObject, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let reason = self.workspace.read(cx).structure_read_only_reason();
        let structure = self.structure.clone();
        let actions = div().flex().flex_none().items_center().gap(px(8.));
        match reason {
            Some(reason) => actions.child(read_only_label("structure-read-only", tr("Read-only"), Some(reason), colors)).into_any_element(),
            None if object.kind == SchemaObjectKind::Table => actions
                .child(
                    controls::push_button("structure-add-column", cx)
                        .child(Icon::new(IconName::Plus).size(px(12.)))
                        .child(tr("Add Column"))
                        .on_click(cx.listener(|this, _, window, cx| this.structure.update(cx, |structure, cx| structure.open_column_editor(None, window, cx)))),
                )
                .child(more_button("structure-more", cx).dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, cx| structure_menu(&structure, menu, cx)))
                .into_any_element(),
            None => actions.into_any_element(),
        }
    }

    fn error_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let message = self.workspace.read(cx).error_message()?.to_string();
        Some(
            div()
                .flex()
                .flex_none()
                .items_start()
                .gap_2()
                .px(px(14.))
                .py(px(8.))
                .bg(colors.production_background)
                .text_size(px(12.))
                .child(Icon::new(IconName::TriangleAlert).size(px(14.)).text_color(colors.error_text).flex_none())
                .child(div().flex_1().min_w_0().child(message))
                .child(controls::link_button("table-error-close", tr("Close"), None, cx.listener(|this, _, _, cx| this.workspace.update(cx, |workspace, cx| workspace.set_error(None, cx))), cx))
                .into_any_element(),
        )
    }

    fn error_state(&self, object: &SchemaObject, message: String, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .p(px(24.))
            .bg(ground_palette(cx).content)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(560.))
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.error_text)
                            .child(Icon::new(IconName::TriangleAlert).size(px(14.)))
                            .child(trf("Could not load %@.", &[&object.name])),
                    )
                    .child(div().w_full().p(px(10.)).rounded(px(4.)).border_1().border_color(colors.separator).bg(colors.window).font_family(CODE_FONT).text_size(px(12.)).child(message))
                    .child(div().flex().child(controls::push_button("table-retry", cx).child(tr("Try Again")).on_click(cx.listener(|this, _, _, cx| this.workspace.update(cx, |workspace, cx| workspace.reload_columns(cx)))))),
            )
            .into_any_element()
    }

    fn pending_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        if !workspace.editor.has_changes() {
            return None;
        }
        let count = workspace.pending_count();
        let is_committing = workspace.is_committing();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .pl(px(14.))
                .pr(px(10.))
                .h(px(36.))
                .bg(colors.pending_bar)
                .text_color(colors.pending_text)
                .text_size(px(12.))
                .border_b_1()
                .border_color(colors.separator)
                .child(Icon::new(IconName::Frame).path(icon("pencil")).size(px(12.)).flex_none())
                .child(div().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD).child(trf("Uncommitted changes: %lld", &[&count])))
                .child(div().whitespace_nowrap().opacity(0.8).child(tr("⌘Z to undo")))
                .child(div().flex_1().min_w(px(8.)))
                .child(
                    controls::tooltip(controls::push_button("table-discard", cx), tr("Throw away the uncommitted changes (⇧⌘⌫)"))
                        .text_color(colors.destructive_text)
                        .child(tr("Discard"))
                        .on_click(cx.listener(|this, _, _, cx| this.discard_changes(cx))),
                )
                .child({
                    let review = controls::tooltip(controls::primary_button("table-review", cx), tr("Check the SQL, then write the changes in one transaction (⌘S)")).child(tr("Review and Commit"));
                    if is_committing { controls::disabled_push_button(review) } else { review.on_click(cx.listener(|this, _, window, cx| this.review_changes(window, cx))) }
                })
                .into_any_element(),
        )
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        let range = page_range_text(workspace.page_index(), workspace.page_size(), workspace.page().rows.len());
        let count = row_count_description(workspace.known_row_count());
        let empty_text = if workspace.page_index() == 0 { tr("No rows") } else { tr("No more rows") };
        let pager = pager_text(workspace.page_index() + 1, workspace.page_count());
        let has_previous = workspace.has_previous_page();
        let has_next = workspace.has_next_page();
        let range_element = match range {
            Some(range) => div()
                .flex()
                .items_center()
                .gap(px(4.))
                .whitespace_nowrap()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(range))
                .when_some(count, |text, count| text.child(div().text_color(colors.secondary).child(trf("/ %@", &[&count])))),
            None => div().whitespace_nowrap().text_color(colors.secondary).child(empty_text),
        };
        let statistics = self.statistics.clone().map(|statistics| {
            let summary = statistics_summary(&statistics, true);
            let details = statistics_details(&statistics);
            Popover::new("table-statistics")
                .anchor(Anchor::BottomCenter)
                .p(px(12.))
                .trigger(
                    Trigger::new("table-statistics-summary")
                        .flex()
                        .items_center()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(colors.secondary)
                        .cursor_pointer()
                        .child(summary)
                        .tooltip(|window, cx| Tooltip::new(tr("Show minimum, maximum and more")).build(window, cx)),
                )
                .content(move |_, _, _| div().flex().flex_col().text_size(px(12.)).font_features(controls::tabular_digits()).children(details.iter().map(|line| div().child(line.clone()))))
        });
        let pager_button = |id: &'static str, chevron: IconName, enabled: bool, tip: SharedString| {
            controls::tooltip(controls::icon_bar_button(id, enabled, cx), tip).child(Icon::new(chevron).size(px(14.)))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(14.))
            .h(px(24.))
            .bg(ground_palette(cx).window)
            .border_t_1()
            .border_color(colors.separator)
            .text_size(px(12.))
            .text_color(colors.label)
            .font_features(controls::tabular_digits())
            .child(range_element)
            .child(div().flex().flex_1().min_w(px(8.)).justify_center().overflow_hidden().children(statistics))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(pager_button("table-previous-page", IconName::ChevronLeft, has_previous, tr("Previous page")).when(has_previous, |button| {
                        button.on_click(cx.listener(|this, _, _, cx| this.workspace.update(cx, |workspace, cx| workspace.previous_page(cx))))
                    }))
                    .child(div().whitespace_nowrap().child(pager))
                    .child(pager_button("table-next-page", IconName::ChevronRight, has_next, tr("Next page")).when(has_next, |button| {
                        button.on_click(cx.listener(|this, _, _, cx| this.workspace.update(cx, |workspace, cx| workspace.next_page(cx))))
                    })),
            )
            .into_any_element()
    }

    fn data_content(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        let shows_filter = workspace.is_filter_bar_visible();
        let shows_loading = self.is_loading_visible && workspace.page().columns.is_empty();
        let mut parts = Vec::new();
        if shows_filter {
            parts.push(div().flex_none().border_b_1().border_color(colors.separator).child(self.filter_bar.clone()).into_any_element());
        }
        parts.extend(self.pending_bar(cx));
        parts.push(
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.grid.clone())
                .when(shows_loading, |area| area.child(div().absolute().inset_0().bg(holder_ground(colors.content, cx)).child(loading_state(colors))))
                .into_any_element(),
        );
        parts.push(self.status_bar(cx));
        parts
    }
}

/// The "Show Columns" submenu of the table menu: a checked item per grid column, then Show All Columns.
/// The last shown column cannot be hidden.
fn column_visibility_menu(grid: &Entity<DataGrid>, mut menu: PopupMenu, cx: &App) -> PopupMenu {
    let columns = grid.read(cx).column_names_with_visibility();
    let shown = columns.iter().filter(|(_, visible)| *visible).count();
    for (name, visible) in columns.iter().cloned() {
        let target = grid.downgrade();
        let label = SharedString::from(name.clone());
        menu = menu.item(PopupMenuItem::new(label).checked(visible).disabled(visible && shown <= 1).on_click(move |_, _, cx| {
            let _ = target.update(cx, |grid, cx| grid.set_column_visible(&name, !visible, cx));
        }));
    }
    let all = grid.downgrade();
    menu.separator()
        .item(PopupMenuItem::new(tr("Show All Columns")).disabled(shown == columns.len()).on_click(move |_, _, cx| {
            let _ = all.update(cx, |grid, cx| grid.show_all_columns(cx));
        }))
        .scrollable(true)
        .max_h(px(480.))
}

/// The "⋯" bar button that opens a table's menu: 34 by 22 points with a 15-point icon.
fn more_button(id: &'static str, cx: &App) -> Trigger {
    let colors = palette(cx);
    Trigger::new(id)
        .open_background(colors.hover)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(34.))
        .h(px(22.))
        .rounded(px(4.))
        .text_color(colors.label)
        .hover(|style| style.bg(colors.hover))
        .child(Icon::new(IconName::Ellipsis).size(px(15.)))
        .tooltip(|window, cx| Tooltip::new(tr("More")).build(window, cx))
}

/// A lock and a few words where the edit buttons would be, with the full reason as a tooltip.
fn read_only_label(id: &'static str, text: SharedString, detail: Option<SharedString>, colors: &Palette) -> AnyElement {
    let tip = detail.unwrap_or_else(|| text.clone());
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .whitespace_nowrap()
        .text_size(px(12.))
        .text_color(colors.secondary)
        .child(Icon::new(IconName::Frame).path(icon("lock")).size(px(12.)))
        .child(text)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .into_any_element()
}

fn loading_state(colors: &Palette) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .child(Spinner::new().small().color(colors.secondary))
        .child(div().text_size(px(12.)).text_color(colors.secondary).child(tr("Loading…")))
        .into_any_element()
}

/// The message where a table would be, on the content's ground unless it lies on a see-through one already.
fn empty_state(message: SharedString, colors: &Palette, see_through: bool) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .p(px(24.))
        .when(!see_through, |state| state.bg(colors.content))
        .child(Icon::new(IconName::Frame).path(icon("table-2")).size(px(28.)).text_color(colors.tertiary))
        .child(div().text_size(px(13.)).text_color(colors.secondary).child(message))
        .into_any_element()
}

impl Render for TableView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let grounds = ground_palette(cx);
        let root = div().flex().flex_col().flex_1().min_w_0().min_h_0().size_full().bg(holder_ground(colors.window, cx));
        let workspace = self.workspace.read(cx);
        let Some(object) = workspace.opened_object().cloned() else {
            let body = if self.is_loading_visible { loading_state(colors) } else { empty_state(tr("Choose a table from the list on the left."), colors, is_see_through(cx)) };
            return root.children(self.error_banner(cx)).child(div().flex_1().min_h_0().bg(grounds.content).child(body));
        };
        let mode = workspace.content_mode;
        let failed_to_load = workspace.error_message().filter(|_| workspace.page().columns.is_empty() && object.holds_rows() && mode == ContentMode::Data).map(str::to_string);
        let header = self.header(&object, cx);
        let root = root.child(header);
        if let Some(message) = failed_to_load {
            return root.child(self.error_state(&object, message, cx));
        }
        let root = root.children(self.error_banner(cx));
        if !object.holds_rows() {
            return root.child(div().flex_1().min_h_0().p(px(14.)).bg(grounds.content).child(self.definition.element()));
        }
        match mode {
            ContentMode::Data => root.children(self.data_content(cx)),
            ContentMode::Structure => root.child(div().flex_1().min_h_0().child(self.structure.clone())),
        }
    }
}

#[cfg(test)]
mod tests {
    use juiz_core::result_tools::SelectionStatistics;
    use juiz_core::{CellValue, QueryResult, ResultColumn};

    use super::{RowInspection, format_decimal, page_range_text, pager_text, row_count_description, row_inspector_content, statistics_details, statistics_summary};
    use crate::table_editor::{GridCell, GridSnapshot};

    #[test]
    fn describes_row_counts_and_page_ranges() {
        assert_eq!(row_count_description(Some((12_345, false))).map(|text| text.to_string()), Some("About 12,345 rows".into()));
        assert_eq!(row_count_description(Some((7, true))).map(|text| text.to_string()), Some("7 rows".into()));
        assert_eq!(row_count_description(None), None);
        assert_eq!(page_range_text(0, 300, 300).as_deref(), Some("1–300"));
        assert_eq!(page_range_text(4, 300, 45).as_deref(), Some("1,201–1,245"));
        assert_eq!(page_range_text(1, 300, 0), None);
        assert_eq!(pager_text(1, Some(42)), "1 / 42");
        assert_eq!(pager_text(1_200, None), "1,200");
    }

    #[test]
    fn formats_decimals_with_separators_and_six_places() {
        assert_eq!(format_decimal("163680"), "163,680");
        assert_eq!(format_decimal("-1234.5"), "-1,234.5");
        assert_eq!(format_decimal("3.33333333"), "3.333333");
        assert_eq!(format_decimal("0.6666666"), "0.666667");
        assert_eq!(format_decimal("999.9999995"), "1,000");
        assert_eq!(format_decimal("-0.0000001"), "0");
        assert_eq!(format_decimal("2.500"), "2.5");
        assert_eq!(format_decimal("abc"), "abc");
    }

    #[test]
    fn summarizes_selected_cells() {
        let values = [CellValue::Text("5400".into()), CellValue::Text("12800".into()), CellValue::Null, CellValue::Text("n/a".into())];
        let statistics = SelectionStatistics::new(values.iter());
        assert_eq!(statistics_summary(&statistics, true), "4 cells · Sum 18,200 · Avg 9,100");
        assert_eq!(statistics_summary(&statistics, false), "4 cells · Sum 18,200");
        assert_eq!(statistics_details(&statistics), vec!["4 cells", "1 NULL", "2 numbers", "Sum 18,200", "Avg 9,100", "Min 5,400", "Max 12,800"]);
        let text_only = SelectionStatistics::new([CellValue::Text("a".into()), CellValue::Text("b".into())].iter());
        assert_eq!(statistics_summary(&text_only, true), "2 cells");
    }

    #[test]
    fn inspects_a_row_with_its_key_and_edit_target() {
        let snapshot = GridSnapshot {
            result: QueryResult {
                columns: vec![ResultColumn::new("id", "int"), ResultColumn::new("photo", "blob"), ResultColumn::new("note", "text")],
                rows: vec![vec![CellValue::Text("10246".into()), CellValue::Null, CellValue::Text("gift".into())]],
                ..QueryResult::default()
            },
            overlay: None,
            targets: Vec::new(),
        };
        let types = vec!["bigint".to_string(), "blob".to_string(), "text".to_string()];
        let keys = vec!["id".to_string()];
        let mut inspection = RowInspection { snapshot: &snapshot, row: 0, row_number: 301, type_names: &types, table: Some("orders"), key_columns: &keys, focused_column: Some(1) };
        let content = row_inspector_content(&inspection, |cell| cell.column != 1).unwrap();
        assert_eq!(content.title, "Row 301");
        assert_eq!(content.subtitle.as_deref(), Some("orders · id 10246"));
        assert_eq!(content.fields.len(), 3);
        assert_eq!(content.fields[0].type_name, "bigint");
        assert_eq!(content.fields[2].cell, Some(GridCell::new(0, 2)));
        assert_eq!(content.edit_target, Some(0));
        inspection.focused_column = Some(2);
        assert_eq!(row_inspector_content(&inspection, |cell| cell.column != 1).unwrap().edit_target, Some(2));
        assert_eq!(row_inspector_content(&inspection, |_| false).unwrap().edit_target, None);
        inspection.row = 3;
        assert!(row_inspector_content(&inspection, |_| true).is_none());
    }
}
