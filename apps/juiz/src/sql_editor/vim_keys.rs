//! Which keys the SQL editor hands to the Vim engine, and what the engine makes of them.

use crate::vim::{VimAction, VimEngine, VimMode};

/// What a key is to the Vim engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimKey {
    Escape,
    /// A typed character, with Shift applied. Return is `'\r'` and Backspace is `'\u{7f}'`.
    Character(char),
    /// Tab does nothing in normal mode and types a tab in insert mode.
    Tab,
    /// The editor handles the key as usual in both modes: shortcuts with Command, Control, Option or Fn, the
    /// arrow and page keys, and keys that type nothing.
    Editor,
}

/// The Vim meaning of a keystroke, from its GPUI key name, the character it types and whether Command, Control,
/// Option or Fn is held.
pub fn vim_key(key: &str, key_char: Option<&str>, has_command_modifier: bool) -> VimKey {
    if has_command_modifier {
        return VimKey::Editor;
    }
    match key {
        "escape" => VimKey::Escape,
        "enter" => VimKey::Character('\r'),
        "backspace" => VimKey::Character('\u{7f}'),
        "tab" => VimKey::Tab,
        "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" => VimKey::Editor,
        _ => key_char.and_then(|typed| typed.chars().next()).map_or(VimKey::Editor, VimKey::Character),
    }
}

/// What the engine does with `key` for `text` and a cursor at the byte offset `cursor`; `None` when the editor
/// handles the key without the engine.
pub fn vim_action(engine: &mut VimEngine, key: VimKey, text: &str, cursor: usize) -> Option<VimAction> {
    match key {
        VimKey::Escape => Some(engine.escape(text, cursor)),
        VimKey::Character(character) => Some(engine.handle(character, text, cursor)),
        VimKey::Tab => (engine.mode() == VimMode::Normal).then_some(VimAction::Consumed),
        VimKey::Editor => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{VimKey, vim_action, vim_key};
    use crate::vim::{VimAction, VimEngine, VimMode};

    #[test]
    fn keys_map_like_the_swift_editor() {
        assert_eq!(vim_key("escape", None, false), VimKey::Escape);
        assert_eq!(vim_key("enter", Some("\n"), false), VimKey::Character('\r'));
        assert_eq!(vim_key("backspace", None, false), VimKey::Character('\u{7f}'));
        assert_eq!(vim_key("4", Some("$"), false), VimKey::Character('$'));
        assert_eq!(vim_key("g", Some("G"), false), VimKey::Character('G'));
        assert_eq!(vim_key("space", Some(" "), false), VimKey::Character(' '));
        assert_eq!(vim_key("left", None, false), VimKey::Editor);
        assert_eq!(vim_key("enter", Some("\n"), true), VimKey::Editor);
        assert_eq!(vim_key("f5", None, false), VimKey::Editor);
    }

    #[test]
    fn normal_mode_never_lets_a_typed_character_through() {
        for character in (' '..='~').chain(['é', 'あ', '\r', '\u{7f}']) {
            let mut engine = VimEngine::default();
            let action = vim_action(&mut engine, VimKey::Character(character), "SELECT 1\nFROM t", 3);
            assert!(!matches!(action, Some(VimAction::PassThrough) | None), "{character:?} passed through");
        }
        let mut engine = VimEngine::default();
        assert_eq!(vim_action(&mut engine, VimKey::Tab, "x", 0), Some(VimAction::Consumed));
    }

    #[test]
    fn insert_mode_types_and_escape_returns_to_normal() {
        let mut engine = VimEngine::default();
        assert_eq!(vim_action(&mut engine, VimKey::Character('i'), "ab", 1), Some(VimAction::MoveCursor(1)));
        assert_eq!(engine.mode(), VimMode::Insert);
        assert_eq!(vim_action(&mut engine, VimKey::Character('x'), "ab", 1), Some(VimAction::PassThrough));
        assert_eq!(vim_action(&mut engine, VimKey::Tab, "ab", 1), None);
        assert_eq!(vim_action(&mut engine, VimKey::Escape, "ab", 1), Some(VimAction::MoveCursor(0)));
        assert_eq!(engine.mode(), VimMode::Normal);
    }
}
