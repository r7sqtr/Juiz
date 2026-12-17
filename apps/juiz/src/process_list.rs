use std::time::Duration;

use juiz_core::server_activity::{self, ServerProcess};
use juiz_core::{DatabaseError, ErrorKind};
use juiz_store::SafeMode;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::commands::CloseWindow;
use crate::connections::appearance::{CONTROL_HEIGHT, SMALL_TEXT, TEXT, push_button, time_text};
use crate::i18n::{tr, trf};
use crate::runtime;
use crate::theme::{CODE_FONT, palette};
use crate::transfer::{production_band, system_red};
use crate::workspace::Workspace;

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const COLUMNS: [(&str, f32); 7] = [("ID", 70.), ("User", 90.), ("Host", 120.), ("Database", 100.), ("Command", 70.), ("Seconds", 60.), ("State", 110.)];
const QUERY_MIN_WIDTH: f32 = 200.;
const ROW_HEIGHT: f32 = 24.;
/// How the time of the last refresh is written, such as 3:04:05 PM. Translations give their own pattern.
const CLOCK_PATTERN: &str = "%-I:%M:%S %p";

/// The process list window, once it is open.
struct ProcessListWindowRef {
    window: AnyWindowHandle,
    view: WeakEntity<ProcessListView>,
}

impl Global for ProcessListWindowRef {}

/// Opens the running queries of a workspace's server in a window of their own. Only one is open at a time: while it
/// is, it comes forward and shows this workspace's server.
pub fn show(workspace: Entity<Workspace>, cx: &mut App) {
    let existing = cx.try_global::<ProcessListWindowRef>().map(|existing| (existing.window, existing.view.clone()));
    if let Some((window, view)) = existing
        && let Some(view) = view.upgrade()
    {
        view.update(cx, |view, cx| view.show_workspace(workspace.clone(), cx));
        if window.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1050.), px(520.)), cx))),
        window_min_size: Some(size(px(900.), px(420.))),
        kind: WindowKind::Dialog,
        is_minimizable: false,
        ..TitleBar::window_options()
    };
    if let Ok((window, view)) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| ProcessListView::new(workspace, window, cx))) {
        cx.set_global(ProcessListWindowRef { window, view: view.downgrade() });
    }
}

/// The server's client connections, with buttons to stop their statements or disconnect them.
pub struct ProcessListView {
    workspace: Entity<Workspace>,
    processes: Vec<ServerProcess>,
    own_id: Option<i64>,
    selection: Option<i64>,
    shows_idle: bool,
    refreshes_automatically: bool,
    error_message: Option<String>,
    last_refresh: Option<String>,
    refresh_task: Option<Task<()>>,
    focus: FocusHandle,
}

