use std::collections::BTreeMap;
use std::ops::Range;

/// A Vim command whose keys can be changed in Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimCommand {
    Left,
    Down,
    Up,
    Right,
    NextWord,
    PreviousWord,
    LineStart,
    LineEnd,
    FirstLine,
    LastLine,
    DeleteCharacter,
    DeleteLine,
    YankLine,
    Put,
    Undo,
    Insert,
    Append,
}

impl VimCommand {
    /// Every command, in the order Settings lists them.
    pub const ALL: [VimCommand; 17] = [
        VimCommand::Left,
        VimCommand::Down,
        VimCommand::Up,
        VimCommand::Right,
        VimCommand::NextWord,
        VimCommand::PreviousWord,
        VimCommand::LineStart,
        VimCommand::LineEnd,
        VimCommand::FirstLine,
        VimCommand::LastLine,
        VimCommand::DeleteCharacter,
        VimCommand::DeleteLine,
        VimCommand::YankLine,
        VimCommand::Put,
        VimCommand::Undo,
        VimCommand::Insert,
        VimCommand::Append,
    ];

    /// Stable identifier under which changed keys are saved.
    pub fn id(self) -> &'static str {
        match self {
            VimCommand::Left => "left",
            VimCommand::Down => "down",
            VimCommand::Up => "up",
            VimCommand::Right => "right",
            VimCommand::NextWord => "nextWord",
            VimCommand::PreviousWord => "previousWord",
            VimCommand::LineStart => "lineStart",
            VimCommand::LineEnd => "lineEnd",
            VimCommand::FirstLine => "firstLine",
            VimCommand::LastLine => "lastLine",
            VimCommand::DeleteCharacter => "deleteCharacter",
            VimCommand::DeleteLine => "deleteLine",
            VimCommand::YankLine => "yankLine",
            VimCommand::Put => "put",
            VimCommand::Undo => "undo",
            VimCommand::Insert => "insert",
            VimCommand::Append => "append",
        }
    }

    /// The English source of the name shown in Settings.
    pub fn title(self) -> &'static str {
        match self {
            VimCommand::Left => "Move Left",
            VimCommand::Down => "Move Down",
            VimCommand::Up => "Move Up",
            VimCommand::Right => "Move Right",
            VimCommand::NextWord => "Next Word",
            VimCommand::PreviousWord => "Previous Word",
            VimCommand::LineStart => "Start of Line",
            VimCommand::LineEnd => "End of Line",
            VimCommand::FirstLine => "First Line",
            VimCommand::LastLine => "Last Line",
            VimCommand::DeleteCharacter => "Delete Character",
            VimCommand::DeleteLine => "Delete Line",
            VimCommand::YankLine => "Yank Line",
            VimCommand::Put => "Put",
            VimCommand::Undo => "Undo",
            VimCommand::Insert => "Insert",
            VimCommand::Append => "Append",
        }
    }

    /// The built-in keys, as in Vim.
    pub fn default_keys(self) -> &'static str {
        match self {
            VimCommand::Left => "h",
            VimCommand::Down => "j",
            VimCommand::Up => "k",
            VimCommand::Right => "l",
            VimCommand::NextWord => "w",
            VimCommand::PreviousWord => "b",
            VimCommand::LineStart => "0",
            VimCommand::LineEnd => "$",
            VimCommand::FirstLine => "gg",
            VimCommand::LastLine => "G",
            VimCommand::DeleteCharacter => "x",
            VimCommand::DeleteLine => "dd",
            VimCommand::YankLine => "yy",
            VimCommand::Put => "p",
            VimCommand::Undo => "u",
            VimCommand::Insert => "i",
            VimCommand::Append => "a",
        }
    }

    fn is_vertical(self) -> bool {
        matches!(self, VimCommand::Down | VimCommand::Up)
    }
}

/// The keys of each [`VimCommand`]: one or two characters, upper and lower case told apart. No two commands have
/// the same keys, and no command's single key is the first of another command's two keys, so a key that starts
/// two keys always waits for the second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VimKeymap {
    keys: [String; VimCommand::ALL.len()],
}

