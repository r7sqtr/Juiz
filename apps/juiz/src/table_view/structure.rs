//! The structure of the open table: columns, indexes, foreign keys and triggers, with the column editor, the index
//! editor, and the preview of the statements a structure change runs.

use std::collections::HashSet;
use std::rc::Rc;

use juiz_core::schema_change::{ColumnDraft, SchemaChange};
use juiz_core::{ColumnDefinition, DatabaseKind, IndexDefinition, SchemaObjectKind};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::change_preview::{ChangePreview, open_change_preview};
use super::{SqlText, caption, controls};
use crate::assets::icon;
use crate::connections::appearance::{CONTROL_HEIGHT, SMALL_TEXT, default_button, group_box, labeled_row, push_button, sheet_field};
use crate::i18n::{tr, trf};
use crate::shell::chrome::Trigger;
use crate::theme::{CODE_FONT, Palette, ground_palette, holder_ground, palette};
use crate::workspace::{StructureDetails, StructureSection, Workspace, format_count};

const ROW_HEIGHT: f32 = 22.;
const HEADER_HEIGHT: f32 = 24.;
const CELL_PADDING: f32 = 10.;
const NUMBER_WIDTH: f32 = 36.;
const BODY_TEXT_SIZE: f32 = 13.;
const CODE_TEXT_SIZE: f32 = 12.;

/// Types offered next to the column form's type field.
pub fn common_types(kind: DatabaseKind) -> &'static [&'static str] {
    match kind {
        DatabaseKind::MySql => &["INT", "BIGINT", "TINYINT(1)", "DECIMAL(10,2)", "VARCHAR(255)", "TEXT", "DATE", "DATETIME", "TIMESTAMP", "JSON"],
        DatabaseKind::PostgreSql => &["integer", "bigint", "boolean", "numeric(10,2)", "varchar(255)", "text", "date", "timestamp", "timestamptz", "jsonb", "uuid"],
    }
}

/// The column form's fields as typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnFormValues {
    pub name: String,
    pub type_name: String,
    pub is_nullable: bool,
    pub default_expression: String,
    pub comment: String,
}

impl ColumnFormValues {
    /// The form for a new column, or for changing `column` whose default is `default_expression` as SQL.
    pub fn for_column(column: Option<&ColumnDefinition>, default_expression: Option<String>) -> Self {
        match column {
            Some(column) => Self {
                name: column.name.clone(),
                type_name: column.type_name.clone(),
                is_nullable: column.is_nullable,
                default_expression: default_expression.unwrap_or_default(),
                comment: column.comment.clone().unwrap_or_default(),
            },
            None => Self { is_nullable: true, ..Self::default() },
        }
    }

    /// The column the form describes, or `None` while the name or type is blank. A blank default or comment means
    /// none; a default is kept as typed.
    pub fn draft(&self) -> Option<ColumnDraft> {
        let name = self.name.trim();
        let type_name = self.type_name.trim();
        if name.is_empty() || type_name.is_empty() {
            return None;
        }
        let default_expression = (!self.default_expression.trim().is_empty()).then(|| self.default_expression.clone());
        let comment = (!self.comment.is_empty()).then(|| self.comment.clone());
        Some(ColumnDraft::new(name, type_name, self.is_nullable, default_expression, comment))
    }

    /// Adding the column, or changing `original` into it.
    pub fn change(&self, original: Option<&ColumnDefinition>) -> Option<SchemaChange> {
        let draft = self.draft()?;
        Some(match original {
            Some(original) => SchemaChange::ModifyColumn { original: original.clone(), draft },
            None => SchemaChange::AddColumn(draft),
        })
    }
}

/// The name an index gets until the user types one: `idx_<table>_<columns>`.
pub fn suggested_index_name(table: &str, columns: &[String]) -> String {
    if columns.is_empty() { String::new() } else { format!("idx_{table}_{}", columns.join("_")) }
}

/// Adds a column at the end of the index's columns, or takes it out.
pub fn toggle_index_column(chosen: &mut Vec<String>, column: &str, on: bool) {
    chosen.retain(|existing| existing != column);
    if on {
        chosen.push(column.to_string());
    }
}

/// "9 columns · Indexes 3 · Foreign keys 1 · Triggers 1" for the structure footer.
pub fn structure_summary(column_count: usize, details: &StructureDetails, is_table: bool) -> String {
    let mut parts = vec![trf("%lld columns", &[&column_count]).to_string()];
    if is_table && details.is_loaded {
        parts.push(trf("Indexes %lld", &[&details.indexes.len()]).to_string());
        parts.push(trf("Foreign keys %lld", &[&details.foreign_keys.len()]).to_string());
        parts.push(trf("Triggers %lld", &[&details.triggers.len()]).to_string());
    }
    parts.join(" · ")
}

/// The constraint an index belongs to, for the Constraint column.
pub fn index_constraint(index: &IndexDefinition) -> &'static str {
    if index.is_primary {
        "PRIMARY"
    } else if index.belongs_to_constraint {
        "UNIQUE"
    } else {
        ""
    }
}

