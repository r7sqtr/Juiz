//! The data grid's selection, column arrangement, navigation, hit testing and clipboard text,
//! kept free of GPUI so they can be tested without a window.

use std::collections::{BTreeSet, HashSet};
use std::ops::{Range, RangeInclusive};

use juiz_core::change_set::EditedValue;
use juiz_core::exporter::{ExportFormat, ExportOptions, ResultExporter};
use juiz_core::result_tools::{SelectionStatistics, delimited_line};
use juiz_core::{CellValue, QueryResult, SqlDialect, TableReference};
use juiz_store::ColumnLayout;

use crate::table_editor::GridCell;

/// The narrowest a column can be made.
pub const MIN_COLUMN_WIDTH: f32 = 40.;
/// The widest a column can be made.
pub const MAX_COLUMN_WIDTH: f32 = 2_000.;
/// Values longer than this many characters are cut in cells and cannot be edited in place.
pub const DISPLAY_CHARACTER_LIMIT: usize = 500;
const DISPLAY_BINARY_BYTES: usize = 64;

/// A cell by row and on-screen column position, counting hidden columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GridPoint {
    pub row: usize,
    pub column: usize,
}

impl GridPoint {
    pub fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }
}

/// A rectangle of cells between the cell where the selection started and the one it was extended to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellRange {
    pub anchor: GridPoint,
    pub focus: GridPoint,
}

impl CellRange {
    pub fn new(anchor: GridPoint, focus: GridPoint) -> Self {
        Self { anchor, focus }
    }

    pub fn single(point: GridPoint) -> Self {
        Self { anchor: point, focus: point }
    }

    pub fn rows(&self) -> RangeInclusive<usize> {
        self.anchor.row.min(self.focus.row)..=self.anchor.row.max(self.focus.row)
    }

    pub fn columns(&self) -> RangeInclusive<usize> {
        self.anchor.column.min(self.focus.column)..=self.anchor.column.max(self.focus.column)
    }

    pub fn contains(&self, row: usize, column: usize) -> bool {
        self.rows().contains(&row) && self.columns().contains(&column)
    }
}

/// A result column as the grid shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ArrangedColumn {
    /// The column's index in the result.
    pub data: usize,
    pub name: String,
    pub width: f32,
    pub hidden: bool,
}

/// Where a shown column sits horizontally, in pixels from the left edge of the first column.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnSpan {
    /// The column's on-screen position, counting hidden columns.
    pub position: usize,
    pub left: f32,
    pub width: f32,
}

impl ColumnSpan {
    pub fn right(&self) -> f32 {
        self.left + self.width
    }
}

/// The result's columns in the order, widths and visibility the user arranged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridColumns {
    columns: Vec<ArrangedColumn>,
    names_are_unique: bool,
}

impl GridColumns {
    /// Arranges `names` by `layout`, or in result order with `default_widths` when there is none.
    /// A layout is ignored when column names repeat, since it addresses columns by name.
    /// At least one column always stays shown.
    pub fn arrange(names: &[String], default_widths: &[f32], layout: Option<&ColumnLayout>) -> Self {
        let names_are_unique = names.iter().collect::<HashSet<_>>().len() == names.len();
        let layout = layout.filter(|_| names_are_unique);
        let order: Vec<usize> = match layout {
            Some(layout) => layout.arranged(names).iter().filter_map(|name| names.iter().position(|candidate| candidate == name)).collect(),
            None => (0..names.len()).collect(),
        };
        let mut columns: Vec<ArrangedColumn> = order
            .into_iter()
            .map(|data| {
                let name = names[data].clone();
                let saved = layout.and_then(|layout| layout.widths.get(&name)).map(|width| *width as f32);
                let width = saved.or_else(|| default_widths.get(data).copied()).unwrap_or(120.);
                let hidden = layout.is_some_and(|layout| layout.hidden.contains(&name));
                ArrangedColumn { data, name, width: width.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH), hidden }
            })
            .collect();
        if columns.iter().all(|column| column.hidden)
            && let Some(first) = columns.first_mut()
        {
            first.hidden = false;
        }
        Self { columns, names_are_unique }
    }

    pub fn len(&self) -> usize {
        self.columns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    pub fn get(&self, position: usize) -> Option<&ArrangedColumn> {
        self.columns.get(position)
    }

    pub fn iter(&self) -> impl Iterator<Item = &ArrangedColumn> {
        self.columns.iter()
    }

    pub fn visible_count(&self) -> usize {
        self.columns.iter().filter(|column| !column.hidden).count()
    }

    pub fn first_visible(&self) -> Option<usize> {
        self.columns.iter().position(|column| !column.hidden)
    }

    pub fn last_visible(&self) -> Option<usize> {
        self.columns.iter().rposition(|column| !column.hidden)
    }

    /// The nearest shown column after (`forward`) or before `position`.
    pub fn adjacent_visible(&self, position: usize, forward: bool) -> Option<usize> {
        if forward {
            (position + 1..self.columns.len()).find(|candidate| !self.columns[*candidate].hidden)
        } else {
            (0..position.min(self.columns.len())).rev().find(|candidate| !self.columns[*candidate].hidden)
        }
    }

    /// Result columns of the shown columns at `positions`, left to right.
    pub fn data_columns(&self, positions: RangeInclusive<usize>) -> Vec<usize> {
        positions.filter_map(|position| self.columns.get(position).filter(|column| !column.hidden).map(|column| column.data)).collect()
    }

    /// Result columns of every shown column, left to right.
    pub fn visible_data_columns(&self) -> Vec<usize> {
        self.columns.iter().filter(|column| !column.hidden).map(|column| column.data).collect()
    }

    /// The on-screen position of the first column named `name`.
    pub fn position_of_name(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|column| column.name == name)
    }

    /// The on-screen position of result column `data`.
    pub fn position_of_data(&self, data: usize) -> Option<usize> {
        self.columns.iter().position(|column| column.data == data)
    }

    /// The arrangement to save, or `None` when column names repeat.
    pub fn layout(&self) -> Option<ColumnLayout> {
        if !self.names_are_unique {
            return None;
        }
        let mut layout = ColumnLayout::default();
        for column in &self.columns {
            layout.order.push(column.name.clone());
            layout.widths.insert(column.name.clone(), f64::from(column.width.round()));
            if column.hidden {
                layout.hidden.insert(column.name.clone());
            }
        }
        Some(layout)
    }

    /// Moves the column at `from` in front of the column at `before`, or to the end when `before` is the column count.
    pub fn move_before(&mut self, from: usize, before: usize) -> bool {
        let count = self.columns.len();
        if from >= count || before > count || before == from || before == from + 1 {
            return false;
        }
        let column = self.columns.remove(from);
        let index = if before > from { before - 1 } else { before };
        self.columns.insert(index, column);
        true
    }

    pub fn set_width(&mut self, position: usize, width: f32) -> bool {
        let Some(column) = self.columns.get_mut(position) else {
            return false;
        };
        let width = width.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH);
        if (column.width - width).abs() < 0.5 {
            return false;
        }
        column.width = width;
        true
    }

    /// Hides or shows a column. The last shown column cannot be hidden.
    pub fn set_hidden(&mut self, position: usize, hidden: bool) -> bool {
        let visible = self.visible_count();
        let Some(column) = self.columns.get_mut(position) else {
            return false;
        };
        if column.hidden == hidden || (hidden && visible <= 1) {
            return false;
        }
        column.hidden = hidden;
        true
    }

    pub fn show_all(&mut self) -> bool {
        let changed = self.columns.iter().any(|column| column.hidden);
        for column in &mut self.columns {
            column.hidden = false;
        }
        changed
    }

    /// The horizontal extent of every shown column, left to right.
    pub fn spans(&self) -> Vec<ColumnSpan> {
        let mut left = 0.;
        let mut spans = Vec::with_capacity(self.columns.len());
        for (position, column) in self.columns.iter().enumerate().filter(|(_, column)| !column.hidden) {
            spans.push(ColumnSpan { position, left, width: column.width });
            left += column.width;
        }
        spans
    }
}

