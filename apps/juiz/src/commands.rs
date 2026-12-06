use std::collections::BTreeMap;
use std::rc::Rc;

use juiz_core::exporter::ExportFormat;
use gpui_kit::component::input;
use gpui_kit::*;
use serde::Deserialize;

use crate::i18n::tr;
use crate::settings::Settings;

actions!(
    juiz,
    [
        About,
        ShowSettings,
        HideApp,
        Quit,
        NewConnection,
        NewQueryTab,
        OpenSqlFile,
        SaveSql,
        SaveSqlAs,
        CloseTab,
        CloseWorkspace,
        CloseWindow,
        Find,
        FindNext,
        FindPrevious,
        ShowTable,
        ShowSqlEditor,
        ShowData,
        ShowStructure,
        SplitWithOtherView,
        SplitWithAnotherQueryTab,
        CloseSplit,
        FocusOtherPane,
        ToggleSidebar,
        ToggleInspector,
        ReloadSchema,
        ShowProcessList,
        Dump,
        Restore,
        EditConnection,
        Disconnect,
        AddRow,
        DuplicateRows,
        DeleteRows,
        SetCellsNull,
        SetCellsEmpty,
        SetCellsDefault,
        Export,
        ImportCsv,
        CountRowsExactly,
        ReviewAndCommit,
        DiscardChanges,
        RunStatement,
        RunAll,
        RunSelection,
        FormatSql,
        StopQuery,
        ShowQueryHistory,
        NextQueryTab,
        PreviousQueryTab,
        Minimize,
        ShowConnections,
        ShowEditorSettings,
    ]
);

/// Shows the workspace at `index` (0-based) in the rail.
#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = juiz, no_json)]
pub struct SelectWorkspace {
    pub index: usize,
}

/// Copies the selected cells in an export format, by the format's raw value.
#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = juiz, no_json)]
pub struct CopyAs {
    pub format: String,
}

/// A menu command whose shortcut can be changed in Settings.
pub struct Command {
    /// Stable identifier under which a changed shortcut is saved.
    pub id: &'static str,
    /// English source of the menu the command is in.
    pub menu: &'static str,
    /// English source of the command's title.
    pub title: &'static str,
    /// The built-in shortcut on macOS, in GPUI keystroke syntax; empty for none.
    pub mac_keys: &'static str,
    /// The built-in shortcut on Windows and Linux; empty for none.
    pub other_keys: &'static str,
    /// Whether the shortcut also works while a text field or the SQL editor has focus,
    /// taking the keys over from the field.
    pub over_inputs: bool,
    pub action: fn() -> Box<dyn Action>,
}

impl Command {
    /// The built-in shortcut on this system.
    pub fn default_keys(&self) -> &'static str {
        if cfg!(target_os = "macos") { self.mac_keys } else { self.other_keys }
    }

    /// The shortcut in use: the one chosen in Settings, or the built-in one.
    pub fn keys<'a>(&self, settings: &'a Settings) -> &'a str
    where
        'static: 'a,
    {
        settings.shortcuts.get(self.id).map(String::as_str).unwrap_or(self.default_keys())
    }

    /// "Query › Format SQL" in the user's language.
    pub fn path_title(&self) -> SharedString {
        SharedString::from(format!("{} › {}", tr(self.menu), tr(self.title)))
    }
}

macro_rules! command {
    ($id:literal, $menu:literal, $title:literal, $mac:literal, $other:literal, $action:expr) => {
        command!($id, $menu, $title, $mac, $other, false, $action)
    };
    ($id:literal, $menu:literal, $title:literal, $mac:literal, $other:literal, $over:literal, $action:expr) => {
        Command {
            id: $id,
            menu: $menu,
            title: $title,
            mac_keys: $mac,
            other_keys: $other,
            over_inputs: $over,
            action: || Box::new($action),
        }
    };
}

