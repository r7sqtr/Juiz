//! Exporting rows to files, importing CSV and TSV files into the open table, and dumping databases to plain SQL
//! files and restoring them, each in a sheet over the workspace's window.

mod dump_restore;
mod export;
mod import;

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use juiz_core::DatabaseError;
use juiz_session::dump::{DumpError, UnsupportedFile};
use juiz_store::TagColor;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::*;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::Notify;

use crate::connections::appearance::{CONTROL_HEIGHT, SMALL_TEXT, TEXT, default_button, group_box, help_text, push_button};
use crate::i18n::{tr, trf};
use crate::runtime;
use crate::settings::Settings;
use crate::shell::chrome::{Trigger, button_ring, up_down_chevrons};
use crate::theme::{is_dark, palette, tag_tone};
use crate::workspace::Workspace;

pub use dump_restore::show_dump_restore;
pub use export::{ExportSource, show_export};
pub use import::show_import;

const TICK: Duration = Duration::from_millis(250);
/// The height of the red band across the top of a sheet or window on a production connection.
pub(crate) const PRODUCTION_BAND: Pixels = px(3.);

/// Where a sheet's transfer stands.
#[derive(Clone, Debug, PartialEq)]
enum Phase {
    Setup,
    Running(SharedString),
    /// Done, with the message and the file written, if any.
    Finished(SharedString, Option<PathBuf>),
    Failed(SharedString),
}

impl Phase {
    fn is_setup(&self) -> bool {
        matches!(self, Phase::Setup)
    }

    fn is_running(&self) -> bool {
        matches!(self, Phase::Running(_))
    }
}

/// Why an export or import did not finish.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TransferError {
    /// The user stopped it or declined to run it.
    Stopped,
    Failed(String),
}

impl TransferError {
    fn message(&self) -> SharedString {
        match self {
            TransferError::Stopped => tr("Cancelled."),
            TransferError::Failed(message) => tr(message),
        }
    }

    fn unexpected() -> Self {
        TransferError::Failed(tr("The transfer stopped unexpectedly.").to_string())
    }
}

impl From<std::io::Error> for TransferError {
    fn from(error: std::io::Error) -> Self {
        TransferError::Failed(error.to_string())
    }
}

impl From<DatabaseError> for TransferError {
    fn from(error: DatabaseError) -> Self {
        TransferError::Failed(error.to_string())
    }
}

/// Asks work running on the database runtime to stop.
#[derive(Clone, Default)]
struct StopSignal {
    stopped: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl StopSignal {
    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    async fn stopped(&self) {
        loop {
            let notified = self.notify.notified();
            if self.is_stopped() {
                return;
            }
            notified.await;
        }
    }
}

/// A sheet's answers to Return and Escape.
trait Sheet: Render {
    /// Return: runs the default action. Returns whether the sheet closes.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool;

    /// Escape: stops running work, or closes the sheet. Returns whether the sheet closes.
    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool;
}

/// Shows `view` as a modal sheet over `window`, with the red band across its top edge on a production
/// connection. The view renders everything, buttons included, so it updates on its own notifications.
fn present<V: Sheet>(view: Entity<V>, width: f32, is_production: bool, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let colors = palette(cx);
        let confirming = view.clone();
        let dismissing = view.clone();
        dialog
            .w(px(width))
            .px(px(0.))
            .pt(px(0.))
            .pb(px(0.))
            .rounded(px(10.))
            .bg(colors.window)
            .when(is_production, |dialog| dialog.border_0().border_t(PRODUCTION_BAND).border_color(colors.production_band))
            .close_button(false)
            .overlay_closable(false)
            .on_ok(move |_, window, cx| confirming.update(cx, |view, cx| view.confirm(window, cx)))
            .on_cancel(move |_, window, cx| dismissing.update(cx, |view, cx| view.dismiss(window, cx)))
            .child(view.clone())
    });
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

/// Redraws the sheet while its work runs, for counts and times.
fn tick_while_running<V: Sheet>(cx: &mut Context<V>, is_running: fn(&V) -> bool) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            let Ok(running) = this.update(cx, |this, cx| {
                cx.notify();
                is_running(this)
            }) else {
                return;
            };
            if !running {
                return;
            }
        }
    })
}