/// Why keys cannot be given to a command, with the command they clash with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VimKeysConflict {
    /// The other command has the same keys.
    SameKeys(VimCommand),
    /// One of the two has a single key that is the first of the other's two keys.
    SameFirstKey(VimCommand),
}

impl Default for VimKeymap {
    fn default() -> Self {
        Self { keys: VimCommand::ALL.map(|command| command.default_keys().to_string()) }
    }
}

impl VimKeymap {
    /// The built-in keys with those changed in Settings, by command identifier. Changed keys that are not valid,
    /// or that clash with another command's, are left at the default.
    pub fn new(changed: &BTreeMap<String, String>) -> Self {
        let mut keymap = Self::default();
        for command in VimCommand::ALL {
            if let Some(keys) = changed.get(command.id()).filter(|keys| Self::is_valid(keys)) {
                keymap.keys[command as usize] = keys.clone();
            }
        }
        while let Some(command) = VimCommand::ALL
            .into_iter()
            .find(|command| keymap.keys(*command) != command.default_keys() && keymap.conflict(*command, keymap.keys(*command)).is_some())
        {
            keymap.keys[command as usize] = command.default_keys().to_string();
        }
        keymap
    }

    /// Whether `keys` can be the keys of a command: one or two characters, none of them a space or a control
    /// character.
    pub fn is_valid(keys: &str) -> bool {
        (1..=2).contains(&keys.chars().count()) && keys.chars().all(|character| !character.is_control() && !character.is_whitespace())
    }

    /// The keys of `command`.
    pub fn keys(&self, command: VimCommand) -> &str {
        &self.keys[command as usize]
    }

    /// What stops `keys` from being given to `command`, or `None` when they can be.
    pub fn conflict(&self, command: VimCommand, keys: &str) -> Option<VimKeysConflict> {
        let others = || VimCommand::ALL.into_iter().filter(move |other| *other != command);
        if let Some(other) = others().find(|other| self.keys(*other) == keys) {
            return Some(VimKeysConflict::SameKeys(other));
        }
        others()
            .find(|other| starts_pair(keys, self.keys(*other)) || starts_pair(self.keys(*other), keys))
            .map(VimKeysConflict::SameFirstKey)
    }

    fn command(&self, keys: &str) -> Option<VimCommand> {
        VimCommand::ALL.into_iter().find(|command| self.keys(*command) == keys)
    }

    /// Whether `key` is the first of a command's two keys.
    fn starts_two_keys(&self, key: char) -> bool {
        self.keys.iter().any(|keys| keys.chars().count() == 2 && keys.starts_with(key))
    }
}

/// Whether `single` is one key and the first of the two keys `pair`.
fn starts_pair(single: &str, pair: &str) -> bool {
    single.chars().count() == 1 && pair.chars().count() == 2 && pair.starts_with(single)
}

/// Whether keys type text or run Vim commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VimMode {
    #[default]
    Normal,
    Insert,
}

/// What the editor does with a key, worked out by [`VimEngine`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VimAction {
    /// Let the editor handle the key as usual.
    PassThrough,
    /// The key was used and nothing changes.
    Consumed,
    /// Put the cursor at this byte offset.
    MoveCursor(usize),
    /// Replace the byte range with the text and put the cursor at the byte offset.
    Replace { range: Range<usize>, text: String, cursor: usize },
    Undo,
}

/// A small subset of Vim for the SQL editor: normal and insert mode, the motions h j k l w b 0 $ gg G,
/// and the commands x dd yy p u i a. It works out what a key does from the text and the cursor; the editor applies it.
/// In normal mode the cursor sits on a character, so it never rests after the last character of a line.
/// Offsets are UTF-8 byte offsets on character boundaries.
#[derive(Clone, Debug, Default)]
pub struct VimEngine {
    mode: VimMode,
    pending: Option<char>,
    register: Option<(String, bool)>,
    desired_column: Option<usize>,
    keymap: VimKeymap,
}

/// A line of the text: where it starts, where its text ends before the line break, and where the next line starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Line {
    start: usize,
    end: usize,
    next: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharacterClass {
    Space,
    Word,
    Symbol,
}

impl VimEngine {
    /// An engine in normal mode that runs commands with the keys of `keymap`.
    pub fn new(keymap: VimKeymap) -> Self {
        Self { keymap, ..Self::default() }
    }

