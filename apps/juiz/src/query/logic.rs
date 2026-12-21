//! Rules of the SQL side that need no window: result ordering and paging, status texts, tab titles, history
//! entries and search, and where a server error points in the editor.

use std::cmp::Ordering;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use juiz_core::change_set::{ChangeSet, EditedValue};
use juiz_core::{CellValue, DatabaseKind, ErrorKind, SqlDialect, natural_compare};
use juiz_session::StatementResult;
use juiz_sql::SqlStatement;
use juiz_sql::classifier::is_read_only_in;
use juiz_sql::database_change::{DatabaseChange, database_change};
use juiz_sql::secrets::{holds_hidden_password, redacted};
use juiz_store::QueryHistoryEntry;
use gpui_kit::SharedString;

use crate::i18n::{tr, trf};
use crate::workspace::format_count;

/// How a value sorts in a query result.
#[derive(Clone, Debug, PartialEq)]
enum SortKey {
    Null,
    Empty,
    Number(f64),
    Text(String),
}

fn sort_key(value: &CellValue) -> SortKey {
    match value.text() {
        None => SortKey::Null,
        Some(text) if text.is_empty() => SortKey::Empty,
        Some(text) => match text.parse::<f64>() {
            Ok(number) => SortKey::Number(number),
            Err(_) => SortKey::Text(text),
        },
    }
}

fn rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Null => 0,
        SortKey::Empty => 1,
        SortKey::Number(_) => 2,
        SortKey::Text(_) => 3,
    }
}

fn compare_keys(left: &SortKey, right: &SortKey) -> Ordering {
    match (left, right) {
        (SortKey::Number(left), SortKey::Number(right)) => left.total_cmp(right),
        (SortKey::Text(left), SortKey::Text(right)) => natural_compare(left, right),
        _ => rank(left).cmp(&rank(right)),
    }
}

/// The positions of `rows` sorted by `column`, as query results sort on the client: NULL first, then empty text,
/// numbers numerically, and other text in Finder order. Values of different kinds sort by kind so that the order
/// stays total. Rows that compare equal keep their order; descending reverses the order of values, so NULL comes last.
pub fn sorted_order(rows: &[Vec<CellValue>], column: usize, ascending: bool) -> Vec<usize> {
    let keys: Vec<SortKey> = rows.iter().map(|row| row.get(column).map_or(SortKey::Null, sort_key)).collect();
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|left, right| {
        let ordering = compare_keys(&keys[*left], &keys[*right]);
        if ascending { ordering } else { ordering.reverse() }
    });
    order
}

/// The number of pages `total` rows fill, at least one.
pub fn page_count(total: usize, page_size: usize) -> usize {
    total.div_ceil(page_size.max(1)).max(1)
}

/// `index` moved inside the pages that exist.
pub fn clamp_page(index: usize, total: usize, page_size: usize) -> usize {
    index.min(page_count(total, page_size) - 1)
}

/// The positions of the rows on page `index`.
pub fn page_range(total: usize, page_size: usize, index: usize) -> Range<usize> {
    let size = page_size.max(1);
    let start = index.saturating_mul(size).min(total);
    start..start.saturating_add(size).min(total)
}

/// "1–300", the rows of a page counted from one, or `None` for an empty page.
pub fn page_range_text(range: &Range<usize>) -> Option<String> {
    if range.is_empty() {
        return None;
    }
    Some(format!("{}–{}", format_count(range.start as i64 + 1), format_count(range.end as i64)))
}

/// The result shown after a run: the first error, otherwise the last result set, otherwise the last result.
pub fn preferred_result(results: &[StatementResult]) -> Option<u64> {
    results
        .iter()
        .find(|result| result.error.is_some())
        .or_else(|| results.iter().rev().find(|result| result.has_result_set()))
        .or_else(|| results.last())
        .map(|result| result.id)
}

/// A duration as results show it: "34 ms" under a second, "1.2 s" from a second on.
pub fn duration_text(duration: Duration) -> String {
    let milliseconds = duration.as_millis();
    if milliseconds < 1_000 {
        trf("%@ ms", &[&milliseconds]).to_string()
    } else {
        trf("%@ s", &[&format!("{:.1}", duration.as_secs_f64())]).to_string()
    }
}

/// "12.4 s", the time since a run started, with one decimal.
pub fn elapsed_text(elapsed: Duration) -> String {
    trf("%@ s", &[&format!("{:.1}", elapsed.as_secs_f64())]).to_string()
}

/// The label of a result in the result tabs, after its number.
pub fn result_title(result: &StatementResult) -> SharedString {
    if let Some(error) = &result.error {
        return if error.kind == ErrorKind::Cancelled { tr("Stopped") } else { tr("Error") };
    }
    if result.has_result_set() {
        return trf("%@ rows", &[&format_count(result.rows.len() as i64)]);
    }
    if let Some(affected) = result.summary.as_ref().and_then(|summary| summary.affected_rows) {
        return trf("%@ changed", &[&format_count(affected as i64)]);
    }
    result.summary.as_ref().and_then(|summary| summary.command_tag.clone()).map(SharedString::from).unwrap_or_else(|| "OK".into())
}