/// Every command of the menu bar, in menu order.
pub static COMMANDS: &[Command] = &[
    command!("app.about", "Juiz", "About Juiz", "", "", About),
    command!("app.settings", "Juiz", "Settings", "cmd-,", "ctrl-,", ShowSettings),
    command!("app.hide", "Juiz", "Hide Juiz", "cmd-h", "", HideApp),
    command!("app.quit", "Juiz", "Quit Juiz", "cmd-q", "ctrl-q", Quit),
    command!("file.newConnection", "File", "New Connection", "cmd-n", "ctrl-n", NewConnection),
    command!("file.newQueryTab", "File", "New Query Tab", "cmd-t", "ctrl-t", true, NewQueryTab),
    command!("file.openSql", "File", "Open SQL File", "cmd-o", "ctrl-o", true, OpenSqlFile),
    command!("file.saveSql", "File", "Save SQL", "alt-cmd-s", "ctrl-alt-s", true, SaveSql),
    command!("file.saveSqlAs", "File", "Save SQL As", "alt-shift-cmd-s", "ctrl-alt-shift-s", true, SaveSqlAs),
    command!("file.closeTab", "File", "Close Tab", "cmd-w", "ctrl-w", true, CloseTab),
    command!("file.closeWorkspace", "File", "Close Workspace", "shift-cmd-w", "ctrl-shift-w", true, CloseWorkspace),
    command!("file.closeWindow", "File", "Close Window", "alt-cmd-w", "alt-f4", true, CloseWindow),
    command!("edit.undo", "Edit", "Undo", "cmd-z", "ctrl-z", input::Undo),
    command!("edit.redo", "Edit", "Redo", "shift-cmd-z", "ctrl-y", input::Redo),
    command!("edit.cut", "Edit", "Cut", "cmd-x", "ctrl-x", input::Cut),
    command!("edit.copy", "Edit", "Copy", "cmd-c", "ctrl-c", input::Copy),
    command!("edit.paste", "Edit", "Paste", "cmd-v", "ctrl-v", input::Paste),
    command!("edit.selectAll", "Edit", "Select All", "cmd-a", "ctrl-a", input::SelectAll),
    command!("edit.find", "Edit", "Find", "cmd-f", "ctrl-f", Find),
    command!("edit.findNext", "Edit", "Find Next", "cmd-g", "f3", FindNext),
    command!("edit.findPrevious", "Edit", "Find Previous", "shift-cmd-g", "shift-f3", FindPrevious),
    command!("view.table", "View", "Table", "shift-cmd-t", "ctrl-shift-t", true, ShowTable),
    command!("view.sqlEditor", "View", "SQL Editor", "cmd-e", "ctrl-e", true, ShowSqlEditor),
    command!("view.data", "View", "Data", "ctrl-cmd-1", "ctrl-alt-1", ShowData),
    command!("view.structure", "View", "Structure", "ctrl-cmd-2", "ctrl-alt-2", ShowStructure),
    command!("view.splitOther", "View", "Show Table and SQL Side by Side", "ctrl-cmd-\\", "ctrl-alt-\\", true, SplitWithOtherView),
    command!("view.splitQueryTab", "View", "Show Another Query Tab on the Right", "", "", SplitWithAnotherQueryTab),
    command!("view.closeSplit", "View", "Close Split", "", "", CloseSplit),
    command!("view.focusOtherPane", "View", "Focus the Other Pane", "ctrl-cmd-]", "ctrl-alt-]", true, FocusOtherPane),
    command!("view.toggleSidebar", "View", "Hide Sidebar", "ctrl-cmd-s", "ctrl-b", true, ToggleSidebar),
    command!("view.toggleInspector", "View", "Show Inspector", "alt-cmd-i", "ctrl-alt-i", true, ToggleInspector),
    command!("database.reloadSchema", "Database", "Reload Schema", "cmd-r", "ctrl-r", true, ReloadSchema),
    command!("database.processList", "Database", "Process List", "alt-cmd-p", "ctrl-alt-p", ShowProcessList),
    command!("database.dump", "Database", "Dump", "", "", Dump),
    command!("database.restore", "Database", "Restore", "", "", Restore),
    command!("database.editConnection", "Database", "Edit Connection", "", "", EditConnection),
    command!("database.disconnect", "Database", "Disconnect", "", "", Disconnect),
    command!("table.addRow", "Table", "Add Row", "cmd-i", "ctrl-i", AddRow),
    command!("table.duplicateRows", "Table", "Duplicate Selected Rows", "cmd-d", "ctrl-d", DuplicateRows),
    command!("table.deleteRows", "Table", "Delete Selected Rows", "", "", DeleteRows),
    command!("table.setNull", "Table", "Set Cells to NULL", "", "", SetCellsNull),
    command!("table.setEmpty", "Table", "Set Cells to Empty String", "", "", SetCellsEmpty),
    command!("table.setDefault", "Table", "Set Cells to DEFAULT", "", "", SetCellsDefault),
    command!("table.export", "Table", "EXPORT", "shift-cmd-e", "ctrl-shift-e", true, Export),
    command!("table.importCsv", "Table", "Import CSV", "", "", ImportCsv),
    command!("table.countRows", "Table", "Count Rows Exactly", "", "", CountRowsExactly),
    command!("table.reviewCommit", "Table", "Review and Commit", "cmd-s", "ctrl-s", true, ReviewAndCommit),
    command!("table.discard", "Table", "Discard Changes", "shift-cmd-backspace", "ctrl-shift-backspace", DiscardChanges),
    command!("query.runStatement", "Query", "Run Statement at Cursor", "cmd-enter", "ctrl-enter", true, RunStatement),
    command!("query.runAll", "Query", "Run All Statements", "shift-cmd-enter", "ctrl-shift-enter", true, RunAll),
    command!("query.runSelection", "Query", "Run Selection", "", "", true, RunSelection),
    command!("query.format", "Query", "Format SQL", "ctrl-i", "ctrl-shift-i", true, FormatSql),
    command!("query.stop", "Query", "Stop", "cmd-.", "ctrl-.", true, StopQuery),
    command!("query.history", "Query", "Query History", "cmd-y", "ctrl-h", true, ShowQueryHistory),
    command!("query.nextTab", "Query", "Next Query Tab", "ctrl-tab", "ctrl-tab", true, NextQueryTab),
    command!("query.previousTab", "Query", "Previous Query Tab", "ctrl-shift-tab", "ctrl-shift-tab", true, PreviousQueryTab),
    command!("window.minimize", "Window", "Minimize", "cmd-m", "", Minimize),
    command!("window.workspace1", "Window", "Workspace 1", "cmd-1", "alt-1", true, SelectWorkspace { index: 0 }),
    command!("window.workspace2", "Window", "Workspace 2", "cmd-2", "alt-2", true, SelectWorkspace { index: 1 }),
    command!("window.workspace3", "Window", "Workspace 3", "cmd-3", "alt-3", true, SelectWorkspace { index: 2 }),
    command!("window.workspace4", "Window", "Workspace 4", "cmd-4", "alt-4", true, SelectWorkspace { index: 3 }),
    command!("window.workspace5", "Window", "Workspace 5", "cmd-5", "alt-5", true, SelectWorkspace { index: 4 }),
    command!("window.workspace6", "Window", "Workspace 6", "cmd-6", "alt-6", true, SelectWorkspace { index: 5 }),
    command!("window.workspace7", "Window", "Workspace 7", "cmd-7", "alt-7", true, SelectWorkspace { index: 6 }),
    command!("window.workspace8", "Window", "Workspace 8", "cmd-8", "alt-8", true, SelectWorkspace { index: 7 }),
    command!("window.workspace9", "Window", "Workspace 9", "cmd-9", "alt-9", true, SelectWorkspace { index: 8 }),
    command!("window.connections", "Window", "Connections", "cmd-0", "alt-0", true, ShowConnections),
];

