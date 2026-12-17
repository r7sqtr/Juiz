use std::path::{Path, PathBuf};
use std::time::Instant;

use juiz_store::{QueryTabsDocument, SafeMode, SavedQueryTab};
use gpui_kit::*;
use uuid::Uuid;

use super::logic;
use super::tab::{QueryTab, TabId};
use crate::app_state::AppState;
use crate::i18n::{tr, trf};
use crate::workspace::{CenterView, Workspace, WorkspaceEvent};

/// Something about the tab list that views showing a tab react to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryTabsEvent {
    /// The tab was closed; a view pinned to it shows another tab.
    TabClosed(TabId),
}

/// The query tabs of one workspace: their order, the selected one, and what is saved between launches.
pub struct QueryTabs {
    workspace: Entity<Workspace>,
    profile_id: Uuid,
    tabs: Vec<Entity<QueryTab>>,
    selected: TabId,
    /// The view whose result row the inspector shows.
    active_view: Option<EntityId>,
    schema: Option<String>,
    read_only: bool,
    is_closed: bool,
    tab_subscriptions: Vec<(TabId, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<QueryTabsEvent> for QueryTabs {}

impl QueryTabs {
    /// Restores the tabs saved for the workspace's connection, or one empty tab.
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (profile_id, schema, read_only) = {
            let workspace = workspace.read(cx);
            (workspace.profile().id, workspace.browsing_schema(), workspace.safe_mode() == SafeMode::ReadOnly)
        };
        let store = AppState::get(cx).tabs.clone();
        let document = store.load(profile_id);
        let mut tabs = Vec::with_capacity(document.tabs.len().max(1));
        for saved in &document.tabs {
            let text = store.text(saved.id, profile_id);
            let file = saved.file_path.as_ref().map(PathBuf::from);
            tabs.push(make_tab(&workspace, saved.id, logic::restored_tab_title(&saved.title), &text, file, window, cx));
        }
        if tabs.is_empty() {
            tabs.push(make_tab(&workspace, Uuid::new_v4(), logic::next_tab_title(&[]), "", None, window, cx));
        }
        let ids: Vec<TabId> = tabs.iter().map(|tab| tab.read(cx).id()).collect();
        let selected = document.selected_id.filter(|id| ids.contains(id)).unwrap_or(ids[0]);
        let subscriptions = vec![cx.subscribe(&workspace, Self::on_workspace_event), cx.observe(&workspace, Self::on_workspace_changed)];
        let mut this = Self {
            workspace,
            profile_id,
            tabs: Vec::new(),
            selected,
            active_view: None,
            schema,
            read_only,
            is_closed: false,
            tab_subscriptions: Vec::new(),
            _subscriptions: subscriptions,
        };
        for tab in tabs {
            this.watch(&tab, cx);
            this.tabs.push(tab);
        }
        this
    }

    fn watch(&mut self, tab: &Entity<QueryTab>, cx: &mut Context<Self>) {
        let id = tab.read(cx).id();
        self.tab_subscriptions.push((id, cx.observe(tab, |_, _, cx| cx.notify())));
    }

    pub fn workspace(&self) -> &Entity<Workspace> {
        &self.workspace
    }

    /// The tabs in the order of the tab bar.
    pub fn tabs(&self) -> &[Entity<QueryTab>] {
        &self.tabs
    }

    pub fn tab(&self, id: TabId, cx: &App) -> Option<Entity<QueryTab>> {
        self.tabs.iter().find(|tab| tab.read(cx).id() == id).cloned()
    }

    fn index(&self, id: TabId, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.read(cx).id() == id)
    }

    pub fn selected_id(&self) -> TabId {
        self.selected
    }

    /// The selected tab, which the main pane shows.
    pub fn selected_tab(&self, cx: &App) -> Option<Entity<QueryTab>> {
        self.tab(self.selected, cx).or_else(|| self.tabs.first().cloned())
    }

    /// The view whose selected result row the inspector shows.
    pub fn active_view(&self) -> Option<EntityId> {
        self.active_view
    }

    /// Makes `view` the one whose selected result row the inspector shows.
    pub fn set_active_view(&mut self, view: EntityId) {
        self.active_view = Some(view);
    }

    pub fn select(&mut self, id: TabId, cx: &mut Context<Self>) {
        if id == self.selected || self.index(id, cx).is_none() {
            return;
        }
        self.selected = id;
        self.save_document(cx);
        cx.notify();
    }

    /// The tab `offset` steps from `from` in the tab bar, wrapping around.
    pub fn adjacent(&self, from: TabId, offset: isize, cx: &App) -> Option<TabId> {
        let index = logic::adjacent_index(self.index(from, cx)?, self.tabs.len(), offset)?;
        Some(self.tabs[index].read(cx).id())
    }

    fn titles(&self, cx: &App) -> Vec<String> {
        self.tabs.iter().map(|tab| tab.read(cx).title().to_string()).collect()
    }

