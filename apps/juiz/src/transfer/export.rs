use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use juiz_core::exporter::{ExportFormat, ExportOptions, ResultExporter};
use juiz_core::{CellValue, DatabaseError, QueryEvent, ResultColumn, RowFilter, SchemaObject, SqlDialect, TablePageRequest, TableReference};
use juiz_db::Connection;
use juiz_session::dump::PendingFile;
use gpui_kit::component::input::InputState;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::sync::mpsc;

use super::{
    Phase, Sheet, StopSignal, TransferError, begin_transfer, button_row, default_directory, end_transfer, grouped_row, grouped_section, grouped_switch, grouped_text,
    grouped_value_row, note, options_opacity, present, remember_directory, sheet_choice, sheet_content, sheet_title, status_view, stepper, tick_while_running,
};
use crate::connections::appearance::{default_button, push_button, sheet_field};
use crate::i18n::{tr, trf};
use crate::runtime;
use crate::theme::palette;
use crate::workspace::{Workspace, format_count};

/// Rows written between progress updates and checks for Cancel, for rows already loaded.
const BATCH_ROWS: usize = 2_000;
const FORMATS: [ExportFormat; 5] = [ExportFormat::Csv, ExportFormat::Tsv, ExportFormat::Json, ExportFormat::SqlInsert, ExportFormat::Markdown];
const NULL_TEXTS: [&str; 3] = ["", "NULL", "\\N"];
const ROWS_PER_INSERT_STEP: usize = 50;
const MOST_ROWS_PER_INSERT: usize = 1_000;

/// What an export reads.
pub enum ExportSource {
    /// Every row of a table or view, streamed from the server. When it is the workspace's open table, the
    /// applied filter and sort apply, and the current page is offered as a smaller alternative.
    Table(SchemaObject),
    /// Rows already loaded, written in their current order. `table` is where they came from, the default
    /// target of INSERT statements.
    Rows { columns: Vec<ResultColumn>, rows: Vec<Vec<CellValue>>, table: Option<TableReference> },
}

/// Opens the export sheet for `source` over `window`.
pub fn show_export(workspace: Entity<Workspace>, source: ExportSource, window: &mut Window, cx: &mut App) {
    let source = SheetSource::new(&workspace, source, cx);
    let is_production = workspace.read(cx).profile().is_production;
    let sheet = cx.new(|cx| ExportSheet::new(workspace, source, window, cx));
    present(sheet, 520., is_production, window, cx);
}

/// The source with what the sheet needs to offer it: the query and row count for a table, the rows otherwise.
enum SheetSource {
    Table { object: SchemaObject, request: TablePageRequest, page: Option<(Vec<ResultColumn>, Arc<Vec<Vec<CellValue>>>)> },
    Rows { columns: Vec<ResultColumn>, rows: Arc<Vec<Vec<CellValue>>>, table: Option<TableReference> },
}

impl SheetSource {
    fn new(workspace: &Entity<Workspace>, source: ExportSource, cx: &App) -> Self {
        match source {
            ExportSource::Table(object) => {
                let workspace = workspace.read(cx);
                let is_open = workspace.opened_object() == Some(&object);
                let mut request = TablePageRequest::new(object.table_reference());
                if is_open {
                    request.filter = workspace.applied_filter().clone();
                    request.sort = workspace.sort().cloned();
                    request.fallback_order = workspace.columns().iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect();
                }
                let page = (is_open && !workspace.page().columns.is_empty()).then(|| (workspace.page().columns.clone(), Arc::new(workspace.page().rows.clone())));
                SheetSource::Table { object, request, page }
            }
            ExportSource::Rows { columns, rows, table } => SheetSource::Rows { columns, rows: Arc::new(rows), table },
        }
    }

    /// The name the sheet's title and the suggested file name use.
    fn name(&self) -> String {
        match self {
            SheetSource::Table { object, .. } => object.name.clone(),
            SheetSource::Rows { table: Some(table), .. } => table.name.clone(),
            SheetSource::Rows { table: None, .. } => "query-result".to_string(),
        }
    }

    fn table(&self) -> Option<TableReference> {
        match self {
            SheetSource::Table { object, .. } => Some(object.table_reference()),
            SheetSource::Rows { table, .. } => table.clone(),
        }
    }
}