/// What a statement without a result set did: the rows it changed or the server's command tag.
pub fn summary_text(result: &StatementResult) -> SharedString {
    if let Some(affected) = result.summary.as_ref().and_then(|summary| summary.affected_rows) {
        return trf("Rows affected: %@", &[&format_count(affected as i64)]);
    }
    result.summary.as_ref().and_then(|summary| summary.command_tag.clone()).map(SharedString::from).unwrap_or_else(|| tr("OK"))
}

/// The status line under a result: the shown rows when there are several pages, the row count or what the
/// statement did, and how long it took. `page` is the range of the page when there is more than one.
pub fn footer_text(result: &StatementResult, page: Option<&Range<usize>>) -> String {
    let time = duration_text(result.duration);
    if result.error.is_some() {
        return time;
    }
    if !result.has_result_set() {
        return format!("{} · {time}", summary_text(result));
    }
    let count = format_count(result.rows.len() as i64);
    let range = page.and_then(page_range_text).map(|text| format!("{text} / ")).unwrap_or_default();
    if result.is_truncated {
        format!("{range}{} · {time}", trf("Showing the first %@ rows. The query was stopped on the server.", &[&count]))
    } else {
        format!("{range}{} · {time}", trf("%@ rows", &[&count]))
    }
}

/// A status line split into what it reports and how long it took, at its last " · ".
pub fn split_footer(text: &str) -> (String, Option<String>) {
    match text.rsplit_once(" · ") {
        Some((lead, time)) => (lead.to_string(), Some(time.to_string())),
        None => (text.to_string(), None),
    }
}

/// The first "Query N" title no tab uses, counting from one more than the number of tabs.
pub fn next_tab_title(titles: &[String]) -> String {
    let mut number = titles.len() + 1;
    loop {
        let title = trf("Query %lld", &[&number]).to_string();
        if !titles.contains(&title) {
            return title;
        }
        number += 1;
    }
}

/// The title a restored tab shows. The tab store saves its default tab as the untranslated "Query 1", so a saved
/// "Query N" shows as "Query N" in the current language; any other title stays as it was saved.
pub fn restored_tab_title(saved: &str) -> String {
    saved
        .strip_prefix("Query ")
        .and_then(|digits| digits.parse::<usize>().ok().filter(|number| number.to_string() == digits))
        .map(|number| trf("Query %lld", &[&number]).to_string())
        .unwrap_or_else(|| saved.to_string())
}

