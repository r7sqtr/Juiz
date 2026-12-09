use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use juiz_core::delimited_import::DelimitedImport;
use juiz_core::result_tools::SelectionStatistics;
use juiz_core::ErrorKind;
use juiz_session::StatementResult;
use gpui_kit::component::button::*;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::logic;
use super::split::{EditorSplit, own_press};
use super::style::{extra_colors, on_accent, play_symbol};
use super::tab::{GridKey, QueryTab, TabId};
use super::tabs::{QueryTabs, QueryTabsEvent};
use crate::assets::icon;
use crate::commands::{
    CloseTab, DiscardChanges, Export, Find, FindNext, FindPrevious, FormatSql, NewQueryTab, NextQueryTab, OpenSqlFile, PreviousQueryTab, ReviewAndCommit, RunAll,
    RunSelection, RunStatement, SaveSql, SaveSqlAs, ShowEditorSettings, ShowQueryHistory, StopQuery, command, display_keys,
};
use crate::connections::appearance::{default_button, push_button, sheet_field};
use crate::grid::{DataGrid, GridEvent};
use crate::i18n::{tr, trf};
use crate::inspector::{InspectorEvent, InspectorView};
use crate::settings::Settings;
use crate::shell::chrome::Trigger;
use crate::sql_editor::{EditorProblem, SqlEditor, SqlEditorEvent};
use crate::table_view::controls::tabular_digits;
use crate::table_view::statistics_details;
use crate::theme::{CODE_FONT, ground_palette, holder_ground, is_see_through, palette, tinted};
use crate::vim::VimMode;
use crate::workspace::{CenterView, Workspace, format_count};

const TAB_BAR_HEIGHT: f32 = 32.;
const TAB_WIDTH: f32 = 180.;
const TAB_PADDING: f32 = 8.;
const TAB_CLOSE_SIZE: f32 = 16.;
const TAB_DOT_SIZE: f32 = 7.;
const NEW_TAB_BUTTON_WIDTH: f32 = 34.;
const BAR_HEIGHT: f32 = 44.;
const BAR_BUTTON_HEIGHT: f32 = 22.;
const BAR_SEPARATOR_HEIGHT: f32 = 18.;
const RESULT_TABS_HEIGHT: f32 = 32.;
const RESULT_TAB_HEIGHT: f32 = 22.;
const PENDING_BAR_HEIGHT: f32 = 36.;
const FOOTER_HEIGHT: f32 = 24.;
const ERROR_MESSAGE_WIDTH: f32 = 560.;
const EMPTY_STATE_DETAIL_LINES: usize = 3;
const RENAME_FIELD_WIDTH: f32 = 280.;
const GRIP_HEIGHT: f32 = 8.;
const TICK: Duration = Duration::from_millis(100);
const STATEMENT_TIP_LENGTH: usize = 500;

/// What a [`QueryView`] reports to the pane holding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryViewEvent {
    /// The view shows another tab, chosen in its tab bar or after its tab closed.
    ShownTabChanged(TabId),
    /// "Open on the Right" was chosen in the tab bar's context menu.
    OpenOnRight(TabId),
    /// The view got keyboard focus; commands and the inspector follow it.
    Activated,
}

/// The center of a workspace in SQL mode: the tab bar, the SQL editor, the run controls and the results.
/// Without a pinned tab it shows the workspace's selected tab; with one, that tab, as the other pane of a split.
pub struct QueryView {
    entity_id: EntityId,
    tabs: Entity<QueryTabs>,
    workspace: Entity<Workspace>,
    inspector: Entity<InspectorView>,
    pinned: Option<TabId>,
    /// Whether the view shows each tab's text through a mirror of the tab's editor rather than the editor itself.
    mirrors_text: bool,
    other_pane_tab: Option<TabId>,
    focus: FocusHandle,
    shown: Option<Entity<QueryTab>>,
    last_center: CenterView,
    /// The tab whose connection was opened when this view first showed it.
    warmed: Option<TabId>,
    /// Second views of a tab's text, for a pinned view; a tab's own editor is shown by the main pane.
    mirrors: HashMap<TabId, (Entity<SqlEditor>, Subscription)>,
    grid: Entity<DataGrid>,
    grid_key: Option<GridKey>,
    statistics: Option<SelectionStatistics>,
    split: EditorSplit,
    /// The settings last seen, to tell which of them changed.
    settings: Settings,
    /// Tabs selected together with ⌘-click, the shown tab among them; empty while only the shown tab is selected.
    multi_selection: Vec<TabId>,
    /// The problem the summary under the editor shows, stepped through with its counter.
    problem_index: usize,
    /// The editor shown last, observed so that its problems and Vim mode reach the bar under it.
    observed_editor: Option<(EntityId, Subscription)>,
    ticker: Option<Task<()>>,
    shown_subscriptions: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<QueryViewEvent> for QueryView {}

impl QueryView {
    /// A view of `tabs` that shows the selected tab. With `mirrors_text`, it shows each tab's text through a mirror of
    /// the tab's editor, so that it can show a tab that a view without it shows too.
    pub fn new(tabs: Entity<QueryTabs>, inspector: Entity<InspectorView>, mirrors_text: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspace = tabs.read(cx).workspace().clone();
        let grid = cx.new(|cx| {
            let mut grid = DataGrid::new(window, cx);
            grid.set_rows_insertable(false, cx);
            grid.set_find_placeholder(tr("Find in these results"), window, cx);
            grid
        });
        let focus = cx.focus_handle();
        let subscriptions = vec![
            cx.observe(&tabs, |this, _, cx| this.sync_shown(cx)),
            cx.subscribe(&tabs, |this, _, event: &QueryTabsEvent, cx| {
                let QueryTabsEvent::TabClosed(id) = event;
                this.mirrors.remove(id);
                this.sync_shown(cx);
            }),
            cx.observe(&workspace, |this, workspace, cx| {
                let center = workspace.read(cx).center;
                if center != this.last_center {
                    this.last_center = center;
                    this.update_inspector(cx);
                }
                cx.notify();
            }),
            cx.subscribe_in(&grid, window, Self::on_grid_event),
            cx.subscribe(&inspector, Self::on_inspector_event),
            cx.on_focus_in(&focus, window, Self::on_focus_in),
            cx.on_focus_lost(window, Self::on_focus_lost),
            cx.observe_global::<Settings>(|this, cx| {
                let settings = Settings::get(cx).clone();
                let others_changed = settings.preferences() != this.settings.preferences();
                this.settings = settings;
                if others_changed {
                    this.grid_key = None;
                    this.sync_grid(cx);
                }
                cx.notify();
            }),
            EditorSplit::observe_drags(cx),
        ];
        let last_center = workspace.read(cx).center;
        let mut view = Self {
            entity_id: cx.entity_id(),
            last_center,
            tabs,
            workspace,
            inspector,
            pinned: None,
            mirrors_text,
            other_pane_tab: None,
            focus,
            shown: None,
            warmed: None,
            mirrors: HashMap::new(),
            grid,
            grid_key: None,
            statistics: None,
            split: EditorSplit::default(),
            settings: Settings::get(cx).clone(),
            multi_selection: Vec::new(),
            problem_index: 0,
            observed_editor: None,
            ticker: None,
            shown_subscriptions: Vec::new(),
            _subscriptions: subscriptions,
        };
        view.sync_shown(cx);
        view
    }

