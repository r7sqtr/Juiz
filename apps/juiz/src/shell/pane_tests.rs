//! Drives the main window with a workspace connected to the docker test database: splitting the center, switching
//! the panes between the table and the SQL editor, and closing query tabs. Runs only with `JUIZ_ITEST=1`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use juiz_core::DatabaseKind;
use juiz_store::{ConnectionProfile, InMemoryPasswordStore};
use gpui_kit::{AppContext as _, Bounds, Context, Entity, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, Window, point, px};

use super::{MainWindow, MainWindowRef};
use crate::app_state::AppState;
use crate::query::TabId;
use crate::settings::Settings;
use crate::workspace::{CenterView, Workspace};
use crate::workspace_view::WorkspaceView;

fn enabled() -> bool {
    std::env::var("JUIZ_ITEST").as_deref() == Ok("1")
}

fn password() -> String {
    let path = std::env::var("JUIZ_TEST_DB_PASSWORD_FILE").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../docker/secrets/test-db-password").to_string());
    std::fs::read_to_string(path).map(|contents| contents.trim().to_string()).unwrap_or_default()
}

/// The main window with one workspace on the MySQL test database, its data kept in a directory of its own.
struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    main: Entity<MainWindow>,
    view: Entity<WorkspaceView>,
    workspace: Entity<Workspace>,
    data: PathBuf,
}

impl Drop for Harness<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn open(cx: &mut TestAppContext) -> Harness<'_> {
    let data = std::env::temp_dir().join(format!("juiz-pane-tests-{}", uuid::Uuid::new_v4()));
    cx.update(|cx| {
        gpui_kit::component::init(cx);
        cx.set_global(Settings::default());
        cx.set_reduce_motion(true);
        AppState::install_with(data.clone(), Arc::new(InMemoryPasswordStore::new()), cx);
        crate::theme::install(cx);
        crate::commands::install(cx);
    });
    let mut profile = ConnectionProfile::new("MySQL test", DatabaseKind::MySql, "127.0.0.1", "juiz");
    profile.port = 33084;
    profile.database = Some("juiz_test".into());
    let factory = cx.update(|cx| AppState::get(cx).factory.clone());
    let session = crate::runtime::handle().block_on(async move { factory.open(&profile, Some(password()), None).await }).expect("the MySQL test database is reachable");
    let session = Arc::new(session);
    let slot: Rc<RefCell<Option<Entity<MainWindow>>>> = Rc::default();
    let filled = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let main = cx.new(|cx| MainWindow::new(window, cx));
        filled.replace(Some(main.clone()));
        gpui_kit::base::Root::new(main, window, cx)
    });
    let main = slot.borrow_mut().take().expect("the main window was built");
    let (view, workspace) = cx.update(|window, cx| {
        cx.set_global(MainWindowRef { window: window.window_handle(), view: main.downgrade() });
        let handle = window.window_handle();
        let workspace = cx.new(|cx| Workspace::new(session, Some(password()), None, handle, cx));
        workspace.update(cx, |workspace, cx| workspace.start(cx));
        let view = cx.new(|cx| WorkspaceView::new(workspace.clone(), window, cx));
        main.update(cx, |main, cx| main.add(workspace.clone(), view.clone(), cx));
        (view, workspace)
    });
    cx.update(|window, _| window.activate_window());
    let mut harness = Harness { cx, main, view, workspace, data };
    harness.wait_until(|harness| harness.cx.read(|cx| !harness.workspace.read(cx).objects().is_empty()));
    harness
}

impl Harness<'_> {
    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// Lets the window and the database work until `done` holds, for at most ten seconds.
    fn wait_until(&mut self, done: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.draw();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.draw();
        self.cx.debug_bounds(selector)
    }

    fn center(&mut self) -> CenterView {
        self.cx.read(|cx| self.workspace.read(cx).center)
    }

    fn tab_ids(&mut self) -> Vec<TabId> {
        let tabs = self.cx.read(|cx| self.view.read(cx).query_tabs().clone());
        self.cx.read(|cx| tabs.read(cx).tabs().iter().map(|tab| tab.read(cx).id()).collect())
    }

    fn selected_tab(&mut self) -> TabId {
        let tabs = self.cx.read(|cx| self.view.read(cx).query_tabs().clone());
        self.cx.read(|cx| tabs.read(cx).selected_id())
    }

    fn set_selected_text(&mut self, text: &str) {
        let tabs = self.cx.read(|cx| self.view.read(cx).query_tabs().clone());
        let text = text.to_string();
        self.cx.update(|window, cx| {
            let tab = tabs.read(cx).selected_tab(cx).expect("a tab");
            let editor = tab.read(cx).editor().clone();
            editor.update(cx, |editor, cx| editor.set_text(&text, window, cx));
        });
        self.draw();
    }

    fn selected_text(&mut self) -> String {
        let tabs = self.cx.read(|cx| self.view.read(cx).query_tabs().clone());
        self.cx.read(|cx| tabs.read(cx).selected_tab(cx).map(|tab| tab.read(cx).text(cx)).unwrap_or_default())
    }

    /// Chooses Table or SQL in the toolbar, as its segments do.
    fn choose_in_toolbar(&mut self, center: CenterView) {
        self.cx.update(|window, cx| self.main.update(cx, |main, cx| main.set_center(center, window, cx)));
        self.draw();
    }

    fn click(&mut self, x: Pixels, y: Pixels) {
        self.cx.simulate_click(point(x, y), Modifiers::none());
        self.draw();
    }

    fn right_click(&mut self, x: Pixels, y: Pixels) {
        self.cx.simulate_mouse_down(point(x, y), MouseButton::Right, Modifiers::none());
        self.cx.simulate_mouse_up(point(x, y), MouseButton::Right, Modifiers::none());
        self.draw();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.draw();
    }
}

