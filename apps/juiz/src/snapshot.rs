//! Development aid: with the `snapshot` feature and `JUIZ_SNAPSHOT=<directory>`, the app connects to the docker
//! test database, walks through its main screens and writes each window to a PNG file, then quits. It keeps its
//! data in a temporary directory and its passwords in memory, so nothing of the user's is read or changed.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use juiz_core::{DatabaseKind, SchemaObjectKind};
use juiz_store::{ConnectionProfile, ConnectionTag, InMemoryPasswordStore, PasswordStore, TagColor};
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::commands::ToggleInspector;
use crate::settings::{Appearance, Settings};
use crate::workspace::{CenterView, Workspace};
use crate::workspace_view::WorkspaceView;

/// A saved connection to another computer without TLS. Nothing connects to it.
const EXPOSED_CONNECTION: &str = "Unencrypted";

/// Where to write the images, when snapshot mode is on.
pub fn directory() -> Option<PathBuf> {
    std::env::var_os("JUIZ_SNAPSHOT").map(PathBuf::from)
}

fn test_password() -> Option<String> {
    let path = std::env::var_os("JUIZ_TEST_DB_PASSWORD_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docker/secrets/test-db-password")));
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string())
}

fn profile(name: &str, kind: DatabaseKind, port: u16, color: TagColor, production: bool) -> ConnectionProfile {
    let mut profile = ConnectionProfile::new(name, kind, "127.0.0.1", "juiz");
    profile.port = port;
    profile.database = Some("juiz_test".into());
    profile.tag = Some(ConnectionTag::new(if production { "production" } else { "local" }, color));
    profile.is_production = production;
    profile
}

/// Sets up a temporary data directory with test connections and in-memory passwords. Call before anything reads the app state.
pub fn prepare(directory: &PathBuf, cx: &mut App) {
    let _ = std::fs::create_dir_all(directory);
    let data = std::env::temp_dir().join(format!("juiz-snapshot-{}", std::process::id()));
    let passwords: Arc<dyn PasswordStore> = Arc::new(InMemoryPasswordStore::new());
    let mut exposed = profile(EXPOSED_CONNECTION, DatabaseKind::MySql, 3306, TagColor::Red, true);
    exposed.host = "db.example.com".into();
    let profiles = vec![
        profile("MySQL test", DatabaseKind::MySql, 33084, TagColor::Green, false),
        profile("PostgreSQL test", DatabaseKind::PostgreSql, 54318, TagColor::Blue, false),
        profile("MariaDB test", DatabaseKind::MySql, 33114, TagColor::Red, true),
        exposed,
    ];
    let password = test_password();
    for profile in &profiles {
        let _ = passwords.set_database_password(password.as_deref(), profile.id);
    }
    AppState::install_with(data.clone(), passwords, cx);
    if let Err(error) = AppState::get(cx).connection_store.save(&profiles) {
        eprintln!("snapshot: could not save the test connections: {error}");
    }
}

/// Renders every open window to `<directory>/<step>-<index>.png`.
fn capture_all(step: &str, directory: &PathBuf, cx: &mut App) {
    for (index, window) in cx.windows().into_iter().enumerate() {
        let path = directory.join(format!("{step}-{index}.png"));
        let rendered = window.update(cx, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.render_to_image()
        });
        match rendered {
            Ok(Ok(image)) => match image.save(&path) {
                Ok(()) => eprintln!("snapshot: wrote {}", path.display()),
                Err(error) => eprintln!("snapshot: could not write {}: {error}", path.display()),
            },
            Ok(Err(error)) => eprintln!("snapshot: could not render window {index}: {error}"),
            Err(error) => eprintln!("snapshot: no window {index}: {error}"),
        }
    }
}

/// Draws the windows once so that opening dialogs start to move, waits until they have arrived, then captures.
async fn capture(step: &str, directory: &PathBuf, cx: &mut AsyncApp) {
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
    });
    cx.background_executor().timer(Duration::from_millis(700)).await;
    cx.update(|cx| capture_all(step, directory, cx));
}