/// The command with identifier `id`.
pub fn command(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.id == id)
}

/// Key bindings that belong to one part of the window and cannot be changed in Settings.
fn fixed_bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![KeyBinding::new("backspace", DeleteRows, Some("DataGrid")), KeyBinding::new("delete", DeleteRows, Some("DataGrid"))];
    bindings.extend(crate::grid::key_bindings());
    bindings
}

/// The bindings gpui-component installed, kept so the keymap can be rebuilt after shortcuts change.
struct BaseKeymap(Rc<Vec<KeyBinding>>);

impl Global for BaseKeymap {}

/// The shortcuts the keymap was last built from.
struct AppliedShortcuts(BTreeMap<String, String>);

impl Global for AppliedShortcuts {}

/// What the menu bar shows of the main window: the view on screen, whether the panels are shown, and the open
/// workspaces in rail order.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuState {
    /// Whether the active workspace shows the SQL editor rather than the table; `None` without a workspace.
    pub shows_sql: Option<bool>,
    pub sidebar_visible: bool,
    pub inspector_visible: bool,
    /// The names of the open workspaces.
    pub workspaces: Vec<String>,
    /// The index in `workspaces` of the workspace commands act on.
    pub active_workspace: Option<usize>,
}

impl Default for MenuState {
    fn default() -> Self {
        Self { shows_sql: None, sidebar_visible: true, inspector_visible: false, workspaces: Vec::new(), active_workspace: None }
    }
}

