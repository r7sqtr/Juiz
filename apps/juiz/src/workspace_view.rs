use juiz_core::change_set::EditedValue;
use juiz_store::ConnectionProfile;
use gpui_kit::component::input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, ResizableState, Sizable as _, h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::assets::icon;
use crate::commands::{
    AddRow, CloseTab, CountRowsExactly, DeleteRows, DiscardChanges, Disconnect, DuplicateRows, Export, Find, FormatSql, ImportCsv, NewQueryTab, NextQueryTab, OpenSqlFile,
    PreviousQueryTab, ReviewAndCommit, RunAll, RunSelection, RunStatement, SaveSql, SaveSqlAs, SetCellsDefault, SetCellsEmpty, SetCellsNull, ShowData, ShowQueryHistory, ShowStructure,
    StopQuery,
};
use crate::i18n::{tr, trf};
use crate::inspector::InspectorView;
use crate::shell::PANE_MIN_WIDTH;
use crate::query::{QueryTabs, QueryView, QueryViewEvent, TabId};
use crate::sidebar::SidebarView;
use crate::table_view::{TableView, controls};
use crate::theme::{ground_palette, holder_ground, palette, tag_tone};
use crate::workspace::{CenterView, ConnectionState, ContentMode, Workspace};

/// Width of the inspector on the right of the workspace.
pub const INSPECTOR_WIDTH: Pixels = px(280.);
/// The narrowest and widest the inspector is dragged to.
pub const INSPECTOR_WIDTH_RANGE: std::ops::Range<Pixels> = px(240.)..px(420.);

/// What decides whether the table and SQL commands of a workspace can act.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandState {
    /// The active pane shows the SQL editor.
    pub shows_sql: bool,
    /// The selected query tab runs a query.
    pub is_running: bool,
    /// The opened object is a table or view.
    pub holds_rows: bool,
    /// The table shows the opened object's rows.
    pub is_table_page: bool,
    /// The table is on screen and its rows can be edited.
    pub is_editing_table: bool,
    /// The table or the selected query tab's result has uncommitted edits and is not committing them.
    pub has_changes: bool,
}

/// The pane of a split that commands do not act on, as `SplitPane` of the Swift app. The active pane shows the
/// workspace's center view and, in SQL mode, its selected query tab; this pane keeps its own view and, in SQL mode,
/// the tab its query view is pinned to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OtherPane {
    mode: CenterView,
    /// Whether this pane is to the left of the active one.
    is_on_left: bool,
}

/// What the main window shows for one workspace right of its sidebar: the table or SQL center and the inspector.
/// The main window draws the sidebar, which this view owns, in its own column.
pub struct WorkspaceView {
    workspace: Entity<Workspace>,
    sidebar: Entity<SidebarView>,
    table_view: Entity<TableView>,
    query_tabs: Entity<QueryTabs>,
    /// The SQL view of the center, and while it is split the one of the other pane. One of them shows the tabs' own
    /// editors and the other mirrors of them, so that both panes can show the same tab. A pane keeps its view while
    /// the other pane is active.
    query_views: Vec<(Entity<QueryView>, Subscription)>,
    /// Which of `query_views` the active pane uses; the other pane uses the other one.
    active_query: usize,
    split: Option<OtherPane>,
    inspector: Entity<InspectorView>,
    pub inspector_visible: bool,
    /// The widths of the center and the inspector, which the divider between them changes.
    columns: Entity<ResizableState>,
    /// The widths of the two panes of a split.
    panes: Entity<ResizableState>,
    _subscriptions: Vec<Subscription>,
}

