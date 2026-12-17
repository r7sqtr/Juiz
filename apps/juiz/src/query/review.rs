use std::ops::Range;

use juiz_store::{ConnectionProfile, SafeMode};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::tab::QueryTab;
use crate::connections::appearance::{default_button, push_button, separator, sheet_field, tag_label};
use crate::i18n::{tr, trf};
use crate::theme::{CODE_FONT, palette};

const SHEET_WIDTH: f32 = 680.;
const SHEET_HEIGHT: f32 = 400.;
const SHEET_HEIGHT_WITH_NAME: f32 = 480.;
const PRODUCTION_BAND_HEIGHT: f32 = 3.;
const SQL_MINIMUM_HEIGHT: f32 = 120.;
/// The SQL's line height: 12-point IBM Plex Mono, whose lines are 1.3 em, with 4 points between them.
const SQL_LINE_HEIGHT: f32 = 12. * 1.3 + 4.;
/// The editor component's own inset before the text at its smallest size.
const EDITOR_LEFT_INSET: f32 = 4.;

/// Shows the SQL that a tab's result edits will run, and commits them from there. Return and ⌘↩ commit, Escape
/// cancels, and a click outside the sheet leaves it open, as with the Swift app's sheet. The database name field has
/// focus when there is one.
pub(super) fn show(tab: Entity<QueryTab>, window: &mut Window, cx: &mut App) {
    let sheet = cx.new(|cx| ReviewSheet::new(tab, window, cx));
    let shown = sheet.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let committing = shown.clone();
        dialog
            .w(px(SHEET_WIDTH))
            .p_0()
            .close_button(false)
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                committing.update(cx, |sheet, cx| sheet.commit(window, cx));
                false
            })
            .child(shown.clone())
    });
    match sheet.read(cx).typed_name.clone() {
        Some(name) => name.update(cx, |name, cx| name.focus(window, cx)),
        None => sheet.read(cx).focus.clone().focus(window, cx),
    }
}