impl Global for MenuState {}

/// Remembers the component bindings, then installs the commands' shortcuts and the menu bar.
pub fn install(cx: &mut App) {
    let base: Vec<KeyBinding> = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(BaseKeymap(Rc::new(base)));
    apply(cx);
    cx.observe_global::<Settings>(|cx| {
        if cx.try_global::<AppliedShortcuts>().is_none_or(|applied| applied.0 != Settings::get(cx).shortcuts) {
            apply(cx);
        }
    })
    .detach();
}

/// Shows `state` in the menu bar, rebuilding it only when the state changed.
pub fn set_menu_state(state: MenuState, cx: &mut App) {
    if cx.try_global::<MenuState>() == Some(&state) {
        return;
    }
    cx.set_menus(menus_for(&state));
    cx.set_global(state);
}

/// Rebuilds the keymap from the component bindings and the shortcuts in use, then the menu bar,
/// whose items show the shortcuts.
pub fn apply(cx: &mut App) {
    let base = cx.global::<BaseKeymap>().0.clone();
    let settings = Settings::get(cx).clone();
    cx.set_global(AppliedShortcuts(settings.shortcuts.clone()));
    let mut bindings: Vec<KeyBinding> = base.iter().cloned().collect();
    bindings.extend(fixed_bindings());
    for command in COMMANDS {
        let keys = command.keys(&settings);
        if keys.is_empty() {
            continue;
        }
        let contexts: &[Option<&str>] = if command.over_inputs { &[None, Some("Input")] } else { &[None] };
        for context in contexts {
            let predicate = context.and_then(|context| KeyBindingContextPredicate::parse(context).ok()).map(Rc::new);
            match KeyBinding::load(keys, (command.action)(), predicate, false, None, cx) {
                Ok(binding) => bindings.push(binding),
                Err(error) => eprintln!("Ignoring the shortcut {keys:?} of {}: {error:?}", command.id),
            }
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    crate::trace::mark("commands: keymap built");
    let state = cx.try_global::<MenuState>().cloned().unwrap_or_default();
    cx.set_menus(menus_for(&state));
    crate::trace::mark("commands: menu bar set");
}

/// The menu item of the command `id`: its title, check mark and availability as `state` sets them.
fn item(id: &str, state: &MenuState) -> MenuItem {
    let Some(command) = command(id) else {
        return MenuItem::separator();
    };
    let os_action = match id {
        "edit.undo" => Some(OsAction::Undo),
        "edit.redo" => Some(OsAction::Redo),
        "edit.cut" => Some(OsAction::Cut),
        "edit.copy" => Some(OsAction::Copy),
        "edit.paste" => Some(OsAction::Paste),
        "edit.selectAll" => Some(OsAction::SelectAll),
        _ => None,
    };
    let mut name = tr(command.title);
    let mut checked = false;
    let mut disabled = false;
    match id {
        "view.table" => checked = state.shows_sql == Some(false),
        "view.sqlEditor" => checked = state.shows_sql == Some(true),
        "view.toggleSidebar" => name = if state.sidebar_visible { tr("Hide Sidebar") } else { tr("Show Sidebar") },
        "view.toggleInspector" => name = if state.inspector_visible { tr("Hide Inspector") } else { tr("Show Inspector") },
        _ => {}
    }
    if let Some(index) = id.strip_prefix("window.workspace").and_then(|number| number.parse::<usize>().ok()).map(|number| number - 1) {
        match state.workspaces.get(index) {
            Some(workspace) => {
                name = SharedString::from(workspace.clone());
                checked = state.active_workspace == Some(index);
            }
            None => disabled = true,
        }
    }
    MenuItem::Action { name, action: (command.action)(), os_action, checked, disabled }
}

fn items(ids: &[&str], state: &MenuState) -> Vec<MenuItem> {
    ids.iter().map(|id| if *id == "-" { MenuItem::separator() } else { item(id, state) }).collect()
}

fn menu(name: &str, items: Vec<MenuItem>) -> Menu {
    Menu { name: tr(name), items, disabled: false }
}

/// The menu bar showing `state`.
pub fn menus_for(state: &MenuState) -> Vec<Menu> {
    let items = |ids: &[&str]| items(ids, state);
    let copy_as = Menu {
        name: tr("Copy As"),
        items: ExportFormat::ALL
            .iter()
            .map(|format| MenuItem::action(tr(format.title()), CopyAs { format: format.raw_value().to_string() }))
            .collect(),
        disabled: false,
    };
    let mut edit = items(&["edit.undo", "edit.redo", "-", "edit.cut", "edit.copy", "edit.paste", "edit.selectAll"]);
    edit.push(MenuItem::submenu(copy_as));
    edit.extend(items(&["-", "edit.find", "edit.findNext", "edit.findPrevious"]));
    vec![
        menu("Juiz", items(&["app.about", "-", "app.settings", "-", "app.hide", "app.quit"])),
        menu(
            "File",
            items(&[
                "file.newConnection",
                "file.newQueryTab",
                "file.openSql",
                "file.saveSql",
                "file.saveSqlAs",
                "-",
                "file.closeTab",
                "file.closeWorkspace",
                "file.closeWindow",
            ]),
        ),
        menu("Edit", edit),
        menu(
            "View",
            items(&[
                "view.table",
                "view.sqlEditor",
                "-",
                "view.data",
                "view.structure",
                "-",
                "view.splitOther",
                "view.splitQueryTab",
                "view.closeSplit",
                "view.focusOtherPane",
                "-",
                "view.toggleSidebar",
                "view.toggleInspector",
            ]),
        ),
        menu(
            "Database",
            items(&[
                "database.reloadSchema",
                "database.processList",
                "-",
                "database.dump",
                "database.restore",
                "-",
                "database.editConnection",
                "database.disconnect",
            ]),
        ),
        menu(
            "Table",
            items(&[
                "table.addRow",
                "table.duplicateRows",
                "table.deleteRows",
                "-",
                "table.setNull",
                "table.setEmpty",
                "table.setDefault",
                "-",
                "table.export",
                "table.importCsv",
                "-",
                "table.countRows",
                "-",
                "table.reviewCommit",
                "table.discard",
            ]),
        ),
        menu(
            "Query",
            items(&[
                "query.runStatement",
                "query.runAll",
                "query.runSelection",
                "-",
                "query.format",
                "query.stop",
                "-",
                "query.history",
                "-",
                "query.nextTab",
                "query.previousTab",
            ]),
        ),
        menu(
            "Window",
            items(&[
                "window.minimize",
                "-",
                "window.workspace1",
                "window.workspace2",
                "window.workspace3",
                "window.workspace4",
                "window.workspace5",
                "window.workspace6",
                "window.workspace7",
                "window.workspace8",
                "window.workspace9",
                "-",
                "window.connections",
            ]),
        ),
    ]
}

/// The shortcut as menus show it, such as ⌥⇧⌘F, from GPUI keystroke syntax.
pub fn display_keys(keys: &str) -> String {
    keys.split_whitespace()
        .filter_map(|source| parse_keystroke(source))
        .map(|keystroke| display_keystroke(&keystroke))
        .collect::<Vec<_>>()
        .join(" ")
}

fn host_os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    }
}