/// The table INSERT statements write to: the source table when its name is kept, otherwise the typed name.
fn insert_table(typed: &str, source: Option<&TableReference>) -> TableReference {
    let name = typed.trim();
    match source {
        Some(table) if table.name == name => table.clone(),
        _ => TableReference::new(None, if name.is_empty() { "exported_rows" } else { name }),
    }
}

/// Rows handed to the writer off the UI thread.
enum ExportRows {
    Loaded { columns: Vec<ResultColumn>, rows: Arc<Vec<Vec<CellValue>>> },
    /// `filter` is the one in `sql`, checked before it runs.
    Streamed { connection: Connection, sql: String, filter: RowFilter },
}

async fn write_text<W: AsyncWrite + Unpin>(writer: &mut W, text: &str) -> Result<(), TransferError> {
    if !text.is_empty() {
        writer.write_all(text.as_bytes()).await?;
    }
    Ok(())
}

/// Writes rows already loaded, a batch at a time, and returns how many were written.
async fn write_loaded<W: AsyncWrite + Unpin>(writer: &mut W, mut exporter: ResultExporter, rows: &[Vec<CellValue>], written: &AtomicUsize, stop: &StopSignal) -> Result<usize, TransferError> {
    write_text(writer, &exporter.begin()).await?;
    for batch in rows.chunks(BATCH_ROWS) {
        if stop.is_stopped() {
            return Err(TransferError::Stopped);
        }
        let text = exporter.write(batch);
        write_text(writer, &text).await?;
        written.store(exporter.row_count(), Ordering::Relaxed);
        tokio::task::yield_now().await;
    }
    let text = exporter.finish();
    write_text(writer, &text).await?;
    Ok(exporter.row_count())
}

/// Writes the rows of a streamed result as they arrive, without holding them all, and returns how many
/// were written. A statement without a result set writes nothing.
async fn write_streamed<W: AsyncWrite + Unpin>(
    writer: &mut W,
    mut events: mpsc::Receiver<Result<QueryEvent, DatabaseError>>,
    options: &ExportOptions,
    dialect: SqlDialect,
    written: &AtomicUsize,
    stop: &StopSignal,
) -> Result<usize, TransferError> {
    let mut exporter: Option<ResultExporter> = None;
    loop {
        let event = tokio::select! {
            biased;
            _ = stop.stopped() => return Err(TransferError::Stopped),
            event = events.recv() => event,
        };
        let Some(event) = event else {
            break;
        };
        match event? {
            QueryEvent::Columns(columns) => {
                if exporter.is_none() {
                    let started = ResultExporter::new(columns, options.clone(), dialect);
                    write_text(writer, &started.begin()).await?;
                    exporter = Some(started);
                }
            }
            QueryEvent::Rows(rows) => {
                if let Some(exporter) = exporter.as_mut() {
                    let text = exporter.write(&rows);
                    write_text(writer, &text).await?;
                    written.store(exporter.row_count(), Ordering::Relaxed);
                }
            }
            QueryEvent::Completed(_) => {}
        }
    }
    let Some(mut exporter) = exporter else {
        return Ok(0);
    };
    let text = exporter.finish();
    write_text(writer, &text).await?;
    Ok(exporter.row_count())
}

/// Writes `rows` to `path`, readable only by the user, and returns how many were written. A failed or stopped export
/// leaves no file, and one already at `path` as it was. Stopping a streamed export also stops the query on the server.
async fn export_to_file(path: PathBuf, rows: ExportRows, options: ExportOptions, dialect: SqlDialect, written: Arc<AtomicUsize>, stop: StopSignal) -> Result<usize, TransferError> {
    let file = PendingFile::create(&path)?;
    let mut writer = BufWriter::new(tokio::fs::File::from_std(file.writer()?));
    let count = match rows {
        ExportRows::Loaded { columns, rows } => write_loaded(&mut writer, ResultExporter::new(columns, options, dialect), &rows, &written, &stop).await?,
        ExportRows::Streamed { connection, sql, filter } => {
            connection.check_filtered_sql(&sql, &filter).await?;
            let events = connection.stream(&sql, None);
            let outcome = write_streamed(&mut writer, events, &options, dialect, &written, &stop).await;
            if outcome == Err(TransferError::Stopped) {
                let _ = connection.cancel_current_query().await;
            }
            outcome?
        }
    };
    writer.flush().await?;
    drop(writer);
    tokio::task::spawn_blocking(move || file.commit()).await.unwrap_or_else(|error| Err(error.into()))?;
    Ok(count)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    AllRows,
    Page,
}