/// How a tab is closed.
#[derive(Clone, Copy, Debug)]
enum Closing {
    Button,
    Keyboard,
    ContextMenu,
}

/// Closes the first tab of the query view whose content lies in `content`, then answers the question about unsaved
/// SQL when one is asked. Returns whether it was asked.
fn close_first_tab(harness: &mut Harness, content: Bounds<Pixels>, closing: Closing) -> bool {
    let (x, y) = (content.left() + px(16.), content.top() + px(16.));
    match closing {
        Closing::Button => harness.click(x, y),
        Closing::Keyboard => {
            harness.click(content.left() + px(200.), content.top() + px(120.));
            harness.keys("cmd-w");
        }
        Closing::ContextMenu => {
            harness.right_click(x + px(60.), y);
            harness.keys("up enter");
        }
    }
    answer_close_prompt(harness)
}

fn answer_close_prompt(harness: &mut Harness) -> bool {
    let asked = harness.cx.has_pending_prompt();
    if asked {
        harness.cx.simulate_prompt_answer("Close Tab");
        harness.draw();
    }
    asked
}

/// Which panes are on screen, left to right, as `<side>-<table or sql>`.
fn panes(harness: &mut Harness) -> Vec<&'static str> {
    ["main-table", "main-sql", "left-table", "left-sql", "right-table", "right-sql"].into_iter().filter(|selector| harness.bounds(selector).is_some()).collect()
}

fn add_tab(harness: &mut Harness, text: &str) -> TabId {
    let tabs = harness.cx.read(|cx| harness.view.read(cx).query_tabs().clone());
    let id = harness.cx.update(|window, cx| tabs.update(cx, |tabs, cx| tabs.new_tab(text, None, None, None, true, window, cx)));
    harness.draw();
    id
}

/// The main window split into two query tabs, the first on the left and a new one on the right, with the left
/// pane active.
fn two_query_tabs(cx: &mut TestAppContext) -> (Harness<'_>, TabId, TabId) {
    let mut harness = open(cx);
    harness.choose_in_toolbar(CenterView::Sql);
    let first = harness.selected_tab();
    split_menu(&mut harness, MainWindow::split_with_another_query_tab);
    let second = *harness.tab_ids().iter().find(|id| **id != first).expect("a second tab");
    assert_eq!(panes(&mut harness), ["left-sql", "right-sql"]);
    assert!(harness.bounds("left-active").is_some());
    (harness, first, second)
}

/// Clicks in the editor or the table of the pane whose content is `selector`.
fn click_in(harness: &mut Harness, selector: &'static str) {
    let pane = harness.bounds(selector).unwrap_or_else(|| panic!("{selector} is on screen"));
    harness.click(pane.left() + px(200.), pane.top() + px(120.));
}

/// Clicks the close button in the header over the pane whose content is `selector`.
fn close_pane(harness: &mut Harness, selector: &'static str) {
    let pane = harness.bounds(selector).unwrap_or_else(|| panic!("{selector} is on screen"));
    harness.click(pane.right() - px(22.), pane.top() - px(14.));
}

/// Chooses an item of the split button's menu, as its items do.
fn split_menu(harness: &mut Harness, run: fn(&mut MainWindow, &mut Window, &mut Context<MainWindow>)) {
    harness.cx.update(|window, cx| harness.main.update(cx, |main, cx| run(main, window, cx)));
    harness.draw();
}

#[test]
fn the_toolbar_shows_the_table_in_the_active_pane_of_two_query_tabs() {
    if !enabled() {
        return;
    }
    let mut cx = TestAppContext::single();
    let (mut harness, _, _) = two_query_tabs(&mut cx);
    harness.choose_in_toolbar(CenterView::Table);
    assert_eq!(harness.center(), CenterView::Table);
    assert_eq!(panes(&mut harness), ["left-table", "right-sql"]);
    assert!(harness.bounds("left-active").is_some());
}

