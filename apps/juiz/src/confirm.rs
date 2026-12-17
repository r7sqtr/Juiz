use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use juiz_core::DatabaseKind;
use juiz_sql::diagnostics::{first_keyword, unfiltered_write_keyword};
use juiz_store::ConnectionProfile;
use gpui_kit::component::input::{Editor, EditorState, InputEvent, InputState};
use gpui_kit::component::{WindowExt as _, *};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::oneshot;

use crate::connections::appearance::{SMALL_TEXT, default_button, push_button, sheet_field};
use crate::i18n::{tr, trf};
use crate::theme::{CODE_FONT, palette};

/// The width of the SQL and the name field, and with the margins, of the alert.
const ACCESSORY_WIDTH: f32 = 440.;
const MARGIN: f32 = 20.;

/// The state of an open confirmation: the SQL, what must be typed, and where the answer goes.
struct Confirmation {
    code: Option<Entity<EditorState>>,
    expected_name: Option<String>,
    name: Option<Entity<InputState>>,
    answer: Rc<RefCell<Option<oneshot::Sender<bool>>>>,
    _subscription: Option<Subscription>,
}

impl Confirmation {
    fn is_name_typed(&self, cx: &App) -> bool {
        match (&self.expected_name, &self.name) {
            (Some(expected), Some(name)) => name.read(cx).value().as_ref() == expected,
            _ => true,
        }
    }
}

fn answer(slot: &Rc<RefCell<Option<oneshot::Sender<bool>>>>, value: bool) {
    if let Some(sender) = slot.borrow_mut().take() {
        let _ = sender.send(value);
    }
}

/// The headline for statements that may write: an unfiltered UPDATE or DELETE first, then DROP and TRUNCATE, then
/// the count.
pub fn write_headline(statements: &[String], kind: DatabaseKind) -> SharedString {
    if let Some(keyword) = statements.iter().find_map(|statement| unfiltered_write_keyword(statement, kind)) {
        return trf("Run %@ without WHERE?", &[&keyword]);
    }
    if let Some(keyword) = statements.iter().find_map(|statement| destructive_keyword(statement, kind)) {
        return trf("Run %@?", &[&keyword]);
    }
    if statements.len() == 1 { tr("Run this statement that may change data?") } else { trf("Run %lld statements that may change data?", &[&statements.len()]) }
}

/// `"DROP"` or `"TRUNCATE"` when the statement begins with it.
fn destructive_keyword(statement: &str, kind: DatabaseKind) -> Option<&'static str> {
    let first = first_keyword(statement, kind)?;
    ["DROP", "TRUNCATE"].into_iter().find(|keyword| *keyword == first)
}

/// What must be typed before writing to a production connection: the database, or the host when none is selected.
pub fn name_to_type(database: &str, profile: &ConnectionProfile) -> String {
    if database.is_empty() { profile.host.clone() } else { database.to_string() }
}

