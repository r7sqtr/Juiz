use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use juiz_core::delimited_import::{DEFAULT_ROWS_PER_STATEMENT, DelimitedImport, ImportColumn};
use juiz_core::{SchemaObject, SchemaObjectKind, SqlDialect, TableReference};
use juiz_db::Connection;
use juiz_store::SafeMode;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Phase, Sheet, StopSignal, TransferError, alert, begin_transfer, button_row, end_transfer, note, options_opacity, present, remember_directory, run_blocking, sheet_content,
    sheet_title, status_view, system_red,
};
use crate::connections::appearance::{CONTROL_HEIGHT, SMALL_TEXT, TEXT, default_button, popup_button, push_button};
use crate::i18n::{tr, trf};
use crate::runtime;
use crate::theme::palette;
use crate::workspace::{Workspace, format_count};

/// Files larger than this are refused; the engines' own loaders suit them better.
const MOST_FILE_BYTES: u64 = 200_000_000;
const DELIMITERS: [(char, &str); 3] = [(',', "Comma"), ('\t', "Tab"), (';', "Semicolon")];
const SAMPLE_LENGTH: usize = 24;
const SHEET_HEIGHT: f32 = 560.;

/// Asks for a CSV or TSV file and opens the import sheet for the workspace's open table. Explains instead
/// when no table is open or the connection is read-only.
pub fn show_import(workspace: Entity<Workspace>, window: &mut Window, cx: &mut App) {
    let (table, read_only) = {
        let workspace = workspace.read(cx);
        (workspace.opened_object().filter(|object| object.kind == SchemaObjectKind::Table).cloned(), workspace.safe_mode() == SafeMode::ReadOnly)
    };
    let Some(table) = table else {
        alert(tr("There is no table to import into."), tr("Open a table from the sidebar first. Rows can be imported into tables, not views."), window, cx);
        return;
    };
    if read_only {
        alert(tr("This connection is read-only."), tr("Change safe mode from the connection button in the toolbar to import rows."), window, cx);
        return;
    }
    let paths = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
    let window_handle = window.window_handle();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = paths.await else {
            return;
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        cx.update(|cx| remember_directory(&path, cx));
        let Some(read) = run_blocking(move || read_import_file(&path, MOST_FILE_BYTES)).await else {
            return;
        };
        let _ = window_handle.update(cx, |_, window, cx| match read {
            Ok(file) => {
                let is_production = workspace.read(cx).profile().is_production;
                let sheet = cx.new(|cx| ImportSheet::new(workspace, table, file, cx));
                present(sheet, 640., is_production, window, cx);
            }
            Err(ReadError::TooLarge(size)) => alert(
                trf("The file is too large to import (%@).", &[&super::file_size_text(size)]),
                tr("Split it into files under 200 MB, or load it with the database's own tools."),
                window,
                cx,
            ),
            Err(ReadError::NotText) => alert(tr("Could not read the file as text."), tr("Save it as UTF-8 or Shift_JIS CSV."), window, cx),
            Err(ReadError::Io(message)) => alert(tr("Could not read the file."), message.into(), window, cx),
        });
    })
    .detach();
}

/// A CSV or TSV file read for import.
#[derive(Clone, Debug)]
struct ImportFile {
    name: String,
    text: Arc<String>,
    delimiter: char,
}

/// Why a file could not be read for import.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ReadError {
    TooLarge(u64),
    NotText,
    Io(String),
}

/// Reads and decodes a file of at most `limit` bytes. TSV files use tabs; others get their delimiter guessed.
fn read_import_file(path: &Path, limit: u64) -> Result<ImportFile, ReadError> {
    let io = |error: std::io::Error| ReadError::Io(error.to_string());
    let size = std::fs::metadata(path).map_err(io)?.len();
    if size > limit {
        return Err(ReadError::TooLarge(size));
    }
    let data = std::fs::read(path).map_err(io)?;
    let text = DelimitedImport::decode(&data).ok_or(ReadError::NotText)?;
    let is_tsv = path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| extension.eq_ignore_ascii_case("tsv"));
    let delimiter = if is_tsv { '\t' } else { DelimitedImport::guess_delimiter(&text) };
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(ImportFile { name, text: Arc::new(text), delimiter })
}

