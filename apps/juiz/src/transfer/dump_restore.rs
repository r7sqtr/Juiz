use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Instant;

use juiz_core::DatabaseKind;
use juiz_session::dump::{
    CancelToken, DumpError, DumpObjectKind, DumpSelection, DumpTarget, DumpableTable, Omission, TableSet, TransferProgress, check_restore_file, dump, dumpable_tables, restore,
};
use juiz_store::SafeMode;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Phase, Sheet, alert, begin_transfer, button_row, default_directory, describe_dump_error, elapsed_text, end_transfer, file_size_text, file_stamp, grouped_header, grouped_line,
    grouped_section, grouped_value_row, note, options_opacity, present, remember_directory, run_blocking, sheet_content, sheet_title, status_view, system_red, tick_while_running,
};
use crate::connections::appearance::{SMALL_TEXT, TEXT, danger_button, default_button, push_button, segmented, separator, sheet_field, tag_label};
use crate::i18n::{tr, trf};
use crate::runtime;
use crate::theme::{CODE_FONT, palette};
use crate::workspace::{Workspace, format_count};

/// Opens the dump and restore sheet on its Dump or Restore side. Restoring is refused on read-only connections.
pub fn show_dump_restore(workspace: Entity<Workspace>, restore: bool, window: &mut Window, cx: &mut App) {
    if restore && workspace.read(cx).safe_mode() == SafeMode::ReadOnly {
        alert(tr("This connection is read-only."), tr("Change safe mode from the connection button in the toolbar to restore into this database."), window, cx);
        return;
    }
    let is_production = workspace.read(cx).profile().is_production;
    let sheet = cx.new(|cx| DumpRestoreSheet::new(workspace, restore, window, cx));
    present(sheet, 620., is_production, window, cx);
}

/// The database a dump or restore works on: the one selected in the sidebar, else the profile's, and on
/// PostgreSQL the schema selected in the sidebar, which a dump covers.
fn dump_target(workspace: &Workspace) -> Option<DumpTarget> {
    let database = workspace.database_name();
    if database.is_empty() {
        return None;
    }
    let kind = workspace.kind();
    let schema = (kind == DatabaseKind::PostgreSql).then(|| workspace.current_schema().unwrap_or("public").to_string());
    Some(DumpTarget { kind, database, schema })
}

/// A suggested dump file name, such as `shop-20261124-0930.sql`, with the time in UTC.
fn dump_file_name<Tz: chrono::TimeZone>(database: &str, at: &chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    format!("{database}-{}.sql", file_stamp(at))
}

/// What a running dump has done so far: the table, the rows and the bytes written.
fn dump_progress_text(table: &str, rows: u64, bytes: u64) -> String {
    let written = trf("%@ rows, %@", &[&format_count(rows as i64), &file_size_text(bytes)]).to_string();
    if table.is_empty() { written } else { format!("{table} · {written}") }
}

/// How much of the file a running restore has read.
fn restore_progress_text(bytes: u64, total: u64) -> String {
    let percent = if total == 0 { 0 } else { (bytes.min(total) * 100 / total) as i64 };
    trf("%@ of %@ (%lld%%)", &[&file_size_text(bytes), &file_size_text(total), &percent]).to_string()
}

/// What a dump left out, for the finished sheet: each kind in the user's language with its first names.
fn omissions_text(omissions: &[Omission]) -> String {
    const SHOWN_NAMES: usize = 5;
    omissions
        .iter()
        .map(|omission| {
            let kind = tr(omission.kind);
            if omission.names.is_empty() {
                return kind.to_string();
            }
            let mut names = omission.names.iter().take(SHOWN_NAMES).cloned().collect::<Vec<_>>().join(", ");
            if omission.names.len() > SHOWN_NAMES {
                names.push_str(", …");
            }
            format!("{kind} ({names})")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The width of the Structure and Data columns of the dump's contents.
const CHECK_COLUMN: Pixels = px(56.);
const TABLE_ROW_HEIGHT: Pixels = px(24.);
/// The table list scrolls beyond this many rows.
const VISIBLE_TABLE_ROWS: usize = 8;

/// What a dump writes of a table or a kind of object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Structure,
    Data,
}

/// A table in the dump's list, with whether its structure and its rows are chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TableChoice {
    name: String,
    holds_rows: bool,
    structure: bool,
    data: bool,
}

impl TableChoice {
    fn new(table: DumpableTable) -> Self {
        Self { structure: true, data: table.holds_rows, holds_rows: table.holds_rows, name: table.name }
    }

    /// Whether the table has `part` to write: partitioned tables keep no rows of their own.
    fn has(&self, part: Part) -> bool {
        part == Part::Structure || self.holds_rows
    }

    fn is_chosen(&self, part: Part) -> bool {
        match part {
            Part::Structure => self.structure,
            Part::Data => self.holds_rows && self.data,
        }
    }

    fn choose(&mut self, part: Part, chosen: bool) {
        match part {
            Part::Structure => self.structure = chosen,
            Part::Data => self.data = chosen && self.holds_rows,
        }
    }
}

/// The tables of the dumped database or schema, read when the Dump side shows it.
enum TableList {
    Loading,
    Loaded(Vec<TableChoice>),
    Failed(SharedString),
}

/// How many of the tables that have `part` are chosen for it, for the checkbox over the column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Coverage {
    None,
    Some,
    All,
}