    /// Adds a tab after `after` (the selected tab when `None`) holding `text`, optionally linked to a file whose
    /// contents are `file`. With `select`, the main pane shows it.
    pub fn new_tab(
        &mut self,
        text: &str,
        title: Option<String>,
        file: Option<(PathBuf, String)>,
        after: Option<TabId>,
        select: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TabId {
        let title = title.unwrap_or_else(|| logic::next_tab_title(&self.titles(cx)));
        let id = Uuid::new_v4();
        let tab = make_tab(&self.workspace, id, title, text, None, window, cx);
        if let Some((path, file_text)) = file {
            tab.update(cx, |tab, cx| tab.link_file(path, file_text, cx));
        }
        let index = self.index(after.unwrap_or(self.selected), cx).map_or(self.tabs.len(), |index| index + 1);
        self.watch(&tab, cx);
        self.tabs.insert(index, tab.clone());
        tab.update(cx, |tab, cx| tab.save_text_now(cx));
        if select {
            self.selected = id;
        }
        self.save_document(cx);
        cx.notify();
        id
    }

    /// Closes a tab, asking first when its SQL is not saved to a file and would be lost, or a query runs in it.
    pub fn request_close(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab(id, cx) else {
            return;
        };
        let (needs_confirmation, title, running) = {
            let tab = tab.read(cx);
            (logic::close_needs_confirmation(&tab.text(cx), tab.is_saved_to_file(), tab.is_running()), tab.title().to_string(), tab.is_running())
        };
        if !needs_confirmation {
            self.close_tab(id, window, cx);
            return;
        }
        let message = trf("Close “%@”?", &[&title]);
        let detail = if running {
            tr("A query is running in this tab. Closing it stops the query and discards the tab’s SQL.")
        } else {
            tr("The tab’s SQL is not saved to a file and will be discarded. Statements you ran stay in the history.")
        };
        let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &[PromptButton::Ok(tr("Close Tab")), PromptButton::Cancel(tr("Cancel"))], cx);
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.close_tab(id, window, cx));
            });
        })
        .detach();
    }

    /// Closes a tab and its connection without asking. The last tab is replaced by an empty one.
    pub fn close_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.index(id, cx) else {
            return;
        };
        let tab = self.tabs.remove(index);
        self.tab_subscriptions.retain(|(tab_id, _)| *tab_id != id);
        tab.update(cx, |tab, cx| {
            tab.forget_pending_save();
            tab.disconnect(cx).detach();
        });
        let _ = AppState::get(cx).tabs.remove_text(id, self.profile_id);
        if self.tabs.is_empty() {
            let replacement = make_tab(&self.workspace, Uuid::new_v4(), logic::next_tab_title(&[]), "", None, window, cx);
            self.watch(&replacement, cx);
            self.tabs.push(replacement);
        }
        if self.selected == id || self.index(self.selected, cx).is_none() {
            self.selected = self.tabs[logic::index_after_close(index, self.tabs.len())].read(cx).id();
        }
        self.save_document(cx);
        cx.emit(QueryTabsEvent::TabClosed(id));
        cx.notify();
    }

    /// Renames a tab; a blank name changes nothing.
    pub fn rename(&mut self, id: TabId, title: &str, cx: &mut Context<Self>) {
        let (Some(title), Some(tab)) = (logic::renamed_title(title), self.tab(id, cx)) else {
            return;
        };
        tab.update(cx, |tab, cx| tab.set_title(title, cx));
        self.save_document(cx);
        cx.notify();
    }

    /// Moves a tab one place to the left (`offset` -1) or right (`offset` 1).
    pub fn move_tab(&mut self, id: TabId, offset: isize, cx: &mut Context<Self>) {
        let Some(index) = self.index(id, cx) else {
            return;
        };
        let target = index as isize + offset;
        if target < 0 || target as usize >= self.tabs.len() {
            return;
        }
        self.tabs.swap(index, target as usize);
        self.save_document(cx);
        cx.notify();
    }

    /// Shows a `.sql` file: the tab already linked to it, otherwise the tab `current` when it is empty, otherwise
    /// a new tab after it. Returns the tab that shows the file.
    pub fn open_file(&mut self, path: PathBuf, text: String, current: TabId, select: bool, window: &mut Window, cx: &mut Context<Self>) -> TabId {
        let wanted = standardized(&path);
        let existing = self.tabs.iter().find(|tab| tab.read(cx).file_path().is_some_and(|file| standardized(file) == wanted)).map(|tab| tab.read(cx).id());
        if let Some(existing) = existing {
            if select {
                self.select(existing, cx);
            }
            return existing;
        }
        let reusable = self.tab(current, cx).filter(|tab| {
            let tab = tab.read(cx);
            tab.file_path().is_none() && tab.text(cx).trim().is_empty()
        });
        if let Some(tab) = reusable {
            tab.update(cx, |tab, cx| {
                tab.replace_text(&text, window, cx);
                tab.link_file(path, text, cx);
                tab.save_text_now(cx);
            });
            if select {
                self.selected = current;
            }
            self.save_document(cx);
            cx.notify();
            return current;
        }
        let title = logic::file_title(&path);
        self.new_tab(&text.clone(), Some(title), Some((path, text)), Some(current), select, window, cx)
    }

    /// Links a tab to the file its text was just written to.
    pub fn saved_to_file(&mut self, id: TabId, path: PathBuf, text: String, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab(id, cx) {
            tab.update(cx, |tab, cx| tab.link_file(path, text, cx));
            self.save_document(cx);
            cx.notify();
        }
    }

    fn save_document(&mut self, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let tabs = self
            .tabs
            .iter()
            .map(|tab| {
                let tab = tab.read(cx);
                SavedQueryTab { id: tab.id(), title: tab.title().to_string(), file_path: tab.file_path().map(|path| path.to_string_lossy().into_owned()) }
            })
            .collect();
        let document = QueryTabsDocument::new(tabs, Some(self.selected));
        if crate::connections::is_deleted(self.profile_id, cx) {
            return;
        }
        if let Err(error) = AppState::get(cx).tabs.save(&document, self.profile_id) {
            let message = trf("Could not save the query tabs: %@", &[&error]).to_string();
            self.workspace.update(cx, |workspace, cx| workspace.set_error(Some(message), cx));
        }
    }

    /// Writes every tab's text and the tab list now.
    pub fn save_all(&mut self, cx: &mut Context<Self>) {
        for tab in self.tabs.clone() {
            tab.update(cx, |tab, cx| tab.save_text_now(cx));
        }
        self.save_document(cx);
    }

    /// When the oldest query running in these tabs started.
    pub fn running_since(&self, cx: &App) -> Option<Instant> {
        self.tabs.iter().filter_map(|tab| tab.read(cx).run_started_at()).min()
    }

    /// Uncommitted edits of query results, over all tabs.
    pub fn pending_result_changes(&self, cx: &App) -> usize {
        self.tabs.iter().map(|tab| tab.read(cx).result_editor().pending_count()).sum()
    }

    /// Saves the tabs and closes their connections. Safe to call more than once.
    pub fn close(&mut self, cx: &mut Context<Self>) -> Task<()> {
        if self.is_closed {
            return Task::ready(());
        }
        self.is_closed = true;
        self.save_all(cx);
        let closing: Vec<Task<()>> = self.tabs.clone().into_iter().map(|tab| tab.update(cx, |tab, cx| tab.disconnect(cx))).collect();
        cx.background_executor().spawn(async move {
            for task in closing {
                task.await;
            }
        })
    }

    fn on_workspace_event(&mut self, workspace: Entity<Workspace>, event: &WorkspaceEvent, cx: &mut Context<Self>) {
        if self.is_closed {
            return;
        }
        match event {
            WorkspaceEvent::SessionReplaced => {
                for tab in self.tabs.clone() {
                    tab.update(cx, |tab, cx| {
                        tab.disconnect(cx).detach();
                        tab.update_dialect(cx);
                    });
                }
                if workspace.read(cx).center == CenterView::Sql
                    && let Some(tab) = self.selected_tab(cx)
                {
                    tab.update(cx, |tab, cx| tab.warm_up(cx));
                }
            }
            WorkspaceEvent::CatalogChanged => {
                let catalog = workspace.read(cx).completion_catalog().clone();
                for tab in self.tabs.clone() {
                    let catalog = catalog.clone();
                    tab.update(cx, |tab, cx| tab.set_catalog(catalog, cx));
                }
            }
            WorkspaceEvent::PageChanged => {}
        }
    }

    fn on_workspace_changed(&mut self, workspace: Entity<Workspace>, cx: &mut Context<Self>) {
        if self.is_closed {
            return;
        }
        let (schema, read_only) = {
            let workspace = workspace.read(cx);
            (workspace.browsing_schema(), workspace.safe_mode() == SafeMode::ReadOnly)
        };
        if schema != self.schema {
            self.schema = schema;
            for tab in self.tabs.clone() {
                tab.update(cx, |tab, cx| tab.sync_namespace(cx));
            }
        }
        if read_only != self.read_only {
            self.read_only = read_only;
            for tab in self.tabs.clone() {
                tab.update(cx, |tab, cx| tab.apply_safe_mode(cx));
            }
        }
    }
}

fn make_tab(workspace: &Entity<Workspace>, id: TabId, title: String, text: &str, file: Option<PathBuf>, window: &mut Window, cx: &mut App) -> Entity<QueryTab> {
    let workspace = workspace.clone();
    cx.new(|cx| QueryTab::new(id, title, text, file, workspace, window, cx))
}

/// The path with symbolic links and `..` resolved when the file exists, for comparing files.
fn standardized(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