    /// Pins the view to a tab, or makes it follow the selected tab with `None`.
    pub fn set_pinned_tab(&mut self, tab: Option<TabId>, cx: &mut Context<Self>) {
        if self.pinned != tab {
            self.pinned = tab;
            self.sync_shown(cx);
            cx.notify();
        }
    }

    /// The tab the other pane of a split shows, marked in this view's tab bar.
    pub fn set_other_pane_tab(&mut self, tab: Option<TabId>, cx: &mut Context<Self>) {
        if self.other_pane_tab != tab {
            self.other_pane_tab = tab;
            cx.notify();
        }
    }

    /// Whether the view shows each tab's text through a mirror of the tab's editor.
    pub fn mirrors_text(&self) -> bool {
        self.mirrors_text
    }

    /// The tab the view shows.
    pub fn shown_id(&self, cx: &App) -> Option<TabId> {
        self.shown.as_ref().map(|tab| tab.read(cx).id())
    }

    fn current_tab(&self, cx: &App) -> Option<Entity<QueryTab>> {
        let tabs = self.tabs.read(cx);
        match self.pinned {
            Some(id) => tabs.tab(id, cx),
            None => tabs.selected_tab(cx),
        }
    }

    /// Follows the selected or pinned tab; a pinned tab that was closed gives way to the first tab.
    fn sync_shown(&mut self, cx: &mut Context<Self>) {
        let live: Vec<TabId> = self.tabs.read(cx).tabs().iter().map(|tab| tab.read(cx).id()).collect();
        self.mirrors.retain(|id, _| live.contains(id));
        self.multi_selection.retain(|id| live.contains(id));
        if let Some(pinned) = self.pinned
            && !live.contains(&pinned)
        {
            self.pinned = live.first().copied();
        }
        let current = self.current_tab(cx);
        let current_id = current.as_ref().map(|tab| tab.read(cx).id());
        if current_id != self.shown_id(cx) {
            self.multi_selection.clear();
            self.shown = current.clone();
            self.shown_subscriptions = current
                .iter()
                .map(|tab| {
                    cx.observe(tab, |this, _, cx| {
                        this.sync_grid(cx);
                        this.keep_ticking(cx);
                        cx.notify();
                    })
                })
                .collect();
            self.grid_key = None;
            self.statistics = None;
            if let Some(id) = current_id {
                cx.emit(QueryViewEvent::ShownTabChanged(id));
            }
        }
        self.sync_grid(cx);
        self.keep_ticking(cx);
        cx.notify();
    }