impl WorkspaceView {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sidebar = cx.new(|cx| SidebarView::new(workspace.clone(), window, cx));
        let inspector = cx.new(|cx| InspectorView::new(window, cx));
        let table_view = cx.new(|cx| TableView::new(workspace.clone(), inspector.clone(), window, cx));
        let query_tabs = cx.new(|cx| QueryTabs::new(workspace.clone(), window, cx));
        let query_view = cx.new(|cx| QueryView::new(query_tabs.clone(), inspector.clone(), false, window, cx));
        let first = query_view.entity_id();
        query_tabs.update(cx, |tabs, _| tabs.set_active_view(first));
        let query_views = vec![(query_view.clone(), cx.subscribe_in(&query_view, window, Self::on_query_view_event))];
        let subscriptions = vec![cx.observe(&workspace, |this, _, cx| this.workspace_changed(cx))];
        Self {
            workspace,
            sidebar,
            table_view,
            query_tabs,
            query_views,
            active_query: 0,
            split: None,
            inspector,
            inspector_visible: false,
            columns: cx.new(|_| ResizableState::default()),
            panes: cx.new(|_| ResizableState::default()),
            _subscriptions: subscriptions,
        }
    }

    /// The workspace this view shows.
    pub fn workspace(&self) -> &Entity<Workspace> {
        &self.workspace
    }

    /// Puts `sql` in the selected query tab and runs it, as snapshot mode does.
    #[cfg(feature = "snapshot")]
    pub fn run_sql(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_mode(CenterView::Sql, window, cx);
        if let Some(tab) = self.query_tabs.read(cx).selected_tab(cx) {
            let editor = tab.read(cx).editor().clone();
            editor.update(cx, |editor, cx| editor.set_text(sql, window, cx));
        }
        self.active_query_view().update(cx, |view, cx| view.run_all(window, cx));
    }

    pub fn sidebar(&self) -> &Entity<SidebarView> {
        &self.sidebar
    }

    pub fn query_tabs(&self) -> &Entity<QueryTabs> {
        &self.query_tabs
    }

    /// The SQL view of the active pane, which commands act on.
    fn active_query_view(&self) -> &Entity<QueryView> {
        &self.query_views[self.active_query].0
    }

    /// The SQL view of the pane that is not active, while the center is split.
    fn other_query_view(&self) -> Option<&Entity<QueryView>> {
        self.query_views.get(1 - self.active_query).map(|(view, _)| view)
    }

    /// Makes the SQL view of the other pane, mirroring the tabs' text when the active pane's view does not.
    fn ensure_other_query_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.query_views.len() > 1 {
            return;
        }
        let mirrors_text = !self.active_query_view().read(cx).mirrors_text();
        let view = cx.new(|cx| QueryView::new(self.query_tabs.clone(), self.inspector.clone(), mirrors_text, window, cx));
        let subscription = cx.subscribe_in(&view, window, Self::on_query_view_event);
        self.query_views.push((view, subscription));
    }

    fn on_query_view_event(&mut self, view: &Entity<QueryView>, event: &QueryViewEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            QueryViewEvent::OpenOnRight(tab) => self.open_query_tab_on_right(*tab, window, cx),
            QueryViewEvent::Activated => {
                if view.entity_id() == self.active_query_view().entity_id() {
                    self.set_center(CenterView::Sql, cx);
                } else if self.split.is_some_and(|other| other.mode == CenterView::Sql) {
                    self.activate_other_pane(cx);
                }
            }
            QueryViewEvent::ShownTabChanged(_) => self.mark_other_pane_tabs(cx),
        }
        cx.notify();
    }

    fn workspace_changed(&mut self, cx: &mut Context<Self>) {
        self.keep_panes_apart(cx);
        self.mark_other_pane_tabs(cx);
        cx.notify();
    }

    fn set_center(&mut self, center: CenterView, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            if workspace.center != center {
                workspace.center = center;
                cx.notify();
            }
        });
    }

    /// Switches the active pane to the table or the SQL editor, as the toolbar does. When the other pane of the split
    /// already shows that view, that pane becomes the active one instead.
    pub fn set_mode(&mut self, mode: CenterView, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.read(cx).center == mode {
            return;
        }
        if self.split.is_some_and(|other| other.mode == mode) {
            self.activate_other_pane(cx);
            self.focus_active_pane(window, cx);
            return;
        }
        self.set_center(mode, cx);
    }

    /// Shows the SQL editor in the other pane when both panes would show the table, as `avoidShowingTheSamePaneTwice`
    /// does: a workspace has one open table.
    fn keep_panes_apart(&mut self, cx: &mut Context<Self>) {
        let Some(other) = self.split else {
            return;
        };
        if other.mode != CenterView::Table || self.workspace.read(cx).center != CenterView::Table {
            return;
        }
        let selected = self.query_tabs.read(cx).selected_id();
        if let Some(view) = self.other_query_view() {
            view.update(cx, |view, cx| view.set_pinned_tab(Some(selected), cx));
        }
        self.split = Some(OtherPane { mode: CenterView::Sql, ..other });
    }

    /// Marks in each SQL pane's tab bar the tab the other pane shows, while both panes show SQL.
    fn mark_other_pane_tabs(&mut self, cx: &mut Context<Self>) {
        let both_sql = self.workspace.read(cx).center == CenterView::Sql && self.split.is_some_and(|other| other.mode == CenterView::Sql);
        let shown = |view: Option<&Entity<QueryView>>, cx: &App| view.filter(|_| both_sql).and_then(|view| view.read(cx).shown_id(cx));
        let (active_tab, other_tab) = (shown(Some(self.active_query_view()), cx), shown(self.other_query_view(), cx));
        self.active_query_view().update(cx, |view, cx| view.set_other_pane_tab(other_tab, cx));
        if let Some(view) = self.other_query_view() {
            view.update(cx, |view, cx| view.set_other_pane_tab(active_tab, cx));
        }
    }

    /// Makes the other pane of the split the active one, as `focusOtherPane` does. The panes keep their sides and
    /// what they show.
    fn activate_other_pane(&mut self, cx: &mut Context<Self>) {
        let (Some(other), Some(other_view)) = (self.split, self.other_query_view()) else {
            return;
        };
        let active_mode = self.workspace.read(cx).center;
        let other_tab = if other.mode == CenterView::Sql { other_view.read(cx).shown_id(cx) } else { None };
        if active_mode == CenterView::Sql {
            let selected = self.query_tabs.read(cx).selected_id();
            self.active_query_view().update(cx, |view, cx| view.set_pinned_tab(Some(selected), cx));
        }
        self.active_query = 1 - self.active_query;
        if let Some(tab) = other_tab {
            self.query_tabs.update(cx, |tabs, cx| tabs.select(tab, cx));
        }
        let active = self.active_query_view().clone();
        active.update(cx, |view, cx| view.set_pinned_tab(None, cx));
        self.query_tabs.update(cx, |tabs, _| tabs.set_active_view(active.entity_id()));
        self.split = Some(OtherPane { mode: active_mode, is_on_left: !other.is_on_left });
        self.set_center(other.mode, cx);
        self.mark_other_pane_tabs(cx);
        cx.notify();
    }

    /// Makes the pane on the right, or with `is_right` false the one on the left, the active one. Returns whether it
    /// was not.
    fn activate_pane(&mut self, is_right: bool, cx: &mut Context<Self>) -> bool {
        if !self.split.is_some_and(|other| other.is_on_left != is_right) {
            return false;
        }
        self.activate_other_pane(cx);
        true
    }

    /// Gives keyboard focus to the active pane: the table's grid or the SQL editor.
    fn focus_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.workspace.read(cx).center {
            CenterView::Table => self.table_view.update(cx, |table, cx| table.focus_grid(window, cx)),
            CenterView::Sql => self.active_query_view().update(cx, |view, cx| view.focus_editor(window, cx)),
        }
    }

    /// Shows `mode` in a pane on the right of the active one, in SQL mode with `tab` or the selected tab.
    fn open_other_pane(&mut self, mode: CenterView, tab: Option<TabId>, window: &mut Window, cx: &mut Context<Self>) {
        if self.split.is_none() {
            self.panes = cx.new(|_| ResizableState::default());
        }
        self.ensure_other_query_view(window, cx);
        let tab = tab.unwrap_or_else(|| self.query_tabs.read(cx).selected_id());
        if let Some(view) = self.other_query_view() {
            view.update(cx, |view, cx| view.set_pinned_tab(Some(tab), cx));
        }
        self.split = Some(OtherPane { mode, is_on_left: false });
        self.mark_other_pane_tabs(cx);
        cx.notify();
    }

    /// Shows the view the active pane does not show on its right: the SQL editor beside the table, or the table beside
    /// the SQL editor.
    pub fn open_split_with_other_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = match self.workspace.read(cx).center {
            CenterView::Table => CenterView::Sql,
            CenterView::Sql => CenterView::Table,
        };
        self.open_other_pane(mode, None, window, cx);
    }

    /// Shows a query tab in a pane on the right, also when the active pane shows the same tab; both panes then edit
    /// the same SQL.
    pub fn open_query_tab_on_right(&mut self, tab: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.query_tabs.read(cx).tab(tab, cx).is_some() {
            self.open_other_pane(CenterView::Sql, Some(tab), window, cx);
        }
    }

    /// Shows the SQL editor in the active pane and another query tab on its right: one that neither pane shows, or a
    /// new one.
    pub fn open_another_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.query_tabs.read(cx).selected_id();
        let beside = self.other_query_view().filter(|_| self.split.is_some_and(|other| other.mode == CenterView::Sql)).and_then(|view| view.read(cx).shown_id(cx));
        let free = self.query_tabs.read(cx).tabs().iter().map(|tab| tab.read(cx).id()).find(|id| *id != shown && Some(*id) != beside);
        let tab = match free {
            Some(tab) => tab,
            None => self.query_tabs.update(cx, |tabs, cx| tabs.new_tab("", None, None, Some(shown), false, window, cx)),
        };
        self.set_center(CenterView::Sql, cx);
        self.open_other_pane(CenterView::Sql, Some(tab), window, cx);
    }

    /// Whether two views of this workspace are side by side.
    pub fn is_split(&self) -> bool {
        self.split.is_some()
    }

    /// How wide the inspector was laid out, while it is shown.
    pub fn inspector_width(&self, cx: &App) -> Option<Pixels> {
        if !self.inspector_visible {
            return None;
        }
        self.columns.read(cx).sizes().get(1).copied().filter(|width| *width >= INSPECTOR_WIDTH_RANGE.start)
    }

    /// Closes the pane that is not active.
    pub fn close_split(&mut self, cx: &mut Context<Self>) {
        self.split = None;
        if self.query_views.len() > 1 {
            drop(self.query_views.remove(1 - self.active_query));
            self.active_query = 0;
        }
        self.mark_other_pane_tabs(cx);
        cx.notify();
    }

    /// Closes the active pane and leaves the other one on its own.
    fn close_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.split.is_none() {
            return;
        }
        self.activate_other_pane(cx);
        self.close_split(cx);
        self.focus_active_pane(window, cx);
    }

    /// Closes the pane on the right, or with `is_right` false the one on the left, and leaves the other on its own.
    fn close_pane(&mut self, is_right: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(other) = self.split else {
            return;
        };
        if other.is_on_left != is_right {
            self.close_split(cx);
        } else {
            self.close_active_pane(window, cx);
        }
    }

    /// Makes the other pane of this workspace's split the active one and gives it keyboard focus. Returns whether
    /// there was one.
    pub fn focus_other_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.split.is_none() {
            return false;
        }
        self.activate_other_pane(cx);
        self.focus_active_pane(window, cx);
        true
    }

    /// The bar across a pane while its connection is lost or being opened again, as `ConnectionLostBar` draws it.
    fn connection_banner(&self, pane: &'static str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let colors = palette(cx);
        let state = self.workspace.read(cx).connection_state().clone();
        let status: Vec<AnyElement> = match &state {
            ConnectionState::Connected => return None,
            ConnectionState::Reconnecting(attempt) => vec![
                Spinner::new().with_size(px(16.)).color(colors.secondary).into_any_element(),
                div().flex_none().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD).child(trf("Reconnecting (attempt %lld)…", &[attempt])).into_any_element(),
            ],
            ConnectionState::Lost(reason) => {
                let tip: SharedString = reason.clone().into();
                vec![
                    Icon::new(IconName::Frame).path(icon("unplug")).size(px(14.)).flex_none().into_any_element(),
                    div().flex_none().whitespace_nowrap().font_weight(FontWeight::SEMIBOLD).child(tr("Connection lost")).into_any_element(),
                    div()
                        .id(SharedString::from(format!("{pane}-connection-lost-reason")))
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(reason.clone())
                        .into_any_element(),
                ]
            }
        };
        let is_lost = matches!(state, ConnectionState::Lost(_));
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(10.))
                .pl(px(14.))
                .pr(px(10.))
                .h(px(36.))
                .bg(colors.production_background)
                .text_color(colors.error_text)
                .text_size(px(12.))
                .children(status)
                .child(div().flex_1().min_w(px(8.)))
                .child(controls::push_button(SharedString::from(format!("{pane}-disconnect")), cx).child(tr("Disconnect")).on_click(|_, window, cx| window.dispatch_action(Box::new(Disconnect), cx)))
                .when(is_lost, |bar| {
                    bar.child(
                        controls::primary_button(SharedString::from(format!("{pane}-reconnect-now")), cx)
                            .child(tr("Reconnect Now"))
                            .on_click(cx.listener(|this, _, _, cx| this.workspace.update(cx, |workspace, cx| workspace.reconnect_now(cx)))),
                    )
                })
                .into_any_element(),
        )
    }

    /// Names the workspace and the view one pane of the split shows, as `PaneHeader` does. The active pane is underlined.
    fn pane_header(&self, is_right: bool, mode: CenterView, query: usize, is_active: bool, cx: &mut Context<Self>) -> AnyElement {
        let shows_sql = mode == CenterView::Sql;
        let tab_title = if shows_sql {
            let tabs = self.query_tabs.read(cx);
            self.query_views[query].0.read(cx).shown_id(cx).and_then(|id| tabs.tab(id, cx)).map(|tab| tab.read(cx).title().to_string())
        } else {
            None
        };
        let this = cx.entity().downgrade();
        let closing = this.clone();
        pane_header_bar(
            SharedString::from(if is_right { "right" } else { "left" }),
            self.workspace.read(cx).profile(),
            shows_sql,
            tab_title,
            is_active,
            move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.activate_pane(is_right, cx) {
                        this.focus_active_pane(window, cx);
                    }
                });
            },
            move |window, cx| {
                let _ = closing.update(cx, |this, cx| this.close_pane(is_right, window, cx));
            },
            cx,
        )
    }

    /// Lets a table or SQL view take the room left under the bars above it.
    fn fill(content: AnyElement) -> Div {
        div().flex().flex_col().flex_1().min_w_0().min_h_0().child(content)
    }

    /// The table, or the SQL view `query`, in a pane on `side`.
    fn content(&self, side: &'static str, mode: CenterView, query: usize) -> Div {
        let (content, name) = match mode {
            CenterView::Table => (self.table_view.clone().into_any_element(), "table"),
            CenterView::Sql => (self.query_views[query].0.clone().into_any_element(), "sql"),
        };
        Self::fill(content).debug_selector(move || format!("{side}-{name}"))
    }

    /// One pane of the split. Pressing any mouse button in a pane that is not active makes it the active one first.
    fn pane(&self, is_right: bool, mode: CenterView, query: usize, is_active: bool, cx: &mut Context<Self>) -> AnyElement {
        let side = if is_right { "right" } else { "left" };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .when(is_active, |pane| pane.debug_selector(move || format!("{side}-active")))
            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                if this.activate_pane(is_right, cx) {
                    this.focus_active_pane(window, cx);
                }
            }))
            .child(self.pane_header(is_right, mode, query, is_active, cx))
            .children(self.connection_banner(side, cx))
            .child(self.content(side, mode, query))
            .into_any_element()
    }

    /// Two panes side by side, with a divider that changes their widths.
    fn split_panes(&self, left: AnyElement, right: AnyElement) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .child(
                h_resizable("workspace-split")
                    .with_state(&self.panes)
                    .child(resizable_panel().size_range(PANE_MIN_WIDTH..Pixels::MAX).child(left))
                    .child(resizable_panel().size_range(PANE_MIN_WIDTH..Pixels::MAX).child(right)),
            )
            .into_any_element()
    }

    fn center(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let mode = self.workspace.read(cx).center;
        let root = div().flex().flex_col().flex_1().min_w_0().h_full().bg(holder_ground(colors.window, cx));
        let body = match self.split {
            Some(other) => {
                let active = self.pane(other.is_on_left, mode, self.active_query, true, cx);
                let second = self.pane(!other.is_on_left, other.mode, 1 - self.active_query, false, cx);
                let (left, right) = if other.is_on_left { (second, active) } else { (active, second) };
                root.child(self.split_panes(left, right))
            }
            None => root.children(self.connection_banner("main", cx)).child(self.content("main", mode, self.active_query)),
        };
        body.into_any_element()
    }

    fn inspector_panel(&self, cx: &App) -> AnyElement {
        let colors = palette(cx);
        div().size_full().bg(holder_ground(colors.window, cx)).child(self.inspector.clone()).into_any_element()
    }

    /// Runs a table command when the table has focus or is on screen alone, and lets other views handle it otherwise.
    fn on_table<A: Action>(view: WeakEntity<Self>, run: fn(&mut TableView, &mut Window, &mut Context<TableView>)) -> impl Fn(&A, &mut Window, &mut App) + 'static {
        move |_, window, cx| {
            let _ = view.update(cx, |this, cx| {
                if this.workspace.read(cx).center == CenterView::Table {
                    this.table_view.update(cx, |table, cx| run(table, window, cx));
                } else {
                    cx.propagate();
                }
            });
        }
    }

    /// Shows the table, then runs a table command.
    fn showing_table<A: Action>(view: WeakEntity<Self>, run: fn(&mut TableView, &mut Window, &mut Context<TableView>)) -> impl Fn(&A, &mut Window, &mut App) + 'static {
        move |_, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.set_mode(CenterView::Table, window, cx);
                this.table_view.update(cx, |table, cx| run(table, window, cx));
            });
        }
    }

    /// Shows the SQL editor, then runs a query command on the SQL view of the active pane. Commands typed while a SQL
    /// view has focus never get here; that view handles them itself.
    fn showing_sql<A: Action>(view: WeakEntity<Self>, run: fn(&mut QueryView, &mut Window, &mut Context<QueryView>)) -> impl Fn(&A, &mut Window, &mut App) + 'static {
        move |_, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.set_mode(CenterView::Sql, window, cx);
                this.active_query_view().update(cx, |view, cx| run(view, window, cx));
            });
        }
    }

    /// Runs a command that both the table and the SQL results understand, on whichever the workspace shows.
    fn on_either<A: Action>(
        view: WeakEntity<Self>,
        table: fn(&mut TableView, &mut Window, &mut Context<TableView>),
        query: fn(&mut QueryView, &mut Window, &mut Context<QueryView>),
    ) -> impl Fn(&A, &mut Window, &mut App) + 'static {
        move |_, window, cx| {
            let _ = view.update(cx, |this, cx| match this.workspace.read(cx).center {
                CenterView::Table => this.table_view.update(cx, |view, cx| table(view, window, cx)),
                CenterView::Sql => this.active_query_view().update(cx, |view, cx| query(view, window, cx)),
            });
        }
    }

    /// Which of the table and SQL commands can act now, as the Swift app's menu validation decides.
    pub fn command_state(&self, cx: &App) -> CommandState {
        let workspace = self.workspace.read(cx);
        let shows_sql = workspace.center == CenterView::Sql;
        let tab = self.query_tabs.read(cx).selected_tab(cx);
        let tab = tab.as_ref().map(|tab| tab.read(cx));
        let is_running = tab.is_some_and(|tab| tab.is_running());
        let holds_rows = workspace.opened_object().is_some_and(|object| object.holds_rows());
        let is_editing_table = !shows_sql && workspace.editor.is_editable();
        let has_changes = if shows_sql {
            tab.is_some_and(|tab| tab.result_editor().has_changes() && !tab.is_committing())
        } else {
            is_editing_table && workspace.editor.has_changes() && !workspace.is_committing()
        };
        CommandState {
            shows_sql,
            is_running,
            holds_rows,
            is_table_page: !shows_sql && holds_rows && workspace.content_mode == ContentMode::Data,
            is_editing_table,
            has_changes,
        }
    }

    /// Puts the table and SQL commands on `element`, acting on `view`. The view puts them on itself; the main
    /// window puts them on its root for the workspace on screen, so they work while the sidebar, the rail or the
    /// toolbar has focus. Commands that cannot act in `state` are left off, so the menu bar shows them dimmed.
    pub fn with_actions<E: InteractiveElement + FluentBuilder>(element: E, view: WeakEntity<Self>, state: CommandState) -> E {
        let v = || view.clone();
        element
            .when(state.has_changes, |element| {
                element
                    .on_action(Self::on_either::<ReviewAndCommit>(v(), |table, window, cx| table.review_changes(window, cx), |query, window, cx| query.review_and_commit(window, cx)))
                    .on_action(Self::on_either::<DiscardChanges>(v(), |table, _, cx| table.discard_changes(cx), |query, window, cx| query.discard_changes(window, cx)))
            })
            .on_action(Self::on_either::<Export>(v(), |table, window, cx| table.export(window, cx), |query, window, cx| query.export(window, cx)))
            .when(state.is_editing_table, |element| {
                element
                    .on_action(Self::on_table::<DuplicateRows>(v(), |table, _, cx| table.duplicate_rows(cx)))
                    .on_action(Self::showing_table::<AddRow>(v(), |table, _, cx| table.add_row(cx)))
            })
            .when(state.is_editing_table && state.is_table_page, |element| {
                element
                    .on_action(Self::on_table::<DeleteRows>(v(), |table, _, cx| table.delete_rows(cx)))
                    .on_action(Self::on_table::<SetCellsNull>(v(), |table, _, cx| table.set_cells(EditedValue::Null, cx)))
                    .on_action(Self::on_table::<SetCellsEmpty>(v(), |table, _, cx| table.set_cells(EditedValue::Text(String::new()), cx)))
                    .on_action(Self::on_table::<SetCellsDefault>(v(), |table, _, cx| table.set_cells(EditedValue::Default, cx)))
            })
            .on_action(Self::on_table::<ImportCsv>(v(), |table, window, cx| table.import_csv(window, cx)))
            .when(state.is_table_page, |element| element.on_action(Self::on_table::<CountRowsExactly>(v(), |table, _, cx| table.count_rows_exactly(cx))))
            .on_action(Self::on_either::<Find>(v(), |table, window, cx| table.find(window, cx), |query, window, cx| query.find_in_results(&Find, window, cx)))
            .on_action(Self::on_table::<input::Undo>(v(), |table, _, cx| table.undo(cx)))
            .on_action(Self::on_table::<input::Redo>(v(), |table, _, cx| table.redo(cx)))
            .when(state.holds_rows, |element| {
                element
                    .on_action(Self::showing_table::<ShowData>(v(), |table, _, cx| table.show_data(cx)))
                    .on_action(Self::showing_table::<ShowStructure>(v(), |table, _, cx| table.show_structure(cx)))
            })
            .when(!state.is_running, |element| {
                element
                    .on_action(Self::showing_sql::<RunStatement>(v(), |view, window, cx| view.run_statement(window, cx)))
                    .on_action(Self::showing_sql::<RunAll>(v(), |view, window, cx| view.run_all(window, cx)))
                    .on_action(Self::showing_sql::<RunSelection>(v(), |view, window, cx| view.run_selection(window, cx)))
            })
            .on_action(Self::showing_sql::<FormatSql>(v(), |view, window, cx| view.format_sql(window, cx)))
            .when(state.is_running, |element| element.on_action(Self::showing_sql::<StopQuery>(v(), |view, window, cx| view.stop(window, cx))))
            .on_action(Self::showing_sql::<ShowQueryHistory>(v(), |view, window, cx| view.show_history(window, cx)))
            .on_action(Self::showing_sql::<NewQueryTab>(v(), |view, window, cx| view.new_tab(window, cx)))
            .when(state.shows_sql, |element| element.on_action(Self::showing_sql::<CloseTab>(v(), |view, window, cx| view.close_tab(window, cx))))
            .on_action(Self::showing_sql::<NextQueryTab>(v(), |view, window, cx| view.next_tab(window, cx)))
            .on_action(Self::showing_sql::<PreviousQueryTab>(v(), |view, window, cx| view.previous_tab(window, cx)))
            .on_action(Self::showing_sql::<OpenSqlFile>(v(), |view, window, cx| view.open_sql_file(window, cx)))
            .on_action(Self::showing_sql::<SaveSql>(v(), |view, window, cx| view.save_sql(window, cx)))
            .on_action(Self::showing_sql::<SaveSqlAs>(v(), |view, window, cx| view.save_sql_as(window, cx)))
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Self::with_actions(div(), cx.entity().downgrade(), self.command_state(cx))
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                h_resizable("workspace-columns")
                    .with_state(&self.columns)
                    .child(resizable_panel().min_w_0().child(self.center(cx)))
                    .child(
                        resizable_panel()
                            .visible(self.inspector_visible)
                            .size(INSPECTOR_WIDTH)
                            .size_range(INSPECTOR_WIDTH_RANGE)
                            .fixed()
                            .child(self.inspector_panel(cx)),
                    ),
            )
    }
}

