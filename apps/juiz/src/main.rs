//! Juiz: a desktop client for MySQL, MariaDB and PostgreSQL.

#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod app_icon;
mod app_state;
mod assets;
mod commands;
mod confirm;
mod connection_pill;
mod connections;
mod coordinator;
mod crash_log;
mod grid;
mod i18n;
mod inspector;
mod notifier;
mod process_list;
mod query;
mod runtime;
mod settings;
mod settings_window;
mod shell;
mod sidebar;
#[cfg(feature = "snapshot")]
mod snapshot;
mod sql_editor;
mod table_editor;
mod table_view;
mod theme;
mod trace;
mod transfer;
mod vim;
mod workspace;
mod workspace_view;

use crate::app_state::AppState;
use crate::commands::{About, EditConnection, HideApp, Minimize, NewConnection, Quit, ShowConnections, ShowEditorSettings, ShowSettings};
use crate::settings::Settings;

/// Shows the standard About panel.
#[cfg(target_os = "macos")]
fn show_about(_: &mut gpui_kit::App) {
    if let Some(marker) = objc2::MainThreadMarker::new() {
        objc2_app_kit::NSApplication::sharedApplication(marker).orderFrontStandardAboutPanel(None);
    }
}

/// Shows Juiz's name and version.
#[cfg(not(target_os = "macos"))]
fn show_about(cx: &mut gpui_kit::App) {
    let Some(window) = cx.active_window().or_else(|| shell::main_window_handle(cx)) else {
        return;
    };
    let message = gpui_kit::SharedString::from(format!("Juiz {}", env!("CARGO_PKG_VERSION")));
    coordinator::prompt(window, gpui_kit::PromptLevel::Info, message, None, vec![gpui_kit::PromptButton::Ok(i18n::tr("OK"))], cx).detach();
}

/// Quits, after asking when uncommitted edits would be lost.
fn quit(cx: &mut gpui_kit::App) {
    let pending = shell::pending_change_count(cx);
    let window = shell::main_window_handle(cx);
    let (Some(window), true) = (window, pending > 0) else {
        cx.quit();
        return;
    };
    let answer = coordinator::prompt(
        window,
        gpui_kit::PromptLevel::Warning,
        i18n::trf("Quit and discard uncommitted changes (%lld)?", &[&pending]),
        Some(i18n::tr("Edits that have not been committed are lost when Juiz quits.").to_string()),
        vec![gpui_kit::PromptButton::Ok(i18n::tr("Discard and Quit")), gpui_kit::PromptButton::Cancel(i18n::tr("Cancel"))],
        cx,
    );
    cx.spawn(async move |cx| {
        if answer.await == Some(0) {
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

fn main() {
    trace::start();
    crash_log::install();
    let application = gpui_kit::application().with_assets(assets::Assets);
    trace::mark("application created");
    application.run(|cx| {
        trace::mark("application running");
        theme::init_components(cx);
        trace::mark("components initialized");
        app_icon::install();
        trace::mark("app icon set");
        #[cfg(feature = "snapshot")]
        let snapshot_directory = snapshot::directory();
        #[cfg(feature = "snapshot")]
        match &snapshot_directory {
            Some(directory) => snapshot::prepare(directory, cx),
            None => AppState::install(cx),
        }
        #[cfg(not(feature = "snapshot"))]
        AppState::install(cx);
        trace::mark("app state ready");
        Settings::install(AppState::get(cx).data_directory.join("settings.json"), cx);
        trace::mark("settings read");
        theme::install(cx);
        trace::mark("themes installed");
        commands::install(cx);
        trace::mark("menus and keys installed");
        cx.set_quit_mode(gpui_kit::QuitMode::LastWindowClosed);
        cx.on_action(|_: &Quit, cx| quit(cx));
        cx.on_action(|_: &About, cx| show_about(cx));
        cx.on_app_quit(|cx| {
            let closing = shell::close_everything(cx);
            async move {
                for task in closing {
                    task.await;
                }
            }
        })
        .detach();
        cx.on_action(|_: &HideApp, cx| cx.hide());
        cx.on_action(|_: &ShowSettings, cx| settings_window::show_settings(cx));
        cx.on_action(|_: &ShowEditorSettings, cx| settings_window::show_settings_tab(1, cx));
        cx.on_action(|_: &ShowConnections, cx| connections::show_list(cx));
        cx.on_action(|_: &NewConnection, cx| connections::new_connection(cx));
        cx.on_action(|_: &EditConnection, cx| {
            if let Some(profile_id) = shell::active_profile_id(cx) {
                connections::edit_connection(profile_id, cx);
            }
        });
        cx.on_action(|_: &Minimize, cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, _| window.minimize_window());
            }
        });
        notifier::start(cx);
        trace::mark("dock badge timer started");
        connections::show_list(cx);
        trace::mark("connection list opened");
        #[cfg(feature = "snapshot")]
        if let Some(directory) = snapshot_directory {
            snapshot::run(directory, cx);
        }
        cx.activate(true);
        trace::mark("app activated");
    });
}