/// Marks the workspace as running a transfer, for the Dock badge, and returns when it started.
fn begin_transfer(workspace: &WeakEntity<Workspace>, cx: &mut AsyncApp) -> Instant {
    let started_at = Instant::now();
    let _ = workspace.update(cx, |workspace, cx| {
        workspace.transfer_started_at = Some(started_at);
        cx.notify();
    });
    started_at
}

/// Ends a transfer and, unless the user stopped it, sends the completion notification: the title, the
/// connection name and counts, never SQL or values.
fn end_transfer(workspace: &WeakEntity<Workspace>, started_at: Instant, report: Option<(SharedString, Vec<String>)>, cx: &mut AsyncApp) {
    let _ = workspace.update(cx, |workspace, cx| {
        workspace.transfer_started_at = None;
        cx.notify();
        if let Some((title, details)) = report {
            let details = std::iter::once(workspace.profile().name.clone()).chain(details).collect();
            crate::notifier::finished(workspace.id(), title.to_string(), details, started_at, cx);
        }
    });
}

/// Runs blocking file or parsing work on the runtime's blocking threads. `None` when it panicked.
async fn run_blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    runtime::spawn(async move { tokio::task::spawn_blocking(work).await.ok() }).await.flatten()
}

/// Where save panels open: the folder of the file last chosen in an export, dump, restore or import, as macOS save
/// panels open where the last one was left.
fn default_directory(cx: &App) -> PathBuf {
    save_directory(Settings::get(cx).save_directory.as_deref())
}

/// `remembered` while it is still a folder, else the Downloads folder.
fn save_directory(remembered: Option<&str>) -> PathBuf {
    remembered
        .map(PathBuf::from)
        .filter(|directory| directory.is_dir())
        .unwrap_or_else(|| dirs::download_dir().unwrap_or_else(|| PathBuf::from(".")))
}

/// Remembers the folder of a file chosen in a save or open panel, where the next save panel opens.
fn remember_directory(file: &Path, cx: &mut App) {
    if let Some(directory) = file.parent().and_then(Path::to_str).filter(|directory| !directory.is_empty()) {
        let directory = directory.to_string();
        Settings::update(cx, |settings| settings.save_directory = Some(directory));
    }
}

/// A running time such as 0:05 or 1:02:03.
fn elapsed_text(started_at: Instant) -> String {
    crate::notifier::badge_text(started_at.elapsed())
}

/// `yyyyMMdd-HHmm` for a file name, in the time zone of `at`; the Swift app names dumps by the local time.
fn file_stamp<Tz: chrono::TimeZone>(at: &chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    at.format("%Y%m%d-%H%M").to_string()
}

/// A file size such as 512 B, 1.2 MB or 340 MB.
fn file_size_text(bytes: u64) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1_000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < units.len() {
        value /= 1_000.0;
        unit += 1;
    }
    if value < 100.0 { format!("{value:.1} {}", units[unit]) } else { format!("{value:.0} {}", units[unit]) }
}

/// What went wrong with a dump or restore, in the user's language. Failed statements of a restore come with their
/// line in the file and their start.
fn describe_dump_error(error: &DumpError) -> String {
    match error {
        DumpError::Cancelled => tr("Cancelled.").to_string(),
        DumpError::Io(message) | DumpError::UnsupportedServer(message) => tr(message).to_string(),
        DumpError::Database(error) => error.to_string(),
        DumpError::Statement { line, statement, error } => format!("{}\n{statement}", trf("Line %@: %@", &[line, &error.to_string()])),
        DumpError::UnsupportedFile(UnsupportedFile::PostgresArchive) => {
            tr("This is a pg_dump custom-format archive (.dump). Only plain SQL files can be restored; convert it first with pg_restore --file=dump.sql.").to_string()
        }
        DumpError::UnsupportedFile(UnsupportedFile::Compressed) => tr("The file is compressed. Decompress it to a plain .sql file first.").to_string(),
        DumpError::UnsupportedCommand { line, command } => trf("Line %@: the psql command %@ cannot be run here. Nothing was restored.", &[line, command]).to_string(),
        DumpError::OtherDatabase { line, statement } => {
            format!("{}\n{statement}", trf("Line %@: the file selects, creates or drops a database other than the one restored to, so nothing was restored.", &[line]))
        }
    }
}