/// A tab title typed in Rename, without surrounding blanks; `None` when nothing is left.
pub fn renamed_title(typed: &str) -> Option<String> {
    let trimmed = typed.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// The title of a tab opened from or saved to a file: the file name without its extension.
pub fn file_title(path: &Path) -> String {
    path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// The tab `offset` steps from `current`, wrapping around; `None` with fewer than two tabs.
pub fn adjacent_index(current: usize, count: usize, offset: isize) -> Option<usize> {
    if count < 2 || current >= count {
        return None;
    }
    let count = count as isize;
    Some((current as isize + offset).rem_euclid(count) as usize)
}

/// Which tab is shown after the one at `removed` closes, among `remaining` tabs.
pub fn index_after_close(removed: usize, remaining: usize) -> usize {
    removed.min(remaining.saturating_sub(1))
}

/// Whether closing a tab asks first: its SQL would be lost, or a query runs in it.
pub fn close_needs_confirmation(text: &str, is_saved_to_file: bool, is_running: bool) -> bool {
    !text.trim().is_empty() && (!is_saved_to_file || is_running)
}

/// The statements Run Statement at Cursor executes: those of the selection when text is selected, otherwise
/// the statement at the cursor.
pub fn current_statements(has_selection: bool, selection: Vec<SqlStatement>, at_cursor: Option<SqlStatement>) -> Vec<SqlStatement> {
    if has_selection { selection } else { at_cursor.into_iter().collect() }
}

/// The statements that may write, by their position in the run.
pub fn writing_statements<'a>(statements: &'a [SqlStatement], dialect: &SqlDialect) -> Vec<(usize, &'a SqlStatement)> {
    statements.iter().enumerate().filter(|(_, statement)| !is_read_only_in(&statement.text, dialect)).collect()
}

/// The text a tab opens with: the text saved for it, or the text of its file when the saved text is the file's with
/// its passwords hidden, as tabs are saved.
pub fn opened_text<'a>(saved: &'a str, file: Option<&'a str>, kind: DatabaseKind) -> &'a str {
    match file {
        Some(file) if file != saved && redacted(file, kind) == saved => file,
        _ => saved,
    }
}

/// The position of the first statement that would set a password to `'***'`, the text that saving put in place of
/// the password it gave.
pub fn hidden_password_statement(statements: &[SqlStatement], kind: DatabaseKind) -> Option<usize> {
    statements.iter().position(|statement| holds_hidden_password(&statement.text, kind))
}

/// The statements "Confirm writes" asks about: those that may write, and the `USE` statements that choose where
/// they run.
pub fn confirmed_statements(statements: &[SqlStatement], dialect: &SqlDialect) -> Vec<String> {
    statements
        .iter()
        .filter(|statement| !is_read_only_in(&statement.text, dialect) || database_change(&statement.text, dialect).is_some())
        .map(|statement| statement.text.clone())
        .collect()
}

/// The database the last write in `statements` runs in: the one it creates or drops, else the one a `USE` before it
/// selects, otherwise `selected`. The position of the statement whose database cannot be read when that keeps the
/// answer from being certain.
pub fn written_database(statements: &[SqlStatement], dialect: &SqlDialect, selected: String) -> Result<String, usize> {
    let mut current = Ok(selected.clone());
    let mut written = Ok(selected);
    for (index, statement) in statements.iter().enumerate() {
        let writes = !is_read_only_in(&statement.text, dialect);
        match database_change(&statement.text, dialect) {
            Some(DatabaseChange::Use(name)) => current = Ok(name),
            Some(DatabaseChange::Create(name) | DatabaseChange::Drop(name)) => written = Ok(name),
            Some(DatabaseChange::Unreadable) => {
                current = Err(index);
                if writes {
                    written = Err(index);
                }
            }
            None if writes => written = current.clone(),
            None => {}
        }
    }
    written
}

/// One history entry per statement that produced results: whether all of them succeeded, how long they took
/// together, and the database or schema chosen in the sidebar. Passwords in the SQL are left out.
pub fn history_entries(statements: &[SqlStatement], results: &[StatementResult], namespace: Option<&str>, kind: DatabaseKind) -> Vec<QueryHistoryEntry> {
    statements
        .iter()
        .enumerate()
        .filter_map(|(index, statement)| {
            let outcomes: Vec<&StatementResult> = results.iter().filter(|result| result.statement_index == index).collect();
            if outcomes.is_empty() {
                return None;
            }
            let duration: Duration = outcomes.iter().map(|result| result.duration).sum();
            let mut entry = QueryHistoryEntry::new(redacted(&statement.text, kind), outcomes.iter().all(|result| result.error.is_none()));
            entry.duration_milliseconds = Some(duration.as_millis().min(i64::MAX as u128) as i64);
            entry.namespace = namespace.map(str::to_string);
            Some(entry)
        })
        .collect()
}

/// The history entries whose SQL or database contains `search`, ignoring case; all of them for a blank search.
pub fn filter_history<'a>(entries: &'a [QueryHistoryEntry], search: &str) -> Vec<&'a QueryHistoryEntry> {
    let needle = search.trim().to_lowercase();
    if needle.is_empty() {
        return entries.iter().collect();
    }
    entries
        .iter()
        .filter(|entry| entry.sql.to_lowercase().contains(&needle) || entry.namespace.as_ref().is_some_and(|namespace| namespace.to_lowercase().contains(&needle)))
        .collect()
}

/// What Insert into Editor appends to `current`: a blank line or line break when the editor holds text, then the
/// statement ending with a semicolon. The second value is the length of the separator, where the statement starts.
pub fn history_insertion(current: &str, sql: &str) -> (String, usize) {
    let separator = if current.trim().is_empty() {
        ""
    } else if current.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let terminator = if sql.ends_with(';') { "" } else { ";" };
    (format!("{separator}{sql}{terminator}"), separator.len())
}

/// The notification for a finished run: the title and the connection name with counts, never SQL or values.
/// `None` when a statement was stopped, which needs no notification.
pub fn run_notification(connection_name: &str, statement_count: usize, results: &[StatementResult]) -> Option<(String, Vec<String>)> {
    if results.iter().any(|result| result.error.as_ref().is_some_and(|error| error.kind == ErrorKind::Cancelled)) {
        return None;
    }
    let failed = results.iter().any(|result| result.error.is_some());
    let mut details = vec![connection_name.to_string(), trf("%lld statements", &[&statement_count]).to_string()];
    if !failed && results.iter().any(StatementResult::has_result_set) {
        let rows: usize = results.iter().filter(|result| result.has_result_set()).map(|result| result.rows.len()).sum();
        details.push(trf("%@ rows", &[&format_count(rows as i64)]).to_string());
    }
    let title = if failed { tr("Query stopped with an error") } else { tr("Query finished") };
    Some((title.to_string(), details))
}