/// The review sheet. On production connections whose safe mode is not Off, the database name must be typed
/// before Commit works.
struct ReviewSheet {
    tab: Entity<QueryTab>,
    sql: String,
    sql_view: Entity<EditorState>,
    summary: Option<SharedString>,
    profile: ConnectionProfile,
    database: String,
    typed_name: Option<Entity<InputState>>,
    is_committing: bool,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ReviewSheet {
    fn new(tab: Entity<QueryTab>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (sql, summary, profile, database, safe_mode) = {
            let tab = tab.read(cx);
            let workspace = tab.workspace().read(cx);
            (tab.change_preview_sql(cx), tab.change_summary(), workspace.profile().clone(), workspace.confirmation_name(), workspace.safe_mode())
        };
        let requires_name = profile.is_production && safe_mode != SafeMode::Off;
        let typed_name = requires_name.then(|| cx.new(|cx| InputState::new(window, cx).placeholder(database.clone())));
        let sql_view = cx.new(|cx| EditorState::new(window, cx).language("sql").soft_wrap(false).line_number(false).default_value(crate::confirm::visible_characters(&sql).into_owned()));
        let subscriptions = typed_name.iter().map(|name| cx.subscribe(name, |_, _, _: &InputEvent, cx| cx.notify())).collect();
        let focus = cx.focus_handle();
        Self { tab, sql, sql_view, summary, profile, database, typed_name, is_committing: false, focus, _subscriptions: subscriptions }
    }

    fn can_commit(&self, cx: &App) -> bool {
        !self.is_committing && self.typed_name.as_ref().is_none_or(|name| name.read(cx).value().as_ref() == self.database)
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_commit(cx) {
            return;
        }
        self.is_committing = true;
        cx.notify();
        let committing = self.tab.update(cx, |tab, cx| tab.commit_result_changes(true, cx));
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let written = committing.await;
            if written {
                let _ = window_handle.update(cx, |_, window, cx| window.close_dialog(cx));
            }
            let _ = this.update(cx, |this, cx| {
                this.is_committing = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// The production warning with the database name in bold, and the field to type it in.
    fn name_request(&self, name: &Entity<InputState>, cx: &App) -> Vec<AnyElement> {
        let colors = palette(cx);
        let (warning, bold) = bold_runs(&trf(
            "This is a production database (safe mode: %@). Type the database name **%@** to continue.",
            &[&tr("Confirm writes"), &self.database],
        ));
        vec![
            div()
                .flex()
                .flex_none()
                .items_start()
                .gap(px(6.))
                .w_full()
                .p(px(10.))
                .rounded(px(4.))
                .bg(colors.production_background)
                .text_color(colors.production_text)
                .text_size(px(12.))
                .child(div().flex_none().pt(px(1.)).child(Icon::new(IconName::TriangleAlert).with_size(px(13.))))
                .child(div().flex_1().min_w_0().child(StyledText::new(warning).with_highlights(
                    bold.into_iter().map(|range| (range, HighlightStyle { font_weight: Some(FontWeight::BOLD), ..HighlightStyle::default() })),
                )))
                .into_any_element(),
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .child(div().flex_none().text_size(px(12.)).child(tr("Database name")))
                .child(div().flex_1().min_w_0().child(sheet_field(name, cx).font_family(CODE_FONT)))
                .into_any_element(),
        ]
    }
}

impl Render for ReviewSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let can_commit = self.can_commit(cx);
        let note = self.summary.clone().unwrap_or_else(|| tr("These statements run in one transaction. If any of them fails, or an edited row was changed by someone else, nothing is saved."));
        let sql = self.sql.clone();
        let name_request = self.typed_name.as_ref().map(|name| self.name_request(name, cx)).unwrap_or_default();
        let height = if self.typed_name.is_some() { SHEET_HEIGHT_WITH_NAME } else { SHEET_HEIGHT };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "enter" && event.keystroke.modifiers == Modifiers::secondary_key(cx) {
                    cx.stop_propagation();
                    this.commit(window, cx);
                }
            }))
            .flex()
            .flex_col()
            .w_full()
            .h(px(height))
            .when(self.profile.is_production, |sheet| sheet.child(div().flex_none().h(px(PRODUCTION_BAND_HEIGHT)).bg(colors.production_band)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(px(12.))
                    .p(px(20.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(8.))
                            .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("Commit these changes?")))
                            .when_some(self.profile.tag.as_ref(), |title, tag| title.child(tag_label(tag, self.profile.is_production, cx))),
                    )
                    .child(div().flex_none().text_size(px(12.)).child(note))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(SQL_MINIMUM_HEIGHT))
                            .pt(px(12.))
                            .pb(px(12.))
                            .pl(px(12. - EDITOR_LEFT_INSET))
                            .pr(px(12. - EDITOR_LEFT_INSET))
                            .rounded(px(4.))
                            .border_1()
                            .border_color(colors.separator)
                            .bg(colors.content)
                            .child(
                                Editor::new(&self.sql_view)
                                    .appearance(false)
                                    .bordered(false)
                                    .readonly(true)
                                    .xsmall()
                                    .font_family(CODE_FONT)
                                    .text_size(px(12.))
                                    .line_height(px(SQL_LINE_HEIGHT))
                                    .h_full(),
                            ),
                    )
                    .children(name_request),
            )
            .child(separator(cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .px(px(20.))
                    .py(px(12.))
                    .child(push_button("review-copy-sql").label(tr("Copy SQL")).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(sql.clone()))))
                    .child(div().flex_1())
                    .child(push_button("review-cancel").label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(default_button("review-commit").label(tr("Commit")).disabled(!can_commit).on_click(cx.listener(|this, _, window, cx| this.commit(window, cx)))),
            )
    }
}

/// Text with `**bold**` markers, as the plain text and the byte ranges that are bold.
fn bold_runs(marked: &str) -> (String, Vec<Range<usize>>) {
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

#[cfg(test)]
mod tests {
    use super::bold_runs;

    #[test]
    fn bold_markers_become_ranges() {
        let (text, runs) = bold_runs("Type the database name **shop** to continue.");
        assert_eq!(text, "Type the database name shop to continue.");
        assert_eq!(runs, vec![23..27]);
        let (text, runs) = bold_runs("DB 名 **本番** を入力");
        assert_eq!(&text[runs[0].clone()], "本番");
        assert_eq!(bold_runs("plain"), ("plain".to_string(), Vec::new()));
    }
}