    pub fn mode(&self) -> VimMode {
        self.mode
    }

    pub fn keymap(&self) -> &VimKeymap {
        &self.keymap
    }

    /// Runs commands with the keys of `keymap` from now on, dropping a half-typed command.
    pub fn set_keymap(&mut self, keymap: VimKeymap) {
        self.keymap = keymap;
        self.pending = None;
    }

    /// Starts again in normal mode with nothing pending, keeping the register.
    pub fn reset(&mut self) {
        self.mode = VimMode::Normal;
        self.pending = None;
        self.desired_column = None;
    }

    /// Handles Escape: back to normal mode, one character to the left like Vim, or drops a half-typed command.
    pub fn escape(&mut self, text: &str, cursor: usize) -> VimAction {
        self.pending = None;
        self.desired_column = None;
        if self.mode != VimMode::Insert {
            return VimAction::Consumed;
        }
        self.mode = VimMode::Normal;
        let line = line_at(cursor, text);
        VimAction::MoveCursor(if cursor > line.start { previous(cursor, text) } else { cursor })
    }

    /// Handles a key typed without Command, Control or Option. `key` is the typed character, with Shift applied;
    /// Return is `'\r'` and Backspace is `'\u{7f}'`.
    pub fn handle(&mut self, key: char, text: &str, cursor: usize) -> VimAction {
        if self.mode != VimMode::Normal {
            return VimAction::PassThrough;
        }
        let cursor = floor_boundary(text, cursor.min(text.len()));
        let command = match self.pending.take() {
            Some(first) => self.keymap.command(&String::from_iter([first, key])),
            None if key == '\r' => return self.move_vertically(true, text, cursor, true),
            None if key == '\u{7f}' => Some(VimCommand::Left),
            None if self.keymap.starts_two_keys(key) => {
                self.pending = Some(key);
                return VimAction::Consumed;
            }
            None => self.keymap.command(key.encode_utf8(&mut [0; 4])),
        };
        if !command.is_some_and(VimCommand::is_vertical) {
            self.desired_column = None;
        }
        match command {
            Some(command) => self.run(command, text, cursor),
            None => VimAction::Consumed,
        }
    }

    fn run(&mut self, command: VimCommand, text: &str, cursor: usize) -> VimAction {
        match command {
            VimCommand::Left => {
                let line = line_at(cursor, text);
                VimAction::MoveCursor(if cursor > line.start { previous(cursor, text) } else { cursor })
            }
            VimCommand::Right => VimAction::MoveCursor(next(cursor, text).min(last_column(line_at(cursor, text), text))),
            VimCommand::Down => self.move_vertically(true, text, cursor, false),
            VimCommand::Up => self.move_vertically(false, text, cursor, false),
            VimCommand::NextWord => VimAction::MoveCursor(clamp_to_line(next_word_start(cursor, text), text)),
            VimCommand::PreviousWord => VimAction::MoveCursor(previous_word_start(cursor, text)),
            VimCommand::LineStart => VimAction::MoveCursor(line_at(cursor, text).start),
            VimCommand::LineEnd => VimAction::MoveCursor(last_column(line_at(cursor, text), text)),
            VimCommand::FirstLine => VimAction::MoveCursor(0),
            VimCommand::LastLine => VimAction::MoveCursor(line_at(last_line_location(text), text).start),
            VimCommand::DeleteLine => self.delete_line(text, cursor),
            VimCommand::YankLine => {
                let line = line_at(cursor, text);
                self.register = Some((format!("{}\n", &text[line.start..line.end]), true));
                VimAction::Consumed
            }
            VimCommand::DeleteCharacter => {
                let line = line_at(cursor, text);
                if cursor >= line.end {
                    return VimAction::Consumed;
                }
                let range = cursor..next(cursor, text);
                self.register = Some((text[range.clone()].to_string(), false));
                let new_end = line.end - range.len();
                let after = if cursor < new_end {
                    cursor
                } else if new_end > line.start {
                    previous(cursor, text)
                } else {
                    line.start
                };
                VimAction::Replace { range, text: String::new(), cursor: after }
            }
            VimCommand::Put => self.paste(text, cursor),
            VimCommand::Undo => VimAction::Undo,
            VimCommand::Insert => {
                self.mode = VimMode::Insert;
                VimAction::MoveCursor(cursor)
            }
            VimCommand::Append => {
                self.mode = VimMode::Insert;
                let line = line_at(cursor, text);
                VimAction::MoveCursor(if cursor < line.end { next(cursor, text) } else { cursor })
            }
        }
    }