/// Where Show in Editor puts the cursor for an error in `statement`: at the position the server reported, counted
/// in characters from one, or over the whole statement when it reported none. Offsets are UTF-8 bytes.
pub fn error_selection(statement: &SqlStatement, position: Option<usize>) -> Range<usize> {
    match position.filter(|position| *position > 0) {
        Some(position) => {
            let offset = statement.text.char_indices().nth(position - 1).map_or(statement.text.len(), |(offset, _)| offset);
            let at = statement.range.start + offset;
            at..at
        }
        None => statement.range.clone(),
    }
}

/// `range` limited to `text` and moved onto character boundaries.
pub fn clamp_to_text(text: &str, range: Range<usize>) -> Range<usize> {
    let floor = |mut offset: usize| {
        offset = offset.min(text.len());
        while !text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    };
    let start = floor(range.start);
    start..floor(range.end).max(start)
}

/// The rows of an edited result after its changes were committed: deleted rows removed, changed values written.
/// `names` gives the table column of each result column.
pub fn apply_committed(rows: &[Vec<CellValue>], changes: &ChangeSet, names: &[String]) -> Vec<Vec<CellValue>> {
    rows.iter()
        .filter_map(|row| {
            let Some(key) = changes.key(row, names) else {
                return Some(row.clone());
            };
            if changes.is_deleted(&key) {
                return None;
            }
            let mut updated = row.clone();
            for (column, name) in names.iter().enumerate() {
                match changes.pending_value(name, &key) {
                    Some(EditedValue::Null) => updated[column] = CellValue::Null,
                    Some(EditedValue::Text(text)) => updated[column] = CellValue::Text(text.clone()),
                    Some(EditedValue::Default) | None => {}
                }
            }
            Some(updated)
        })
        .collect()
}

/// "%@ cells · Sum %@ · Avg %@", the totals of selected cells.
pub fn statistics_text(cell_count: usize, sum: Option<String>, average: Option<String>) -> String {
    let mut parts = vec![trf("%@ cells", &[&format_count(cell_count as i64)]).to_string()];
    if let Some(sum) = sum {
        parts.push(trf("Sum %@", &[&sum]).to_string());
    }
    if let Some(average) = average {
        parts.push(trf("Avg %@", &[&average]).to_string());
    }
    parts.join(" · ")
}

/// A date as the history lists it, "2026-11-18 09:52:07", shifted by `offset_seconds` from UTC.
pub fn date_text(date: SystemTime, offset_seconds: i64) -> String {
    let seconds = match date.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => elapsed.as_secs() as i64,
        Err(error) => -(error.duration().as_secs() as i64),
    } + offset_seconds;
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", time / 3_600, time / 60 % 60, time % 60)
}

/// The calendar date of a day counted from 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The tabs selected together after `clicked` is ⌘-clicked while `shown` is shown: `selection`, or the shown tab
/// alone while it is empty, with `clicked` added or taken out. The shown tab stays selected. Empty when the shown tab
/// is all that is left.
pub fn toggle_tab_selection<T: Copy + PartialEq>(selection: &[T], shown: T, clicked: T) -> Vec<T> {
    let mut selected = if selection.is_empty() { vec![shown] } else { selection.to_vec() };
    if clicked != shown {
        match selected.iter().position(|tab| *tab == clicked) {
            Some(index) => {
                selected.remove(index);
            }
            None => selected.push(clicked),
        }
    }
    if selected.len() < 2 {
        selected.clear();
    }
    selected
}

/// The two tabs to show side by side, the left one first as they stand in the tab bar's `order`, when the context
/// menu opens on `clicked` while it is one of exactly two tabs selected together.
pub fn side_by_side_tabs<T: Copy + PartialEq>(selection: &[T], order: &[T], clicked: T) -> Option<(T, T)> {
    let [first, second] = selection else {
        return None;
    };
    if !selection.contains(&clicked) {
        return None;
    }
    let position = |tab: &T| order.iter().position(|candidate| candidate == tab);
    match (position(first), position(second)) {
        (Some(left), Some(right)) if left < right => Some((*first, *second)),
        (Some(_), Some(_)) => Some((*second, *first)),
        _ => None,
    }
}