    /// Redraws while the shown tab runs, for the elapsed time.
    fn keep_ticking(&mut self, cx: &mut Context<Self>) {
        let running = self.shown.as_ref().is_some_and(|tab| tab.read(cx).is_running());
        if !running {
            self.ticker = None;
            return;
        }
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let Ok(running) = this.update(cx, |this, cx| {
                    cx.notify();
                    this.shown.as_ref().is_some_and(|tab| tab.read(cx).is_running())
                }) else {
                    return;
                };
                if !running {
                    return;
                }
            }
        }));
    }

    /// Gives the grid the shown result when it changed.
    fn sync_grid(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.shown.clone() else {
            return;
        };
        let key = tab.read(cx).grid_key();
        if self.grid_key.as_ref() == Some(&key) {
            return;
        }
        let reset = key.resets_scroll(self.grid_key.as_ref());
        let (data, table) = {
            let tab = tab.read(cx);
            (tab.grid_data(), tab.edit_table().cloned())
        };
        let dialect = self.workspace.read(cx).dialect();
        self.grid.update(cx, |grid, cx| {
            grid.set_copy_context(dialect, table);
            grid.set_data(data, reset, cx);
        });
        self.grid_key = Some(key);
        self.update_inspector(cx);
    }

    /// Whether this view owns the inspector: the workspace shows SQL, and this is the query view focused last, or
    /// the main pane before any was focused.
    fn is_active(&self, cx: &App) -> bool {
        if self.workspace.read(cx).center != CenterView::Sql {
            return false;
        }
        match self.tabs.read(cx).active_view() {
            Some(view) => view == self.entity_id,
            None => self.pinned.is_none(),
        }
    }

    /// Shows the selected result row in the inspector while this view is the active one.
    fn update_inspector(&self, cx: &mut Context<Self>) {
        if !self.is_active(cx) {
            return;
        }
        let row = self.grid.read(cx).focused_row();
        let content = match (&self.shown, row) {
            (Some(tab), Some(row)) => tab.read(cx).inspector_content(row),
            _ => None,
        };
        self.inspector.update(cx, |inspector, cx| inspector.set_content(content, cx));
    }

    fn on_focus_in(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let owner = self.entity_id;
        self.tabs.update(cx, |tabs, _| tabs.set_active_view(owner));
        self.update_inspector(cx);
        cx.emit(QueryViewEvent::Activated);
    }

    /// Gives the shown tab's editor keyboard focus when the part of this view that had it left the window, as when
    /// the tab whose editor had focus closed, so that typing and commands such as Close Tab keep reaching this view.
    /// Only the view of the active pane takes focus back, so that the other pane of a split does not become active.
    fn on_focus_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_active_view = self.tabs.read(cx).active_view() == Some(self.entity_id);
        if is_active_view && window.focus_lost_restore_target(cx).is_some_and(|target| target == self.focus) {
            self.focus_editor(window, cx);
        }
    }

    fn on_grid_event(&mut self, grid: &Entity<DataGrid>, event: &GridEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.shown.clone() else {
            return;
        };
        match event {
            GridEvent::SortRequested(column) => {
                let column = column.clone();
                tab.update(cx, |tab, cx| tab.cycle_sort(column, cx));
            }
            GridEvent::Edit { cell, value } => {
                let (cell, value) = (*cell, value.clone());
                tab.update(cx, |tab, cx| tab.edit_result(cell, value, cx));
            }
            GridEvent::SelectionChanged => self.update_inspector(cx),
            GridEvent::StatisticsChanged(statistics) => {
                self.statistics = statistics.clone();
                cx.notify();
            }
            GridEvent::ShowJson { row, column } => self.show_json(*row, *column, window, cx),
            GridEvent::DeleteRows(rows) => {
                let rows = rows.clone();
                tab.update(cx, |tab, cx| tab.delete_rows(&rows, cx));
            }
            GridEvent::RestoreRows(rows) => {
                let rows = rows.clone();
                tab.update(cx, |tab, cx| tab.restore_rows(&rows, cx));
            }
            GridEvent::SetCells(value) => {
                let cells = grid.read(cx).selected_cells();
                let value = value.clone();
                tab.update(cx, |tab, cx| tab.set_cells(&cells, value, cx));
            }
            GridEvent::Undo => tab.update(cx, |tab, cx| tab.undo_edit(cx)),
            GridEvent::Redo => tab.update(cx, |tab, cx| tab.redo_edit(cx)),
            GridEvent::LayoutChanged(_) | GridEvent::InsertRow | GridEvent::DuplicateRows(_) => {}
        }
    }

    fn on_inspector_event(&mut self, _: Entity<InspectorView>, event: &InspectorEvent, cx: &mut Context<Self>) {
        if !self.is_active(cx) {
            return;
        }
        let InspectorEvent::Edit { cell, value } = event;
        if let Some(tab) = self.shown.clone() {
            let (cell, value) = (*cell, value.clone());
            tab.update(cx, |tab, cx| tab.edit_result(cell, value, cx));
        }
    }

    fn show_json(&mut self, row: usize, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.shown.clone() else {
            return;
        };
        let Some(field) = tab.read(cx).field(row, column) else {
            return;
        };
        let target = tab.downgrade();
        let is_production = self.tabs.read(cx).workspace().read(cx).profile().is_production;
        crate::inspector::open_json_viewer(field, is_production, window, cx, move |cell, value, cx| {
            let _ = target.update(cx, |tab, cx| tab.edit_result(cell, value, cx));
        });
    }

    /// The editor this view shows for `tab`: the tab's own editor, or a second view of its text when the view mirrors
    /// the text, so that both panes can show the same tab.
    fn editor_for(&mut self, tab: &Entity<QueryTab>, window: &mut Window, cx: &mut Context<Self>) -> Entity<SqlEditor> {
        let (id, primary) = {
            let tab = tab.read(cx);
            (tab.id(), tab.editor().clone())
        };
        if !self.mirrors_text {
            return primary;
        }
        if let Some((mirror, _)) = self.mirrors.get(&id) {
            return mirror.clone();
        }
        let mirror = cx.new(|cx| SqlEditor::mirror(&primary, window, cx));
        let target = tab.downgrade();
        let subscription = cx.subscribe(&mirror, move |_, _, event: &SqlEditorEvent, cx| {
            if *event == SqlEditorEvent::Changed {
                let _ = target.update(cx, |tab, cx| tab.text_changed(cx));
            }
        });
        self.mirrors.insert(id, (mirror.clone(), subscription));
        mirror
    }

    fn target(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(Entity<QueryTab>, Entity<SqlEditor>)> {
        let tab = self.shown.clone()?;
        let editor = self.editor_for(&tab, window, cx);
        Some((tab, editor))
    }

    /// Runs the selection if there is one, otherwise the statement under the cursor.
    pub fn run_statement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tab, editor)) = self.target(window, cx) else {
            return;
        };
        let statements = {
            let editor = editor.read(cx);
            let has_selection = editor.selected_range(cx).is_some();
            let selection = if has_selection { editor.selection_statements(cx) } else { Vec::new() };
            let at_cursor = if has_selection { None } else { editor.statement_at_cursor(cx) };
            logic::current_statements(has_selection, selection, at_cursor)
        };
        tab.update(cx, |tab, cx| tab.run(statements, window, cx));
    }

    pub fn run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tab, editor)) = self.target(window, cx) else {
            return;
        };
        let statements = editor.read(cx).statements(cx);
        tab.update(cx, |tab, cx| tab.run(statements, window, cx));
    }

    /// Runs only the selected text. Does nothing without a selection.
    pub fn run_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tab, editor)) = self.target(window, cx) else {
            return;
        };
        let statements = editor.read(cx).selection_statements(cx);
        tab.update(cx, |tab, cx| tab.run(statements, window, cx));
    }

    /// Formats the selection, or the whole text, with the keyword case chosen in Settings.
    pub fn format_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, editor)) = self.target(window, cx) else {
            return;
        };
        let keyword_case = Settings::get(cx).keyword_case;
        editor.update(cx, |editor, cx| editor.format(keyword_case, window, cx));
    }

    pub fn stop(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.shown.clone() {
            tab.update(cx, |tab, cx| tab.cancel(cx));
        }
    }

    pub fn show_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, editor)) = self.target(window, cx) else {
            return;
        };
        super::history::show(self.workspace.clone(), editor, window, cx);
    }

    /// Adds a tab after the shown one and shows it.
    pub fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let after = self.shown_id(cx);
        let select = self.pinned.is_none();
        let id = self.tabs.update(cx, |tabs, cx| tabs.new_tab("", None, None, after, select, window, cx));
        self.show_tab(id, cx);
        self.focus_editor(window, cx);
    }

    /// Shows a tab in this view: selects it in the main pane, pins it in a pinned one.
    pub fn show_tab(&mut self, id: TabId, cx: &mut Context<Self>) {
        if self.pinned.is_some() {
            self.pinned = Some(id);
            self.sync_shown(cx);
        } else {
            self.tabs.update(cx, |tabs, cx| tabs.select(id, cx));
        }
    }

    /// Gives the shown tab's editor keyboard focus, as when the pane becomes the active one.
    pub fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, editor)) = self.target(window, cx) {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    /// Closes the shown tab, asking first when its SQL would be lost.
    pub fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.shown_id(cx) {
            self.tabs.update(cx, |tabs, cx| tabs.request_close(id, window, cx));
        }
    }

    pub fn next_tab(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(1, cx);
    }

    pub fn previous_tab(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(-1, cx);
    }

    fn step_tab(&mut self, offset: isize, cx: &mut Context<Self>) {
        let Some(from) = self.shown_id(cx) else {
            return;
        };
        if let Some(id) = self.tabs.read(cx).adjacent(from, offset, cx) {
            self.show_tab(id, cx);
        }
    }

    /// Asks for `.sql` files and opens each in a tab.
    pub fn open_sql_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            for path in paths {
                let reading = path.clone();
                let read = cx.background_executor().spawn(async move { read_sql_file(&reading) }).await;
                let _ = window_handle.update(cx, |_, window, cx| match read {
                    Ok(text) => {
                        let _ = this.update(cx, |this, cx| this.open_text(path, text, window, cx));
                    }
                    Err(detail) => alert(trf("Could not open %@.", &[&file_name(&path)]), detail.into(), window, cx),
                });
            }
        })
        .detach();
    }

    fn open_text(&mut self, path: PathBuf, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.shown_id(cx) else {
            return;
        };
        let select = self.pinned.is_none();
        let id = self.tabs.update(cx, |tabs, cx| tabs.open_file(path, text, current, select, window, cx));
        self.show_tab(id, cx);
    }

    /// Writes the shown tab to its file, or asks where when it has none.
    pub fn save_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.shown.clone() else {
            return;
        };
        match tab.read(cx).file_path().map(|path| path.to_path_buf()) {
            Some(path) => self.write_tab(tab, path, window, cx),
            None => self.save_sql_as(window, cx),
        }
    }

    /// Asks where to write the shown tab's SQL, then writes it there and links the tab to the file.
    pub fn save_sql_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.shown.clone() else {
            return;
        };
        let (directory, name) = {
            let tab = tab.read(cx);
            let directory = tab.file_path().and_then(|path| path.parent().map(|parent| parent.to_path_buf())).unwrap_or_else(home_directory);
            let name = tab.file_path().map(file_name).unwrap_or_else(|| format!("{}.sql", tab.title()));
            (directory, name)
        };
        let answer = cx.prompt_for_new_path(&directory, Some(&name));
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = answer.await else {
                return;
            };
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.write_tab(tab, path, window, cx));
            });
        })
        .detach();
    }

    fn write_tab(&mut self, tab: Entity<QueryTab>, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let (id, text) = {
            let tab = tab.read(cx);
            (tab.id(), tab.text(cx))
        };
        let tabs = self.tabs.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            let (writing, written) = (path.clone(), text.clone());
            let outcome = cx.background_executor().spawn(async move { write_atomically(&writing, &written) }).await;
            match outcome {
                Ok(()) => tabs.update(cx, |tabs, cx| tabs.saved_to_file(id, path, text, cx)),
                Err(detail) => {
                    let _ = window_handle.update(cx, |_, window, cx| alert(trf("Could not save %@.", &[&file_name(&path)]), detail.into(), window, cx));
                }
            }
        })
        .detach();
    }

    /// Writes the selected result to a file.
    pub fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.shown.as_ref().and_then(|tab| tab.read(cx).export_source()) else {
            return;
        };
        crate::transfer::show_export(self.workspace.clone(), source, window, cx);
    }

    /// Shows the SQL that the result edits will run, and commits them from there.
    pub fn review_and_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.shown.clone() else {
            return;
        };
        if tab.read(cx).result_editor().has_changes() && !tab.read(cx).is_committing() {
            super::review::show(tab, window, cx);
        }
    }

    pub fn discard_changes(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.shown.clone() {
            tab.update(cx, |tab, cx| tab.discard_result_changes(cx));
        }
    }

    /// Hands Find, Find Next or Find Previous to the grid of the shown result, as the Swift app searches the result
    /// while the SQL editor has focus. Does nothing while the shown result has no rows.
    pub fn find_in_results(&mut self, action: &dyn Action, window: &mut Window, cx: &mut Context<Self>) {
        let has_rows = self.shown.as_ref().and_then(|tab| tab.read(cx).selected_result().map(StatementResult::has_result_set)).unwrap_or(false);
        if has_rows {
            let grid = self.grid.read(cx).focus_handle(cx);
            grid.dispatch_action(action, window, cx);
        }
    }

    /// Puts the cursor where the server reported the error, or selects the failing statement.
    fn reveal_error(&mut self, result_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((tab, editor)) = self.target(window, cx) else {
            return;
        };
        let Some(range) = tab.read(cx).error_selection(result_id) else {
            return;
        };
        let text = editor.read(cx).text(cx);
        let range = logic::clamp_to_text(&text, range);
        editor.update(cx, |editor, cx| {
            editor.set_selection(range, window, cx);
            editor.focus(window, cx);
        });
    }

    fn rename(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.read(cx).tab(id, cx) else {
            return;
        };
        let title = tab.read(cx).title().to_string();
        open_rename(self.tabs.clone(), id, title, window, cx);
    }

    fn error_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let message = self.workspace.read(cx).error_message()?.to_string();
        let workspace = self.workspace.clone();
        Some(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .px(px(14.))
                .py(px(8.))
                .bg(colors.production_background)
                .text_size(px(12.))
                .text_color(colors.label)
                .child(Icon::new(IconName::TriangleAlert).with_size(px(12.)).text_color(colors.error_text))
                .child(div().flex_1().min_w_0().child(message))
                .child(link("dismiss-error", tr("Close"), cx).on_click(move |_, _, cx| {
                    workspace.update(cx, |workspace, cx| workspace.set_error(None, cx));
                }))
                .into_any_element(),
        )
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let shown = self.shown_id(cx);
        let tabs: Vec<Entity<QueryTab>> = self.tabs.read(cx).tabs().to_vec();
        let order: Vec<TabId> = tabs.iter().map(|tab| tab.read(cx).id()).collect();
        let items: Vec<AnyElement> = tabs.iter().enumerate().map(|(index, tab)| self.tab_item(index, &order, tab, shown, cx)).collect();
        let new_tab = plain_button("new-query-tab", colors.label, cx)
            .w(px(NEW_TAB_BUTTON_WIDTH))
            .mx(px(6.))
            .accessibility_label(tr("New query tab"))
            .tooltip(tr("New query tab (⌘T)"))
            .child(Icon::new(IconName::Plus).with_size(px(16.)))
            .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx)));
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(TAB_BAR_HEIGHT))
            .bg(holder_ground(colors.window, cx))
            .border_b_1()
            .border_color(colors.separator)
            .overflow_hidden()
            .child(div().id("query-tab-strip").flex().h_full().min_w_0().overflow_x_scroll().children(items));
        if is_see_through(cx) {
            bar.child(div().flex().flex_1().h_full().items_center().bg(ground_palette(cx).window).child(new_tab).child(div().flex_1())).into_any_element()
        } else {
            bar.child(new_tab).child(div().flex_1()).into_any_element()
        }
    }

    fn tab_item(&self, index: usize, order: &[TabId], tab: &Entity<QueryTab>, shown: Option<TabId>, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let grounds = ground_palette(cx);
        let see_through = is_see_through(cx);
        let (id, title, running, unsaved, file) = {
            let tab = tab.read(cx);
            (tab.id(), tab.title().to_string(), tab.is_running(), tab.has_unsaved_file_changes(), tab.file_path().map(|path| path.to_path_buf()))
        };
        let count = order.len();
        let is_selected = Some(id) == shown || self.multi_selection.contains(&id);
        let in_other_pane = self.other_pane_tab == Some(id);
        let group: SharedString = format!("query-tab-{index}").into();
        let view = cx.entity().downgrade();
        let side_by_side = logic::side_by_side_tabs(&self.multi_selection, order, id);
        let tip: SharedString = file.as_ref().map(|path| path.to_string_lossy().into_owned()).unwrap_or_else(|| title.clone()).into();
        let close = Button::new(("close-query-tab", index))
            .custom(ButtonCustomVariant::new(cx).foreground(colors.secondary).hover(transparent_black()).active(transparent_black()))
            .size(px(TAB_CLOSE_SIZE))
            .px(px(0.))
            .accessibility_label(tr("Close tab"))
            .tooltip(tr("Close tab"))
            .child(Icon::new(IconName::Close).with_size(px(12.)))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.tabs.update(cx, |tabs, cx| tabs.request_close(id, window, cx));
            }));
        div()
            .id(("query-tab", index))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .group(group.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .w(px(TAB_WIDTH + 1.))
            .h_full()
            .px(px(TAB_PADDING))
            .border_r_1()
            .border_color(colors.separator)
            .when(is_selected, |item| item.bg(grounds.content))
            .when(!is_selected && !see_through, |item| item.hover(|style| style.bg(colors.hover)))
            .when(!is_selected && see_through, |item| item.bg(grounds.window).hover(|style| style.bg(tinted(grounds.window, colors.hover))))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.modifiers().secondary(cx) {
                    this.toggle_multi_selection(id, cx);
                    return;
                }
                this.multi_selection.clear();
                if event.click_count() >= 2 {
                    this.rename(id, window, cx);
                } else {
                    this.show_tab(id, cx);
                }
                cx.notify();
            }))
            .child(div().flex_none().when(!is_selected, |slot| slot.opacity(0.).group_hover(group.clone(), |style| style.opacity(1.))).child(close))
            .child(div().flex_1())
            .when(running, |item| item.child(Spinner::new().with_size(px(10.)).color(colors.secondary)))
            .when(in_other_pane, |item| {
                item.child(
                    div()
                        .id(("query-tab-split", index))
                        .flex_none()
                        .tooltip(|window, cx| Tooltip::new(tr("Shown in the other pane")).build(window, cx))
                        .child(Icon::new(IconName::Frame).path(icon("square-split-horizontal")).with_size(px(12.)).text_color(colors.secondary)),
                )
            })
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .text_size(px(12.))
                    .when(is_selected, |label| label.font_weight(FontWeight::SEMIBOLD).text_color(colors.label))
                    .when(!is_selected, |label| label.text_color(colors.secondary))
                    .child(title),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id(("query-tab-unsaved", index))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(TAB_CLOSE_SIZE))
                    .h_full()
                    .when(unsaved, |slot| slot.tooltip(|window, cx| Tooltip::new(tr("Not saved to the file")).build(window, cx)))
                    .child(div().size(px(TAB_DOT_SIZE)).rounded_full().bg(colors.secondary).when(!unsaved, |dot| dot.opacity(0.))),
            )
            .context_menu(move |menu, _, _| {
                let mut menu = menu;
                let splitting = view.clone();
                menu = match side_by_side {
                    Some((left, right)) => menu.item(PopupMenuItem::new(tr("Show Side by Side")).on_click(move |_, _, cx| {
                        let _ = splitting.update(cx, |this, cx| this.show_side_by_side(left, right, cx));
                    })),
                    None => menu.item(PopupMenuItem::new(tr("Open on the Right")).on_click(move |_, _, cx| {
                        let _ = splitting.update(cx, |_, cx| cx.emit(QueryViewEvent::OpenOnRight(id)));
                    })),
                }
                .separator();
                let rename = view.clone();
                let left = view.clone();
                let right = view.clone();
                let close = view.clone();
                menu = menu
                    .item(PopupMenuItem::new(tr("Rename")).on_click(move |_, window, cx| {
                        let _ = rename.update(cx, |this, cx| this.rename(id, window, cx));
                    }))
                    .item(PopupMenuItem::new(tr("Move Left")).disabled(index == 0).on_click(move |_, _, cx| {
                        let _ = left.update(cx, |this, cx| this.tabs.update(cx, |tabs, cx| tabs.move_tab(id, -1, cx)));
                    }))
                    .item(PopupMenuItem::new(tr("Move Right")).disabled(index + 1 >= count).on_click(move |_, _, cx| {
                        let _ = right.update(cx, |this, cx| this.tabs.update(cx, |tabs, cx| tabs.move_tab(id, 1, cx)));
                    }));
                if let Some(file) = file.clone() {
                    menu = menu.item(PopupMenuItem::new(tr("Show in Finder")).on_click(move |_, _, cx| cx.reveal_path(&file)));
                }
                menu.separator().item(PopupMenuItem::new(tr("Close Tab")).on_click(move |_, window, cx| {
                    let _ = close.update(cx, |this, cx| this.tabs.update(cx, |tabs, cx| tabs.request_close(id, window, cx)));
                }))
            })
            .into_any_element()
    }

    /// Adds a tab to the tabs selected together with ⌘-click, or takes it out, without showing it.
    fn toggle_multi_selection(&mut self, id: TabId, cx: &mut Context<Self>) {
        let Some(shown) = self.shown_id(cx) else {
            return;
        };
        self.multi_selection = logic::toggle_tab_selection(&self.multi_selection, shown, id);
        cx.notify();
    }

    /// Shows `left` in the main pane and `right` in the pane on its right.
    fn show_side_by_side(&mut self, left: TabId, right: TabId, cx: &mut Context<Self>) {
        self.multi_selection.clear();
        self.tabs.update(cx, |tabs, cx| tabs.select(left, cx));
        cx.emit(QueryViewEvent::OpenOnRight(right));
        cx.notify();
    }

    /// Selects a problem in the editor and gives it focus.
    fn select_problem(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, editor)) = self.target(window, cx) else {
            return;
        };
        editor.update(cx, |editor, cx| {
            editor.set_selection(range, window, cx);
            editor.focus(window, cx);
        });
    }

    /// The first problem in the SQL with its line, or the one stepped to; clicking selects it, the counter steps
    /// to the next.
    fn problem_summary(&self, problems: Vec<EditorProblem>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let count = problems.len();
        let index = self.problem_index.min(count.checked_sub(1)?);
        let problem = problems.get(index)?.clone();
        let (symbol, color) = if problem.is_error { (IconName::CircleX, colors.error_text) } else { (IconName::TriangleAlert, colors.warning_text) };
        let range = problem.range.clone();
        let next = problems.get((index + 1) % count).map(|problem| problem.range.clone());
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .text_size(px(12.))
                .child(
                    own_press(div().id("problem-summary"))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .cursor_pointer()
                        .tooltip(|window, cx| Tooltip::new(tr("Select the problem in the editor")).build(window, cx))
                        .on_click(cx.listener(move |this, _, window, cx| this.select_problem(range.clone(), window, cx)))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(4.))
                                .whitespace_nowrap()
                                .text_color(color)
                                .child(Icon::new(symbol).with_size(px(12.)))
                                .child(trf("Line %lld", &[&problem.line])),
                        )
                        .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(colors.label).child(problem.message)),
                )
                .when(count > 1, |summary| {
                    summary.child(
                        own_press(plain_button("next-problem", colors.secondary, cx))
                            .tooltip(tr("Next problem"))
                            .child(div().text_size(px(12.)).child(format!("{}/{count}", index + 1)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.problem_index = (index + 1) % count;
                                if let Some(range) = next.clone() {
                                    this.select_problem(range, window, cx);
                                }
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn boundary_bar(&self, tab: &Entity<QueryTab>, editor: &Entity<SqlEditor>, editor_focus: FocusHandle, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = palette(cx);
        let (running, started_at, persistence_error) = {
            let tab = tab.read(cx);
            (tab.is_running(), tab.run_started_at(), tab.persistence_error().map(str::to_string))
        };
        let (problems, vim_mode) = {
            let editor = editor.read(cx);
            (editor.problems(cx), editor.vim_mode())
        };
        let settings = Settings::get(cx);
        let run_keys = command("query.runStatement").map(|command| display_keys(command.keys(settings))).unwrap_or_default();
        let more_focus = editor_focus.clone();
        let more = plain_button("query-more", colors.label, cx)
            .w(px(NEW_TAB_BUTTON_WIDTH))
            .accessibility_label(tr("More"))
            .tooltip(tr("More"))
            .child(Icon::new(IconName::Ellipsis).with_size(px(16.)))
            .dropdown_menu(move |menu, _, _| menu.action_context(more_focus.clone()).menu(tr("EXPORT"), Box::new(Export)).menu(tr("Editor Settings"), Box::new(ShowEditorSettings)));
        let controls: Vec<AnyElement> = if running {
            let elapsed = started_at.map(|since| logic::elapsed_text(since.elapsed())).unwrap_or_default();
            vec![
                div().flex_none().text_size(px(12.)).text_color(colors.secondary).whitespace_nowrap().child(format!("{} {elapsed}", tr("Running"))).into_any_element(),
                own_press(bar_button("stop-query", false, cx))
                    .gap(px(5.))
                    .aria_label(tr("Stop"))
                    .tooltip(|window, cx| Tooltip::new(tr("Stop the running statement (⌘.)")).build(window, cx))
                    .child(div().flex_none().size(px(9.)).rounded(px(1.5)).bg(colors.label))
                    .child(tr("Stop"))
                    .on_click(cx.listener(|this, _, window, cx| this.stop(window, cx)))
                    .into_any_element(),
            ]
        } else {
            vec![
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(1.))
                    .child(
                        own_press(bar_button("run-query-main", true, cx))
                            .gap(px(5.))
                            .aria_label(tr("RUN"))
                            .tooltip(|window, cx| Tooltip::new(tr("Run the selection, or the statement under the cursor (⌘↩)")).build(window, cx))
                            .child(play_symbol(px(11.), on_accent(cx)))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(tr("RUN")))
                            .child(div().opacity(0.8).child(run_keys))
                            .on_click(cx.listener(|this, _, window, cx| this.run_statement(window, cx))),
                    )
                    .child(
                        bar_button("run-query-menu", true, cx)
                            .aria_label(tr("More ways to run"))
                            .tooltip(|window, cx| Tooltip::new(tr("More ways to run")).build(window, cx))
                            .child(Icon::new(IconName::ChevronDown).with_size(px(12.)))
                            .dropdown_menu(move |menu, _, _| {
                                menu.action_context(editor_focus.clone())
                                    .menu(tr("Run Statement at Cursor"), Box::new(RunStatement))
                                    .menu(tr("Run All Statements"), Box::new(RunAll))
                                    .menu(tr("Run Selection"), Box::new(RunSelection))
                                    .separator()
                                    .menu(tr("Format SQL"), Box::new(FormatSql))
                            }),
                    )
                    .into_any_element(),
            ]
        };
        div()
            .id("query-boundary-bar")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(BAR_HEIGHT + 2.))
            .pl(px(14.))
            .pr(px(10.))
            .bg(ground_palette(cx).window)
            .border_t_1()
            .border_b_1()
            .border_color(colors.separator)
            .child(
                div()
                    .id("query-resize-grip")
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .h(px(GRIP_HEIGHT))
                    .cursor_row_resize()
                    .tooltip(|window, cx| Tooltip::new(tr("Drag to resize the editor")).build(window, cx))
                    .child(div().absolute().top(px(3.)).left(relative(0.5)).ml(px(-16.)).w(px(32.)).h(px(3.)).rounded(px(2.)).bg(colors.separator)),
            )
            .when_some(vim_mode, |bar, mode| {
                bar.child(
                    div()
                        .flex_none()
                        .font_family(CODE_FONT)
                        .text_size(px(12.))
                        .text_color(if mode == VimMode::Insert { colors.label } else { colors.secondary })
                        .child(tr(match mode {
                            VimMode::Normal => "-- NORMAL --",
                            VimMode::Insert => "-- INSERT --",
                        })),
                )
            })
            .children(self.problem_summary(problems, cx))
            .child(div().flex_1().min_w(px(8.)))
            .when_some(persistence_error, |bar, error| {
                let tip: SharedString = error.into();
                bar.child(
                    div()
                        .id("persistence-error")
                        .flex_none()
                        .aria_label(tip.clone())
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(Icon::new(IconName::TriangleAlert).with_size(px(14.)).text_color(colors.warning_text)),
                )
            })
            .child(
                own_press(plain_button("query-history", colors.secondary, cx))
                    .accessibility_label(tr("HISTORY"))
                    .tooltip(tr("Statements run on this connection (⌘Y)"))
                    .child(div().text_size(px(12.)).child(tr("HISTORY")))
                    .on_click(cx.listener(|this, _, window, cx| this.show_history(window, cx))),
            )
            .child(more)
            .child(div().flex_none().w(px(1.)).h(px(BAR_SEPARATOR_HEIGHT)).bg(colors.separator))
            .children(controls)
    }

    fn results(&self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (empty, running) = {
            let tab = tab.read(cx);
            (tab.results().is_empty(), tab.is_running())
        };
        if empty {
            return if running {
                self.running_state(tab, cx)
            } else {
                empty_state(IconName::Play, tr("RUN (⌘↩) runs the statement under the cursor."), Some(tr("⇧⌘↩ runs every statement. The results appear here.").to_string()), cx)
            };
        }
        let selected = tab.read(cx).selected_result().cloned();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .bg(holder_ground(colors.content, cx))
            .child(self.result_tabs(tab, cx))
            .child(match selected {
                Some(result) => self.result_body(tab, &result, cx),
                None if running => self.running_state(tab, cx),
                None => div().flex_1().bg(ground_palette(cx).content).into_any_element(),
            })
            .into_any_element()
    }

    fn running_state(&self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let tab = tab.read(cx);
        let elapsed = tab.run_started_at().map(|since| logic::elapsed_text(since.elapsed()));
        let label = trf("Running statement %lld…", &[&(tab.results().len() + 1)]);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .p(px(24.))
            .bg(ground_palette(cx).content)
            .child(Spinner::new().with_size(px(16.)).color(colors.secondary))
            .when_some(elapsed, |state, elapsed| state.child(div().text_size(px(12.)).text_color(colors.secondary).child(format!("{label} {elapsed}"))))
            .into_any_element()
    }

    fn result_tabs(&self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (items, running, next) = {
            let tab = tab.read(cx);
            let selected = tab.selected_result_id();
            let items: Vec<(u64, bool, bool, String, String)> = tab
                .results()
                .iter()
                .enumerate()
                .map(|(position, result)| {
                    (result.id, Some(result.id) == selected, result.error.is_some(), format!("{} · {}", position + 1, logic::result_title(result)), result.statement.text.clone())
                })
                .collect();
            (items, tab.is_running(), tab.results().len() + 1)
        };
        let target = tab.clone();
        let buttons: Vec<AnyElement> = items
            .into_iter()
            .map(|(id, is_selected, failed, label, statement)| {
                let target = target.clone();
                let tip: SharedString = statement.chars().take(STATEMENT_TIP_LENGTH).collect::<String>().into();
                div()
                    .id(("result-tab", id))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(RESULT_TAB_HEIGHT))
                    .px(px(10.))
                    .rounded(px(4.))
                    .border_1()
                    .text_size(px(12.))
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(is_selected, |item| item.bg(colors.button).border_color(colors.separator).text_color(colors.label))
                    .when(!is_selected, |item| item.border_color(transparent_black()).text_color(colors.secondary))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .when(failed, |item| item.child(div().flex_none().size(px(7.)).rounded_full().bg(colors.error_text)))
                    .child(label)
                    .on_click(move |_, window, cx| target.update(cx, |tab, cx| tab.select_result(id, window, cx)))
                    .into_any_element()
            })
            .collect();
        div()
            .id("result-tabs")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .h(px(RESULT_TABS_HEIGHT + 1.))
            .px(px(10.))
            .bg(ground_palette(cx).window)
            .border_b_1()
            .border_color(colors.separator)
            .overflow_x_scroll()
            .children(buttons)
            .when(running, |row| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(5.))
                        .px(px(10.))
                        .text_size(px(12.))
                        .text_color(colors.secondary)
                        .whitespace_nowrap()
                        .child(Spinner::new().with_size(px(12.)).color(colors.secondary))
                        .child(format!("{next} · {}", tr("Running"))),
                )
            })
            .into_any_element()
    }

    fn result_body(&self, tab: &Entity<QueryTab>, result: &StatementResult, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let body: AnyElement = if let Some(error) = &result.error {
            let result_id = result.id;
            let title = if error.kind == ErrorKind::Cancelled { tr("The query was stopped.") } else { tr("The statement could not run.") };
            let detail = error.to_string();
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .p(px(24.))
                .overflow_hidden()
                .bg(ground_palette(cx).content)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(10.))
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.error_text)
                                .child(Icon::new(IconName::TriangleAlert).with_size(px(14.)))
                                .child(title),
                        )
                        .child(
                            div()
                                .max_w(px(ERROR_MESSAGE_WIDTH))
                                .p(px(10.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(colors.separator)
                                .bg(colors.window)
                                .font_family(CODE_FONT)
                                .text_size(px(12.))
                                .text_color(colors.label)
                                .child(detail.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(link("show-in-editor", tr("Show in Editor"), cx).on_click(cx.listener(move |this, _, window, cx| this.reveal_error(result_id, window, cx))))
                                .child(link("copy-error", tr("Copy Error"), cx).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(detail.clone())))),
                        ),
                )
                .into_any_element()
        } else if result.has_result_set() {
            let (has_changes, count, committing) = {
                let tab = tab.read(cx);
                (tab.result_editor().has_changes(), tab.result_editor().pending_count(), tab.is_committing())
            };
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .when(has_changes, |body| body.child(self.pending_bar(count, committing, cx)))
                .child(div().flex_1().min_h_0().child(self.grid.clone()))
                .into_any_element()
        } else {
            empty_state(IconName::CircleCheck, logic::summary_text(result), Some(result.statement.text.clone()), cx)
        };
        div().flex().flex_col().flex_1().min_h_0().child(body).child(self.footer(tab, result, cx)).into_any_element()
    }

    fn pending_bar(&self, count: usize, committing: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(PENDING_BAR_HEIGHT + 1.))
            .pl(px(14.))
            .pr(px(10.))
            .bg(colors.pending_bar)
            .border_b_1()
            .border_color(colors.separator)
            .text_color(colors.pending_text)
            .text_size(px(12.))
            .child(Icon::new(IconName::Frame).path(icon("pencil")).with_size(px(13.)))
            .child(div().font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().child(trf("Uncommitted changes: %lld", &[&count])))
            .child(div().opacity(0.8).whitespace_nowrap().child(tr("⌘Z to undo")))
            .child(div().flex_1().min_w(px(8.)))
            .child(
                bar_button("discard-result-changes", false, cx)
                    .aria_label(tr("Discard"))
                    .tooltip(|window, cx| Tooltip::new(tr("Throw away the uncommitted changes (⇧⌘⌫)")).build(window, cx))
                    .child(tr("Discard"))
                    .on_click(cx.listener(|this, _, window, cx| this.discard_changes(window, cx))),
            )
            .child(
                bar_button("review-result-changes", true, cx)
                    .aria_label(tr("Review and Commit"))
                    .tooltip(|window, cx| Tooltip::new(tr("Check the SQL, then write the changes in one transaction (⌘S)")).build(window, cx))
                    .child(tr("Review and Commit"))
                    .when(committing, |button| button.opacity(0.45))
                    .when(!committing, |button| button.on_click(cx.listener(|this, _, window, cx| this.review_and_commit(window, cx)))),
            )
            .into_any_element()
    }

    fn footer(&self, tab: &Entity<QueryTab>, result: &StatementResult, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (page_index, page_count, range, reason, invites_editing) = {
            let tab = tab.read(cx);
            (tab.page_index(), tab.page_count(), tab.page_range(), tab.read_only_reason().cloned(), tab.invites_editing())
        };
        let text = logic::footer_text(result, (page_count > 1).then_some(&range));
        let (lead, time) = if result.error.is_some() { (logic::result_title(result).to_string(), Some(text)) } else { logic::split_footer(&text) };
        let lead_color = if result.is_truncated { colors.warning_text } else { colors.label };
        let statistics = self.statistics_summary(cx);
        let has_rows = result.has_result_set();
        let previous = tab.clone();
        let next = tab.clone();
        status_line(cx)
            .child(div().flex_none().whitespace_nowrap().text_color(lead_color).child(match time {
                Some(time) => format!("{lead} · {time}"),
                None => lead,
            }))
            .when(has_rows, |footer| match (&reason, invites_editing) {
                (Some(reason), _) => {
                    let tip = reason.clone();
                    footer.child(
                        div()
                            .id("result-read-only-reason")
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(colors.secondary)
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .child(reason.clone()),
                    )
                }
                (None, true) => footer.child(div().whitespace_nowrap().text_color(colors.secondary).child(tr("Double-click a cell to edit"))),
                (None, false) => footer,
            })
            .child(div().flex_1().min_w(px(8.)))
            .when(has_rows, |footer| {
                footer
                    .children(statistics)
                    .child(
                        link("export-result", tr("EXPORT"), cx)
                            .tooltip(|window, cx| Tooltip::new(tr("Write the result to a file (⇧⌘E)")).build(window, cx))
                            .on_click(cx.listener(|this, _, window, cx| this.export(window, cx))),
                    )
                    .when(page_count > 1, |footer| {
                        footer.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    plain_button("previous-result-page", colors.label, cx)
                                        .accessibility_label(tr("Previous page"))
                                        .tooltip(tr("Previous page"))
                                        .disabled(page_index == 0)
                                        .child(Icon::new(IconName::ChevronLeft).with_size(px(14.)))
                                        .on_click(move |_, _, cx| previous.update(cx, |tab, cx| tab.show_page(page_index.saturating_sub(1), cx))),
                                )
                                .child(div().whitespace_nowrap().child(format!("{} / {}", format_count(page_index as i64 + 1), format_count(page_count as i64))))
                                .child(
                                    plain_button("next-result-page", colors.label, cx)
                                        .accessibility_label(tr("Next page"))
                                        .tooltip(tr("Next page"))
                                        .disabled(page_index + 1 >= page_count)
                                        .child(Icon::new(IconName::ChevronRight).with_size(px(14.)))
                                        .on_click(move |_, _, cx| next.update(cx, |tab, cx| tab.show_page(page_index + 1, cx))),
                                ),
                        )
                    })
            })
            .into_any_element()
    }
}

