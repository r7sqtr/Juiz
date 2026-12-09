//! The data grid that shows table pages and SQL results: multi-cell selection, in-place editing, change marking,
//! copying, find, and column layout.
//!
//! The grid never changes its data. It reports what the user asked for as [`GridEvent`]s; the owner applies edits
//! and calls [`DataGrid::set_data`] again.

mod find;
#[cfg(all(test, feature = "snapshot"))]
mod interaction_tests;
mod model;

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use juiz_core::change_set::EditedValue;
use juiz_core::exporter::ExportFormat;
use juiz_core::result_tools::SelectionStatistics;
use juiz_core::{CellValue, ColumnSort, DatabaseKind, QueryResult, SqlDialect, TableReference};
use juiz_store::ColumnLayout;
use gpui_kit::component::input::{self, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::assets::icon;
use crate::commands::{AddRow, CopyAs, DeleteRows, DuplicateRows, Find, FindNext, FindPrevious, SetCellsDefault, SetCellsEmpty, SetCellsNull};
use crate::i18n::{tr, trf};
use crate::settings::Settings;
use crate::table_editor::{GridCell, GridRowState, GridSnapshot};
use crate::table_view::controls::{system_purple, tabular_digits};
use crate::theme::{Palette, ground_palette, holder_ground, is_see_through, palette};

pub use find::FindStatus;
use find::FindState;
pub use model::{CellRange, GridPoint};
use model::{
    BodyGeometry, BodyHit, CellKind, ColumnSpan, CursorMove, GridColumns, GridSelection, KeyCommand, KeyModifiers, cell_kind, cell_text,
    content_width, copy_rows_text, copy_text, drop_gap, edit_result, estimated_width, export_text, grouped, hit_test, inline_edit_text, is_numeric_type,
    key_command, looks_like_json, row_number_width, scroll_to_reveal, selected_cells, selection_statistics, visible_spans,
};

/// The key context of the grid, for bindings that only apply while it has focus.
pub const KEY_CONTEXT: &str = "DataGrid";

const STATISTICS_DELAY: Duration = Duration::from_millis(30);
const LAYOUT_SAVE_DELAY: Duration = Duration::from_millis(500);
const ESTIMATE_SAMPLE_ROWS: usize = 50;
const FIT_SAMPLE_ROWS: usize = 2_000;
const FIT_MEASURED_VALUES: usize = 24;
const CELL_PADDING: f32 = 10.;
const DRAG_THRESHOLD: f32 = 4.;
const FALLBACK_VIEWPORT_WIDTH: f32 = 2_400.;
const FIND_BAR_HEIGHT: f32 = 34.;
const MIN_TEXT_SIZE: f32 = 12.;
const KEY_ICON_SIZE: f32 = 10.;
const HEADER_HEIGHT: f32 = 24.;
const FIND_TEXT: u32 = 0x1D1D1F;

actions!(data_grid, [SelectNextCell, SelectPreviousCell]);

/// Bindings the app keymap must include so Tab and Shift-Tab move between cells
/// instead of moving focus out of the grid.
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("tab", SelectNextCell, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", SelectPreviousCell, Some(KEY_CONTEXT)),
    ]
}

/// What the grid shows: the rows with their pending edits, and how to label and edit them.
#[derive(Clone, Debug)]
pub struct GridData {
    pub snapshot: GridSnapshot,
    /// Type names shown as the column headers' tooltips and used to align numbers, by result column; empty entries
    /// fall back to the driver's type.
    pub column_types: Vec<String>,
    /// Columns marked with a key icon: the table's primary key.
    pub key_columns: HashSet<String>,
    pub sort: Option<ColumnSort>,
    /// The number shown on the first row, minus one: where the page starts in the whole table or result.
    pub row_number_offset: usize,
    pub editable: bool,
}

impl Default for GridData {
    fn default() -> Self {
        Self {
            snapshot: GridSnapshot { result: QueryResult::default(), overlay: None, targets: Vec::new() },
            column_types: Vec::new(),
            key_columns: HashSet::new(),
            sort: None,
            row_number_offset: 0,
            editable: false,
        }
    }
}

/// What the user asked the grid's owner to do. Cells and rows are in result coordinates.
#[derive(Clone, Debug)]
pub enum GridEvent {
    /// A column header was clicked; carries the column name.
    SortRequested(String),
    Edit { cell: GridCell, value: EditedValue },
    /// The selected cells or rows changed; read them with [`DataGrid::selected_cells`] and [`DataGrid::selected_rows`].
    SelectionChanged,
    /// Totals of the selected cells, or `None` when fewer than two cells are selected.
    StatisticsChanged(Option<SelectionStatistics>),
    /// The user moved, resized, hid or showed columns, or reset the arrangement (an empty layout).
    LayoutChanged(ColumnLayout),
    ShowJson { row: usize, column: usize },
    InsertRow,
    DuplicateRows(BTreeSet<usize>),
    DeleteRows(BTreeSet<usize>),
    RestoreRows(BTreeSet<usize>),
    /// Sets every selected cell to this value.
    SetCells(EditedValue),
    Undo,
    Redo,
}

/// The grid's horizontal scroll position, shared with its scrollbar.
#[derive(Clone, Default)]
struct HorizontalScroll(Rc<RefCell<HorizontalScrollState>>);

#[derive(Default)]
struct HorizontalScrollState {
    offset: f32,
    viewport: Bounds<Pixels>,
    content_width: f32,
}

impl HorizontalScroll {
    fn offset(&self) -> f32 {
        self.0.borrow().offset
    }

    fn viewport_width(&self) -> f32 {
        self.0.borrow().viewport.size.width.as_f32()
    }

    fn max_offset(state: &HorizontalScrollState) -> f32 {
        (state.content_width - state.viewport.size.width.as_f32()).max(0.)
    }

    /// Scrolls to `offset` pixels from the left, within the content. Returns whether it moved.
    fn set(&self, offset: f32) -> bool {
        let mut state = self.0.borrow_mut();
        let clamped = offset.clamp(0., Self::max_offset(&state));
        let changed = (clamped - state.offset).abs() > f32::EPSILON;
        state.offset = clamped;
        changed
    }

    fn update(&self, viewport: Bounds<Pixels>, content_width: f32) {
        let mut state = self.0.borrow_mut();
        state.viewport = viewport;
        state.content_width = content_width;
        if viewport.size.width > Pixels::ZERO {
            state.offset = state.offset.clamp(0., Self::max_offset(&state));
        }
    }
}

impl ScrollbarHandle for HorizontalScroll {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().viewport
    }

    fn offset(&self) -> Point<Pixels> {
        point(px(-self.offset()), Pixels::ZERO)
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.set(-offset.x.as_f32());
    }

    fn content_size(&self) -> gpui_kit::Size<Pixels> {
        let state = self.0.borrow();
        size(px(state.content_width.max(state.viewport.size.width.as_f32())), state.viewport.size.height)
    }
}

/// Sizes and positions worked out once per frame and used by every row.
#[derive(Clone, Default)]
struct FrameLayout {
    spans: Vec<ColumnSpan>,
    visible: Range<usize>,
    /// Where the first drawn column starts, relative to the left edge of the data area.
    strip_left: f32,
    font_size: f32,
    row_height: f32,
    row_number_width: f32,
}

/// Colors of cell text that the palette has no slot for: binary values, and text on a find match.
#[derive(Clone, Copy)]
struct CellInk {
    binary: Hsla,
    find_text: Hsla,
}

/// The cell being edited in place.
struct CellEditor {
    cell: GridCell,
    original: CellValue,
    is_default: bool,
}

/// A mouse drag in progress.
#[derive(Clone, Copy, Debug)]
enum GridDrag {
    Cells { anchor: GridPoint },
    Rows { anchor_row: usize },
    /// A press on a column header: a click sorts, a drag moves the column to `gap`.
    Header { position: usize, origin: Point<Pixels>, moving: bool, gap: Option<usize> },
    Resize { position: usize, origin_x: f32, start_width: f32 },
}