/// The total width of `spans`.
pub fn content_width(spans: &[ColumnSpan]) -> f32 {
    spans.last().map_or(0., ColumnSpan::right)
}

/// Indexes of the spans that intersect the window from `scroll_x` to `scroll_x + viewport`.
pub fn visible_spans(spans: &[ColumnSpan], scroll_x: f32, viewport: f32) -> Range<usize> {
    let start = spans.partition_point(|span| span.right() <= scroll_x);
    let end = spans.partition_point(|span| span.left < scroll_x + viewport);
    start..end.max(start)
}

/// The index of the span that contains `x`.
pub fn span_at(spans: &[ColumnSpan], x: f32) -> Option<usize> {
    if x < 0. {
        return None;
    }
    let index = spans.partition_point(|span| span.right() <= x);
    (index < spans.len()).then_some(index)
}

/// The gap between spans nearest to `x`: 0 is before the first span, `spans.len()` after the last.
pub fn drop_gap(spans: &[ColumnSpan], x: f32) -> usize {
    let mut best = 0;
    let mut best_distance = f32::MAX;
    for gap in 0..=spans.len() {
        let edge = if gap < spans.len() { spans[gap].left } else { content_width(spans) };
        let distance = (edge - x).abs();
        if distance < best_distance {
            best = gap;
            best_distance = distance;
        }
    }
    best
}

/// The scroll offset that brings the span into view, keeping `scroll_x` when it already is.
pub fn scroll_to_reveal(span: &ColumnSpan, scroll_x: f32, viewport: f32) -> f32 {
    if span.left < scroll_x || viewport <= 0. {
        span.left
    } else if span.right() > scroll_x + viewport {
        (span.right() - viewport).min(span.left)
    } else {
        scroll_x
    }
}

/// How a direction key moves the focused cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorMove {
    Left,
    Right,
    Up,
    Down,
    RowStart,
    RowEnd,
    Top,
    Bottom,
    PageUp,
    PageDown,
    /// Tab: the next column, then the first column of the next row.
    Next,
    /// Shift-Tab: the previous column, then the last column of the previous row.
    Previous,
}

/// The cells and rows the user selected.
///
/// Either a rectangle of cells (whose rows count as selected), or rows picked one by one with ⌘-click.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridSelection {
    range: Option<CellRange>,
    picked_rows: BTreeSet<usize>,
}

impl GridSelection {
    pub fn range(&self) -> Option<CellRange> {
        self.range
    }

    pub fn focus(&self) -> Option<GridPoint> {
        self.range.map(|range| range.focus)
    }

    pub fn anchor(&self) -> Option<GridPoint> {
        self.range.map(|range| range.anchor)
    }

    /// The row of the focused cell, or the last row picked.
    pub fn focused_row(&self) -> Option<usize> {
        self.focus().map(|focus| focus.row).or_else(|| self.picked_rows.last().copied())
    }

    pub fn contains_row(&self, row: usize) -> bool {
        match self.range {
            Some(range) => range.rows().contains(&row),
            None => self.picked_rows.contains(&row),
        }
    }

    pub fn contains_cell(&self, row: usize, column: usize) -> bool {
        match self.range {
            Some(range) => range.contains(row, column),
            None => self.picked_rows.contains(&row),
        }
    }

    pub fn rows(&self) -> BTreeSet<usize> {
        match self.range {
            Some(range) => range.rows().collect(),
            None => self.picked_rows.clone(),
        }
    }

    pub fn clear(&mut self) {
        self.range = None;
        self.picked_rows.clear();
    }

    pub fn select(&mut self, point: GridPoint) {
        self.set_range(CellRange::single(point));
    }