    fn move_vertically(&mut self, down: bool, text: &str, cursor: usize, to_line_start: bool) -> VimAction {
        let line = line_at(cursor, text);
        let column = self.desired_column.unwrap_or(cursor - line.start);
        let target = if down {
            if !(line.next > line.end && line.next <= text.len() && line.next <= last_line_location(text)) {
                return VimAction::Consumed;
            }
            line_at(line.next, text)
        } else {
            if line.start == 0 {
                return VimAction::Consumed;
            }
            line_at(line.start - 1, text)
        };
        if to_line_start {
            self.desired_column = None;
            return VimAction::MoveCursor(target.start);
        }
        self.desired_column = Some(column);
        let wanted = floor_boundary(text, (target.start + column).min(text.len()));
        VimAction::MoveCursor(wanted.min(last_column(target, text)))
    }

    fn delete_line(&mut self, text: &str, cursor: usize) -> VimAction {
        let line = line_at(cursor, text);
        self.register = Some((format!("{}\n", &text[line.start..line.end]), true));
        if line.next > line.end {
            return VimAction::Replace { range: line.start..line.next, text: String::new(), cursor: line.start };
        }
        if line.start == 0 {
            return VimAction::Replace { range: 0..line.end, text: String::new(), cursor: 0 };
        }
        let previous_line = line_at(line.start - 1, text);
        VimAction::Replace { range: previous_line.end..line.end, text: String::new(), cursor: previous_line.start }
    }

    fn paste(&self, text: &str, cursor: usize) -> VimAction {
        let Some((register, linewise)) = &self.register else {
            return VimAction::Consumed;
        };
        let line = line_at(cursor, text);
        if *linewise {
            if line.next > line.end {
                return VimAction::Replace { range: line.next..line.next, text: register.clone(), cursor: line.next };
            }
            let body = register.strip_suffix('\n').unwrap_or(register);
            return VimAction::Replace { range: line.end..line.end, text: format!("\n{body}"), cursor: line.end + 1 };
        }
        let location = if cursor < line.end { next(cursor, text) } else { cursor };
        let last_character = register.char_indices().last().map(|(index, _)| index).unwrap_or(0);
        VimAction::Replace { range: location..location, text: register.clone(), cursor: location + last_character }
    }
}

fn floor_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn line_at(location: usize, text: &str) -> Line {
    let clamped = floor_boundary(text, location.min(text.len()));
    let start = text[..clamped].rfind('\n').map(|index| index + 1).unwrap_or(0);
    let (mut end, next) = match text[clamped..].find('\n') {
        Some(offset) => (clamped + offset, clamped + offset + 1),
        None => (text.len(), text.len()),
    };
    if end > start && text.as_bytes()[end - 1] == b'\r' {
        end -= 1;
    }
    Line { start, end, next }
}

fn last_column(line: Line, text: &str) -> usize {
    if line.end > line.start { previous(line.end, text) } else { line.start }
}

fn last_line_location(text: &str) -> usize {
    if text.ends_with('\n') { text.len() - 1 } else { text.len() }
}

fn next(location: usize, text: &str) -> usize {
    match text[location.min(text.len())..].chars().next() {
        Some(character) => location + character.len_utf8(),
        None => text.len(),
    }
}

fn previous(location: usize, text: &str) -> usize {
    match text[..location.min(text.len())].chars().next_back() {
        Some(character) => location - character.len_utf8(),
        None => 0,
    }
}

fn clamp_to_line(location: usize, text: &str) -> usize {
    location.min(last_column(line_at(location, text), text))
}

fn class_of(character: char) -> CharacterClass {
    if character.is_whitespace() {
        CharacterClass::Space
    } else if character == '_' || character.is_alphanumeric() || !character.is_ascii() {
        CharacterClass::Word
    } else {
        CharacterClass::Symbol
    }
}