fn sheet_title(text: SharedString) -> Div {
    div().text_size(px(15.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis().child(text)
}

/// The padded column of a sheet's content, `spacing` apart.
fn sheet_content(spacing: f32) -> Div {
    div().flex().flex_col().gap(px(spacing)).w_full().p(px(20.)).text_size(TEXT)
}

/// A row of buttons in a sheet.
fn button_row() -> Div {
    div().flex().items_center().gap(px(8.))
}

fn note(text: SharedString, cx: &App) -> Div {
    help_text(text, cx)
}

/// The red band across the top of a window on a production connection.
pub(crate) fn production_band(is_production: bool, cx: &App) -> Option<Div> {
    is_production.then(|| div().flex_none().w_full().h(PRODUCTION_BAND).bg(palette(cx).production_band))
}

/// The red macOS uses for errors shown in labels.
pub(crate) fn system_red(cx: &App) -> Hsla {
    rgb(if is_dark(cx) { 0xFF453A } else { 0xFF3B30 }).into()
}

/// A section of a grouped form: rows on a rounded ground, divided by lines inset from both sides.
pub(crate) fn grouped_section(rows: Vec<AnyElement>, cx: &App) -> Div {
    let separator = palette(cx).separator;
    let mut section = group_box(cx).gap(px(0.)).px(px(0.)).py(px(0.)).text_size(TEXT);
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            section = section.child(div().flex_none().h(px(1.)).mx(px(10.)).bg(separator));
        }
        section = section.child(row);
    }
    section
}

fn grouped_line() -> Div {
    div().flex().items_center().gap(px(12.)).min_h(px(30.)).px(px(10.)).py(px(5.))
}

/// A row of a grouped form: the label at the leading edge and the control at the trailing edge.
pub(crate) fn grouped_row(label: impl Into<SharedString>, control: impl IntoElement) -> AnyElement {
    let label: SharedString = label.into();
    grouped_line().child(div().flex_1().min_w_0().child(label)).child(div().flex().flex_none().items_center().child(control)).into_any_element()
}

/// A row of a grouped form whose content takes the width the label leaves, aligned to the trailing edge.
pub(crate) fn grouped_value_row(label: impl Into<SharedString>, content: impl IntoElement) -> AnyElement {
    let label: SharedString = label.into();
    grouped_line()
        .child(div().flex_none().child(label))
        .child(div().flex().flex_1().min_w_0().items_center().justify_end().text_right().child(content))
        .into_any_element()
}

/// A row of a grouped form holding only text, such as an explanation.
pub(crate) fn grouped_text(content: impl IntoElement) -> AnyElement {
    grouped_line().child(div().flex_1().min_w_0().child(content)).into_any_element()
}

/// The heading above a section of a grouped form.
pub(crate) fn grouped_header(title: impl Into<SharedString>) -> Div {
    let title: SharedString = title.into();
    div().px(px(10.)).pb(px(6.)).text_size(TEXT).font_weight(FontWeight::SEMIBOLD).child(title)
}