fn close_windows_except_main(cx: &mut App) {
    let main = crate::shell::main_window_handle(cx);
    for window in cx.windows() {
        if Some(window) != main {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    }
}

/// The main window and the workspace on screen, when there is one.
fn workspace_on_screen(cx: &mut AsyncApp) -> Option<(AnyWindowHandle, Entity<WorkspaceView>, Entity<Workspace>)> {
    cx.update(|cx| {
        let (window, view) = crate::shell::active_view_for_snapshot(cx)?;
        let workspace = view.read(cx).workspace().clone();
        Some((window, view, workspace))
    })
}

fn set_center(workspace: &Entity<Workspace>, center: CenterView, structure: bool, cx: &mut AsyncApp) {
    cx.update(|cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.center = center;
            if structure {
                workspace.show_structure(cx);
            } else {
                workspace.show_data(cx);
            }
            cx.notify();
        })
    });
}

fn close_dialogs(window: AnyWindowHandle, cx: &mut AsyncApp) {
    let _ = cx.update(|cx| window.update(cx, |_, window, cx| window.close_all_dialogs(cx)));
}

/// Captures every screen in the current appearance, naming the files `<prefix>-<step>`.
async fn capture_screens(prefix: &str, directory: &PathBuf, cx: &mut AsyncApp) {
    let pause = |cx: &mut AsyncApp, millis| cx.background_executor().timer(Duration::from_millis(millis));
    let step = |name: &str| format!("{prefix}-{name}");
    pause(cx, 1200).await;
    capture(&step("01-connections"), directory, cx).await;

    cx.update(crate::connections::new_connection);
    pause(cx, 1200).await;
    capture(&step("02-connection-form"), directory, cx).await;
    cx.update(close_windows_except_main);
    pause(cx, 500).await;

    let Some((window, view, workspace)) = workspace_on_screen(cx) else {
        eprintln!("snapshot: no workspace on screen");
        return;
    };
    set_center(&workspace, CenterView::Table, false, cx);
    pause(cx, 1200).await;
    capture(&step("03-table"), directory, cx).await;

    let _ = cx.update(|cx| window.update(cx, |_, window, cx| window.dispatch_action(Box::new(ToggleInspector), cx)));
    pause(cx, 800).await;
    capture(&step("04-inspector"), directory, cx).await;
    let _ = cx.update(|cx| window.update(cx, |_, window, cx| window.dispatch_action(Box::new(ToggleInspector), cx)));

    set_center(&workspace, CenterView::Table, true, cx);
    pause(cx, 1500).await;
    capture(&step("05-structure"), directory, cx).await;
    set_center(&workspace, CenterView::Table, false, cx);

    let name = cx.update(|cx| workspace.read(cx).opened_object().map(|object| object.name.clone())).unwrap_or_else(|| "dual".into());
    let sql = format!("SELECT *\nFROM {name}\nLIMIT 100;\n\nSELECT COUNT(*) FROM {name};");
    let _ = cx.update(|cx| window.update(cx, |_, window, cx| view.update(cx, |view, cx| view.run_sql(&sql, window, cx))));
    pause(cx, 3000).await;
    capture(&step("06-sql"), directory, cx).await;
    set_center(&workspace, CenterView::Table, false, cx);
    pause(cx, 500).await;

    if let Some(object) = cx.update(|cx| workspace.read(cx).opened_object().cloned()) {
        let exporting = workspace.clone();
        let _ = cx.update(|cx| window.update(cx, |_, window, cx| crate::transfer::show_export(exporting, crate::transfer::ExportSource::Table(object), window, cx)));
        pause(cx, 2500).await;
        capture(&step("07-export"), directory, cx).await;
        close_dialogs(window, cx);
        pause(cx, 1000).await;
    }

    let restoring = workspace.clone();
    let _ = cx.update(|cx| window.update(cx, |_, window, cx| crate::transfer::show_dump_restore(restoring, true, window, cx)));
    pause(cx, 3000).await;
    capture(&step("08-restore"), directory, cx).await;
    close_dialogs(window, cx);
    pause(cx, 500).await;

    cx.update(crate::settings_window::show_settings);
    pause(cx, 1200).await;
    capture(&step("09-settings"), directory, cx).await;
    cx.update(close_windows_except_main);

    let listing = workspace.clone();
    cx.update(|cx| crate::process_list::show(listing, cx));
    pause(cx, 2500).await;
    capture(&step("10-process-list"), directory, cx).await;
    cx.update(close_windows_except_main);
    pause(cx, 500).await;

    let saved = cx.update(|cx| AppState::get(cx).connection_store.load()).unwrap_or_default();
    let Some(production) = saved.into_iter().find(|profile| profile.name == EXPOSED_CONNECTION) else {
        eprintln!("snapshot: no connection named {EXPOSED_CONNECTION}");
        return;
    };
    let statements: Vec<String> = (1..=40).map(|id| format!("UPDATE people SET name = 'name {id}', note = NULL WHERE id = {id}")).collect();
    cx.update(|cx| crate::confirm::confirm_writes(&statements, &production, "juiz_test", window, cx).detach());
    pause(cx, 1200).await;
    capture(&step("11-confirm-writes"), directory, cx).await;
    close_dialogs(window, cx);
    pause(cx, 500).await;

    cx.update(|cx| crate::connections::edit_connection(production.id, cx));
    pause(cx, 1200).await;
    capture(&step("12-exposed-connection"), directory, cx).await;
    cx.update(close_windows_except_main);
    pause(cx, 500).await;
}

