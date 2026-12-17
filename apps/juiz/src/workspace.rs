use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use juiz_core::change_set::{ChangeSet, EditedValue};
use juiz_core::schema_change::{self, SchemaChange, TableChange, UnsafeDefinition};
use juiz_core::{
    ColumnDefinition, ColumnFilter, ColumnSort, DatabaseError, DatabaseKind, ErrorKind, FilterOperator, ForeignKeyDefinition, IndexDefinition, QueryResult, RowFilter, SchemaObject,
    SchemaObjectKind, SqlDialect, TablePageRequest, TriggerDefinition,
};
use juiz_db::{CheckedStatement, Connection};
use juiz_session::{DatabaseSession, SessionHealth, session_access_sql};
use juiz_sql::SqlCompletionCatalog;
use juiz_store::{ColumnLayout, ColumnLayoutStore, ConnectionProfile, PinnedTableStore, SafeMode};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, trf};
use crate::runtime;
use crate::settings::Settings;
use crate::table_editor::{GridCell, GridSnapshot, TableEditor};

static NEXT_WORKSPACE_ID: AtomicU64 = AtomicU64::new(1);
const RECONNECT_DELAYS: [u64; 5] = [2, 5, 10, 20, 30];
const HEALTH_INTERVAL: Duration = Duration::from_secs(30);

/// Which view the center of a workspace shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CenterView {
    Table,
    Sql,
}

/// Data or structure of the open table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentMode {
    Data,
    Structure,
}

/// How the filter bar builds its WHERE clause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterMode {
    Conditions,
    WhereClause,
}

/// The parts of the structure view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureSection {
    Columns,
    Indexes,
    ForeignKeys,
    Triggers,
}

/// Indexes, foreign keys and triggers of the open table, loaded with the structure view.
#[derive(Clone, Debug, Default)]
pub struct StructureDetails {
    pub indexes: Vec<IndexDefinition>,
    pub foreign_keys: Vec<ForeignKeyDefinition>,
    pub triggers: Vec<TriggerDefinition>,
    pub is_loaded: bool,
}

/// A structure change and the statements it runs, shown before they run.
#[derive(Clone, Debug)]
pub struct SchemaChangePreview {
    pub statements: Vec<String>,
}

/// Whether the workspace's session reaches the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    Connected,
    /// The connection was lost and Juiz is not trying again, with the reason.
    Lost(String),
    /// Juiz is opening a new session. The attempt counts from 1.
    Reconnecting(usize),
}

/// What to do with uncommitted edits before they would be lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingDecision {
    Commit,
    Discard,
    Cancel,
}

/// One workspace: a connection's session with its sidebar, open table, page of rows and query tabs.
pub struct Workspace {
    id: u64,
    window: AnyWindowHandle,
    session: Arc<DatabaseSession>,
    password: Option<String>,
    ssh_password: Option<String>,
    safe_mode_override: Option<SafeMode>,
    is_changing_safe_mode: bool,
    is_closed: bool,

    databases: Vec<String>,
    current_database: Option<String>,
    schemas: Vec<String>,
    current_schema: Option<String>,
    objects: Vec<SchemaObject>,
    pub object_search: String,
    pub selected_object_id: Option<String>,

    opened_object: Option<SchemaObject>,
    columns: Vec<ColumnDefinition>,
    page: QueryResult,
    page_revision: u64,
    page_index: usize,
    page_size: usize,
    sort: Option<ColumnSort>,
    applied_filter: RowFilter,
    exact_count: Option<i64>,
    definition: Option<String>,
    pub selected_row: Option<usize>,
    pub content_mode: ContentMode,
    pub is_filter_bar_requested: bool,
    pub filter_mode: FilterMode,
    pub filter_conditions: Vec<ColumnFilter>,
    pub raw_where: String,
    pub structure_section: StructureSection,
    structure_details: StructureDetails,
    schema_change_preview: Option<SchemaChangePreview>,
    is_applying_schema_change: bool,
    is_committing: bool,

    is_loading: bool,
    error_message: Option<String>,
    pub center: CenterView,
    pub editor: TableEditor,
    pub grid_selected_rows: BTreeSet<usize>,
    pub grid_selected_cells: Vec<GridCell>,
    completion_catalog: SqlCompletionCatalog,
    primary_key_cache: Option<BTreeMap<String, Vec<String>>>,
    catalog_source: Option<(usize, String)>,

    generation: u64,
    connection_state: ConnectionState,
    is_checking_health: bool,
    pub transfer_started_at: Option<Instant>,
    health_task: Option<Task<()>>,
    reconnect_task: Option<Task<()>>,
    catalog_task: Option<Task<()>>,
}

