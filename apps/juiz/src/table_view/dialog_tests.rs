use std::cell::{Cell, RefCell};
use std::rc::Rc;

use juiz_core::change_set::EditedValue;
use juiz_core::{CellValue, DatabaseKind};
use juiz_store::{ConnectionProfile, SafeMode};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::AnyInputState;
use gpui_kit::{App, AppContext as _, Context, IntoElement, Modifiers, Render, Styled as _, TestAppContext, VisualTestContext, WeakEntity, Window, div, point, px};

use super::change_preview::{ChangePreview, open_review};
use super::structure::{ColumnFormValues, open_column_form, open_index_form};
use crate::inspector::{InspectedField, open_field_editor, open_json_viewer};
use crate::settings::Settings;
use crate::table_editor::GridCell;

struct Host;

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

/// A test window whose root shows dialogs, with motion reduced so dialogs open and close at once.
fn dialog_window(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(|cx| {
        gpui_kit::component::init(cx);
        cx.set_global(Settings::default());
        cx.set_reduce_motion(true);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let host = cx.new(|_| Host);
        gpui_kit::base::Root::new(host, window, cx)
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx
}

fn open(cx: &mut VisualTestContext, show: impl FnOnce(&mut Window, &mut App)) {
    cx.update(show);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn is_open(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| window.has_active_dialog(cx))
}

/// The text of the field that has the keyboard, or `None` when no text field has it.
fn focused_text(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|window, cx| match window.focused_input(cx)? {
        AnyInputState::Input(input) => Some(input.read(cx).value().to_string()),
        AnyInputState::Textarea(textarea) => Some(textarea.read(cx).value().to_string()),
        AnyInputState::Editor(editor) => Some(editor.read(cx).value().to_string()),
        _ => None,
    })
}

fn click_outside(cx: &mut VisualTestContext) {
    let height = cx.update(|window, _| window.viewport_size().height);
    cx.simulate_click(point(px(8.), height - px(16.)), Modifiers::none());
}

fn preview(is_production: bool) -> ChangePreview {
    let mut profile = ConnectionProfile::new("shop", DatabaseKind::PostgreSql, "db", "app");
    profile.is_production = is_production;
    profile.safe_mode = SafeMode::ConfirmWrites;
    ChangePreview {
        title: "Commit these changes?".into(),
        message: "These statements run in one transaction.".into(),
        sql: "UPDATE t SET a = 1 WHERE id = 1;".into(),
        commit_title: "Commit".into(),
        profile,
        database: "shop".into(),
        safe_mode: SafeMode::ConfirmWrites,
    }
}

/// Opens a review and counts how often it asks to write and how often it is dismissed.
fn open_preview(cx: &mut VisualTestContext, is_production: bool) -> (Rc<Cell<usize>>, Rc<Cell<usize>>) {
    let commits = Rc::new(Cell::new(0));
    let dismissals = Rc::new(Cell::new(0));
    let (committed, dismissed) = (commits.clone(), dismissals.clone());
    open(cx, move |window, cx| {
        open_review(
            preview(is_production),
            |_| (false, None),
            move |_, _| committed.set(committed.get() + 1),
            move |_, _| dismissed.set(dismissed.get() + 1),
            window,
            cx,
        )
    });
    (commits, dismissals)
}

#[test]
fn return_writes_a_production_review_only_after_the_database_name_is_typed() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    let (commits, dismissals) = open_preview(cx, true);
    assert_eq!(focused_text(cx), Some(String::new()), "the database name field should have the keyboard");
    cx.simulate_input("sho");
    cx.simulate_keystrokes("enter");
    assert!(is_open(cx), "Return with the wrong name should keep the review open");
    assert_eq!((commits.get(), dismissals.get()), (0, 0));
    cx.simulate_input("p");
    cx.simulate_keystrokes("enter");
    assert_eq!((commits.get(), dismissals.get()), (1, 0));
    assert!(is_open(cx), "the review stays until the write succeeds");
    cx.simulate_keystrokes("escape");
    assert!(!is_open(cx));
    assert_eq!(dismissals.get(), 1);
}

#[test]
fn return_writes_a_review_that_needs_no_name() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    let (commits, dismissals) = open_preview(cx, false);
    cx.simulate_keystrokes("enter");
    assert_eq!((commits.get(), dismissals.get()), (1, 0));
}

#[test]
fn a_click_outside_the_review_keeps_it_open() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    let (_, dismissals) = open_preview(cx, false);
    click_outside(cx);
    assert!(is_open(cx));
    assert_eq!(dismissals.get(), 0);
}