/// What was right-clicked, for the context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextTarget {
    Cell(GridPoint),
    Row,
    Header(usize),
    /// The header outside the column headers: above the row numbers, or right of the last column.
    Columns,
}

/// The data grid view. Create it with `cx.new(|cx| DataGrid::new(window, cx))`.
pub struct DataGrid {
    focus: FocusHandle,
    data: GridData,
    numeric: Vec<bool>,
    column_names: Vec<String>,
    layout: Option<ColumnLayout>,
    columns: GridColumns,
    selection: GridSelection,
    find: FindState,
    find_input: Entity<InputState>,
    editor_input: Entity<InputState>,
    editing: Option<CellEditor>,
    vertical: UniformListScrollHandle,
    horizontal: HorizontalScroll,
    body_bounds: Rc<Cell<Bounds<Pixels>>>,
    frame: FrameLayout,
    drag: Option<GridDrag>,
    context_target: Option<ContextTarget>,
    /// The cell last ⌘-clicked and the selection that click made, so Return edits that column while the rows stay
    /// picked.
    picked_cell: Option<(GridSelection, GridPoint)>,
    copy_dialect: SqlDialect,
    copy_table: Option<TableReference>,
    rows_insertable: bool,
    refocus: bool,
    selection_task: Option<Task<()>>,
    layout_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DataGrid {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find in this page")));
        let editor_input = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.observe_global::<Settings>(|_, cx| cx.notify()),
            cx.subscribe_in(&find_input, window, |this, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.find.set_text(&text, &this.data.snapshot.result.rows);
                    this.reveal_match(cx);
                }
                InputEvent::PressEnter { shift: true, .. } => this.find_previous(cx),
                InputEvent::PressEnter { .. } => this.find_next(cx),
                _ => {}
            }),
            cx.subscribe_in(&editor_input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.commit_edit(true, window, cx),
                InputEvent::Blur if !input.read(cx).focus_handle(cx).is_focused(window) => this.commit_edit(false, window, cx),
                _ => {}
            }),
        ];
        Self {
            focus: cx.focus_handle(),
            data: GridData::default(),
            numeric: Vec::new(),
            column_names: Vec::new(),
            layout: None,
            columns: GridColumns::default(),
            selection: GridSelection::default(),
            find: FindState::default(),
            find_input,
            editor_input,
            editing: None,
            vertical: UniformListScrollHandle::new(),
            horizontal: HorizontalScroll::default(),
            body_bounds: Rc::new(Cell::new(Bounds::default())),
            frame: FrameLayout::default(),
            drag: None,
            context_target: None,
            picked_cell: None,
            copy_dialect: SqlDialect::new(DatabaseKind::MySql, false),
            copy_table: None,
            rows_insertable: true,
            refocus: false,
            selection_task: None,
            layout_task: None,
            _subscriptions: subscriptions,
        }
    }

    /// Shows new rows. Column arrangement and selection survive when the column names stay the same;
    /// `reset_scroll` scrolls back to the top left and clears the selection, as for a new page or result.
    pub fn set_data(&mut self, data: GridData, reset_scroll: bool, cx: &mut Context<Self>) {
        let names: Vec<String> = data.snapshot.result.columns.iter().map(|column| column.name.clone()).collect();
        let names_changed = names != self.column_names;
        self.data = data;
        self.numeric = (0..names.len()).map(|column| is_numeric_type(self.type_name(column))).collect();
        if names_changed {
            self.column_names = names;
            self.arrange_columns(cx);
            self.selection.clear();
            if self.editing.take().is_some() {
                self.refocus = true;
            }
        } else {
            self.selection.clamp(self.row_count(), self.columns.len());
            if self.editing.as_ref().is_some_and(|editing| !self.can_edit(editing.cell)) {
                self.editing = None;
                self.refocus = true;
            }
        }
        if reset_scroll {
            self.vertical.0.borrow().base_handle.set_offset(point(Pixels::ZERO, Pixels::ZERO));
            self.horizontal.set(0.);
            self.selection.clear();
        }
        if self.find.is_visible() {
            self.find.refresh(&self.data.snapshot.result.rows);
        }
        self.selection_changed(cx);
    }

    /// Arranges the columns by a saved layout, or in result order with estimated widths when `None`.
    /// When switching to another table, call it before [`Self::set_data`] so the new columns are arranged once.
    /// Passing back a layout the grid reported in [`GridEvent::LayoutChanged`] changes nothing.
    pub fn set_layout(&mut self, layout: Option<ColumnLayout>, cx: &mut Context<Self>) {
        if !self.columns.is_empty() && self.columns.layout() == layout {
            self.layout = layout;
            return;
        }
        self.layout = layout;
        if self.column_names.is_empty() {
            return;
        }
        self.arrange_columns(cx);
        self.selection.clear();
        self.selection_changed(cx);
    }

    /// The SQL dialect and table used by Copy As for INSERT statements and quoting.
    pub fn set_copy_context(&mut self, dialect: SqlDialect, table: Option<TableReference>) {
        self.copy_dialect = dialect;
        self.copy_table = table;
    }

    /// Whether Add Row and Duplicate Rows apply. Query results can only change and delete rows.
    pub fn set_rows_insertable(&mut self, insertable: bool, cx: &mut Context<Self>) {
        self.rows_insertable = insertable;
        cx.notify();
    }

    /// The placeholder of the find bar's text field, such as "Find in these results".
    pub fn set_find_placeholder(&mut self, placeholder: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.find_input.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
    }

    /// Rows with a selected cell, or the rows picked with ⌘-click.
    pub fn selected_rows(&self) -> BTreeSet<usize> {
        self.selection.rows().into_iter().filter(|row| *row < self.row_count()).collect()
    }

    /// Every selected cell, row by row. Selecting all of a large result makes this long; prefer
    /// [`Self::selected_rows`] when rows are enough.
    pub fn selected_cells(&self) -> Vec<GridCell> {
        selected_cells(self.row_count(), &self.selection, &self.columns)
    }

    /// The row of the focused cell.
    pub fn focused_row(&self) -> Option<usize> {
        self.selection.focused_row().filter(|row| *row < self.row_count())
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection.select_all(self.row_count(), &self.columns);
        self.selection_changed(cx);
    }

    /// Selects the whole row, as a click on its number does, and scrolls it into view.
    pub fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let (Some(first), Some(last)) = (self.columns.first_visible(), self.columns.last_visible()) else {
            return;
        };
        if row >= self.row_count() {
            return;
        }
        self.selection.select_rows(row, row, first, last);
        self.vertical.scroll_to_item(row, ScrollStrategy::Nearest);
        self.selection_changed(cx);
    }

    /// Every column's name in on-screen order, with whether it is shown.
    pub fn column_names_with_visibility(&self) -> Vec<(String, bool)> {
        self.columns.iter().map(|column| (column.name.clone(), !column.hidden)).collect()
    }

    /// Shows or hides the column named `name`, as the header menu does, and reports the new layout.
    /// The last shown column stays shown.
    pub fn set_column_visible(&mut self, name: &str, visible: bool, cx: &mut Context<Self>) {
        if let Some(position) = self.columns.position_of_name(name) {
            self.set_column_hidden(position, !visible, cx);
        }
    }

    /// Shows every hidden column and reports the new layout.
    pub fn show_all_columns(&mut self, cx: &mut Context<Self>) {
        if self.columns.show_all() {
            self.columns_rearranged(cx);
        }
    }

    /// Copies the selected cells, or the selected rows, as tab-separated text.
    pub fn copy_selection(&self, include_headers: bool, cx: &mut App) {
        if let Some(text) = copy_text(self.result(), &self.selection, &self.columns, include_headers) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Copies every shown column of the selected rows as tab-separated text, also while only some of their cells
    /// are selected.
    pub fn copy_rows(&self, include_headers: bool, cx: &mut App) {
        if let Some(text) = copy_rows_text(self.result(), &self.selected_rows(), &self.columns, include_headers) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Copies the selected cells, or the selected rows, as CSV, TSV, JSON, INSERT statements or a Markdown table.
    pub fn copy_as(&self, format: ExportFormat, dialect: &SqlDialect, table: Option<&TableReference>, cx: &mut App) {
        if let Some(text) = export_text(self.result(), &self.selection, &self.columns, format, dialect, table) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Starts editing the focused cell in place, or while rows are ⌘-clicked, the last clicked cell's column.
    /// JSON values open the JSON viewer instead.
    pub fn begin_editing_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = match &self.picked_cell {
            Some((selection, clicked)) if *selection == self.selection => {
                let row = if self.selection.contains_row(clicked.row) { Some(clicked.row) } else { self.selection.focused_row() };
                row.map(|row| GridPoint::new(row, clicked.column))
            }
            _ => self.selection.focus(),
        };
        if let Some(point) = target {
            self.begin_editing(point, None, window, cx);
        }
    }

    /// Opens the find bar and puts the cursor in it.
    pub fn show_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.show(&self.data.snapshot.result.rows);
        self.find_input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.reveal_match(cx);
    }

    pub fn hide_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.hide();
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub fn find_next(&mut self, cx: &mut Context<Self>) {
        if self.find.next().is_some() {
            self.reveal_match(cx);
        }
    }

    pub fn find_previous(&mut self, cx: &mut Context<Self>) {
        if self.find.previous().is_some() {
            self.reveal_match(cx);
        }
    }

    fn result(&self) -> &QueryResult {
        &self.data.snapshot.result
    }

    fn row_count(&self) -> usize {
        self.data.snapshot.result.rows.len()
    }

    fn row_state(&self, row: usize) -> GridRowState {
        self.data.snapshot.overlay.as_ref().and_then(|overlay| overlay.row_states.get(row).copied()).unwrap_or(GridRowState::Normal)
    }

    fn is_default(&self, cell: GridCell) -> bool {
        self.data.snapshot.overlay.as_ref().is_some_and(|overlay| overlay.default_cells.contains(&cell))
    }

    fn is_edited(&self, cell: GridCell) -> bool {
        self.data.snapshot.overlay.as_ref().is_some_and(|overlay| overlay.edited_cells.contains(&cell))
    }

    /// Whether the cell can be changed: the grid is editable, the row is not deleted and the column is not read-only.
    pub fn can_edit(&self, cell: GridCell) -> bool {
        let Some(overlay) = self.data.snapshot.overlay.as_ref().filter(|_| self.data.editable) else {
            return false;
        };
        cell.row < self.row_count()
            && overlay.row_states.get(cell.row).is_some_and(|state| *state != GridRowState::Deleted)
            && !overlay.read_only_columns.contains(&cell.column)
    }

    fn rows_editable(&self) -> bool {
        self.data.editable && self.data.snapshot.overlay.is_some()
    }

    fn type_name(&self, column: usize) -> &str {
        match self.data.column_types.get(column).filter(|name| !name.is_empty()) {
            Some(name) => name,
            None => self.result().columns.get(column).map_or("", |column| column.type_name.as_str()),
        }
    }

    fn font_size(cx: &App) -> f32 {
        Settings::get(cx).grid_font_size.clamp(MIN_TEXT_SIZE, 24.)
    }

    fn arrange_columns(&mut self, cx: &App) {
        let font_size = Self::font_size(cx);
        let rows = &self.data.snapshot.result.rows;
        let widths: Vec<f32> = (0..self.column_names.len())
            .map(|column| {
                let title = format!("{}  {}", self.column_names[column], self.type_name(column));
                let values = rows.iter().take(ESTIMATE_SAMPLE_ROWS).filter_map(|row| row.get(column)).map(|value| cell_text(value).chars().count());
                estimated_width(&title, values, font_size)
            })
            .collect();
        self.columns = GridColumns::arrange(&self.column_names, &widths, self.layout.as_ref());
    }

    fn vertical_offset(&self) -> f32 {
        -self.vertical.0.borrow().base_handle.offset().y.as_f32()
    }

    /// The vertical offset the rows are painted at: a scroll event can move the offset past the rows, and the list
    /// brings it back within them only when it is laid out, after the grid has rendered.
    fn painted_vertical_offset(&self) -> f32 {
        let overflow = self.row_count() as f32 * self.frame.row_height - self.body_bounds.get().size.height.as_f32();
        self.vertical_offset().clamp(0., overflow.max(0.))
    }

    fn visible_row_count(&self) -> usize {
        let height = self.body_bounds.get().size.height.as_f32();
        if self.frame.row_height <= 0. { 1 } else { ((height / self.frame.row_height).floor() as usize).saturating_sub(1).max(1) }
    }

    /// Recomputes the column positions and the visible columns for this frame.
    fn update_frame(&mut self, cx: &App) {
        let font_size = Self::font_size(cx);
        let row_number_width = row_number_width(self.data.row_number_offset + self.row_count(), font_size);
        let spans = self.columns.spans();
        let body = self.body_bounds.get();
        let viewport_width = (body.size.width.as_f32() - row_number_width).max(0.);
        let viewport = Bounds::new(point(body.origin.x + px(row_number_width), body.origin.y), size(px(viewport_width), body.size.height));
        self.horizontal.update(viewport, content_width(&spans));
        let scroll_x = self.horizontal.offset();
        let drawn_width = if body.size.width > Pixels::ZERO { viewport_width } else { FALLBACK_VIEWPORT_WIDTH };
        let visible = visible_spans(&spans, scroll_x, drawn_width);
        let strip_left = spans.get(visible.start).map_or(0., |span| span.left) - scroll_x;
        self.frame = FrameLayout { spans, visible, strip_left, font_size, row_height: font_size + 10., row_number_width };
    }

    fn body_hit(&self, position: Point<Pixels>, clamp: bool) -> Option<BodyHit> {
        let bounds = self.body_bounds.get();
        let geometry = BodyGeometry {
            row_height: self.frame.row_height,
            row_number_width: self.frame.row_number_width,
            scroll_x: self.horizontal.offset(),
            scroll_y: self.vertical_offset(),
            row_count: self.row_count(),
            spans: &self.frame.spans,
            width: bounds.size.width.as_f32(),
            height: bounds.size.height.as_f32(),
        };
        hit_test(&geometry, (position.x - bounds.origin.x).as_f32(), (position.y - bounds.origin.y).as_f32(), clamp)
    }

    /// The x position in column coordinates (0 at the left edge of the first column) of a window position.
    fn content_x(&self, x: Pixels) -> f32 {
        (x - self.body_bounds.get().origin.x).as_f32() - self.frame.row_number_width + self.horizontal.offset()
    }

    /// Scrolls the cell into view.
    fn reveal_point(&mut self, point: GridPoint) {
        self.vertical.scroll_to_item(point.row, ScrollStrategy::Nearest);
        let spans = self.columns.spans();
        if let Some(span) = spans.iter().find(|span| span.position == point.column) {
            let offset = scroll_to_reveal(span, self.horizontal.offset(), self.horizontal.viewport_width());
            self.horizontal.set(offset);
        }
    }

    /// Redraws, then reports the selection and its totals once the current burst of changes settles.
    fn selection_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.selection_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STATISTICS_DELAY).await;
            this.update(cx, |this, cx| {
                let statistics = selection_statistics(this.result(), &this.selection, &this.columns);
                cx.emit(GridEvent::StatisticsChanged(statistics));
                cx.emit(GridEvent::SelectionChanged);
            })
            .ok();
        }));
    }

    /// Reports the column arrangement after the user stops changing it for a moment.
    fn columns_rearranged(&mut self, cx: &mut Context<Self>) {
        if let Some(layout) = self.columns.layout() {
            self.layout = Some(layout.clone());
            self.layout_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LAYOUT_SAVE_DELAY).await;
                this.update(cx, |_, cx| cx.emit(GridEvent::LayoutChanged(layout))).ok();
            }));
        }
        self.selection_changed(cx);
    }

    fn set_column_hidden(&mut self, position: usize, hidden: bool, cx: &mut Context<Self>) {
        if self.columns.set_hidden(position, hidden) {
            self.columns_rearranged(cx);
        }
    }

    fn reset_column_layout(&mut self, cx: &mut Context<Self>) {
        self.layout = None;
        self.layout_task = None;
        self.arrange_columns(cx);
        self.selection.clear();
        cx.emit(GridEvent::LayoutChanged(ColumnLayout::default()));
        self.selection_changed(cx);
    }

    /// Widens or narrows a column to its header and the longest values of the loaded rows.
    fn fit_column(&mut self, position: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(column) = self.columns.get(position) else {
            return;
        };
        let data = column.data;
        let font_size = Self::font_size(cx);
        let style = window.text_style();
        let measure = |text: String, size: f32, weight: FontWeight| -> f32 {
            if text.is_empty() {
                return 0.;
            }
            let mut font = style.font();
            font.weight = weight;
            let run = TextRun { len: text.len(), font, color: style.color, background_color: None, underline: None, strikethrough: None };
            window.text_system().shape_line(SharedString::from(text), px(size), &[run], None).width().as_f32()
        };
        let type_name = self.type_name(data).to_lowercase();
        let title = if type_name.is_empty() { column.name.clone() } else { format!("{}  {type_name}", column.name) };
        let mut header = measure(title, MIN_TEXT_SIZE, FontWeight::SEMIBOLD);
        if self.data.key_columns.contains(&column.name) {
            header += KEY_ICON_SIZE + 4.;
        }
        if self.data.sort.as_ref().is_some_and(|sort| sort.column == column.name) {
            header += 16.;
        }
        let mut samples: Vec<String> = self.result().rows.iter().take(FIT_SAMPLE_ROWS).filter_map(|row| row.get(data)).map(cell_text).collect();
        samples.sort_by_key(|text| Reverse(text.chars().count()));
        samples.truncate(FIT_MEASURED_VALUES);
        let widest = samples.into_iter().map(|text| measure(text, font_size, FontWeight::NORMAL)).fold(header, f32::max);
        if self.columns.set_width(position, (widest + CELL_PADDING * 2. + 2.).ceil()) {
            self.columns_rearranged(cx);
        }
    }

    fn move_cursor(&mut self, movement: CursorMove, extend: bool, cx: &mut Context<Self>) {
        let page = self.visible_row_count();
        if let Some(focus) = self.selection.move_cursor(movement, extend, self.row_count(), &self.columns, page) {
            self.reveal_point(focus);
            self.selection_changed(cx);
        }
    }

    fn begin_editing(&mut self, point: GridPoint, typed: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(data) = self.columns.get(point.column).filter(|column| !column.hidden).map(|column| column.data) else {
            return;
        };
        let Some(value) = self.result().rows.get(point.row).and_then(|row| row.get(data)).cloned() else {
            return;
        };
        let cell = GridCell::new(point.row, data);
        if typed.is_none() && looks_like_json(&value, self.type_name(data)) {
            cx.emit(GridEvent::ShowJson { row: point.row, column: data });
            return;
        }
        if !self.can_edit(cell) {
            window.play_system_bell();
            return;
        }
        let is_default = self.is_default(cell);
        let select_all = typed.is_none();
        let Some(initial) = typed.or_else(|| inline_edit_text(&value, is_default)) else {
            window.play_system_bell();
            return;
        };
        self.selection.select(point);
        self.reveal_point(point);
        self.editing = Some(CellEditor { cell, original: value, is_default });
        self.editor_input.update(cx, |input, cx| {
            input.set_value(SharedString::from(initial), window, cx);
            if select_all {
                input.select_all(window, cx);
            }
            input.focus(window, cx);
        });
        self.selection_changed(cx);
    }

    /// Whether the cell at `point` opens in the in-place editor: it can be changed, is not JSON, and its value fits.
    fn can_edit_inline(&self, point: GridPoint) -> bool {
        let Some(data) = self.columns.get(point.column).filter(|column| !column.hidden).map(|column| column.data) else {
            return false;
        };
        let cell = GridCell::new(point.row, data);
        self.result().rows.get(point.row).and_then(|row| row.get(data)).is_some_and(|value| {
            self.can_edit(cell) && !looks_like_json(value, self.type_name(data)) && inline_edit_text(value, self.is_default(cell)).is_some()
        })
    }

    /// Tab and Shift-Tab: moves to the next or previous cell, and keeps editing there when a cell was being edited.
    fn step_cell(&mut self, movement: CursorMove, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.read(cx).focus_handle(cx).is_focused(window) {
            cx.propagate();
            return;
        }
        let was_editing = self.editing.is_some();
        self.commit_edit(true, window, cx);
        self.move_cursor(movement, false, cx);
        if was_editing
            && let Some(point) = self.selection.focus()
            && self.can_edit_inline(point)
        {
            self.begin_editing(point, None, window, cx);
        }
    }

    /// Closes the editor, reporting the edit when the text changed.
    fn commit_edit(&mut self, refocus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let text = self.editor_input.read(cx).value().to_string();
        if let Some(value) = edit_result(&editing.original, editing.is_default, &text) {
            cx.emit(GridEvent::Edit { cell: editing.cell, value });
        }
        if refocus {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn text_field_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.editor_input.read(cx).focus_handle(cx).is_focused(window) || self.find_input.read(cx).focus_handle(cx).is_focused(window)
    }

    fn set_cells(&mut self, value: EditedValue, cx: &mut Context<Self>) {
        if self.selected_cells().iter().any(|cell| self.can_edit(*cell)) {
            cx.emit(GridEvent::SetCells(value));
        }
    }

    fn set_cell(&mut self, cell: GridCell, value: EditedValue, cx: &mut Context<Self>) {
        if self.can_edit(cell) {
            cx.emit(GridEvent::Edit { cell, value });
        }
    }

    fn request_rows(&mut self, make: fn(BTreeSet<usize>) -> GridEvent, needs_insert: bool, cx: &mut Context<Self>) {
        let rows = self.selected_rows();
        if self.rows_editable() && !rows.is_empty() && (!needs_insert || self.rows_insertable) {
            cx.emit(make(rows));
        }
    }

    /// Moves to the current find match, showing its column if it was hidden.
    fn reveal_match(&mut self, cx: &mut Context<Self>) {
        let Some(found) = self.find.current_match() else {
            cx.notify();
            return;
        };
        let Some(position) = self.columns.position_of_data(found.column) else {
            return;
        };
        if self.columns.get(position).is_some_and(|column| column.hidden) && self.columns.set_hidden(position, false) {
            self.columns_rearranged(cx);
        }
        let point = GridPoint::new(found.row, position);
        self.selection.select(point);
        self.reveal_point(point);
        self.selection_changed(cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        let held = keystroke.modifiers;
        let modifiers = KeyModifiers { shift: held.shift, command: held.platform, control: held.control, alt: held.alt, function: held.function };
        let Some(command) = key_command(&keystroke.key, keystroke.key_char.as_deref(), modifiers) else {
            return;
        };
        match command {
            KeyCommand::Move { movement, extend } => self.move_cursor(movement, extend, cx),
            KeyCommand::BeginEditing => self.begin_editing_focused(window, cx),
            KeyCommand::Type(text) => {
                let Some(point) = self.selection.focus() else {
                    return;
                };
                let editable = self.columns.get(point.column).is_some_and(|column| self.can_edit(GridCell::new(point.row, column.data)));
                if !editable {
                    return;
                }
                self.begin_editing(point, Some(text), window, cx);
            }
        }
        cx.stop_propagation();
    }

    fn on_body_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let hit = self.body_hit(event.position, false);
        if let (Some(editing), Some(BodyHit::Cell(point))) = (&self.editing, hit)
            && point.row == editing.cell.row
            && self.columns.get(point.column).is_some_and(|column| column.data == editing.cell.column)
        {
            return;
        }
        self.commit_edit(false, window, cx);
        self.focus.focus(window, cx);
        let (Some(hit), Some(first), Some(last)) = (hit, self.columns.first_visible(), self.columns.last_visible()) else {
            return;
        };
        let toggle = event.modifiers.secondary(cx);
        let extend = event.modifiers.shift;
        match hit {
            BodyHit::RowNumber(row) => {
                if toggle {
                    self.selection.toggle_row(row, first, last);
                } else {
                    let anchor_row = if extend { self.selection.anchor().map_or(row, |anchor| anchor.row) } else { row };
                    self.selection.select_rows(anchor_row, row, first, last);
                    self.drag = Some(GridDrag::Rows { anchor_row });
                }
            }
            BodyHit::Cell(point) => {
                if event.click_count >= 2 && !toggle && !extend {
                    self.begin_editing(point, None, window, cx);
                    window.prevent_default();
                    return;
                }
                if toggle {
                    self.selection.toggle_row(point.row, first, last);
                    self.picked_cell = Some((self.selection.clone(), point));
                } else {
                    if extend {
                        self.selection.extend(point);
                    } else {
                        self.selection.select(point);
                    }
                    if let Some(anchor) = self.selection.anchor() {
                        self.drag = Some(GridDrag::Cells { anchor });
                    }
                }
            }
            BodyHit::Empty if !toggle && !extend && self.is_below_rows(event.position) => self.selection.clear(),
            BodyHit::Empty => return,
        }
        self.selection_changed(cx);
    }

    /// Whether a window position is under the last row.
    fn is_below_rows(&self, position: Point<Pixels>) -> bool {
        let y = (position.y - self.body_bounds.get().origin.y).as_f32() + self.vertical_offset();
        y >= self.row_count() as f32 * self.frame.row_height
    }

    fn on_body_right_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_edit(false, window, cx);
        self.focus.focus(window, cx);
        self.context_target = match self.body_hit(event.position, false) {
            Some(BodyHit::Cell(point)) => {
                if !self.selection.contains_cell(point.row, point.column) {
                    self.selection.select(point);
                    self.selection_changed(cx);
                }
                Some(ContextTarget::Cell(point))
            }
            Some(BodyHit::RowNumber(row)) => {
                if !self.selection.contains_row(row)
                    && let (Some(first), Some(last)) = (self.columns.first_visible(), self.columns.last_visible())
                {
                    self.selection.select_rows(row, row, first, last);
                    self.selection_changed(cx);
                }
                Some(ContextTarget::Row)
            }
            _ => None,
        };
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(window.line_height());
        if delta.x == Pixels::ZERO {
            return;
        }
        if self.horizontal.set(self.horizontal.offset() - delta.x.as_f32()) {
            cx.notify();
        }
    }

    fn on_header_mouse_down(&mut self, position: usize, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_edit(false, window, cx);
        self.focus.focus(window, cx);
        self.drag = Some(GridDrag::Header { position, origin: event.position, moving: false, gap: None });
        cx.notify();
    }

    fn on_resize_mouse_down(&mut self, position: usize, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.click_count >= 2 {
            self.fit_column(position, window, cx);
            return;
        }
        let Some(column) = self.columns.get(position) else {
            return;
        };
        self.drag = Some(GridDrag::Resize { position, origin_x: event.position.x.as_f32(), start_width: column.width });
        cx.notify();
    }

    /// Follows the mouse during a drag. A move without the left button held ends the drag, as its release would.
    fn drag_to(&mut self, position: Point<Pixels>, pressed: Option<MouseButton>, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else {
            return;
        };
        if pressed != Some(MouseButton::Left) {
            self.end_drag(cx);
            return;
        }
        match drag {
            GridDrag::Cells { anchor } => {
                if let Some(BodyHit::Cell(point)) = self.body_hit(position, true)
                    && self.selection.focus() != Some(point)
                {
                    self.selection.set_range(CellRange::new(anchor, point));
                    self.reveal_point(point);
                    self.selection_changed(cx);
                }
            }
            GridDrag::Rows { anchor_row } => {
                if let (Some(BodyHit::Cell(point)), Some(first), Some(last)) =
                    (self.body_hit(position, true), self.columns.first_visible(), self.columns.last_visible())
                    && self.selection.focused_row() != Some(point.row)
                {
                    self.selection.select_rows(anchor_row, point.row, first, last);
                    self.vertical.scroll_to_item(point.row, ScrollStrategy::Nearest);
                    self.selection_changed(cx);
                }
            }
            GridDrag::Header { position: column, origin, moving, .. } => {
                if moving || (position.x - origin.x).abs().as_f32() > DRAG_THRESHOLD {
                    let gap = drop_gap(&self.frame.spans, self.content_x(position.x));
                    self.drag = Some(GridDrag::Header { position: column, origin, moving: true, gap: Some(gap) });
                    cx.notify();
                }
            }
            GridDrag::Resize { position: column, origin_x, start_width } => {
                if self.columns.set_width(column, start_width + position.x.as_f32() - origin_x) {
                    cx.notify();
                }
            }
        }
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(GridDrag::Header { position, moving: false, .. }) => {
                if let Some(column) = self.columns.get(position) {
                    cx.emit(GridEvent::SortRequested(column.name.clone()));
                }
            }
            Some(GridDrag::Header { position, moving: true, gap: Some(gap), .. }) => {
                let before = self.frame.spans.get(gap).map_or(self.columns.len(), |span| span.position);
                if self.columns.move_before(position, before) {
                    self.columns_rearranged(cx);
                }
            }
            Some(GridDrag::Resize { .. }) => self.columns_rearranged(cx),
            _ => {}
        }
        cx.notify();
    }

    fn copy_as_action(&mut self, action: &CopyAs, cx: &mut Context<Self>) {
        let Some(format) = ExportFormat::ALL.into_iter().find(|format| format.raw_value() == action.format) else {
            return;
        };
        let dialect = self.copy_dialect;
        self.copy_as(format, &dialect, self.copy_table.as_ref(), cx);
    }

    fn render_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let colors = palette(cx);
        let see_through = is_see_through(cx).then(|| ground_palette(cx));
        let empty = tr("(empty)");
        let ink = CellInk { binary: system_purple(cx), find_text: rgb(FIND_TEXT).into() };
        range.map(|row| self.render_row(row, colors, see_through, ink, &empty)).collect()
    }

    /// A row of the body. With `see_through`, the grounds of a see-through window, a row whose ground is the
    /// content's paints it beside the row number's instead of under it, as the body paints none under the rows.
    fn render_row(&self, row: usize, colors: &Palette, see_through: Option<&Palette>, ink: CellInk, empty: &SharedString) -> AnyElement {
        let frame = &self.frame;
        let state = self.row_state(row);
        let deleted = state == GridRowState::Deleted;
        let background = match state {
            GridRowState::Inserted => colors.change_added,
            GridRowState::Deleted => colors.change_deleted,
            GridRowState::Normal => colors.content,
        };
        let number: SharedString = match state {
            GridRowState::Inserted => "+".into(),
            _ => grouped(self.data.row_number_offset + row + 1).into(),
        };
        let number_background = if state == GridRowState::Normal { colors.header } else { background };
        let (row_ground, number_ground, cells_ground) = match see_through {
            Some(grounds) if state == GridRowState::Normal => (None, grounds.header, Some(grounds.content)),
            _ => (Some(background), number_background, None),
        };
        let number_color = if deleted { colors.change_deleted_text } else { colors.secondary };
        let cells: Vec<Div> = frame.spans[frame.visible.clone()].iter().map(|span| self.render_cell(row, span, state, colors, ink, empty)).collect();
        div()
            .flex()
            .flex_row()
            .w_full()
            .h(px(frame.row_height))
            .when_some(row_ground, |this, ground| this.bg(ground))
            .border_b_1()
            .border_color(colors.grid)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .flex_none()
                    .w(px(frame.row_number_width))
                    .h_full()
                    .px(px(6.))
                    .bg(number_ground)
                    .border_r_1()
                    .border_color(colors.grid)
                    .text_color(number_color)
                    .whitespace_nowrap()
                    .when(deleted, |this| this.line_through())
                    .child(number),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .when_some(cells_ground, |this, ground| this.bg(ground))
                    .child(div().flex().flex_row().h_full().relative().left(px(frame.strip_left)).children(cells)),
            )
            .into_any_element()
    }

    fn render_cell(&self, row: usize, span: &ColumnSpan, state: GridRowState, colors: &Palette, ink: CellInk, empty: &SharedString) -> Div {
        let Some(column) = self.columns.get(span.position) else {
            return div().flex_none().w(px(span.width));
        };
        let data = column.data;
        let cell = GridCell::new(row, data);
        let value = self.result().rows.get(row).and_then(|values| values.get(data));
        let is_default = self.is_default(cell);
        let kind = value.map_or(CellKind::Null, |value| cell_kind(value, is_default));
        let text: SharedString = match kind {
            CellKind::Default => "DEFAULT".into(),
            CellKind::Empty => empty.clone(),
            _ => value.map(cell_text).unwrap_or_default().into(),
        };
        let current = self.find.is_current(row, data);
        let matched = self.find.is_match(row, data);
        let selected = self.selection.contains_cell(row, span.position);
        let edited = state == GridRowState::Normal && self.is_edited(cell);
        let fill = if selected {
            Some(colors.cell_range)
        } else if current {
            Some(colors.find_current)
        } else if matched {
            Some(colors.find_match)
        } else if edited {
            Some(colors.change_modified)
        } else {
            None
        };
        let color = if state == GridRowState::Deleted {
            colors.change_deleted_text
        } else if current || matched {
            ink.find_text
        } else {
            match kind {
                CellKind::Value => colors.label,
                CellKind::Binary => ink.binary,
                CellKind::Null | CellKind::Default | CellKind::Empty => colors.secondary,
            }
        };
        let numeric = self.numeric.get(data).copied().unwrap_or(false);
        let focused = self.selection.focus() == Some(GridPoint::new(row, span.position));
        div()
            .relative()
            .flex()
            .items_center()
            .flex_none()
            .w(px(span.width))
            .h_full()
            .px(px(CELL_PADDING))
            .border_r_1()
            .border_color(colors.grid)
            .when_some(fill, |this, fill| this.bg(fill))
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(color)
                    .when(numeric, |this| this.text_right())
                    .when(matches!(kind, CellKind::Null | CellKind::Default), |this| this.italic())
                    .when(state == GridRowState::Deleted, |this| this.line_through())
                    .child(text),
            )
            .when(focused, |this| this.child(div().absolute().inset_0().border_2().border_color(colors.accent)))
    }

    fn render_header(&self, colors: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let frame = &self.frame;
        let cells: Vec<AnyElement> = frame.spans[frame.visible.clone()].iter().map(|span| self.render_header_cell(span, colors, cx)).collect();
        let indicator = match self.drag {
            Some(GridDrag::Header { moving: true, gap: Some(gap), .. }) => {
                let edge = frame.spans.get(gap).map_or_else(|| content_width(&frame.spans), |span| span.left);
                Some(edge - self.horizontal.offset())
            }
            _ => None,
        };
        div()
            .flex()
            .flex_row()
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .text_size(px(MIN_TEXT_SIZE))
            .bg(ground_palette(cx).header)
            .border_b_1()
            .border_color(colors.separator)
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
                if event.button == MouseButton::Right {
                    this.context_target = Some(ContextTarget::Columns);
                }
            }))
            .child(div().flex_none().w(px(frame.row_number_width)).h_full().border_r_1().border_color(colors.grid))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(div().flex().flex_row().h_full().relative().left(px(frame.strip_left)).children(cells))
                    .when_some(indicator, |this, x| this.child(div().absolute().top_0().bottom_0().left(px(x - 1.)).w(px(2.)).bg(colors.accent))),
            )
            .into_any_element()
    }

    fn render_header_cell(&self, span: &ColumnSpan, colors: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let position = span.position;
        let Some(column) = self.columns.get(position) else {
            return div().into_any_element();
        };
        let data = column.data;
        let type_name = self.type_name(data).to_lowercase();
        let is_key = self.data.key_columns.contains(&column.name);
        let ascending = self.data.sort.as_ref().filter(|sort| sort.column == column.name).map(|sort| sort.ascending);
        let numeric = self.numeric.get(data).copied().unwrap_or(false);
        let mut title = column.name.clone();
        let mut highlights = Vec::with_capacity(2);
        if !type_name.is_empty() {
            title.push_str("  ");
            let start = title.len();
            title.push_str(&type_name);
            highlights.push((start..title.len(), HighlightStyle { color: Some(colors.tertiary), ..HighlightStyle::default() }));
        }
        if let Some(ascending) = ascending {
            let start = title.len();
            title.push_str(if ascending { " ▲" } else { " ▼" });
            highlights.push((start..title.len(), HighlightStyle { color: Some(colors.accent), ..HighlightStyle::default() }));
        }
        let tip: SharedString = type_name.into();
        div()
            .id(("data-grid-header", position))
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .flex_none()
            .w(px(span.width))
            .h_full()
            .px(px(CELL_PADDING))
            .overflow_hidden()
            .border_r_1()
            .border_color(colors.grid)
            .when(numeric, |this| this.justify_end())
            .when(is_key, |this| {
                this.child(Icon::new(IconName::Frame).path(icon("key-round")).with_size(px(KEY_ICON_SIZE)).text_color(colors.secondary).flex_none())
            })
            .child(
                div()
                    .min_w_0()
                    .flex_shrink_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.secondary)
                    .when(numeric, |this| this.text_right())
                    .child(StyledText::new(title).with_highlights(highlights)),
            )
            .when(!tip.is_empty(), |this| this.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &MouseDownEvent, window, cx| this.on_header_mouse_down(position, event, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.commit_edit(false, window, cx);
                    this.context_target = Some(ContextTarget::Header(position));
                }),
            )
            .child(
                div()
                    .id(("data-grid-resize", position))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(6.))
                    .cursor_col_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.on_resize_mouse_down(position, event, window, cx);
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_body(&mut self, colors: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let see_through = is_see_through(cx);
        let filler = if see_through { self.rows_filler(ground_palette(cx).content) } else { None };
        let bounds = self.body_bounds.clone();
        let mut rows = uniform_list("data-grid-rows", self.row_count(), cx.processor(|this, range: Range<usize>, _, cx| this.render_rows(range, cx)))
            .size_full()
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .track_scroll(&self.vertical);
        rows.style().restrict_scroll_to_axis = Some(true);
        div()
            .id("data-grid-body")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .when(!see_through, |body| body.bg(colors.content))
            .children(filler)
            .child(rows)
            .child(
                canvas(
                    move |measured, window, _| {
                        if bounds.get() != measured {
                            bounds.set(measured);
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .children(self.render_editor(colors))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .w(Scrollbar::width())
                    .child(Scrollbar::vertical(&self.vertical).viewport_from_layout()),
            )
            .child(
                div()
                    .absolute()
                    .left(px(self.frame.row_number_width))
                    .right_0()
                    .bottom_0()
                    .h(Scrollbar::width())
                    .child(Scrollbar::horizontal(&self.horizontal).viewport_from_layout()),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_body_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_body_right_mouse_down))
            .into_any_element()
    }

    /// The `ground` of the body below the last row, where no row paints it in a see-through window. `None` while the
    /// rows reach the bottom, or before the body has been laid out.
    fn rows_filler(&self, ground: Hsla) -> Option<Div> {
        let height = self.body_bounds.get().size.height.as_f32();
        let top = (self.row_count() as f32 * self.frame.row_height - self.painted_vertical_offset()).max(0.);
        (top < height).then(|| div().absolute().left_0().right_0().top(px(top)).h(px(height - top)).bg(ground))
    }

    fn render_editor(&self, colors: &Palette) -> Option<AnyElement> {
        let editing = self.editing.as_ref()?;
        let position = self.columns.position_of_data(editing.cell.column)?;
        let span = self.frame.spans.iter().find(|span| span.position == position)?;
        let top = editing.cell.row as f32 * self.frame.row_height - self.painted_vertical_offset();
        let left = span.left - self.horizontal.offset();
        Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(self.frame.row_number_width))
                .right_0()
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top(px(top))
                        .left(px(left))
                        .w(px(span.width))
                        .h(px(self.frame.row_height))
                        .flex()
                        .items_center()
                        .bg(colors.content)
                        .border_2()
                        .border_color(colors.accent)
                        .child(Input::new(&self.editor_input).appearance(false).small().h_full().text_size(px(self.frame.font_size))),
                )
                .into_any_element(),
        )
    }

    fn render_find_bar(&self, colors: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let status: SharedString = match self.find.status() {
            FindStatus::Blank => SharedString::default(),
            FindStatus::NoMatches => tr("No matches"),
            FindStatus::Match { index, count } => trf("%@ of %@", &[&grouped(index), &grouped(count)]),
        };
        let has_matches = self.find.has_matches();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .flex_none()
            .h(px(FIND_BAR_HEIGHT))
            .pl(px(14.))
            .pr(px(10.))
            .bg(ground_palette(cx).window)
            .border_b_1()
            .border_color(colors.separator)
            .text_size(px(MIN_TEXT_SIZE))
            .child(Icon::new(IconName::Search).size(px(13.)).text_color(colors.secondary).flex_none())
            .child(div().w(px(260.)).min_w(px(80.)).flex_shrink_1().child(Input::new(&self.find_input).bg(colors.content).small().h(px(22.)).text_size(px(MIN_TEXT_SIZE))))
            .child(div().flex_none().whitespace_nowrap().text_color(colors.secondary).child(status))
            .child(find_step_button("data-grid-find-previous", IconName::ChevronUp, tr("Previous match (⇧⌘G)"), has_matches, colors).when(has_matches, |button| {
                button.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.find_previous(cx)))
            }))
            .child(find_step_button("data-grid-find-next", IconName::ChevronDown, tr("Next match (⌘G or Return)"), has_matches, colors).when(has_matches, |button| {
                button.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.find_next(cx)))
            }))
            .child(div().flex_1())
            .child(
                div()
                    .id("data-grid-find-done")
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(colors.label)
                    .cursor_pointer()
                    .child(tr("Done"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.hide_find(window, cx))),
            )
            .into_any_element()
    }

    /// Follows the mouse anywhere in the window while a drag that started in the grid goes on. The listeners are in
    /// every frame, so a release that comes before the frame after the press still ends the drag.
    fn render_drag_tracker(&self, cx: &mut Context<Self>) -> AnyElement {
        let grid = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let moved = grid.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase.bubble() && moved.upgrade().is_some_and(|grid| grid.read(cx).drag.is_some()) {
                        moved.update(cx, |grid, cx| grid.drag_to(event.position, event.pressed_button, cx)).ok();
                    }
                });
                let released = grid.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase.bubble() && event.button == MouseButton::Left && released.upgrade().is_some_and(|grid| grid.read(cx).drag.is_some()) {
                        released.update(cx, |grid, cx| grid.end_drag(cx)).ok();
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_0()
        .into_any_element()
    }

    fn build_context_menu(grid: &WeakEntity<DataGrid>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let Some(entity) = grid.upgrade() else {
            return menu;
        };
        let state = MenuState::new(entity.read(cx));
        match state.target {
            Some(ContextTarget::Header(position)) => column_menu(grid, &state, menu, Some(position)).scrollable(true).max_h(px(480.)),
            Some(ContextTarget::Columns) => column_menu(grid, &state, menu, None).scrollable(true).max_h(px(480.)),
            Some(_) => cell_menu(grid, &state, menu, window, cx),
            None if !state.rows.is_empty() => cell_menu(grid, &state, menu, window, cx),
            None => menu,
        }
    }
}