/// The 28 pt header over each pane of a split: the connection's tag dot and name, Table or SQL, the query tab's
/// title, and a button that closes the pane. The active pane, which commands act on, is underlined in the accent color.
#[allow(clippy::too_many_arguments)]
pub fn pane_header_bar(
    side: SharedString,
    profile: &ConnectionProfile,
    shows_sql: bool,
    tab_title: Option<String>,
    is_active: bool,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = palette(cx);
    let name = profile.name.clone();
    let dot = profile.tag.as_ref().map(|tag| tag_tone(tag.color, cx).dot);
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .pl(px(12.))
        .pr(px(6.))
        .h(px(28.))
        .bg(ground_palette(cx).window)
        .text_size(px(12.))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| on_activate(window, cx))
        .when_some(dot, |header, dot| header.child(div().flex_none().size(px(8.)).rounded_full().bg(dot)))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis_middle()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if is_active { colors.label } else { colors.secondary })
                .child(name),
        )
        .child(div().flex_none().whitespace_nowrap().text_color(colors.secondary).child(if shows_sql { SharedString::from("SQL") } else { tr("Table") }))
        .when_some(tab_title, |header, title| header.child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis_middle().text_color(colors.secondary).child(title)))
        .child(div().flex_1().min_w(px(4.)))
        .child(
            div()
                .id(SharedString::from(format!("close-{side}-pane")))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(22.))
                .px(px(6.))
                .rounded(px(4.))
                .text_color(colors.secondary)
                .hover(|button| button.bg(colors.hover))
                .tooltip(|window, cx| Tooltip::new(tr("Close this pane")).build(window, cx))
                .on_click(move |_, window, cx| on_close(window, cx))
                .child(div().flex().items_center().justify_center().size(px(20.)).child(Icon::new(IconName::Close).size(px(11.)))),
        )
        .child(div().absolute().left_0().right_0().bottom_0().h(px(if is_active { 2. } else { 1. })).bg(if is_active { colors.accent } else { colors.separator }))
        .into_any_element()
}