/// The first mapping: by name with a header line, otherwise the file's columns in table order.
fn initial_mapping(file: &DelimitedImport, table_columns: &[String], first_row_is_header: bool) -> HashMap<String, usize> {
    if first_row_is_header {
        return file.automatic_mapping(table_columns);
    }
    table_columns.iter().enumerate().filter(|(index, _)| *index < file.source_columns.len()).map(|(index, name)| (name.clone(), index)).collect()
}

/// The table columns that get a value from the file, in table order. The others keep their defaults.
fn mapped_columns(table_columns: &[String], mapping: &HashMap<String, usize>) -> Vec<ImportColumn> {
    table_columns.iter().filter_map(|name| mapping.get(name).map(|source| ImportColumn::new(name.clone(), *source))).collect()
}

/// A file column's name with its first value as an example, cut at 24 characters.
fn source_label(file: &DelimitedImport, index: usize) -> String {
    let name = file.source_columns.get(index).cloned().unwrap_or_default();
    let Some(sample) = file.rows.first().and_then(|row| row.get(index)).filter(|sample| !sample.is_empty()) else {
        return name;
    };
    let value = if sample.chars().count() > SAMPLE_LENGTH { format!("{}…", sample.chars().take(SAMPLE_LENGTH).collect::<String>()) } else { sample.clone() };
    trf("%@ — e.g. %@", &[&name, &value]).to_string()
}

/// Runs the INSERT statements in one transaction. Stopping cancels the running statement, which rolls the
/// transaction back.
async fn apply_until_stopped(connection: Connection, statements: Vec<String>, stop: StopSignal) -> Result<(), TransferError> {
    let applying = connection.apply(&statements);
    tokio::pin!(applying);
    let outcome = tokio::select! {
        biased;
        outcome = &mut applying => outcome,
        _ = stop.stopped() => {
            let _ = connection.cancel_current_query().await;
            applying.await
        }
    };
    match outcome {
        Ok(()) => Ok(()),
        Err(_) if stop.is_stopped() => Err(TransferError::Stopped),
        Err(error) => Err(error.into()),
    }
}

fn import_statements(file: &DelimitedImport, table: &TableReference, columns: &[ImportColumn], empty_as_null: bool, dialect: &SqlDialect) -> Vec<String> {
    file.statements(table, columns, empty_as_null, dialect, DEFAULT_ROWS_PER_STATEMENT).into_iter().map(|statement| statement.sql).collect()
}

/// The import sheet: how to read the file and which file column fills each table column.
struct ImportSheet {
    workspace: Entity<Workspace>,
    table: SchemaObject,
    file: ImportFile,
    delimiter: char,
    first_row_is_header: bool,
    empty_as_null: bool,
    parsed: Option<Arc<DelimitedImport>>,
    parse_error: Option<SharedString>,
    parse_generation: u64,
    mapping: HashMap<String, usize>,
    /// Whether the mapping was made with the table's columns known; they may still be loading when the sheet opens.
    mapped_with_columns: bool,
    phase: Phase,
    stop: Option<StopSignal>,
    _parsing: Option<Task<()>>,
    _observation: Subscription,
}

impl Drop for ImportSheet {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.stop();
        }
    }
}

impl ImportSheet {
    fn new(workspace: Entity<Workspace>, table: SchemaObject, file: ImportFile, cx: &mut Context<Self>) -> Self {
        let observation = cx.observe(&workspace, |this, _, cx| {
            if !this.mapped_with_columns && this.phase.is_setup() && !this.table_columns(cx).is_empty() {
                this.parse(cx);
            }
            cx.notify();
        });
        let mut sheet = Self {
            workspace,
            table,
            delimiter: file.delimiter,
            file,
            first_row_is_header: true,
            empty_as_null: true,
            parsed: None,
            parse_error: None,
            parse_generation: 0,
            mapping: HashMap::new(),
            mapped_with_columns: false,
            phase: Phase::Setup,
            stop: None,
            _parsing: None,
            _observation: observation,
        };
        sheet.parse(cx);
        sheet
    }

    fn table_columns(&self, cx: &App) -> Vec<String> {
        self.workspace.read(cx).columns().iter().map(|column| column.name.clone()).collect()
    }

