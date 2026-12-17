use std::rc::Rc;

use juiz_core::SchemaObject;
use juiz_core::schema_change::TableChange;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use crate::connections::appearance::{default_button, push_button, sheet_field};
use crate::i18n::{tr, trf};
use crate::table_view::{ChangePreview, open_change_preview};
use crate::workspace::Workspace;

const NAME_FIELD_WIDTH: f32 = 320.;

/// A table name typed in Rename, without surrounding blanks; `None` when nothing is left or the name is unchanged.
fn new_table_name(typed: &str, current: &str) -> Option<String> {
    let trimmed = typed.trim();
    (!trimmed.is_empty() && trimmed != current).then(|| trimmed.to_string())
}

/// The state of an open Rename Table dialog.
struct RenameTableState {
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// Asks for the table's new name, then shows the statement that renames it.
pub(super) fn open_rename(workspace: Entity<Workspace>, object: SchemaObject, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Name")).default_value(object.name.clone()));
    let review: Rc<dyn Fn(&mut Window, &mut App)> = {
        let input = input.clone();
        Rc::new(move |window, cx| {
            let typed = input.read(cx).value().to_string();
            window.close_dialog(cx);
            if let Some(name) = new_table_name(&typed, &object.name) {
                open_preview(workspace.clone(), object.clone(), TableChange::Rename(name), window, cx);
            }
        })
    };
    let state = cx.new(|cx| {
        let review_on_return = review.clone();
        let subscription = cx.subscribe_in(&input, window, move |_: &mut RenameTableState, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                review_on_return(window, cx);
            }
        });
        RenameTableState { input: input.clone(), _subscription: subscription }
    });
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let input = state.read(cx).input.clone();
        let review_on_click = review.clone();
        dialog.w(px(NAME_FIELD_WIDTH + 40.)).p_0().close_button(false).child(
            div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .p(px(20.))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(tr("Rename Table")))
                .child(div().w(px(NAME_FIELD_WIDTH)).child(sheet_field(&input, cx)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(8.))
                        .child(push_button("rename-table-cancel").label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(default_button("rename-table-confirm").label(tr("Rename")).on_click(move |_, window, cx| review_on_click(window, cx))),
                ),
        )
    });
}

/// Shows the statement that drops the table and drops it when the user confirms.
pub(super) fn open_drop(workspace: Entity<Workspace>, object: SchemaObject, window: &mut Window, cx: &mut App) {
    open_preview(workspace, object, TableChange::Drop, window, cx);
}

fn open_preview(workspace: Entity<Workspace>, object: SchemaObject, change: TableChange, window: &mut Window, cx: &mut App) {
    let state = workspace.read(cx);
    let statements = change.statements(&object.table_reference(), &state.dialect());
    let (title, message) = match &change {
        TableChange::Rename(_) => (tr("Rename the table?"), tr("Queries that use the old name stop working.")),
        TableChange::Drop => (tr("Delete the table?"), trf("%@ and all of its rows are deleted. This cannot be undone.", &[&object.name])),
    };
    let preview = ChangePreview {
        title,
        message,
        sql: statements.iter().map(|statement| format!("{statement};")).collect::<Vec<_>>().join("\n"),
        commit_title: "RUN".into(),
        profile: state.profile().clone(),
        database: state.confirmation_name(),
        safe_mode: state.safe_mode(),
    };
    let running = workspace.clone();
    open_change_preview(
        preview,
        workspace,
        Workspace::is_applying_schema_change,
        move |window, cx| {
            let applying = running.update(cx, |workspace, cx| {
                workspace.set_error(None, cx);
                workspace.run_table_change(object.clone(), change.clone(), cx)
            });
            window
                .spawn(cx, async move |cx| {
                    if applying.await {
                        let _ = cx.update(|window, cx| window.close_dialog(cx));
                    }
                })
                .detach();
        },
        |_, _| {},
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::new_table_name;

    #[test]
    fn a_new_name_is_trimmed_and_must_differ_from_the_current_one() {
        assert_eq!(new_table_name("  members ", "people").as_deref(), Some("members"));
        assert_eq!(new_table_name("people", "people"), None);
        assert_eq!(new_table_name(" people ", "people"), None);
        assert_eq!(new_table_name("   ", "people"), None);
        assert_eq!(new_table_name("People", "people").as_deref(), Some("People"));
    }
}
