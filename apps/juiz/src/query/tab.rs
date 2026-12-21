use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use juiz_core::change_set::{ChangeSet, EditedValue};
use juiz_core::delimited_import::DelimitedImport;
use juiz_core::editability::{self, Editability, ReadOnlyReason};
use juiz_core::{CellValue, ColumnDefinition, ColumnSort, DatabaseError, ErrorKind, QueryResult, ResultColumn, TableReference};
use juiz_db::{ApplyError, CheckedStatement, Connection};
use juiz_session::{DatabaseSession, QueryRunner, StatementResult, session_access_sql};
use juiz_sql::SqlStatement;
use juiz_store::SafeMode;
use gpui_kit::*;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::logic;
use crate::app_state::AppState;
use crate::grid::GridData;
use crate::i18n::{tr, trf};
use crate::inspector::{InspectedField, InspectorContent};
use crate::runtime;
use crate::settings::Settings;
use crate::sql_editor::{SqlEditor, SqlEditorEvent};
use crate::table_editor::{GridCell, GridSnapshot, TableEditor, holds_binary};
use crate::transfer::ExportSource;
use crate::workspace::{Workspace, describe_changes, format_count, transaction_sql};

/// Identifies a query tab; the same id names its saved text.
pub type TabId = Uuid;

const TEXT_SAVE_DELAY: Duration = Duration::from_secs(1);
const SAFE_MODE_REASON: &str = "Read-only: this connection's safe mode is Read-only. Change it from the connection button in the toolbar to edit.";
const SAFE_MODE_LABEL: &str = "Safe mode: Read-only";

/// Ids for results made here rather than by the runner, far above the runner's own.
static NEXT_LOCAL_RESULT_ID: AtomicU64 = AtomicU64::new(u64::MAX / 2);

/// The tab's own connection to the server.
enum ConnectionSlot {
    Closed,
    /// Being opened; the senders get the connection when it is ready.
    Opening(Vec<oneshot::Sender<Result<Connection, DatabaseError>>>),
    Open(Connection),
}

/// What safe mode says about the statements of a run.
enum WriteCheck {
    Run,
    /// Blocked by read-only safe mode, at the first statement that may write.
    Blocked(usize),
    /// Not run because the statement at this position would set a password to the `'***'` that saving left.
    HiddenPassword(usize),
    /// "Confirm writes" asks about these statements first.
    Confirm(Vec<String>),
}

/// How the selected result maps onto a table, as worked out from the server's column sources.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum EditPlan {
    Editable { table: TableReference, column_names: Vec<String>, read_only_names: HashSet<String>, table_columns: Vec<ColumnDefinition> },
    ReadOnly(ReadOnlyReason),
}

/// Asks the server where the result's columns come from and whether the result can be edited like that table.
pub(super) async fn plan_result_editing(connection: Connection, columns: Vec<ResultColumn>) -> Result<EditPlan, DatabaseError> {
    let sources = connection.column_sources(&columns).await?;
    let table = match editability::source_table(&sources) {
        Ok(table) => table,
        Err(reason) => return Ok(EditPlan::ReadOnly(reason)),
    };
    let table_columns = connection.columns(&table).await?;
    Ok(match editability::plan(&sources, &table, &table_columns) {
        Editability::Editable { table, column_names, read_only_names } => EditPlan::Editable { table, column_names, read_only_names, table_columns },
        Editability::ReadOnly(reason) => EditPlan::ReadOnly(reason),
    })
}

/// Opens a connection beside the session's, switched to the schema chosen in the sidebar.
async fn open_tab_connection(session: Arc<DatabaseSession>, password: Option<String>, read_only: bool, namespace_sql: Option<String>) -> Result<Connection, DatabaseError> {
    let connection = session.open_connection(password, Some(read_only)).await?;
    if let Some(sql) = namespace_sql
        && let Err(error) = connection.execute(&sql).await
    {
        let _ = connection.close().await;
        return Err(error);
    }
    Ok(connection)
}

fn cancelled_error() -> DatabaseError {
    DatabaseError::new(ErrorKind::Cancelled, tr("The query was cancelled.").to_string())
}

fn reason_text(reason: ReadOnlyReason) -> SharedString {
    tr(match reason {
        ReadOnlyReason::NoTable => "Read-only: the columns are not read straight from a table.",
        ReadOnlyReason::SeveralTables => "Read-only: the columns come from more than one table.",
        ReadOnlyReason::NoPrimaryKey => "Read-only: the table has no primary key, so rows cannot be identified safely.",
        ReadOnlyReason::PrimaryKeyNotSelected => "Read-only: add the table's primary key columns to the SELECT to edit.",
    })
}

/// A result made here: a failure before any statement ran, or a statement blocked by safe mode.
fn local_result(index: usize, statement: SqlStatement, error: DatabaseError) -> StatementResult {
    StatementResult {
        id: NEXT_LOCAL_RESULT_ID.fetch_add(1, Ordering::Relaxed),
        statement_index: index,
        statement,
        columns: Vec::new(),
        rows: Vec::new(),
        summary: None,
        duration: Duration::ZERO,
        is_truncated: false,
        error: Some(error),
    }
}

/// What the result grid shows; the grid is given new data when it changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GridKey {
    tab: TabId,
    result: Option<u64>,
    rows: u64,
    edits: u64,
    pub(super) scroll: u64,
    editable: Option<u64>,
}

impl GridKey {
    /// Whether the grid should scroll back to the top for `self` after showing `previous`.
    pub(super) fn resets_scroll(&self, previous: Option<&GridKey>) -> bool {
        previous.is_none_or(|previous| previous.tab != self.tab || previous.result != self.result || previous.scroll != self.scroll)
    }
}