fn coverage(tables: &[TableChoice], part: Part) -> Coverage {
    let total = tables.iter().filter(|table| table.has(part)).count();
    let chosen = tables.iter().filter(|table| table.is_chosen(part)).count();
    match chosen {
        0 => Coverage::None,
        _ if chosen == total => Coverage::All,
        _ => Coverage::Some,
    }
}

/// The tables chosen for `part`. Every table when all are chosen, so tables made after the list was read are
/// dumped too.
fn table_set(tables: &[TableChoice], part: Part) -> TableSet {
    if coverage(tables, part) == Coverage::All {
        return TableSet::All;
    }
    TableSet::Only(tables.iter().filter(|table| table.is_chosen(part)).map(|table| table.name.clone()).collect())
}

/// What the dump writes for the chosen tables and the chosen ones of `kinds`.
fn dump_selection(tables: &[TableChoice], kinds: &[DumpObjectKind], structure_kinds: &HashSet<DumpObjectKind>, data_kinds: &HashSet<DumpObjectKind>) -> DumpSelection {
    DumpSelection {
        table_structure: table_set(tables, Part::Structure),
        table_data: table_set(tables, Part::Data),
        object_structure: kinds.iter().filter(|kind| structure_kinds.contains(kind)).copied().collect(),
        object_data: kinds.iter().filter(|kind| kind.has_data() && data_kinds.contains(kind)).copied().collect(),
    }
}

/// Whether the choices write anything besides the file's header and settings.
fn chooses_anything(tables: &[TableChoice], kinds: &[DumpObjectKind], structure_kinds: &HashSet<DumpObjectKind>, data_kinds: &HashSet<DumpObjectKind>) -> bool {
    tables.iter().any(|table| table.is_chosen(Part::Structure) || table.is_chosen(Part::Data))
        || kinds.iter().any(|kind| structure_kinds.contains(kind) || (kind.has_data() && data_kinds.contains(kind)))
}

/// A cell of the Structure or Data column.
fn check_cell(content: Option<impl IntoElement>) -> Div {
    div().flex().flex_none().w(CHECK_COLUMN).justify_center().children(content)
}

/// A row of the dump's contents: the name, then the Structure and Data cells.
fn contents_row(name: impl IntoElement, structure: Option<impl IntoElement>, data: Option<impl IntoElement>) -> Div {
    grouped_line().child(div().flex().flex_1().min_w_0().items_center().gap(px(6.)).child(name)).child(check_cell(structure)).child(check_cell(data))
}

/// Whether Restore can be pressed: a database and a file, a writable connection, and on production the
/// database name typed exactly.
fn can_restore(database: Option<&str>, has_file: bool, read_only: bool, is_production: bool, typed: &str) -> bool {
    let Some(database) = database else {
        return false;
    };
    has_file && !read_only && (!is_production || typed == database)
}