/// A borderless button that steps through the find matches.
fn find_step_button(id: &'static str, chevron: IconName, tip: SharedString, enabled: bool, colors: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(18.))
        .h(px(22.))
        .text_color(if enabled { colors.label } else { colors.tertiary })
        .when(enabled, |button| button.cursor_pointer())
        .child(Icon::new(chevron).size(px(13.)))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// What the context menu needs to know about the grid, read before the menu is built.
struct MenuState {
    target: Option<ContextTarget>,
    rows: BTreeSet<usize>,
    /// Whether the right-clicked cell is in a selected rectangle of more than one cell, which Copy Cells copies.
    copies_range: bool,
    /// The right-clicked cell's value as Copy Value copies it.
    clicked_value: Option<String>,
    /// The right-clicked cell, when Set NULL, Set Empty String and Set DEFAULT can change it.
    editable_cell: Option<GridCell>,
    rows_editable: bool,
    rows_insertable: bool,
    all_deleted: bool,
    json: Option<(usize, usize)>,
    clicked_column: Option<usize>,
    columns: Vec<(String, bool)>,
    visible_columns: usize,
}

impl MenuState {
    fn new(grid: &DataGrid) -> Self {
        let rows = grid.selected_rows();
        let clicked = match grid.context_target {
            Some(ContextTarget::Cell(point)) => Some(point),
            _ => None,
        };
        let clicked_cell = clicked.and_then(|point| Some(GridCell::new(point.row, grid.columns.get(point.column)?.data)));
        let clicked_value = clicked_cell.and_then(|cell| grid.result().rows.get(cell.row)?.get(cell.column));
        let json = clicked_cell.zip(clicked_value).and_then(|(cell, value)| looks_like_json(value, grid.type_name(cell.column)).then_some((cell.row, cell.column)));
        let copies_range = clicked.is_some_and(|point| {
            grid.selection.range().is_some_and(|range| range.contains(point.row, point.column) && (range.rows().count() > 1 || range.columns().count() > 1))
        });
        Self {
            target: grid.context_target,
            copies_range,
            clicked_value: clicked_value.map(CellValue::display_string),
            editable_cell: clicked_cell.filter(|cell| grid.can_edit(*cell)),
            rows_editable: grid.rows_editable(),
            rows_insertable: grid.rows_insertable,
            all_deleted: !rows.is_empty() && rows.iter().all(|row| grid.row_state(*row) == GridRowState::Deleted),
            json,
            clicked_column: clicked.map(|point| point.column),
            columns: grid.columns.iter().map(|column| (column.name.clone(), column.hidden)).collect(),
            visible_columns: grid.columns.visible_count(),
            rows,
        }
    }
}

fn menu_item(
    grid: &WeakEntity<DataGrid>,
    label: SharedString,
    enabled: bool,
    action: impl Fn(&mut DataGrid, &mut Window, &mut Context<DataGrid>) + 'static,
) -> PopupMenuItem {
    let grid = grid.clone();
    PopupMenuItem::new(label).disabled(!enabled).on_click(move |_, window, cx| {
        grid.update(cx, |grid, cx| action(grid, window, cx)).ok();
    })
}

fn cell_menu(grid: &WeakEntity<DataGrid>, state: &MenuState, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let many = state.rows.len() > 1;
    let has_rows = !state.rows.is_empty();
    let mut menu = menu;
    if let Some(cell) = state.editable_cell {
        menu = menu
            .item(menu_item(grid, tr("Set NULL"), true, move |grid, _, cx| grid.set_cell(cell, EditedValue::Null, cx)))
            .item(menu_item(grid, tr("Set Empty String"), true, move |grid, _, cx| grid.set_cell(cell, EditedValue::Text(String::new()), cx)))
            .item(menu_item(grid, tr("Set DEFAULT"), true, move |grid, _, cx| grid.set_cell(cell, EditedValue::Default, cx)))
            .separator();
    }
    if state.copies_range {
        menu = menu
            .item(menu_item(grid, tr("Copy Cells"), true, |grid, _, cx| grid.copy_selection(false, cx)))
            .item(menu_item(grid, tr("Copy Cells with Column Names"), true, |grid, _, cx| grid.copy_selection(true, cx)));
    } else if let Some(value) = state.clicked_value.clone() {
        menu = menu.item(menu_item(grid, tr("Copy Value"), true, move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(value.clone()))));
    }
    if let Some((row, column)) = state.json {
        menu = menu.item(menu_item(grid, tr("View as JSON"), true, move |_, _, cx| cx.emit(GridEvent::ShowJson { row, column })));
    }
    let formats = grid.clone();
    menu = menu
        .item(menu_item(grid, tr(if many { "Copy Rows" } else { "Copy Row" }), has_rows, |grid, _, cx| grid.copy_rows(false, cx)))
        .item(menu_item(grid, tr(if many { "Copy Rows with Column Names" } else { "Copy Row with Column Names" }), has_rows, |grid, _, cx| {
            grid.copy_rows(true, cx)
        }))
        .submenu(tr("Copy As"), window, cx, move |menu, _, _| {
            ExportFormat::ALL.into_iter().fold(menu, |menu, format| {
                menu.item(menu_item(&formats, tr(format.title()), true, move |grid, _, cx| {
                    let dialect = grid.copy_dialect;
                    grid.copy_as(format, &dialect, grid.copy_table.as_ref(), cx);
                }))
            })
        });
    let inserts = state.rows_editable && state.rows_insertable;
    menu = menu
        .separator()
        .item(menu_item(grid, tr("Add Row"), inserts, |_, _, cx| cx.emit(GridEvent::InsertRow)))
        .item(menu_item(grid, tr(if many { "Duplicate Rows" } else { "Duplicate Row" }), inserts && has_rows, |grid, _, cx| {
            grid.request_rows(GridEvent::DuplicateRows, true, cx)
        }));
    menu = if state.all_deleted {
        menu.item(menu_item(grid, tr(if many { "Restore Rows" } else { "Restore Row" }), state.rows_editable, |grid, _, cx| {
            grid.request_rows(GridEvent::RestoreRows, false, cx)
        }))
    } else {
        menu.item(menu_item(grid, tr(if many { "Delete Rows" } else { "Delete Row" }), state.rows_editable && has_rows, |grid, _, cx| {
            grid.request_rows(GridEvent::DeleteRows, false, cx)
        }))
    };
    if let Some(position) = state.clicked_column {
        let columns = grid.clone();
        let snapshot = ColumnMenuState { columns: state.columns.clone(), visible_columns: state.visible_columns };
        menu = menu.separator().submenu(tr("Column"), window, cx, move |menu, _, _| snapshot.build(&columns, menu, Some(position)));
    }
    menu
}