/// The columns, indexes, foreign keys and triggers of the open table or view.
pub struct StructureView {
    workspace: Entity<Workspace>,
    selected_column: Option<String>,
    selected_index: Option<String>,
    definition: SqlText,
    _subscriptions: Vec<Subscription>,
}

impl StructureView {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let definition = SqlText::new("", window, cx);
        let subscriptions = vec![cx.observe_in(&workspace, window, |this, _, window, cx| this.sync(window, cx))];
        let mut view = Self { workspace, selected_column: None, selected_index: None, definition, _subscriptions: subscriptions };
        view.sync(window, cx);
        view
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (definition, columns, indexes) = {
            let workspace = self.workspace.read(cx);
            let columns: HashSet<String> = workspace.columns().iter().map(|column| column.name.clone()).collect();
            let indexes: HashSet<String> = workspace.structure_details().indexes.iter().map(|index| index.name.clone()).collect();
            (workspace.definition().map(str::to_string), columns, indexes)
        };
        if let Some(text) = definition {
            self.definition.set(&text, window, cx);
        }
        if self.selected_column.as_ref().is_some_and(|name| !columns.contains(name)) {
            self.selected_column = None;
        }
        if self.selected_index.as_ref().is_some_and(|name| !indexes.contains(name)) {
            self.selected_index = None;
        }
        cx.notify();
    }

    fn selected_column(&self, cx: &App) -> Option<ColumnDefinition> {
        let name = self.selected_column.as_ref()?;
        self.workspace.read(cx).columns().iter().find(|column| &column.name == name).cloned()
    }

    fn selected_index(&self, cx: &App) -> Option<IndexDefinition> {
        let name = self.selected_index.as_ref()?;
        self.workspace.read(cx).structure_details().indexes.iter().find(|index| &index.name == name).cloned()
    }

    fn is_read_only(&self, cx: &App) -> bool {
        self.workspace.read(cx).structure_read_only_reason().is_some()
    }

    /// Opens the column form: a new column for `None`, otherwise the named column.
    pub fn open_column_editor(&mut self, column: Option<ColumnDefinition>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) || column.as_ref().is_some_and(ColumnDefinition::is_generated) {
            return;
        }
        let workspace = self.workspace.read(cx);
        let values = ColumnFormValues::for_column(column.as_ref(), column.as_ref().and_then(|column| workspace.default_expression(column)));
        let kind = workspace.kind();
        let structure = cx.entity().downgrade();
        open_column_form(column, values, kind, structure, window, cx);
    }

    pub fn edit_selected_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(column) = self.selected_column(cx) {
            self.open_column_editor(Some(column), window, cx);
        }
    }

    pub fn delete_selected_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(column) = self.selected_column(cx) else {
            return;
        };
        if self.workspace.read(cx).columns().len() > 1 {
            self.preview(SchemaChange::DropColumn(column.name), window, cx);
        }
    }

    pub fn add_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return;
        }
        let workspace = self.workspace.read(cx);
        let table = workspace.opened_object().map(|object| object.name.clone()).unwrap_or_default();
        let columns: Vec<String> = workspace.columns().iter().map(|column| column.name.clone()).collect();
        let structure = cx.entity().downgrade();
        open_index_form(table, columns, structure, window, cx);
    }

    pub fn delete_selected_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_index(cx).filter(|index| !index.belongs_to_constraint) {
            self.preview(SchemaChange::DropIndex(index.name), window, cx);
        }
    }

    /// Shows the statements `change` runs and runs them when the user confirms.
    pub fn preview(&mut self, change: SchemaChange, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| workspace.preview_schema_change(change, cx));
        let workspace = self.workspace.read(cx);
        let Some(statements) = workspace.schema_change_preview().map(|preview| preview.statements.clone()) else {
            return;
        };
        let preview = ChangePreview {
            title: tr("Change the structure?"),
            message: if workspace.kind() == DatabaseKind::MySql {
                tr("MySQL commits each structure change as it runs, so it cannot be undone from Juiz.")
            } else {
                tr("These statements run in one transaction. If any of them fails, nothing changes.")
            },
            sql: statements.iter().map(|statement| format!("{statement};")).collect::<Vec<_>>().join("\n"),
            commit_title: "RUN".into(),
            profile: workspace.profile().clone(),
            database: workspace.confirmation_name(),
            safe_mode: workspace.safe_mode(),
        };
        let running = self.workspace.clone();
        let cancelling = self.workspace.clone();
        open_change_preview(
            preview,
            self.workspace.clone(),
            Workspace::is_applying_schema_change,
            move |window, cx| {
                let applying = running.update(cx, |workspace, cx| {
                    workspace.set_error(None, cx);
                    workspace.run_schema_change(cx)
                });
                window
                    .spawn(cx, async move |cx| {
                        if applying.await {
                            let _ = cx.update(|window, cx| window.close_dialog(cx));
                        }
                    })
                    .detach();
            },
            move |_, cx| cancelling.update(cx, |workspace, cx| workspace.cancel_schema_change(cx)),
            window,
            cx,
        );
    }

    fn select_section(&mut self, section: StructureSection, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.structure_section = section;
            cx.notify();
        });
    }

    fn section_bar(&self, section: StructureSection, is_table: bool, cx: &mut Context<Self>) -> AnyElement {
        let ground = ground_palette(cx).window;
        let mut sections = vec![(StructureSection::Columns, tr("Columns"))];
        if is_table {
            sections.extend([(StructureSection::Indexes, tr("Indexes")), (StructureSection::ForeignKeys, tr("Foreign Keys")), (StructureSection::Triggers, tr("Triggers"))]);
        }
        let view = cx.entity().downgrade();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .px(px(14.))
            .h(px(40.))
            .bg(ground)
            .child(controls::segmented(
                "structure-sections",
                sections,
                section,
                move |chosen, _, cx| {
                    let _ = view.update(cx, |this, cx| this.select_section(chosen, cx));
                },
                cx,
            ))
            .into_any_element()
    }

    fn columns_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        let columns = workspace.columns().to_vec();
        let foreign_key_columns: HashSet<String> = workspace.structure_details().foreign_keys.iter().flat_map(|key| key.columns.iter().cloned()).collect();
        let read_only = workspace.structure_read_only_reason().is_some();
        let can_delete = columns.len() > 1 && !read_only;
        let headers = [(tr("Name"), None), (tr("Type"), None), ("NULL".into(), Some(90.)), (tr("Default"), None), (tr("Extra"), None), (tr("Comment"), None)];
        let rows: Vec<AnyElement> = columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let name = column.name.clone();
                let selected = self.selected_column.as_deref() == Some(column.name.as_str());
                let selecting = name.clone();
                let right_selecting = name.clone();
                let menu_column = column.clone();
                let structure = cx.entity().downgrade();
                let tags = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(column.name.clone()))
                    .when(column.is_primary_key, |cell| cell.child(key_tag("PK", colors)))
                    .when(foreign_key_columns.contains(&column.name), |cell| cell.child(key_tag("FK", colors)));
                table_row(("structure-column", index), selected, colors)
                    .child(number_cell(index + 1, colors))
                    .child(flexible_cell(colors).child(tags))
                    .child(code_cell(colors).child(column.type_name.clone()))
                    .child(fixed_cell(90., colors).child(if column.is_nullable { "NULL" } else { "NOT NULL" }))
                    .child(code_cell(colors).text_color(colors.secondary).child(column.default_value.clone().unwrap_or_default()))
                    .child(flexible_cell(colors).text_color(colors.secondary).child(column.extra.clone().unwrap_or_default()))
                    .child(flexible_cell(colors).text_color(colors.secondary).child(column.comment.clone().unwrap_or_default()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_column = Some(selecting.clone());
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            this.selected_column = Some(right_selecting.clone());
                            cx.notify();
                        }),
                    )
                    .context_menu(move |menu, _, _| {
                        let editing = structure.clone();
                        let deleting = structure.clone();
                        let column = menu_column.clone();
                        menu.item(PopupMenuItem::new(tr("Edit Column")).disabled(read_only || column.is_generated()).on_click(move |_, window, cx| {
                            let column = column.clone();
                            let _ = editing.update(cx, |this, cx| this.open_column_editor(Some(column), window, cx));
                        }))
                        .item(PopupMenuItem::new(tr("Delete Column")).disabled(!can_delete).on_click(move |_, window, cx| {
                            let _ = deleting.update(cx, |this, cx| this.delete_selected_column(window, cx));
                        }))
                    })
                    .into_any_element()
            })
            .collect();
        structure_table("structure-columns", &headers, rows, colors, ground_palette(cx))
    }

    fn indexes_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let indexes = self.workspace.read(cx).structure_details().indexes.clone();
        let headers = [(tr("Name"), None), (tr("Columns"), None), (tr("Unique"), Some(60.)), (tr("Type"), Some(80.)), (tr("Constraint"), Some(90.))];
        let rows: Vec<AnyElement> = indexes
            .iter()
            .enumerate()
            .map(|(position, index)| {
                let selected = self.selected_index.as_deref() == Some(index.name.as_str());
                let selecting = index.name.clone();
                table_row(("structure-index", position), selected, colors)
                    .child(number_cell(position + 1, colors))
                    .child(flexible_cell(colors).child(index.name.clone()))
                    .child(code_cell(colors).child(index.columns.join(", ")))
                    .child(fixed_cell(60., colors).child(if index.is_unique { tr("YES") } else { tr("NO") }))
                    .child(fixed_cell(80., colors).child(index.method.clone().unwrap_or_default()))
                    .child(fixed_cell(90., colors).child(index_constraint(index)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_index = Some(selecting.clone());
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        structure_table("structure-indexes", &headers, rows, colors, ground_palette(cx))
    }

    fn foreign_keys_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let keys = self.workspace.read(cx).structure_details().foreign_keys.clone();
        let headers = [(tr("Name"), None), (tr("Columns"), None), (tr("References"), None), (tr("On Update"), Some(90.)), (tr("On Delete"), Some(90.))];
        let rows: Vec<AnyElement> = keys
            .iter()
            .enumerate()
            .map(|(position, key)| {
                let references = format!("{} ({})", key.referenced_table.name, key.referenced_columns.join(", "));
                table_row(("structure-foreign-key", position), false, colors)
                    .child(number_cell(position + 1, colors))
                    .child(flexible_cell(colors).child(key.name.clone()))
                    .child(code_cell(colors).child(key.columns.join(", ")))
                    .child(code_cell(colors).child(references))
                    .child(fixed_cell(90., colors).child(key.on_update.clone()))
                    .child(fixed_cell(90., colors).child(key.on_delete.clone()))
                    .into_any_element()
            })
            .collect();
        structure_table("structure-foreign-keys", &headers, rows, colors, ground_palette(cx))
    }

    fn triggers_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let triggers = self.workspace.read(cx).structure_details().triggers.clone();
        let headers = [(tr("Name"), None), (tr("Timing"), Some(80.)), (tr("Event"), Some(120.)), (tr("Definition"), None)];
        let rows: Vec<AnyElement> = triggers
            .iter()
            .enumerate()
            .map(|(position, trigger)| {
                let definition: SharedString = trigger.definition.clone().into();
                let tip = definition.clone();
                table_row(("structure-trigger", position), false, colors)
                    .child(number_cell(position + 1, colors))
                    .child(flexible_cell(colors).child(trigger.name.clone()))
                    .child(fixed_cell(80., colors).child(trigger.timing.clone()))
                    .child(fixed_cell(120., colors).child(trigger.event.clone()))
                    .child(
                        code_cell(colors)
                            .id(("structure-trigger-definition", position))
                            .child(definition.replace('\n', " "))
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)),
                    )
                    .into_any_element()
            })
            .collect();
        structure_table("structure-triggers", &headers, rows, colors, ground_palette(cx))
    }
}