#[cfg(all(test, feature = "snapshot"))]
mod interaction_tests {
    use gpui_kit::{Action, Context, FocusHandle, InteractiveElement, IntoElement, Render, TestAppContext, WeakEntity, Window, div};

    use super::{CommandState, WorkspaceView};
    use crate::commands::{AddRow, CloseTab, CountRowsExactly, DeleteRows, ReviewAndCommit, RunAll, ShowStructure, StopQuery};

    struct Root {
        state: CommandState,
        focus: FocusHandle,
    }

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            WorkspaceView::with_actions(div().track_focus(&self.focus), WeakEntity::new_invalid(), self.state)
        }
    }

    /// Whether `action` can act, as the menu bar asks, in a window whose focused root carries the workspace commands for `state`.
    fn available(state: CommandState, action: &dyn Action) -> bool {
        let mut cx = TestAppContext::single();
        let (root, cx) = cx.add_window_view(|_, cx| Root { state, focus: cx.focus_handle() });
        cx.update(|window, cx| {
            let focus = root.read(cx).focus.clone();
            focus.focus(window, cx);
            window.draw(cx).clear(cx);
        });
        cx.update(|window, cx| window.is_action_available(action, cx))
    }

    #[test]
    fn close_tab_acts_only_while_the_sql_editor_is_on_screen() {
        assert!(available(CommandState { shows_sql: true, ..CommandState::default() }, &CloseTab));
        assert!(!available(CommandState::default(), &CloseTab));
    }

    #[test]
    fn running_decides_between_run_and_stop() {
        assert!(available(CommandState::default(), &RunAll));
        assert!(!available(CommandState::default(), &StopQuery));
        let running = CommandState { is_running: true, ..CommandState::default() };
        assert!(!available(running, &RunAll));
        assert!(available(running, &StopQuery));
    }

    #[test]
    fn table_commands_need_an_editable_table_page_or_changes() {
        assert!(!available(CommandState::default(), &ReviewAndCommit));
        assert!(available(CommandState { has_changes: true, ..CommandState::default() }, &ReviewAndCommit));
        assert!(!available(CommandState::default(), &AddRow));
        let editing = CommandState { holds_rows: true, is_editing_table: true, ..CommandState::default() };
        assert!(available(editing, &AddRow));
        assert!(available(editing, &ShowStructure));
        assert!(!available(editing, &DeleteRows));
        assert!(!available(editing, &CountRowsExactly));
        let page = CommandState { is_table_page: true, ..editing };
        assert!(available(page, &DeleteRows));
        assert!(available(page, &CountRowsExactly));
    }
}