impl QueryView {
    /// The totals of the selected cells; clicking them shows every total, as `SelectionStatisticsSummary` does in the
    /// Swift app.
    fn statistics_summary(&self, cx: &App) -> Option<Popover> {
        let statistics = self.statistics.as_ref()?;
        let colors = palette(cx);
        let summary = logic::statistics_text(statistics.cell_count, statistics.sum.as_ref().map(ToString::to_string), statistics.average.as_ref().map(ToString::to_string));
        let details = statistics_details(statistics);
        Some(
            Popover::new("result-statistics")
                .anchor(Anchor::BottomCenter)
                .p(px(12.))
                .trigger(
                    Trigger::new("result-statistics-summary")
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .text_color(colors.secondary)
                        .cursor_pointer()
                        .child(summary)
                        .tooltip(|window, cx| Tooltip::new(tr("Show minimum, maximum and more")).build(window, cx)),
                )
                .content(move |_, _, _| div().flex().flex_col().text_size(px(12.)).font_features(tabular_digits()).children(details.iter().map(|line| div().child(line.clone())))),
        )
    }
}

impl Focusable for QueryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for QueryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let root = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .on_action(cx.listener(|this, _: &RunStatement, window, cx| this.run_statement(window, cx)))
            .on_action(cx.listener(|this, _: &RunAll, window, cx| this.run_all(window, cx)))
            .on_action(cx.listener(|this, _: &RunSelection, window, cx| this.run_selection(window, cx)))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| this.format_sql(window, cx)))
            .on_action(cx.listener(|this, _: &StopQuery, window, cx| this.stop(window, cx)))
            .on_action(cx.listener(|this, _: &ShowQueryHistory, window, cx| this.show_history(window, cx)))
            .on_action(cx.listener(|this, _: &NewQueryTab, window, cx| this.new_tab(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.close_tab(window, cx)))
            .on_action(cx.listener(|this, _: &NextQueryTab, window, cx| this.next_tab(window, cx)))
            .on_action(cx.listener(|this, _: &PreviousQueryTab, window, cx| this.previous_tab(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSqlFile, window, cx| this.open_sql_file(window, cx)))
            .on_action(cx.listener(|this, _: &SaveSql, window, cx| this.save_sql(window, cx)))
            .on_action(cx.listener(|this, _: &SaveSqlAs, window, cx| this.save_sql_as(window, cx)))
            .on_action(cx.listener(|this, _: &Export, window, cx| this.export(window, cx)))
            .on_action(cx.listener(|this, _: &ReviewAndCommit, window, cx| this.review_and_commit(window, cx)))
            .on_action(cx.listener(|this, _: &DiscardChanges, window, cx| this.discard_changes(window, cx)))
            .on_action(cx.listener(|this, action: &Find, window, cx| this.find_in_results(action, window, cx)))
            .on_action(cx.listener(|this, action: &FindNext, window, cx| this.find_in_results(action, window, cx)))
            .on_action(cx.listener(|this, action: &FindPrevious, window, cx| this.find_in_results(action, window, cx)));
        let Some(tab) = self.shown.clone() else {
            return root.bg(ground_palette(cx).window);
        };
        let shown_id = tab.read(cx).id();
        if self.warmed != Some(shown_id) {
            self.warmed = Some(shown_id);
            let warming = tab.clone();
            cx.defer(move |cx| warming.update(cx, |tab, cx| tab.warm_up(cx)));
        }
        let editor = self.editor_for(&tab, window, cx);
        let editor_id = editor.entity_id();
        if self.observed_editor.as_ref().map(|(id, _)| *id) != Some(editor_id) {
            self.problem_index = 0;
            self.observed_editor = Some((editor_id, cx.observe(&editor, |_, _, cx| cx.notify())));
        }
        let editor_focus = editor.read(cx).focus_handle(cx);
        let bar = self.boundary_bar(&tab, &editor, editor_focus, cx);
        let results = self.results(&tab, cx);
        let split = self.split.render(editor, bar, results, cx);
        root.bg(holder_ground(colors.window, cx)).children(self.error_banner(cx)).child(self.tab_bar(cx)).child(div().flex_1().min_h_0().child(split))
    }
}