/// The structure's "⋯" menu: editing and deleting the selected column, and adding or deleting an index.
pub fn structure_menu(structure: &Entity<StructureView>, menu: PopupMenu, cx: &App) -> PopupMenu {
    let view = structure.read(cx);
    let column = view.selected_column(cx);
    let index = view.selected_index(cx);
    let column_count = view.workspace.read(cx).columns().len();
    let weak = structure.downgrade();
    let item = |label: SharedString, enabled: bool, run: fn(&mut StructureView, &mut Window, &mut Context<StructureView>)| {
        let weak = weak.clone();
        PopupMenuItem::new(label).disabled(!enabled).on_click(move |_, window, cx| {
            let _ = weak.update(cx, |view, cx| run(view, window, cx));
        })
    };
    menu.item(item(tr("Edit Selected Column"), column.as_ref().is_some_and(|column| !column.is_generated()), StructureView::edit_selected_column))
        .item(item(tr("Delete Selected Column"), column.is_some() && column_count > 1, StructureView::delete_selected_column))
        .separator()
        .item(item(tr("Add Index"), true, StructureView::add_index))
        .item(item(tr("Delete Selected Index"), index.is_some_and(|index| !index.belongs_to_constraint), StructureView::delete_selected_index))
}

fn key_tag(text: &'static str, colors: &Palette) -> Div {
    div().flex_none().px(px(3.)).rounded(px(3.)).bg(colors.chip).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(colors.secondary).child(text)
}

