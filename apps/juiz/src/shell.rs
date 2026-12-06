pub mod chrome;
#[cfg(all(test, feature = "snapshot"))]
mod pane_tests;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use juiz_session::DatabaseSession;
use juiz_store::TagColor;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use uuid::Uuid;

use crate::assets::icon;
use crate::commands::{
    CloseSplit, CloseWindow, CloseWorkspace, CountRowsExactly, Disconnect, Dump, FocusOtherPane, MenuState, ReloadSchema, Restore, SelectWorkspace, SplitWithAnotherQueryTab, SplitWithOtherView,
    ShowConnections, ShowData, ShowProcessList, ShowSqlEditor, ShowStructure, ShowTable, ToggleInspector, ToggleSidebar,
};
use crate::i18n::{tr, trf};
use crate::settings::{Settings, WindowFrame};
use crate::sidebar::{SIDEBAR_WIDTH, SIDEBAR_WIDTH_RANGE};
use crate::connections::appearance::route;
use crate::theme::{ground_palette, holder_ground, palette, tag_tone};
use crate::workspace::{CenterView, ConnectionState, ContentMode, Workspace};
use crate::workspace_view::{INSPECTOR_WIDTH, WorkspaceView};
use chrome::{Segment, SegmentStyle, TOP_BAR_HEIGHT, Trigger, icon_button, segmented};

const RAIL_WIDTH: Pixels = px(68.);
/// The narrowest each of two panes side by side gets.
pub const PANE_MIN_WIDTH: Pixels = px(280.);
/// Height of the red band under the toolbar on a production connection.
const PRODUCTION_BAND_HEIGHT: Pixels = px(3.);
/// How often the running time in the connection button is redrawn.
const RUNNING_TICK: Duration = Duration::from_millis(100);
/// The main window's size the first time it opens, made smaller on small displays.
const DEFAULT_WINDOW_SIZE: gpui_kit::Size<Pixels> = gpui_kit::Size { width: px(1440.), height: px(900.) };
/// The smallest the main window gets.
const MIN_WINDOW_SIZE: gpui_kit::Size<Pixels> = gpui_kit::Size { width: px(1000.), height: px(640.) };
/// How long the window rests after moving or changing size before its frame is saved.
const FRAME_SAVE_DELAY: Duration = Duration::from_millis(500);
/// The narrowest the center gets before the inspector, then the sidebar, closes to make room.
const COMFORTABLE_CENTER_WIDTH: Pixels = px(520.);
/// The room past `COMFORTABLE_CENTER_WIDTH` that a panel which closed itself waits for before it opens again.
const REOPEN_MARGIN: Pixels = px(16.);

/// Which of the sidebar and the inspector closed themselves because the center got too narrow, and how wide each
/// was when last open. Panels that closed themselves open again once there is room; panels the user closed stay closed.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PanelFit {
    sidebar_closed_for_room: bool,
    inspector_closed_for_room: bool,
    sidebar_width: Pixels,
    inspector_width: Pixels,
    /// The center's width the last time the window was drawn.
    center_width: Pixels,
}

impl Default for PanelFit {
    fn default() -> Self {
        Self {
            sidebar_closed_for_room: false,
            inspector_closed_for_room: false,
            sidebar_width: SIDEBAR_WIDTH,
            inspector_width: INSPECTOR_WIDTH,
            center_width: Pixels::MAX,
        }
    }
}

impl PanelFit {
    /// Closes the inspector, then the sidebar, while the center is narrower than `COMFORTABLE_CENTER_WIDTH`, and opens
    /// a panel that closed itself again once the center keeps that width with it open. Changes one panel at most, as
    /// the center's width changes with it. Returns whether a panel opened or closed.
    fn fit(&mut self, center: Pixels, sidebar: &mut bool, inspector: &mut bool) -> bool {
        self.center_width = center;
        if center < COMFORTABLE_CENTER_WIDTH {
            if *inspector {
                *inspector = false;
                self.inspector_closed_for_room = true;
                return true;
            }
            if *sidebar {
                *sidebar = false;
                self.sidebar_closed_for_room = true;
                return true;
            }
            return false;
        }
        let room = COMFORTABLE_CENTER_WIDTH + REOPEN_MARGIN;
        if self.sidebar_closed_for_room && center - self.sidebar_width >= room {
            self.sidebar_closed_for_room = false;
            *sidebar = true;
            return true;
        }
        if self.inspector_closed_for_room && !self.sidebar_closed_for_room && center - self.inspector_width >= room {
            self.inspector_closed_for_room = false;
            *inspector = true;
            return true;
        }
        false
    }

    /// The user showed or hid the sidebar; it no longer opens or closes by itself until it next closes for room.
    fn toggle_sidebar(&mut self, sidebar: &mut bool) {
        self.sidebar_closed_for_room = false;
        *sidebar = !*sidebar;
    }

    /// The user showed or hid the inspector. Opening it closes the sidebar when the center would get too narrow.
    fn toggle_inspector(&mut self, sidebar: &mut bool, inspector: &mut bool) {
        self.inspector_closed_for_room = false;
        let opening = !*inspector;
        if opening && *sidebar && self.center_width - self.inspector_width < COMFORTABLE_CENTER_WIDTH {
            *sidebar = false;
            self.sidebar_closed_for_room = true;
        }
        *inspector = opening;
    }
}

/// `frame` moved and made smaller where needed so the whole window lies in `visible`, the part of its display that
/// windows use, keeping at least `minimum` when the display has room for it.
fn fit_frame(frame: Bounds<Pixels>, visible: Bounds<Pixels>, minimum: gpui_kit::Size<Pixels>) -> Bounds<Pixels> {
    let width = frame.size.width.max(minimum.width).min(visible.size.width);
    let height = frame.size.height.max(minimum.height).min(visible.size.height);
    let x = frame.origin.x.min(visible.right() - width).max(visible.left());
    let y = frame.origin.y.min(visible.bottom() - height).max(visible.top());
    Bounds::new(point(x, y), size(width, height))
}

/// The window's frame as the settings keep it: its bounds outside full screen, on the display it is on.
fn window_frame(window: &Window, cx: &App) -> Option<WindowFrame> {
    let display = window.display(cx)?.uuid().ok()?.to_string();
    let bounds = window.window_bounds().get_bounds();
    Some(WindowFrame { display, x: bounds.origin.x.as_f32(), y: bounds.origin.y.as_f32(), width: bounds.size.width.as_f32(), height: bounds.size.height.as_f32() })
}

/// Where the main window was when it last closed, fitted to its display. `None` when that display is gone.
fn restored_bounds(cx: &App) -> Option<(DisplayId, Bounds<Pixels>)> {
    let frame = Settings::get(cx).main_window_frame.clone()?;
    let display = cx.displays().into_iter().find(|display| display.uuid().is_ok_and(|uuid| uuid.to_string() == frame.display))?;
    let saved = Bounds::new(point(px(frame.x), px(frame.y)), size(px(frame.width), px(frame.height)));
    Some((display.id(), fit_frame(saved, display.visible_bounds(), MIN_WINDOW_SIZE)))
}

/// A workspace tile's letters: the first letters of the first two words of the name, or its first two letters.
fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split(|character: char| !character.is_alphanumeric()).filter(|word| !word.is_empty()).collect();
    let letters: String = match words.as_slice() {
        [first, second, ..] => first.chars().take(1).chain(second.chars().take(1)).collect(),
        [only] => only.chars().take(2).collect(),
        [] => name.chars().filter(|character| !character.is_whitespace()).take(2).collect(),
    };
    letters.to_uppercase()
}