/// Connects to the first test connection, opens its first table, captures every screen in Juiz's light and dark
/// themes, then in every other theme with the files named `<light|dark>-<theme>-<step>`, then in Juiz's light theme
/// with the windows 80% opaque and blurred, named `light-translucent-<step>`, and quits. With `JUIZ_SNAPSHOT_QUICK` set, only Juiz's own two themes are captured.
pub fn run(directory: PathBuf, cx: &mut App) {
    Settings::update(cx, |settings| settings.appearance = Appearance::Light);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(1500)).await;
        let first = cx.update(|cx| AppState::get(cx).connection_store.load().ok().and_then(|profiles| profiles.into_iter().next()));
        let list = cx.update(|cx| cx.windows().into_iter().next());
        if let (Some(profile), Some(list)) = (first, list) {
            let _ = cx.update(|cx| list.update(cx, |_, window, cx| crate::coordinator::connect(profile, window, cx)));
        }
        cx.background_executor().timer(Duration::from_millis(5000)).await;
        if let Some((_, _, workspace)) = workspace_on_screen(cx) {
            cx.update(|cx| {
                let id = workspace.read(cx).objects().iter().find(|object| object.kind == SchemaObjectKind::Table).map(|object| object.id());
                if let Some(id) = id {
                    workspace.update(cx, |workspace, cx| workspace.open_object(id, cx));
                }
            });
        }
        cx.background_executor().timer(Duration::from_millis(3000)).await;

        capture_screens("light", &directory, cx).await;
        cx.update(|cx| Settings::update(cx, |settings| settings.appearance = Appearance::Dark));
        capture_screens("dark", &directory, cx).await;
        if std::env::var_os("JUIZ_SNAPSHOT_QUICK").is_some() {
            eprintln!("snapshot: done");
            cx.update(|cx| cx.quit());
            return;
        }
        for theme in [false, true].into_iter().flat_map(crate::theme::themes).filter(|theme| theme.id != crate::theme::DEFAULT_THEME) {
            let mode = if theme.dark { "dark" } else { "light" };
            cx.update(|cx| {
                Settings::update(cx, |settings| {
                    if theme.dark {
                        settings.appearance = Appearance::Dark;
                        settings.dark_theme = theme.id.into();
                    } else {
                        settings.appearance = Appearance::Light;
                        settings.light_theme = theme.id.into();
                    }
                })
            });
            capture_screens(&format!("{mode}-{}", theme.id), &directory, cx).await;
        }
        cx.update(|cx| {
            Settings::update(cx, |settings| {
                settings.appearance = Appearance::Light;
                settings.light_theme = crate::theme::DEFAULT_THEME.into();
                settings.window_opacity = 0.8;
                settings.window_blur = true;
            })
        });
        capture_screens("light-translucent", &directory, cx).await;

        eprintln!("snapshot: done");
        cx.update(|cx| cx.quit());
    })
    .detach();
}