fn table_row(id: impl Into<ElementId>, selected: bool, colors: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .h(px(ROW_HEIGHT))
        .border_b_1()
        .border_color(colors.grid)
        .when(selected, |row| row.bg(colors.selection).text_color(colors.selection_text))
}

fn number_cell(number: usize, colors: &Palette) -> Div {
    div()
        .flex_none()
        .w(px(NUMBER_WIDTH))
        .h_full()
        .flex()
        .items_center()
        .justify_end()
        .px(px(6.))
        .border_r_1()
        .border_color(colors.grid)
        .text_color(colors.secondary)
        .child(format_count(number as i64))
}

fn flexible_cell(colors: &Palette) -> Div {
    div().flex_1().min_w_0().h_full().flex().items_center().px(px(CELL_PADDING)).overflow_hidden().whitespace_nowrap().text_ellipsis().border_r_1().border_color(colors.grid)
}

/// A flexible cell in the code font, as the Swift tables show types, column lists and definitions.
fn code_cell(colors: &Palette) -> Div {
    flexible_cell(colors).font_family(CODE_FONT).text_size(px(CODE_TEXT_SIZE))
}

fn fixed_cell(width: f32, colors: &Palette) -> Div {
    div().flex_none().w(px(width)).h_full().flex().items_center().px(px(CELL_PADDING)).overflow_hidden().whitespace_nowrap().text_ellipsis().border_r_1().border_color(colors.grid)
}