    /// Extends the rectangle from its anchor to `point`, or selects `point` alone when nothing is selected.
    pub fn extend(&mut self, point: GridPoint) {
        let anchor = self.anchor().unwrap_or(point);
        self.set_range(CellRange::new(anchor, point));
    }

    pub fn set_range(&mut self, range: CellRange) {
        self.range = Some(range);
        self.picked_rows.clear();
    }

    /// Selects whole rows from `from` to `to`, between the first and last shown column.
    pub fn select_rows(&mut self, from: usize, to: usize, first_column: usize, last_column: usize) {
        self.set_range(CellRange::new(GridPoint::new(from, first_column), GridPoint::new(to, last_column)));
    }

    /// Adds `row` to the selected rows, or takes it out, as ⌘-click does.
    pub fn toggle_row(&mut self, row: usize, first_column: usize, last_column: usize) {
        let mut rows = self.rows();
        if !rows.remove(&row) {
            rows.insert(row);
        }
        self.clear();
        let (Some(first), Some(last)) = (rows.first().copied(), rows.last().copied()) else {
            return;
        };
        if last - first + 1 == rows.len() {
            self.select_rows(first, last, first_column, last_column);
        } else {
            self.picked_rows = rows;
        }
    }

    pub fn select_all(&mut self, row_count: usize, columns: &GridColumns) {
        match (row_count, columns.first_visible(), columns.last_visible()) {
            (1.., Some(first), Some(last)) => self.select_rows(0, row_count - 1, first, last),
            _ => self.clear(),
        }
    }

    /// Drops rows and columns that no longer exist after the data changed.
    pub fn clamp(&mut self, row_count: usize, column_count: usize) {
        self.picked_rows.retain(|row| *row < row_count);
        let Some(mut range) = self.range else {
            return;
        };
        if row_count == 0 || column_count == 0 {
            self.range = None;
            return;
        }
        for point in [&mut range.anchor, &mut range.focus] {
            point.row = point.row.min(row_count - 1);
            point.column = point.column.min(column_count - 1);
        }
        self.range = Some(range);
    }

    /// Moves the focused cell, extending the rectangle from its anchor when `extend` is set.
    /// `page` is how many rows Page Up and Page Down move. Returns the new focus.
    pub fn move_cursor(&mut self, movement: CursorMove, extend: bool, row_count: usize, columns: &GridColumns, page: usize) -> Option<GridPoint> {
        let (Some(first), Some(last)) = (columns.first_visible(), columns.last_visible()) else {
            return None;
        };
        if row_count == 0 {
            return None;
        }
        let Some(current) = self.focus().or_else(|| self.picked_rows.last().map(|row| GridPoint::new(*row, first))) else {
            let start = GridPoint::new(0, first);
            self.select(start);
            return Some(start);
        };
        let last_row = row_count - 1;
        let row = current.row.min(last_row);
        let column = current.column;
        let next = match movement {
            CursorMove::Left => GridPoint::new(row, columns.adjacent_visible(column, false).unwrap_or(column)),
            CursorMove::Right => GridPoint::new(row, columns.adjacent_visible(column, true).unwrap_or(column)),
            CursorMove::Up => GridPoint::new(row.saturating_sub(1), column),
            CursorMove::Down => GridPoint::new((row + 1).min(last_row), column),
            CursorMove::RowStart => GridPoint::new(row, first),
            CursorMove::RowEnd => GridPoint::new(row, last),
            CursorMove::Top => GridPoint::new(0, column),
            CursorMove::Bottom => GridPoint::new(last_row, column),
            CursorMove::PageUp => GridPoint::new(row.saturating_sub(page.max(1)), column),
            CursorMove::PageDown => GridPoint::new((row + page.max(1)).min(last_row), column),
            CursorMove::Next => match columns.adjacent_visible(column, true) {
                Some(next) => GridPoint::new(row, next),
                None if row < last_row => GridPoint::new(row + 1, first),
                None => GridPoint::new(row, column),
            },
            CursorMove::Previous => match columns.adjacent_visible(column, false) {
                Some(previous) => GridPoint::new(row, previous),
                None if row > 0 => GridPoint::new(row - 1, last),
                None => GridPoint::new(row, column),
            },
        };
        if extend && !matches!(movement, CursorMove::Next | CursorMove::Previous) {
            self.extend(next);
        } else {
            self.select(next);
        }
        Some(next)
    }
}

/// The rows and result columns a copy takes: the selected rectangle, or the selected rows across every shown column.
pub fn selected_block(row_count: usize, selection: &GridSelection, columns: &GridColumns) -> Option<(Vec<usize>, Vec<usize>)> {
    let (rows, data_columns) = match selection.range() {
        Some(range) => (range.rows().filter(|row| *row < row_count).collect::<Vec<_>>(), columns.data_columns(range.columns())),
        None => (selection.rows().into_iter().filter(|row| *row < row_count).collect(), columns.visible_data_columns()),
    };
    (!rows.is_empty() && !data_columns.is_empty()).then_some((rows, data_columns))
}

/// Every selected cell in result coordinates, row by row.
pub fn selected_cells(row_count: usize, selection: &GridSelection, columns: &GridColumns) -> Vec<GridCell> {
    let Some((rows, data_columns)) = selected_block(row_count, selection, columns) else {
        return Vec::new();
    };
    rows.iter().flat_map(|row| data_columns.iter().map(move |column| GridCell::new(*row, *column))).collect()
}

/// Totals of the selected cells, or `None` when fewer than two cells are selected.
pub fn selection_statistics(result: &QueryResult, selection: &GridSelection, columns: &GridColumns) -> Option<SelectionStatistics> {
    let (rows, data_columns) = selected_block(result.rows.len(), selection, columns)?;
    if rows.len() * data_columns.len() < 2 {
        return None;
    }
    let values = rows.iter().flat_map(|row| data_columns.iter().filter_map(move |column| result.rows[*row].get(*column)));
    Some(SelectionStatistics::new(values))
}