/// One query tab: its SQL, the last run's results, and its own connection to the server.
pub struct QueryTab {
    id: TabId,
    profile_id: Uuid,
    title: String,
    file_path: Option<PathBuf>,
    /// The text as it was last read from or written to the file.
    file_text: Option<String>,
    has_unsaved_file_changes: bool,
    editor: Entity<SqlEditor>,
    workspace: Entity<Workspace>,

    results: Vec<StatementResult>,
    selected_result: Option<u64>,
    sort: Option<ColumnSort>,
    page_index: usize,
    page_size: usize,
    /// Positions of the selected result's rows in the chosen order.
    order: Vec<usize>,
    /// The rows of the current page, in the chosen order.
    page_rows: Vec<Vec<CellValue>>,
    rows_revision: u64,
    scroll_token: u64,

    is_running: bool,
    run_started_at: Option<Instant>,
    run_statement_count: usize,
    cancel_requested: bool,
    runner: Option<Arc<QueryRunner>>,
    connection: ConnectionSlot,
    connection_generation: u64,
    /// The schema the open connection was last switched to.
    connection_schema: Option<String>,
    /// Whether the open connection's session was made read-only.
    connection_read_only: bool,

    result_editor: TableEditor,
    editable_result: Option<u64>,
    edit_table: Option<TableReference>,
    /// The table column of each result column, or a placeholder for expressions.
    edit_column_names: Vec<String>,
    read_only_reason: Option<SharedString>,
    is_committing: bool,
    edit_task: Option<Task<()>>,