/// Something about the workspace that other parts of the window react to.
#[derive(Clone, Debug)]
pub enum WorkspaceEvent {
    /// The session was replaced after a reconnect or a database switch; query tabs reconnect on their next run.
    SessionReplaced,
    /// The open table, its page or pending edits changed.
    PageChanged,
    /// The completion catalog was read again.
    CatalogChanged,
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

impl Workspace {
    pub fn new(session: Arc<DatabaseSession>, password: Option<String>, ssh_password: Option<String>, window: AnyWindowHandle, cx: &mut Context<Self>) -> Self {
        let page_size = Settings::get(cx).table_page_size;
        Self {
            id: NEXT_WORKSPACE_ID.fetch_add(1, Ordering::Relaxed),
            window,
            session,
            password,
            ssh_password,
            safe_mode_override: None,
            is_changing_safe_mode: false,
            is_closed: false,
            databases: Vec::new(),
            current_database: None,
            schemas: Vec::new(),
            current_schema: None,
            objects: Vec::new(),
            object_search: String::new(),
            selected_object_id: None,
            opened_object: None,
            columns: Vec::new(),
            page: QueryResult::default(),
            page_revision: 0,
            page_index: 0,
            page_size,
            sort: None,
            applied_filter: RowFilter::None,
            exact_count: None,
            definition: None,
            selected_row: None,
            content_mode: ContentMode::Data,
            is_filter_bar_requested: false,
            filter_mode: FilterMode::Conditions,
            filter_conditions: Vec::new(),
            raw_where: String::new(),
            structure_section: StructureSection::Columns,
            structure_details: StructureDetails::default(),
            schema_change_preview: None,
            is_applying_schema_change: false,
            is_committing: false,
            is_loading: false,
            error_message: None,
            center: CenterView::Table,
            editor: TableEditor::default(),
            grid_selected_rows: BTreeSet::new(),
            grid_selected_cells: Vec::new(),
            completion_catalog: SqlCompletionCatalog::default(),
            primary_key_cache: None,
            catalog_source: None,
            generation: 0,
            connection_state: ConnectionState::Connected,
            is_checking_health: false,
            transfer_started_at: None,
            health_task: None,
            reconnect_task: None,
            catalog_task: None,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn window(&self) -> AnyWindowHandle {
        self.window
    }

    pub fn session(&self) -> &Arc<DatabaseSession> {
        &self.session
    }

    pub fn connection(&self) -> &Connection {
        self.session.connection()
    }

    pub fn profile(&self) -> &ConnectionProfile {
        self.session.profile()
    }

    pub fn kind(&self) -> DatabaseKind {
        self.profile().kind
    }

    pub fn dialect(&self) -> SqlDialect {
        self.connection().dialect()
    }

    /// The database password, for dump and restore clients and for the query tabs' own connections.
    pub fn password(&self) -> Option<String> {
        self.password.clone()
    }

    pub fn safe_mode(&self) -> SafeMode {
        self.safe_mode_override.unwrap_or(self.profile().safe_mode)
    }

    pub fn is_changing_safe_mode(&self) -> bool {
        self.is_changing_safe_mode
    }

    pub fn databases(&self) -> &[String] {
        &self.databases
    }

    pub fn current_database(&self) -> Option<&str> {
        self.current_database.as_deref()
    }

    pub fn schemas(&self) -> &[String] {
        &self.schemas
    }

    pub fn current_schema(&self) -> Option<&str> {
        self.current_schema.as_deref()
    }

    /// The database shown in the connection button and used in confirmations.
    pub fn database_name(&self) -> String {
        self.current_database.clone().or_else(|| self.profile().database.clone()).unwrap_or_default()
    }

    /// What confirmations on production ask for: the database, or the host when none is selected.
    pub fn confirmation_name(&self) -> String {
        crate::confirm::name_to_type(&self.database_name(), self.profile())
    }

    /// The schema whose objects the sidebar lists: the database on MySQL, the schema on PostgreSQL.
    pub fn browsing_schema(&self) -> Option<String> {
        match self.kind() {
            DatabaseKind::MySql => self.current_database.clone(),
            DatabaseKind::PostgreSql => self.current_schema.clone(),
        }
    }

    pub fn objects(&self) -> &[SchemaObject] {
        &self.objects
    }

    /// Objects of one kind that match the sidebar search.
    pub fn visible_objects(&self, kind: SchemaObjectKind) -> Vec<&SchemaObject> {
        let search = self.object_search.trim().to_lowercase();
        self.objects.iter().filter(|object| object.kind == kind && (search.is_empty() || object.name.to_lowercase().contains(&search))).collect()
    }

    pub fn opened_object(&self) -> Option<&SchemaObject> {
        self.opened_object.as_ref()
    }

    pub fn columns(&self) -> &[ColumnDefinition] {
        &self.columns
    }

    pub fn page(&self) -> &QueryResult {
        &self.page
    }

    /// Goes up whenever a new page arrives, so grids know to scroll back to the top.
    pub fn page_revision(&self) -> u64 {
        self.page_revision
    }

    pub fn page_index(&self) -> usize {
        self.page_index
    }

    pub fn page_size(&self) -> usize {
        self.page_size
    }

    pub fn sort(&self) -> Option<&ColumnSort> {
        self.sort.as_ref()
    }

    pub fn applied_filter(&self) -> &RowFilter {
        &self.applied_filter
    }

    pub fn definition(&self) -> Option<&str> {
        self.definition.as_deref()
    }

    pub fn structure_details(&self) -> &StructureDetails {
        &self.structure_details
    }

    pub fn schema_change_preview(&self) -> Option<&SchemaChangePreview> {
        self.schema_change_preview.as_ref()
    }

    pub fn is_applying_schema_change(&self) -> bool {
        self.is_applying_schema_change
    }

    pub fn is_committing(&self) -> bool {
        self.is_committing
    }

    pub fn is_loading(&self) -> bool {
        self.is_loading
    }

    pub fn error_message(&self) -> Option<&str> {
        self.error_message.as_deref()
    }

    pub fn set_error(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        self.error_message = message;
        cx.notify();
    }

    pub fn connection_state(&self) -> &ConnectionState {
        &self.connection_state
    }

    pub fn completion_catalog(&self) -> &SqlCompletionCatalog {
        &self.completion_catalog
    }

    pub fn is_mariadb(&self) -> bool {
        self.connection().is_mariadb()
    }

    /// The page with pending edits applied, as the grid shows it.
    pub fn grid(&self) -> GridSnapshot {
        self.editor.snapshot(&self.page)
    }

    /// The catalog type for a page column, falling back to the type the driver reported.
    pub fn type_name(&self, column_index: usize) -> String {
        let Some(column) = self.page.columns.get(column_index) else {
            return String::new();
        };
        self.columns.iter().find(|definition| definition.name == column.name).map(|definition| definition.type_name.clone()).unwrap_or_else(|| column.type_name.clone())
    }

    pub fn key_columns(&self) -> HashSet<String> {
        self.columns.iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect()
    }

    pub fn has_next_page(&self) -> bool {
        self.page.rows.len() == self.page_size
    }

    pub fn has_previous_page(&self) -> bool {
        self.page_index > 0
    }

    pub fn is_filter_bar_visible(&self) -> bool {
        self.is_filter_bar_requested || self.applied_filter != RowFilter::None
    }

    /// How many conditions the applied filter has, for the filter button's badge.
    pub fn applied_filter_count(&self) -> usize {
        match &self.applied_filter {
            RowFilter::None => 0,
            RowFilter::Conditions(conditions) => conditions.len(),
            RowFilter::RawWhere(_) => 1,
        }
    }

    /// The number of rows the table holds: exact when counted, otherwise the catalog's estimate when no filter applies.
    pub fn known_row_count(&self) -> Option<(i64, bool)> {
        if let Some(count) = self.exact_count {
            return Some((count, true));
        }
        match (&self.applied_filter, self.opened_object.as_ref().and_then(|object| object.estimated_rows)) {
            (RowFilter::None, Some(estimate)) if estimate > 0 => Some((estimate, false)),
            _ => None,
        }
    }

    /// The page count when the row count is known.
    pub fn page_count(&self) -> Option<usize> {
        let (count, _) = self.known_row_count()?;
        let size = self.page_size.max(1) as i64;
        Some(((count + size - 1) / size).max(1) as usize)
    }

    /// Uncommitted edits of the open table.
    pub fn pending_count(&self) -> usize {
        self.editor.pending_count()
    }

    /// "4 changes to orders (2 changed, 1 added, 1 deleted) are written in one transaction."
    pub fn change_summary(&self) -> Option<SharedString> {
        let changes = self.editor.changes()?;
        let table = self.opened_object.as_ref()?.name.clone();
        Some(describe_changes(changes, &table))
    }

    /// The statements a commit would run, wrapped in BEGIN and COMMIT, for the review sheet.
    pub fn change_preview_sql(&self) -> String {
        let Some(changes) = self.editor.changes() else {
            return String::new();
        };
        transaction_sql(&changes.statements(&self.dialect()).into_iter().map(|statement| statement.sql).collect::<Vec<_>>())
    }

    /// The listed schema as column layouts and pinned tables are kept under: the database and schema on PostgreSQL,
    /// the database on MySQL.
    fn stored_namespace(&self) -> String {
        match self.kind() {
            DatabaseKind::PostgreSql => format!("{}/{}", self.current_database.as_deref().unwrap_or(""), self.current_schema.as_deref().unwrap_or("")),
            DatabaseKind::MySql => self.current_database.clone().unwrap_or_default(),
        }
    }

    /// Where the open table's column order, widths and hidden columns are remembered.
    pub fn column_layout_key(&self) -> Option<String> {
        let object = self.opened_object.as_ref().filter(|object| object.holds_rows())?;
        Some(ColumnLayoutStore::key(self.profile().id, Some(&self.stored_namespace()), &object.name))
    }

    pub fn column_layout(&self, cx: &App) -> Option<ColumnLayout> {
        let key = self.column_layout_key()?;
        AppState::get(cx).layouts.layout(&key)
    }

    pub fn save_column_layout(&mut self, layout: ColumnLayout, cx: &mut Context<Self>) {
        let Some(key) = self.column_layout_key() else {
            return;
        };
        if let Err(error) = AppState::get(cx).layouts.set_layout(layout, &key) {
            self.set_error(Some(trf("Could not save the column layout: %@", &[&error]).to_string()), cx);
        }
    }

    /// The tables pinned to the top of the sidebar in the listed schema.
    pub fn pinned_tables(&self, cx: &App) -> BTreeSet<String> {
        AppState::get(cx).pins.pinned(&PinnedTableStore::key(self.profile().id, &self.stored_namespace()))
    }

    /// Pins `table` to the top of the sidebar, or takes its pin away.
    pub fn set_pinned(&mut self, table: &str, pinned: bool, cx: &mut Context<Self>) {
        let mut tables = self.pinned_tables(cx);
        if pinned {
            tables.insert(table.to_string());
        } else {
            tables.remove(table);
        }
        self.save_pinned_tables(tables, cx);
        cx.notify();
    }

    fn save_pinned_tables(&mut self, tables: BTreeSet<String>, cx: &mut Context<Self>) {
        let key = PinnedTableStore::key(self.profile().id, &self.stored_namespace());
        if let Err(error) = AppState::get(cx).pins.set_pinned(tables, &key) {
            self.set_error(Some(trf("Could not save the pinned tables: %@", &[&error]).to_string()), cx);
        }
    }

    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// Runs `work` on the database runtime while the workspace shows that it is loading, then hands the
    /// result to `apply`. Errors are shown in the workspace; a lost connection starts a health check.
    fn perform<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl Future<Output = Result<T, DatabaseError>> + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) -> Task<bool> {
        self.is_loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = runtime::spawn(work).await;
            this.update(cx, |this, cx| {
                this.is_loading = false;
                let succeeded = match outcome {
                    Some(Ok(value)) => {
                        this.error_message = None;
                        apply(this, value, cx);
                        true
                    }
                    Some(Err(error)) => {
                        crate::trace::mark("workspace: request failed");
                        let lost = error.kind == ErrorKind::ConnectionFailed;
                        this.error_message = Some(tr(&error.to_string()).to_string());
                        if lost {
                            this.check_connection(cx);
                        }
                        false
                    }
                    None => false,
                };
                cx.notify();
                succeeded
            })
            .unwrap_or(false)
        })
    }