/// The selection as tab-separated text, one line per row, optionally under a line of column names.
/// A single cell is copied as its bare value.
pub fn copy_text(result: &QueryResult, selection: &GridSelection, columns: &GridColumns, include_headers: bool) -> Option<String> {
    let (rows, data_columns) = selected_block(result.rows.len(), selection, columns)?;
    if !include_headers && rows.len() == 1 && data_columns.len() == 1 {
        return Some(display_value(result, rows[0], data_columns[0]));
    }
    Some(tab_separated(result, &rows, &data_columns, include_headers))
}

/// Whole rows as tab-separated text across every shown column, one line per row, optionally under a line of column
/// names. Rows that are not in the result are left out.
pub fn copy_rows_text(result: &QueryResult, rows: &BTreeSet<usize>, columns: &GridColumns, include_headers: bool) -> Option<String> {
    let rows: Vec<usize> = rows.iter().copied().filter(|row| *row < result.rows.len()).collect();
    let data_columns = columns.visible_data_columns();
    (!rows.is_empty() && !data_columns.is_empty()).then(|| tab_separated(result, &rows, &data_columns, include_headers))
}

fn display_value(result: &QueryResult, row: usize, column: usize) -> String {
    result.rows[row].get(column).map(CellValue::display_string).unwrap_or_default()
}

fn tab_separated(result: &QueryResult, rows: &[usize], data_columns: &[usize], include_headers: bool) -> String {
    let mut lines = Vec::with_capacity(rows.len() + 1);
    if include_headers {
        let names: Vec<&str> = data_columns.iter().filter_map(|column| result.columns.get(*column)).map(|column| column.name.as_str()).collect();
        lines.push(delimited_line(&names, '\t'));
    }
    for row in rows {
        let fields: Vec<String> = data_columns.iter().map(|column| display_value(result, *row, *column)).collect();
        lines.push(delimited_line(&fields, '\t'));
    }
    lines.join("\n")
}

/// The selection written in an export format. INSERT statements go into `table`, or `table_name` when it is unknown.
pub fn export_text(
    result: &QueryResult,
    selection: &GridSelection,
    columns: &GridColumns,
    format: ExportFormat,
    dialect: &SqlDialect,
    table: Option<&TableReference>,
) -> Option<String> {
    let (rows, data_columns) = selected_block(result.rows.len(), selection, columns)?;
    let mut options = ExportOptions::new(format);
    options.insert_table = table.cloned().unwrap_or_else(|| TableReference::new(None, "table_name"));
    options.rows_per_insert = 500;
    let exported_columns = data_columns.iter().filter_map(|column| result.columns.get(*column).cloned()).collect();
    let mut exporter = ResultExporter::new(exported_columns, options, *dialect);
    let values: Vec<Vec<CellValue>> = rows
        .iter()
        .map(|row| data_columns.iter().map(|column| result.rows[*row].get(*column).cloned().unwrap_or(CellValue::Null)).collect())
        .collect();
    let mut text = exporter.begin();
    text.push_str(&exporter.write(&values));
    text.push_str(&exporter.finish());
    if text.ends_with('\n') {
        text.pop();
    }
    Some(text)
}

/// How a value is drawn in a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    Value,
    Null,
    Default,
    Empty,
    Binary,
}

/// The single line a cell shows for `value`: long text is cut and line breaks become ↵, binary values are hex.
pub fn cell_text(value: &CellValue) -> String {
    match value {
        CellValue::Null => "NULL".to_string(),
        CellValue::Text(text) => {
            if text.len() <= DISPLAY_CHARACTER_LIMIT && !text.contains(['\n', '\r']) {
                return text.clone();
            }
            let mut characters = text.chars();
            let prefix: String = characters.by_ref().take(DISPLAY_CHARACTER_LIMIT).collect();
            let line = prefix.replace("\r\n", "↵").replace(['\n', '\r'], "↵");
            if characters.next().is_some() { format!("{line}…") } else { line }
        }
        CellValue::Binary(bytes) => {
            let hex: String = bytes.iter().take(DISPLAY_BINARY_BYTES).map(|byte| format!("{byte:02X}")).collect();
            let more = if bytes.len() > DISPLAY_BINARY_BYTES { "…" } else { "" };
            format!("0x{hex}{more}")
        }
    }
}

/// What kind of value a cell holds, for its color and style.
pub fn cell_kind(value: &CellValue, is_default: bool) -> CellKind {
    match value {
        CellValue::Null => CellKind::Null,
        CellValue::Binary(_) => CellKind::Binary,
        CellValue::Text(_) if is_default => CellKind::Default,
        CellValue::Text(text) if text.is_empty() => CellKind::Empty,
        CellValue::Text(_) => CellKind::Value,
    }
}

/// Whether a column type holds numbers, which are aligned to the right.
pub fn is_numeric_type(type_name: &str) -> bool {
    let lowered = type_name.to_lowercase();
    ["int", "serial", "numeric", "decimal", "float", "double", "real", "money"].iter().any(|kind| lowered.contains(kind))
        && !lowered.contains("interval")
        && !lowered.contains("point")
}

/// Whether the JSON viewer can show `value`: any text of a JSON column, or text that looks like an object or array.
pub fn looks_like_json(value: &CellValue, type_name: &str) -> bool {
    let Some(text) = value.text() else {
        return false;
    };
    if type_name.to_lowercase().contains("json") {
        return true;
    }
    let trimmed = text.trim();
    (trimmed.starts_with('{') && trimmed.ends_with('}')) || (trimmed.starts_with('[') && trimmed.ends_with(']'))
}