fn column_menu(grid: &WeakEntity<DataGrid>, state: &MenuState, menu: PopupMenu, position: Option<usize>) -> PopupMenu {
    ColumnMenuState { columns: state.columns.clone(), visible_columns: state.visible_columns }.build(grid, menu, position)
}

/// The columns' names and visibility, for the column menu.
#[derive(Clone)]
struct ColumnMenuState {
    columns: Vec<(String, bool)>,
    visible_columns: usize,
}

impl ColumnMenuState {
    /// The column list, after Hide and Size Column to Fit for the column at `position` when there is one.
    fn build(&self, grid: &WeakEntity<DataGrid>, mut menu: PopupMenu, position: Option<usize>) -> PopupMenu {
        if let Some(position) = position
            && let Some((name, hidden)) = self.columns.get(position)
        {
            menu = menu
                .item(menu_item(grid, trf("Hide “%@”", &[name]), !hidden && self.visible_columns > 1, move |grid, _, cx| {
                    grid.set_column_hidden(position, true, cx)
                }))
                .item(menu_item(grid, tr("Size Column to Fit"), !hidden, move |grid, window, cx| grid.fit_column(position, window, cx)))
                .separator();
        }
        for (index, (name, hidden)) in self.columns.iter().enumerate() {
            let hidden = *hidden;
            let enabled = hidden || self.visible_columns > 1;
            let item = menu_item(grid, SharedString::from(name.clone()), enabled, move |grid, _, cx| grid.set_column_hidden(index, !hidden, cx));
            menu = menu.item(item.checked(!hidden));
        }
        let any_hidden = self.columns.iter().any(|(_, hidden)| *hidden);
        menu.separator()
            .item(menu_item(grid, tr("Show All Columns"), any_hidden, |grid, _, cx| grid.show_all_columns(cx)))
            .item(menu_item(grid, tr("Reset Column Layout"), true, |grid, _, cx| grid.reset_column_layout(cx)))
    }
}

