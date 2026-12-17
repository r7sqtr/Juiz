//! The connection list window and the connection form, with the saved connections they show.

pub mod appearance;
mod draft_edit;
mod form;
mod library;
mod list;

use std::collections::HashSet;

use juiz_store::{ConnectionDraft, ConnectionProfile};
use gpui_kit::component::TitleBar;
use gpui_kit::*;
use uuid::Uuid;

use crate::app_state::AppState;
use crate::i18n::tr;
use form::ConnectionForm;
use library::{ConnectionLibrary, now_seconds};
use list::ConnectionListView;

/// What the connection library tells its views besides that it changed.
pub enum LibraryEvent {
    /// A connection was saved from the form.
    Saved(Uuid),
}

impl EventEmitter<LibraryEvent> for ConnectionLibrary {}

struct LibraryHandle(Entity<ConnectionLibrary>);

impl Global for LibraryHandle {}

struct ListWindowRef {
    window: AnyWindowHandle,
    view: WeakEntity<ConnectionListView>,
}

impl Global for ListWindowRef {}

struct FormWindowRef {
    window: AnyWindowHandle,
    view: WeakEntity<ConnectionForm>,
}

impl Global for FormWindowRef {}

/// Connections deleted since Juiz started. Their workspaces may still be open, and must not save their SQL again.
#[derive(Default)]
struct DeletedConnections(HashSet<Uuid>);

impl Global for DeletedConnections {}

/// Whether the connection was deleted while Juiz was running.
pub fn is_deleted(profile_id: Uuid, cx: &App) -> bool {
    cx.try_global::<DeletedConnections>().is_some_and(|deleted| deleted.0.contains(&profile_id))
}

/// The saved connections, read from disk on first use.
fn library(cx: &mut App) -> Entity<ConnectionLibrary> {
    if let Some(handle) = cx.try_global::<LibraryHandle>() {
        return handle.0.clone();
    }
    let state = AppState::get(cx);
    let store = state.connection_store.clone();
    let passwords = state.passwords.clone();
    let traces = library::ConnectionTraces { history: state.history.clone(), tabs: state.tabs.clone(), pins: state.pins.clone(), layouts: state.layouts.clone() };
    let memory = state.data_directory.join("connection-list.json");
    let entity = cx.new(|_| ConnectionLibrary::open(store, passwords, traces, memory));
    crate::trace::mark("connection library read");
    cx.set_global(LibraryHandle(entity.clone()));
    entity
}

/// The connection list window, opened when it is not open.
fn list_window(cx: &mut App) -> Option<AnyWindowHandle> {
    if let Some(existing) = cx.try_global::<ListWindowRef>()
        && existing.view.upgrade().is_some()
    {
        return Some(existing.window);
    }
    let library = library(cx);
    let options = ConnectionListView::window_options(cx);
    let (window, view) = gpui_kit::open_window(options, cx, |window, cx| {
        crate::trace::mark("connection list window created");
        let view = cx.new(|cx| ConnectionListView::new(library, window, cx));
        crate::trace::mark("connection list view built");
        view
    })
    .ok()?;
    cx.set_global(ListWindowRef { window, view: view.downgrade() });
    crate::trace::mark_next_frame(window, "connection list drawn", cx);
    Some(window)
}

/// Opens the connection list window, or brings it forward.
pub fn show_list(cx: &mut App) {
    if let Some(window) = list_window(cx) {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
}

/// Closes the connection list window, unless a connection form is open, so its frame buffers are freed once a
/// workspace is on screen. The list opens again from the Window menu or when the last workspace closes.
pub fn close_list(cx: &mut App) {
    if cx.try_global::<FormWindowRef>().is_some_and(|form| form.view.upgrade().is_some()) {
        return;
    }
    let Some(list) = cx.try_global::<ListWindowRef>().filter(|list| list.view.upgrade().is_some()).map(|list| list.window) else {
        return;
    };
    cx.defer(move |cx| {
        let _ = list.update(cx, |_, window, _| window.remove_window());
    });
}

/// Opens the form for a new connection.
pub fn new_connection(cx: &mut App) {
    open_form(ConnectionDraft::default(), true, cx);
}

/// Opens the form for a saved connection, with its saved passwords. Does nothing for an unknown id.
pub fn edit_connection(profile_id: Uuid, cx: &mut App) {
    let library = library(cx);
    match library.read(cx).draft(profile_id) {
        Ok(Some(draft)) => open_form(draft, false, cx),
        Ok(None) => {}
        Err(error) => {
            if let Some(window) = cx.active_window().or_else(|| list_window(cx)) {
                crate::coordinator::show_error(window, tr("Could not open the connection settings."), error.message(), cx);
            }
        }
    }
}

/// Remembers that a workspace opened for the profile now, with the server version it reported, for "Recent" and
/// the list's details.
pub fn record_connection(profile_id: Uuid, server_version: &str, cx: &mut App) {
    let library = library(cx);
    let result = library.update(cx, |library, cx| {
        let result = library.record_connection(profile_id, server_version, now_seconds());
        cx.notify();
        result
    });
    if let Err(error) = result {
        eprintln!("Could not remember the connection to {profile_id}: {error}");
    }
}

/// Connects from the connection list window, where host key questions and errors are shown.
fn connect_from_list(profile: ConnectionProfile, cx: &mut App) {
    if let Some(window) = list_window(cx) {
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| crate::coordinator::connect(profile, window, cx));
        });
    }
}

/// Opens the form as a sheet on the frontmost window (a separate dialog window where there are no sheets).
/// Only one form is open at a time; while one is open it is brought forward instead.
fn open_form(draft: ConnectionDraft, is_new: bool, cx: &mut App) {
    if let Some(existing) = cx.try_global::<FormWindowRef>()
        && existing.view.upgrade().is_some()
    {
        let window = existing.window;
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let library = library(cx);
    let (width, height) = form::FORM_SIZE;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(width), px(height)), cx))),
        kind: WindowKind::Dialog,
        is_resizable: false,
        is_minimizable: false,
        ..TitleBar::window_options()
    };
    if let Ok((window, view)) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| ConnectionForm::new(library, draft, is_new, window, cx))) {
        cx.set_global(FormWindowRef { window, view: view.downgrade() });
    }
}