/// A borderless button of the bar under the editor: `foreground` text on no ground, with the hover ground of the
/// design's bar buttons.
fn plain_button(id: impl Into<ElementId>, foreground: Hsla, cx: &App) -> Button {
    let colors = palette(cx);
    Button::new(id)
        .custom(ButtonCustomVariant::new(cx).foreground(foreground).hover(colors.hover).active(colors.hover))
        .rounded(ButtonRounded::Size(px(4.)))
        .h(px(BAR_BUTTON_HEIGHT))
        .min_w(px(BAR_BUTTON_HEIGHT))
        .px(px(6.))
}

/// A bordered button of the bars, as `BarButtonStyle` of the Swift app draws it: 22 points high with 12-point text,
/// 5-point corners and a hairline ring, white text on the accent color when `prominent`. It can open a menu.
fn bar_button(id: impl Into<ElementId>, prominent: bool, cx: &App) -> Trigger {
    let colors = palette(cx);
    let ring = BoxShadow {
        color: hsla(0., 0., 0., if prominent { 0.12 } else { 0.16 }),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(0.5),
        inset: true,
    };
    Trigger::new(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(BAR_BUTTON_HEIGHT))
        .px(px(10.))
        .rounded(px(5.))
        .bg(if prominent { colors.accent } else { colors.button })
        .shadow(vec![ring])
        .text_size(px(12.))
        .text_color(if prominent { on_accent(cx) } else { colors.label })
        .whitespace_nowrap()
        .cursor_pointer()
        .active(|button| button.opacity(0.75))
}

