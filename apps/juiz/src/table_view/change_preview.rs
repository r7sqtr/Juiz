//! The review dialog shown before pending changes or structure changes are written: the SQL that will run, and on
//! production connections with a safe mode other than Off, the database name to type before the commit button works.

use std::ops::Range;
use std::rc::Rc;

use juiz_store::{ConnectionProfile, SafeMode};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::caption;
use crate::connections::appearance::{default_button, push_button, tag_label};
use crate::i18n::{tr, trf};
use crate::theme::{CODE_FONT, palette};
use crate::workspace::Workspace;

/// What the review dialog shows.
#[derive(Clone, Debug)]
pub struct ChangePreview {
    pub title: SharedString,
    /// The summary of the changes, or what happens when they run.
    pub message: SharedString,
    pub sql: String,
    pub commit_title: SharedString,
    pub profile: ConnectionProfile,
    pub database: String,
    pub safe_mode: SafeMode,
}

impl ChangePreview {
    /// Production connections whose safe mode is not Off ask for the database name before writing.
    pub fn requires_name(&self) -> bool {
        requires_name(&self.profile, self.safe_mode)
    }
}

/// Whether the database name must be typed before changes are written.
pub fn requires_name(profile: &ConnectionProfile, safe_mode: SafeMode) -> bool {
    profile.is_production && safe_mode != SafeMode::Off
}

/// Text with `**bold**` markers, as the plain text and the byte ranges that are bold.
pub fn bold_runs(marked: &str) -> (String, Vec<Range<usize>>) {
    let mut text = String::with_capacity(marked.len());
    let mut runs = Vec::new();
    let mut bold_start: Option<usize> = None;
    for (index, part) in marked.split("**").enumerate() {
        if index > 0 {
            match bold_start.take() {
                Some(start) => runs.push(start..text.len()),
                None => bold_start = Some(text.len()),
            }
        }
        text.push_str(part);
    }
    if let Some(start) = bold_start
        && start < text.len()
    {
        runs.push(start..text.len());
    }
    (text, runs)
}

/// The dialog's state that outlives one render: the typed database name, the SQL view, and whether the user asked
/// to write, after which the workspace's errors are shown in the dialog.
struct PreviewState {
    name: Option<Entity<InputState>>,
    sql: Entity<EditorState>,
    has_committed: bool,
    _subscriptions: Vec<Subscription>,
}

impl PreviewState {
    fn is_name_typed(&self, database: &str, cx: &App) -> bool {
        self.name.as_ref().is_none_or(|name| name.read(cx).value().as_ref() == database)
    }
}

/// The height of the SQL box: every line at 18 points between 10-point margins, from 3 lines up to 16.
pub fn sql_box_height(sql: &str) -> f32 {
    let lines = sql.lines().count().clamp(3, 16);
    lines as f32 * 18. + 22.
}

/// Opens the review dialog. `is_busy` tells whether the workspace is writing, which disables the commit button;
/// `on_commit` writes and is expected to close the dialog when it succeeds; `on_dismiss` runs when the dialog is
/// cancelled. Errors the workspace reports after the user asked to write are shown in the dialog.
pub fn open_change_preview(
    preview: ChangePreview,
    workspace: Entity<Workspace>,
    is_busy: fn(&Workspace) -> bool,
    on_commit: impl Fn(&mut Window, &mut App) + 'static,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let status = move |cx: &App| {
        let workspace = workspace.read(cx);
        (is_busy(workspace), workspace.error_message().map(str::to_string))
    };
    open_review(preview, status, on_commit, on_dismiss, window, cx);
}