#[test]
fn the_toolbar_switches_only_the_pane_clicked_last() {
    if !enabled() {
        return;
    }
    let mut cx = TestAppContext::single();
    let (mut harness, _, _) = two_query_tabs(&mut cx);
    click_in(&mut harness, "right-sql");
    harness.choose_in_toolbar(CenterView::Table);
    assert_eq!(panes(&mut harness), ["left-sql", "right-table"]);
    assert!(harness.bounds("right-active").is_some());
}

#[test]
fn command_w_closes_one_tab_after_another_down_to_an_empty_one() {
    if !enabled() {
        return;
    }
    for split in [false, true] {
        let mut cx = TestAppContext::single();
        let mut harness = open(&mut cx);
        harness.choose_in_toolbar(CenterView::Sql);
        harness.set_selected_text("SELECT 1;");
        add_tab(&mut harness, "SELECT 2;");
        add_tab(&mut harness, "");
        if split {
            split_menu(&mut harness, MainWindow::split_with_same_query_tab);
        }
        click_in(&mut harness, if split { "left-sql" } else { "main-sql" });
        let mut asked = Vec::new();
        for _ in 0..3 {
            let before = harness.tab_ids();
            harness.keys("cmd-w");
            asked.push(answer_close_prompt(&mut harness));
            let after = harness.tab_ids();
            assert_ne!(after, before, "split {split}: ⌘W closed nothing with {} tabs open", before.len());
        }
        assert_eq!(asked, [false, true, true], "split {split}");
        assert_eq!(harness.tab_ids().len(), 1, "split {split}");
        assert_eq!(harness.selected_text(), "", "split {split}");
        harness.cx.simulate_input("x");
        harness.draw();
        assert_eq!(harness.selected_text(), "x", "split {split}: the new tab's editor has the keyboard");
    }
}

#[test]
fn shortcuts_work_after_the_toolbar_hides_the_focused_editor() {
    if !enabled() {
        return;
    }
    let mut cx = TestAppContext::single();
    let mut harness = open(&mut cx);
    harness.choose_in_toolbar(CenterView::Sql);
    click_in(&mut harness, "main-sql");
    harness.choose_in_toolbar(CenterView::Table);
    assert_eq!(panes(&mut harness), ["main-table"]);
    harness.keys("cmd-e");
    assert_eq!(panes(&mut harness), ["main-sql"]);
}

#[test]
fn closing_the_only_query_tab_replaces_it_with_an_empty_one() {
    if !enabled() {
        return;
    }
    for split in [false, true] {
        for closing in [Closing::Button, Closing::Keyboard, Closing::ContextMenu] {
            for text in ["", "SELECT 1;"] {
                let mut cx = TestAppContext::single();
                let mut harness = open(&mut cx);
                harness.choose_in_toolbar(CenterView::Sql);
                harness.set_selected_text(text);
                if split {
                    split_menu(&mut harness, MainWindow::split_with_same_query_tab);
                }
                let before = harness.tab_ids();
                let content = harness.bounds(if split { "right-sql" } else { "main-sql" }).expect("the SQL editor is on screen");
                let asked = close_first_tab(&mut harness, content, closing);
                let after = harness.tab_ids();
                let case = format!("split {split}, {closing:?}, {text:?}");
                assert_eq!(asked, !text.is_empty(), "{case}");
                assert_eq!(after.len(), 1, "{case}");
                assert_ne!(after, before, "{case}: the tab was not closed");
                assert_eq!(harness.selected_text(), "", "{case}");
            }
        }
    }
}

#[test]
fn clicking_the_other_pane_makes_it_active_and_the_panes_keep_their_sides_and_tabs() {
    if !enabled() {
        return;
    }
    let mut cx = TestAppContext::single();
    let (mut harness, first, second) = two_query_tabs(&mut cx);
    assert_eq!(harness.selected_tab(), first);

    click_in(&mut harness, "right-sql");
    assert!(harness.bounds("right-active").is_some());
    assert_eq!(harness.selected_tab(), second);
    assert_eq!(panes(&mut harness), ["left-sql", "right-sql"]);

    click_in(&mut harness, "left-sql");
    assert!(harness.bounds("left-active").is_some());
    assert_eq!(harness.selected_tab(), first);
    assert_eq!(harness.tab_ids().len(), 2);
}