/// The pop-up of a grouped form: the current choice with up and down chevrons and no bezel, opening a menu
/// of `choices` with the current one checked.
pub(crate) fn grouped_choice<T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    current: T,
    choices: Vec<(T, SharedString)>,
    disabled: bool,
    on_select: impl Fn(T, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = palette(cx);
    let title = choices.iter().find(|(value, _)| *value == current).map(|(_, title)| title.clone()).unwrap_or_default();
    let trigger = Trigger::new(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .h(CONTROL_HEIGHT)
        .pl(px(6.))
        .pr(px(3.))
        .rounded(px(5.))
        .text_size(TEXT)
        .text_color(colors.label)
        .whitespace_nowrap()
        .child(title)
        .child(up_down_chevrons(cx));
    if disabled {
        return trigger.opacity(0.45).into_any_element();
    }
    let on_select = Rc::new(on_select);
    let scrolls = choices.len() > 16;
    trigger
        .open_background(colors.hover)
        .hover(|trigger| trigger.bg(colors.hover))
        .dropdown_menu(move |mut menu, _, _| {
            if scrolls {
                menu = menu.scrollable(true).max_h(px(420.));
            }
            for (value, title) in choices.clone() {
                let on_select = on_select.clone();
                menu = menu.item(PopupMenuItem::new(title).checked(value == current).on_click(move |_, window, cx| on_select(value, window, cx)));
            }
            menu
        })
        .into_any_element()
}

/// A grouped-form pop-up whose choice `apply` writes to the sheet.
fn sheet_choice<V: 'static, T: Copy + PartialEq + 'static>(
    id: impl Into<ElementId>,
    current: T,
    choices: Vec<(T, SharedString)>,
    disabled: bool,
    apply: fn(&mut V, T, &mut Context<V>),
    cx: &mut Context<V>,
) -> AnyElement {
    let view = cx.weak_entity();
    grouped_choice(
        id,
        current,
        choices,
        disabled,
        move |value, _, cx| {
            let _ = view.update(cx, |view, cx| {
                apply(view, value, cx);
                cx.notify();
            });
        },
        cx,
    )
}

/// The switch a grouped form shows for an on-off choice.
pub(crate) fn grouped_switch(id: impl Into<ElementId>, checked: bool, disabled: bool, on_change: impl Fn(&bool, &mut Window, &mut App) + 'static, cx: &App) -> Switch {
    Switch::new(id).small().checked(checked).disabled(disabled).color(palette(cx).accent).on_click(on_change)
}

/// A stepper like macOS's: small up and down arrows in one bezel. `on_step` receives `true` for up.
pub(crate) fn stepper(id: impl Into<SharedString>, can_decrease: bool, can_increase: bool, on_step: impl Fn(bool, &mut Window, &mut App) + 'static, cx: &App) -> Div {
    let colors = palette(cx);
    let id: SharedString = id.into();
    let on_step = Rc::new(on_step);
    let arrow = |up: bool, enabled: bool| {
        let on_step = on_step.clone();
        div()
            .id((id.clone(), usize::from(up)))
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .when(enabled, |arrow| arrow.hover(|arrow| arrow.bg(colors.hover)).on_click(move |_, window, cx| on_step(up, window, cx)))
            .when(!enabled, |arrow| arrow.opacity(0.35))
            .child(Icon::new(if up { IconName::ChevronUp } else { IconName::ChevronDown }).size(px(9.)).text_color(colors.label))
    };
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(15.))
        .h(CONTROL_HEIGHT)
        .rounded(px(5.))
        .overflow_hidden()
        .bg(colors.button)
        .shadow(button_ring(cx))
        .child(arrow(true, can_increase))
        .child(arrow(false, can_decrease))
}

/// Progress, or the outcome with the buttons that go with it: Cancel stops running work; Done or Close
/// closes the sheet.
fn status_view<V: Sheet>(phase: &Phase, running_detail: Option<SharedString>, stop: fn(&mut V, &mut Context<V>), cx: &mut Context<V>) -> Option<AnyElement> {
    let colors = palette(cx);
    match phase {
        Phase::Setup => None,
        Phase::Running(detail) => Some(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(Spinner::new().small().color(colors.secondary))
                .child(div().flex_1().min_w_0().child(running_detail.unwrap_or_else(|| detail.clone())))
                .child(push_button("transfer-stop").label(tr("Cancel")).on_click(cx.listener(move |this, _, _, cx| stop(this, cx))))
                .into_any_element(),
        ),
        Phase::Finished(message, file) => Some(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .text_color(tag_tone(TagColor::Green, cx).dot)
                        .child(Icon::new(IconName::CircleCheck).size(px(14.)))
                        .child(message.clone()),
                )
                .children(file.clone().map(|file| push_button("transfer-reveal").label(tr("Show in Finder")).on_click(move |_, _, cx| cx.reveal_path(&file))))
                .child(default_button("transfer-done").label(tr("Done")).on_click(|_, window, cx| window.close_dialog(cx)))
                .into_any_element(),
        ),
        Phase::Failed(message) => Some(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(div().id("transfer-error").max_h(px(140.)).overflow_y_scroll().text_size(SMALL_TEXT).text_color(system_red(cx)).child(message.clone()))
                .child(div().flex().justify_end().child(push_button("transfer-close").label(tr("Close")).on_click(|_, window, cx| window.close_dialog(cx))))
                .into_any_element(),
        ),
    }
}