/// The export sheet: format and options, then progress while the file is written.
struct ExportSheet {
    workspace: Entity<Workspace>,
    source: SheetSource,
    scope: Scope,
    options: ExportOptions,
    table_name: Entity<InputState>,
    phase: Phase,
    written: Arc<AtomicUsize>,
    stop: Option<StopSignal>,
    _ticker: Option<Task<()>>,
}

impl Drop for ExportSheet {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.stop();
        }
    }
}

impl ExportSheet {
    fn new(workspace: Entity<Workspace>, source: SheetSource, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = source.name();
        let table_name = cx.new(|cx| InputState::new(window, cx).default_value(name));
        Self {
            workspace,
            source,
            scope: Scope::AllRows,
            options: ExportOptions::new(ExportFormat::Csv),
            table_name,
            phase: Phase::Setup,
            written: Arc::new(AtomicUsize::new(0)),
            stop: None,
            _ticker: None,
        }
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        let suggested = format!("{}.{}", super::plain_file_name(&self.source.name()), self.options.format.file_extension());
        let answer = cx.prompt_for_new_path(&default_directory(cx), Some(&suggested));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    remember_directory(&path, cx);
                    this.start(path, cx)
                });
            }
        })
        .detach();
    }

    fn start(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        let workspace = self.workspace.read(cx);
        let dialect = workspace.dialect();
        let connection = workspace.connection().clone();
        let mut options = self.options.clone();
        if options.format == ExportFormat::SqlInsert {
            options.insert_table = insert_table(&self.table_name.read(cx).value(), self.source.table().as_ref());
        }
        let rows = match (&self.source, self.scope) {
            (SheetSource::Table { page: Some((columns, rows)), .. }, Scope::Page) => ExportRows::Loaded { columns: columns.clone(), rows: rows.clone() },
            (SheetSource::Table { request, .. }, _) => ExportRows::Streamed { connection, sql: dialect.select_all(request), filter: request.filter.clone() },
            (SheetSource::Rows { columns, rows, .. }, _) => ExportRows::Loaded { columns: columns.clone(), rows: rows.clone() },
        };
        let stop = StopSignal::default();
        let written = Arc::new(AtomicUsize::new(0));
        self.stop = Some(stop.clone());
        self.written = written.clone();
        self.phase = Phase::Running(tr("Starting…"));
        self._ticker = Some(tick_while_running(cx, |this| this.phase.is_running()));
        cx.notify();
        let workspace = self.workspace.downgrade();
        cx.spawn(async move |this, cx| {
            let started_at = begin_transfer(&workspace, cx);
            let outcome = runtime::spawn(export_to_file(path.clone(), rows, options, dialect, written, stop)).await.unwrap_or_else(|| Err(TransferError::unexpected()));
            let report = match &outcome {
                Ok(count) => Some((tr("Export finished"), vec![trf("%@ rows", &[&format_count(*count as i64)]).to_string()])),
                Err(TransferError::Stopped) => None,
                Err(TransferError::Failed(_)) => Some((tr("Export failed"), Vec::new())),
            };
            end_transfer(&workspace, started_at, report, cx);
            let _ = this.update(cx, |this, cx| {
                this.phase = match outcome {
                    Ok(count) => Phase::Finished(trf("Exported %@ rows.", &[&format_count(count as i64)]), Some(path)),
                    Err(error) => Phase::Failed(error.message()),
                };
                this.stop = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(stop) = &self.stop {
            stop.stop();
        }
        cx.notify();
    }

    /// The options in the order the sheet lists them: the rows, the format, then the format's own options.
    fn form_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let setup = self.phase.is_setup();
        let mut rows = vec![self.rows_row(cx)];
        let formats = FORMATS.iter().map(|format| (*format, tr(format.title()))).collect();
        rows.push(grouped_row(
            tr("Format"),
            sheet_choice("export-format", self.options.format, formats, !setup, |this: &mut Self, format, _| this.options.format = format, cx),
        ));
        match self.options.format {
            ExportFormat::Csv | ExportFormat::Tsv => {
                rows.push(grouped_row(
                    tr("Column names on the first line"),
                    grouped_switch("export-header", self.options.include_header, !setup, cx.listener(|this, checked: &bool, _, cx| {
                        this.options.include_header = *checked;
                        cx.notify();
                    }), cx),
                ));
                let null_choices = NULL_TEXTS.iter().map(|text| (*text, if text.is_empty() { tr("Empty field") } else { SharedString::from(*text) })).collect();
                let null_text = NULL_TEXTS.iter().copied().find(|text| *text == self.options.null_text).unwrap_or("");
                rows.push(grouped_row(
                    tr("NULL as"),
                    sheet_choice("export-null", null_text, null_choices, !setup, |this: &mut Self, text: &'static str, _| this.options.null_text = text.to_string(), cx),
                ));
                rows.push(grouped_row(
                    tr("Keep formulas as text (adds ' in front)"),
                    grouped_switch("export-formulas", self.options.escape_formulas, !setup, cx.listener(|this, checked: &bool, _, cx| {
                        this.options.escape_formulas = *checked;
                        cx.notify();
                    }), cx),
                ));
                if self.options.format == ExportFormat::Csv {
                    rows.push(grouped_row(
                        tr("For Excel (UTF-8 with byte order mark)"),
                        grouped_switch("export-bom", self.options.byte_order_mark, !setup, cx.listener(|this, checked: &bool, _, cx| {
                            this.options.byte_order_mark = *checked;
                            this.options.escape_formulas = *checked;
                            cx.notify();
                        }), cx),
                    ));
                }
            }
            ExportFormat::Json => rows.push(grouped_text(note(tr("An array of objects. Numbers, booleans and JSON columns keep their types; binary values are Base64."), cx))),
            ExportFormat::SqlInsert => {
                let count = self.options.rows_per_insert;
                rows.push(grouped_row(tr("Table name"), div().w(px(220.)).child(sheet_field(&self.table_name, cx).disabled(!setup))));
                let view = cx.weak_entity();
                rows.push(grouped_row(
                    trf("Rows per INSERT: %lld", &[&count]),
                    stepper(
                        "export-rows-per-insert",
                        setup && count > 1,
                        setup && count < MOST_ROWS_PER_INSERT,
                        move |up, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                let current = this.options.rows_per_insert;
                                this.options.rows_per_insert = if up { (current + ROWS_PER_INSERT_STEP).min(MOST_ROWS_PER_INSERT) } else { current.saturating_sub(ROWS_PER_INSERT_STEP).max(1) };
                                cx.notify();
                            });
                        },
                        cx,
                    ),
                ));
            }
            ExportFormat::Markdown => rows.push(grouped_text(note(tr("A table with the column names as its header. Line breaks become <br>."), cx))),
        }
        rows
    }

    /// Which rows: all that match the filter or only this page for a table, the rows shown otherwise.
    fn rows_row(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.source {
            SheetSource::Table { page, .. } => {
                let mut scopes = vec![(Scope::AllRows, tr("All rows matching the filter"))];
                if let Some((_, rows)) = page {
                    scopes.push((Scope::Page, trf("Only this page (%@ rows)", &[&format_count(rows.len() as i64)])));
                }
                grouped_row(tr("Rows"), sheet_choice("export-scope", self.scope, scopes, !self.phase.is_setup(), |this: &mut Self, scope, _| this.scope = scope, cx))
            }
            SheetSource::Rows { rows, .. } => grouped_value_row(
                tr("Rows"),
                div().text_color(palette(cx).secondary).child(trf("The %@ rows shown, in their current order", &[&format_count(rows.len() as i64)])),
            ),
        }
    }
}