/// Parses one keystroke written in GPUI keystroke syntax.
pub fn parse_keystroke(source: &str) -> Option<Keystroke> {
    Keystroke::parse_with_os(source, host_os()).ok()
}

fn display_keystroke(keystroke: &Keystroke) -> String {
    let modifiers = keystroke.modifiers;
    let mut text = String::new();
    if cfg!(target_os = "macos") {
        if modifiers.control {
            text.push('⌃');
        }
        if modifiers.alt {
            text.push('⌥');
        }
        if modifiers.shift {
            text.push('⇧');
        }
        if modifiers.platform {
            text.push('⌘');
        }
    } else {
        for (on, name) in [(modifiers.control, "Ctrl+"), (modifiers.alt, "Alt+"), (modifiers.shift, "Shift+"), (modifiers.platform, "Super+")] {
            if on {
                text.push_str(name);
            }
        }
    }
    let key = match keystroke.key.as_str() {
        "enter" => "↩".to_string(),
        "backspace" => "⌫".to_string(),
        "delete" => "⌦".to_string(),
        "tab" => "⇥".to_string(),
        "escape" => "⎋".to_string(),
        "space" => tr("Space").to_string(),
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        other => other.to_uppercase(),
    };
    text.push_str(&key);
    text
}

/// The shortcut typed in `keystroke` in GPUI keystroke syntax, or `None` for keys that cannot be
/// shortcuts (a letter without ⌘ or ⌃, or a lone modifier).
pub fn keys_from_keystroke(keystroke: &Keystroke) -> Option<String> {
    let modifiers = keystroke.modifiers;
    let key = keystroke.key.as_str();
    if key.is_empty() || matches!(key, "shift" | "control" | "alt" | "platform" | "function" | "cmd" | "ctrl") {
        return None;
    }
    let is_function_key = key.len() > 1 && key.starts_with('f') && key[1..].chars().all(|c| c.is_ascii_digit());
    if !(modifiers.platform || modifiers.control || is_function_key) {
        return None;
    }
    let mut parts = Vec::new();
    if modifiers.control {
        parts.push("ctrl");
    }
    if modifiers.alt {
        parts.push("alt");
    }
    if modifiers.shift {
        parts.push("shift");
    }
    if modifiers.platform {
        parts.push("cmd");
    }
    parts.push(key);
    Some(parts.join("-"))
}