/// The main window, once it is open.
struct MainWindowRef {
    window: AnyWindowHandle,
    view: WeakEntity<MainWindow>,
}

impl Global for MainWindowRef {}

/// The main window: the toolbar, the workspace rail, the sidebar, the center and the inspector.
pub struct MainWindow {
    workspaces: Vec<Entity<Workspace>>,
    views: HashMap<u64, Entity<WorkspaceView>>,
    selected: Option<u64>,
    /// The workspace shown on the right when two workspaces are side by side.
    right: Option<u64>,
    right_active: bool,
    pub sidebar_visible: bool,
    pub inspector_visible: bool,
    /// The widths of the sidebar and the center, which the divider between them changes.
    columns: Entity<ResizableState>,
    /// The widths of two workspaces side by side.
    panes: Entity<ResizableState>,
    panel_fit: PanelFit,
    focus: FocusHandle,
    /// Whether `_ticker` is redrawing the window while something runs.
    ticking: bool,
    _ticker: Option<Task<()>>,
    /// The window's latest frame, which `_save_frame` saves to the settings once the window rests.
    frame: Option<WindowFrame>,
    _save_frame: Option<Task<()>>,
    /// The window title and whether the close button shows uncommitted edits, as last set.
    shown_title: Option<(SharedString, bool)>,
    /// The menu bar's state as last set.
    shown_menu: Option<MenuState>,
    _subscriptions: Vec<Subscription>,
}

/// The main window's view, opening the window first when it is not open.
fn main_window(cx: &mut App) -> Option<(AnyWindowHandle, Entity<MainWindow>)> {
    if let Some(existing) = cx.try_global::<MainWindowRef>()
        && let Some(view) = existing.view.upgrade()
    {
        return Some((existing.window, view));
    }
    let options = MainWindow::window_options(cx);
    let (window, view) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| MainWindow::new(window, cx))).ok()?;
    crate::trace::mark("main window opened");
    cx.set_global(MainWindowRef { window, view: view.downgrade() });
    crate::trace::mark_next_frame(window, "main window drawn", cx);
    Some((window, view))
}

/// Adds a workspace for an open session to the main window and shows it.
pub fn add_workspace(session: Arc<DatabaseSession>, password: Option<String>, ssh_password: Option<String>, cx: &mut App) {
    let Some((window, view)) = main_window(cx) else {
        crate::runtime::handle().spawn(async move { session.close().await });
        return;
    };
    let _ = window.update(cx, move |_, window_ref, cx| {
        view.update(cx, |main, cx| {
            let workspace = cx.new(|cx| Workspace::new(session, password, ssh_password, window, cx));
            workspace.update(cx, |workspace, cx| workspace.start(cx));
            let workspace_view = cx.new(|cx| WorkspaceView::new(workspace.clone(), window_ref, cx));
            crate::trace::mark("workspace view built");
            main.add(workspace, workspace_view, cx);
        });
        window_ref.activate_window();
    });
}