/// Opens the review dialog. `status` tells whether the changes are being written and the error to show once the
/// user asked to write.
pub(super) fn open_review(
    preview: ChangePreview,
    status: impl Fn(&App) -> (bool, Option<String>) + 'static,
    on_commit: impl Fn(&mut Window, &mut App) + 'static,
    on_dismiss: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let on_commit: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(on_commit);
    let on_dismiss: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(on_dismiss);
    let status: Rc<dyn Fn(&App) -> (bool, Option<String>)> = Rc::new(status);
    let preview = Rc::new(preview);
    let requires_name = preview.requires_name();
    let state = cx.new(|cx| {
        let sql_text = SharedString::from(crate::confirm::visible_characters(&preview.sql).into_owned());
        let sql = cx.new(|cx| EditorState::new(window, cx).language("sql").soft_wrap(false).line_number(false).default_value(sql_text));
        let name = requires_name.then(|| cx.new(|cx| InputState::new(window, cx).placeholder(preview.database.clone())));
        let subscriptions = name
            .iter()
            .map(|name| {
                cx.subscribe(name, |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                })
            })
            .collect();
        PreviewState { name, sql, has_committed: false, _subscriptions: subscriptions }
    });
    let first = state.read(cx).name.clone();
    let commit: Rc<dyn Fn(&mut Window, &mut App)> = {
        let state = state.clone();
        let status = status.clone();
        let preview = preview.clone();
        Rc::new(move |window, cx| {
            if status(cx).0 || !state.read(cx).is_name_typed(&preview.database, cx) {
                return;
            }
            state.update(cx, |state, _| state.has_committed = true);
            on_commit(window, cx);
        })
    };
    window.open_dialog(cx, move |dialog, _, cx| {
        let colors = palette(cx);
        let (busy, workspace_error) = status(cx);
        let current = state.read(cx);
        let error = workspace_error.filter(|_| current.has_committed);
        let can_commit = !busy && current.is_name_typed(&preview.database, cx);
        let name_input = current.name.clone();
        let sql_state = current.sql.clone();
        let copied_sql = preview.sql.clone();
        let commit_on_return = commit.clone();
        let commit_on_click = commit.clone();
        let cancelling = on_dismiss.clone();
        let closing = on_dismiss.clone();
        let sql_height = sql_box_height(&preview.sql);
        let (warning, bold) = bold_runs(&trf(
            "This is a production database (safe mode: %@). Type the database name **%@** to continue.",
            &[&tr("Confirm writes"), &preview.database],
        ));
        let is_production = preview.profile.is_production;
        let band_radius = cx.theme().radius_lg;
        let tag = preview.profile.tag.as_ref().map(|tag| tag_label(tag, is_production, cx));
        dialog
            .w(px(680.))
            .px(px(0.))
            .pt(px(0.))
            .pb(px(0.))
            .close_button(false)
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                commit_on_return(window, cx);
                false
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .when(is_production, |sheet| sheet.child(div().flex_none().h(px(3.)).rounded_t(band_radius).bg(colors.production_band)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .p(px(20.))
                            .child(div().flex().items_center().gap(px(8.)).child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(preview.title.clone())).children(tag))
                            .child(div().text_size(px(12.)).line_height(px(16.)).text_color(colors.label).child(preview.message.clone()))
                            .child(
                                div()
                                    .h(px(sql_height))
                                    .p(px(12.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(colors.separator)
                                    .bg(colors.content)
                                    .child(Editor::new(&sql_state).appearance(false).bordered(false).readonly(true).font_family(CODE_FONT).text_size(px(12.)).h_full()),
                            )
                            .when_some(name_input, |content, name| {
                                content
                                    .child(
                                        div()
                                            .flex()
                                            .items_start()
                                            .gap(px(6.))
                                            .p(px(10.))
                                            .rounded(px(4.))
                                            .bg(colors.production_background)
                                            .text_color(colors.production_text)
                                            .text_size(px(12.))
                                            .line_height(px(17.))
                                            .child(div().flex_none().pt(px(2.)).child(Icon::new(IconName::TriangleAlert).size(px(13.))))
                                            .child(div().flex_1().min_w_0().child(StyledText::new(warning).with_highlights(
                                                bold.into_iter().map(|range| (range, HighlightStyle { font_weight: Some(FontWeight::BOLD), ..HighlightStyle::default() })),
                                            ))),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(div().flex_none().text_size(px(12.)).child(tr("Database name")))
                                            .child(div().flex_1().min_w_0().child(Input::new(&name).bg(colors.content).small().h(px(22.)).font_family(CODE_FONT).text_size(px(12.)))),
                                    )
                            })
                            .when_some(error, |content, error| content.child(div().text_size(px(12.)).text_color(colors.error_text).child(error))),
                    )
                    .child(div().flex_none().h(px(1.)).bg(colors.separator))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(20.))
                            .py(px(12.))
                            .child(push_button("preview-copy").child(caption(tr("Copy SQL"))).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied_sql.clone()))))
                            .child(div().flex_1())
                            .child(push_button("preview-cancel").child(caption(tr("Cancel"))).on_click(move |_, window, cx| {
                                cancelling(window, cx);
                                window.close_dialog(cx);
                            }))
                            .child(
                                default_button("preview-commit")
                                    .child(caption(preview.commit_title.clone()))
                                    .loading(busy)
                                    .disabled(!can_commit)
                                    .on_click(move |_, window, cx| commit_on_click(window, cx)),
                            ),
                    ),
            )
            .on_close(move |_, window, cx| closing(window, cx))
    });
    if let Some(name) = first {
        name.update(cx, |name, cx| name.focus(window, cx));
    }
}

#[cfg(test)]
mod tests {
    use juiz_core::DatabaseKind;
    use juiz_store::{ConnectionProfile, ConnectionTag, SafeMode, TagColor};

    use super::{bold_runs, requires_name, sql_box_height};

    fn sample_profile(is_production: bool, safe_mode: SafeMode) -> ConnectionProfile {
        let mut profile = ConnectionProfile::new("shop", DatabaseKind::PostgreSql, "db", "app");
        profile.is_production = is_production;
        profile.safe_mode = safe_mode;
        profile.tag = Some(ConnectionTag::new("prod", TagColor::Red));
        profile
    }

    #[test]
    fn strips_bold_markers_and_reports_their_ranges() {
        let (text, runs) = bold_runs("Type the database name **shop** to continue.");
        assert_eq!(text, "Type the database name shop to continue.");
        assert_eq!(runs, vec![23..27]);
        assert_eq!(&text[runs[0].clone()], "shop");
        let (text, runs) = bold_runs("DB 名 **本番** を入力");
        assert_eq!(&text[runs[0].clone()], "本番");
        assert_eq!(bold_runs("plain"), ("plain".to_string(), Vec::new()));
    }

    #[test]
    fn sizes_the_sql_box_to_its_lines() {
        assert_eq!(sql_box_height("BEGIN;"), 3. * 18. + 22.);
        assert_eq!(sql_box_height("BEGIN;\nUPDATE t SET a = 1;\nUPDATE t SET b = 2;\nINSERT INTO t VALUES (1);\nCOMMIT;"), 5. * 18. + 22.);
        assert_eq!(sql_box_height(&"SELECT 1;\n".repeat(40)), 16. * 18. + 22.);
    }

    #[test]
    fn asks_for_the_name_only_on_protected_production_connections() {
        assert!(requires_name(&sample_profile(true, SafeMode::ConfirmWrites), SafeMode::ConfirmWrites));
        assert!(requires_name(&sample_profile(true, SafeMode::ReadOnly), SafeMode::ReadOnly));
        assert!(!requires_name(&sample_profile(true, SafeMode::Off), SafeMode::Off));
        assert!(!requires_name(&sample_profile(false, SafeMode::ConfirmWrites), SafeMode::ConfirmWrites));
    }
}