/// The text an in-place editor starts with, or `None` when the value is too long or has line breaks
/// and must be edited in the inspector instead.
pub fn inline_edit_text(value: &CellValue, is_default: bool) -> Option<String> {
    if let Some(text) = value.text()
        && (text.contains(['\n', '\r']) || text.chars().count() > DISPLAY_CHARACTER_LIMIT)
    {
        return None;
    }
    match value {
        CellValue::Text(text) if !is_default => Some(text.clone()),
        _ => Some(String::new()),
    }
}

/// The edit an in-place editor makes when it closes with `text`, or `None` when nothing changed.
/// An empty editor over NULL or DEFAULT leaves the value alone.
pub fn edit_result(original: &CellValue, is_default: bool, text: &str) -> Option<EditedValue> {
    let is_placeholder = original.is_null() || is_default;
    let unchanged = if is_placeholder { text.is_empty() } else { matches!(original, CellValue::Text(current) if current == text) };
    (!unchanged).then(|| EditedValue::Text(text.to_string()))
}

/// A first guess at a column's width from its title and the first rows, as the Swift grid made it.
pub fn estimated_width(title: &str, values: impl Iterator<Item = usize>, font_size: f32) -> f32 {
    let sample = values.max().unwrap_or(0);
    let characters = (title.chars().count() + 4).max(sample) as f32;
    let scale = font_size / 12.;
    (characters * 7.8 * scale + 20.).clamp(60., 360. * scale.max(1.))
}

/// `value` with thousands separated by commas.
pub fn grouped(value: usize) -> String {
    let digits = value.to_string();
    let mut output = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            output.push(',');
        }
        output.push(digit);
    }
    output
}

/// The width of the row-number column: room for the largest number on the page.
pub fn row_number_width(last_number: usize, font_size: f32) -> f32 {
    let characters = grouped(last_number.max(99)).chars().count() as f32;
    (characters * font_size * 0.62 + 18.).ceil()
}

/// The modifier keys held with a key, as the grid's key handling needs them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyModifiers {
    pub shift: bool,
    pub command: bool,
    pub control: bool,
    pub alt: bool,
    pub function: bool,
}

/// What a key pressed while the grid has focus does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyCommand {
    Move { movement: CursorMove, extend: bool },
    BeginEditing,
    /// Starts editing the focused cell with this text typed.
    Type(String),
}

/// The command for a key, from GPUI's key name and the character it types.
pub fn key_command(key: &str, key_char: Option<&str>, modifiers: KeyModifiers) -> Option<KeyCommand> {
    let extend = modifiers.shift;
    let movement = |movement| Some(KeyCommand::Move { movement, extend });
    if modifiers.alt {
        return None;
    }
    match key {
        "up" | "down" | "left" | "right" if modifiers.control => None,
        "up" if modifiers.command => movement(CursorMove::Top),
        "down" if modifiers.command => movement(CursorMove::Bottom),
        "left" if modifiers.command => movement(CursorMove::RowStart),
        "right" if modifiers.command => movement(CursorMove::RowEnd),
        "up" => movement(CursorMove::Up),
        "down" => movement(CursorMove::Down),
        "left" => movement(CursorMove::Left),
        "right" => movement(CursorMove::Right),
        "home" if modifiers.command || modifiers.control => movement(CursorMove::Top),
        "end" if modifiers.command || modifiers.control => movement(CursorMove::Bottom),
        "home" => movement(CursorMove::RowStart),
        "end" => movement(CursorMove::RowEnd),
        "pageup" => movement(CursorMove::PageUp),
        "pagedown" => movement(CursorMove::PageDown),
        "tab" if modifiers.command || modifiers.control => None,
        "tab" => Some(KeyCommand::Move { movement: if modifiers.shift { CursorMove::Previous } else { CursorMove::Next }, extend: false }),
        "enter" if !modifiers.shift && !modifiers.command && !modifiers.control => Some(KeyCommand::BeginEditing),
        "enter" | "escape" | "backspace" | "delete" => None,
        _ if modifiers.command || modifiers.control || modifiers.function => None,
        _ => key_char
            .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
            .map(|text| KeyCommand::Type(text.to_string())),
    }
}

/// Where the grid's rows and columns sit, for turning a mouse position into a cell.
#[derive(Clone, Copy, Debug)]
pub struct BodyGeometry<'a> {
    pub row_height: f32,
    pub row_number_width: f32,
    /// How far the columns are scrolled to the left, in pixels.
    pub scroll_x: f32,
    /// How far the rows are scrolled up, in pixels.
    pub scroll_y: f32,
    pub row_count: usize,
    pub spans: &'a [ColumnSpan],
    pub width: f32,
    pub height: f32,
}

/// What a mouse position over the grid's rows points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyHit {
    RowNumber(usize),
    Cell(GridPoint),
    /// Below the last row or right of the last column.
    Empty,
}