/// Brings the workspace of a profile forward when one is open. Returns whether there was one.
pub fn activate_workspace_of(profile_id: Uuid, cx: &mut App) -> bool {
    let Some(existing) = cx.try_global::<MainWindowRef>() else {
        return false;
    };
    let window = existing.window;
    let Some(view) = existing.view.upgrade() else {
        return false;
    };
    let found = view.update(cx, |main, cx| {
        let id = main.workspaces.iter().find(|workspace| workspace.read(cx).profile().id == profile_id).map(|workspace| workspace.read(cx).id());
        if let Some(id) = id {
            main.select(id, cx);
        }
        id.is_some()
    });
    if found {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
    found
}

/// The main window's handle and the view of the workspace on screen, as snapshot mode drives them.
#[cfg(feature = "snapshot")]
pub fn active_view_for_snapshot(cx: &App) -> Option<(AnyWindowHandle, Entity<WorkspaceView>)> {
    let existing = cx.try_global::<MainWindowRef>()?;
    let view = existing.view.upgrade()?;
    let active = view.read(cx).active_view()?;
    Some((existing.window, active))
}

/// The profile of the workspace on screen in the main window.
pub fn active_profile_id(cx: &App) -> Option<Uuid> {
    let view = cx.try_global::<MainWindowRef>()?.view.upgrade()?;
    let workspace = view.read(cx).active_workspace(cx)?;
    Some(workspace.read(cx).profile().id)
}

/// Profiles with an open workspace, for the connection list.
pub fn open_profile_ids(cx: &App) -> Vec<Uuid> {
    let Some(view) = cx.try_global::<MainWindowRef>().and_then(|existing| existing.view.upgrade()) else {
        return Vec::new();
    };
    view.read(cx).workspaces.iter().map(|workspace| workspace.read(cx).profile().id).collect()
}

/// Whether the workspace is on screen in the main window while that window is in front.
pub fn is_workspace_on_screen(workspace_id: u64, cx: &App) -> bool {
    let Some(existing) = cx.try_global::<MainWindowRef>() else {
        return false;
    };
    if cx.active_window() != Some(existing.window) {
        return false;
    }
    existing.view.upgrade().is_some_and(|view| view.read(cx).shows(workspace_id))
}

/// When the oldest running query or transfer of any workspace started.
pub fn running_since(cx: &App) -> Option<Instant> {
    let view = cx.try_global::<MainWindowRef>()?.view.upgrade()?;
    let main = view.read(cx);
    let transfers = main.workspaces.iter().filter_map(|workspace| workspace.read(cx).running_since(cx));
    let queries = main.views.values().filter_map(|view| view.read(cx).query_tabs().read(cx).running_since(cx));
    transfers.chain(queries).min()
}

/// Uncommitted edits in every open workspace: table pages and query results.
pub fn pending_change_count(cx: &App) -> usize {
    let Some(view) = cx.try_global::<MainWindowRef>().and_then(|existing| existing.view.upgrade()) else {
        return 0;
    };
    view.read(cx).pending_changes(cx)
}

/// Checks every workspace's connection after the computer woke from sleep, and tries lost ones again.
pub fn did_wake(cx: &mut App) {
    let Some(view) = cx.try_global::<MainWindowRef>().and_then(|existing| existing.view.upgrade()) else {
        return;
    };
    let workspaces = view.read(cx).workspaces.clone();
    for workspace in workspaces {
        workspace.update(cx, |workspace, cx| workspace.did_wake(cx));
    }
}

/// The main window, for questions asked when nothing else is in front.
pub fn main_window_handle(cx: &App) -> Option<AnyWindowHandle> {
    let existing = cx.try_global::<MainWindowRef>()?;
    existing.view.upgrade().map(|_| existing.window)
}

/// Saves the main window's frame and query tabs and closes every session and tunnel, for quitting.
pub fn close_everything(cx: &mut App) -> Vec<Task<()>> {
    let Some(view) = cx.try_global::<MainWindowRef>().and_then(|existing| existing.view.upgrade()) else {
        return Vec::new();
    };
    view.update(cx, |main, cx| main.save_frame(cx));
    let (workspaces, views): (Vec<Entity<Workspace>>, Vec<Entity<WorkspaceView>>) = {
        let main = view.read(cx);
        (main.workspaces.clone(), main.views.values().cloned().collect())
    };
    close_sessions(workspaces, views, cx)
}

/// Saves the query tabs of `views` and closes the sessions and tunnels of `workspaces`.
fn close_sessions(workspaces: Vec<Entity<Workspace>>, views: Vec<Entity<WorkspaceView>>, cx: &mut App) -> Vec<Task<()>> {
    let mut closing = Vec::new();
    for view in views {
        let tabs = view.read(cx).query_tabs().clone();
        closing.push(tabs.update(cx, |tabs, cx| tabs.close(cx)));
    }
    for workspace in workspaces {
        closing.push(workspace.update(cx, |workspace, cx| workspace.close(cx)));
    }
    closing
}

impl MainWindow {
    /// Whether the workspace is shown in the window.
    pub fn shows(&self, workspace_id: u64) -> bool {
        self.selected == Some(workspace_id) || self.right == Some(workspace_id)
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window
            .observe_window_appearance(|window, cx| crate::theme::apply_appearance(Some(window), cx))
            .detach();
        let main = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| main.update(cx, |main, cx| main.should_close(window, cx)).unwrap_or(true));
        let subscriptions = vec![
            cx.observe_window_bounds(window, |this, window, cx| this.remember_frame(window, cx)),
            cx.on_focus_lost(window, |_, window, cx| {
                let lost = window.focused(cx);
                cx.defer_in(window, move |this, window, cx| {
                    if window.focused(cx) == lost {
                        this.focus.focus(window, cx);
                    }
                });
            }),
            crate::theme::follow_window_background(window, cx),
        ];
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            workspaces: Vec::new(),
            views: HashMap::new(),
            selected: None,
            right: None,
            right_active: false,
            sidebar_visible: true,
            inspector_visible: false,
            columns: cx.new(|_| ResizableState::default()),
            panes: cx.new(|_| ResizableState::default()),
            panel_fit: PanelFit::default(),
            focus,
            ticking: false,
            _ticker: None,
            frame: None,
            _save_frame: None,
            shown_title: None,
            shown_menu: None,
            _subscriptions: subscriptions,
        }
    }

    /// Opens the window where it was when it last closed, or in the middle of the main display.
    pub fn window_options(cx: &App) -> WindowOptions {
        let (display_id, bounds) = match restored_bounds(cx) {
            Some((display, bounds)) => (Some(display), bounds),
            None => (None, Bounds::centered(None, DEFAULT_WINDOW_SIZE, cx)),
        };
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            window_min_size: Some(MIN_WINDOW_SIZE),
            titlebar: Some(TitlebarOptions { traffic_light_position: Some(point(px(14.), px(18.))), ..TitleBar::title_bar_options() }),
            window_background: crate::theme::window_background(cx),
            ..TitleBar::window_options()
        }
    }

    /// Notes the window's new frame and saves it once the window has rested for `FRAME_SAVE_DELAY`.
    fn remember_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(frame) = window_frame(window, cx) else {
            return;
        };
        if self.frame.as_ref() == Some(&frame) {
            return;
        }
        self.frame = Some(frame);
        self._save_frame = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FRAME_SAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(frame) = this.frame.clone() {
                    Settings::update(cx, |settings| settings.main_window_frame = Some(frame));
                }
            });
        }));
    }

    /// Saves the window's latest frame now.
    fn save_frame(&mut self, cx: &mut Context<Self>) {
        self._save_frame = None;
        if let Some(frame) = self.frame.clone() {
            Settings::update(cx, |settings| settings.main_window_frame = Some(frame));
        }
    }

    /// Uncommitted edits in every workspace of the window: table pages and query results.
    fn pending_changes(&self, cx: &App) -> usize {
        self.workspaces.iter().map(|workspace| self.workspace_pending_count(workspace, cx)).sum()
    }

    /// Whether the window may close, as the close button and Close Window ask. With uncommitted edits it asks first,
    /// says no, and closes the window itself when the user chooses to discard them. Before saying yes, it closes
    /// every workspace and shows the connection list.
    fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let pending = self.pending_changes(cx);
        if pending == 0 {
            self.close_all(cx);
            return true;
        }
        let handle = window.window_handle();
        let answer = crate::coordinator::prompt(
            handle,
            PromptLevel::Warning,
            trf("Discard uncommitted changes (%lld)?", &[&pending]),
            Some(tr("Every workspace in the window will close and the changes will be lost.").to_string()),
            vec![PromptButton::Ok(tr("Discard and Close")), PromptButton::Cancel(tr("Cancel"))],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Some(0) {
                return;
            }
            if this.update(cx, |this, cx| this.close_all(cx)).is_ok() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
        false
    }

    /// Saves the frame, closes every workspace without asking, and shows the connection list, as the window closes.
    /// The list opens after the current update, because opening a window while macOS asks whether this one may close
    /// re-enters the app and aborts.
    fn close_all(&mut self, cx: &mut Context<Self>) {
        self.save_frame(cx);
        let workspaces = std::mem::take(&mut self.workspaces);
        let views: Vec<Entity<WorkspaceView>> = self.views.drain().map(|(_, view)| view).collect();
        for task in close_sessions(workspaces, views, cx) {
            task.detach();
        }
        self.selected = None;
        self.right = None;
        self.right_active = false;
        self.shown_menu = Some(MenuState::default());
        cx.defer(|cx| crate::commands::set_menu_state(MenuState::default(), cx));
        cx.defer(|cx| crate::connections::show_list(cx));
        cx.notify();
    }

    fn add(&mut self, workspace: Entity<Workspace>, view: Entity<WorkspaceView>, cx: &mut Context<Self>) {
        let id = workspace.read(cx).id();
        self._subscriptions.push(cx.observe(&workspace, |_, _, cx| cx.notify()));
        let tabs = view.read(cx).query_tabs().clone();
        self._subscriptions.push(cx.observe(&tabs, |_, _, cx| cx.notify()));
        self.workspaces.push(workspace);
        self.views.insert(id, view);
        self.sync_panels(cx);
        self.select(id, cx);
    }

    /// Shows or hides the inspector of every workspace as the window's toggle says; with two workspaces side by
    /// side, only the active pane has one. The window draws the active workspace's sidebar itself.
    fn sync_panels(&mut self, cx: &mut Context<Self>) {
        let inspector = self.inspector_visible;
        let split = self.right.is_some();
        let active = self.active_id();
        for (id, view) in &self.views {
            let is_active = Some(*id) == active;
            view.update(cx, |view, cx| {
                view.inspector_visible = inspector && (!split || is_active);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.panel_fit.toggle_sidebar(&mut self.sidebar_visible);
        self.sync_panels(cx);
    }

    fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.panel_fit.toggle_inspector(&mut self.sidebar_visible, &mut self.inspector_visible);
        self.sync_panels(cx);
    }

    /// Closes the inspector, then the sidebar, while the center is too narrow, and opens them again once there is room,
    /// from the widths the window was last laid out with.
    fn fit_panels(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else {
            return;
        };
        if self.sidebar_visible
            && let Some(width) = self.columns.read(cx).sizes().first().copied().filter(|width| *width >= SIDEBAR_WIDTH_RANGE.start)
        {
            self.panel_fit.sidebar_width = width;
        }
        if self.inspector_visible
            && let Some(width) = view.read(cx).inspector_width(cx)
        {
            self.panel_fit.inspector_width = width;
        }
        let mut center = window.viewport_size().width - RAIL_WIDTH;
        if self.sidebar_visible {
            center -= self.panel_fit.sidebar_width;
        }
        if self.inspector_visible {
            center -= self.panel_fit.inspector_width;
        }
        if self.panel_fit.fit(center, &mut self.sidebar_visible, &mut self.inspector_visible) {
            self.sync_panels(cx);
        }
    }

    /// Puts the workspace on screen in the window title, marks the close button while edits are uncommitted, and
    /// brings the menu bar's checks and titles up to date.
    fn show_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_workspace(cx);
        let title: SharedString = active.as_ref().map_or_else(|| SharedString::from("Juiz"), |workspace| workspace.read(cx).profile().name.clone().into());
        let edited = self.pending_changes(cx) > 0;
        if self.shown_title.as_ref() != Some(&(title.clone(), edited)) {
            window.set_window_title(&title);
            window.set_window_edited(edited);
            self.shown_title = Some((title, edited));
        }
        let menu = match &active {
            Some(workspace) => {
                let active_id = workspace.read(cx).id();
                MenuState {
                    shows_sql: Some(workspace.read(cx).center == CenterView::Sql),
                    sidebar_visible: self.sidebar_visible,
                    inspector_visible: self.inspector_visible,
                    workspaces: self.workspaces.iter().map(|workspace| workspace.read(cx).profile().name.clone()).collect(),
                    active_workspace: self.workspaces.iter().position(|workspace| workspace.read(cx).id() == active_id),
                }
            }
            None => MenuState::default(),
        };
        if self.shown_menu.as_ref() != Some(&menu) {
            self.shown_menu = Some(menu.clone());
            cx.defer(move |cx| crate::commands::set_menu_state(menu, cx));
        }
    }

    /// When the oldest query or transfer of a workspace started.
    fn workspace_running_since(&self, workspace: &Entity<Workspace>, cx: &App) -> Option<Instant> {
        let model = workspace.read(cx);
        let queries = self.views.get(&model.id()).and_then(|view| view.read(cx).query_tabs().read(cx).running_since(cx));
        model.running_since(cx).into_iter().chain(queries).min()
    }

    /// Uncommitted edits of a workspace: its table page and its query results.
    fn workspace_pending_count(&self, workspace: &Entity<Workspace>, cx: &App) -> usize {
        let model = workspace.read(cx);
        let results = self.views.get(&model.id()).map_or(0, |view| view.read(cx).query_tabs().read(cx).pending_result_changes(cx));
        model.pending_count() + results
    }

    /// Redraws the window every tick while something runs, so the running time in the connection button moves.
    fn keep_ticking_while_running(&mut self, cx: &mut Context<Self>) {
        if self.ticking || !self.workspaces.iter().any(|workspace| self.workspace_running_since(workspace, cx).is_some()) {
            return;
        }
        self.ticking = true;
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(RUNNING_TICK).await;
                let running = this
                    .update(cx, |this, cx| {
                        let running = this.workspaces.iter().any(|workspace| this.workspace_running_since(workspace, cx).is_some());
                        this.ticking = running;
                        cx.notify();
                        running
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        }));
    }

    fn active_id(&self) -> Option<u64> {
        if self.right_active && self.right.is_some() { self.right } else { self.selected }
    }

    /// Shows a workspace: focuses its pane when it is already on screen, otherwise puts it in the active pane.
    fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.right == Some(id) {
            self.right_active = true;
        } else if self.selected == Some(id) {
            self.right_active = false;
        } else if self.right.is_some() && self.right_active {
            self.right = Some(id);
        } else {
            self.selected = Some(id);
            self.right_active = false;
        }
        self.sync_panels(cx);
    }

    /// Shows a workspace on the right of the one on screen.
    fn open_on_right(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.selected == Some(id) || !self.views.contains_key(&id) {
            return;
        }
        if let Some(view) = self.selected.and_then(|selected| self.views.get(&selected)).cloned() {
            view.update(cx, |view, cx| view.close_split(cx));
        }
        self.right = Some(id);
        self.right_active = true;
        self.panes = cx.new(|_| ResizableState::default());
        self.sync_panels(cx);
    }

    fn close_split(&mut self, cx: &mut Context<Self>) {
        if self.right.take().is_some() {
            if self.right_active {
                self.selected = self.selected.or(self.right);
            }
            self.right_active = false;
            self.sync_panels(cx);
            return;
        }
        if let Some(view) = self.active_view() {
            view.update(cx, |view, cx| view.close_split(cx));
        }
    }

    fn active_view(&self) -> Option<Entity<WorkspaceView>> {
        self.active_id().and_then(|id| self.views.get(&id)).cloned()
    }

    /// The workspace on screen, or the one in the active pane when two are side by side.
    pub fn active_workspace(&self, cx: &App) -> Option<Entity<Workspace>> {
        let active = self.active_id()?;
        self.workspaces.iter().find(|workspace| workspace.read(cx).id() == active).cloned()
    }

    fn close_workspace(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(index) = self.workspaces.iter().position(|workspace| workspace.read(cx).id() == id) else {
            return;
        };
        let workspace = self.workspaces[index].clone();
        let tabs = self.views.get(&id).map(|view| view.read(cx).query_tabs().clone());
        let result_changes = tabs.as_ref().map_or(0, |tabs| tabs.read(cx).pending_result_changes(cx));
        let window = workspace.read(cx).window();
        let settle = workspace.update(cx, |workspace, cx| workspace.settle_pending_changes(cx));
        let ask_results = (result_changes > 0).then(|| {
            crate::coordinator::prompt(
                window,
                PromptLevel::Warning,
                trf("Discard uncommitted changes (%lld)?", &[&result_changes]),
                Some(tr("The workspace will close and the changes will be lost.").to_string()),
                vec![PromptButton::Ok(tr("Discard Changes")), PromptButton::Cancel(tr("Cancel"))],
                cx,
            )
        });
        cx.spawn(async move |this, cx| {
            if !settle.await {
                return;
            }
            if let Some(ask) = ask_results
                && ask.await != Some(0)
            {
                return;
            }
            let closing_tabs = tabs.map(|tabs| tabs.update(cx, |tabs, cx| tabs.close(cx)));
            if let Some(closing) = closing_tabs {
                closing.await;
            }
            let emptied = this.update(cx, |this, cx| {
                workspace.update(cx, |workspace, cx| workspace.close(cx)).detach();
                this.workspaces.retain(|candidate| candidate.entity_id() != workspace.entity_id());
                this.views.remove(&id);
                if this.right == Some(id) {
                    this.right = None;
                    this.right_active = false;
                }
                if this.selected == Some(id) {
                    match this.right.take() {
                        Some(right) => this.selected = Some(right),
                        None => {
                            let next = index.min(this.workspaces.len().saturating_sub(1));
                            this.selected = this.workspaces.get(next).map(|workspace| workspace.read(cx).id());
                        }
                    }
                    this.right_active = false;
                }
                this.sync_panels(cx);
                cx.notify();
                this.workspaces.is_empty()
            });
            if matches!(emptied, Ok(true)) && this.update(cx, |this, cx| this.close_all(cx)).is_ok() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        })
        .detach();
    }

    /// Switches the active pane to the table or the SQL editor, as the toolbar's Table and SQL do.
    fn set_center(&mut self, center: CenterView, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.update(cx, |view, cx| view.set_mode(center, window, cx));
        }
    }

    /// The toolbar across the top of the window, one band with no lines across it: Table / SQL after the window
    /// buttons, the connection button in the middle of the window, and the split and inspector buttons at the end.
    /// Its items stay where they are whether the sidebar is shown or not. Dragging any empty part moves the window.
    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let ground = ground_palette(cx).window;
        let active = self.active_workspace(cx);
        let center = active.as_ref().map(|workspace| workspace.read(cx).center).unwrap_or(CenterView::Table);
        let main = cx.entity().downgrade();
        let center_switch = segmented(
            "center-view",
            vec![
                Segment::new(tr("Table")).icon(Icon::new(IconName::Frame).path(icon("table-2"))).tooltip(tr("Table (⇧⌘T)")),
                Segment::new("SQL").icon(Icon::new(IconName::Frame).path(icon("code"))).tooltip(tr("SQL editor (⌘E)")),
            ],
            if center == CenterView::Sql { 1 } else { 0 },
            SegmentStyle::LARGE,
            active.is_none(),
            move |index, window, cx| {
                let _ = main.update(cx, |main, cx| main.set_center(if index == 1 { CenterView::Sql } else { CenterView::Table }, window, cx));
            },
            cx,
        );
        let connection = active.as_ref().map(|workspace| crate::connection_pill::connection_pill(workspace, self.workspace_running_since(workspace, cx), cx));
        TitleBar::new()
            .h(TOP_BAR_HEIGHT)
            .pr(px(12.))
            .bg(ground)
            .border_b_0()
            .child(div().flex().flex_1().items_center().child(center_switch))
            .child(div().flex().flex_shrink_1().justify_center().w(px(580.)).min_w(px(300.)).px(px(12.)).children(connection))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_end()
                    .gap(px(6.))
                    .child(self.split_button(active.is_some(), cx))
                    .child(
                        icon_button("inspector", IconName::PanelRight, self.inspector_visible, cx)
                            .tooltip(|window, cx| tooltip::Tooltip::new(tr("Show or hide the inspector (⌥⌘I)")).build(window, cx))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector(cx))),
                    ),
            )
    }

    /// The toolbar button whose menu puts a table, the SQL editor, a query tab or another workspace beside the
    /// one on screen.
    fn split_button(&self, enabled: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let look = |button: Trigger| {
            button
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .h(px(28.))
                .px(px(6.))
                .rounded(px(5.))
                .text_color(colors.secondary)
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .child(Icon::new(IconName::Frame).path(icon("columns-2")).size(px(16.)))
                .child(Icon::new(IconName::ChevronDown).size(px(10.)))
        };
        if !enabled {
            return look(Trigger::new("split-menu")).opacity(0.45).into_any_element();
        }
        let main = cx.entity().downgrade();
        look(Trigger::new("split-menu").open_background(colors.hover))
            .hover(|button| button.bg(colors.hover).text_color(colors.label))
            .tooltip(|window, cx| tooltip::Tooltip::new(tr("Show a table, the SQL editor or another workspace side by side")).build(window, cx))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| match main.upgrade() {
                Some(this) => this.read(cx).split_menu(menu, main.clone(), cx),
                None => menu,
            })
            .into_any_element()
    }

    /// The items of the split button's menu for the workspace on screen.
    fn split_menu(&self, mut menu: PopupMenu, main: WeakEntity<Self>, cx: &App) -> PopupMenu {
        let Some(workspace) = self.active_workspace(cx) else {
            return menu;
        };
        let active = workspace.read(cx).id();
        let shows_sql = workspace.read(cx).center == CenterView::Sql;
        let item = |label: SharedString, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let main = main.clone();
            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                let _ = main.update(cx, |this, cx| run(this, window, cx));
            })
        };
        menu = menu.item(item(if shows_sql { tr("Show the Table on the Right") } else { tr("Show the SQL Editor on the Right") }, Self::split_with_other_view));
        if shows_sql {
            menu = menu.item(item(tr("Show This Query Tab on the Right"), Self::split_with_same_query_tab));
        }
        menu = menu.item(item(tr("Show Another Query Tab on the Right"), Self::split_with_another_query_tab));
        let others: Vec<(u64, String)> = self.workspaces.iter().map(|workspace| workspace.read(cx)).filter(|model| model.id() != active).map(|model| (model.id(), model.profile().name.clone())).collect();
        if !others.is_empty() {
            menu = menu.separator();
            for (id, name) in others {
                let main = main.clone();
                menu = menu.item(PopupMenuItem::new(trf("Show %@ on the Right", &[&name])).on_click(move |_, _, cx| {
                    let _ = main.update(cx, |this, cx| this.open_on_right(id, cx));
                }));
            }
        }
        let split = self.right.is_some() || self.active_view().is_some_and(|view| view.read(cx).is_split());
        if split {
            let main = main.clone();
            menu = menu.separator().item(PopupMenuItem::new(tr("Close Split")).on_click(move |_, _, cx| {
                let _ = main.update(cx, |this, cx| this.close_split(cx));
            }));
        }
        menu
    }

    /// Shows the view the workspace on screen does not show beside it: the SQL editor next to the table, or the
    /// table next to the SQL editor.
    fn split_with_other_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.right.is_some() {
            self.close_split(cx);
        }
        if let Some(view) = self.active_view() {
            view.update(cx, |view, cx| view.open_split_with_other_view(window, cx));
        }
    }

    /// Shows the selected query tab on the right as well.
    fn split_with_same_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.right.is_some() {
            self.close_split(cx);
        }
        if let Some(view) = self.active_view() {
            view.update(cx, |view, cx| {
                let tab = view.query_tabs().read(cx).selected_id();
                view.open_query_tab_on_right(tab, window, cx);
            });
        }
    }

    /// Shows another query tab on the right, opening a new one when there is only one.
    fn split_with_another_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.right.is_some() {
            self.close_split(cx);
        }
        if let Some(view) = self.active_view() {
            view.update(cx, |view, cx| view.open_another_query_tab(window, cx));
        }
    }

    /// The details card shown when the pointer rests on a workspace tile.
    fn workspace_card(&self, workspace: &Entity<Workspace>, position: usize, cx: &App) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let model = workspace.read(cx);
        let profile = model.profile().clone();
        let details: Vec<String> = [model.database_name(), route(&profile)].into_iter().filter(|part| !part.is_empty()).collect();
        let details: SharedString = details.join(" · ").into();
        let pending = self.workspace_pending_count(workspace, cx);
        let pending = (pending > 0).then(|| match model.opened_object().filter(|_| model.pending_count() > 0) {
            Some(object) => trf("Uncommitted changes: %lld (%@)", &[&pending, &object.name]),
            None => trf("Uncommitted changes: %lld", &[&pending]),
        });
        let running = self.workspace_running_since(workspace, cx).is_some();
        let lost = *model.connection_state() != ConnectionState::Connected;
        let hint = if position < 9 { trf("Click to switch · ⌘%lld", &[&(position + 1)]) } else { tr("Click to switch") };
        let card = Rc::new(move |cx: &App| {
            let colors = palette(cx);
            let dot = |color: Hsla| div().size(px(8.)).flex_none().rounded_full().bg(color);
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .text_size(px(12.))
                .line_height(px(16.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .when_some(profile.tag.clone(), |row, tag| row.child(crate::connections::appearance::tag_label(&tag, profile.is_production, cx)))
                        .child(div().font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis().child(profile.name.clone())),
                )
                .child(div().text_color(colors.secondary).child(details.clone()))
                .when(lost, |card| card.child(div().flex().items_center().gap(px(6.)).text_color(colors.error_text).child(dot(colors.error_text)).child(tr("Connection lost"))))
                .when_some(pending.clone(), |card, pending| {
                    card.child(div().flex().items_center().gap(px(6.)).text_color(colors.pending_text).child(dot(colors.pending_dot)).child(pending))
                })
                .when(running, |card| card.child(div().flex().items_center().gap(px(6.)).child(dot(colors.accent)).child(tr("Running a query"))))
                .child(div().text_color(colors.secondary).child(hint.clone()))
        });
        move |window, cx| {
            let card = card.clone();
            tooltip::Tooltip::element(move |_, cx| card(cx)).w(px(250.)).px(px(12.)).py(px(10.)).build(window, cx)
        }
    }

    fn workspace_tile(&self, index: usize, workspace: &Entity<Workspace>, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let active = self.active_id();
        let model = workspace.read(cx);
        let id = model.id();
        let profile = model.profile();
        let is_active = active == Some(id);
        let in_other_pane = !is_active && self.shows(id) && self.right.is_some();
        let (ground, letters) = match (&profile.tag, profile.is_production) {
            (tag, true) => (tag_tone(tag.as_ref().map_or(TagColor::Red, |tag| tag.color), cx).dot, gpui_kit::white()),
            (Some(tag), false) => {
                let tone = tag_tone(tag.color, cx);
                (tone.background, tone.text)
            }
            (None, false) => {
                let tone = tag_tone(TagColor::Gray, cx);
                (tone.background, tone.text)
            }
        };
        let badge = if *model.connection_state() != ConnectionState::Connected {
            Some(colors.error_text)
        } else if self.workspace_pending_count(workspace, cx) > 0 {
            Some(colors.pending_dot)
        } else if self.workspace_running_since(workspace, cx).is_some() {
            Some(colors.accent)
        } else {
            None
        };
        let letters_text = initials(&profile.name);
        let card = self.workspace_card(workspace, index, cx);
        let main = cx.entity().downgrade();
        let can_open_right = self.selected != Some(id);
        div()
            .id(("workspace", id))
            .relative()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .w(RAIL_WIDTH)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx)))
            .tooltip(card)
            .context_menu(move |menu, _, _| {
                let opening = main.clone();
                let closing = main.clone();
                let beside = if is_active {
                    PopupMenuItem::new(tr("Show the Other View on the Right")).on_click(move |_, window, cx| {
                        let _ = opening.update(cx, |main, cx| main.split_with_other_view(window, cx));
                    })
                } else {
                    PopupMenuItem::new(tr("Open on the Right")).disabled(!can_open_right).on_click(move |_, _, cx| {
                        let _ = opening.update(cx, |main, cx| main.open_on_right(id, cx));
                    })
                };
                menu.item(beside)
                .separator()
                .item(PopupMenuItem::new(tr("Close Workspace")).on_click(move |_, _, cx| {
                    let _ = closing.update(cx, |main, cx| main.close_workspace(id, cx));
                }))
            })
            .when(is_active || in_other_pane, |tile| {
                tile.child(div().absolute().left_0().top(px(8.)).w(px(3.)).h(px(20.)).rounded_r(px(2.)).bg(if is_active { colors.label } else { colors.tertiary }))
            })
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(36.))
                    .rounded(px(4.))
                    .bg(ground)
                    .text_color(letters)
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .child(letters_text)
                    .when_some(badge, |tile, color| {
                        tile.child(div().absolute().right(px(-3.)).bottom(px(-3.)).size(px(10.)).rounded_full().border_2().border_color(colors.rail).bg(color))
                    }),
            )
            .into_any_element()
    }

    /// The column of workspaces on the left, under the window buttons.
    fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let tiles: Vec<AnyElement> = self.workspaces.clone().iter().enumerate().map(|(index, workspace)| self.workspace_tile(index, workspace, cx)).collect();
        let add = div()
            .id("add-workspace")
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .w(RAIL_WIDTH)
            .cursor_pointer()
            .tooltip(|window, cx| tooltip::Tooltip::new(tr("Add a workspace (opens the connection list)")).build(window, cx))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowConnections), cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(36.))
                    .rounded(px(4.))
                    .border_1()
                    .border_dashed()
                    .border_color(colors.tertiary)
                    .text_color(colors.secondary)
                    .hover(|tile| tile.bg(colors.hover))
                    .child(Icon::new(IconName::Plus).size(px(14.))),
            )
            .child(div().text_size(px(12.)).line_height(px(14.)).text_color(colors.secondary).child(tr("Add")));
        let toggle = div()
            .id("toggle-sidebar")
            .flex()
            .items_center()
            .justify_center()
            .w(px(30.))
            .h(px(26.))
            .rounded(px(4.))
            .text_color(colors.secondary)
            .cursor_pointer()
            .hover(|button| button.bg(colors.hover))
            .tooltip(|window, cx| tooltip::Tooltip::new(tr("Show or hide the sidebar (⌃⌘S)")).build(window, cx))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx)))
            .child(Icon::new(IconName::PanelLeft).size(px(14.)));
        div()
            .flex()
            .flex_col()
            .items_center()
            .w(RAIL_WIDTH)
            .h_full()
            .flex_none()
            .bg(ground_palette(cx).rail)
            .border_t_1()
            .border_r_1()
            .border_color(colors.separator)
            .child(div().flex().flex_col().items_center().gap(px(12.)).pt(px(8.)).child(toggle).children(tiles).child(add))
            .child(div().flex_1())
            .child(div().pb(px(10.)).text_size(px(12.)).line_height(px(15.)).text_color(colors.secondary).child(tr("⌘1–9")))
    }

    /// A workspace's view under the toolbar's edge: the red band when its connection is production, a hairline
    /// otherwise. With two workspaces side by side, a header naming the workspace sits between the edge and the view.
    fn pane_with_band(&self, view: Entity<WorkspaceView>, header: Option<AnyElement>, cx: &App) -> Div {
        let colors = palette(cx);
        let production = view.read(cx).workspace().read(cx).profile().is_production;
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(if production { div().h(PRODUCTION_BAND_HEIGHT).flex_none().bg(colors.production_band) } else { div().h(px(1.)).flex_none().bg(colors.separator) })
            .children(header)
            .child(div().flex().flex_1().min_h_0().child(view))
    }

    /// The header over one of two workspaces side by side.
    fn workspace_pane_header(&self, view: &Entity<WorkspaceView>, is_right: bool, cx: &mut Context<Self>) -> AnyElement {
        let view = view.read(cx);
        let workspace = view.workspace().read(cx);
        let shows_sql = workspace.center == CenterView::Sql;
        let tab_title = shows_sql.then(|| view.query_tabs().read(cx).selected_tab(cx).map(|tab| tab.read(cx).title().to_string())).flatten();
        let main = cx.entity().downgrade();
        let closing = main.clone();
        crate::workspace_view::pane_header_bar(
            SharedString::from(if is_right { "workspace-right" } else { "workspace-left" }),
            workspace.profile(),
            shows_sql,
            tab_title,
            self.right_active == is_right,
            move |_, cx| {
                let _ = main.update(cx, |this, cx| {
                    if this.right_active != is_right {
                        this.right_active = is_right;
                        this.sync_panels(cx);
                    }
                });
            },
            move |_, cx| {
                let _ = closing.update(cx, |this, cx| this.close_pane(is_right, cx));
            },
            cx,
        )
    }

    /// Closes one of two workspaces side by side and leaves the other on its own. Both stay open.
    fn close_pane(&mut self, is_right: bool, cx: &mut Context<Self>) {
        let Some(right) = self.right.take() else {
            return;
        };
        if !is_right {
            self.selected = Some(right);
        }
        self.right_active = false;
        self.sync_panels(cx);
    }

    fn center(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let left = self.selected.and_then(|id| self.views.get(&id).cloned());
        let right = self.right.and_then(|id| self.views.get(&id).cloned());
        if let (Some(left), Some(right)) = (left.clone(), right) {
            let pane = |this: &Self, view: Entity<WorkspaceView>, is_right: bool, cx: &mut Context<Self>| {
                let header = this.workspace_pane_header(&view, is_right, cx);
                this.pane_with_band(view, Some(header), cx).capture_any_mouse_down(cx.listener(move |this, _, _, cx| {
                    if this.right_active != is_right {
                        this.right_active = is_right;
                        this.sync_panels(cx);
                    }
                }))
            };
            return h_resizable("workspace-panes")
                .with_state(&self.panes)
                .child(resizable_panel().size_range(PANE_MIN_WIDTH..Pixels::MAX).child(pane(self, left, false, cx)))
                .child(resizable_panel().size_range(PANE_MIN_WIDTH..Pixels::MAX).child(pane(self, right, true, cx)))
                .into_any_element();
        }
        match left {
            Some(view) => self.pane_with_band(view, None, cx).into_any_element(),
            None => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(ground_palette(cx).content)
                .border_t_1()
                .border_color(colors.separator)
                .items_center()
                .justify_center()
                .gap_2()
                .child(div().text_size(px(15.)).text_color(colors.label).child(tr("No Connections")))
                .child(div().text_size(px(13.)).text_color(colors.secondary).child(tr("Create a connection to get started.")))
                .into_any_element(),
        }
    }
}