impl ProcessListView {
    fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self::showing(workspace, focus, cx)
    }

    /// A list of `workspace`'s server that refreshes itself, with nothing selected and idle connections hidden.
    fn showing(workspace: Entity<Workspace>, focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            workspace,
            processes: Vec::new(),
            own_id: None,
            selection: None,
            shows_idle: false,
            refreshes_automatically: true,
            error_message: None,
            last_refresh: None,
            refresh_task: None,
            focus,
        };
        view.schedule_refreshes(cx);
        view
    }

    /// Starts over on another workspace's server, as a newly opened list would.
    fn show_workspace(&mut self, workspace: Entity<Workspace>, cx: &mut Context<Self>) {
        if self.workspace == workspace {
            return;
        }
        *self = Self::showing(workspace, self.focus.clone(), cx);
        cx.notify();
    }

    fn schedule_refreshes(&mut self, cx: &mut Context<Self>) {
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(refreshing) = this.update(cx, |this, cx| this.refresh(cx)) else {
                    return;
                };
                refreshing.await;
                let keeps_going = this.update(cx, |this, _| this.refreshes_automatically).unwrap_or(false);
                if !keeps_going {
                    return;
                }
                cx.background_executor().timer(REFRESH_INTERVAL).await;
            }
        }));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let workspace = self.workspace.read(cx);
        let connection = workspace.connection().clone();
        let kind = workspace.kind();
        cx.spawn(async move |this, cx| {
            let loaded = runtime::spawn(async move {
                let own_id = connection.query_rows(server_activity::own_id_sql(kind)).await?.first().and_then(|row| row.first()).and_then(|value| value.text()).and_then(|text| text.parse::<i64>().ok());
                let processes = server_activity::processes(&connection.query_rows(server_activity::list_sql(kind)).await?);
                Ok::<_, DatabaseError>((processes, own_id))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                match loaded {
                    Some(Ok((processes, own_id))) => {
                        this.processes = processes;
                        this.own_id = own_id;
                        this.error_message = None;
                        this.last_refresh = Some(clock_time());
                    }
                    Some(Err(error)) => this.error_message = Some(error.to_string()),
                    None => {}
                }
                cx.notify();
            });
        })
    }

    fn shown(&self) -> Vec<&ServerProcess> {
        self.processes.iter().filter(|process| self.shows_idle || !process.is_idle() || Some(process.id) == self.own_id).collect()
    }

    fn can_stop(&self, cx: &App) -> bool {
        let selected = self.selection.filter(|id| self.processes.iter().any(|process| process.id == *id));
        selected.is_some() && selected != self.own_id && self.workspace.read(cx).safe_mode() != SafeMode::ReadOnly
    }

    fn ask_to_stop(&mut self, terminate: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selection else {
            return;
        };
        let (message, detail, action) = if terminate {
            (trf("Disconnect connection %lld?", &[&id]), tr("Its open transaction is rolled back."), tr("Disconnect"))
        } else {
            (trf("Stop the query of connection %lld?", &[&id]), tr("The statement fails with an error; its transaction stays open."), tr("Stop Query"))
        };
        let workspace = self.workspace.read(cx);
        let (profile, database) = (workspace.profile().clone(), workspace.database_name());
        let answer = if profile.is_production {
            crate::confirm::confirm_production_action(message, &detail, action, &profile, &database, window.window_handle(), cx)
        } else {
            let answer = window.prompt(PromptLevel::Warning, &message, Some(&detail), &[PromptButton::Ok(action), PromptButton::Cancel(tr("Cancel"))], cx);
            cx.background_executor().spawn(async move { answer.await == Ok(0) })
        };
        cx.spawn(async move |this, cx| {
            if !answer.await {
                return;
            }
            let Ok(stopping) = this.update(cx, |this, cx| this.stop(id, terminate, cx)) else {
                return;
            };
            stopping.await;
        })
        .detach();
    }

    fn stop(&mut self, id: i64, terminate: bool, cx: &mut Context<Self>) -> Task<()> {
        let workspace = self.workspace.read(cx);
        if workspace.safe_mode() == SafeMode::ReadOnly {
            self.error_message = Some(tr("Not stopped: this connection is read-only (safe mode).").to_string());
            cx.notify();
            return Task::ready(());
        }
        let kind = workspace.kind();
        let connection = workspace.connection().clone();
        let sql = if terminate { server_activity::terminate_sql(kind, id) } else { server_activity::cancel_sql(kind, id) };
        cx.spawn(async move |this, cx| {
            let outcome = runtime::spawn(async move { connection.execute(&sql).await }).await;
            let refreshing = this.update(cx, |this, cx| {
                this.error_message = match outcome {
                    Some(Err(error)) if error.kind != ErrorKind::Cancelled => Some(error.to_string()),
                    _ => None,
                };
                this.refresh(cx)
            });
            if let Ok(refreshing) = refreshing {
                refreshing.await;
            }
        })
    }

    fn header_row(&self, cx: &App) -> impl IntoElement {
        let colors = palette(cx);
        div()
            .flex()
            .flex_none()
            .h(px(ROW_HEIGHT))
            .items_center()
            .border_b_1()
            .border_color(colors.separator)
            .text_size(SMALL_TEXT)
            .text_color(colors.secondary)
            .children(COLUMNS.iter().map(|(title, width)| div().w(px(*width)).px(px(6.)).flex_none().whitespace_nowrap().overflow_hidden().child(tr(title))))
            .child(div().flex_1().min_w(px(QUERY_MIN_WIDTH)).px(px(6.)).child(tr("Query")))
    }

    fn process_row(&self, index: usize, process: &ServerProcess, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let id = process.id;
        let is_selected = self.selection == Some(id);
        let is_own = Some(id) == self.own_id;
        let id_text = if is_own { format!("{id} ★") } else { id.to_string() };
        let cells = [
            process.user.clone(),
            process.host.clone(),
            process.database.clone(),
            process.command.clone(),
            process.seconds.map(|seconds| seconds.to_string()).unwrap_or_default(),
            process.state.clone(),
        ];
        let cell = |width: f32| div().w(px(width)).px(px(6.)).flex_none().overflow_hidden().whitespace_nowrap().text_ellipsis();
        let query = process.query.clone();
        div()
            .id(("process", id as u64))
            .flex()
            .h(px(ROW_HEIGHT))
            .items_center()
            .text_size(TEXT)
            .when(index % 2 == 1 && !is_selected, |row| row.bg(colors.hover))
            .when(is_selected, |row| row.bg(colors.accent).text_color(gpui_kit::white()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selection = Some(id);
                cx.notify();
            }))
            .child(
                cell(COLUMNS[0].1)
                    .id(("process-id", id as u64))
                    .child(id_text)
                    .when(is_own, |cell| cell.tooltip(|window, cx| tooltip::Tooltip::new(tr("The connection Juiz uses to read this list")).build(window, cx))),
            )
            .children(cells.into_iter().zip(COLUMNS.iter().skip(1)).map(|(text, (_, width))| cell(*width).child(text)))
            .child(
                div()
                    .id(("process-query", id as u64))
                    .flex_1()
                    .min_w(px(QUERY_MIN_WIDTH))
                    .px(px(6.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(CODE_FONT)
                    .child(process.query.replace('\n', " "))
                    .when(!query.is_empty(), |cell| cell.tooltip(move |window, cx| tooltip::Tooltip::new(query.clone()).build(window, cx))),
            )
            .into_any_element()
    }
}