    /// Reads the file again with the current delimiter and header setting, off the UI thread.
    fn parse(&mut self, cx: &mut Context<Self>) {
        self.parse_generation += 1;
        let generation = self.parse_generation;
        let text = self.file.text.clone();
        let (delimiter, header) = (self.delimiter, self.first_row_is_header);
        let table_columns = self.table_columns(cx);
        let has_columns = !table_columns.is_empty();
        self._parsing = Some(cx.spawn(async move |this, cx| {
            let parsed = run_blocking(move || {
                DelimitedImport::parse(&text, delimiter, header).map(|file| {
                    let mapping = initial_mapping(&file, &table_columns, header);
                    (Arc::new(file), mapping)
                })
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.parse_generation != generation {
                    return;
                }
                match parsed {
                    Some(Ok((file, mapping))) => {
                        this.parsed = Some(file);
                        this.mapping = mapping;
                        this.mapped_with_columns = has_columns;
                        this.parse_error = None;
                    }
                    Some(Err(error)) => {
                        this.parsed = None;
                        this.parse_error = Some(trf("%@ (line %lld)", &[&tr(&error.message), &error.line]));
                    }
                    None => {}
                }
                cx.notify();
            });
        }));
    }

    fn set_mapping(&mut self, column: String, source: Option<usize>, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        match source {
            Some(source) => self.mapping.insert(column, source),
            None => self.mapping.remove(&column),
        };
        cx.notify();
    }