/// The row of a list of `count` rows that ↑ (`offset` -1) or ↓ (+1) selects after `current`: without a selection,
/// the first row for ↓ and the last for ↑; never past either end.
pub fn stepped_selection(current: Option<usize>, count: usize, offset: isize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match current {
        None if offset < 0 => last,
        None => 0,
        Some(current) => current.saturating_add_signed(offset).min(last),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use juiz_core::change_set::{ChangeSet, EditedValue};
    use juiz_core::{CellValue, DatabaseError, DatabaseKind, ErrorKind, ResultColumn, SqlDialect, StatementSummary, TableReference};
    use juiz_session::StatementResult;
    use juiz_sql::SqlStatement;
    use juiz_store::QueryHistoryEntry;

    use super::{
        adjacent_index, apply_committed, clamp_page, clamp_to_text, close_needs_confirmation, current_statements, date_text, duration_text,
        error_selection, file_title, filter_history, footer_text, history_entries, history_insertion, index_after_close, next_tab_title, page_count,
        page_range, page_range_text, preferred_result, renamed_title, restored_tab_title, result_title, run_notification, side_by_side_tabs, written_database, confirmed_statements, hidden_password_statement, opened_text,
        sorted_order, split_footer, statistics_text, stepped_selection, summary_text, toggle_tab_selection, writing_statements,
    };

    fn text(value: &str) -> CellValue {
        CellValue::Text(value.into())
    }

    fn statement(text: &str, start: usize) -> SqlStatement {
        SqlStatement { text: text.into(), range: start..start + text.len() }
    }

    fn result(id: u64, index: usize) -> StatementResult {
        StatementResult {
            id,
            statement_index: index,
            statement: statement("SELECT 1", 0),
            columns: Vec::new(),
            rows: Vec::new(),
            summary: None,
            duration: Duration::from_millis(5),
            is_truncated: false,
            error: None,
        }
    }

    fn rows_result(id: u64, index: usize, count: usize) -> StatementResult {
        let mut result = result(id, index);
        result.columns = vec![ResultColumn::new("n", "int")];
        result.rows = (0..count).map(|row| vec![text(&row.to_string())]).collect();
        result
    }

    fn failed(id: u64, index: usize, kind: ErrorKind) -> StatementResult {
        let mut result = result(id, index);
        result.error = Some(DatabaseError::new(kind, "boom"));
        result
    }

    #[test]
    fn orders_null_first_numbers_numerically_and_text_naturally() {
        let rows: Vec<Vec<CellValue>> = ["10", "9", "file10", "file9", "", "-2.5"].iter().map(|value| vec![text(value)]).chain([vec![CellValue::Null]]).collect();
        let ascending: Vec<CellValue> = sorted_order(&rows, 0, true).into_iter().map(|index| rows[index][0].clone()).collect();
        assert_eq!(ascending, vec![CellValue::Null, text(""), text("-2.5"), text("9"), text("10"), text("file9"), text("file10")]);
        let descending: Vec<CellValue> = sorted_order(&rows, 0, false).into_iter().map(|index| rows[index][0].clone()).collect();
        assert_eq!(descending.first(), Some(&text("file10")));
        assert_eq!(descending.last(), Some(&CellValue::Null));
        let equal = vec![vec![text("2.0")], vec![text("2")]];
        assert_eq!(sorted_order(&equal, 0, true), vec![0, 1]);
    }

    #[test]
    fn sorting_keeps_equal_rows_in_order_and_survives_mixed_values() {
        let rows = vec![vec![text("b"), text("1")], vec![text("a"), text("2")], vec![text("b"), text("3")]];
        assert_eq!(sorted_order(&rows, 0, true), vec![1, 0, 2]);
        let mixed: Vec<Vec<CellValue>> = ["5", "1e3", "2x", "nan", "x", "0x10"].iter().cycle().take(600).map(|value| vec![text(value)]).collect();
        assert_eq!(sorted_order(&mixed, 0, true).len(), 600);
        assert_eq!(sorted_order(&[vec![text("a")]], 5, true), vec![0]);
    }

    #[test]
    fn pages_results_on_the_client() {
        assert_eq!(page_count(0, 300), 1);
        assert_eq!(page_count(300, 300), 1);
        assert_eq!(page_count(301, 300), 2);
        assert_eq!(page_range(650, 300, 2), 600..650);
        assert_eq!(page_range(650, 300, 9), 650..650);
        assert_eq!(clamp_page(5, 650, 300), 2);
        assert_eq!(page_range_text(&(0..300)).as_deref(), Some("1–300"));
        assert_eq!(page_range_text(&(1_200..1_250)).as_deref(), Some("1,201–1,250"));
        assert_eq!(page_range_text(&(3..3)), None);
    }

    #[test]
    fn prefers_the_first_error_then_the_last_result_set() {
        assert_eq!(preferred_result(&[rows_result(1, 0, 1), result(2, 1), rows_result(3, 2, 1), result(4, 3)]), Some(3));
        assert_eq!(preferred_result(&[rows_result(1, 0, 1), failed(2, 1, ErrorKind::Server)]), Some(2));
        assert_eq!(preferred_result(&[result(1, 0), result(2, 1)]), Some(2));
        assert_eq!(preferred_result(&[]), None);
    }

    #[test]
    fn describes_results() {
        assert_eq!(result_title(&rows_result(1, 0, 1_234)).to_string(), "1,234 rows");
        assert_eq!(result_title(&failed(1, 0, ErrorKind::Cancelled)).to_string(), "Stopped");
        assert_eq!(result_title(&failed(1, 0, ErrorKind::Server)).to_string(), "Error");
        let mut update = result(1, 0);
        update.summary = Some(StatementSummary { affected_rows: Some(3), command_tag: Some("UPDATE 3".into()) });
        assert_eq!(result_title(&update).to_string(), "3 changed");
        assert_eq!(summary_text(&update).to_string(), "Rows affected: 3");
        let mut create = result(1, 0);
        create.summary = Some(StatementSummary { affected_rows: None, command_tag: Some("CREATE TABLE".into()) });
        assert_eq!(result_title(&create).to_string(), "CREATE TABLE");
        assert_eq!(summary_text(&result(1, 0)).to_string(), "OK");
        assert_eq!(result_title(&result(1, 0)).to_string(), "OK");
    }

    #[test]
    fn footers_show_pages_counts_truncation_and_time() {
        assert_eq!(duration_text(Duration::from_millis(34)), "34 ms");
        assert_eq!(duration_text(Duration::from_millis(1_234)), "1.2 s");
        let rows = rows_result(1, 0, 8);
        assert_eq!(footer_text(&rows, None), "8 rows · 5 ms");
        let mut truncated = rows_result(1, 0, 700);
        truncated.is_truncated = true;
        assert_eq!(footer_text(&truncated, Some(&(300..600))), "301–600 / Showing the first 700 rows. The query was stopped on the server. · 5 ms");
        let mut update = result(1, 0);
        update.summary = Some(StatementSummary { affected_rows: Some(2), command_tag: None });
        assert_eq!(footer_text(&update, None), "Rows affected: 2 · 5 ms");
        assert_eq!(footer_text(&failed(1, 0, ErrorKind::Server), None), "5 ms");
    }

    #[test]
    fn names_tabs_and_steps_through_them() {
        assert_eq!(next_tab_title(&[]), "Query 1");
        assert_eq!(next_tab_title(&["Query 1".into()]), "Query 2");
        assert_eq!(next_tab_title(&["Query 2".into(), "orders".into()]), "Query 3");
        assert_eq!(next_tab_title(&["Query 2".into(), "Query 3".into()]), "Query 4");
        assert_eq!(restored_tab_title("Query 3"), "Query 3");
        assert_eq!(restored_tab_title("orders"), "orders");
        assert_eq!(restored_tab_title("Query 03"), "Query 03");
        assert_eq!(restored_tab_title("Query three"), "Query three");
        assert_eq!(renamed_title("  Monthly  "), Some("Monthly".into()));
        assert_eq!(renamed_title("   "), None);
        assert_eq!(file_title(Path::new("/tmp/sales report.sql")), "sales report");
        assert_eq!(adjacent_index(0, 3, -1), Some(2));
        assert_eq!(adjacent_index(2, 3, 1), Some(0));
        assert_eq!(adjacent_index(0, 1, 1), None);
        assert_eq!(index_after_close(2, 2), 1);
        assert_eq!(index_after_close(0, 3), 0);
    }

    #[test]
    fn asks_before_closing_tabs_that_would_lose_sql() {
        assert!(!close_needs_confirmation("  \n", false, true));
        assert!(close_needs_confirmation("SELECT 1", false, false));
        assert!(!close_needs_confirmation("SELECT 1", true, false));
        assert!(close_needs_confirmation("SELECT 1", true, true));
    }

    #[test]
    fn runs_the_selection_or_the_statement_at_the_cursor() {
        let selected = vec![statement("SELECT 1", 0), statement("SELECT 2", 10)];
        assert_eq!(current_statements(true, selected.clone(), Some(statement("SELECT 3", 20))), selected);
        assert_eq!(current_statements(false, selected, Some(statement("SELECT 3", 20))), vec![statement("SELECT 3", 20)]);
        assert!(current_statements(false, Vec::new(), None).is_empty());
        let script = vec![statement("SELECT 1", 0), statement("DELETE FROM t", 10)];
        let writes = writing_statements(&script, &SqlDialect::new(DatabaseKind::MySql, true));
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].0, 1);
    }

    #[test]
    fn records_one_history_entry_per_statement_that_ran() {
        let statements = vec![statement("SELECT 1", 0), statement("CALL two()", 10), statement("SELECT 3", 22)];
        let mut first = rows_result(1, 0, 1);
        first.duration = Duration::from_millis(12);
        let entries = history_entries(&statements, &[first, rows_result(2, 1, 1), failed(3, 1, ErrorKind::Server)], Some("shop"), DatabaseKind::MySql);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].sql, "SELECT 1");
        assert!(entries[0].succeeded);
        assert_eq!(entries[0].duration_milliseconds, Some(12));
        assert_eq!(entries[0].namespace.as_deref(), Some("shop"));
        assert!(!entries[1].succeeded);
        assert_eq!(entries[1].duration_milliseconds, Some(10));
    }

    #[test]
    fn history_leaves_passwords_out() {
        let statements = vec![statement("CREATE USER u IDENTIFIED BY 'dummy'", 0)];
        let entries = history_entries(&statements, &[rows_result(1, 0, 1)], None, DatabaseKind::MySql);
        assert_eq!(entries[0].sql, "CREATE USER u IDENTIFIED BY '***'");
    }

    #[test]
    fn writes_are_confirmed_for_the_database_they_run_in() {
        let database = |sql: &[&str]| {
            let statements: Vec<SqlStatement> = sql.iter().map(|sql| statement(sql, 0)).collect();
            written_database(&statements, &SqlDialect::new(DatabaseKind::MySql, true), "shop".into())
        };
        let insert = "INSERT INTO t VALUES (1)";
        assert_eq!(database(&[insert]), Ok("shop".into()));
        assert_eq!(database(&["USE `my``db`", insert]), Ok("my`db".into()));
        assert_eq!(database(&["-- use other\nuse\nlive;", insert, "USE later"]), Ok("live".into()));
        assert_eq!(database(&["SELECT 1", "USE later"]), Ok("shop".into()));
        assert_eq!(database(&["USE/**/prod", insert]), Ok("prod".into()));
        assert_eq!(database(&["USE prod -- USE staging\n", insert]), Ok("prod".into()));
        assert_eq!(database(&["USE prod /* USE staging */", insert]), Ok("prod".into()));
        assert_eq!(database(&["USE warehouse -- note", insert]), Ok("warehouse".into()));
        assert_eq!(database(&["DROP DATABASE other"]), Ok("other".into()));
        assert_eq!(database(&["SELECT 1", "USE \"prod\"", insert]), Err(1));
        assert_eq!(database(&["USE \"prod\""]), Ok("shop".into()));
        let statements = vec![statement(insert, 0)];
        assert_eq!(written_database(&statements, &SqlDialect::new(DatabaseKind::PostgreSql, false), "app".into()), Ok("app".into()));
    }

    #[test]
    fn opens_a_file_tab_with_its_file_when_only_passwords_were_left_out() {
        let file = "ALTER USER app IDENTIFIED BY 'dummy-secret';\nSELECT 1;";
        let saved = "ALTER USER app IDENTIFIED BY '***';\nSELECT 1;";
        assert_eq!(opened_text(saved, Some(file), DatabaseKind::MySql), file);
        assert_eq!(opened_text("SELECT 2;", Some(file), DatabaseKind::MySql), "SELECT 2;");
        assert_eq!(opened_text(saved, None, DatabaseKind::MySql), saved);
        assert_eq!(opened_text(file, Some(file), DatabaseKind::MySql), file);
    }

    #[test]
    fn finds_statements_that_would_set_the_hidden_password() {
        let statements: Vec<SqlStatement> = ["SELECT '***'", "ALTER USER app IDENTIFIED BY '***'"].iter().map(|sql| statement(sql, 0)).collect();
        assert_eq!(hidden_password_statement(&statements, DatabaseKind::MySql), Some(1));
        assert_eq!(hidden_password_statement(&statements[..1], DatabaseKind::MySql), None);
    }

    #[test]
    fn confirms_writes_with_the_use_statements_around_them() {
        let statements: Vec<SqlStatement> = ["SELECT 1", "USE live", "DELETE FROM t"].iter().map(|sql| statement(sql, 0)).collect();
        assert_eq!(confirmed_statements(&statements, &SqlDialect::new(DatabaseKind::MySql, true)), vec!["USE live", "DELETE FROM t"]);
    }

    #[test]
    fn searches_history_in_sql_and_namespace() {
        let mut orders = QueryHistoryEntry::new("SELECT * FROM Orders", true);
        orders.namespace = Some("shop".into());
        let users = QueryHistoryEntry::new("SELECT * FROM users", true);
        let entries = vec![orders, users];
        assert_eq!(filter_history(&entries, "").len(), 2);
        assert_eq!(filter_history(&entries, " orders ").len(), 1);
        assert_eq!(filter_history(&entries, "SHOP").len(), 1);
        assert!(filter_history(&entries, "payments").is_empty());
    }

    #[test]
    fn inserts_history_after_the_text_with_a_semicolon() {
        assert_eq!(history_insertion("", "SELECT 1"), ("SELECT 1;".into(), 0));
        assert_eq!(history_insertion("SELECT 0;", "SELECT 1;"), ("\n\nSELECT 1;".into(), 2));
        assert_eq!(history_insertion("SELECT 0;\n", "SELECT 1"), ("\nSELECT 1;".into(), 1));
    }

    #[test]
    fn notifications_carry_counts_but_never_sql() {
        let (title, details) = run_notification("shop", 2, &[rows_result(1, 0, 3), rows_result(2, 1, 1_000)]).unwrap();
        assert_eq!(title, "Query finished");
        assert_eq!(details, vec!["shop".to_string(), "2 statements".into(), "1,003 rows".into()]);
        let (title, details) = run_notification("shop", 1, &[failed(1, 0, ErrorKind::Server)]).unwrap();
        assert_eq!(title, "Query stopped with an error");
        assert_eq!(details.len(), 2);
        assert!(run_notification("shop", 1, &[failed(1, 0, ErrorKind::Cancelled)]).is_none());
        assert!(details.iter().all(|detail| !detail.contains("SELECT")));
    }

    #[test]
    fn errors_point_at_their_character_in_the_editor() {
        let failing = statement("SELECT é FROM", 10);
        assert_eq!(error_selection(&failing, Some(8)), 17..17);
        assert_eq!(error_selection(&failing, Some(9)), 19..19);
        assert_eq!(error_selection(&failing, Some(99)), 24..24);
        assert_eq!(error_selection(&failing, None), 10..24);
        assert_eq!(error_selection(&failing, Some(0)), 10..24);
        assert_eq!(clamp_to_text("aé", 2..9), 1..3);
        assert_eq!(clamp_to_text("abc", 5..1), 3..3);
    }

    #[test]
    fn committed_changes_update_the_shown_rows() {
        let names = vec!["id".to_string(), "name".to_string()];
        let mut changes = ChangeSet::new(TableReference::new(Some("app".into()), "people"), vec!["id".into()], names.clone());
        let rows = vec![vec![text("1"), text("Ann")], vec![text("2"), text("Bob")], vec![text("3"), text("Cy")]];
        let first = changes.key(&rows[0], &names).unwrap();
        let second = changes.key(&rows[1], &names).unwrap();
        changes.set_value(EditedValue::Text("Anna".into()), "name", &first, &text("Ann"));
        changes.delete_row(&second);
        let third = changes.key(&rows[2], &names).unwrap();
        changes.set_value(EditedValue::Null, "name", &third, &text("Cy"));
        assert_eq!(apply_committed(&rows, &changes, &names), vec![vec![text("1"), text("Anna")], vec![text("3"), CellValue::Null]]);
    }

    #[test]
    fn formats_statistics_and_dates() {
        assert_eq!(statistics_text(1_200, Some("10".into()), None), "1,200 cells · Sum 10");
        assert_eq!(statistics_text(2, Some("3".into()), Some("1.5".into())), "2 cells · Sum 3 · Avg 1.5");
        let date = UNIX_EPOCH + Duration::from_secs(1_795_000_000);
        assert_eq!(date_text(date, 0), "2026-11-18 11:06:40");
        assert_eq!(date_text(date, 9 * 3_600), "2026-11-18 20:06:40");
        assert_eq!(date_text(UNIX_EPOCH, -3_600), "1969-12-31 23:00:00");
    }

    #[test]
    fn status_lines_split_at_the_last_separator() {
        assert_eq!(split_footer("1–300 / 8 rows · 34 ms"), ("1–300 / 8 rows".to_string(), Some("34 ms".to_string())));
        assert_eq!(split_footer("a · b · 2 s"), ("a · b".to_string(), Some("2 s".to_string())));
        assert_eq!(split_footer("12 ms"), ("12 ms".to_string(), None));
    }

    #[test]
    fn command_clicks_select_tabs_together_with_the_shown_one() {
        assert_eq!(toggle_tab_selection(&[], 1, 3), vec![1, 3]);
        assert_eq!(toggle_tab_selection(&[1, 3], 1, 2), vec![1, 3, 2]);
        assert_eq!(toggle_tab_selection(&[1, 3, 2], 1, 3), vec![1, 2]);
        assert_eq!(toggle_tab_selection(&[1, 3], 1, 3), Vec::<i32>::new());
        assert_eq!(toggle_tab_selection(&[1, 3], 1, 1), vec![1, 3]);
        assert_eq!(toggle_tab_selection(&[], 1, 1), Vec::<i32>::new());
    }

    #[test]
    fn two_selected_tabs_go_side_by_side_in_tab_bar_order() {
        let order = [7, 4, 9];
        assert_eq!(side_by_side_tabs(&[9, 4], &order, 9), Some((4, 9)));
        assert_eq!(side_by_side_tabs(&[4, 9], &order, 4), Some((4, 9)));
        assert_eq!(side_by_side_tabs(&[4, 9], &order, 7), None);
        assert_eq!(side_by_side_tabs(&[7, 4, 9], &order, 7), None);
        assert_eq!(side_by_side_tabs(&[], &order, 7), None);
        assert_eq!(side_by_side_tabs(&[4, 5], &order, 4), None);
    }

    #[test]
    fn arrow_keys_step_through_the_list_and_stop_at_its_ends() {
        assert_eq!(stepped_selection(None, 3, 1), Some(0));
        assert_eq!(stepped_selection(None, 3, -1), Some(2));
        assert_eq!(stepped_selection(Some(0), 3, 1), Some(1));
        assert_eq!(stepped_selection(Some(2), 3, 1), Some(2));
        assert_eq!(stepped_selection(Some(0), 3, -1), Some(0));
        assert_eq!(stepped_selection(Some(5), 3, -1), Some(2));
        assert_eq!(stepped_selection(None, 0, 1), None);
    }
}