#[test]
fn choosing_a_view_the_other_pane_shows_makes_that_pane_active() {
    if !enabled() {
        return;
    }
    let mut cx = TestAppContext::single();
    let (mut harness, _, second) = two_query_tabs(&mut cx);
    harness.choose_in_toolbar(CenterView::Table);
    assert_eq!(panes(&mut harness), ["left-table", "right-sql"]);
    assert!(harness.bounds("left-active").is_some());

    harness.choose_in_toolbar(CenterView::Sql);
    assert_eq!(panes(&mut harness), ["left-table", "right-sql"]);
    assert!(harness.bounds("right-active").is_some());
    assert_eq!(harness.selected_tab(), second);

    harness.choose_in_toolbar(CenterView::Table);
    assert_eq!(panes(&mut harness), ["left-table", "right-sql"], "a workspace shows its table in one pane at most");
    assert!(harness.bounds("left-active").is_some());

    harness.keys("ctrl-cmd-]");
    assert!(harness.bounds("right-active").is_some(), "Focus the Other Pane makes the other pane active");
    assert_eq!(harness.center(), CenterView::Sql);
}

#[test]
fn the_split_menu_puts_the_other_view_or_a_query_tab_beside_the_active_pane() {
    if !enabled() {
        return;
    }
    let mut cx = TestAppContext::single();
    let mut harness = open(&mut cx);
    harness.choose_in_toolbar(CenterView::Sql);
    split_menu(&mut harness, MainWindow::split_with_other_view);
    assert_eq!(panes(&mut harness), ["left-sql", "right-table"]);
    assert!(harness.bounds("left-active").is_some());
    split_menu(&mut harness, |main, _, cx| main.close_split(cx));
    assert_eq!(panes(&mut harness), ["main-sql"]);

    harness.choose_in_toolbar(CenterView::Table);
    split_menu(&mut harness, MainWindow::split_with_other_view);
    assert_eq!(panes(&mut harness), ["left-table", "right-sql"]);
    assert_eq!(harness.tab_ids().len(), 1);

    split_menu(&mut harness, MainWindow::split_with_another_query_tab);
    assert_eq!(panes(&mut harness), ["left-sql", "right-sql"]);
    assert_eq!(harness.tab_ids().len(), 2);

    split_menu(&mut harness, MainWindow::split_with_same_query_tab);
    assert_eq!(panes(&mut harness), ["left-sql", "right-sql"]);
    click_in(&mut harness, "right-sql");
    harness.cx.simulate_input("x");
    harness.draw();
    click_in(&mut harness, "left-sql");
    assert_eq!(harness.selected_text(), "x", "both panes edit the same tab");
}

#[test]
fn the_close_button_of_a_pane_leaves_the_other_pane() {
    if !enabled() {
        return;
    }
    for (closed, left) in [("right-table", "main-sql"), ("left-sql", "main-table")] {
        let mut cx = TestAppContext::single();
        let mut harness = open(&mut cx);
        harness.choose_in_toolbar(CenterView::Sql);
        split_menu(&mut harness, MainWindow::split_with_other_view);
        close_pane(&mut harness, closed);
        assert_eq!(panes(&mut harness), [left], "closing {closed}");
    }
    let mut cx = TestAppContext::single();
    let (mut harness, first, second) = two_query_tabs(&mut cx);
    close_pane(&mut harness, "left-sql");
    assert_eq!(panes(&mut harness), ["main-sql"]);
    assert_eq!(harness.selected_tab(), second);
    assert_eq!(harness.tab_ids(), [first, second]);

    split_menu(&mut harness, MainWindow::split_with_same_query_tab);
    assert_eq!(panes(&mut harness), ["left-sql", "right-sql"]);
    click_in(&mut harness, "right-sql");
    harness.cx.simulate_input("y");
    harness.draw();
    click_in(&mut harness, "left-sql");
    harness.cx.simulate_input("z");
    harness.draw();
    assert_eq!(harness.selected_tab(), second);
    assert_eq!(harness.selected_text(), "yz", "the pane left alone and the new pane edit the same tab");
}

#[test]
fn a_pane_made_active_stays_active_when_it_has_nothing_to_focus() {
    if !enabled() {
        return;
    }
    let mut cx = TestAppContext::single();
    let (mut harness, _, _) = two_query_tabs(&mut cx);
    assert!(harness.cx.read(|cx| harness.workspace.read(cx).opened_object().is_none()), "no table is open, so the table pane has no grid");
    click_in(&mut harness, "right-sql");
    harness.choose_in_toolbar(CenterView::Table);
    assert_eq!(panes(&mut harness), ["left-sql", "right-table"]);
    click_in(&mut harness, "left-sql");
    assert!(harness.bounds("left-active").is_some());

    harness.choose_in_toolbar(CenterView::Table);
    for _ in 0..3 {
        assert!(harness.bounds("right-active").is_some(), "the editor that had focus in the other pane does not take the pane back");
    }
    harness.keys("cmd-e");
    assert!(harness.bounds("left-active").is_some(), "shortcuts still reach the window");
}