    fn can_import(&self, cx: &App) -> bool {
        self.phase.is_setup() && self.parsed.is_some() && !mapped_columns(&self.table_columns(cx), &self.mapping).is_empty() && self.workspace.read(cx).safe_mode() != SafeMode::ReadOnly
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if !self.phase.is_setup() {
            return;
        }
        let Some(file) = self.parsed.clone() else {
            return;
        };
        let columns = mapped_columns(&self.table_columns(cx), &self.mapping);
        if columns.is_empty() {
            return;
        }
        let workspace = self.workspace.read(cx);
        let safe_mode = workspace.safe_mode();
        if safe_mode == SafeMode::ReadOnly {
            self.phase = Phase::Failed(tr("Not imported: this connection is read-only (safe mode). Change Safe Mode in the connection settings to write."));
            cx.notify();
            return;
        }
        let dialect = workspace.dialect();
        let connection = workspace.connection().clone();
        let table = self.table.table_reference();
        let empty_as_null = self.empty_as_null;
        let row_count = file.rows.len();
        let stop = StopSignal::default();
        self.stop = Some(stop.clone());
        self.phase = Phase::Running(trf("Inserting %@ rows…", &[&format_count(row_count as i64)]));
        cx.notify();
        let workspace = self.workspace.downgrade();
        cx.spawn(async move |this, cx| {
            let statements = run_blocking(move || import_statements(&file, &table, &columns, empty_as_null, &dialect)).await.unwrap_or_default();
            let outcome = if statements.is_empty() {
                Ok(0)
            } else {
                let approved = if safe_mode == SafeMode::ConfirmWrites {
                    match workspace.update(cx, |workspace, cx| workspace.confirm_writes(&statements, cx)) {
                        Ok(confirming) => confirming.await,
                        Err(_) => false,
                    }
                } else {
                    true
                };
                if !approved || stop.is_stopped() {
                    Err(TransferError::Stopped)
                } else {
                    let started_at = begin_transfer(&workspace, cx);
                    let applied = runtime::spawn(apply_until_stopped(connection, statements, stop)).await.unwrap_or_else(|| Err(TransferError::unexpected()));
                    let report = match &applied {
                        Ok(()) => Some((tr("Import finished"), vec![trf("%@ rows", &[&format_count(row_count as i64)]).to_string()])),
                        Err(TransferError::Stopped) => None,
                        Err(TransferError::Failed(_)) => Some((tr("Import failed"), Vec::new())),
                    };
                    end_transfer(&workspace, started_at, report, cx);
                    if applied.is_ok() {
                        let _ = workspace.update(cx, |workspace, cx| workspace.reload_after_write(cx));
                    }
                    applied.map(|()| row_count)
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.phase = match outcome {
                    Ok(count) => Phase::Finished(trf("Imported %@ rows.", &[&format_count(count as i64)]), None),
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

    /// How to read the file: the delimiter and two checkboxes in one row.
    fn reading_options(&self, cx: &mut Context<Self>) -> Div {
        let setup = self.phase.is_setup();
        let title = DELIMITERS.iter().find(|(delimiter, _)| *delimiter == self.delimiter).map(|(_, title)| tr(title)).unwrap_or_default();
        let view = cx.weak_entity();
        let current = self.delimiter;
        let delimiter = popup_button("import-delimiter", title).min_w(px(110.)).disabled(!setup).dropdown_menu(move |mut menu, _, _| {
            for (delimiter, title) in DELIMITERS {
                let view = view.clone();
                menu = menu.item(PopupMenuItem::new(tr(title)).checked(delimiter == current).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.phase.is_setup() && this.delimiter != delimiter {
                            this.delimiter = delimiter;
                            this.parse(cx);
                        }
                    });
                }));
            }
            menu
        });
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .opacity(options_opacity(&self.phase))
            .child(div().flex().flex_none().items_center().gap(px(8.)).child(tr("Delimiter")).child(delimiter))
            .child(Checkbox::new("import-header").label(tr("First line has column names")).text_size(TEXT).checked(self.first_row_is_header).disabled(!setup).on_click(cx.listener(
                |this, checked: &bool, _, cx| {
                    this.first_row_is_header = *checked;
                    this.parse(cx);
                },
            )))
            .child(Checkbox::new("import-null").label(tr("Empty fields as NULL")).text_size(TEXT).checked(self.empty_as_null).disabled(!setup).on_click(cx.listener(
                |this, checked: &bool, _, cx| {
                    this.empty_as_null = *checked;
                    cx.notify();
                },
            )))
    }

    /// Each table column with the file column that fills it, in a list that takes the sheet's free height.
    fn mapping_list(&self, file: &DelimitedImport, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let setup = self.phase.is_setup();
        let sources: Vec<(Option<usize>, SharedString)> =
            std::iter::once((None, tr("Skip"))).chain((0..file.source_columns.len()).map(|index| (Some(index), SharedString::from(source_label(file, index))))).collect();
        let view = cx.weak_entity();
        let rows: Vec<AnyElement> = self
            .workspace
            .read(cx)
            .columns()
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let current = self.mapping.get(&column.name).copied();
                let label = sources.iter().find(|(source, _)| *source == current).map(|(_, title)| title.clone()).unwrap_or_else(|| tr("Skip"));
                let choices = sources.clone();
                let view = view.clone();
                let name = column.name.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(4.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(TEXT).when(column.is_primary_key, |name| name.font_weight(FontWeight::SEMIBOLD)).child(column.name.clone()))
                            .child(div().text_size(SMALL_TEXT).text_color(colors.secondary).child(column.type_name.clone())),
                    )
                    .child(
                        push_button(("import-map", index)).w(px(260.)).h(CONTROL_HEIGHT).pl(px(8.)).pr(px(6.)).justify_between().label(label).dropdown_caret(true).disabled(!setup).dropdown_menu(move |mut menu, _, _| {
                            menu = menu.scrollable(true).max_h(px(320.));
                            for (source, title) in choices.clone() {
                                let view = view.clone();
                                let name = name.clone();
                                menu = menu.item(PopupMenuItem::new(title).checked(source == current).on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |view, cx| view.set_mapping(name.clone(), source, cx));
                                }));
                            }
                            menu
                        }),
                    )
                    .into_any_element()
            })
            .collect();
        div().id("import-mapping").flex_1().min_h(px(220.)).overflow_y_scroll().py(px(4.)).bg(colors.content).children(rows).into_any_element()
    }

    fn footer_note(&self, cx: &App) -> SharedString {
        match self.workspace.read(cx).safe_mode() {
            SafeMode::ReadOnly => tr("Not imported: this connection is read-only (safe mode). Change Safe Mode in the connection settings to write."),
            SafeMode::ConfirmWrites => tr("You will be asked to confirm before anything is written."),
            SafeMode::Off => tr("All rows are inserted in one transaction."),
        }
    }
}