    persistence_error: Option<String>,
    save_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl QueryTab {
    pub(super) fn new(id: TabId, title: String, text: &str, file_path: Option<PathBuf>, workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (kind, dialect, catalog, profile_id) = {
            let workspace = workspace.read(cx);
            (workspace.kind(), workspace.dialect(), workspace.completion_catalog().clone(), workspace.profile().id)
        };
        let file_text = file_path.as_ref().and_then(|path| std::fs::read(path).ok()).and_then(|data| DelimitedImport::decode(&data));
        let text = logic::opened_text(text, file_text.as_deref(), kind);
        let editor = cx.new(|cx| {
            let mut editor = SqlEditor::new(window, cx);
            editor.set_dialect(kind, dialect.backslash_escapes, cx);
            editor.set_catalog(catalog, cx);
            if !text.is_empty() {
                editor.set_text(text, window, cx);
            }
            editor
        });
        let subscriptions = vec![cx.subscribe(&editor, |this, _, event: &SqlEditorEvent, cx| {
            if *event == SqlEditorEvent::Changed {
                this.text_changed(cx);
            }
        })];
        let has_unsaved_file_changes = file_path.is_some() && file_text.as_deref() != Some(text);
        Self {
            id,
            profile_id,
            title,
            file_path,
            file_text,
            has_unsaved_file_changes,
            editor,
            workspace,
            results: Vec::new(),
            selected_result: None,
            sort: None,
            page_index: 0,
            page_size: Settings::get(cx).table_page_size.max(1),
            order: Vec::new(),
            page_rows: Vec::new(),
            rows_revision: 0,
            scroll_token: 0,
            is_running: false,
            run_started_at: None,
            run_statement_count: 0,
            cancel_requested: false,
            runner: None,
            connection: ConnectionSlot::Closed,
            connection_generation: 0,
            connection_schema: None,
            connection_read_only: false,
            result_editor: TableEditor::default(),
            editable_result: None,
            edit_table: None,
            edit_column_names: Vec::new(),
            read_only_reason: None,
            is_committing: false,
            edit_task: None,
            persistence_error: None,
            save_task: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn id(&self) -> TabId {
        self.id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// The `.sql` file the tab was opened from or last saved to.
    pub fn file_path(&self) -> Option<&Path> {
        self.file_path.as_deref()
    }

    /// Whether the text differs from the file the tab is linked to.
    pub fn has_unsaved_file_changes(&self) -> bool {
        self.has_unsaved_file_changes
    }

    /// Whether the text is safe in a file, so closing the tab loses nothing.
    pub fn is_saved_to_file(&self) -> bool {
        self.file_path.is_some() && !self.has_unsaved_file_changes
    }

    /// The editor that holds the tab's text. Other views of the text are made with [`SqlEditor::mirror`].
    pub fn editor(&self) -> &Entity<SqlEditor> {
        &self.editor
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    pub fn workspace(&self) -> &Entity<Workspace> {
        &self.workspace
    }

    pub fn is_running(&self) -> bool {
        self.is_running
    }

    /// When the current run started.
    pub fn run_started_at(&self) -> Option<Instant> {
        self.run_started_at
    }

    pub fn results(&self) -> &[StatementResult] {
        &self.results
    }

    pub fn selected_result(&self) -> Option<&StatementResult> {
        self.results.iter().find(|result| Some(result.id) == self.selected_result)
    }

    pub fn selected_result_id(&self) -> Option<u64> {
        self.selected_result
    }

    pub fn page_index(&self) -> usize {
        self.page_index
    }

    pub fn page_count(&self) -> usize {
        logic::page_count(self.order.len(), self.page_size)
    }

    /// The positions in the whole result of the rows on the current page.
    pub fn page_range(&self) -> std::ops::Range<usize> {
        logic::page_range(self.order.len(), self.page_size, self.page_index)
    }

    pub fn result_editor(&self) -> &TableEditor {
        &self.result_editor
    }

    /// Why the selected result cannot be edited, when it cannot.
    pub fn read_only_reason(&self) -> Option<&SharedString> {
        self.read_only_reason.as_ref()
    }

    /// Whether the selected result can be edited and none of it is.
    pub fn invites_editing(&self) -> bool {
        self.read_only_reason.is_none() && self.result_editor.is_editable() && !self.result_editor.has_changes()
    }

    pub fn is_committing(&self) -> bool {
        self.is_committing
    }

    /// The table the editable result's rows come from.
    pub fn edit_table(&self) -> Option<&TableReference> {
        self.edit_table.as_ref()
    }

    /// Why the tab's text or the history could not be saved.
    pub fn persistence_error(&self) -> Option<&str> {
        self.persistence_error.as_deref()
    }

    pub(super) fn set_title(&mut self, title: String, cx: &mut Context<Self>) {
        self.title = title;
        cx.notify();
    }

    /// Links the tab to a file whose contents were just read or written.
    pub(super) fn link_file(&mut self, path: PathBuf, text: String, cx: &mut Context<Self>) {
        self.title = logic::file_title(&path);
        self.file_path = Some(path);
        self.file_text = Some(text);
        self.update_file_state(cx);
        cx.notify();
    }

    /// Puts text from outside the editor, such as a file opened into the tab, in place of the whole text as one
    /// step that undo takes back.
    pub(super) fn replace_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.replace_text_undoable(text, window, cx));
        self.text_changed(cx);
    }

    fn update_file_state(&mut self, cx: &App) {
        let text = self.text(cx);
        self.has_unsaved_file_changes = self.file_path.is_some() && self.file_text.as_deref() != Some(text.as_str());
    }

    pub(super) fn text_changed(&mut self, cx: &mut Context<Self>) {
        self.update_file_state(cx);
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TEXT_SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.save_text_now(cx));
        }));
        cx.notify();
    }

    /// Writes the tab's text now instead of after the pause in typing. Passwords in it are not written.
    pub(super) fn save_text_now(&mut self, cx: &mut Context<Self>) {
        self.save_task = None;
        if crate::connections::is_deleted(self.profile_id, cx) {
            return;
        }
        let kind = self.workspace.read(cx).kind();
        let text = self.text(cx);
        if let Err(error) = AppState::get(cx).tabs.save_text(&juiz_sql::secrets::redacted(&text, kind), self.id, self.profile_id) {
            self.persistence_error = Some(trf("Could not save the editor text: %@", &[&error]).to_string());
            cx.notify();
        }
    }

    /// Stops a pending text save, before the tab's saved text is removed.
    pub(super) fn forget_pending_save(&mut self) {
        self.save_task = None;
    }

    /// Sets the completion catalog of the tab's text.
    pub(super) fn set_catalog(&mut self, catalog: juiz_sql::SqlCompletionCatalog, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.set_catalog(catalog, cx));
    }

    /// Sets how the tab's text is split into statements, after the session changed.
    pub(super) fn update_dialect(&mut self, cx: &mut Context<Self>) {
        let (kind, dialect) = {
            let workspace = self.workspace.read(cx);
            (workspace.kind(), workspace.dialect())
        };
        self.editor.update(cx, |editor, cx| editor.set_dialect(kind, dialect.backslash_escapes, cx));
    }

    fn set_selected_result(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        if id == self.selected_result {
            return;
        }
        self.selected_result = id;
        self.sort = None;
        self.page_index = 0;
        self.scroll_token += 1;
        self.refresh_rows(cx);
        self.prepare_result_editing(cx);
    }

    /// Shows another result of the last run, after settling uncommitted edits of the current one.
    pub fn select_result(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if Some(id) == self.selected_result {
            return;
        }
        let settle = self.settle_result_changes(window, cx);
        cx.spawn(async move |this, cx| {
            if settle.await {
                let _ = this.update(cx, |this, cx| {
                    this.set_selected_result(Some(id), cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Sorts the rows of the selected result again and shows the current page.
    fn refresh_rows(&mut self, cx: &App) {
        self.page_size = Settings::get(cx).table_page_size.max(1);
        let order = match self.selected_result() {
            Some(result) => {
                let column = self.sort.as_ref().and_then(|sort| result.columns.iter().position(|column| column.name == sort.column).map(|index| (index, sort.ascending)));
                match column {
                    Some((index, ascending)) => logic::sorted_order(&result.rows, index, ascending),
                    None => (0..result.rows.len()).collect(),
                }
            }
            None => Vec::new(),
        };
        self.order = order;
        self.page_index = logic::clamp_page(self.page_index, self.order.len(), self.page_size);
        self.rebuild_page();
    }

    fn rebuild_page(&mut self) {
        let range = self.page_range();
        let rows = match self.selected_result() {
            Some(result) => self.order[range].iter().filter_map(|index| result.rows.get(*index).cloned()).collect(),
            None => Vec::new(),
        };
        self.page_rows = rows;
        self.rows_revision += 1;
    }

    /// Sorts by `column` ascending, then descending, then in the server's order.
    pub fn cycle_sort(&mut self, column: String, cx: &mut Context<Self>) {
        self.sort = match &self.sort {
            Some(sort) if sort.column == column && sort.ascending => Some(ColumnSort { column, ascending: false }),
            Some(sort) if sort.column == column => None,
            _ => Some(ColumnSort { column, ascending: true }),
        };
        self.page_index = 0;
        self.scroll_token += 1;
        self.refresh_rows(cx);
        cx.notify();
    }

    /// Shows another page of the selected result. Pending edits stay; they are kept by row.
    pub fn show_page(&mut self, index: usize, cx: &mut Context<Self>) {
        let target = logic::clamp_page(index, self.order.len(), self.page_size);
        if target == self.page_index {
            return;
        }
        self.page_index = target;
        self.scroll_token += 1;
        self.rebuild_page();
        cx.notify();
    }

    /// Runs `statements` on the tab's connection, after settling result edits and asking as safe mode says.
    pub fn run(&mut self, statements: Vec<SqlStatement>, window: &mut Window, cx: &mut Context<Self>) {
        if statements.is_empty() || self.is_running {
            return;
        }
        crate::trace::mark("sql: run requested");
        let settle = self.settle_result_changes(window, cx);
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if !settle.await {
                return;
            }
            let Ok(check) = this.update(cx, |this, cx| this.write_check(&statements, cx)) else {
                return;
            };
            match check {
                WriteCheck::Run => {}
                WriteCheck::Blocked(index) => {
                    let _ = this.update(cx, |this, cx| this.show_blocked(&statements, index, cx));
                    return;
                }
                WriteCheck::HiddenPassword(index) => {
                    let _ = this.update(cx, |this, cx| this.show_hidden_password(&statements, index, cx));
                    return;
                }
                WriteCheck::Confirm(sql) => {
                    let Ok((profile, dialect, shown_database, connecting)) = this.update(cx, |this, cx| {
                        let connecting = this.ensure_connection(cx);
                        let workspace = this.workspace.read(cx);
                        (workspace.profile().clone(), workspace.dialect(), workspace.database_name(), connecting)
                    }) else {
                        return;
                    };
                    let selected = match connecting.await {
                        Ok(connection) => runtime::spawn(async move { connection.current_database().await }).await.and_then(Result::ok).flatten(),
                        Err(_) => None,
                    };
                    let database = match logic::written_database(&statements, &dialect, selected.unwrap_or(shown_database)) {
                        Ok(database) => database,
                        Err(index) => {
                            let _ = this.update(cx, |this, cx| this.show_unreadable_database(&statements, index, cx));
                            return;
                        }
                    };
                    let answer = cx.update(|cx| crate::confirm::confirm_writes(&sql, &profile, &database, window_handle, cx));
                    if !answer.await {
                        return;
                    }
                }
            }
            let _ = this.update(cx, |this, cx| this.start(statements, cx));
        })
        .detach();
    }

    fn write_check(&self, statements: &[SqlStatement], cx: &App) -> WriteCheck {
        let workspace = self.workspace.read(cx);
        if let Some(index) = logic::hidden_password_statement(statements, workspace.kind()) {
            return WriteCheck::HiddenPassword(index);
        }
        let writes = logic::writing_statements(statements, &workspace.dialect());
        let Some((first, _)) = writes.first() else {
            return WriteCheck::Run;
        };
        match workspace.safe_mode() {
            SafeMode::Off => WriteCheck::Run,
            SafeMode::ConfirmWrites => WriteCheck::Confirm(logic::confirmed_statements(statements, &workspace.dialect())),
            SafeMode::ReadOnly => WriteCheck::Blocked(*first),
        }
    }

    fn show_blocked(&mut self, statements: &[SqlStatement], index: usize, cx: &mut Context<Self>) {
        let Some(statement) = statements.get(index).cloned() else {
            return;
        };
        let error = DatabaseError::new(
            ErrorKind::Server,
            tr("Not run: this connection is read-only (safe mode). Nothing was executed. To write, change Safe Mode in the connection settings.").to_string(),
        );
        self.replace_results(vec![local_result(index, statement, error)], cx);
        cx.notify();
    }

    fn show_hidden_password(&mut self, statements: &[SqlStatement], index: usize, cx: &mut Context<Self>) {
        let Some(statement) = statements.get(index).cloned() else {
            return;
        };
        let error = DatabaseError::new(
            ErrorKind::Server,
            tr("Not run: the password in this statement is '***', which Juiz saved in place of the password you typed. Nothing was executed. Type the password again.").to_string(),
        );
        self.replace_results(vec![local_result(index, statement, error)], cx);
        cx.notify();
    }

    fn show_unreadable_database(&mut self, statements: &[SqlStatement], index: usize, cx: &mut Context<Self>) {
        let Some(statement) = statements.get(index).cloned() else {
            return;
        };
        let error = DatabaseError::new(
            ErrorKind::Server,
            tr("Not run: the database this statement selects could not be read, so the writes cannot be confirmed for it. Nothing was executed. Write the name as is or in backquotes.").to_string(),
        );
        self.replace_results(vec![local_result(index, statement, error)], cx);
        cx.notify();
    }

    fn replace_results(&mut self, results: Vec<StatementResult>, cx: &mut Context<Self>) {
        let preferred = logic::preferred_result(&results);
        self.results = results;
        self.selected_result = None;
        self.set_selected_result(preferred, cx);
        if preferred.is_none() {
            self.refresh_rows(cx);
            self.prepare_result_editing(cx);
        }
    }

    fn start(&mut self, statements: Vec<SqlStatement>, cx: &mut Context<Self>) {
        if statements.is_empty() || self.is_running {
            return;
        }
        crate::trace::mark("sql: started");
        self.replace_results(Vec::new(), cx);
        self.is_running = true;
        self.run_started_at = Some(Instant::now());
        self.run_statement_count = statements.len();
        self.cancel_requested = false;
        let connecting = self.ensure_connection(cx);
        let row_limit = Settings::get(cx).query_row_limit;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = match connecting.await {
                Ok(connection) => {
                    crate::trace::mark("sql: connection ready");
                    Self::stream(&this, connection, statements.clone(), row_limit, cx).await
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| this.finish(&statements, outcome, cx));
        })
        .detach();
    }

    /// Runs the statements and adds each result to the tab as it arrives.
    async fn stream(this: &WeakEntity<Self>, connection: Connection, statements: Vec<SqlStatement>, row_limit: usize, cx: &mut AsyncApp) -> Result<(), DatabaseError> {
        let Ok(guard) = this.update(cx, |this, cx| {
            let workspace = this.workspace.read(cx);
            (workspace.safe_mode() == SafeMode::ReadOnly).then(|| session_access_sql(workspace.kind(), true))
        }) else {
            return Err(cancelled_error());
        };
        let runner = Arc::new(QueryRunner::new(connection, row_limit).guarded_by(guard));
        let cancelled = this
            .update(cx, |this, _| {
                this.runner = Some(runner.clone());
                this.cancel_requested
            })
            .unwrap_or(true);
        if cancelled {
            return Err(cancelled_error());
        }
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let running = runner.clone();
        runtime::handle().spawn(async move { running.run(statements, sender).await });
        while let Some(result) = receiver.recv().await {
            if this.update(cx, |this, cx| this.receive(result, cx)).is_err() {
                break;
            }
        }
        Ok(())
    }

    fn receive(&mut self, result: StatementResult, cx: &mut Context<Self>) {
        self.results.push(result);
        if self.results.len() == 1 {
            crate::trace::mark("sql: first result received");
            let window = self.workspace.read(cx).window();
            crate::trace::mark_next_frame(window, "sql: first result drawn", cx);
        }
        let preferred = logic::preferred_result(&self.results);
        self.set_selected_result(preferred, cx);
        cx.notify();
    }

    fn finish(&mut self, statements: &[SqlStatement], outcome: Result<(), DatabaseError>, cx: &mut Context<Self>) {
        crate::trace::mark(if outcome.is_ok() { "sql: finished" } else { "sql: failed" });
        if let Err(error) = outcome
            && let Some(first) = statements.first().cloned()
        {
            self.replace_results(vec![local_result(0, first, error)], cx);
        }
        let started_at = self.run_started_at.take();
        self.is_running = false;
        self.runner = None;
        let workspace = self.workspace.clone();
        if let Some(started_at) = started_at
            && !self.cancel_requested
        {
            let (name, workspace_id) = {
                let workspace = workspace.read(cx);
                (workspace.profile().name.clone(), workspace.id())
            };
            if let Some((title, details)) = logic::run_notification(&name, statements.len(), &self.results) {
                crate::notifier::finished(workspace_id, title, details, started_at, cx);
            }
        }
        if self.results.iter().any(|result| result.error.as_ref().is_some_and(|error| error.kind == ErrorKind::ConnectionFailed)) {
            self.disconnect(cx).detach();
            workspace.update(cx, |workspace, cx| workspace.check_connection(cx));
        }
        self.record_history(statements, cx);
        cx.notify();
    }

    fn record_history(&mut self, statements: &[SqlStatement], cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        let entries = logic::history_entries(statements, &self.results, workspace.browsing_schema().as_deref(), workspace.kind());
        if entries.is_empty() || crate::connections::is_deleted(self.profile_id, cx) {
            return;
        }
        let store = AppState::get(cx).history.clone();
        let profile_id = self.profile_id;
        cx.spawn(async move |this, cx| {
            let outcome = cx.background_executor().spawn(async move { store.append(&entries, profile_id).map_err(|error| error.to_string()) }).await;
            if let Err(error) = outcome {
                let _ = this.update(cx, |this, cx| {
                    this.persistence_error = Some(trf("Could not save the query history: %@", &[&error]).to_string());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Stops the running statement; the remaining statements are skipped.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if !self.is_running {
            return;
        }
        self.cancel_requested = true;
        if let Some(runner) = self.runner.clone() {
            runtime::handle().spawn(async move { runner.cancel().await });
        } else if let ConnectionSlot::Opening(waiters) = &mut self.connection {
            for waiter in waiters.drain(..) {
                let _ = waiter.send(Err(cancelled_error()));
            }
        }
        cx.notify();
    }

    /// Opens the tab's connection before the first run, so running does not wait for the handshake.
    pub fn warm_up(&mut self, cx: &mut Context<Self>) {
        if matches!(self.connection, ConnectionSlot::Closed) && !self.workspace.read(cx).is_closed() {
            self.open_connection(Vec::new(), cx);
        }
    }

    fn ensure_connection(&mut self, cx: &mut Context<Self>) -> Task<Result<Connection, DatabaseError>> {
        let (sender, receiver) = oneshot::channel();
        match &mut self.connection {
            ConnectionSlot::Open(connection) => return Task::ready(Ok(connection.clone())),
            ConnectionSlot::Opening(waiters) => waiters.push(sender),
            ConnectionSlot::Closed => self.open_connection(vec![sender], cx),
        }
        cx.background_executor().spawn(async move { receiver.await.unwrap_or_else(|_| Err(cancelled_error())) })
    }

    fn open_connection(&mut self, waiters: Vec<oneshot::Sender<Result<Connection, DatabaseError>>>, cx: &mut Context<Self>) {
        self.connection_generation += 1;
        let generation = self.connection_generation;
        self.connection = ConnectionSlot::Opening(waiters);
        let (session, password, read_only, schema, namespace_sql) = {
            let workspace = self.workspace.read(cx);
            let schema = workspace.browsing_schema();
            let namespace_sql = schema.as_deref().map(|schema| workspace.namespace_sql(schema));
            (workspace.session().clone(), workspace.password(), workspace.safe_mode() == SafeMode::ReadOnly, schema, namespace_sql)
        };
        cx.spawn(async move |this, cx| {
            let opened = runtime::spawn(open_tab_connection(session, password, read_only, namespace_sql))
                .await
                .unwrap_or_else(|| Err(DatabaseError::new(ErrorKind::ConnectionFailed, tr("The connection is not ready.").to_string())));
            let spare = opened.as_ref().ok().cloned();
            let kept = this
                .update(cx, move |this, cx| {
                    if this.connection_generation != generation {
                        return false;
                    }
                    let ConnectionSlot::Opening(waiters) = std::mem::replace(&mut this.connection, ConnectionSlot::Closed) else {
                        return false;
                    };
                    match opened {
                        Ok(connection) => {
                            for waiter in waiters {
                                let _ = waiter.send(Ok(connection.clone()));
                            }
                            this.connection = ConnectionSlot::Open(connection);
                            this.connection_schema = schema;
                            this.connection_read_only = read_only;
                            this.sync_namespace(cx);
                            this.sync_access(cx);
                            true
                        }
                        Err(error) => {
                            for waiter in waiters {
                                let _ = waiter.send(Err(error.clone()));
                            }
                            false
                        }
                    }
                })
                .unwrap_or(false);
            if !kept && let Some(connection) = spare {
                runtime::handle().spawn(async move {
                    let _ = connection.close().await;
                });
            }
        })
        .detach();
    }

    /// Stops a running statement and closes the tab's connection. The next run opens a new one.
    pub fn disconnect(&mut self, cx: &mut Context<Self>) -> Task<()> {
        self.connection_generation += 1;
        self.connection_schema = None;
        let connection = match std::mem::replace(&mut self.connection, ConnectionSlot::Closed) {
            ConnectionSlot::Open(connection) => Some(connection),
            ConnectionSlot::Opening(waiters) => {
                for waiter in waiters {
                    let _ = waiter.send(Err(cancelled_error()));
                }
                None
            }
            ConnectionSlot::Closed => None,
        };
        let runner = self.runner.clone();
        if runner.is_none() && connection.is_none() {
            return Task::ready(());
        }
        let closing = runtime::spawn(async move {
            if let Some(runner) = runner {
                runner.cancel().await;
            }
            if let Some(connection) = connection {
                let _ = connection.close().await;
            }
        });
        cx.background_executor().spawn(async move {
            closing.await;
        })
    }

    fn run_on_open_connection(&self, sql: String) {
        if let ConnectionSlot::Open(connection) = &self.connection {
            let connection = connection.clone();
            runtime::handle().spawn(async move {
                let _ = connection.execute(&sql).await;
            });
        }
    }

    /// Switches the open connection to the schema now chosen in the sidebar. A connection opened later is
    /// switched when it opens.
    pub(super) fn sync_namespace(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.connection, ConnectionSlot::Open(_)) {
            return;
        }
        let (schema, sql) = {
            let workspace = self.workspace.read(cx);
            let schema = workspace.browsing_schema();
            let sql = schema.as_deref().map(|schema| workspace.namespace_sql(schema));
            (schema, sql)
        };
        if schema == self.connection_schema {
            return;
        }
        self.connection_schema = schema;
        if let Some(sql) = sql {
            self.run_on_open_connection(sql);
        }
    }

    /// Makes the open connection's session read-only or writable as safe mode now says.
    fn sync_access(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.connection, ConnectionSlot::Open(_)) {
            return;
        }
        let (kind, read_only) = {
            let workspace = self.workspace.read(cx);
            (workspace.kind(), workspace.safe_mode() == SafeMode::ReadOnly)
        };
        if read_only != self.connection_read_only {
            self.connection_read_only = read_only;
            self.run_on_open_connection(session_access_sql(kind, read_only));
        }
    }

    /// Follows a change of safe mode: the open connection's session, and whether the result can be edited.
    pub(super) fn apply_safe_mode(&mut self, cx: &mut Context<Self>) {
        self.sync_access(cx);
        if !self.result_editor.has_changes() {
            self.prepare_result_editing(cx);
            cx.notify();
        }
    }

    /// Resolves uncommitted result edits before they would be lost. Resolves to `false` when the user cancels.
    pub fn settle_result_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        if !self.result_editor.has_changes() {
            return Task::ready(true);
        }
        let count = self.result_editor.pending_count();
        let message = trf("This page has uncommitted changes (%lld).", &[&count]);
        let detail = tr("Commit them before leaving this page, or discard them?");
        let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &[PromptButton::Ok(tr("Commit")), PromptButton::Other(tr("Discard")), PromptButton::Cancel(tr("Cancel"))], cx);
        cx.spawn(async move |this, cx| match answer.await {
            Ok(0) => {
                let Ok(commit) = this.update(cx, |this, cx| this.commit_result_changes(false, cx)) else {
                    return false;
                };
                commit.await
            }
            Ok(1) => this
                .update(cx, |this, cx| {
                    this.result_editor.clear();
                    cx.notify();
                    true
                })
                .unwrap_or(false),
            _ => false,
        })
    }

    /// Works out whether the selected result maps onto one table with its primary key, and starts editing if so.
    fn prepare_result_editing(&mut self, cx: &mut Context<Self>) {
        self.edit_task = None;
        self.result_editor.reset(None, &[], false, &HashSet::new());
        self.editable_result = None;
        self.edit_table = None;
        self.edit_column_names.clear();
        self.read_only_reason = None;
        let Some(result) = self.selected_result().filter(|result| result.has_result_set() && result.error.is_none()) else {
            return;
        };
        let result_id = result.id;
        let columns = result.columns.clone();
        let (connection, read_only) = {
            let workspace = self.workspace.read(cx);
            (workspace.connection().clone(), workspace.safe_mode() == SafeMode::ReadOnly)
        };
        self.edit_task = Some(cx.spawn(async move |this, cx| {
            let planned = runtime::spawn(plan_result_editing(connection, columns)).await;
            let _ = this.update(cx, |this, cx| {
                if this.selected_result != Some(result_id) {
                    return;
                }
                match planned {
                    Some(Ok(EditPlan::Editable { table, column_names, read_only_names, table_columns })) => {
                        if read_only {
                            this.result_editor.make_read_only(SAFE_MODE_REASON, SAFE_MODE_LABEL);
                            this.read_only_reason = Some(tr(SAFE_MODE_REASON));
                        } else {
                            let primary_key = table_columns.iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect();
                            let names = table_columns.iter().map(|column| column.name.clone()).collect();
                            let read_only_columns =
                                table_columns.iter().filter(|column| holds_binary(&column.type_name)).map(|column| column.name.clone()).chain(read_only_names).collect();
                            this.result_editor.reset_for_result(ChangeSet::new(table.clone(), primary_key, names), read_only_columns);
                        }
                        this.edit_column_names = column_names;
                        this.edit_table = Some(table);
                        this.editable_result = Some(result_id);
                    }
                    Some(Ok(EditPlan::ReadOnly(reason))) => this.read_only_reason = Some(reason_text(reason)),
                    Some(Err(error)) => this.read_only_reason = Some(trf("Could not check whether this result can be edited: %@", &[&error])),
                    None => {}
                }
                cx.notify();
            });
        }));
    }

    /// The current page under the table's column names, as the result editor sees it.
    fn edit_page(&self) -> Option<QueryResult> {
        let result = self.selected_result()?;
        if self.editable_result != Some(result.id) || self.edit_column_names.len() != result.columns.len() {
            return None;
        }
        let columns = result.columns.iter().zip(&self.edit_column_names).map(|(column, name)| ResultColumn::new(name.clone(), column.type_name.clone())).collect();
        Some(QueryResult { columns, rows: self.page_rows.clone(), summary: Default::default() })
    }

    /// The current page with pending edits applied, under the result's own column names.
    fn snapshot(&self) -> Option<GridSnapshot> {
        let result = self.selected_result().filter(|result| result.has_result_set())?;
        match self.edit_page() {
            Some(page) => {
                let mut snapshot = self.result_editor.snapshot(&page);
                snapshot.result.columns = result.columns.clone();
                Some(snapshot)
            }
            None => {
                let page = QueryResult { columns: result.columns.clone(), rows: self.page_rows.clone(), summary: Default::default() };
                Some(TableEditor::default().snapshot(&page))
            }
        }
    }

    pub(super) fn grid_key(&self) -> GridKey {
        GridKey {
            tab: self.id,
            result: self.selected_result,
            rows: self.rows_revision,
            edits: self.result_editor.revision(),
            scroll: self.scroll_token,
            editable: self.editable_result,
        }
    }

    /// What the result grid shows for the selected result.
    pub fn grid_data(&self) -> GridData {
        let Some(snapshot) = self.snapshot() else {
            return GridData::default();
        };
        let editable = self.edit_page().is_some() && self.result_editor.is_editable();
        GridData {
            snapshot,
            column_types: Vec::new(),
            key_columns: HashSet::new(),
            sort: self.sort.clone(),
            row_number_offset: self.page_range().start,
            editable,
        }
    }

    /// The inspector's view of a row of the current page.
    pub fn inspector_content(&self, row: usize) -> Option<InspectorContent> {
        let result = self.selected_result()?;
        let snapshot = self.snapshot()?;
        let values = snapshot.result.rows.get(row)?;
        let editable = snapshot.overlay.is_some() && self.result_editor.is_editable();
        let fields: Vec<InspectedField> = result
            .columns
            .iter()
            .zip(values)
            .enumerate()
            .map(|(index, (column, value))| {
                let cell = GridCell::new(row, index);
                InspectedField {
                    index,
                    name: column.name.clone(),
                    type_name: column.type_name.clone(),
                    value: value.clone(),
                    cell: editable.then_some(cell),
                    is_editable: editable && self.result_editor.can_edit(cell, &snapshot),
                }
            })
            .collect();
        let edit_target = fields.iter().find(|field| field.is_editable).map(|field| field.index);
        Some(InspectorContent { title: trf("Row %@", &[&format_count((self.page_range().start + row + 1) as i64)]).to_string(), subtitle: None, fields, edit_target })
    }

    /// One field of a row, for the JSON viewer.
    pub fn field(&self, row: usize, column: usize) -> Option<InspectedField> {
        self.inspector_content(row)?.fields.into_iter().find(|field| field.index == column)
    }

    fn edit_with(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut TableEditor, &GridSnapshot, &QueryResult)) {
        let Some(page) = self.edit_page() else {
            return;
        };
        let snapshot = self.result_editor.snapshot(&page);
        change(&mut self.result_editor, &snapshot, &page);
        cx.notify();
    }

    pub fn edit_result(&mut self, cell: GridCell, value: EditedValue, cx: &mut Context<Self>) {
        self.edit_with(cx, |editor, snapshot, page| editor.set_value(value, cell, snapshot, page));
    }

    /// Sets every cell in `cells` that can be edited to `value`.
    pub fn set_cells(&mut self, cells: &[GridCell], value: EditedValue, cx: &mut Context<Self>) {
        let Some(page) = self.edit_page() else {
            return;
        };
        for cell in cells {
            let snapshot = self.result_editor.snapshot(&page);
            if self.result_editor.can_edit(*cell, &snapshot) {
                self.result_editor.set_value(value.clone(), *cell, &snapshot, &page);
            }
        }
        cx.notify();
    }

    pub fn delete_rows(&mut self, rows: &BTreeSet<usize>, cx: &mut Context<Self>) {
        self.edit_with(cx, |editor, snapshot, _| editor.delete_rows(rows, snapshot));
    }

    pub fn restore_rows(&mut self, rows: &BTreeSet<usize>, cx: &mut Context<Self>) {
        self.edit_with(cx, |editor, snapshot, _| editor.restore_rows(rows, snapshot));
    }

    pub fn undo_edit(&mut self, cx: &mut Context<Self>) {
        self.result_editor.undo();
        cx.notify();
    }

    pub fn redo_edit(&mut self, cx: &mut Context<Self>) {
        self.result_editor.redo();
        cx.notify();
    }

    /// Throws away the uncommitted result edits. This can be undone.
    pub fn discard_result_changes(&mut self, cx: &mut Context<Self>) {
        self.result_editor.discard();
        cx.notify();
    }

    /// The statements a commit would run, wrapped in BEGIN and COMMIT, for the review sheet.
    pub fn change_preview_sql(&self, cx: &App) -> String {
        let Some(changes) = self.result_editor.changes() else {
            return String::new();
        };
        let dialect = self.workspace.read(cx).dialect();
        transaction_sql(&changes.statements(&dialect).into_iter().map(|statement| statement.sql).collect::<Vec<_>>())
    }

    /// "4 changes to orders (2 changed, 1 added, 1 deleted) are written in one transaction."
    pub fn change_summary(&self) -> Option<SharedString> {
        Some(describe_changes(self.result_editor.changes()?, &self.edit_table.as_ref()?.name))
    }

    /// Writes the result edits in one transaction on the workspace's connection, then updates the shown rows.
    /// The tab's own connection is left alone so that a transaction the user opened there is not committed.
    /// `reviewed` means the user already confirmed the SQL, so "Confirm writes" does not ask again.
    pub fn commit_result_changes(&mut self, reviewed: bool, cx: &mut Context<Self>) -> Task<bool> {
        let Some(changes) = self.result_editor.changes().filter(|changes| !changes.is_empty()).cloned() else {
            return Task::ready(true);
        };
        let (statements, safe_mode, connection, window) = {
            let workspace = self.workspace.read(cx);
            (changes.statements(&workspace.dialect()), workspace.safe_mode(), workspace.connection().clone(), workspace.window())
        };
        match safe_mode {
            SafeMode::ReadOnly => {
                self.workspace.update(cx, |workspace, cx| workspace.set_error(Some(tr("Not saved: this connection is read-only (safe mode).").to_string()), cx));
                return Task::ready(false);
            }
            SafeMode::ConfirmWrites if !reviewed => {
                let sql: Vec<String> = statements.iter().map(|statement| statement.sql.clone()).collect();
                let (profile, database) = {
                    let workspace = self.workspace.read(cx);
                    (workspace.profile().clone(), workspace.database_name())
                };
                return cx.spawn(async move |this, cx| {
                    let answer = cx.update(|cx| crate::confirm::confirm_writes(&sql, &profile, &database, window, cx));
                    if !answer.await {
                        return false;
                    }
                    let Ok(commit) = this.update(cx, |this, cx| this.commit_result_changes(true, cx)) else {
                        return false;
                    };
                    commit.await
                });
            }
            _ => {}
        }
        let checked: Vec<CheckedStatement> =
            statements.iter().map(|statement| CheckedStatement { sql: statement.sql.clone(), expects_single_row: statement.expects_single_row() }).collect();
        self.is_committing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = runtime::spawn(async move { connection.apply_checked(&checked).await.map_err(ApplyError::into_database_error) }).await;
            this.update(cx, |this, cx| {
                this.is_committing = false;
                let written = match outcome {
                    Some(Ok(())) => {
                        this.apply_committed(&changes, cx);
                        this.result_editor.clear();
                        true
                    }
                    Some(Err(error)) => {
                        let lost = error.kind == ErrorKind::ConnectionFailed;
                        this.workspace.update(cx, |workspace, cx| {
                            workspace.set_error(Some(error.to_string()), cx);
                            if lost {
                                workspace.check_connection(cx);
                            }
                        });
                        false
                    }
                    None => false,
                };
                cx.notify();
                written
            })
            .unwrap_or(false)
        })
    }

    fn apply_committed(&mut self, changes: &ChangeSet, cx: &App) {
        let Some(index) = self.results.iter().position(|result| Some(result.id) == self.editable_result) else {
            return;
        };
        let rows = logic::apply_committed(&self.results[index].rows, changes, &self.edit_column_names);
        self.results[index].rows = rows;
        if self.selected_result == self.editable_result {
            self.refresh_rows(cx);
        }
    }

    /// The selected result's rows in the chosen order, for EXPORT.
    pub fn export_source(&self) -> Option<ExportSource> {
        let result = self.selected_result().filter(|result| result.has_result_set())?;
        let rows = self.order.iter().filter_map(|index| result.rows.get(*index).cloned()).collect();
        Some(ExportSource::Rows { columns: result.columns.clone(), rows, table: self.edit_table.clone() })
    }

    /// Where Show in Editor puts the cursor for a failed result.
    pub fn error_selection(&self, result_id: u64) -> Option<std::ops::Range<usize>> {
        let result = self.results.iter().find(|result| result.id == result_id)?;
        Some(logic::error_selection(&result.statement, result.error.as_ref().and_then(|error| error.position)))
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::GridKey;

    #[test]
    fn the_grid_scrolls_to_the_top_for_another_result_or_page() {
        let tab = Uuid::new_v4();
        let key = GridKey { tab, result: Some(1), rows: 1, edits: 0, scroll: 1, editable: None };
        assert!(key.resets_scroll(None));
        assert!(!GridKey { edits: 3, rows: 2, ..key.clone() }.resets_scroll(Some(&key)));
        assert!(GridKey { scroll: 2, ..key.clone() }.resets_scroll(Some(&key)));
        assert!(GridKey { result: Some(2), ..key.clone() }.resets_scroll(Some(&key)));
        assert!(GridKey { tab: Uuid::new_v4(), ..key.clone() }.resets_scroll(Some(&key)));
    }
}