/// Every statement in full, each ending with a semicolon.
pub fn shown_statements(statements: &[String]) -> String {
    statements
        .iter()
        .map(|statement| {
            let mut shown = visible_characters(statement).into_owned();
            if !shown.ends_with(';') {
                shown.push(';');
            }
            shown
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `text` with the characters that can hide or reorder what is shown, such as bidirectional controls, written as
/// `⟨U+202E⟩`. Line breaks and tabs stay.
pub fn visible_characters(text: &str) -> Cow<'_, str> {
    if !text.chars().any(is_deceptive) {
        return Cow::Borrowed(text);
    }
    let mut shown = String::with_capacity(text.len() + 16);
    for character in text.chars() {
        if is_deceptive(character) {
            shown.push_str(&format!("⟨U+{:04X}⟩", character as u32));
        } else {
            shown.push(character);
        }
    }
    Cow::Owned(shown)
}

fn is_deceptive(character: char) -> bool {
    match character {
        '\n' | '\t' => false,
        '\u{00AD}' | '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}' => true,
        other => other.is_control(),
    }
}

/// Opens a confirmation in `window` and resolves to the user's answer. On production connections the action button
/// is enabled only after the database name is typed, and Return cancels as it does in the Swift app; elsewhere Return
/// runs. Clicking outside does not close it.
fn open(
    window: AnyWindowHandle,
    headline: SharedString,
    details: String,
    code: Option<String>,
    action: SharedString,
    destructive: bool,
    expected_name: Option<String>,
    cx: &mut App,
) -> Task<bool> {
    cx.spawn(async move |cx| {
    let (sender, receiver) = oneshot::channel();
    let slot = Rc::new(RefCell::new(Some(sender)));
    let opened = cx.update(|cx| window.update(cx, |_, window, cx| {
        let code = code.map(|code| cx.new(|cx| EditorState::new(window, cx).language("sql").soft_wrap(true).line_number(false).default_value(code)));
        let name = expected_name.as_ref().map(|expected| cx.new(|cx| InputState::new(window, cx).placeholder(expected.clone())));
        let confirmation = cx.new(|cx| {
            let subscription = name.as_ref().map(|name| cx.subscribe(name, |_, _, _: &InputEvent, cx| cx.notify()));
            Confirmation { code: code.clone(), expected_name: expected_name.clone(), name: name.clone(), answer: slot.clone(), _subscription: subscription }
        });
        let focused = name.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let colors = palette(cx);
            let state = confirmation.read(cx);
            let ready = state.is_name_typed(cx);
            let name = state.name.clone();
            let code = state.code.clone();
            let run_slot = state.answer.clone();
            let cancel_slot = state.answer.clone();
            let close_slot = state.answer.clone();
            let return_slot = state.answer.clone();
            let action_button = if destructive { push_button("confirm-run").text_color(colors.destructive_text) } else { default_button("confirm-run") };
            let cancel_button = if destructive { default_button("confirm-cancel") } else { push_button("confirm-cancel") };
            dialog
                .w(px(ACCESSORY_WIDTH + MARGIN * 2.))
                .rounded(px(10.))
                .bg(colors.window)
                .pt(px(MARGIN))
                .pb(px(16.))
                .px(px(MARGIN))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(10.))
                        .text_center()
                        .child(Icon::new(IconName::TriangleAlert).size(px(44.)).text_color(colors.pending_dot))
                        .child(div().text_size(px(13.)).line_height(px(17.)).font_weight(FontWeight::BOLD).child(headline.clone()))
                        .child(div().text_size(SMALL_TEXT).line_height(px(16.)).child(details.clone()))
                        .when(code.is_some() || name.is_some(), |content| {
                            content.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .w_full()
                                    .when_some(code.clone(), |accessory, code| {
                                        accessory.child(
                                            div()
                                                .id("confirm-sql")
                                                .w_full()
                                                .h(px(150.))
                                                .px(px(11.))
                                                .py(px(6.))
                                                .border_1()
                                                .border_color(colors.separator)
                                                .bg(colors.content)
                                                .text_left()
                                                .child(Editor::new(&code).appearance(false).bordered(false).readonly(true).xsmall().font_family(CODE_FONT).text_size(SMALL_TEXT).line_height(px(16.)).h_full()),
                                        )
                                    })
                                    .when_some(name.clone(), |accessory, name| accessory.child(Styled::h(sheet_field(&name, cx), px(24.)).font_family(CODE_FONT))),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .gap(px(6.))
                                .mt(px(6.))
                                .child(action_button.w_full().h(px(24.)).label(action.clone()).disabled(!ready).on_click(move |_, window, cx| {
                                    answer(&run_slot, true);
                                    window.close_dialog(cx);
                                }))
                                .child(cancel_button.w_full().h(px(24.)).label(tr("Cancel")).on_click(move |_, window, cx| {
                                    answer(&cancel_slot, false);
                                    window.close_dialog(cx);
                                })),
                        ),
                )
                .overlay_closable(false)
                .on_ok(move |_, _, _| {
                    answer(&return_slot, !destructive && ready);
                    true
                })
                .on_close(move |_, _, _| answer(&close_slot, false))
        });
        if let Some(name) = focused {
            name.update(cx, |name, cx| name.focus(window, cx));
        }
    }));
    if opened.is_err() {
        answer(&slot, false);
    }
    receiver.await.unwrap_or(false)
    })
}