/// A header and rows in the structure's table style. `headers` pairs titles with fixed widths; `None` shares the rest.
/// The header and the rows paint their grounds from `grounds` side by side.
fn structure_table(id: &'static str, headers: &[(SharedString, Option<f32>)], rows: Vec<AnyElement>, colors: &Palette, grounds: &Palette) -> AnyElement {
    let header = div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(HEADER_HEIGHT))
        .bg(grounds.header)
        .border_b_1()
        .border_color(colors.separator)
        .text_size(px(12.))
        .text_color(colors.secondary)
        .child(div().flex_none().w(px(NUMBER_WIDTH)).h_full().border_r_1().border_color(colors.grid))
        .children(headers.iter().map(|(title, width)| match width {
            Some(width) => fixed_cell(*width, colors).child(title.clone()),
            None => flexible_cell(colors).child(title.clone()),
        }));
    div()
        .flex()
        .flex_col()
        .size_full()
        .text_size(px(BODY_TEXT_SIZE))
        .child(header)
        .child(div().id(id).flex().flex_col().flex_1().min_h_0().overflow_y_scroll().bg(grounds.content).children(rows))
        .into_any_element()
}

impl Render for StructureView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let workspace = self.workspace.read(cx);
        let is_table = workspace.opened_object().is_some_and(|object| object.kind == SchemaObjectKind::Table);
        let section = if is_table { workspace.structure_section } else { StructureSection::Columns };
        let summary = structure_summary(workspace.columns().len(), workspace.structure_details(), is_table);
        let has_definition = workspace.definition().is_some();
        let content = match section {
            StructureSection::Columns => self.columns_table(cx),
            StructureSection::Indexes => self.indexes_table(cx),
            StructureSection::ForeignKeys => self.foreign_keys_table(cx),
            StructureSection::Triggers => self.triggers_table(cx),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(self.section_bar(section, is_table, cx))
            .child(div().flex_1().min_h_0().bg(holder_ground(colors.content, cx)).child(content))
            .when(has_definition, |view| {
                view.child(div().flex_none().h(px(220.)).border_t_1().border_color(colors.separator).bg(ground_palette(cx).content).p(px(14.)).child(self.definition.element()))
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(px(14.))
                    .h(px(24.))
                    .border_t_1()
                    .border_color(colors.separator)
                    .bg(ground_palette(cx).window)
                    .text_size(px(12.))
                    .text_color(colors.secondary)
                    .font_features(controls::tabular_digits())
                    .child(summary),
            )
    }
}

/// The column form's state while its dialog is open.
struct ColumnForm {
    name: Entity<InputState>,
    type_name: Entity<InputState>,
    default_expression: Entity<InputState>,
    comment: Entity<InputState>,
    is_nullable: bool,
    _subscriptions: Vec<Subscription>,
}

impl ColumnForm {
    fn values(&self, cx: &App) -> ColumnFormValues {
        ColumnFormValues {
            name: self.name.read(cx).value().to_string(),
            type_name: self.type_name.read(cx).value().to_string(),
            is_nullable: self.is_nullable,
            default_expression: self.default_expression.read(cx).value().to_string(),
            comment: self.comment.read(cx).value().to_string(),
        }
    }
}

fn text_field(value: &str, placeholder: Option<SharedString>, window: &mut Window, cx: &mut Context<ColumnForm>) -> Entity<InputState> {
    let value = value.to_string();
    cx.new(|cx| {
        let mut state = InputState::new(window, cx);
        if let Some(placeholder) = placeholder {
            state = state.placeholder(placeholder);
        }
        state.set_value(value, window, cx);
        state
    })
}

/// The width of the labels of the column and index forms.
const FORM_LABEL_WIDTH: f32 = 80.;

/// A sheet's title, in the Swift app's headline style.
fn sheet_title(text: SharedString) -> Div {
    div().text_size(px(13.)).font_weight(FontWeight::BOLD).child(text)
}

/// The borderless menu button beside the type field: a list icon and a chevron.
fn common_types_button(type_field: Entity<InputState>, kind: DatabaseKind, cx: &App) -> impl IntoElement {
    let colors = palette(cx);
    Trigger::new("column-common-types")
        .open_background(colors.hover)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.))
        .h(CONTROL_HEIGHT)
        .px(px(4.))
        .rounded(px(4.))
        .text_color(colors.label)
        .hover(|style| style.bg(colors.hover))
        .child(Icon::new(IconName::Frame).path(icon("list")).size(px(14.)))
        .child(Icon::new(IconName::ChevronDown).size(px(10.)).text_color(colors.secondary))
        .dropdown_menu(move |mut menu, _, _| {
            for type_name in common_types(kind) {
                let field = type_field.clone();
                menu = menu.item(PopupMenuItem::new(*type_name).on_click(move |_, window, cx| {
                    field.update(cx, |input, cx| input.set_value(*type_name, window, cx));
                }));
            }
            menu
        })
}