/// The time now on the computer's clock, such as 3:04:05 PM.
fn clock_time() -> String {
    time_text(chrono::Local::now().timestamp(), &tr(CLOCK_PATTERN), &chrono::Local).unwrap_or_default()
}

impl Render for ProcessListView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let (profile_name, is_production, read_only) = {
            let workspace = self.workspace.read(cx);
            (workspace.profile().name.clone(), workspace.profile().is_production, workspace.safe_mode() == SafeMode::ReadOnly)
        };
        let can_stop = self.can_stop(cx);
        let shown: Vec<ServerProcess> = self.shown().into_iter().cloned().collect();
        let rows: Vec<AnyElement> = shown.iter().enumerate().map(|(index, process)| self.process_row(index, process, cx)).collect();
        div()
            .track_focus(&self.focus)
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    window.remove_window();
                    cx.stop_propagation();
                }
            })
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.window)
            .text_color(colors.label)
            .text_size(TEXT)
            .children(production_band(is_production, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(px(10.))
                    .p(px(20.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_none().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("Running Queries")))
                            .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().text_color(colors.secondary).child(profile_name))
                            .child(Checkbox::new("show-idle").label(tr("Show idle connections")).text_size(TEXT).checked(self.shows_idle).on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.shows_idle = *checked;
                                cx.notify();
                            })))
                            .child(Checkbox::new("auto-refresh").label(tr("Refresh every 2 seconds")).text_size(TEXT).checked(self.refreshes_automatically).on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.refreshes_automatically = *checked;
                                if *checked {
                                    this.schedule_refreshes(cx);
                                }
                                cx.notify();
                            })))
                            .child(push_button("refresh").w(px(30.)).px(px(0.)).icon(IconName::RefreshCw).tooltip(tr("Refresh now")).on_click(cx.listener(|this, _, _, cx| this.refresh(cx).detach()))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .bg(colors.content)
                            .overflow_hidden()
                            .child(self.header_row(cx))
                            .child(div().id("process-rows").flex_1().min_h_0().overflow_y_scroll().children(rows)),
                    )
                    .when_some(self.error_message.clone(), |view, error| {
                        view.child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(6.))
                                .text_size(SMALL_TEXT)
                                .text_color(system_red(cx))
                                .child(Icon::new(IconName::TriangleAlert).size(px(13.)).mt(px(1.)))
                                .child(div().flex_1().min_w_0().line_clamp(3).child(error)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_h(CONTROL_HEIGHT)
                            .child(div().flex_1().min_w_0().text_size(SMALL_TEXT).text_color(colors.secondary).child(if read_only {
                                tr("This connection is read-only, so queries cannot be stopped from here.")
                            } else {
                                self.last_refresh.as_ref().map(|time| trf("Updated %@", &[time])).unwrap_or_default()
                            }))
                            .child(
                                push_button("stop-query")
                                    .label(tr("Stop Query"))
                                    .disabled(!can_stop)
                                    .tooltip(tr("Stops the statement; the connection stays open"))
                                    .on_click(cx.listener(|this, _, window, cx| this.ask_to_stop(false, window, cx))),
                            )
                            .child(
                                push_button("disconnect-session")
                                    .label(tr("Disconnect Session"))
                                    .disabled(!can_stop)
                                    .tooltip(tr("Closes the connection and rolls back its open transaction"))
                                    .on_click(cx.listener(|this, _, window, cx| this.ask_to_stop(true, window, cx))),
                            )
                            .child(push_button("close").label(tr("Close")).on_click(|_, window, _| window.remove_window())),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::{FixedOffset, Utc};

    use super::CLOCK_PATTERN;
    use crate::connections::appearance::time_text;

    #[test]
    fn refresh_times_read_as_the_local_clock() {
        let tokyo = FixedOffset::east_opt(9 * 3600).expect("a valid offset");
        assert_eq!(time_text(1_700_000_000, CLOCK_PATTERN, &Utc).as_deref(), Some("10:13:20 PM"));
        assert_eq!(time_text(1_700_000_000, CLOCK_PATTERN, &tokyo).as_deref(), Some("7:13:20 AM"));
        let japanese: HashMap<String, String> = serde_json::from_str(include_str!("../assets/i18n/ja.json")).expect("ja.json");
        let pattern = japanese.get(CLOCK_PATTERN).expect("a Japanese pattern");
        assert_eq!(time_text(1_700_000_000, pattern, &tokyo).as_deref(), Some("7:13:20"));
    }
}