/// The options dim once work has started, when they can no longer be changed.
fn options_opacity(phase: &Phase) -> f32 {
    if phase.is_setup() { 1.0 } else { 0.6 }
}

/// `name` without characters that separate folders, end a file name or do not show, and without leading dots.
fn plain_file_name(name: &str) -> String {
    let plain: String = name.chars().map(|character| if character.is_control() || r#"/\:*?"<>|"#.contains(character) { '_' } else { character }).collect();
    let plain = plain.trim_start_matches('.').trim();
    if plain.is_empty() { "export".to_string() } else { plain.to_string() }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use juiz_core::{DatabaseError, ErrorKind};
    use juiz_session::dump::{DumpError, UnsupportedFile};
    use tokio::sync::mpsc;

    use chrono::{FixedOffset, TimeZone as _, Utc};

    use super::{StopSignal, file_size_text, file_stamp, save_directory};

    #[test]
    fn stamps_utc_times() {
        let utc = |seconds| Utc.timestamp_opt(seconds, 0).unwrap();
        assert_eq!(file_stamp(&utc(0)), "19700101-0000");
        assert_eq!(file_stamp(&utc(951_782_400)), "20000229-0000");
        assert_eq!(file_stamp(&utc(1_700_000_000)), "20231114-2213");
        let tokyo = FixedOffset::east_opt(9 * 3_600).unwrap();
        assert_eq!(file_stamp(&tokyo.timestamp_opt(1_700_000_000, 0).unwrap()), "20231115-0713");
    }

    #[test]
    fn save_panels_open_in_the_remembered_folder_while_it_exists() {
        let folder = std::env::temp_dir();
        assert_eq!(save_directory(folder.to_str()), folder);
        let downloads = save_directory(None);
        assert!(downloads.ends_with("Downloads"), "{}", downloads.display());
        assert_eq!(save_directory(Some("/no/such/folder/for/juiz")), downloads);
    }

    #[test]
    fn formats_file_sizes() {
        assert_eq!(file_size_text(512), "512 B");
        assert_eq!(file_size_text(1_234), "1.2 KB");
        assert_eq!(file_size_text(12_345_678), "12.3 MB");
        assert_eq!(file_size_text(340_000_000), "340 MB");
        assert_eq!(file_size_text(999_999), "1.0 MB");
    }

    #[test]
    fn dump_errors_name_the_line_and_the_statement() {
        let failed = DumpError::Statement { line: 1_204, statement: "INSERT INTO t VALUES (1)".into(), error: DatabaseError::new(ErrorKind::Server, "Duplicate entry").with_code("1062") };
        assert_eq!(super::describe_dump_error(&failed), "Line 1204: [1062] Duplicate entry\nINSERT INTO t VALUES (1)");
        let archive = super::describe_dump_error(&DumpError::UnsupportedFile(UnsupportedFile::PostgresArchive));
        assert!(archive.contains("pg_restore --file=dump.sql"), "{archive}");
        let command = DumpError::UnsupportedCommand { line: 3, command: "\\connect other".into() };
        assert_eq!(super::describe_dump_error(&command), "Line 3: the psql command \\connect other cannot be run here. Nothing was restored.");
    }

    #[tokio::test]
    async fn stop_signal_wakes_waiters() {
        let stop = StopSignal::default();
        let waiter = stop.clone();
        let (sender, mut receiver) = mpsc::channel(1);
        tokio::spawn(async move {
            waiter.stopped().await;
            let _ = sender.send(()).await;
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        stop.stop();
        assert!(tokio::time::timeout(Duration::from_secs(2), receiver.recv()).await.is_ok());
        assert!(stop.is_stopped());
    }

    #[test]
    fn suggested_file_names_stay_in_the_chosen_folder() {
        assert_eq!(super::plain_file_name("orders"), "orders");
        assert_eq!(super::plain_file_name("../../etc/x"), "_.._etc_x");
        assert_eq!(super::plain_file_name("注文:一覧\n"), "注文_一覧_");
        assert_eq!(super::plain_file_name(".."), "export");
    }
}