fn column_values(name: &str, type_name: &str) -> ColumnFormValues {
    ColumnFormValues { name: name.into(), type_name: type_name.into(), is_nullable: true, ..ColumnFormValues::default() }
}

#[test]
fn the_column_form_opens_with_the_name_field_focused_and_return_reviews_only_when_complete() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    open(cx, |window, cx| open_column_form(None, column_values("", ""), DatabaseKind::MySql, WeakEntity::new_invalid(), window, cx));
    assert_eq!(focused_text(cx), Some(String::new()));
    cx.simulate_input("note");
    cx.simulate_keystrokes("enter");
    assert!(is_open(cx), "Return without a type should keep the form open");
    click_outside(cx);
    assert!(is_open(cx), "a click outside should keep the form open");
    assert_eq!(focused_text(cx), Some("note".into()));
}

#[test]
fn return_in_a_complete_column_form_reviews_it() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    open(cx, |window, cx| open_column_form(None, column_values("", "text"), DatabaseKind::MySql, WeakEntity::new_invalid(), window, cx));
    cx.simulate_input("note");
    cx.simulate_keystrokes("enter");
    assert!(!is_open(cx), "Return should go on to the review");
}

#[test]
fn the_index_form_opens_with_the_name_field_focused_and_return_needs_a_column() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    open(cx, |window, cx| open_index_form("orders".into(), vec!["id".into(), "status".into()], WeakEntity::new_invalid(), window, cx));
    assert_eq!(focused_text(cx), Some(String::new()));
    cx.simulate_input("idx_status");
    cx.simulate_keystrokes("enter");
    assert!(is_open(cx), "Return without a column should keep the form open");
    click_outside(cx);
    assert!(is_open(cx));
}

fn field(value: CellValue, type_name: &str) -> InspectedField {
    InspectedField { index: 1, name: "payload".into(), type_name: type_name.into(), value, cell: Some(GridCell::new(0, 1)), is_editable: true }
}

/// Collects what an editor applies.
fn applied() -> (Rc<RefCell<Vec<(GridCell, EditedValue)>>>, impl Fn(GridCell, EditedValue, &mut App) + 'static) {
    let values = Rc::new(RefCell::new(Vec::new()));
    let recorded = values.clone();
    (values, move |cell, value, _: &mut App| recorded.borrow_mut().push((cell, value)))
}

fn applied_text(values: &Rc<RefCell<Vec<(GridCell, EditedValue)>>>) -> Vec<String> {
    values
        .borrow()
        .iter()
        .map(|(_, value)| match value {
            EditedValue::Text(text) => text.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn the_value_editor_types_new_lines_with_return_and_applies_with_command_return() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    let (values, apply) = applied();
    open(cx, move |window, cx| open_field_editor(field(CellValue::Text("ab".into()), "text"), window, cx, apply));
    assert_eq!(focused_text(cx), Some("ab".into()), "the text should have the keyboard");
    cx.simulate_keystrokes("enter");
    assert!(is_open(cx), "Return should type a line break");
    click_outside(cx);
    assert!(is_open(cx), "a click outside should keep the editor open");
    cx.simulate_keystrokes("cmd-enter");
    assert!(!is_open(cx), "⌘↩ should apply and close");
    let texts = applied_text(&values);
    assert_eq!(texts.len(), 1);
    assert!(texts[0].contains('\n') && texts[0].replace('\n', "") == "ab", "{texts:?}");
}

#[test]
fn the_json_viewer_applies_with_command_return_and_ignores_return() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    let (values, apply) = applied();
    open(cx, move |window, cx| open_json_viewer(field(CellValue::Text("{\"a\":1}".into()), "json"), false, window, cx, apply));
    cx.simulate_keystrokes("enter");
    assert!(is_open(cx), "Return should not close the viewer");
    click_outside(cx);
    assert!(is_open(cx), "a click outside should keep the viewer open");
    cx.simulate_keystrokes("cmd-enter");
    assert!(!is_open(cx), "⌘↩ should apply and close");
    assert_eq!(applied_text(&values), vec!["{\"a\":1}".to_string()]);
}

#[test]
fn the_json_viewer_opens_invalid_json_in_the_text_view_with_the_keyboard_in_it() {
    let mut cx = TestAppContext::single();
    let cx = dialog_window(&mut cx);
    let (values, apply) = applied();
    open(cx, move |window, cx| open_json_viewer(field(CellValue::Text("{oops".into()), "json"), false, window, cx, apply));
    assert_eq!(focused_text(cx), Some("{oops".into()));
    cx.simulate_keystrokes("cmd-enter");
    assert!(is_open(cx), "invalid JSON cannot be applied");
    assert!(values.borrow().is_empty());
}