#[cfg(all(test, feature = "snapshot"))]
mod install_tests {
    use std::time::Instant;

    use gpui_kit::TestAppContext;

    use super::{Quit, install};
    use crate::settings::Settings;

    /// Sets the component library, the themes and the commands up as launch does, on the test platform, which has
    /// no fonts to list and no menu bar, and prints how long each step takes (shown with `--nocapture`).
    #[test]
    fn installs_the_shortcuts_after_the_components_and_themes() {
        let cx = TestAppContext::single();
        cx.update(|cx| {
            let milliseconds = |started: Instant| started.elapsed().as_secs_f64() * 1_000.;
            let started = Instant::now();
            crate::theme::init_components(cx);
            let components = milliseconds(started);
            cx.set_global(Settings::default());
            let started = Instant::now();
            crate::theme::install(cx);
            let themes = milliseconds(started);
            let started = Instant::now();
            install(cx);
            let commands = milliseconds(started);
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            eprintln!(
                "juiz-timing  components {components:.2} ms; themes {themes:.2} ms; keymap of {} bindings and menus {commands:.2} ms",
                keymap.bindings().len()
            );
            assert!(keymap.bindings_for_action(&Quit).next().is_some());
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Menu, MenuItem};

    use super::{COMMANDS, MenuState, display_keys, keys_from_keystroke, menus_for, parse_keystroke};

    /// The title, check mark and availability of each command in the menu named `name`.
    fn menu_items(menus: &[Menu], name: &str) -> Vec<(String, bool, bool)> {
        let menu = menus.iter().find(|menu| menu.name.as_ref() == name).expect("the menu exists");
        menu.items
            .iter()
            .filter_map(|item| match item {
                MenuItem::Action { name, checked, disabled, .. } => Some((name.to_string(), *checked, *disabled)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_menu_bar_shows_the_view_the_panels_and_the_workspaces() {
        let state = MenuState {
            shows_sql: Some(true),
            sidebar_visible: false,
            inspector_visible: true,
            workspaces: vec!["shop".into(), "local".into()],
            active_workspace: Some(1),
        };
        let menus = menus_for(&state);
        let view = menu_items(&menus, "View");
        assert!(view.contains(&("Table".into(), false, false)));
        assert!(view.contains(&("SQL Editor".into(), true, false)));
        assert!(view.contains(&("Show Sidebar".into(), false, false)));
        assert!(view.contains(&("Hide Inspector".into(), false, false)));
        let window = menu_items(&menus, "Window");
        assert_eq!(window[1], ("shop".into(), false, false));
        assert_eq!(window[2], ("local".into(), true, false));
        assert_eq!(window[3], ("Workspace 3".into(), false, true));
        assert_eq!(window[9], ("Workspace 9".into(), false, true));
    }

    #[test]
    fn without_a_workspace_nothing_is_checked() {
        let menus = menus_for(&MenuState::default());
        let view = menu_items(&menus, "View");
        assert!(view.contains(&("Table".into(), false, false)));
        assert!(view.contains(&("SQL Editor".into(), false, false)));
        assert!(view.contains(&("Hide Sidebar".into(), false, false)));
        assert!(view.contains(&("Show Inspector".into(), false, false)));
        assert!(menu_items(&menus, "Window").iter().all(|(_, checked, _)| !checked));
    }

    #[test]
    fn command_identifiers_are_unique_and_default_keys_parse() {
        let mut seen = std::collections::HashSet::new();
        for command in COMMANDS {
            assert!(seen.insert(command.id), "duplicate id {}", command.id);
            for keys in [command.mac_keys, command.other_keys] {
                for source in keys.split_whitespace() {
                    assert!(parse_keystroke(source).is_some(), "{} has unparsable keys {keys}", command.id);
                }
            }
        }
    }

    #[test]
    fn built_in_shortcuts_do_not_collide() {
        let mut seen = std::collections::HashMap::new();
        for command in COMMANDS {
            for keys in [command.mac_keys] {
                if keys.is_empty() {
                    continue;
                }
                if let Some(other) = seen.insert(keys, command.id) {
                    panic!("{} and {} share {keys}", other, command.id);
                }
            }
        }
    }

    #[test]
    fn shows_shortcuts_like_menus() {
        if cfg!(target_os = "macos") {
            assert_eq!(display_keys("alt-shift-cmd-f"), "⌥⇧⌘F");
            assert_eq!(display_keys("cmd-enter"), "⌘↩");
        }
    }

    #[test]
    fn records_only_keys_that_can_be_shortcuts() {
        let typed = parse_keystroke("cmd-shift-k").unwrap();
        assert_eq!(keys_from_keystroke(&typed).as_deref(), Some("shift-cmd-k"));
        assert_eq!(keys_from_keystroke(&parse_keystroke("k").unwrap()), None);
        assert_eq!(keys_from_keystroke(&parse_keystroke("f5").unwrap()).as_deref(), Some("f5"));
    }
}