/// A link-style text button with a 12-point label, as `.buttonStyle(.link)` in the Swift app.
fn link(id: impl Into<ElementId>, label: SharedString, cx: &App) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(extra_colors(cx).accent_text)
        .aria_label(label.clone())
        .child(label)
}

/// The status line under the results, without its content.
fn status_line(cx: &App) -> Div {
    let colors = palette(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .h(px(FOOTER_HEIGHT + 1.))
        .px(px(14.))
        .bg(ground_palette(cx).window)
        .border_t_1()
        .border_color(colors.separator)
        .text_size(px(12.))
        .text_color(colors.label)
}

/// A short message in the middle of the results area.
fn empty_state(symbol: IconName, message: SharedString, detail: Option<String>, cx: &App) -> AnyElement {
    let colors = palette(cx);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .p(px(24.))
        .overflow_hidden()
        .bg(ground_palette(cx).content)
        .child(Icon::new(symbol).with_size(px(28.)).text_color(colors.tertiary))
        .child(div().text_size(px(13.)).text_color(colors.secondary).child(message))
        .when_some(detail, |state, detail| {
            state.child(
                div()
                    .max_w(px(ERROR_MESSAGE_WIDTH))
                    .text_center()
                    .text_size(px(12.))
                    .text_color(colors.secondary)
                    .line_clamp(EMPTY_STATE_DETAIL_LINES)
                    .text_ellipsis()
                    .child(detail),
            )
        })
        .into_any_element()
}

/// Shows an alert with an OK button.
fn alert(message: SharedString, detail: SharedString, window: &mut Window, cx: &mut App) {
    let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &[PromptButton::Ok(tr("OK"))], cx);
    cx.background_executor()
        .spawn(async move {
            let _ = answer.await;
        })
        .detach();
}