pub(super) fn open_column_form(original: Option<ColumnDefinition>, values: ColumnFormValues, kind: DatabaseKind, structure: WeakEntity<StructureView>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| {
        let name = text_field(&values.name, None, window, cx);
        let type_name = text_field(&values.type_name, None, window, cx);
        let default_expression = text_field(&values.default_expression, Some(tr("None. SQL such as 0, 'text' or CURRENT_TIMESTAMP")), window, cx);
        let comment = text_field(&values.comment, None, window, cx);
        let subscriptions = [&name, &type_name, &default_expression, &comment]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        ColumnForm { name, type_name, default_expression, comment, is_nullable: values.is_nullable, _subscriptions: subscriptions }
    });
    let first = form.read(cx).name.clone();
    let title = if original.is_some() { tr("Edit Column") } else { tr("Add Column") };
    let reviewing = form.clone();
    let review: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, cx| {
        let Some(change) = reviewing.read(cx).values(cx).change(original.as_ref()) else {
            return;
        };
        window.close_dialog(cx);
        let _ = structure.update(cx, |view, cx| view.preview(change, window, cx));
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let colors = palette(cx);
        let state = form.read(cx);
        let can_review = state.values(cx).draft().is_some();
        let type_field = state.type_name.clone();
        let toggling = form.clone();
        let review_on_return = review.clone();
        let review_on_click = review.clone();
        let label_width = px(FORM_LABEL_WIDTH);
        dialog.w(px(520.)).close_button(false).overlay_closable(false).on_ok(move |_, window, cx| {
            review_on_return(window, cx);
            false
        }).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(sheet_title(title.clone()))
                .child(
                    group_box(cx)
                        .text_size(SMALL_TEXT)
                        .child(labeled_row(tr("Name"), label_width, sheet_field(&state.name, cx)))
                        .child(labeled_row(
                            tr("Type"),
                            label_width,
                            div().flex().items_center().gap(px(6.)).w_full().child(div().flex_1().min_w_0().child(sheet_field(&state.type_name, cx))).child(common_types_button(type_field, kind, cx)),
                        ))
                        .child(labeled_row(
                            SharedString::default(),
                            label_width,
                            Checkbox::new("column-nullable").label(tr("Allow NULL")).checked(state.is_nullable).on_click(move |checked, _, cx| {
                                let checked = *checked;
                                toggling.update(cx, |form, cx| {
                                    form.is_nullable = checked;
                                    cx.notify();
                                });
                            }),
                        ))
                        .child(labeled_row(tr("Default"), label_width, sheet_field(&state.default_expression, cx)))
                        .child(labeled_row(tr("Comment"), label_width, sheet_field(&state.comment, cx))),
                )
                .child(div().text_size(px(12.)).text_color(colors.secondary).child(tr("The default is SQL: put text in single quotes.")))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(push_button("column-cancel").child(caption(tr("Cancel"))).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(default_button("column-review").child(caption(tr("Review SQL"))).disabled(!can_review).on_click(move |_, window, cx| review_on_click(window, cx))),
                ),
        )
    });
    first.update(cx, |input, cx| input.focus(window, cx));
}

/// The index form's state while its dialog is open.
struct IndexForm {
    table: String,
    columns: Vec<String>,
    name: Entity<InputState>,
    chosen: Vec<String>,
    is_unique: bool,
    is_name_edited: bool,
    _subscription: Subscription,
}

impl IndexForm {
    fn toggle(&mut self, column: &str, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        toggle_index_column(&mut self.chosen, column, on);
        if !self.is_name_edited {
            let name = suggested_index_name(&self.table, &self.chosen);
            self.name.update(cx, |input, cx| input.set_value(name, window, cx));
        }
        cx.notify();
    }
}