    /// Reads databases and schemas, then the sidebar's objects. Starts the periodic health checks.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.start_health_checks(cx);
        let connection = self.connection().clone();
        let kind = self.kind();
        let loading = self.perform(
            cx,
            async move {
                let databases = connection.databases().await?;
                let current = connection.current_database().await?;
                let schemas = if kind == DatabaseKind::PostgreSql { connection.schemas().await? } else { Vec::new() };
                Ok((databases, current, schemas))
            },
            |this, (databases, current, schemas), _| {
                this.current_database = current.or_else(|| databases.first().cloned());
                this.databases = databases;
                if this.kind() == DatabaseKind::PostgreSql {
                    this.current_schema = if schemas.iter().any(|schema| schema == "public") { Some("public".into()) } else { schemas.first().cloned() };
                }
                this.schemas = schemas;
            },
        );
        cx.spawn(async move |this, cx| {
            loading.await;
            let _ = this.update(cx, |this, cx| this.reload_objects(cx));
        })
        .detach();
    }

    pub fn select_database(&mut self, name: String, cx: &mut Context<Self>) {
        if self.current_database.as_deref() == Some(name.as_str()) {
            return;
        }
        let settle = self.settle_pending_changes(cx);
        cx.spawn(async move |this, cx| {
            if !settle.await {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.kind() == DatabaseKind::MySql {
                    this.current_database = Some(name);
                    this.reload_objects(cx);
                } else {
                    this.switch_postgres_database(name, cx);
                }
            });
        })
        .detach();
    }

    /// PostgreSQL connections belong to one database, so another database needs a new session.
    fn switch_postgres_database(&mut self, name: String, cx: &mut Context<Self>) {
        let mut profile = self.profile().clone();
        profile.database = Some(name);
        let password = self.password.clone();
        let ssh_password = self.ssh_password.clone();
        let window = self.window;
        self.is_loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let opened = crate::coordinator::open_session(profile, password, ssh_password, window, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.is_loading = false;
                match opened {
                    Ok(Some(replacement)) => {
                        this.replace_session(replacement, cx);
                        this.start(cx);
                    }
                    Ok(None) => {}
                    Err(error) => this.error_message = Some(tr(&error.to_string()).to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts a new session in place of the current one and closes the old one.
    fn replace_session(&mut self, replacement: Arc<DatabaseSession>, cx: &mut Context<Self>) {
        let previous = std::mem::replace(&mut self.session, replacement);
        let override_differs = self.safe_mode_override.is_some() && (self.safe_mode() == SafeMode::ReadOnly) != (self.profile().safe_mode == SafeMode::ReadOnly);
        if override_differs {
            let session = self.session.clone();
            let is_read_only = self.safe_mode() == SafeMode::ReadOnly;
            let sql = session_access_sql(self.kind(), is_read_only);
            cx.spawn(async move |this, cx| {
                let outcome = runtime::spawn(async move {
                    let outcome = session.connection().execute(&sql).await;
                    if outcome.is_err() && is_read_only {
                        session.close().await;
                    }
                    outcome
                })
                .await;
                if let Some(Err(error)) = outcome {
                    let _ = this.update(cx, |this, cx| {
                        this.error_message = Some(trf("Could not change safe mode: %@", &[&error]).to_string());
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        runtime::handle().spawn(async move { previous.close().await });
        cx.emit(WorkspaceEvent::SessionReplaced);
    }

    pub fn select_schema(&mut self, name: String, cx: &mut Context<Self>) {
        if self.current_schema.as_deref() == Some(name.as_str()) {
            return;
        }
        let settle = self.settle_pending_changes(cx);
        cx.spawn(async move |this, cx| {
            if settle.await {
                let _ = this.update(cx, |this, cx| {
                    this.current_schema = Some(name);
                    this.reload_objects(cx);
                });
            }
        })
        .detach();
    }

    pub fn reload_objects(&mut self, cx: &mut Context<Self>) {
        self.clear_opened_object(cx);
        self.load_object_list(cx).detach();
    }

    /// Reads the sidebar's objects and the completion catalog again, keeping the open table if it still exists.
    pub fn reload_schema(&mut self, cx: &mut Context<Self>) {
        let settle = self.settle_pending_changes(cx);
        cx.spawn(async move |this, cx| {
            if !settle.await {
                return;
            }
            let Ok(loading) = this.update(cx, |this, cx| this.load_object_list(cx)) else {
                return;
            };
            loading.await;
            let _ = this.update(cx, |this, cx| {
                let Some(opened) = this.opened_object.clone() else {
                    return;
                };
                if !this.objects.iter().any(|object| object.id() == opened.id()) {
                    this.clear_opened_object(cx);
                    this.selected_object_id = None;
                } else if opened.holds_rows() {
                    this.reload_columns(cx);
                }
            });
        })
        .detach();
    }

    /// The statement that makes unqualified names resolve to the schema chosen in the sidebar.
    pub fn namespace_sql(&self, schema: &str) -> String {
        let dialect = self.dialect();
        match self.kind() {
            DatabaseKind::MySql => format!("USE {}", dialect.quote_identifier(schema)),
            DatabaseKind::PostgreSql => {
                if schema == "public" {
                    format!("SET search_path TO {}", dialect.quote_identifier(schema))
                } else {
                    format!("SET search_path TO {}, public", dialect.quote_identifier(schema))
                }
            }
        }
    }

    fn load_object_list(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        let Some(schema) = self.browsing_schema() else {
            self.objects.clear();
            cx.notify();
            return Task::ready(true);
        };
        crate::trace::mark("objects: list requested");
        let connection = self.connection().clone();
        let namespace_sql = self.namespace_sql(&schema);
        let loading_schema = schema.clone();
        self.perform(
            cx,
            async move {
                connection.execute(&namespace_sql).await?;
                connection.objects(&loading_schema).await
            },
            move |this, objects, cx| {
                crate::trace::mark("objects listed");
                crate::trace::mark_next_frame(this.window, "objects drawn", cx);
                this.objects = objects;
                let tables: Vec<String> = this.objects.iter().filter(|object| object.holds_rows()).map(|object| object.name.clone()).collect();
                let session_key = Arc::as_ptr(&this.session) as *const () as usize;
                if this.catalog_source.as_ref().is_some_and(|(source, source_schema)| *source == session_key && *source_schema == schema) {
                    this.completion_catalog.tables = tables.clone();
                } else {
                    this.completion_catalog = SqlCompletionCatalog { tables: tables.clone(), ..SqlCompletionCatalog::default() };
                }
                cx.emit(WorkspaceEvent::CatalogChanged);
                this.load_catalog(schema, tables, cx);
            },
        )
    }

    /// Reads every table's columns, foreign keys and primary keys on a short-lived connection of its own,
    /// so the sidebar and the open table do not wait behind catalog queries.
    fn load_catalog(&mut self, schema: String, tables: Vec<String>, cx: &mut Context<Self>) {
        self.primary_key_cache = None;
        let session = self.session.clone();
        let password = self.password.clone();
        let session_key = Arc::as_ptr(&session) as *const () as usize;
        let reading_schema = schema.clone();
        self.catalog_task = Some(cx.spawn(async move |this, cx| {
            let read = runtime::spawn(async move {
                let separate = session.open_connection(password, Some(true)).await.ok();
                let connection = separate.clone().unwrap_or_else(|| session.connection().clone());
                let columns = connection.column_names(&reading_schema).await.ok();
                let foreign_keys = connection.foreign_keys_in_schema(&reading_schema).await.unwrap_or_default();
                let primary_keys = connection.primary_keys(&reading_schema).await.ok();
                if let Some(separate) = separate {
                    let _ = separate.close().await;
                }
                (columns, foreign_keys, primary_keys)
            })
            .await;
            let Some((columns, foreign_keys, primary_keys)) = read else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let current_key = Arc::as_ptr(&this.session) as *const () as usize;
                if current_key != session_key || this.browsing_schema().as_deref() != Some(schema.as_str()) {
                    return;
                }
                this.completion_catalog = SqlCompletionCatalog { tables, columns_by_table: columns.unwrap_or_default(), foreign_keys };
                this.catalog_source = Some((session_key, schema));
                this.primary_key_cache = primary_keys;
                cx.emit(WorkspaceEvent::CatalogChanged);
                cx.notify();
            });
        }));
    }

    /// Opens the object chosen in the sidebar: rows for tables and views, the definition for routines.
    pub fn open_object(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(object) = self.objects.iter().find(|object| object.id() == id).cloned() else {
            return;
        };
        if self.opened_object.as_ref() == Some(&object) {
            return;
        }
        crate::trace::mark("table: open requested");
        let previous = self.selected_object_id.replace(id);
        let settle = self.settle_pending_changes(cx);
        cx.spawn(async move |this, cx| {
            if !settle.await {
                let _ = this.update(cx, |this, cx| {
                    this.selected_object_id = previous;
                    cx.notify();
                });
                return;
            }
            let _ = this.update(cx, |this, cx| this.open_resolved(object, cx));
        })
        .detach();
    }

    fn open_resolved(&mut self, object: SchemaObject, cx: &mut Context<Self>) {
        self.clear_opened_object(cx);
        self.opened_object = Some(object.clone());
        let token = self.next_generation();
        if !object.holds_rows() {
            self.load_definition(token, cx);
            return;
        }
        let connection = self.connection().clone();
        let table = object.table_reference();
        let columns_known_from_cache = self.primary_key_cache.is_some();
        let loading_columns = self.perform(cx, async move { connection.columns(&table).await }, move |this, columns, cx| {
            if this.opened_object.as_ref() != Some(&object) {
                return;
            }
            crate::trace::mark("table: columns loaded");
            this.columns = columns;
            this.reset_editor(cx);
        });
        if columns_known_from_cache {
            loading_columns.detach();
            self.load_page(cx);
        } else {
            cx.spawn(async move |this, cx| {
                loading_columns.await;
                let _ = this.update(cx, |this, cx| {
                    if this.generation == token {
                        this.load_page(cx);
                    }
                });
            })
            .detach();
        }
    }

    fn reset_editor(&mut self, cx: &mut Context<Self>) {
        let read_only = self.safe_mode() == SafeMode::ReadOnly;
        self.editor.reset(self.opened_object.as_ref(), &self.columns, read_only, &HashSet::new());
        cx.emit(WorkspaceEvent::PageChanged);
        cx.notify();
    }

    pub fn show_structure(&mut self, cx: &mut Context<Self>) {
        self.content_mode = ContentMode::Structure;
        if self.opened_object.as_ref().is_some_and(|object| object.kind == SchemaObjectKind::View) && self.definition.is_none() {
            let token = self.generation;
            self.load_definition(token, cx);
        }
        if !self.structure_details.is_loaded {
            self.load_structure_details(cx);
        }
        cx.notify();
    }

    pub fn show_data(&mut self, cx: &mut Context<Self>) {
        self.content_mode = ContentMode::Data;
        cx.notify();
    }

    /// Reads the open table's columns again after its structure changed, and starts editing afresh.
    pub fn reload_columns(&mut self, cx: &mut Context<Self>) {
        let Some(object) = self.opened_object.clone().filter(SchemaObject::holds_rows) else {
            return;
        };
        let connection = self.connection().clone();
        let table = object.table_reference();
        let loading = self.perform(cx, async move { connection.columns(&table).await }, move |this, columns, cx| {
            this.completion_catalog.columns_by_table.insert(object.name.clone(), columns.iter().map(|column| column.name.clone()).collect());
            if let Some(cache) = this.primary_key_cache.as_mut() {
                cache.insert(object.name.clone(), columns.iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect());
            }
            this.columns = columns;
            this.reset_editor(cx);
        });
        cx.spawn(async move |this, cx| {
            loading.await;
            let _ = this.update(cx, |this, cx| this.load_page(cx));
        })
        .detach();
    }

    fn load_definition(&mut self, token: u64, cx: &mut Context<Self>) {
        let Some(object) = self.opened_object.clone() else {
            return;
        };
        let connection = self.connection().clone();
        self.perform(cx, async move { connection.definition(&object).await }, move |this, text, _| {
            if token != this.generation {
                return;
            }
            this.definition = Some(text.unwrap_or_else(|| tr("The server did not return a definition. The user may lack the privilege to read it.").to_string()));
        })
        .detach();
    }

    fn clear_opened_object(&mut self, cx: &mut Context<Self>) {
        self.next_generation();
        self.opened_object = None;
        self.columns.clear();
        self.page = QueryResult::default();
        self.page_revision += 1;
        self.page_index = 0;
        self.sort = None;
        self.applied_filter = RowFilter::None;
        self.filter_conditions.clear();
        self.raw_where.clear();
        self.is_filter_bar_requested = false;
        self.exact_count = None;
        self.definition = None;
        self.structure_details = StructureDetails::default();
        self.schema_change_preview = None;
        self.selected_row = None;
        self.grid_selected_rows.clear();
        self.grid_selected_cells.clear();
        self.content_mode = ContentMode::Data;
        self.error_message = None;
        self.reset_editor(cx);
    }

    pub fn load_page(&mut self, cx: &mut Context<Self>) {
        let Some(object) = self.opened_object.clone().filter(SchemaObject::holds_rows) else {
            return;
        };
        crate::trace::mark("table: rows requested");
        let configured = Settings::get(cx).table_page_size;
        if configured != self.page_size {
            self.page_size = configured;
            self.page_index = 0;
        }
        let token = self.next_generation();
        let fallback_order = if self.columns.is_empty() {
            self.primary_key_cache.as_ref().and_then(|cache| cache.get(&object.name)).cloned().unwrap_or_default()
        } else {
            self.columns.iter().filter(|column| column.is_primary_key).map(|column| column.name.clone()).collect()
        };
        let request = TablePageRequest {
            table: object.table_reference(),
            filter: self.applied_filter.clone(),
            sort: self.sort.clone(),
            fallback_order,
            limit: self.page_size,
            offset: self.page_index * self.page_size,
        };
        let connection = self.connection().clone();
        self.perform(cx, async move { connection.fetch_page(&request).await }, move |this, page, cx| {
            if token != this.generation {
                return;
            }
            crate::trace::mark("table: rows loaded");
            crate::trace::mark_next_frame(this.window, "table: rows drawn", cx);
            this.page = page;
            this.page_revision += 1;
            this.selected_row = None;
            this.grid_selected_rows.clear();
            this.grid_selected_cells.clear();
            cx.emit(WorkspaceEvent::PageChanged);
        })
        .detach();
    }

    /// Runs `then` after pending edits are settled, unless the user cancels.
    fn after_settling(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        let settle = self.settle_pending_changes(cx);
        cx.spawn(async move |this, cx| {
            if settle.await {
                let _ = this.update(cx, then);
            }
        })
        .detach();
    }

    pub fn cycle_sort(&mut self, column: String, cx: &mut Context<Self>) {
        crate::trace::mark("table: sort requested");
        self.after_settling(cx, move |this, cx| {
            this.sort = match &this.sort {
                Some(sort) if sort.column == column && sort.ascending => Some(ColumnSort { column, ascending: false }),
                Some(sort) if sort.column == column => None,
                _ => Some(ColumnSort { column, ascending: true }),
            };
            this.page_index = 0;
            this.load_page(cx);
        });
    }

    pub fn apply_filter(&mut self, cx: &mut Context<Self>) {
        crate::trace::mark("table: filter requested");
        self.after_settling(cx, |this, cx| {
            this.applied_filter = match this.filter_mode {
                FilterMode::Conditions => {
                    let usable: Vec<ColumnFilter> = this
                        .filter_conditions
                        .iter()
                        .filter(|condition| !condition.column.is_empty() && (!condition.comparison.needs_value() || !condition.value.is_empty()))
                        .cloned()
                        .collect();
                    if usable.is_empty() { RowFilter::None } else { RowFilter::Conditions(usable) }
                }
                FilterMode::WhereClause => {
                    let trimmed = this.raw_where.trim();
                    if trimmed.is_empty() { RowFilter::None } else { RowFilter::RawWhere(trimmed.to_string()) }
                }
            };
            this.page_index = 0;
            this.exact_count = None;
            this.load_page(cx);
        });
    }

    pub fn clear_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_conditions.clear();
        self.raw_where.clear();
        self.apply_filter(cx);
    }

    pub fn add_condition(&mut self, cx: &mut Context<Self>) {
        let column = self.columns.first().map(|column| column.name.clone()).or_else(|| self.page.columns.first().map(|column| column.name.clone())).unwrap_or_default();
        self.filter_conditions.push(ColumnFilter::new(column, FilterOperator::Equals, ""));
        self.is_filter_bar_requested = true;
        cx.notify();
    }

    pub fn remove_condition(&mut self, id: u64, cx: &mut Context<Self>) {
        self.filter_conditions.retain(|condition| condition.id != id);
        cx.notify();
    }

    pub fn next_page(&mut self, cx: &mut Context<Self>) {
        if !self.has_next_page() {
            return;
        }
        crate::trace::mark("table: next page requested");
        self.after_settling(cx, |this, cx| {
            this.page_index += 1;
            this.load_page(cx);
        });
    }

    pub fn previous_page(&mut self, cx: &mut Context<Self>) {
        if !self.has_previous_page() {
            return;
        }
        crate::trace::mark("table: previous page requested");
        self.after_settling(cx, |this, cx| {
            this.page_index -= 1;
            this.load_page(cx);
        });
    }

    /// Reloads the page after rows were written outside the grid's own edits.
    pub fn reload_after_write(&mut self, cx: &mut Context<Self>) {
        self.exact_count = None;
        self.load_page(cx);
    }

    pub fn count_exactly(&mut self, cx: &mut Context<Self>) {
        let Some(object) = self.opened_object.clone().filter(SchemaObject::holds_rows) else {
            return;
        };
        let filter = self.applied_filter.clone();
        let connection = self.connection().clone();
        let table = object.table_reference();
        let counting_filter = filter.clone();
        self.perform(cx, async move { connection.count_rows(&table, &counting_filter).await }, move |this, count, _| {
            if this.opened_object.as_ref() == Some(&object) && this.applied_filter == filter {
                this.exact_count = Some(count);
            }
        })
        .detach();
    }

    /// Changes a cell of the table grid.
    pub fn edit(&mut self, cell: GridCell, value: EditedValue, cx: &mut Context<Self>) {
        let snapshot = self.grid();
        self.editor.set_value(value, cell, &snapshot, &self.page);
        self.edited(cx);
    }

    /// Sets every selected cell that can be edited to `value`.
    pub fn set_selected_cells(&mut self, value: EditedValue, cx: &mut Context<Self>) {
        let cells = self.grid_selected_cells.clone();
        for cell in cells {
            let snapshot = self.grid();
            if self.editor.can_edit(cell, &snapshot) {
                self.editor.set_value(value.clone(), cell, &snapshot, &self.page);
            }
        }
        self.edited(cx);
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        let rows = self.grid().result.rows.len();
        if self.selected_row.is_some_and(|row| row >= rows) {
            self.selected_row = None;
        }
        cx.emit(WorkspaceEvent::PageChanged);
        cx.notify();
    }

    pub fn insert_row(&mut self, cx: &mut Context<Self>) {
        self.editor.insert_row();
        self.selected_row = self.grid().result.rows.len().checked_sub(1);
        self.edited(cx);
    }

    pub fn duplicate_rows(&mut self, rows: &BTreeSet<usize>, cx: &mut Context<Self>) {
        let snapshot = self.grid();
        self.editor.duplicate_rows(rows, &snapshot);
        self.selected_row = self.grid().result.rows.len().checked_sub(1);
        self.edited(cx);
    }

    pub fn delete_rows(&mut self, rows: &BTreeSet<usize>, cx: &mut Context<Self>) {
        let snapshot = self.grid();
        self.editor.delete_rows(rows, &snapshot);
        self.edited(cx);
    }

    pub fn restore_rows(&mut self, rows: &BTreeSet<usize>, cx: &mut Context<Self>) {
        let snapshot = self.grid();
        self.editor.restore_rows(rows, &snapshot);
        self.edited(cx);
    }

    pub fn discard_changes(&mut self, cx: &mut Context<Self>) {
        self.editor.discard();
        self.edited(cx);
    }

    pub fn undo_edit(&mut self, cx: &mut Context<Self>) {
        self.editor.undo();
        self.edited(cx);
    }

    pub fn redo_edit(&mut self, cx: &mut Context<Self>) {
        self.editor.redo();
        self.edited(cx);
    }

    /// Writes pending edits in one transaction and reloads the page. Resolves to `false` if nothing was written.
    /// `reviewed` means the user already confirmed the SQL in the review sheet, so "Confirm writes" does not ask again.
    pub fn commit_changes(&mut self, reviewed: bool, cx: &mut Context<Self>) -> Task<bool> {
        let Some(changes) = self.editor.changes().filter(|changes| !changes.is_empty()).cloned() else {
            return Task::ready(true);
        };
        let statements = changes.statements(&self.dialect());
        match self.safe_mode() {
            SafeMode::ReadOnly => {
                self.set_error(Some(tr("Not saved: this connection is read-only (safe mode).").to_string()), cx);
                return Task::ready(false);
            }
            SafeMode::ConfirmWrites if !reviewed => {
                let sql: Vec<String> = statements.iter().map(|statement| statement.sql.clone()).collect();
                let confirm = self.confirm_writes(&sql, cx);
                return cx.spawn(async move |this, cx| {
                    if !confirm.await {
                        return false;
                    }
                    let Ok(task) = this.update(cx, |this, cx| this.commit_changes(true, cx)) else {
                        return false;
                    };
                    task.await
                });
            }
            _ => {}
        }
        let checked: Vec<CheckedStatement> =
            statements.iter().map(|statement| CheckedStatement { sql: statement.sql.clone(), expects_single_row: statement.expects_single_row() }).collect();
        let connection = self.connection().clone();
        self.is_committing = true;
        let writing = self.perform(
            cx,
            async move { connection.apply_checked(&checked).await.map_err(juiz_db::ApplyError::into_database_error) },
            |this, (), cx| {
                this.editor.clear();
                this.exact_count = None;
                this.load_page(cx);
            },
        );
        cx.spawn(async move |this, cx| {
            let written = writing.await;
            let _ = this.update(cx, |this, cx| {
                this.is_committing = false;
                cx.notify();
            });
            written
        })
    }

    /// Asks before statements that may write run, when safe mode is "Confirm writes".
    pub fn confirm_writes(&mut self, statements: &[String], cx: &mut Context<Self>) -> Task<bool> {
        let profile = self.profile().clone();
        let database = self.database_name();
        crate::confirm::confirm_writes(statements, &profile, &database, self.window, cx)
    }

    /// Resolves uncommitted edits before the page is replaced. Resolves to `false` when the user cancels.
    pub fn settle_pending_changes(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        if !self.editor.has_changes() {
            return Task::ready(true);
        }
        let count = self.editor.pending_count();
        let message = trf("This page has uncommitted changes (%lld).", &[&count]);
        let detail = tr("Commit them before leaving this page, or discard them?");
        let answer = crate::coordinator::prompt(
            self.window,
            PromptLevel::Warning,
            message,
            Some(detail.to_string()),
            vec![PromptButton::Ok(tr("Commit")), PromptButton::Other(tr("Discard")), PromptButton::Cancel(tr("Cancel"))],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let decision = match answer.await {
                Some(0) => PendingDecision::Commit,
                Some(1) => PendingDecision::Discard,
                _ => PendingDecision::Cancel,
            };
            match decision {
                PendingDecision::Commit => {
                    let Ok(task) = this.update(cx, |this, cx| this.commit_changes(false, cx)) else {
                        return false;
                    };
                    task.await
                }
                PendingDecision::Discard => this
                    .update(cx, |this, cx| {
                        this.editor.clear();
                        cx.notify();
                        true
                    })
                    .unwrap_or(false),
                PendingDecision::Cancel => false,
            }
        })
    }

    /// Changes safe mode until the workspace closes. Pending edits are committed or discarded first,
    /// and the server session is made read-only or writable to match.
    pub fn set_safe_mode(&mut self, mode: SafeMode, cx: &mut Context<Self>) {
        if mode == self.safe_mode() || self.is_changing_safe_mode {
            return;
        }
        self.is_changing_safe_mode = true;
        cx.notify();
        let settle = self.settle_pending_changes(cx);
        cx.spawn(async move |this, cx| {
            let settled = settle.await;
            let Ok((change_access, connection, sql)) = this.update(cx, |this, _| {
                let was_read_only = this.safe_mode() == SafeMode::ReadOnly;
                let is_read_only = mode == SafeMode::ReadOnly;
                (was_read_only != is_read_only, this.connection().clone(), session_access_sql(this.kind(), is_read_only))
            }) else {
                return;
            };
            let outcome = if settled && change_access { runtime::spawn(async move { connection.execute(&sql).await.map(|_| ()) }).await } else { Some(Ok(())) };
            let _ = this.update(cx, |this, cx| {
                this.is_changing_safe_mode = false;
                if settled {
                    match outcome {
                        Some(Ok(())) => {
                            this.safe_mode_override = if mode == this.profile().safe_mode { None } else { Some(mode) };
                            this.reset_editor(cx);
                        }
                        Some(Err(error)) => this.error_message = Some(trf("Could not change safe mode: %@", &[&error]).to_string()),
                        None => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Why the open table's structure cannot be changed here, or `None` when it can.
    pub fn structure_read_only_reason(&self) -> Option<SharedString> {
        let object = self.opened_object.as_ref()?;
        if object.kind != SchemaObjectKind::Table {
            return Some(tr("Views cannot be changed here."));
        }
        if self.safe_mode() == SafeMode::ReadOnly {
            return Some(tr("This connection is read-only (safe mode)."));
        }
        None
    }

    pub fn load_structure_details(&mut self, cx: &mut Context<Self>) {
        let Some(object) = self.opened_object.clone() else {
            return;
        };
        if object.kind != SchemaObjectKind::Table {
            self.structure_details = StructureDetails { is_loaded: true, ..StructureDetails::default() };
            cx.notify();
            return;
        }
        let connection = self.connection().clone();
        let table = object.table_reference();
        self.perform(
            cx,
            async move {
                let indexes = connection.indexes(&table).await?;
                let foreign_keys = connection.foreign_keys(&table).await?;
                let triggers = connection.triggers(&table).await?;
                Ok((indexes, foreign_keys, triggers))
            },
            move |this, (indexes, foreign_keys, triggers), _| {
                if this.opened_object.as_ref() == Some(&object) {
                    this.structure_details = StructureDetails { indexes, foreign_keys, triggers, is_loaded: true };
                }
            },
        )
        .detach();
    }

    /// The SQL for the existing default of a column, for the column form.
    pub fn default_expression(&self, column: &ColumnDefinition) -> Option<String> {
        schema_change::default_expression(column, &self.dialect(), self.is_mariadb())
    }

    /// Shows the statements a structure change would run.
    pub fn preview_schema_change(&mut self, change: SchemaChange, cx: &mut Context<Self>) {
        let Some(object) = &self.opened_object else {
            return;
        };
        let statements = match change.checked_statements(&object.table_reference(), &self.dialect()) {
            Ok(statements) => statements,
            Err(UnsafeDefinition::TypeName(text)) => {
                let message = trf("The column type contains a semicolon, a comma, a comment, or an unclosed quote or parenthesis: %@", &[&text]);
                self.set_error(Some(message.to_string()), cx);
                return;
            }
            Err(UnsafeDefinition::OnUpdate(text)) => {
                let message = trf("The ON UPDATE value contains a semicolon, a comma, a comment, or an unclosed quote or parenthesis: %@", &[&text]);
                self.set_error(Some(message.to_string()), cx);
                return;
            }
        };
        if statements.is_empty() {
            self.set_error(Some(tr("Nothing to change.").to_string()), cx);
            return;
        }
        self.schema_change_preview = Some(SchemaChangePreview { statements });
        cx.notify();
    }

    pub fn cancel_schema_change(&mut self, cx: &mut Context<Self>) {
        self.schema_change_preview = None;
        cx.notify();
    }

    /// Like [`Self::apply_schema_change`], resolving to whether the statements ran, so a preview can close on success.
    pub fn run_schema_change(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        let Some(preview) = self.schema_change_preview.clone() else {
            return Task::ready(false);
        };
        if self.structure_read_only_reason().is_some() {
            return Task::ready(false);
        }
        if self.editor.has_changes() {
            self.set_error(Some(tr("Commit or discard the uncommitted row changes before changing the structure.").to_string()), cx);
            return Task::ready(false);
        }
        self.is_applying_schema_change = true;
        let connection = self.connection().clone();
        let statements = preview.statements.clone();
        let applying = self.perform(cx, async move { connection.apply(&statements).await }, |this, (), cx| {
            this.schema_change_preview = None;
            this.reload_columns(cx);
            this.load_structure_details(cx);
        });
        cx.spawn(async move |this, cx| {
            let applied = applying.await;
            let _ = this.update(cx, |this, cx| {
                this.is_applying_schema_change = false;
                cx.notify();
            });
            applied
        })
    }

    /// Renames or drops `object`, a table in the sidebar, resolving to whether the statement ran, so a preview can
    /// close on success.
    pub fn run_table_change(&mut self, object: SchemaObject, change: TableChange, cx: &mut Context<Self>) -> Task<bool> {
        if self.safe_mode() == SafeMode::ReadOnly {
            self.set_error(Some(tr("This connection is read-only (safe mode).").to_string()), cx);
            return Task::ready(false);
        }
        if self.opened_object.as_ref() == Some(&object) && self.editor.has_changes() {
            self.set_error(Some(tr("Commit or discard the uncommitted row changes before changing the structure.").to_string()), cx);
            return Task::ready(false);
        }
        self.is_applying_schema_change = true;
        let connection = self.connection().clone();
        let statements = change.statements(&object.table_reference(), &self.dialect());
        let applying = self.perform(cx, async move { connection.apply(&statements).await }, move |this, (), cx| this.table_changed(&object, &change, cx));
        cx.spawn(async move |this, cx| {
            let applied = applying.await;
            let _ = this.update(cx, |this, cx| {
                this.is_applying_schema_change = false;
                cx.notify();
            });
            applied
        })
    }

    /// After a table was renamed or dropped: its pin follows the new name or goes away, the open table closes, a
    /// renamed one opens again under its new name, and the sidebar's objects are read again.
    fn table_changed(&mut self, object: &SchemaObject, change: &TableChange, cx: &mut Context<Self>) {
        let renamed = match change {
            TableChange::Rename(name) => Some(SchemaObject { name: name.clone(), ..object.clone() }),
            TableChange::Drop => None,
        };
        let mut pinned = self.pinned_tables(cx);
        if pinned.remove(&object.name) {
            pinned.extend(renamed.as_ref().map(|renamed| renamed.name.clone()));
            self.save_pinned_tables(pinned, cx);
        }
        let was_open = self.opened_object.as_ref() == Some(object);
        if was_open {
            self.clear_opened_object(cx);
        }
        if self.selected_object_id.as_deref() == Some(object.id().as_str()) {
            self.selected_object_id = None;
        }
        let reopening = renamed.filter(|_| was_open).map(|renamed| renamed.id());
        let loading = self.load_object_list(cx);
        cx.spawn(async move |this, cx| {
            if loading.await
                && let Some(id) = reopening
            {
                let _ = this.update(cx, |this, cx| this.open_object(id, cx));
            }
        })
        .detach();
    }

    /// Checks the connection every 30 seconds while it is idle, which also keeps idle tunnels open.
    fn start_health_checks(&mut self, cx: &mut Context<Self>) {
        if self.health_task.is_some() {
            return;
        }
        self.health_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(HEALTH_INTERVAL).await;
                let Ok(closed) = this.update(cx, |this, cx| {
                    if !this.is_closed && !this.is_loading {
                        this.check_connection(cx);
                    }
                    this.is_closed
                }) else {
                    return;
                };
                if closed {
                    return;
                }
            }
        }));
    }

    /// Asks the server whether the connection still works, and starts reconnecting when it does not.
    pub fn check_connection(&mut self, cx: &mut Context<Self>) {
        if self.connection_state != ConnectionState::Connected || self.is_checking_health || self.is_closed {
            return;
        }
        self.is_checking_health = true;
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            let checked = session.clone();
            let health = runtime::spawn(async move { checked.check_health(Duration::from_secs(15)).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.is_checking_health = false;
                if let Some(SessionHealth::Lost(reason)) = health
                    && Arc::ptr_eq(&session, &this.session)
                    && !this.is_closed
                {
                    this.connection_lost(reason, cx);
                }
            });
        })
        .detach();
    }

    fn connection_lost(&mut self, reason: String, cx: &mut Context<Self>) {
        if self.connection_state != ConnectionState::Connected {
            return;
        }
        self.error_message = None;
        self.connection_state = ConnectionState::Lost(reason);
        self.reconnect_automatically(false, cx);
        cx.notify();
    }

    /// Checks the connection after the computer wakes from sleep, and tries a lost one again.
    pub fn did_wake(&mut self, cx: &mut Context<Self>) {
        match self.connection_state {
            ConnectionState::Connected => self.check_connection(cx),
            ConnectionState::Lost(_) => self.reconnect_now(cx),
            ConnectionState::Reconnecting(_) => {}
        }
    }

    /// Opens a new session now, or tries again after a lost connection when the user asks.
    pub fn reconnect_now(&mut self, cx: &mut Context<Self>) {
        if !self.is_closed {
            self.reconnect_automatically(true, cx);
        }
    }

    fn reconnect_automatically(&mut self, start_immediately: bool, cx: &mut Context<Self>) {
        self.reconnect_task = Some(cx.spawn(async move |this, cx| {
            for (index, delay) in RECONNECT_DELAYS.iter().enumerate() {
                if index > 0 || !start_immediately {
                    cx.background_executor().timer(Duration::from_secs(*delay)).await;
                }
                let Ok(Some((profile, password, ssh_password, window))) = this.update(cx, |this, cx| {
                    if this.is_closed {
                        return None;
                    }
                    this.connection_state = ConnectionState::Reconnecting(index + 1);
                    cx.notify();
                    let mut profile = this.profile().clone();
                    profile.database = Some(this.database_name()).filter(|name| !name.is_empty()).or(profile.database);
                    Some((profile, this.password.clone(), this.ssh_password.clone(), this.window))
                }) else {
                    return;
                };
                let opened = crate::coordinator::open_session(profile, password, ssh_password, window, cx).await;
                let replacement = match opened {
                    Ok(Some(replacement)) => replacement,
                    Ok(None) => {
                        let _ = this.update(cx, |this, cx| {
                            this.connection_state = ConnectionState::Lost(tr("The SSH host key was not trusted.").to_string());
                            cx.notify();
                        });
                        return;
                    }
                    Err(error) => {
                        let _ = this.update(cx, |this, cx| {
                            this.connection_state = ConnectionState::Lost(error.to_string());
                            cx.notify();
                        });
                        continue;
                    }
                };
                let namespace = this.update(cx, |this, _| this.browsing_schema().map(|schema| this.namespace_sql(&schema))).ok().flatten();
                if let Some(sql) = namespace {
                    let connection = replacement.connection().clone();
                    let switched = runtime::spawn(async move { connection.execute(&sql).await }).await;
                    if let Some(Err(error)) = switched {
                        let _ = this.update(cx, |this, cx| {
                            this.connection_state = ConnectionState::Lost(error.to_string());
                            cx.notify();
                        });
                        runtime::handle().spawn(async move { replacement.close().await });
                        continue;
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    if this.is_closed {
                        runtime::handle().spawn(async move { replacement.close().await });
                        return;
                    }
                    this.replace_session(replacement, cx);
                    this.connection_state = ConnectionState::Connected;
                    this.error_message = None;
                    cx.notify();
                });
                return;
            }
        }));
    }

    /// When the oldest query or transfer running in this workspace started.
    pub fn running_since(&self, _cx: &App) -> Option<Instant> {
        self.transfer_started_at
    }

    pub fn is_closed(&self) -> bool {
        self.is_closed
    }

    /// Closes every connection and the tunnel. Safe to call more than once.
    pub fn close(&mut self, cx: &mut Context<Self>) -> Task<()> {
        if self.is_closed {
            return Task::ready(());
        }
        self.is_closed = true;
        self.catalog_task = None;
        self.reconnect_task = None;
        self.health_task = None;
        let session = self.session.clone();
        cx.background_executor().spawn(async move {
            runtime::spawn(async move { session.close().await }).await;
        })
    }
}

/// "4 changes to orders (2 changed, 1 added, 1 deleted) are written in one transaction."
pub fn describe_changes(changes: &ChangeSet, table: &str) -> SharedString {
    let total = changes.updates().len() + changes.insertions().len() + changes.deletions().len();
    trf(
        "%lld changes to %@ (%lld changed, %lld added, %lld deleted) are written in one transaction.",
        &[&total, &table, &changes.updates().len(), &changes.insertions().len(), &changes.deletions().len()],
    )
}

/// Statements wrapped in BEGIN and COMMIT, as they run.
pub fn transaction_sql(statements: &[String]) -> String {
    std::iter::once("BEGIN").chain(statements.iter().map(String::as_str)).chain(std::iter::once("COMMIT")).map(|statement| format!("{statement};")).collect::<Vec<_>>().join("\n")
}

/// A count with thousands separators, such as 12,345.
pub fn format_count(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    if value < 0 { format!("-{grouped}") } else { grouped }
}

#[cfg(test)]
mod tests {
    use super::{format_count, transaction_sql};

    #[test]
    fn groups_thousands() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1,000");
        assert_eq!(format_count(12_345_678), "12,345,678");
        assert_eq!(format_count(-4_200), "-4,200");
    }

    #[test]
    fn wraps_statements_in_a_transaction() {
        assert_eq!(transaction_sql(&["DELETE FROM t WHERE id = 1".into()]), "BEGIN;\nDELETE FROM t WHERE id = 1;\nCOMMIT;");
    }
}