impl Sheet for ExportSheet {
    fn confirm(&mut self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.phase {
            Phase::Setup => {
                self.choose_file(cx);
                false
            }
            Phase::Running(_) => false,
            Phase::Finished(..) | Phase::Failed(_) => true,
        }
    }

    fn dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.phase.is_running() {
            self.stop(cx);
            return false;
        }
        true
    }
}

impl Render for ExportSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let written = self.written.load(Ordering::Relaxed);
        let running_detail = (self.phase.is_running() && written > 0).then(|| trf("%@ rows written", &[&format_count(written as i64)]));
        let rows = self.form_rows(cx);
        let setup = self.phase.is_setup();
        sheet_content(12.)
            .child(sheet_title(trf("Export %@", &[&self.source.name()])))
            .child(grouped_section(rows, cx).opacity(options_opacity(&self.phase)))
            .when(setup, |content| {
                content.child(
                    button_row()
                        .child(div().flex_1())
                        .child(push_button("export-cancel").label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(default_button("export-start").label(tr("EXPORT")).on_click(cx.listener(|this, _, _, cx| this.choose_file(cx)))),
                )
            })
            .children(status_view(&self.phase, running_detail, Self::stop, cx))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use juiz_core::exporter::{ExportFormat, ExportOptions};
    use juiz_core::{CellValue, DatabaseError, DatabaseKind, ErrorKind, QueryEvent, ResultColumn, RowFilter, SqlDialect, StatementSummary, TablePageRequest, TableReference};
    use tokio::sync::mpsc;

    use super::{ExportRows, export_to_file, insert_table};
    use crate::transfer::{StopSignal, TransferError};

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("juiz-transfer-{}-{name}", uuid::Uuid::new_v4()))
    }

    fn mysql() -> SqlDialect {
        SqlDialect::new(DatabaseKind::MySql, true)
    }

    fn text(value: &str) -> CellValue {
        CellValue::Text(value.into())
    }

    #[test]
    fn keeps_the_source_table_only_when_its_name_is_kept() {
        let source = TableReference::new(Some("app".into()), "people");
        assert_eq!(insert_table(" people ", Some(&source)), source);
        assert_eq!(insert_table("archive", Some(&source)), TableReference::new(None, "archive"));
        assert_eq!(insert_table("  ", None), TableReference::new(None, "exported_rows"));
    }

    #[tokio::test]
    async fn writes_loaded_rows_to_a_private_file() {
        let path = temp_path("rows.csv");
        let columns = vec![ResultColumn::new("id", "INT"), ResultColumn::new("name", "VARCHAR")];
        let rows = Arc::new((0..2_500).map(|index| vec![text(&index.to_string()), if index == 1 { CellValue::Null } else { text("a,b") }]).collect::<Vec<_>>());
        let written = Arc::new(AtomicUsize::new(0));
        let mut options = ExportOptions::new(ExportFormat::Csv);
        options.null_text = "NULL".into();

        let count = export_to_file(path.clone(), ExportRows::Loaded { columns, rows }, options, mysql(), written.clone(), StopSignal::default()).await.unwrap();

        assert_eq!(count, 2_500);
        assert_eq!(written.load(Ordering::Relaxed), 2_500);
        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(contents.starts_with("id,name\n0,\"a,b\"\n1,NULL\n2,\"a,b\"\n"), "{contents:.40}");
        assert_eq!(contents.lines().count(), 2_501);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn replaces_an_existing_file_and_makes_it_private() {
        let path = temp_path("existing.json");
        std::fs::write(&path, "old contents that are longer than the new ones").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let rows = ExportRows::Loaded { columns: vec![ResultColumn::new("n", "INT")], rows: Arc::new(vec![vec![text("1")]]) };

        export_to_file(path.clone(), rows, ExportOptions::new(ExportFormat::Json), mysql(), Arc::new(AtomicUsize::new(0)), StopSignal::default()).await.unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[\n  {\"n\": 1}\n]\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn a_stopped_export_leaves_no_file() {
        let path = temp_path("stopped.csv");
        let stop = StopSignal::default();
        stop.stop();
        let rows = ExportRows::Loaded { columns: vec![ResultColumn::new("n", "INT")], rows: Arc::new(vec![vec![text("1")]]) };

        let outcome = export_to_file(path.clone(), rows, ExportOptions::new(ExportFormat::Csv), mysql(), Arc::new(AtomicUsize::new(0)), stop).await;

        assert_eq!(outcome, Err(TransferError::Stopped));
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn a_stopped_export_keeps_the_file_that_was_there() {
        let folder = std::env::temp_dir().join(format!("juiz-transfer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("rows.csv");
        std::fs::write(&path, "yesterday").unwrap();
        let stop = StopSignal::default();
        stop.stop();
        let rows = ExportRows::Loaded { columns: vec![ResultColumn::new("n", "INT")], rows: Arc::new(vec![vec![text("1")]]) };

        let outcome = export_to_file(path.clone(), rows, ExportOptions::new(ExportFormat::Csv), mysql(), Arc::new(AtomicUsize::new(0)), stop).await;

        assert_eq!(outcome, Err(TransferError::Stopped));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "yesterday");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn writes_streamed_batches_as_they_arrive() {
        let (sender, receiver) = mpsc::channel(8);
        sender.send(Ok(QueryEvent::Columns(vec![ResultColumn::new("id", "INT"), ResultColumn::new("name", "TEXT")]))).await.unwrap();
        sender.send(Ok(QueryEvent::Rows(vec![vec![text("1"), text("Ann")]]))).await.unwrap();
        sender.send(Ok(QueryEvent::Rows(vec![vec![text("2"), CellValue::Null], vec![text("3"), text("Bo|b")]]))).await.unwrap();
        sender.send(Ok(QueryEvent::Completed(StatementSummary::default()))).await.unwrap();
        drop(sender);
        let mut output = Vec::new();
        let written = AtomicUsize::new(0);

        let count = super::write_streamed(&mut output, receiver, &ExportOptions::new(ExportFormat::Markdown), mysql(), &written, &StopSignal::default()).await.unwrap();

        assert_eq!(count, 3);
        assert_eq!(written.load(Ordering::Relaxed), 3);
        assert_eq!(String::from_utf8(output).unwrap(), "| id | name |\n| --- | --- |\n| 1 | Ann |\n| 2 | NULL |\n| 3 | Bo\\|b |\n");
    }

    #[tokio::test]
    async fn a_failing_stream_reports_the_server_error() {
        let (sender, receiver) = mpsc::channel(4);
        sender.send(Ok(QueryEvent::Columns(vec![ResultColumn::new("id", "INT")]))).await.unwrap();
        sender.send(Err(DatabaseError::new(ErrorKind::Server, "Table is gone"))).await.unwrap();
        drop(sender);
        let mut output = Vec::new();

        let outcome = super::write_streamed(&mut output, receiver, &ExportOptions::new(ExportFormat::Csv), mysql(), &AtomicUsize::new(0), &StopSignal::default()).await;

        assert_eq!(outcome, Err(TransferError::Failed("Table is gone".into())));
    }

    #[tokio::test]
    async fn stopping_ends_a_stream_that_waits_for_rows() {
        let (sender, receiver) = mpsc::channel::<Result<QueryEvent, DatabaseError>>(4);
        let stop = StopSignal::default();
        let stopper = stop.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            stopper.stop();
        });
        let mut output = Vec::new();

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::write_streamed(&mut output, receiver, &ExportOptions::new(ExportFormat::Csv), mysql(), &AtomicUsize::new(0), &stop),
        )
        .await
        .unwrap();

        assert_eq!(outcome, Err(TransferError::Stopped));
        drop(sender);
    }

    fn test_password() -> String {
        let path = std::env::var("JUIZ_TEST_DB_PASSWORD_FILE").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../docker/secrets/test-db-password").to_string());
        std::fs::read_to_string(path).map(|contents| contents.trim().to_string()).unwrap_or_default()
    }

    #[tokio::test]
    async fn exports_a_filtered_sorted_table_from_the_test_databases() {
        if std::env::var("JUIZ_ITEST").as_deref() != Ok("1") {
            return;
        }
        for (kind, port, schema) in [(DatabaseKind::MySql, 33084, "juiz_test"), (DatabaseKind::MySql, 33114, "juiz_test"), (DatabaseKind::PostgreSql, 54318, "public")] {
            let mut configuration = juiz_core::ConnectionConfiguration::new(kind, "127.0.0.1", "juiz");
            configuration.port = port;
            configuration.password = Some(test_password());
            configuration.database = Some("juiz_test".into());
            configuration.connect_timeout = std::time::Duration::from_secs(5);
            let connection = juiz_db::Connection::connect(&configuration).await.unwrap_or_else(|error| panic!("port {port}: {error}"));
            let mut request = TablePageRequest::new(TableReference::new(Some(schema.into()), "numbers"));
            request.filter = RowFilter::RawWhere("n < 5".into());
            request.sort = Some(juiz_core::ColumnSort { column: "n".into(), ascending: false });
            let sql = connection.dialect().select_all(&request);
            let path = temp_path("numbers.csv");

            let count = export_to_file(path.clone(), ExportRows::Streamed { connection: connection.clone(), sql, filter: request.filter.clone() }, ExportOptions::new(ExportFormat::Csv), connection.dialect(), Arc::new(AtomicUsize::new(0)), StopSignal::default())
                .await
                .unwrap_or_else(|error| panic!("port {port}: {error:?}"));

            assert_eq!(count, 5, "port {port}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "n\n4\n3\n2\n1\n0\n", "port {port}");
            std::fs::remove_file(&path).unwrap();
            let _ = connection.close().await;
        }
    }
}