pub(super) fn open_index_form(table: String, columns: Vec<String>, structure: WeakEntity<StructureView>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| {
        let name = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe(&name, |form: &mut IndexForm, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                form.is_name_edited = true;
                cx.notify();
            }
        });
        IndexForm { table, columns, name, chosen: Vec::new(), is_unique: false, is_name_edited: false, _subscription: subscription }
    });
    let first = form.read(cx).name.clone();
    let reviewing = form.clone();
    let review: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, cx| {
        let form = reviewing.read(cx);
        let name = form.name.read(cx).value().trim().to_string();
        if form.chosen.is_empty() || name.is_empty() {
            return;
        }
        let change = SchemaChange::AddIndex { name, columns: form.chosen.clone(), is_unique: form.is_unique };
        window.close_dialog(cx);
        let _ = structure.update(cx, |view, cx| view.preview(change, window, cx));
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let colors = palette(cx);
        let state = form.read(cx);
        let name_value = state.name.read(cx).value().trim().to_string();
        let can_review = !state.chosen.is_empty() && !name_value.is_empty();
        let rows: Vec<AnyElement> = state
            .columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let position = state.chosen.iter().position(|chosen| chosen == column);
                let toggling = form.clone();
                let name = column.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(26.))
                    .border_b_1()
                    .border_color(colors.grid)
                    .child(div().flex_1().min_w_0().child(Checkbox::new(("index-column", index)).label(column.clone()).checked(position.is_some()).on_click(move |checked, window, cx| {
                        let checked = *checked;
                        toggling.update(cx, |form, cx| form.toggle(&name, checked, window, cx));
                    })))
                    .when_some(position, |row, position| {
                        row.child(div().text_size(px(12.)).text_color(colors.secondary).font_features(controls::tabular_digits()).child((position + 1).to_string()))
                    })
                    .into_any_element()
            })
            .collect();
        let unique = form.clone();
        let review_on_return = review.clone();
        let review_on_click = review.clone();
        let label_width = px(FORM_LABEL_WIDTH);
        dialog.w(px(480.)).close_button(false).overlay_closable(false).on_ok(move |_, window, cx| {
            review_on_return(window, cx);
            false
        }).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .h(px(448.))
                .child(sheet_title(tr("Add Index")))
                .child(
                    group_box(cx)
                        .text_size(SMALL_TEXT)
                        .child(labeled_row(tr("Name"), label_width, sheet_field(&state.name, cx)))
                        .child(labeled_row(
                            SharedString::default(),
                            label_width,
                            Checkbox::new("index-unique").label(tr("Unique")).checked(state.is_unique).on_click(move |checked, _, cx| {
                                let checked = *checked;
                                unique.update(cx, |form, cx| {
                                    form.is_unique = checked;
                                    cx.notify();
                                });
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(160.))
                        .gap(px(6.))
                        .child(div().text_size(px(12.)).text_color(colors.secondary).child(tr("Columns, in index order")))
                        .child(div().id("index-columns").flex_1().min_h_0().overflow_y_scroll().rounded(px(6.)).border_1().border_color(colors.separator).bg(colors.content).children(rows)),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(push_button("index-cancel").child(caption(tr("Cancel"))).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(default_button("index-review").child(caption(tr("Review SQL"))).disabled(!can_review).on_click(move |_, window, cx| review_on_click(window, cx))),
                ),
        )
    });
    first.update(cx, |input, cx| input.focus(window, cx));
}

#[cfg(test)]
mod tests {
    use juiz_core::schema_change::{ColumnDraft, SchemaChange, default_expression};
    use juiz_core::{ColumnDefinition, ConnectionConfiguration, DatabaseKind, IndexDefinition, TableReference};

    use super::{ColumnFormValues, common_types, index_constraint, structure_summary, suggested_index_name, toggle_index_column};
    use crate::workspace::StructureDetails;

    fn column() -> ColumnDefinition {
        ColumnDefinition {
            name: "status".into(),
            type_name: "varchar(20)".into(),
            is_nullable: false,
            default_value: Some("pending".into()),
            comment: Some("order state".into()),
            ..ColumnDefinition::default()
        }
    }

    #[test]
    fn fills_the_form_from_a_column_or_for_a_new_one() {
        let values = ColumnFormValues::for_column(Some(&column()), Some("'pending'".into()));
        assert_eq!(values.name, "status");
        assert_eq!(values.default_expression, "'pending'");
        assert_eq!(values.comment, "order state");
        assert!(!values.is_nullable);
        let fresh = ColumnFormValues::for_column(None, None);
        assert!(fresh.is_nullable);
        assert!(fresh.name.is_empty());
    }

    #[test]
    fn turns_the_form_into_a_draft() {
        let mut values = ColumnFormValues { name: "  note ".into(), type_name: " text ".into(), is_nullable: true, default_expression: "  ".into(), comment: String::new() };
        assert_eq!(values.draft(), Some(ColumnDraft::new("note", "text", true, None, None)));
        values.default_expression = " 'x' ".into();
        values.comment = "memo".into();
        assert_eq!(values.draft(), Some(ColumnDraft::new("note", "text", true, Some(" 'x' ".into()), Some("memo".into()))));
        values.type_name = "   ".into();
        assert_eq!(values.draft(), None);
    }

    #[test]
    fn adds_or_modifies_columns() {
        let values = ColumnFormValues::for_column(Some(&column()), None);
        assert!(matches!(values.change(None), Some(SchemaChange::AddColumn(_))));
        assert!(matches!(values.change(Some(&column())), Some(SchemaChange::ModifyColumn { .. })));
    }

    #[test]
    fn suggests_index_names_in_column_order() {
        let mut chosen = Vec::new();
        toggle_index_column(&mut chosen, "user_id", true);
        toggle_index_column(&mut chosen, "created_at", true);
        assert_eq!(suggested_index_name("orders", &chosen), "idx_orders_user_id_created_at");
        toggle_index_column(&mut chosen, "user_id", false);
        toggle_index_column(&mut chosen, "user_id", true);
        assert_eq!(chosen, vec!["created_at".to_string(), "user_id".to_string()]);
        assert_eq!(suggested_index_name("orders", &[]), "");
    }