impl Focusable for MainWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        self.keep_ticking_while_running(cx);
        self.fit_panels(window, cx);
        self.show_state(window, cx);
        let active = self.active_view();
        let sidebar = active.clone().filter(|_| self.sidebar_visible).map(|view| view.read(cx).sidebar().clone());
        let is_split = self.right.is_some() || active.as_ref().is_some_and(|view| view.read(cx).is_split());
        let (holds_rows, is_table_page) = self.active_workspace(cx).map_or((false, false), |workspace| {
            let model = workspace.read(cx);
            let holds_rows = model.opened_object().is_some_and(|object| object.holds_rows());
            (holds_rows, holds_rows && model.center == CenterView::Table && model.content_mode == ContentMode::Data)
        });
        div()
            .id("main-window")
            .key_context("MainWindow")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleInspector, _, cx| this.toggle_inspector(cx)))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                if this.should_close(window, cx) {
                    window.remove_window();
                }
            }))
            .on_action(cx.listener(|this, action: &SelectWorkspace, _, cx| {
                if let Some(workspace) = this.workspaces.get(action.index) {
                    let id = workspace.read(cx).id();
                    this.select(id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseWorkspace, _, cx| {
                if let Some(id) = this.active_id() {
                    this.close_workspace(id, cx);
                }
            }))
            .when(is_split, |root| root.on_action(cx.listener(|this, _: &CloseSplit, _, cx| this.close_split(cx))))
            .when(holds_rows, |root| {
                root.on_action(cx.listener(|this, _: &ShowData, window, cx| {
                    this.set_center(CenterView::Table, window, cx);
                    if let Some(workspace) = this.active_workspace(cx) {
                        workspace.update(cx, |workspace, cx| workspace.show_data(cx));
                    }
                }))
                .on_action(cx.listener(|this, _: &ShowStructure, window, cx| {
                    this.set_center(CenterView::Table, window, cx);
                    if let Some(workspace) = this.active_workspace(cx) {
                        workspace.update(cx, |workspace, cx| workspace.show_structure(cx));
                    }
                }))
            })
            .when(is_table_page, |root| {
                root.on_action(cx.listener(|this, _: &CountRowsExactly, _, cx| {
                    if let Some(workspace) = this.active_workspace(cx) {
                        workspace.update(cx, |workspace, cx| workspace.count_exactly(cx));
                    }
                }))
            })
            .when(active.is_some(), |root| self.workspace_actions(root, cx))
            .map(|root| match &active {
                Some(view) => WorkspaceView::with_actions(root, view.downgrade(), view.read(cx).command_state(cx)),
                None => root,
            })
            .flex()
            .flex_col()
            .size_full()
            .bg(holder_ground(colors.window, cx))
            .text_color(colors.label)
            .child(self.top_bar(cx))
            .child(
                div().flex().flex_1().min_h_0().child(self.rail(cx)).child(
                    div().flex_1().min_w_0().h_full().child(
                        h_resizable("main-columns")
                            .with_state(&self.columns)
                            .child(
                                resizable_panel()
                                    .visible(sidebar.is_some())
                                    .size(SIDEBAR_WIDTH)
                                    .size_range(SIDEBAR_WIDTH_RANGE)
                                    .fixed()
                                    .child(div().size_full().border_t_1().border_color(colors.separator).children(sidebar)),
                            )
                            .child(resizable_panel().min_w_0().child(self.center(cx))),
                    ),
                ),
            )
    }
}

impl MainWindow {
    /// Puts the commands that act on the workspace on screen on `root`, while there is one.
    fn workspace_actions(&self, root: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        root.on_action(cx.listener(|this, _: &ShowTable, window, cx| this.set_center(CenterView::Table, window, cx)))
            .on_action(cx.listener(|this, _: &ShowSqlEditor, window, cx| this.set_center(CenterView::Sql, window, cx)))
            .on_action(cx.listener(|this, _: &SplitWithOtherView, window, cx| this.split_with_other_view(window, cx)))
            .on_action(cx.listener(|this, _: &SplitWithAnotherQueryTab, window, cx| this.split_with_another_query_tab(window, cx)))
            .on_action(cx.listener(|this, _: &FocusOtherPane, window, cx| {
                if this.right.is_some() {
                    this.right_active = !this.right_active;
                    this.sync_panels(cx);
                    if let Some(view) = this.active_view() {
                        let focus = view.read(cx).sidebar().focus_handle(cx);
                        focus.focus(window, cx);
                    }
                } else if let Some(view) = this.active_view() {
                    view.update(cx, |view, cx| view.focus_other_pane(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &Disconnect, _, cx| {
                if let Some(id) = this.active_id() {
                    this.close_workspace(id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowProcessList, _, cx| {
                if let Some(workspace) = this.active_workspace(cx) {
                    crate::process_list::show(workspace, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Dump, window, cx| {
                if let Some(workspace) = this.active_workspace(cx) {
                    crate::transfer::show_dump_restore(workspace, false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Restore, window, cx| {
                if let Some(workspace) = this.active_workspace(cx) {
                    crate::transfer::show_dump_restore(workspace, true, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ReloadSchema, _, cx| {
                if let Some(workspace) = this.active_workspace(cx) {
                    workspace.update(cx, |workspace, cx| workspace.reload_schema(cx));
                }
            }))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, point, px, size};

    use super::{MIN_WINDOW_SIZE, PanelFit, fit_frame, initials};

    #[test]
    fn initials_take_the_first_letters_of_two_words_or_the_first_two_letters() {
        assert_eq!(initials("shop-production"), "SP");
        assert_eq!(initials("MySQL test"), "MT");
        assert_eq!(initials("local"), "LO");
        assert_eq!(initials("  "), "");
    }

    /// The center's width in a window `window` points wide with the open panels at the widths `fit` remembers.
    fn center(window: f32, fit: &PanelFit, sidebar: bool, inspector: bool) -> gpui_kit::Pixels {
        let mut width = px(window) - super::RAIL_WIDTH;
        if sidebar {
            width -= fit.sidebar_width;
        }
        if inspector {
            width -= fit.inspector_width;
        }
        width
    }

    #[test]
    fn a_narrow_center_closes_the_inspector_first_and_it_opens_again_once_there_is_room() {
        let mut fit = PanelFit::default();
        let (mut sidebar, mut inspector) = (true, true);
        assert!(fit.fit(center(1000., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (true, false));
        assert!(!fit.fit(center(1000., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert!(!fit.fit(center(1100., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert!(fit.fit(center(1300., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (true, true));
        assert!(!fit.fit(center(1300., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
    }

    #[test]
    fn a_very_narrow_center_closes_the_sidebar_too_and_the_sidebar_opens_again_before_the_inspector() {
        let mut fit = PanelFit::default();
        let (mut sidebar, mut inspector) = (true, true);
        assert!(fit.fit(center(700., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert!(fit.fit(center(700., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (false, false));
        assert!(!fit.fit(center(700., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert!(fit.fit(center(1200., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (true, false));
        assert!(fit.fit(center(1200., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (true, true));
    }

    #[test]
    fn panels_the_user_closed_stay_closed() {
        let mut fit = PanelFit::default();
        let (mut sidebar, mut inspector) = (true, true);
        fit.fit(center(1000., &fit, sidebar, inspector), &mut sidebar, &mut inspector);
        assert_eq!((sidebar, inspector), (true, false));
        fit.toggle_sidebar(&mut sidebar);
        assert!(fit.fit(center(1000., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (false, true));
        assert!(!fit.fit(center(2000., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (false, true));
        let (mut sidebar, mut inspector) = (false, false);
        let mut fit = PanelFit::default();
        assert!(!fit.fit(center(2000., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (false, false));
    }

    #[test]
    fn opening_the_inspector_without_room_closes_the_sidebar_until_there_is_room() {
        let mut fit = PanelFit::default();
        let (mut sidebar, mut inspector) = (true, false);
        fit.fit(center(1000., &fit, sidebar, inspector), &mut sidebar, &mut inspector);
        fit.toggle_inspector(&mut sidebar, &mut inspector);
        assert_eq!((sidebar, inspector), (false, true));
        assert!(!fit.fit(center(1000., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert!(fit.fit(center(1200., &fit, sidebar, inspector), &mut sidebar, &mut inspector));
        assert_eq!((sidebar, inspector), (true, true));

        let mut fit = PanelFit::default();
        let (mut sidebar, mut inspector) = (true, false);
        fit.fit(center(1440., &fit, sidebar, inspector), &mut sidebar, &mut inspector);
        fit.toggle_inspector(&mut sidebar, &mut inspector);
        assert_eq!((sidebar, inspector), (true, true));
    }

    #[test]
    fn a_saved_frame_is_moved_and_shrunk_onto_its_display() {
        let visible = Bounds::new(point(px(0.), px(25.)), size(px(1440.), px(875.)));
        let inside = Bounds::new(point(px(100.), px(80.)), size(px(1200.), px(700.)));
        assert_eq!(fit_frame(inside, visible, MIN_WINDOW_SIZE), inside);
        let off_the_bottom_right = Bounds::new(point(px(1300.), px(800.)), size(px(1200.), px(700.)));
        assert_eq!(fit_frame(off_the_bottom_right, visible, MIN_WINDOW_SIZE), Bounds::new(point(px(240.), px(200.)), size(px(1200.), px(700.))));
        let above_the_top_left = Bounds::new(point(px(-500.), px(-40.)), size(px(1200.), px(700.)));
        assert_eq!(fit_frame(above_the_top_left, visible, MIN_WINDOW_SIZE), Bounds::new(point(px(0.), px(25.)), size(px(1200.), px(700.))));
        let too_large = Bounds::new(point(px(-100.), px(0.)), size(px(2560.), px(1600.)));
        assert_eq!(fit_frame(too_large, visible, MIN_WINDOW_SIZE), visible);
        let too_small = Bounds::new(point(px(10.), px(30.)), size(px(400.), px(300.)));
        assert_eq!(fit_frame(too_small, visible, MIN_WINDOW_SIZE), Bounds::new(point(px(10.), px(30.)), size(px(1000.), px(640.))));
    }
}

#[cfg(all(test, feature = "snapshot"))]
mod see_through_tests {
    use std::sync::Arc;

    use juiz_store::InMemoryPasswordStore;
    use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext};

    use super::MainWindow;
    use crate::app_state::AppState;
    use crate::settings::Settings;
    use crate::theme::ground_checks::{GroundFaults, faults};

    /// The main window with no workspace, in a window whose grounds are at `opacity`.
    fn main_window(opacity: f32, cx: &mut TestAppContext) -> &mut VisualTestContext {
        let data = std::env::temp_dir().join(format!("juiz-see-through-tests-{}", uuid::Uuid::new_v4()));
        cx.update(|cx| {
            gpui_kit::component::init(cx);
            cx.set_global(Settings { window_opacity: opacity, ..Settings::default() });
            cx.set_reduce_motion(true);
            AppState::install_with(data, Arc::new(InMemoryPasswordStore::new()), cx);
            crate::theme::install(cx);
            crate::commands::install(cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let main = cx.new(|cx| MainWindow::new(window, cx));
            gpui_kit::base::Root::new(main, window, cx)
        });
        redraw(cx);
        cx
    }

    fn redraw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn ground_faults(opacity: f32, cx: &mut VisualTestContext) -> GroundFaults {
        cx.update(|window, _| faults(window, opacity))
    }

    #[test]
    fn the_see_through_main_window_paints_one_ground_at_every_point_and_nothing_opaque_under_it() {
        let mut cx = TestAppContext::single();
        let cx = main_window(0.8, &mut cx);
        let faults = ground_faults(0.8, cx);
        assert!(faults.grounds > 0, "the main window paints no see-through ground");
        assert!(faults.is_empty(), "{}", faults.summary());
    }

    #[test]
    fn the_main_window_follows_the_opacity_set_in_settings() {
        let mut cx = TestAppContext::single();
        let cx = main_window(0.8, &mut cx);
        cx.update(|_, cx| Settings::update(cx, |settings| settings.window_opacity = 1.));
        redraw(cx);
        assert_eq!(ground_faults(0.8, cx).grounds, 0);
        cx.update(|_, cx| Settings::update(cx, |settings| settings.window_opacity = 0.6));
        redraw(cx);
        let faults = ground_faults(0.6, cx);
        assert!(faults.grounds > 0, "the main window paints no see-through ground");
        assert!(faults.is_empty(), "{}", faults.summary());
    }
}