/// The text of a `.sql` file, read as UTF-8 or Shift_JIS.
fn read_sql_file(path: &std::path::Path) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|error| error.to_string())?;
    DelimitedImport::decode(&data).ok_or_else(|| tr("The text encoding of the file could not be determined.").to_string())
}

/// Writes `text` next to `path` first and then moves it into place, so that a failed write leaves the file as it was.
fn write_atomically(path: &std::path::Path, text: &str) -> Result<(), String> {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.juiz-saving"));
    std::fs::write(&temporary, text.as_bytes()).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        error.to_string()
    })
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn home_directory() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// The state of an open Rename dialog.
struct RenameState {
    input: Entity<InputState>,
    _subscription: Subscription,
}

fn open_rename(tabs: Entity<QueryTabs>, id: TabId, title: String, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Name")).default_value(title));
    let state = cx.new(|cx| {
        let target = tabs.clone();
        let subscription = cx.subscribe_in(&input, window, move |_: &mut RenameState, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let typed = input.read(cx).value().to_string();
                target.update(cx, |tabs, cx| tabs.rename(id, &typed, cx));
                window.close_dialog(cx);
            }
        });
        RenameState { input: input.clone(), _subscription: subscription }
    });
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let input = state.read(cx).input.clone();
        let confirm_input = input.clone();
        let target = tabs.clone();
        dialog.w(px(RENAME_FIELD_WIDTH + 40.)).p_0().close_button(false).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(20.))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("Rename Tab")))
                .child(div().w(px(RENAME_FIELD_WIDTH)).child(sheet_field(&input, cx)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .child(push_button("rename-cancel").label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(default_button("rename-confirm").label(tr("Rename")).on_click(move |_, window, cx| {
                            let typed = confirm_input.read(cx).value().to_string();
                            target.update(cx, |tabs, cx| tabs.rename(id, &typed, cx));
                            window.close_dialog(cx);
                        })),
                ),
        )
    });
}