    #[test]
    fn summarizes_the_structure() {
        let details = StructureDetails::default();
        assert_eq!(structure_summary(9, &details, true), "9 columns");
        let loaded = StructureDetails { is_loaded: true, ..StructureDetails::default() };
        assert_eq!(structure_summary(9, &loaded, true), "9 columns · Indexes 0 · Foreign keys 0 · Triggers 0");
        assert_eq!(structure_summary(2, &loaded, false), "2 columns");
    }

    fn test_password() -> String {
        let path = std::env::var("JUIZ_TEST_DB_PASSWORD_FILE").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../docker/secrets/test-db-password").to_string());
        std::fs::read_to_string(path).map(|contents| contents.trim().to_string()).unwrap_or_default()
    }

    #[tokio::test]
    async fn column_and_index_forms_run_on_the_test_databases() {
        if std::env::var("JUIZ_ITEST").as_deref() != Ok("1") {
            return;
        }
        for (kind, port, schema) in [(DatabaseKind::MySql, 33084, "juiz_test"), (DatabaseKind::MySql, 33114, "juiz_test"), (DatabaseKind::PostgreSql, 54318, "public")] {
            let mut configuration = ConnectionConfiguration::new(kind, "127.0.0.1", "juiz");
            configuration.port = port;
            configuration.password = Some(test_password());
            configuration.database = Some("juiz_test".into());
            configuration.connect_timeout = std::time::Duration::from_secs(5);
            let connection = juiz_db::Connection::connect(&configuration).await.unwrap_or_else(|error| panic!("port {port}: {error}"));
            let dialect = connection.dialect();
            let table_name = format!("juiz_structure_form_{port}");
            let table = TableReference::new(Some(schema.into()), table_name.clone());
            let qualified = dialect.qualified_name(&table);
            connection.execute(&format!("DROP TABLE IF EXISTS {qualified}")).await.unwrap_or_else(|error| panic!("port {port}: {error}"));
            connection.execute(&format!("CREATE TABLE {qualified} (id INT PRIMARY KEY)")).await.unwrap_or_else(|error| panic!("port {port}: {error}"));

            let added = ColumnFormValues { name: "note".into(), type_name: common_types(kind)[4].into(), is_nullable: true, default_expression: "'x'".into(), comment: "memo".into() };
            let statements = added.change(None).unwrap().statements(&table, &dialect);
            connection.apply(&statements).await.unwrap_or_else(|error| panic!("port {port}: {statements:?}: {error}"));
            let columns = connection.columns(&table).await.unwrap();
            let note = columns.iter().find(|column| column.name == "note").unwrap_or_else(|| panic!("port {port}: no column"));
            assert!(note.is_nullable, "port {port}");
            assert_eq!(note.comment.as_deref(), Some("memo"), "port {port}");

            let mut edited = ColumnFormValues::for_column(Some(note), default_expression(note, &dialect, connection.is_mariadb()));
            assert!(!edited.default_expression.is_empty(), "port {port}");
            edited.is_nullable = false;
            let statements = edited.change(Some(note)).unwrap().statements(&table, &dialect);
            connection.apply(&statements).await.unwrap_or_else(|error| panic!("port {port}: {statements:?}: {error}"));
            let columns = connection.columns(&table).await.unwrap();
            assert!(!columns.iter().find(|column| column.name == "note").unwrap().is_nullable, "port {port}");

            let mut chosen = Vec::new();
            toggle_index_column(&mut chosen, "note", true);
            let name = suggested_index_name(&table_name, &chosen);
            let statements = SchemaChange::AddIndex { name: name.clone(), columns: chosen, is_unique: false }.statements(&table, &dialect);
            connection.apply(&statements).await.unwrap_or_else(|error| panic!("port {port}: {statements:?}: {error}"));
            let indexes = connection.indexes(&table).await.unwrap();
            assert!(indexes.iter().any(|index| index.name == name && index_constraint(index).is_empty()), "port {port}: {indexes:?}");
            assert!(indexes.iter().any(|index| !index_constraint(index).is_empty()), "port {port}: {indexes:?}");

            connection.execute(&format!("DROP TABLE {qualified}")).await.unwrap_or_else(|error| panic!("port {port}: {error}"));
            let _ = connection.close().await;
        }
    }

    #[test]
    fn labels_index_constraints() {
        let index = IndexDefinition { name: "PRIMARY".into(), columns: vec!["id".into()], is_unique: true, is_primary: true, method: None, belongs_to_constraint: true };
        assert_eq!(index_constraint(&index), "PRIMARY");
        assert_eq!(index_constraint(&IndexDefinition { is_primary: false, ..index.clone() }), "UNIQUE");
        assert_eq!(index_constraint(&IndexDefinition { is_primary: false, belongs_to_constraint: false, ..index }), "");
    }
}