impl EventEmitter<GridEvent> for DataGrid {}

impl Focusable for DataGrid {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DataGrid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.refocus) {
            self.focus.focus(window, cx);
        }
        self.update_frame(cx);
        let colors = palette(cx);
        let grid = cx.entity().downgrade();
        let header = self.render_header(colors, cx);
        let body = self.render_body(colors, cx);
        div()
            .id("data-grid")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(holder_ground(colors.content, cx))
            .text_color(colors.label)
            .text_size(px(self.frame.font_size))
            .font_features(tabular_digits())
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &input::Copy, window, cx| {
                if this.text_field_has_focus(window, cx) {
                    cx.propagate();
                } else {
                    this.copy_selection(false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &input::SelectAll, window, cx| {
                if this.text_field_has_focus(window, cx) {
                    cx.propagate();
                } else {
                    this.select_all(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &input::Undo, window, cx| {
                if this.text_field_has_focus(window, cx) {
                    cx.propagate();
                } else if this.data.editable {
                    cx.emit(GridEvent::Undo);
                }
            }))
            .on_action(cx.listener(|this, _: &input::Redo, window, cx| {
                if this.text_field_has_focus(window, cx) {
                    cx.propagate();
                } else if this.data.editable {
                    cx.emit(GridEvent::Redo);
                }
            }))
            .on_action(cx.listener(|this, _: &input::Escape, window, cx| {
                if this.editing.is_some() && this.editor_input.read(cx).focus_handle(cx).is_focused(window) {
                    this.cancel_edit(window, cx);
                } else if this.find.is_visible() && this.find_input.read(cx).focus_handle(cx).is_focused(window) {
                    this.hide_find(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNextCell, window, cx| this.step_cell(CursorMove::Next, window, cx)))
            .on_action(cx.listener(|this, _: &SelectPreviousCell, window, cx| this.step_cell(CursorMove::Previous, window, cx)))
            .on_action(cx.listener(|this, _: &DeleteRows, _, cx| this.request_rows(GridEvent::DeleteRows, false, cx)))
            .on_action(cx.listener(|this, _: &DuplicateRows, _, cx| this.request_rows(GridEvent::DuplicateRows, true, cx)))
            .on_action(cx.listener(|this, _: &AddRow, _, cx| {
                if this.rows_editable() && this.rows_insertable {
                    cx.emit(GridEvent::InsertRow);
                }
            }))
            .on_action(cx.listener(|this, _: &SetCellsNull, _, cx| this.set_cells(EditedValue::Null, cx)))
            .on_action(cx.listener(|this, _: &SetCellsEmpty, _, cx| this.set_cells(EditedValue::Text(String::new()), cx)))
            .on_action(cx.listener(|this, _: &SetCellsDefault, _, cx| this.set_cells(EditedValue::Default, cx)))
            .on_action(cx.listener(|this, action: &CopyAs, _, cx| this.copy_as_action(action, cx)))
            .on_action(cx.listener(|this, _: &Find, window, cx| this.show_find(window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, window, cx| {
                if this.find.is_visible() {
                    this.find_next(cx);
                } else {
                    this.show_find(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
                if this.find.is_visible() {
                    this.find_previous(cx);
                } else {
                    this.show_find(window, cx);
                }
            }))
            .when(self.find.is_visible(), |this| this.child(self.render_find_bar(colors, cx)))
            .child(
                div()
                    .id("data-grid-table")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .on_scroll(cx.listener(Self::on_scroll))
                    .child(header)
                    .child(body)
                    .context_menu(move |menu, window, cx| DataGrid::build_context_menu(&grid, menu, window, cx)),
            )
            .child(self.render_drag_tracker(cx))
    }
}
