use gpui_kit::{ClipboardItem, Entity, TestAppContext, VisualTestContext};

use super::SqlEditor;
use crate::settings::Settings;
use crate::vim::VimMode;

/// An editor with Vim key bindings on, showing `text` in a test window with keyboard focus.
fn vim_editor_on_screen<'a>(cx: &'a mut TestAppContext, text: &str) -> (Entity<SqlEditor>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::component::init(cx);
        cx.set_global(Settings { vim_key_bindings: true, ..Settings::default() });
    });
    let (editor, cx) = cx.add_window_view(|window, cx| SqlEditor::new(window, cx));
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.set_text(text, window, cx);
            editor.focus(window, cx);
        })
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (editor, cx)
}

fn text(editor: &Entity<SqlEditor>, cx: &mut VisualTestContext) -> String {
    editor.read_with(cx, |editor, cx| editor.text(cx))
}

fn is_read_only(editor: &Entity<SqlEditor>, cx: &mut VisualTestContext) -> bool {
    editor.read_with(cx, |editor, cx| editor.state.read(cx).presentation().is_readonly())
}

#[test]
fn command_v_pastes_in_normal_mode() {
    let mut cx = TestAppContext::single();
    let (editor, cx) = vim_editor_on_screen(&mut cx, "SELECT 1");
    assert_eq!(editor.read_with(cx, |editor, _| editor.vim_mode()), Some(VimMode::Normal));
    cx.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("abc ".into()));
        editor.update(cx, |editor, cx| editor.set_cursor(0, window, cx));
    });

    cx.simulate_keystrokes("cmd-v");
    assert_eq!(text(&editor, cx), "abc SELECT 1");
    assert_eq!(editor.read_with(cx, |editor, _| editor.vim_mode()), Some(VimMode::Normal));
    assert!(is_read_only(&editor, cx));

    cx.simulate_keystrokes("x");
    assert_eq!(text(&editor, cx), "abc ELECT 1", "x in normal mode still deletes instead of typing");
}

#[test]
fn command_x_cuts_in_normal_mode() {
    let mut cx = TestAppContext::single();
    let (editor, cx) = vim_editor_on_screen(&mut cx, "SELECT 1");
    cx.update(|window, cx| editor.update(cx, |editor, cx| editor.set_selection(0..7, window, cx)));

    cx.simulate_keystrokes("cmd-x");
    assert_eq!(text(&editor, cx), "1");
    assert_eq!(cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())), Some("SELECT ".to_string()));
    assert!(is_read_only(&editor, cx));
}

#[test]
fn vim_keys_changed_in_settings_work_in_an_open_editor() {
    let mut cx = TestAppContext::single();
    let (editor, cx) = vim_editor_on_screen(&mut cx, "SELECT 1\nFROM t");
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| editor.set_cursor(0, window, cx));
        Settings::update(cx, |settings| {
            settings.vim_keys.insert("deleteCharacter".into(), "s".into());
            settings.vim_keys.insert("deleteLine".into(), "zz".into());
        });
    });

    cx.simulate_keystrokes("x");
    assert_eq!(text(&editor, cx), "SELECT 1\nFROM t", "x does nothing once its command has other keys");
    cx.simulate_keystrokes("s");
    assert_eq!(text(&editor, cx), "ELECT 1\nFROM t");
    cx.simulate_keystrokes("z z");
    assert_eq!(text(&editor, cx), "FROM t");
    assert!(is_read_only(&editor, cx));
}

#[test]
fn a_see_through_editor_paints_its_ground_once_and_no_opaque_gutter() {
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        gpui_kit::component::init(cx);
        cx.set_global(Settings { window_opacity: 0.8, ..Settings::default() });
        crate::theme::install(cx);
    });
    let (editor, cx) = cx.add_window_view(|window, cx| SqlEditor::new(window, cx));
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.set_text("SELECT 1;\n\nSELECT 2\nFROM dual;", window, cx);
            editor.focus(window, cx);
        })
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let faults = cx.update(|window, _| crate::theme::ground_checks::faults(window, 0.8));
    assert!(faults.grounds > 0, "the editor paints no see-through ground");
    assert!(faults.is_empty(), "{}", faults.summary());
    let opaque_grounds = cx.update(|window, cx| {
        let content = crate::theme::palette(cx).content;
        window.painted_quads().iter().filter(|quad| quad.background.as_solid() == Some(content)).count()
    });
    assert_eq!(opaque_grounds, 0, "the gutter paints the opaque ground of the editor");
}