/// The row number or cell at `(x, y)`, measured from the top left of the rows' area.
/// With `clamp`, positions outside the grid snap to the nearest cell, as a drag needs;
/// without it they give `None`.
pub fn hit_test(geometry: &BodyGeometry, x: f32, y: f32, clamp: bool) -> Option<BodyHit> {
    if geometry.row_height <= 0. {
        return None;
    }
    let outside = x < 0. || y < 0. || x >= geometry.width || y >= geometry.height;
    if outside && !clamp {
        return None;
    }
    let raw_row = ((y + geometry.scroll_y) / geometry.row_height).floor();
    let row = if raw_row < 0. { 0 } else { raw_row as usize };
    if geometry.row_count == 0 {
        return if clamp { None } else { Some(BodyHit::Empty) };
    }
    let row = if clamp {
        row.min(geometry.row_count - 1)
    } else if row >= geometry.row_count {
        return Some(BodyHit::Empty);
    } else {
        row
    };
    if x < geometry.row_number_width {
        if !clamp {
            return Some(BodyHit::RowNumber(row));
        }
        return geometry.spans.first().map(|span| BodyHit::Cell(GridPoint::new(row, span.position)));
    }
    let content_x = x - geometry.row_number_width + geometry.scroll_x;
    let index = match span_at(geometry.spans, content_x) {
        Some(index) => index,
        None if clamp => geometry.spans.len().checked_sub(1)?,
        None => return Some(BodyHit::Empty),
    };
    Some(BodyHit::Cell(GridPoint::new(row, geometry.spans[index].position)))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use juiz_core::change_set::EditedValue;
    use juiz_core::exporter::ExportFormat;
    use juiz_core::{CellValue, DatabaseKind, QueryResult, ResultColumn, SqlDialect, TableReference};
    use juiz_store::ColumnLayout;

    use super::{
        BodyGeometry, BodyHit, CellKind, CellRange, CursorMove, GridColumns, GridPoint, GridSelection, KeyCommand, KeyModifiers,
        cell_kind, cell_text, content_width, copy_rows_text, copy_text, drop_gap, edit_result, export_text, grouped, hit_test, inline_edit_text,
        is_numeric_type, key_command, looks_like_json, row_number_width, scroll_to_reveal, selected_cells, selection_statistics,
        span_at, visible_spans,
    };
    use crate::table_editor::GridCell;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    fn result() -> QueryResult {
        let text = |value: &str| CellValue::Text(value.into());
        QueryResult {
            columns: vec![ResultColumn::new("id", "int"), ResultColumn::new("name", "varchar"), ResultColumn::new("note", "text")],
            rows: vec![
                vec![text("1"), text("Ann"), CellValue::Null],
                vec![text("2"), text("Bob\tB"), text("x")],
                vec![text("3"), text("Cy"), text("")],
            ],
            ..QueryResult::default()
        }
    }

    fn columns() -> GridColumns {
        GridColumns::arrange(&names(&["id", "name", "note"]), &[50., 100., 150.], None)
    }

    #[test]
    fn arranges_columns_by_a_saved_layout() {
        let layout = ColumnLayout {
            order: names(&["note", "id"]),
            widths: BTreeMap::from([("id".to_string(), 80.), ("note".to_string(), 10.)]),
            hidden: BTreeSet::from(["name".to_string()]),
        };
        let columns = GridColumns::arrange(&names(&["id", "name", "note"]), &[50., 100., 150.], Some(&layout));
        let arranged: Vec<(usize, f32, bool)> = columns.iter().map(|column| (column.data, column.width, column.hidden)).collect();
        assert_eq!(arranged, vec![(2, 40., false), (0, 80., false), (1, 100., true)]);
        assert_eq!(columns.visible_data_columns(), vec![2, 0]);
        assert_eq!(columns.position_of_name("name"), Some(2));
        assert_eq!(columns.position_of_name("missing"), None);
        let saved = columns.layout().unwrap();
        assert_eq!(saved.order, names(&["note", "id", "name"]));
        assert!(saved.hidden.contains("name"));
    }

    #[test]
    fn ignores_layouts_when_names_repeat_and_keeps_one_column_shown() {
        let layout = ColumnLayout { hidden: BTreeSet::from(["a".to_string()]), ..ColumnLayout::default() };
        let repeated = GridColumns::arrange(&names(&["a", "a"]), &[], Some(&layout));
        assert!(repeated.iter().all(|column| !column.hidden));
        assert!(repeated.layout().is_none());
        let all_hidden = ColumnLayout { hidden: BTreeSet::from(["a".to_string(), "b".to_string()]), ..ColumnLayout::default() };
        let mut columns = GridColumns::arrange(&names(&["a", "b"]), &[], Some(&all_hidden));
        assert_eq!(columns.visible_count(), 1);
        assert!(!columns.set_hidden(0, true));
        assert!(columns.show_all());
        assert_eq!(columns.visible_count(), 2);
    }

    #[test]
    fn moves_and_resizes_columns() {
        let mut columns = columns();
        assert!(columns.move_before(0, 3));
        assert_eq!(columns.visible_data_columns(), vec![1, 2, 0]);
        assert!(columns.move_before(2, 0));
        assert_eq!(columns.visible_data_columns(), vec![0, 1, 2]);
        assert!(!columns.move_before(1, 2));
        assert!(columns.set_width(1, 5.));
        assert_eq!(columns.get(1).unwrap().width, 40.);
        assert!(columns.set_width(1, 9_999.));
        assert_eq!(columns.get(1).unwrap().width, 2_000.);
    }

    #[test]
    fn finds_spans_for_scrolling_and_hit_testing() {
        let mut columns = columns();
        columns.set_hidden(1, true);
        let spans = columns.spans();
        assert_eq!(spans.iter().map(|span| (span.position, span.left)).collect::<Vec<_>>(), vec![(0, 0.), (2, 50.)]);
        assert_eq!(content_width(&spans), 200.);
        assert_eq!(visible_spans(&spans, 0., 40.), 0..1);
        assert_eq!(visible_spans(&spans, 49., 10.), 0..2);
        assert_eq!(visible_spans(&spans, 60., 500.), 1..2);
        assert_eq!(span_at(&spans, 50.), Some(1));
        assert_eq!(span_at(&spans, 200.), None);
        assert_eq!(drop_gap(&spans, 10.), 0);
        assert_eq!(drop_gap(&spans, 60.), 1);
        assert_eq!(drop_gap(&spans, 190.), 2);
        assert_eq!(scroll_to_reveal(&spans[1], 0., 160.), 40.);
        assert_eq!(scroll_to_reveal(&spans[1], 0., 100.), 50.);
        assert_eq!(scroll_to_reveal(&spans[0], 60., 100.), 0.);
        assert_eq!(scroll_to_reveal(&spans[1], 40., 200.), 40.);
    }

    #[test]
    fn hit_tests_rows_cells_and_drags_outside() {
        let spans = columns().spans();
        let geometry =
            BodyGeometry { row_height: 20., row_number_width: 30., scroll_x: 10., scroll_y: 20., row_count: 3, spans: &spans, width: 400., height: 100. };
        assert_eq!(hit_test(&geometry, 5., 5., false), Some(BodyHit::RowNumber(1)));
        assert_eq!(hit_test(&geometry, 30., 5., false), Some(BodyHit::Cell(GridPoint::new(1, 0))));
        assert_eq!(hit_test(&geometry, 75., 25., false), Some(BodyHit::Cell(GridPoint::new(2, 1))));
        assert_eq!(hit_test(&geometry, 75., 45., false), Some(BodyHit::Empty));
        assert_eq!(hit_test(&geometry, 395., 5., false), Some(BodyHit::Empty));
        assert_eq!(hit_test(&geometry, -5., 5., false), None);
        assert_eq!(hit_test(&geometry, 900., 500., true), Some(BodyHit::Cell(GridPoint::new(2, 2))));
        assert_eq!(hit_test(&geometry, -50., -80., true), Some(BodyHit::Cell(GridPoint::new(0, 0))));
    }

    #[test]
    fn selects_cells_rows_and_everything() {
        let columns = columns();
        let mut selection = GridSelection::default();
        selection.select(GridPoint::new(1, 1));
        selection.extend(GridPoint::new(2, 2));
        assert_eq!(selection.range(), Some(CellRange::new(GridPoint::new(1, 1), GridPoint::new(2, 2))));
        assert_eq!(selection.rows(), BTreeSet::from([1, 2]));
        assert_eq!(selected_cells(3, &selection, &columns), vec![GridCell::new(1, 1), GridCell::new(1, 2), GridCell::new(2, 1), GridCell::new(2, 2)]);
        selection.toggle_row(0, 0, 2);
        assert_eq!(selection.range(), Some(CellRange::new(GridPoint::new(0, 0), GridPoint::new(2, 2))));
        selection.toggle_row(1, 0, 2);
        assert_eq!(selection.range(), None);
        assert_eq!(selection.rows(), BTreeSet::from([0, 2]));
        assert_eq!(selection.focused_row(), Some(2));
        assert_eq!(selected_cells(3, &selection, &columns).len(), 6);
        selection.select_all(3, &columns);
        assert_eq!(selection.range(), Some(CellRange::new(GridPoint::new(0, 0), GridPoint::new(2, 2))));
        selection.clamp(2, 3);
        assert_eq!(selection.range().unwrap().focus, GridPoint::new(1, 2));
        selection.clamp(0, 3);
        assert!(selection.range().is_none() && selection.rows().is_empty());
    }

    #[test]
    fn moves_the_cursor_with_keys() {
        let mut columns = columns();
        columns.set_hidden(1, true);
        let mut selection = GridSelection::default();
        assert_eq!(selection.move_cursor(CursorMove::Down, false, 3, &columns, 10), Some(GridPoint::new(0, 0)));
        assert_eq!(selection.move_cursor(CursorMove::Right, false, 3, &columns, 10), Some(GridPoint::new(0, 2)));
        assert_eq!(selection.move_cursor(CursorMove::Right, false, 3, &columns, 10), Some(GridPoint::new(0, 2)));
        assert_eq!(selection.move_cursor(CursorMove::Next, false, 3, &columns, 10), Some(GridPoint::new(1, 0)));
        assert_eq!(selection.move_cursor(CursorMove::Previous, false, 3, &columns, 10), Some(GridPoint::new(0, 2)));
        assert_eq!(selection.move_cursor(CursorMove::PageDown, true, 3, &columns, 10), Some(GridPoint::new(2, 2)));
        assert_eq!(selection.range(), Some(CellRange::new(GridPoint::new(0, 2), GridPoint::new(2, 2))));
        assert_eq!(selection.move_cursor(CursorMove::RowStart, true, 3, &columns, 10), Some(GridPoint::new(2, 0)));
        assert_eq!(selection.anchor(), Some(GridPoint::new(0, 2)));
        assert_eq!(selection.move_cursor(CursorMove::Top, false, 3, &columns, 10), Some(GridPoint::new(0, 0)));
        assert_eq!(selection.range(), Some(CellRange::single(GridPoint::new(0, 0))));
        assert_eq!(selection.move_cursor(CursorMove::Up, false, 0, &columns, 10), None);
    }

    #[test]
    fn copies_cells_as_tab_separated_text() {
        let result = result();
        let columns = columns();
        let mut selection = GridSelection::default();
        assert_eq!(copy_text(&result, &selection, &columns, false), None);
        selection.select(GridPoint::new(1, 1));
        assert_eq!(copy_text(&result, &selection, &columns, false).as_deref(), Some("Bob\tB"));
        assert_eq!(copy_text(&result, &selection, &columns, true).as_deref(), Some("name\n\"Bob\tB\""));
        selection.extend(GridPoint::new(0, 2));
        assert_eq!(copy_text(&result, &selection, &columns, false).as_deref(), Some("Ann\tNULL\n\"Bob\tB\"\tx"));
        selection.toggle_row(2, 0, 2);
        assert_eq!(copy_text(&result, &selection, &columns, true).as_deref(), Some("id\tname\tnote\n1\tAnn\tNULL\n2\t\"Bob\tB\"\tx\n3\tCy\t"));
    }

    #[test]
    fn copies_whole_rows_across_the_shown_columns() {
        let result = result();
        let mut columns = columns();
        assert_eq!(copy_rows_text(&result, &BTreeSet::new(), &columns, false), None);
        assert_eq!(copy_rows_text(&result, &BTreeSet::from([0]), &columns, false).as_deref(), Some("1\tAnn\tNULL"));
        columns.set_hidden(1, true);
        assert_eq!(copy_rows_text(&result, &BTreeSet::from([2, 0, 7]), &columns, true).as_deref(), Some("id\tnote\n1\tNULL\n3\t"));
    }

    #[test]
    fn copies_cells_in_export_formats() {
        let result = result();
        let columns = columns();
        let mut selection = GridSelection::default();
        selection.select(GridPoint::new(0, 0));
        selection.extend(GridPoint::new(1, 1));
        let dialect = SqlDialect::new(DatabaseKind::MySql, false);
        let csv = export_text(&result, &selection, &columns, ExportFormat::Csv, &dialect, None).unwrap();
        assert_eq!(csv, "id,name\n1,Ann\n2,Bob\tB");
        let table = TableReference::new(None, "people");
        let sql = export_text(&result, &selection, &columns, ExportFormat::SqlInsert, &dialect, Some(&table)).unwrap();
        assert!(sql.starts_with("INSERT INTO `people` (`id`, `name`) VALUES"), "{sql}");
        assert!(!sql.ends_with('\n'));
        let placeholder = export_text(&result, &selection, &columns, ExportFormat::SqlInsert, &dialect, None).unwrap();
        assert!(placeholder.contains("`table_name`"));
    }

    #[test]
    fn sums_selected_cells_only_for_two_or_more() {
        let result = result();
        let columns = columns();
        let mut selection = GridSelection::default();
        selection.select(GridPoint::new(0, 0));
        assert_eq!(selection_statistics(&result, &selection, &columns), None);
        selection.extend(GridPoint::new(2, 0));
        let statistics = selection_statistics(&result, &selection, &columns).unwrap();
        assert_eq!(statistics.cell_count, 3);
        assert_eq!(statistics.numeric_count, 3);
        assert_eq!(statistics.sum.map(|sum| sum.to_string()).as_deref(), Some("6"));
    }

    #[test]
    fn shows_values_on_one_line() {
        assert_eq!(cell_text(&CellValue::Null), "NULL");
        assert_eq!(cell_text(&CellValue::Text("a\r\nb\nc".into())), "a↵b↵c");
        let long = "あ".repeat(600);
        let shown = cell_text(&CellValue::Text(long));
        assert_eq!(shown.chars().count(), 501);
        assert!(shown.ends_with('…'));
        assert_eq!(cell_text(&CellValue::Binary(vec![0xAB, 0x01])), "0xAB01");
        assert!(cell_text(&CellValue::Binary(vec![0; 65])).ends_with('…'));
        assert_eq!(cell_kind(&CellValue::Text("DEFAULT".into()), true), CellKind::Default);
        assert_eq!(cell_kind(&CellValue::Text(String::new()), false), CellKind::Empty);
        assert_eq!(cell_kind(&CellValue::Null, false), CellKind::Null);
    }

    #[test]
    fn recognizes_numbers_and_json() {
        assert!(is_numeric_type("BIGINT UNSIGNED"));
        assert!(is_numeric_type("numeric(10,2)"));
        assert!(!is_numeric_type("interval"));
        assert!(!is_numeric_type("point"));
        assert!(!is_numeric_type("varchar"));
        assert!(looks_like_json(&CellValue::Text(" {\"a\": 1} ".into()), "text"));
        assert!(looks_like_json(&CellValue::Text("1".into()), "jsonb"));
        assert!(!looks_like_json(&CellValue::Text("{a".into()), "text"));
        assert!(!looks_like_json(&CellValue::Null, "json"));
    }

    #[test]
    fn edits_in_place_only_short_single_lines() {
        assert_eq!(inline_edit_text(&CellValue::Text("abc".into()), false).as_deref(), Some("abc"));
        assert_eq!(inline_edit_text(&CellValue::Text("DEFAULT".into()), true).as_deref(), Some(""));
        assert_eq!(inline_edit_text(&CellValue::Null, false).as_deref(), Some(""));
        assert_eq!(inline_edit_text(&CellValue::Text("a\nb".into()), false), None);
        assert_eq!(inline_edit_text(&CellValue::Text("x".repeat(501)), false), None);
        assert_eq!(edit_result(&CellValue::Text("a".into()), false, "a"), None);
        assert_eq!(edit_result(&CellValue::Text("a".into()), false, ""), Some(EditedValue::Text(String::new())));
        assert_eq!(edit_result(&CellValue::Null, false, ""), None);
        assert_eq!(edit_result(&CellValue::Text("DEFAULT".into()), true, ""), None);
        assert_eq!(edit_result(&CellValue::Null, false, "b"), Some(EditedValue::Text("b".into())));
    }

    #[test]
    fn maps_keys_to_commands() {
        let none = KeyModifiers::default();
        let shift = KeyModifiers { shift: true, ..KeyModifiers::default() };
        let command = KeyModifiers { command: true, ..KeyModifiers::default() };
        assert_eq!(key_command("down", None, shift), Some(KeyCommand::Move { movement: CursorMove::Down, extend: true }));
        assert_eq!(key_command("up", None, command), Some(KeyCommand::Move { movement: CursorMove::Top, extend: false }));
        assert_eq!(key_command("end", None, none), Some(KeyCommand::Move { movement: CursorMove::RowEnd, extend: false }));
        assert_eq!(key_command("tab", Some("\t"), shift), Some(KeyCommand::Move { movement: CursorMove::Previous, extend: false }));
        assert_eq!(key_command("enter", None, none), Some(KeyCommand::BeginEditing));
        assert_eq!(key_command("a", Some("a"), none), Some(KeyCommand::Type("a".into())));
        assert_eq!(key_command("a", Some("A"), shift), Some(KeyCommand::Type("A".into())));
        assert_eq!(key_command("c", None, command), None);
        assert_eq!(key_command("escape", Some("\u{1b}"), none), None);
        assert_eq!(key_command("backspace", None, none), None);
    }

    #[test]
    fn formats_numbers_and_sizes() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(1234), "1,234");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert!(row_number_width(100_000, 12.) > row_number_width(10, 12.));
    }
}