fn next_word_start(location: usize, text: &str) -> usize {
    let mut index = location;
    let Some(first) = text[index.min(text.len())..].chars().next() else {
        return text.len();
    };
    let start = class_of(first);
    if start != CharacterClass::Space {
        while let Some(character) = text[index..].chars().next() {
            if class_of(character) != start {
                break;
            }
            index += character.len_utf8();
        }
    }
    while let Some(character) = text[index..].chars().next() {
        if class_of(character) != CharacterClass::Space {
            break;
        }
        index += character.len_utf8();
    }
    index.min(last_line_location(text))
}

fn previous_word_start(location: usize, text: &str) -> usize {
    let mut index = floor_boundary(text, location.min(text.len()));
    while let Some(character) = text[..index].chars().next_back() {
        if class_of(character) != CharacterClass::Space {
            break;
        }
        index -= character.len_utf8();
    }
    let Some(last) = text[..index].chars().next_back() else {
        return 0;
    };
    let kind = class_of(last);
    while let Some(character) = text[..index].chars().next_back() {
        if class_of(character) != kind {
            break;
        }
        index -= character.len_utf8();
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor_after(engine: &mut VimEngine, keys: &str, text: &str, cursor: usize) -> usize {
        let mut cursor = cursor;
        for key in keys.chars() {
            if let VimAction::MoveCursor(location) = engine.handle(key, text, cursor) {
                cursor = location;
            }
        }
        cursor
    }

    #[test]
    fn motions_stay_on_characters() {
        let text = "SELECT id\nFROM users\n";
        let mut engine = VimEngine::default();
        assert_eq!(cursor_after(&mut engine, "$", text, 0), 8);
        assert_eq!(cursor_after(&mut engine, "l", text, 8), 8);
        assert_eq!(cursor_after(&mut engine, "j", text, 8), 18);
        assert_eq!(cursor_after(&mut engine, "0", text, 18), 10);
        assert_eq!(cursor_after(&mut engine, "w", text, 0), 7);
        assert_eq!(cursor_after(&mut engine, "b", text, 7), 0);
        assert_eq!(cursor_after(&mut engine, "G", text, 0), 10);
        assert_eq!(cursor_after(&mut engine, "gg", text, 14), 0);
    }

    #[test]
    fn vertical_moves_remember_the_column() {
        let text = "abcdef\nab\nabcdef";
        let mut engine = VimEngine::default();
        let on_short = cursor_after(&mut engine, "j", text, 4);
        assert_eq!(on_short, 8);
        assert_eq!(cursor_after(&mut engine, "j", text, on_short), 14);
    }

    #[test]
    fn deletes_and_pastes_lines() {
        let text = "one\ntwo\nthree";
        let mut engine = VimEngine::default();
        assert_eq!(engine.handle('d', text, 5), VimAction::Consumed);
        assert_eq!(engine.handle('d', text, 5), VimAction::Replace { range: 4..8, text: String::new(), cursor: 4 });
        assert_eq!(engine.handle('p', "one\nthree", 0), VimAction::Replace { range: 4..4, text: "two\n".into(), cursor: 4 });
        assert_eq!(engine.handle('p', "one\nthree", 6), VimAction::Replace { range: 9..9, text: "\ntwo".into(), cursor: 10 });
    }

    #[test]
    fn deleting_the_last_line_takes_the_break_before_it() {
        let mut engine = VimEngine::default();
        engine.handle('d', "one\ntwo", 5);
        assert_eq!(engine.handle('d', "one\ntwo", 5), VimAction::Replace { range: 3..7, text: String::new(), cursor: 0 });
    }

    #[test]
    fn x_removes_a_whole_character_and_keeps_it() {
        let text = "aé";
        let mut engine = VimEngine::default();
        assert_eq!(engine.handle('x', text, 1), VimAction::Replace { range: 1..3, text: String::new(), cursor: 0 });
        assert_eq!(engine.handle('p', "a", 0), VimAction::Replace { range: 1..1, text: "é".into(), cursor: 1 });
    }

    #[test]
    fn insert_mode_passes_keys_and_escape_steps_back() {
        let mut engine = VimEngine::default();
        assert_eq!(engine.handle('a', "ab", 0), VimAction::MoveCursor(1));
        assert_eq!(engine.mode(), VimMode::Insert);
        assert_eq!(engine.handle('x', "ab", 1), VimAction::PassThrough);
        assert_eq!(engine.escape("ab", 2), VimAction::MoveCursor(1));
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(engine.handle('z', "ab", 1), VimAction::Consumed);
    }

    fn keymap(changes: &[(&str, &str)]) -> VimKeymap {
        VimKeymap::new(&changes.iter().map(|(id, keys)| (id.to_string(), keys.to_string())).collect::<BTreeMap<_, _>>())
    }

    #[test]
    fn changed_keys_run_their_commands_and_the_old_keys_do_nothing() {
        let text = "SELECT id\nFROM users\n";
        let mut engine = VimEngine::new(keymap(&[("left", "n"), ("deleteLine", "dx")]));
        assert_eq!(cursor_after(&mut engine, "n", text, 3), 2);
        assert_eq!(engine.handle('h', text, 3), VimAction::Consumed);
        assert_eq!(engine.handle('\u{7f}', text, 3), VimAction::MoveCursor(2));
        assert_eq!(engine.handle('d', text, 3), VimAction::Consumed);
        assert_eq!(engine.handle('d', text, 3), VimAction::Consumed);
        assert_eq!(engine.handle('d', text, 3), VimAction::Consumed);
        assert_eq!(engine.handle('x', text, 3), VimAction::Replace { range: 0..10, text: String::new(), cursor: 0 });
    }

    #[test]
    fn keys_can_be_swapped_and_case_tells_them_apart() {
        let text = "one\ntwo\nthree";
        let mut engine = VimEngine::new(keymap(&[("firstLine", "G"), ("lastLine", "gg"), ("left", "l"), ("right", "h")]));
        assert_eq!(cursor_after(&mut engine, "gg", text, 0), 8);
        assert_eq!(cursor_after(&mut engine, "G", text, 9), 0);
        assert_eq!(cursor_after(&mut engine, "l", text, 9), 8);
        assert_eq!(cursor_after(&mut engine, "h", text, 9), 10);
    }

    #[test]
    fn a_new_keymap_drops_a_half_typed_command() {
        let mut engine = VimEngine::default();
        assert_eq!(engine.handle('d', "one\ntwo", 5), VimAction::Consumed);
        engine.set_keymap(keymap(&[("deleteLine", "D")]));
        assert_eq!(engine.handle('d', "one\ntwo", 5), VimAction::Consumed);
        assert_eq!(engine.handle('D', "one\ntwo", 5), VimAction::Replace { range: 3..7, text: String::new(), cursor: 0 });
    }

    #[test]
    fn invalid_or_clashing_changes_keep_the_default() {
        let keymap = keymap(&[("left", "l"), ("down", "abc"), ("up", ""), ("insert", " "), ("append", "d"), ("unknown", "q")]);
        assert_eq!(keymap, VimKeymap::default());
        assert!(!VimKeymap::is_valid("\t"));
        assert!(VimKeymap::is_valid("é"));
    }

    #[test]
    fn conflicts_name_the_other_command() {
        let keymap = VimKeymap::default();
        assert!(VimCommand::ALL.into_iter().all(|command| keymap.conflict(command, keymap.keys(command)).is_none()));
        assert_eq!(keymap.conflict(VimCommand::Left, "n"), None);
        assert_eq!(keymap.conflict(VimCommand::Left, "gh"), None);
        assert_eq!(keymap.conflict(VimCommand::Left, "l"), Some(VimKeysConflict::SameKeys(VimCommand::Right)));
        assert_eq!(keymap.conflict(VimCommand::Left, "yy"), Some(VimKeysConflict::SameKeys(VimCommand::YankLine)));
        assert_eq!(keymap.conflict(VimCommand::Left, "d"), Some(VimKeysConflict::SameFirstKey(VimCommand::DeleteLine)));
        assert_eq!(keymap.conflict(VimCommand::Left, "xh"), Some(VimKeysConflict::SameFirstKey(VimCommand::DeleteCharacter)));
        assert_eq!(keymap.conflict(VimCommand::DeleteCharacter, "g"), Some(VimKeysConflict::SameFirstKey(VimCommand::FirstLine)));
    }
}