impl Sheet for ImportSheet {
    fn confirm(&mut self, _: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.phase {
            Phase::Setup => {
                if self.can_import(cx) {
                    self.start(cx);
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

impl Render for ImportSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let setup = self.phase.is_setup();
        let can_import = self.can_import(cx);
        let row_count = self.parsed.as_ref().map_or(0, |file| file.rows.len());
        let options = self.reading_options(cx);
        let content: AnyElement = if let Some(error) = self.parse_error.clone() {
            div()
                .flex_1()
                .child(div().flex().items_center().gap(px(6.)).text_color(system_red(cx)).child(Icon::new(IconName::TriangleAlert).size(px(14.))).child(error))
                .into_any_element()
        } else if let Some(file) = self.parsed.clone() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(12.))
                .opacity(options_opacity(&self.phase))
                .child(note(trf("%@ rows, %lld columns. Columns set to Skip get their default value.", &[&format_count(row_count as i64), &file.source_columns.len()]), cx))
                .child(self.mapping_list(&file, cx))
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };
        sheet_content(12.)
            .h(px(SHEET_HEIGHT))
            .child(sheet_title(trf("Import %@ into %@", &[&self.file.name, &self.table.name])))
            .child(options)
            .child(content)
            .when(setup, |content| {
                content.child(
                    button_row()
                        .child(div().flex_1().min_w_0().child(note(self.footer_note(cx), cx)))
                        .child(push_button("import-cancel").label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(
                            default_button("import-start")
                                .label(trf("Import %@ Rows", &[&format_count(row_count as i64)]))
                                .disabled(!can_import)
                                .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                        ),
                )
            })
            .children(status_view(&self.phase, None, Self::stop, cx))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use juiz_core::delimited_import::{DelimitedImport, ImportColumn};

    use super::{ReadError, initial_mapping, mapped_columns, read_import_file, source_label};

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn temp_file(name: &str, contents: &[u8]) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!("juiz-import-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn reads_shift_jis_and_guesses_the_delimiter() {
        let path = temp_file("people.csv", &[0x96, 0xBC, 0x91, 0x4F, 0x3B, 0x92, 0x6C, 0x0A, 0x41, 0x3B, 0x31, 0x0A]);
        let file = read_import_file(&path, 1_000).unwrap();
        assert_eq!(file.name, "people.csv");
        assert_eq!(file.text.as_str(), "名前;値\nA;1\n");
        assert_eq!(file.delimiter, ';');
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn tsv_files_use_tabs_and_large_or_binary_files_are_refused() {
        let tsv = temp_file("data.TSV", b"a,b,c\n1,2,3\n");
        assert_eq!(read_import_file(&tsv, 1_000).unwrap().delimiter, '\t');
        assert_eq!(read_import_file(&tsv, 4).unwrap_err(), ReadError::TooLarge(12));
        let binary = temp_file("image.csv", &[0xFF, 0xFE, 0x00, 0x81, 0xFF]);
        assert_eq!(read_import_file(&binary, 1_000).unwrap_err(), ReadError::NotText);
        assert!(matches!(read_import_file(&tsv.with_file_name("missing.csv"), 1_000), Err(ReadError::Io(_))));
        std::fs::remove_dir_all(tsv.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
    }

    #[test]
    fn maps_by_name_with_a_header_and_by_position_without() {
        let table = names(&["id", "display_name", "created_at"]);
        let with_header = DelimitedImport::parse("Display Name,ID\nAnn,1\n", ',', true).unwrap();
        assert_eq!(initial_mapping(&with_header, &table, true), HashMap::from([("id".to_string(), 1), ("display_name".to_string(), 0)]));
        let without_header = DelimitedImport::parse("1,Ann\n", ',', false).unwrap();
        assert_eq!(initial_mapping(&without_header, &table, false), HashMap::from([("id".to_string(), 0), ("display_name".to_string(), 1)]));
    }

    #[test]
    fn mapped_columns_follow_table_order_and_skip_unmapped() {
        let table = names(&["id", "name", "note"]);
        let mapping = HashMap::from([("note".to_string(), 0), ("id".to_string(), 2)]);
        assert_eq!(mapped_columns(&table, &mapping), vec![ImportColumn::new("id", 2), ImportColumn::new("note", 0)]);
    }

    #[test]
    fn labels_sources_with_a_shortened_example() {
        let file = DelimitedImport::parse("name,note,empty\nAnn,abcdefghijklmnopqrstuvwxyz,\n", ',', true).unwrap();
        let label = source_label(&file, 1);
        assert!(label.starts_with("note") && label.ends_with("abcdefghijklmnopqrstuvwx…"), "{label}");
        assert_eq!(source_label(&file, 2), "empty");
    }
}