/// Asks before something other than SQL changes a production server, after its database name is typed.
pub fn confirm_production_action(headline: SharedString, detail: &str, action: SharedString, profile: &ConnectionProfile, database: &str, window: AnyWindowHandle, cx: &mut App) -> Task<bool> {
    let details = format!("{detail} {}", production_request(profile, database));
    open(window, headline, details, None, action, true, Some(name_to_type(database, profile)), cx)
}

/// The sentence that says what to type before writing to a production connection.
fn production_request(profile: &ConnectionProfile, database: &str) -> SharedString {
    if database.is_empty() {
        trf("This is a production server and no database is selected. Type the host name %@ to continue.", &[&profile.host])
    } else {
        trf("This is a production database. Type the database name %@ to continue.", &[&database])
    }
}

/// Asks before statements that may write run under "Confirm writes". Shows the SQL, and on production
/// connections enables RUN only after the database name is typed.
pub fn confirm_writes(statements: &[String], profile: &ConnectionProfile, database: &str, window: AnyWindowHandle, cx: &mut App) -> Task<bool> {
    let mut details = trf("Safe mode for %@ is “Confirm writes”. Check the SQL before it runs.", &[&profile.name]).to_string();
    if profile.is_production {
        details.push(' ');
        details.push_str(&production_request(profile, database));
    }
    let expected = profile.is_production.then(|| name_to_type(database, profile));
    open(window, write_headline(statements, profile.kind), details, Some(shown_statements(statements)), "RUN".into(), profile.is_production, expected, cx)
}

#[cfg(test)]
mod tests {
    use juiz_core::DatabaseKind;

    use juiz_store::ConnectionProfile;

    use super::{name_to_type, shown_statements, visible_characters, write_headline};

    #[test]
    fn headlines_name_unfiltered_writes_first() {
        assert_eq!(write_headline(&["DELETE FROM t".into()], DatabaseKind::MySql).to_string(), "Run DELETE without WHERE?");
        assert_eq!(write_headline(&["UPDATE t SET a = 1 WHERE id = 2".into()], DatabaseKind::MySql).to_string(), "Run this statement that may change data?");
        assert_eq!(write_headline(&["INSERT INTO t VALUES (1)".into(), "INSERT INTO t VALUES (2)".into()], DatabaseKind::PostgreSql).to_string(), "Run 2 statements that may change data?");
    }

    #[test]
    fn headlines_name_dropped_and_truncated_tables() {
        let statements = ["INSERT INTO t VALUES (1)".to_string(), "-- note\nDROP TABLE t".to_string()];
        assert_eq!(write_headline(&statements, DatabaseKind::MySql).to_string(), "Run DROP?");
        assert_eq!(write_headline(&["truncate t".into()], DatabaseKind::PostgreSql).to_string(), "Run TRUNCATE?");
    }

    #[test]
    fn shows_every_statement_in_full() {
        let mut statements: Vec<String> = (0..50).map(|index| format!("INSERT INTO t VALUES ({index})")).collect();
        statements.push(format!("INSERT INTO t VALUES ('{}end')", "x".repeat(10_000)));
        let text = shown_statements(&statements);
        assert!(text.starts_with("INSERT INTO t VALUES (0);\n\n"));
        assert!(text.contains("VALUES (49);"));
        assert!(text.ends_with("xend');"));
    }

    #[test]
    fn writes_out_characters_that_hide_or_reorder_text() {
        assert_eq!(visible_characters("SELECT 'a\u{202E}b\u{0007}'\r"), "SELECT 'a⟨U+202E⟩b⟨U+0007⟩'⟨U+000D⟩");
        assert_eq!(visible_characters("SELECT '日本語'\n\t"), "SELECT '日本語'\n\t");
    }

    #[test]
    fn production_asks_for_the_host_when_no_database_is_selected() {
        let profile = ConnectionProfile::new("p", DatabaseKind::MySql, "db.example", "app");
        assert_eq!(name_to_type("shop", &profile), "shop");
        assert_eq!(name_to_type("", &profile), "db.example");
    }
}