/// Dump and restore in one sheet, switched with a segmented control.
struct DumpRestoreSheet {
    workspace: Entity<Workspace>,
    restoring: bool,
    tables: TableList,
    /// The database or schema whose tables `tables` lists.
    tables_target: Option<DumpTarget>,
    /// The kinds of objects besides tables whose definitions are chosen.
    structure_kinds: HashSet<DumpObjectKind>,
    /// The kinds of objects besides tables whose data is chosen.
    data_kinds: HashSet<DumpObjectKind>,
    restore_file: Option<PathBuf>,
    /// Why the chosen file cannot be restored, such as a pg_dump custom-format archive.
    file_problem: Option<SharedString>,
    typed_name: Entity<InputState>,
    phase: Phase,
    started_at: Option<Instant>,
    cancel: Option<CancelToken>,
    progress: TransferProgress,
    omissions: Vec<Omission>,
    _ticker: Option<Task<()>>,
    _table_loading: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for DumpRestoreSheet {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

impl DumpRestoreSheet {
    fn new(workspace: Entity<Workspace>, restoring: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let database = workspace.read(cx).database_name();
        let typed_name = cx.new(|cx| InputState::new(window, cx).placeholder(database));
        let subscriptions = vec![
            cx.observe(&workspace, |this, _, cx| {
                this.load_tables(cx);
                cx.notify();
            }),
            cx.subscribe(&typed_name, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        let mut sheet = Self {
            workspace,
            restoring,
            tables: TableList::Loading,
            tables_target: None,
            structure_kinds: DumpObjectKind::ALL.into(),
            data_kinds: DumpObjectKind::ALL.into(),
            restore_file: None,
            file_problem: None,
            typed_name,
            phase: Phase::Setup,
            started_at: None,
            cancel: None,
            progress: TransferProgress::new(),
            omissions: Vec::new(),
            _ticker: None,
            _table_loading: None,
            _subscriptions: subscriptions,
        };
        sheet.load_tables(cx);
        sheet
    }

    fn target(&self, cx: &App) -> Option<DumpTarget> {
        dump_target(self.workspace.read(cx))
    }

    /// Reads the tables to choose from when the Dump side shows a database or schema whose tables have not been read.
    fn load_tables(&mut self, cx: &mut Context<Self>) {
        if self.restoring || !self.phase.is_setup() {
            return;
        }
        let target = self.target(cx);
        if target == self.tables_target {
            return;
        }
        self.tables_target = target.clone();
        self.tables = TableList::Loading;
        let Some(target) = target else {
            self._table_loading = None;
            return;
        };
        let (session, password) = {
            let workspace = self.workspace.read(cx);
            (workspace.session().clone(), workspace.password())
        };
        self._table_loading = Some(cx.spawn(async move |this, cx| {
            let outcome = runtime::spawn(async move { dumpable_tables(&session, password, &target).await })
                .await
                .unwrap_or_else(|| Err(DumpError::Io(tr("The transfer stopped unexpectedly.").to_string())));
            let _ = this.update(cx, |this, cx| {
                this.tables = match outcome {
                    Ok(tables) => TableList::Loaded(tables.into_iter().map(TableChoice::new).collect()),
                    Err(error) => TableList::Failed(describe_dump_error(&error).into()),
                };
                cx.notify();
            });
        }));
    }

    /// Retries reading the tables after it failed.
    fn reload_tables(&mut self, cx: &mut Context<Self>) {
        self.tables_target = None;
        self.load_tables(cx);
        cx.notify();
    }

    /// The tables of `target` with their choices, once they have been read.
    fn table_choices(&self, target: &DumpTarget) -> Option<&[TableChoice]> {
        match &self.tables {
            TableList::Loaded(tables) if self.tables_target.as_ref() == Some(target) => Some(tables),
            _ => None,
        }
    }

    fn chooses_anything(&self, target: &DumpTarget) -> bool {
        self.table_choices(target).is_some_and(|tables| chooses_anything(tables, DumpObjectKind::available(target.kind), &self.structure_kinds, &self.data_kinds))
    }

    /// The dump the choices make, when they write anything.
    fn selection(&self, target: &DumpTarget) -> Option<DumpSelection> {
        let tables = self.table_choices(target)?;
        self.chooses_anything(target).then(|| dump_selection(tables, DumpObjectKind::available(target.kind), &self.structure_kinds, &self.data_kinds))
    }

    fn can_dump(&self, cx: &App) -> bool {
        self.phase.is_setup() && self.target(cx).is_some_and(|target| self.chooses_anything(&target))
    }

    fn show_dump_side(&mut self, cx: &mut Context<Self>) {
        self.restoring = false;
        self.load_tables(cx);
        cx.notify();
    }

    fn choose_table(&mut self, index: usize, part: Part, chosen: bool, cx: &mut Context<Self>) {
        if self.phase.is_setup()
            && let TableList::Loaded(tables) = &mut self.tables
            && let Some(table) = tables.get_mut(index)
        {
            table.choose(part, chosen);
            cx.notify();
        }
    }

    fn choose_every_table(&mut self, part: Part, chosen: bool, cx: &mut Context<Self>) {
        if self.phase.is_setup()
            && let TableList::Loaded(tables) = &mut self.tables
        {
            for table in tables {
                table.choose(part, chosen);
            }
            cx.notify();
        }
    }

    fn choose_kind(&mut self, kind: DumpObjectKind, part: Part, chosen: bool, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        let kinds = match part {
            Part::Structure => &mut self.structure_kinds,
            Part::Data => &mut self.data_kinds,
        };
        if chosen {
            kinds.insert(kind);
        } else {
            kinds.remove(&kind);
        }
        cx.notify();
    }

    fn can_restore(&self, cx: &App) -> bool {
        let workspace = self.workspace.read(cx);
        let target = self.target(cx);
        self.phase.is_setup()
            && self.file_problem.is_none()
            && can_restore(
                target.as_ref().map(|target| target.database.as_str()),
                self.restore_file.is_some(),
                workspace.safe_mode() == SafeMode::ReadOnly,
                workspace.profile().is_production,
                &self.typed_name.read(cx).value(),
            )
    }

    fn begin_running(&mut self, cancel: CancelToken, cx: &mut Context<Self>) {
        self.cancel = Some(cancel);
        self.progress = TransferProgress::new();
        self.phase = Phase::Running(SharedString::default());
        self.started_at = Some(Instant::now());
        self._ticker = Some(tick_while_running(cx, |this| this.phase.is_running()));
        cx.notify();
    }

    fn choose_dump_file(&mut self, cx: &mut Context<Self>) {
        if !self.can_dump(cx) {
            return;
        }
        let Some(target) = self.target(cx) else {
            return;
        };
        let name = dump_file_name(&target.database, &chrono::Local::now());
        let answer = cx.prompt_for_new_path(&default_directory(cx), Some(&name));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = answer.await {
                let _ = this.update(cx, |this, cx| {
                    remember_directory(&path, cx);
                    this.start_dump(path, cx)
                });
            }
        })
        .detach();
    }

    fn start_dump(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        let Some(target) = self.target(cx) else {
            return;
        };
        let Some(selection) = self.selection(&target) else {
            return;
        };
        let (session, password) = {
            let workspace = self.workspace.read(cx);
            (workspace.session().clone(), workspace.password())
        };
        let cancel = CancelToken::new();
        self.begin_running(cancel.clone(), cx);
        let progress = self.progress.clone();
        let workspace = self.workspace.downgrade();
        cx.spawn(async move |this, cx| {
            let started_at = begin_transfer(&workspace, cx);
            let output = path.clone();
            let outcome = runtime::spawn(async move { dump(&session, password, &target, &selection, &output, &progress, &cancel).await })
                .await
                .unwrap_or_else(|| Err(DumpError::Io(tr("The transfer stopped unexpectedly.").to_string())));
            let report = match &outcome {
                Ok(report) => Some((tr("Dump finished"), vec![trf("%@ rows", &[&format_count(report.rows as i64)]).to_string()])),
                Err(DumpError::Cancelled) => None,
                Err(_) => Some((tr("Dump failed"), Vec::new())),
            };
            end_transfer(&workspace, started_at, report, cx);
            let _ = this.update(cx, |this, cx| {
                this.phase = match outcome {
                    Ok(report) => {
                        this.omissions = report.omissions;
                        Phase::Finished(trf("Dumped %@ in %@.", &[&file_size_text(report.bytes), &elapsed_text(started_at)]), Some(path))
                    }
                    Err(error) => Phase::Failed(describe_dump_error(&error).into()),
                };
                this.cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_restore_file(&mut self, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        let answer = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = answer.await
                && let Some(path) = paths.into_iter().next()
            {
                let checking = path.clone();
                let problem = run_blocking(move || check_restore_file(&checking).err()).await.flatten();
                let _ = this.update(cx, |this, cx| {
                    remember_directory(&path, cx);
                    this.restore_file = Some(path);
                    this.file_problem = problem.map(|error| describe_dump_error(&error).into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Asks once more before a restore, which can overwrite or drop anything in the database.
    fn ask_to_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_restore(cx) {
            return;
        }
        let (Some(target), Some(file)) = (self.target(cx), self.restore_file.clone()) else {
            return;
        };
        let file_name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let message = trf("Restore %@ into %@?", &[&file_name, &target.database]);
        let detail = tr("The file's statements run as they are. They can drop, replace or delete tables and data, and this cannot be undone from Juiz.");
        let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &[PromptButton::Ok(tr("Restore")), PromptButton::Cancel(tr("Cancel"))], cx);
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update(cx, |this, cx| this.start_restore(file, cx));
            }
        })
        .detach();
    }

    fn start_restore(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        let workspace = self.workspace.read(cx);
        if workspace.safe_mode() == SafeMode::ReadOnly {
            self.phase = Phase::Failed(tr("Not restored: this connection is read-only (safe mode). Change safe mode from the connection button in the toolbar to write."));
            cx.notify();
            return;
        }
        let Some(target) = self.target(cx) else {
            return;
        };
        let (session, password) = (workspace.session().clone(), workspace.password());
        let cancel = CancelToken::new();
        self.begin_running(cancel.clone(), cx);
        let progress = self.progress.clone();
        let workspace = self.workspace.downgrade();
        cx.spawn(async move |this, cx| {
            let started_at = begin_transfer(&workspace, cx);
            let outcome = runtime::spawn(async move { restore(&session, password, &target, &file, &progress, &cancel).await })
                .await
                .unwrap_or_else(|| Err(DumpError::Io(tr("The transfer stopped unexpectedly.").to_string())));
            let report = match &outcome {
                Ok(_) => Some((tr("Restore finished"), Vec::new())),
                Err(DumpError::Cancelled) => None,
                Err(_) => Some((tr("Restore failed"), Vec::new())),
            };
            end_transfer(&workspace, started_at, report, cx);
            if outcome.is_ok() {
                let _ = workspace.update(cx, |workspace, cx| workspace.reload_schema(cx));
            }
            let _ = this.update(cx, |this, cx| {
                this.phase = match outcome {
                    Ok(_) => Phase::Finished(trf("Restored in %@.", &[&elapsed_text(started_at)]), None),
                    Err(error) => Phase::Failed(describe_dump_error(&error).into()),
                };
                this.cancel = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        cx.notify();
    }

    fn database_text(database: String) -> Div {
        div().text_size(SMALL_TEXT).font_family(CODE_FONT).child(database)
    }

    fn dump_form(&self, target: &DumpTarget, cx: &mut Context<Self>) -> Div {
        let mut place = vec![grouped_value_row(tr("Database"), Self::database_text(target.database.clone()))];
        if let Some(schema) = &target.schema {
            place.push(grouped_value_row(tr("Schema"), Self::database_text(schema.clone())));
        }
        let trigger_note = match target.kind {
            DatabaseKind::MySql => tr("Triggers are included for the tables whose structure is dumped."),
            DatabaseKind::PostgreSql => {
                tr("Triggers are included for the tables whose structure is dumped, and for views when views are dumped. Sequences a table owns go with that table's structure and data.")
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .opacity(options_opacity(&self.phase))
            .child(grouped_section(place, cx))
            .child(div().flex().flex_col().child(grouped_header(tr("Contents"))).child(grouped_section(self.contents_rows(target, cx), cx)))
            .child(note(trigger_note, cx))
    }

    /// The Structure and Data columns for the tables, each table, and the other kinds of objects.
    fn contents_rows(&self, target: &DumpTarget, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let colors = palette(cx);
        let setup = self.phase.is_setup();
        let column_title = |title: SharedString| div().text_size(SMALL_TEXT).text_color(colors.secondary).child(title);
        let mut rows = vec![contents_row(div(), Some(column_title(tr("Structure"))), Some(column_title(tr("Data")))).into_any_element()];
        let tables: &[TableChoice] = match &self.tables {
            TableList::Loaded(tables) => tables,
            _ => &[],
        };
        let every_table = |part: Part, id: &'static str| {
            let coverage = coverage(tables, part);
            Checkbox::new(id)
                .checked(coverage != Coverage::None)
                .indeterminate(coverage == Coverage::Some)
                .disabled(!setup || !tables.iter().any(|table| table.has(part)))
                .on_click(cx.listener(move |this, chosen: &bool, _, cx| this.choose_every_table(part, *chosen, cx)))
        };
        let tables_name = div().flex().items_center().gap(px(6.)).child(tr("Tables")).child(div().text_size(SMALL_TEXT).text_color(colors.secondary).child(format_count(tables.len() as i64)));
        rows.push(contents_row(tables_name, Some(every_table(Part::Structure, "dump-tables-structure")), Some(every_table(Part::Data, "dump-tables-data"))).into_any_element());
        match &self.tables {
            TableList::Loading => rows.push(
                grouped_line()
                    .text_size(SMALL_TEXT)
                    .text_color(colors.secondary)
                    .child(Spinner::new().small().color(colors.secondary))
                    .child(tr("Reading tables…"))
                    .into_any_element(),
            ),
            TableList::Failed(message) => rows.push(
                grouped_line()
                    .child(div().flex_1().min_w_0().text_size(SMALL_TEXT).text_color(system_red(cx)).child(message.clone()))
                    .child(push_button("dump-tables-retry").label(tr("Try Again")).disabled(!setup).on_click(cx.listener(|this, _, _, cx| this.reload_tables(cx))))
                    .into_any_element(),
            ),
            TableList::Loaded(tables) if !tables.is_empty() => rows.push(
                uniform_list("dump-tables", tables.len(), cx.processor(|this, range: Range<usize>, _, cx| this.table_rows(range, cx)))
                    .w_full()
                    .h(TABLE_ROW_HEIGHT * tables.len().min(VISIBLE_TABLE_ROWS) as f32)
                    .into_any_element(),
            ),
            TableList::Loaded(_) => {}
        }
        for (position, kind) in DumpObjectKind::available(target.kind).iter().copied().enumerate() {
            let kind_checkbox = |part: Part, id: &'static str, chosen: bool| {
                Checkbox::new((id, position)).checked(chosen).disabled(!setup).on_click(cx.listener(move |this, chosen: &bool, _, cx| this.choose_kind(kind, part, *chosen, cx)))
            };
            let structure = kind_checkbox(Part::Structure, "dump-kind-structure", self.structure_kinds.contains(&kind));
            let data = kind.has_data().then(|| kind_checkbox(Part::Data, "dump-kind-data", self.data_kinds.contains(&kind)));
            rows.push(contents_row(div().child(tr(kind.title())), Some(structure), data).into_any_element());
        }
        rows
    }

    /// The rows of the table list in `range`, indented under the Tables row.
    fn table_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let setup = self.phase.is_setup();
        let TableList::Loaded(tables) = &self.tables else {
            return Vec::new();
        };
        let mut rows = Vec::with_capacity(range.len());
        for (index, table) in tables.iter().enumerate().skip(range.start).take(range.len()) {
            let table_checkbox = |part: Part, id: &'static str| {
                Checkbox::new((id, index))
                    .checked(table.is_chosen(part))
                    .disabled(!setup)
                    .on_click(cx.listener(move |this, chosen: &bool, _, cx| this.choose_table(index, part, *chosen, cx)))
            };
            let name = div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(CODE_FONT).text_size(SMALL_TEXT).child(table.name.clone());
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .w_full()
                    .h(TABLE_ROW_HEIGHT)
                    .pl(px(26.))
                    .pr(px(10.))
                    .child(div().flex().flex_1().min_w_0().child(name))
                    .child(check_cell(Some(table_checkbox(Part::Structure, "dump-table-structure"))))
                    .child(check_cell(table.has(Part::Data).then(|| table_checkbox(Part::Data, "dump-table-data"))))
                    .into_any_element(),
            );
        }
        rows
    }

    fn restore_form(&self, target: &DumpTarget, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let setup = self.phase.is_setup();
        let profile = self.workspace.read(cx).profile().clone();
        let file_name = self.restore_file.as_ref().and_then(|file| file.file_name()).map(|name| name.to_string_lossy().into_owned());
        let file_row = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_left()
                    .text_color(if file_name.is_some() { colors.label } else { colors.secondary })
                    .child(file_name.map(SharedString::from).unwrap_or_else(|| tr("No file chosen"))),
            )
            .child(push_button("restore-choose").label(tr("Choose")).disabled(!setup).on_click(cx.listener(|this, _, _, cx| this.choose_restore_file(cx))));
        let warning = if profile.is_production {
            trf("This overwrites %@ on production. Data there now is lost and cannot be brought back. Take a dump before restoring.", &[&target.database])
        } else {
            tr("The file's statements run as they are. They can drop, replace or delete tables and data, and this cannot be undone from Juiz.")
        };
        let tag = profile.tag.as_ref().map(|tag| tag_label(tag, profile.is_production, cx));
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                grouped_section(
                    vec![
                        grouped_value_row(tr("File"), file_row),
                        grouped_value_row(tr("Restore into"), div().flex().items_center().gap(px(8.)).child(Self::database_text(target.database.clone())).children(tag)),
                    ],
                    cx,
                )
                .opacity(options_opacity(&self.phase)),
            )
            .children(self.file_problem.clone().filter(|_| setup).map(|problem| div().text_size(SMALL_TEXT).text_color(system_red(cx)).child(problem)))
            .when(setup, |column| {
                column
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(6.))
                            .p(px(10.))
                            .rounded(px(4.))
                            .line_height(px(16.))
                            .bg(colors.production_background)
                            .text_color(colors.production_text)
                            .text_size(SMALL_TEXT)
                            .child(Icon::new(IconName::TriangleAlert).size(px(13.)).mt(px(1.)))
                            .child(div().flex_1().min_w_0().child(warning)),
                    )
                    .when(profile.is_production, |column| {
                        column
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(div().flex_none().text_size(SMALL_TEXT).child(tr("Type the database name to confirm")))
                                    .child(div().flex_1().child(sheet_field(&self.typed_name, cx).font_family(CODE_FONT))),
                            )
                            .child(note(tr("“Restore” becomes available when the name matches."), cx))
                    })
            })
    }
}

impl Sheet for DumpRestoreSheet {
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.phase {
            Phase::Setup => {
                if self.restoring {
                    self.ask_to_restore(window, cx);
                } else {
                    self.choose_dump_file(cx);
                }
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

impl Render for DumpRestoreSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let setup = self.phase.is_setup();
        let target = self.target(cx);
        let tabs = segmented(
            "dump-restore-mode",
            vec![tr("Dump"), tr("Restore")],
            usize::from(self.restoring),
            px(20.),
            false,
            !setup,
            cx.listener(|this, index: &usize, _, cx| {
                if !this.phase.is_setup() {
                    return;
                }
                if *index == 1 {
                    this.restoring = true;
                    cx.notify();
                } else {
                    this.show_dump_side(cx);
                }
            }),
            cx,
        );
        let content = match &target {
            Some(target) if self.restoring => self.restore_form(target, cx).into_any_element(),
            Some(target) => self.dump_form(target, cx).into_any_element(),
            None => div().text_color(colors.secondary).child(tr("Choose a database first.")).into_any_element(),
        };
        let running_detail = self.started_at.filter(|_| self.phase.is_running()).map(|started_at| {
            let elapsed = elapsed_text(started_at);
            let progress = self.progress.snapshot();
            if self.restoring {
                let read = restore_progress_text(progress.bytes, progress.total_bytes);
                SharedString::from(format!("{} · {read}", trf("Restoring… %@", &[&elapsed])))
            } else {
                let written = dump_progress_text(&progress.object, progress.rows, progress.bytes);
                SharedString::from(format!("{} · {written}", trf("Dumping… %@", &[&elapsed])))
            }
        });
        let omitted = (!self.restoring && matches!(self.phase, Phase::Finished(..)) && !self.omissions.is_empty())
            .then(|| note(trf("Not included: %@", &[&omissions_text(&self.omissions)]), cx));
        let can_dump = self.can_dump(cx);
        let can_restore = self.can_restore(cx);
        div()
            .flex()
            .flex_col()
            .w_full()
            .text_size(TEXT)
            .child(
                sheet_content(14.)
                    .child(div().flex().items_center().gap(px(10.)).child(sheet_title(tr("Dump and Restore"))).child(div().flex_1()).child(tabs))
                    .child(content)
                    .children(status_view(&self.phase, running_detail, Self::stop, cx))
                    .children(omitted)
                    .when(self.restoring && self.phase.is_running(), |body| {
                        body.child(note(tr("Stopping cancels the restore. PostgreSQL restores run in one transaction and are rolled back; MySQL restores may be left half done."), cx))
                    }),
            )
            .when(setup, |sheet| {
                sheet.child(separator(cx)).child(
                    button_row()
                        .px(px(20.))
                        .py(px(12.))
                        .when(self.restoring, |footer| {
                            footer.child(
                                push_button("dump-first")
                                    .label(tr("Dump First"))
                                    .tooltip(tr("Take a dump of the current data before restoring"))
                                    .on_click(cx.listener(|this, _, _, cx| this.show_dump_side(cx))),
                            )
                        })
                        .child(div().flex_1())
                        .child(push_button("dump-restore-cancel").label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                        .map(|footer| {
                            if self.restoring {
                                footer.child(danger_button("restore-start").label(tr("Restore")).disabled(!can_restore).on_click(cx.listener(|this, _, window, cx| this.ask_to_restore(window, cx))))
                            } else {
                                footer.child(default_button("dump-start").label(tr("Dump")).disabled(!can_dump).on_click(cx.listener(|this, _, _, cx| this.choose_dump_file(cx))))
                            }
                        }),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use juiz_core::DatabaseKind;
    use juiz_session::dump::{DumpObjectKind, DumpableTable, Omission, TableSet};
    use chrono::{FixedOffset, TimeZone as _, Utc};

    use super::{Coverage, Part, TableChoice, can_restore, chooses_anything, coverage, dump_file_name, dump_progress_text, dump_selection, omissions_text, restore_progress_text};

    fn tables() -> Vec<TableChoice> {
        [("orders", true), ("events", false), ("events_2026", true)].iter().map(|(name, holds_rows)| TableChoice::new(DumpableTable { name: name.to_string(), holds_rows: *holds_rows })).collect()
    }

    fn names(names: &[&str]) -> TableSet {
        TableSet::Only(names.iter().map(|name| name.to_string()).collect())
    }

    #[test]
    fn everything_chosen_dumps_every_table_and_kind() {
        let tables = tables();
        let kinds = DumpObjectKind::available(DatabaseKind::PostgreSql);
        let all: HashSet<DumpObjectKind> = DumpObjectKind::ALL.into();
        let selection = dump_selection(&tables, kinds, &all, &all);
        assert_eq!((selection.table_structure, selection.table_data), (TableSet::All, TableSet::All));
        assert_eq!(selection.object_structure, kinds.iter().copied().collect::<HashSet<_>>());
        assert_eq!(selection.object_data, HashSet::from([DumpObjectKind::Sequences]));
        assert_eq!((coverage(&tables, Part::Structure), coverage(&tables, Part::Data)), (Coverage::All, Coverage::All));
    }

    #[test]
    fn some_tables_chosen_dump_only_those() {
        let mut tables = tables();
        tables[0].choose(Part::Structure, false);
        tables[2].choose(Part::Data, false);
        let none = HashSet::new();
        let selection = dump_selection(&tables, DumpObjectKind::available(DatabaseKind::MySql), &HashSet::from([DumpObjectKind::Views, DumpObjectKind::Types]), &none);
        assert_eq!(selection.table_structure, names(&["events", "events_2026"]));
        assert_eq!(selection.table_data, names(&["orders"]));
        assert_eq!(selection.object_structure, HashSet::from([DumpObjectKind::Views]), "kinds the engine lacks are dropped");
        assert_eq!((coverage(&tables, Part::Structure), coverage(&tables, Part::Data)), (Coverage::Some, Coverage::Some));
    }

    #[test]
    fn partitioned_tables_never_count_for_data() {
        let mut tables = tables();
        tables[1].choose(Part::Data, true);
        assert!(!tables[1].is_chosen(Part::Data));
        for index in [0, 2] {
            tables[index].choose(Part::Data, false);
        }
        assert_eq!(coverage(&tables, Part::Data), Coverage::None);
        assert_eq!(dump_selection(&tables, &[], &HashSet::new(), &HashSet::new()).table_data, TableSet::none());
    }

    #[test]
    fn nothing_chosen_cannot_be_dumped() {
        let mut tables = tables();
        let kinds = DumpObjectKind::available(DatabaseKind::PostgreSql);
        for table in &mut tables {
            table.choose(Part::Structure, false);
            table.choose(Part::Data, false);
        }
        assert!(!chooses_anything(&tables, kinds, &HashSet::new(), &HashSet::new()));
        assert!(!chooses_anything(&tables, kinds, &HashSet::from([DumpObjectKind::Events]), &HashSet::from([DumpObjectKind::Views])));
        assert!(chooses_anything(&tables, kinds, &HashSet::new(), &HashSet::from([DumpObjectKind::Sequences])));
        tables[0].choose(Part::Data, true);
        assert!(chooses_anything(&tables, kinds, &HashSet::new(), &HashSet::new()));
    }

    #[test]
    fn names_dump_files_by_database_and_time() {
        let utc = |seconds| Utc.timestamp_opt(seconds, 0).unwrap();
        assert_eq!(dump_file_name("shop", &utc(1_700_000_000)), "shop-20231114-2213.sql");
        assert_eq!(dump_file_name("shop", &utc(0)), "shop-19700101-0000.sql");
        let tokyo = FixedOffset::east_opt(9 * 3_600).unwrap();
        assert_eq!(dump_file_name("shop", &tokyo.timestamp_opt(1_700_000_000, 0).unwrap()), "shop-20231115-0713.sql");
    }

    #[test]
    fn restore_needs_a_file_a_writable_connection_and_on_production_the_name() {
        assert!(can_restore(Some("shop"), true, false, false, ""));
        assert!(!can_restore(None, true, false, false, ""));
        assert!(!can_restore(Some("shop"), false, false, false, ""));
        assert!(!can_restore(Some("shop"), true, true, false, ""));
        assert!(!can_restore(Some("shop"), true, false, true, "sho"));
        assert!(can_restore(Some("shop"), true, false, true, "shop"));
    }

    #[test]
    fn describes_progress() {
        assert_eq!(dump_progress_text("public.orders", 12_345, 3_400_000), "public.orders · 12,345 rows, 3.4 MB");
        assert_eq!(dump_progress_text("", 0, 512), "0 rows, 512 B");
        assert_eq!(restore_progress_text(25_000_000, 100_000_000), "25.0 MB of 100 MB (25%)");
        assert_eq!(restore_progress_text(0, 0), "0 B of 0 B (0%)");
    }

    #[test]
    fn lists_what_a_dump_left_out() {
        let omissions = vec![
            Omission { kind: "owners and privileges (GRANT/REVOKE)", names: Vec::new() },
            Omission { kind: "materialized views", names: (1..=7).map(|number| format!("mv{number}")).collect() },
        ];
        assert_eq!(omissions_text(&omissions), "owners and privileges (GRANT/REVOKE); materialized views (mv1, mv2, mv3, mv4, mv5, …)");
    }
}
