//! The SQL editor: the component code editor with SQL highlighting, the shading of the statement Run would
//! execute, problems underlined while typing, Vim keys, and views of one text in both panes of a split.
//!
//! Each [`SqlEditor`] owns one editor component state. Editors made with [`SqlEditor::mirror`] share a
//! [`document::Document`] with their source: an edit typed in one view is recorded in the document and applied to
//! the other views, and undo and redo come from the document, so they work the same from every view.

mod completion;
mod document;
#[cfg(all(test, feature = "snapshot"))]
mod interaction_tests;
mod messages;
pub(crate) mod palette;
mod vim_keys;

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use juiz_core::DatabaseKind;
use juiz_sql::splitter::{split, statement_at};
use juiz_sql::{SqlCompletionCatalog, SqlDiagnostic, SqlDiagnosticSeverity, SqlFormatOptions, SqlKeywordCase, SqlStatement};
use gpui_kit::component::highlighter::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::input::{Cut, Editor, EditorState, GutterStyle, InputEdit, InputEditsEvent, InputEvent, Paste, Redo, Rope, RopeExt as _, Undo};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::theme::Theme;
use gpui_kit::*;

use self::document::{Document, TextEdit, adjust_range, apply_all, diff, edits_in_order};
use self::vim_keys::{VimKey, vim_action, vim_key};
use crate::settings::{KeywordCase, Settings};
use crate::theme::{CODE_FONT, ground_palette, is_see_through, palette};
use crate::vim::{VimAction, VimEngine, VimKeymap, VimMode};

/// How long typing has to pause before the SQL is checked again.
const DIAGNOSTICS_DELAY: Duration = Duration::from_millis(300);
/// Width of the accent bar on the left edge of the statement shading.
const STATEMENT_BAR_WIDTH: Pixels = px(3.);
/// The font of the line numbers, the system font as in the Swift editor's gutter.
const LINE_NUMBER_FONT: &str = ".SystemUIFont";
/// How much smaller the line numbers are than the text, as the Swift editor's ruler font.
const LINE_NUMBER_SIZE_REDUCTION: Pixels = px(0.75);
/// How strongly the line numbers other than the current line's are drawn, as in the Swift editor.
const LINE_NUMBER_OPACITY: f32 = 0.35;
/// Space before the line numbers in the Swift editor's gutter.
const SWIFT_GUTTER_LEADING: Pixels = px(20.);
/// Space in the Swift editor's gutter from the end of the line numbers to the text: the gutter's trailing inset,
/// the folding ribbon and the padding before it.
const SWIFT_GUTTER_TRAILING: Pixels = px(12. + 7. + 4.);
/// The fixed advance of a line number digit in the Swift editor's ruler font, per point of the text size, and the
/// constant added to it.
const SWIFT_DIGIT_ADVANCE: f32 = 0.49;
const SWIFT_DIGIT_ADVANCE_EXTRA: Pixels = px(0.1);
/// The component's own inset before the line numbers, at the editor's smallest size.
const COMPONENT_GUTTER_INSET: Pixels = px(4.);
/// The width of the component's column of folding controls after the line numbers.
const COMPONENT_FOLD_COLUMN: Pixels = px(18.);
/// The fewest and the most digits the component reserves for line numbers.
const COMPONENT_LINE_NUMBER_DIGITS: std::ops::RangeInclusive<usize> = 3..=9;
/// The space above the first line, as the Swift editor's text inset.
const TOP_PADDING: Pixels = px(1.);
/// The line height as a multiple of the font's own, as the Swift editor's default.
const LINE_HEIGHT_MULTIPLE: f32 = 1.2;

/// A problem found in the SQL, for the summary under the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorProblem {
    /// The line it starts on, counted from one.
    pub line: usize,
    /// The UTF-8 byte range it underlines.
    pub range: Range<usize>,
    pub message: String,
    pub is_error: bool,
}

/// What an [`SqlEditor`] reports to the view holding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SqlEditorEvent {
    /// The text of this editor changed, by typing in it or in another view of the same text. Not sent by
    /// [`SqlEditor::set_text`].
    Changed,
    /// Vim key bindings are on and the mode changed, or they were just turned on.
    VimModeChanged(VimMode),
    /// Vim key bindings were turned off in Settings.
    VimDisabled,
    /// The editor got keyboard focus, so commands should act on it.
    Focused,
}

/// The SQL spelling statements are split with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dialect {
    kind: DatabaseKind,
    backslash_escapes: bool,
}

/// The statements of one revision of the text, split with one dialect.
struct StatementCache {
    revision: u64,
    dialect: Dialect,
    statements: Rc<Vec<SqlStatement>>,
}

/// What the views of one text share.
struct Shared {
    document: Document,
    /// The editor component states of the views; dropped views are pruned when the list is read.
    views: Vec<WeakEntity<EditorState>>,
    dialect: Option<Dialect>,
    catalog: Option<Arc<SqlCompletionCatalog>>,
    statements: Option<StatementCache>,
    /// The problems last found, with the revision of the text they were found in.
    diagnostics: Option<(u64, Rc<Vec<SqlDiagnostic>>)>,
    diagnostics_task: Option<Task<()>>,
}

/// A handle on what the views of one text share.
#[derive(Clone)]
struct SharedText {
    inner: Rc<RefCell<Shared>>,
    /// Set while edits are applied to the views, so that applying them does not open completion.
    applying: Rc<Cell<bool>>,
}

impl SharedText {
    fn new() -> Self {
        Self {
            inner: Rc::new(RefCell::new(Shared {
                document: Document::default(),
                views: Vec::new(),
                dialect: None,
                catalog: None,
                statements: None,
                diagnostics: None,
                diagnostics_task: None,
            })),
            applying: Rc::new(Cell::new(false)),
        }
    }

    /// The views that still exist.
    fn views(&self) -> Vec<Entity<EditorState>> {
        let mut shared = self.inner.borrow_mut();
        shared.views.retain(|view| view.upgrade().is_some());
        shared.views.iter().filter_map(WeakEntity::upgrade).collect()
    }

    /// The statements of the text, split with the dialect; empty before a dialect is set.
    fn statements(&self) -> Rc<Vec<SqlStatement>> {
        let mut shared = self.inner.borrow_mut();
        let Some(dialect) = shared.dialect else {
            return Rc::default();
        };
        let revision = shared.document.revision();
        if let Some(cache) = &shared.statements
            && cache.revision == revision
            && cache.dialect == dialect
        {
            return cache.statements.clone();
        }
        let statements = Rc::new(split(shared.document.text(), dialect.kind, dialect.backslash_escapes));
        shared.statements = Some(StatementCache { revision, dialect, statements: statements.clone() });
        statements
    }

    fn dialect(&self) -> Option<Dialect> {
        self.inner.borrow().dialect
    }

    fn text(&self) -> String {
        self.inner.borrow().document.text().to_string()
    }
}

/// The SQL editor view. Create it with `cx.new(|cx| SqlEditor::new(window, cx))`, or with [`SqlEditor::mirror`]
/// for a second view of the same text.
pub struct SqlEditor {
    state: Entity<EditorState>,
    shared: SharedText,
    vim: VimEngine,
    /// `None` while Vim key bindings are off.
    vim_mode: Option<VimMode>,
    shows_diagnostics: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SqlEditorEvent> for SqlEditor {}

impl SqlEditor {
    /// An empty editor with a text of its own.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::build(SharedText::new(), None, window, cx)
    }

    /// A second view of `source`'s text, for the other pane of a split. Edits in either view appear in both,
    /// undo and redo work from either, and each view keeps its own cursor, scroll position and Vim mode.
    /// The new view starts with `source`'s selection.
    pub fn mirror(source: &Entity<SqlEditor>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (shared, selection) = {
            let source = source.read(cx);
            (source.shared.clone(), source.state.read(cx).selected_range())
        };
        Self::build(shared, Some(selection), window, cx)
    }

    fn build(shared: SharedText, selection: Option<Range<usize>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        palette::install(cx);
        let text = shared.text();
        let vim_mode = Settings::get(cx).vim_key_bindings.then_some(VimMode::Normal);
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx).language("sql").soft_wrap(false).default_value(text);
            state.lsp_mut().completion_menu.max_width = px(480.);
            state.lsp_mut().completion_provider = Some(completion::SqlCompletion::new(shared.clone()));
            state.set_readonly(vim_mode == Some(VimMode::Normal), cx);
            if let Some(selection) = selection {
                state.set_selected_range(selection, cx);
            }
            state
        });
        shared.inner.borrow_mut().views.push(state.downgrade());

        let editor = cx.weak_entity();
        let subscriptions = vec![
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.subscribe_in(&state, window, Self::on_edits),
            cx.subscribe(&state, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Focus) {
                    cx.emit(SqlEditorEvent::Focused);
                }
            }),
            cx.observe_global::<Settings>(Self::on_settings_changed),
            cx.intercept_keystrokes(move |event: &KeystrokeEvent, window: &mut Window, cx: &mut App| {
                let consumed = editor.update(cx, |editor, cx| editor.intercept_key(&event.keystroke, window, cx)).unwrap_or(false);
                if consumed {
                    cx.stop_propagation();
                }
            }),
        ];
        let editor = Self {
            state,
            shared,
            vim: VimEngine::new(VimKeymap::new(&Settings::get(cx).vim_keys)),
            vim_mode,
            shows_diagnostics: Settings::get(cx).shows_diagnostics,
            _subscriptions: subscriptions,
        };
        editor.show_last_diagnostics(cx);
        editor
    }

    /// Sets the server kind and string escaping that statements are split, checked, completed and formatted with.
    /// Views of the same text share it.
    pub fn set_dialect(&mut self, kind: DatabaseKind, backslash_escapes: bool, cx: &mut Context<Self>) {
        let dialect = Some(Dialect { kind, backslash_escapes });
        {
            let mut shared = self.shared.inner.borrow_mut();
            if shared.dialect == dialect {
                return;
            }
            shared.dialect = dialect;
        }
        self.refresh_views(cx);
        schedule_diagnostics(&self.shared, Duration::ZERO, cx);
    }

    /// Sets the tables, columns and foreign keys that completion offers and the checks look names up in.
    /// Views of the same text share it.
    pub fn set_catalog(&mut self, catalog: SqlCompletionCatalog, cx: &mut Context<Self>) {
        self.shared.inner.borrow_mut().catalog = Some(Arc::new(catalog));
        schedule_diagnostics(&self.shared, Duration::ZERO, cx);
    }

    /// The text.
    pub fn text(&self, _cx: &App) -> String {
        self.shared.text()
    }

    /// Replaces the text, as when a tab or a file is loaded, and forgets the undo history. The cursor goes to the
    /// start. Sends no [`SqlEditorEvent::Changed`].
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        {
            let mut shared = self.shared.inner.borrow_mut();
            shared.document.reset(text);
            shared.diagnostics = None;
        }
        for view in self.shared.views() {
            view.update(cx, |state, cx| state.set_value(text.to_string(), window, cx));
        }
        schedule_diagnostics(&self.shared, Duration::ZERO, cx);
    }

    /// Replaces the whole text as one step that undo takes back, as Format SQL does. Cursors keep their places
    /// outside the changed part.
    pub fn replace_text_undoable(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = diff(&self.shared.text(), text) else {
            return;
        };
        self.edit_document(vec![edit], None, window, cx);
    }

    /// Puts `text` in place of the selection, or at the cursor, and puts the cursor after it.
    pub fn insert_at_cursor(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.state.read(cx).selected_range();
        let cursor = selection.start + text.len();
        self.edit_document(vec![TextEdit::new(selection, text)], Some(cursor..cursor), window, cx);
    }

    /// The selected UTF-8 byte range, or `None` when nothing is selected.
    pub fn selected_range(&self, cx: &App) -> Option<Range<usize>> {
        let range = self.state.read(cx).selected_range();
        (!range.is_empty()).then_some(range)
    }

    /// Puts the cursor at a UTF-8 byte offset and scrolls it into view.
    pub fn set_cursor(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.set_selection(offset..offset, window, cx);
    }

    /// Selects a UTF-8 byte range, such as a statement that failed, and scrolls it into view.
    pub fn set_selection(&mut self, range: Range<usize>, _window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| state.set_selected_range(range, cx));
    }

    /// Gives the editor keyboard focus.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }

    /// The statements of the text, split with the dialect. Empty before [`Self::set_dialect`].
    pub fn statements(&self, _cx: &App) -> Vec<SqlStatement> {
        self.shared.statements().as_ref().clone()
    }

    /// The statement Run Statement at Cursor executes: the one holding the cursor, or the closest one before it.
    pub fn statement_at_cursor(&self, cx: &App) -> Option<SqlStatement> {
        let cursor = self.state.read(cx).cursor();
        statement_at(cursor, &self.shared.statements()).cloned()
    }

    /// The statements of the selected text, split with the dialect, with their ranges in the whole text.
    pub fn selection_statements(&self, cx: &App) -> Vec<SqlStatement> {
        let (Some(range), Some(dialect)) = (self.selected_range(cx), self.shared.dialect()) else {
            return Vec::new();
        };
        let text = self.shared.text();
        let Some(selected) = text.get(range.clone()) else {
            return Vec::new();
        };
        split(selected, dialect.kind, dialect.backslash_escapes)
            .into_iter()
            .map(|statement| SqlStatement {
                range: statement.range.start + range.start..statement.range.end + range.start,
                text: statement.text,
            })
            .collect()
    }

    /// Formats the selection, or the whole text when nothing is selected, as one undoable step. Does nothing
    /// before [`Self::set_dialect`].
    pub fn format(&mut self, keyword_case: KeywordCase, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialect) = self.shared.dialect() else {
            return;
        };
        let text = self.shared.text();
        let target = format_target(&text, self.state.read(cx).selected_range());
        let source = &text[target.clone()];
        let options = SqlFormatOptions { keyword_case: sql_keyword_case(keyword_case), ..SqlFormatOptions::default() };
        let formatted = juiz_sql::formatter::format(source, dialect.kind, options);
        if formatted.is_empty() || formatted == source {
            return;
        }
        if target.len() == text.len() {
            if let Some(edit) = diff(&text, &formatted) {
                self.edit_document(vec![edit], None, window, cx);
            }
        } else {
            let selection = target.start..target.start + formatted.len();
            self.edit_document(vec![TextEdit::new(target, formatted)], Some(selection), window, cx);
        }
    }

    /// Takes back the last change of the text, made in this view or another view of it.
    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let step = {
            let mut shared = self.shared.inner.borrow_mut();
            let before = shared.document.text().to_string();
            shared.document.undo().map(|(edits, cursor)| (edits, cursor, before))
        };
        if let Some((edits, cursor, before)) = step {
            self.apply_to_views(&edits, &before, Some(cursor..cursor), false, window, cx);
            schedule_diagnostics(&self.shared, DIAGNOSTICS_DELAY, cx);
        }
    }

    /// Makes the last undone change again.
    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let step = {
            let mut shared = self.shared.inner.borrow_mut();
            let before = shared.document.text().to_string();
            shared.document.redo().map(|(edits, cursor)| (edits, cursor, before))
        };
        if let Some((edits, cursor, before)) = step {
            self.apply_to_views(&edits, &before, Some(cursor..cursor), false, window, cx);
            schedule_diagnostics(&self.shared, DIAGNOSTICS_DELAY, cx);
        }
    }

    /// Records edits typed in this view and applies them to the other views. Edits applied from the document come
    /// back here too; the text then already matches the document.
    fn on_edits(&mut self, _: &Entity<EditorState>, event: &InputEditsEvent, window: &mut Window, cx: &mut Context<Self>) {
        let composing = self.state.update(cx, |state, cx| state.marked_text_range(window, cx).is_some());
        if composing {
            return;
        }
        let current = self.state.read(cx).text().clone();
        let reported: Vec<(Range<usize>, String)> = event.edits().iter().filter_map(|(edit, after)| reported_edit(edit, after)).collect();
        let change = {
            let mut shared = self.shared.inner.borrow_mut();
            if rope_matches(&current, shared.document.text()) {
                None
            } else {
                let before = shared.document.text().to_string();
                let current = current.to_string();
                let edits = edits_in_order(&before, reported)
                    .filter(|(_, after)| *after == current)
                    .map(|(edits, _)| edits)
                    .or_else(|| diff(&before, &current).map(|edit| vec![edit]))
                    .unwrap_or_default();
                if !shared.document.edit(edits.clone()) {
                    shared.document.reset(current.clone());
                    Some((vec![TextEdit::new(0..before.len(), current)], before))
                } else {
                    Some((edits, before))
                }
            }
        };
        cx.emit(SqlEditorEvent::Changed);
        if let Some((edits, before)) = change {
            self.apply_to_views(&edits, &before, None, true, window, cx);
            schedule_diagnostics(&self.shared, DIAGNOSTICS_DELAY, cx);
        }
    }

    /// Applies `edits` made from this view, other than typing, to the document and every view, as one undo step.
    /// `cursor` is the selection this view gets; without it, this view's selection follows the edits.
    fn edit_document(&mut self, edits: Vec<TextEdit>, cursor: Option<Range<usize>>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let before = {
            let mut shared = self.shared.inner.borrow_mut();
            let before = shared.document.text().to_string();
            shared.document.break_joining();
            if !shared.document.edit(edits.clone()) {
                return false;
            }
            shared.document.break_joining();
            before
        };
        self.apply_to_views(&edits, &before, cursor, false, window, cx);
        schedule_diagnostics(&self.shared, DIAGNOSTICS_DELAY, cx);
        true
    }

    /// Applies `edits`, made to `before`, to the views. This view, unless skipped, gets `cursor`; the others keep
    /// their selections, moved along with the edits, and their scroll positions.
    fn apply_to_views(
        &self,
        edits: &[TextEdit],
        before: &str,
        cursor: Option<Range<usize>>,
        skip_self: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let views = self.shared.views();
        self.shared.applying.set(true);
        for view in views {
            let own = view == self.state;
            if own && skip_self {
                continue;
            }
            apply_edits(&view, edits, before, if own { cursor.clone() } else { None }, window, cx);
        }
        self.shared.applying.set(false);
    }

    /// Repaints every view of the text, as after the dialect changed what the statement shading covers.
    fn refresh_views(&self, cx: &mut App) {
        for view in self.shared.views() {
            view.update(cx, |_, cx| cx.notify());
        }
    }

    fn show_last_diagnostics(&self, cx: &mut App) {
        let (text, diagnostics) = {
            let shared = self.shared.inner.borrow();
            match &shared.diagnostics {
                Some((revision, diagnostics)) if *revision == shared.document.revision() => {
                    (shared.document.text().to_string(), diagnostics.clone())
                }
                _ => return,
            }
        };
        show_diagnostics_in_view(&self.state, &diagnostics, &text, cx);
    }

    fn on_settings_changed(&mut self, cx: &mut Context<Self>) {
        let settings = Settings::get(cx);
        let (shows_diagnostics, vim_key_bindings) = (settings.shows_diagnostics, settings.vim_key_bindings);
        let keymap = VimKeymap::new(&settings.vim_keys);
        if *self.vim.keymap() != keymap {
            self.vim.set_keymap(keymap);
        }
        if shows_diagnostics != self.shows_diagnostics {
            self.shows_diagnostics = shows_diagnostics;
            schedule_diagnostics(&self.shared, Duration::ZERO, cx);
        }
        match (vim_key_bindings, self.vim_mode) {
            (true, None) => {
                self.vim.reset();
                self.set_vim_mode(Some(VimMode::Normal), cx);
            }
            (false, Some(_)) => self.set_vim_mode(None, cx),
            _ => {}
        }
        cx.notify();
    }

    fn set_vim_mode(&mut self, mode: Option<VimMode>, cx: &mut Context<Self>) {
        if self.vim_mode == mode {
            return;
        }
        self.vim_mode = mode;
        let read_only = mode == Some(VimMode::Normal);
        self.state.update(cx, |state, cx| state.set_readonly(read_only, cx));
        self.shared.inner.borrow_mut().document.break_joining();
        cx.emit(match mode {
            Some(mode) => SqlEditorEvent::VimModeChanged(mode),
            None => SqlEditorEvent::VimDisabled,
        });
        cx.notify();
    }

    fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.state.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Hands a keystroke to the Vim engine while Vim key bindings are on and this editor has focus. Returns whether
    /// the key was used, in which case it must not reach the editor: in normal mode typed characters are never
    /// inserted. Keys with Command, Control, Option or Fn, and keys typed while an input method composes text, go
    /// to the editor unchanged.
    fn intercept_key(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.vim_mode.is_none() || !self.has_focus(window, cx) {
            return false;
        }
        let modifiers = &keystroke.modifiers;
        let key = vim_key(
            &keystroke.key,
            keystroke.key_char.as_deref(),
            modifiers.platform || modifiers.control || modifiers.alt || modifiers.function,
        );
        if key == VimKey::Editor {
            return false;
        }
        if self.state.update(cx, |state, cx| state.marked_text_range(window, cx).is_some()) {
            return false;
        }
        let cursor = self.state.read(cx).selected_range().start;
        let action = {
            let shared = self.shared.inner.borrow();
            vim_action(&mut self.vim, key, shared.document.text(), cursor)
        };
        self.set_vim_mode(Some(self.vim.mode()), cx);
        match action {
            None | Some(VimAction::PassThrough) => false,
            Some(VimAction::Consumed) => true,
            Some(VimAction::MoveCursor(offset)) => {
                self.state.update(cx, |state, cx| state.set_selected_range(offset..offset, cx));
                true
            }
            Some(VimAction::Replace { range, text, cursor }) => {
                self.edit_document(vec![TextEdit::new(range, text)], Some(cursor..cursor), window, cx);
                true
            }
            Some(VimAction::Undo) => {
                self.undo(window, cx);
                true
            }
        }
    }

    /// Whether this editor has focus in Vim's normal mode, where the editor component is read-only so that typed
    /// characters reach only Vim, and so does not paste or cut itself.
    fn is_in_normal_mode(&self, window: &Window, cx: &App) -> bool {
        self.vim_mode == Some(VimMode::Normal) && self.has_focus(window, cx)
    }

    /// Puts the clipboard's text in place of the selection in normal mode, as the Swift editor lets ⌘V through to
    /// the text view.
    fn paste_in_normal_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()).filter(|text| !text.is_empty()) {
            self.insert_at_cursor(&text, window, cx);
        }
    }

    /// Moves the selected text to the clipboard in normal mode, as the Swift editor lets ⌘X through to the text view.
    /// Does nothing without a selection.
    fn cut_in_normal_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.selected_range(cx) else {
            return;
        };
        let Some(text) = self.shared.text().get(range.clone()).map(str::to_string) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.edit_document(vec![TextEdit::new(range.clone(), "")], Some(range.start..range.start), window, cx);
    }

    /// The problems found in the current text, in text order. Empty while the check is turned off in Settings,
    /// before the first check, and while the text has changed since the last one.
    pub fn problems(&self, _cx: &App) -> Vec<EditorProblem> {
        let shared = self.shared.inner.borrow();
        let Some((revision, found)) = &shared.diagnostics else {
            return Vec::new();
        };
        if *revision != shared.document.revision() {
            return Vec::new();
        }
        problems_in(shared.document.text(), found)
    }

    /// The Vim mode, or `None` while Vim key bindings are off.
    pub fn vim_mode(&self) -> Option<VimMode> {
        self.vim_mode
    }

    /// The range of the statement Run would execute, when nothing is selected.
    fn shaded_statement(&self, cx: &App) -> Option<Range<usize>> {
        let selection = self.state.read(cx).selected_range();
        if !selection.is_empty() {
            return None;
        }
        statement_at(selection.start, &self.shared.statements())
            .map(|statement| statement.range.clone())
            .filter(|range| !range.is_empty())
    }
}

impl Focusable for SqlEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.state.read(cx).focus_handle(cx)
    }
}

impl Render for SqlEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = Settings::get(cx);
        let family: SharedString = if settings.editor_font_family.is_empty() {
            CODE_FONT.into()
        } else {
            settings.editor_font_family.clone().into()
        };
        let font_size = px(settings.editor_font_size);
        let colors = palette(cx);
        let see_through = is_see_through(cx);
        let background = if see_through { ground_palette(cx).content } else { Theme::global(cx).highlight_theme.style.editor_background.unwrap_or(colors.content) };
        let shade = colors.accent.opacity(0.09);
        let bar = colors.accent.opacity(0.7);
        let statement = self.shaded_statement(cx);
        let read_only = self.vim_mode == Some(VimMode::Normal);
        let number_size = font_size - LINE_NUMBER_SIZE_REDUCTION;
        let line_height = swift_line_height(&family, font_size, window);
        let (gutter_inset, gutter_gap) = gutter_layout(self.state.read(cx).text().lines_len(), font_size, digit_width(number_size, window));
        let gutter = GutterStyle::default()
            .with_gap(gutter_gap)
            .with_line_number_font_family(LINE_NUMBER_FONT)
            .with_line_number_font_size(number_size)
            .with_line_number_color(colors.label.opacity(LINE_NUMBER_OPACITY))
            .with_active_line_number_color(colors.label);

        let behind = {
            let state = self.state.clone();
            let statement = statement.clone();
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let Some(statement) = statement else {
                        return;
                    };
                    let Some((top, bottom)) = statement_rows(state.read(cx), &statement) else {
                        return;
                    };
                    paint_strip(bounds, bounds.left()..bounds.right(), top..bottom, shade, window);
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let over_gutter = {
            let state = self.state.clone();
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let Some(statement) = statement else {
                        return;
                    };
                    let state = state.read(cx);
                    let Some((top, bottom)) = statement_rows(state, &statement) else {
                        return;
                    };
                    let gutter_right = state.input_bounds().left() + state.text_origin_offset().unwrap_or_default();
                    if !see_through {
                        paint_strip(bounds, bounds.left()..gutter_right, top..bottom, shade, window);
                    }
                    paint_strip(bounds, bounds.left()..bounds.left() + STATEMENT_BAR_WIDTH, top..bottom, bar, window);
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };

        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(background)
            .capture_action(cx.listener(|this, _: &Undo, window, cx| {
                if this.has_focus(window, cx) {
                    cx.stop_propagation();
                    this.undo(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Redo, window, cx| {
                if this.has_focus(window, cx) {
                    cx.stop_propagation();
                    this.redo(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Paste, window, cx| {
                if this.is_in_normal_mode(window, cx) {
                    cx.stop_propagation();
                    this.paste_in_normal_mode(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &Cut, window, cx| {
                if this.is_in_normal_mode(window, cx) {
                    cx.stop_propagation();
                    this.cut_in_normal_mode(window, cx);
                }
            }))
            .child(behind)
            .child(
                div().size_full().pt(TOP_PADDING).pl(gutter_inset).child(
                    Editor::new(&self.state)
                        .appearance(false)
                        .bordered(false)
                        .readonly(read_only)
                        .xsmall()
                        .gutter_style(gutter)
                        .font_family(family)
                        .text_size(font_size)
                        .line_height(line_height)
                        .h_full(),
                ),
            )
            .child(over_gutter)
    }
}

/// The line height the Swift editor gives `family` at `size`: the font's ascent and descent, times 1.2.
fn swift_line_height(family: &SharedString, size: Pixels, window: &Window) -> Pixels {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&font(family.clone()));
    (text_system.ascent(font_id, size) + text_system.descent(font_id, size).abs()) * LINE_HEIGHT_MULTIPLE
}

/// The widest digit of the line number font at `size`, which the component reserves for each digit.
fn digit_width(size: Pixels, window: &Window) -> Pixels {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&font(LINE_NUMBER_FONT));
    "0123456789".chars().map(|digit| text_system.layout_width(font_id, size, digit)).fold(px(0.), Pixels::max)
}

/// The space before the component's gutter and the gap after its folding controls that put the line numbers and
/// the text of a `lines`-line text where the Swift editor draws them: the line numbers end 20 points plus the
/// digits of the line count in from the left, and the text starts 23 points after them. The component reserves
/// at least three digits of `digit_width` each, so for short texts the line numbers may end a little further right.
fn gutter_layout(lines: usize, font_size: Pixels, digit_width: Pixels) -> (Pixels, Pixels) {
    let digits = lines.max(1).ilog10() as usize + 1;
    let reserved = digits.clamp(*COMPONENT_LINE_NUMBER_DIGITS.start(), *COMPONENT_LINE_NUMBER_DIGITS.end());
    let swift_digit = font_size * SWIFT_DIGIT_ADVANCE + SWIFT_DIGIT_ADVANCE_EXTRA;
    let numbers_end = SWIFT_GUTTER_LEADING + swift_digit * digits as f32;
    let component_numbers_end = COMPONENT_GUTTER_INSET + digit_width * reserved as f32;
    let inset = (numbers_end - component_numbers_end).max(px(0.));
    let text_start = numbers_end + SWIFT_GUTTER_TRAILING;
    let gap = (text_start - (component_numbers_end + inset + COMPONENT_FOLD_COLUMN)).max(px(0.));
    (inset, gap)
}

/// Applies `edits`, made to `before`, to one view without completion or automatic bracket closing, then gives it
/// `cursor`, or moves its selection along with the edits and keeps its scroll position.
fn apply_edits(
    view: &Entity<EditorState>,
    edits: &[TextEdit],
    before: &str,
    cursor: Option<Range<usize>>,
    window: &mut Window,
    cx: &mut App,
) {
    view.update(cx, |state, cx| {
        let selection = state.selected_range();
        let reversed = state.is_selection_reversed();
        let scroll = state.scroll_offset();
        let read_only = state.presentation().is_readonly();
        if read_only {
            state.set_readonly(false, cx);
        }
        state.set_auto_close(false, window, cx);
        if rope_matches(state.text(), before) {
            for edit in edits {
                let range = utf16_range(state.text(), &edit.range);
                state.replace_text_in_range(Some(range), &edit.text, window, cx);
            }
        } else if let Some(after) = apply_all(before, edits) {
            let whole = utf16_range(state.text(), &(0..state.text().len()));
            state.replace_text_in_range(Some(whole), &after, window, cx);
        }
        state.set_auto_close(true, window, cx);
        if read_only {
            state.set_readonly(true, cx);
        }
        match cursor {
            Some(cursor) => state.set_selected_range(cursor, cx),
            None => {
                state.set_selected_range_with_direction(adjust_range(selection, edits), reversed, cx);
                state.set_scroll_offset(scroll, cx);
            }
        }
    });
}

fn utf16_range(text: &Rope, range: &Range<usize>) -> Range<usize> {
    text.offset_to_offset_utf16(range.start)..text.offset_to_offset_utf16(range.end)
}

/// One edit as the editor component reported it: the range it replaced and the text it put there.
fn reported_edit(edit: &InputEdit, after: &Rope) -> Option<(Range<usize>, String)> {
    let inserted = edit.start_byte..edit.new_end_byte;
    let valid = edit.start_byte <= edit.old_end_byte
        && inserted.start <= inserted.end
        && inserted.end <= after.len()
        && after.is_char_boundary(inserted.start)
        && after.is_char_boundary(inserted.end);
    valid.then(|| (edit.start_byte..edit.old_end_byte, after.slice(inserted).to_string()))
}

/// Whether `rope` holds exactly `text`.
fn rope_matches(rope: &Rope, text: &str) -> bool {
    if rope.len() != text.len() {
        return false;
    }
    let mut offset = 0;
    for chunk in rope.chunks() {
        if text.as_bytes().get(offset..offset + chunk.len()) != Some(chunk.as_bytes()) {
            return false;
        }
        offset += chunk.len();
    }
    offset == text.len()
}

/// The top and bottom, in window coordinates, of the visible lines of `statement` in the last layout of `state`.
fn statement_rows(state: &EditorState, statement: &Range<usize>) -> Option<(Pixels, Pixels)> {
    let text = state.text();
    if statement.end > text.len() {
        return None;
    }
    let visible = state.visible_row_range()?;
    let first = text.offset_to_point(statement.start).row.max(visible.start);
    let last = text.offset_to_point(statement.end.saturating_sub(1).max(statement.start)).row.min(visible.end);
    if first > last {
        return None;
    }
    let row_bounds = |row: usize| {
        let offset = text.line_start_offset(row);
        state.range_to_bounds(&(offset..offset))
    };
    let top = (first..=last).find_map(row_bounds)?.top();
    let bottom = (first..=last).rev().find_map(row_bounds)?.bottom();
    Some((top, bottom))
}

/// Fills the part of the rectangle `columns` × `rows` that lies inside `bounds`.
fn paint_strip(bounds: Bounds<Pixels>, columns: Range<Pixels>, rows: Range<Pixels>, color: Hsla, window: &mut Window) {
    let left = columns.start.max(bounds.left());
    let right = columns.end.min(bounds.right());
    let top = rows.start.max(bounds.top());
    let bottom = rows.end.min(bounds.bottom());
    if right <= left || bottom <= top {
        return;
    }
    window.paint_quad(fill(Bounds::from_corners(point(left, top), point(right, bottom)), color));
}

/// Checks the text of `shared` after `delay` and underlines what is wrong in every view, unless turned off in
/// Settings or no dialect is set. A newer call replaces a pending one.
fn schedule_diagnostics(shared: &SharedText, delay: Duration, cx: &mut App) {
    let weak = Rc::downgrade(&shared.inner);
    let task = cx.spawn(async move |cx: &mut AsyncApp| {
        if !delay.is_zero() {
            cx.background_executor().timer(delay).await;
        }
        let enabled = cx.update(|cx| Settings::get(cx).shows_diagnostics);
        let Some((revision, text, dialect, catalog)) = weak.upgrade().map(|inner| {
            let shared = inner.borrow();
            (shared.document.revision(), shared.document.text().to_string(), shared.dialect, shared.catalog.clone())
        }) else {
            return;
        };
        let found = match dialect {
            Some(dialect) if enabled => {
                cx.background_executor()
                    .spawn(async move { juiz_sql::diagnostics::check(&text, dialect.kind, catalog.as_deref()) })
                    .await
            }
            _ => Vec::new(),
        };
        cx.update(|cx| {
            if let Some(inner) = weak.upgrade() {
                show_diagnostics(&inner, revision, found, cx);
            }
        });
    });
    shared.inner.borrow_mut().diagnostics_task = Some(task);
}

/// Underlines `found` in every view, unless the text changed since it was checked.
fn show_diagnostics(inner: &Rc<RefCell<Shared>>, revision: u64, found: Vec<SqlDiagnostic>, cx: &mut App) {
    let (text, found, views) = {
        let mut shared = inner.borrow_mut();
        if shared.document.revision() != revision {
            return;
        }
        let found = Rc::new(found);
        shared.diagnostics = Some((revision, found.clone()));
        shared.views.retain(|view| view.upgrade().is_some());
        let views: Vec<Entity<EditorState>> = shared.views.iter().filter_map(WeakEntity::upgrade).collect();
        (shared.document.text().to_string(), found, views)
    };
    for view in views {
        show_diagnostics_in_view(&view, &found, &text, cx);
    }
}

fn show_diagnostics_in_view(view: &Entity<EditorState>, found: &[SqlDiagnostic], text: &str, cx: &mut App) {
    view.update(cx, |state, cx| {
        let rope = state.text().clone();
        if !rope_matches(&rope, text) {
            return;
        }
        let Some(diagnostics) = state.diagnostics_mut() else {
            return;
        };
        diagnostics.reset(&rope);
        for problem in found {
            let Some(range) = underline_range(text, &problem.range) else {
                continue;
            };
            let severity = match problem.severity {
                SqlDiagnosticSeverity::Error => DiagnosticSeverity::Error,
                SqlDiagnosticSeverity::Warning => DiagnosticSeverity::Warning,
            };
            diagnostics.push(
                Diagnostic::new(rope.offset_to_position(range.start)..rope.offset_to_position(range.end), messages::localized(&problem.message))
                    .with_severity(severity),
            );
        }
        cx.notify();
    });
}

/// The range to underline for a problem at `range`: inside the text, on character boundaries, and at least one
/// character long so that it can be seen. `None` for an empty text.
fn underline_range(text: &str, range: &Range<usize>) -> Option<Range<usize>> {
    let mut start = range.start.min(text.len());
    let mut end = range.end.min(text.len()).max(start);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    while !text.is_char_boundary(end) {
        end += 1;
    }
    if start == end {
        if let Some(next) = text[end..].chars().next() {
            end += next.len_utf8();
        } else if let Some(previous) = text[..start].chars().next_back() {
            start -= previous.len_utf8();
        } else {
            return None;
        }
    }
    Some(start..end)
}

/// `found`, found in `text`, with the lines they start on, in text order.
fn problems_in(text: &str, found: &[SqlDiagnostic]) -> Vec<EditorProblem> {
    let mut problems: Vec<EditorProblem> = found
        .iter()
        .filter_map(|problem| {
            let range = underline_range(text, &problem.range)?;
            Some(EditorProblem {
                line: text[..range.start].matches('\n').count() + 1,
                range,
                message: messages::localized(&problem.message).to_string(),
                is_error: problem.severity == SqlDiagnosticSeverity::Error,
            })
        })
        .collect();
    problems.sort_by_key(|problem| problem.range.start);
    problems
}

/// What Format SQL formats: the selection when there is one inside the text, otherwise the whole text.
fn format_target(text: &str, selection: Range<usize>) -> Range<usize> {
    if !selection.is_empty() && text.get(selection.clone()).is_some() { selection } else { 0..text.len() }
}

fn sql_keyword_case(case: KeywordCase) -> SqlKeywordCase {
    match case {
        KeywordCase::Upper => SqlKeywordCase::Upper,
        KeywordCase::Lower => SqlKeywordCase::Lower,
        KeywordCase::Preserve => SqlKeywordCase::Preserve,
    }
}

#[cfg(test)]
mod tests {
    use juiz_sql::{SqlDiagnostic, SqlDiagnosticSeverity, SqlKeywordCase};
    use gpui_kit::component::input::Rope;

    use gpui_kit::px;

    use super::{format_target, gutter_layout, problems_in, rope_matches, sql_keyword_case, underline_range};
    use crate::settings::KeywordCase;

    #[test]
    fn format_uses_the_selection_or_the_whole_text() {
        assert_eq!(format_target("SELECT 1; SELECT 2", 10..18), 10..18);
        assert_eq!(format_target("SELECT 1", 3..3), 0..8);
        assert_eq!(format_target("SELECT 1", 3..30), 0..8);
    }

    #[test]
    fn keyword_case_follows_settings() {
        assert_eq!(sql_keyword_case(KeywordCase::Upper), SqlKeywordCase::Upper);
        assert_eq!(sql_keyword_case(KeywordCase::Lower), SqlKeywordCase::Lower);
        assert_eq!(sql_keyword_case(KeywordCase::Preserve), SqlKeywordCase::Preserve);
    }

    #[test]
    fn underlines_cover_at_least_one_character() {
        assert_eq!(underline_range("SELECT (1", &(7..8)), Some(7..8));
        assert_eq!(underline_range("SELECT 'é", &(7..20)), Some(7..10));
        assert_eq!(underline_range("abc", &(3..3)), Some(2..3));
        assert_eq!(underline_range("aéb", &(2..2)), Some(1..3));
        assert_eq!(underline_range("", &(0..1)), None);
    }

    #[test]
    fn problems_come_in_text_order_with_their_lines() {
        let text = "SELECT 1;\n\nUPDATE t SET a = 1;\nSELECT (";
        let found = vec![
            SqlDiagnostic { range: 40..41, severity: SqlDiagnosticSeverity::Error, message: "later".into() },
            SqlDiagnostic { range: 11..30, severity: SqlDiagnosticSeverity::Warning, message: "earlier".into() },
        ];
        let problems = problems_in(text, &found);
        assert_eq!(problems.len(), 2);
        assert_eq!((problems[0].line, problems[0].range.clone(), problems[0].is_error), (3, 11..30, false));
        assert_eq!((problems[1].line, problems[1].range.clone(), problems[1].is_error), (4, 38..39, true));
    }

    #[test]
    fn the_gutter_puts_numbers_and_text_where_the_swift_editor_does() {
        let close = |left: f32, right: f32| (left - right).abs() < 0.001;
        let (inset, gap) = gutter_layout(40, px(13.), px(6.));
        let numbers_end = 4. + f32::from(inset) + 6. * 3.;
        assert!(close(numbers_end, 20. + 6.47 * 2.));
        assert!(close(numbers_end + 18. + f32::from(gap), 20. + 6.47 * 2. + 23.));
        let (inset, gap) = gutter_layout(1, px(13.), px(8.));
        assert_eq!(inset, px(0.));
        assert!(close(4. + 8. * 3. + 18. + f32::from(gap), 20. + 6.47 + 23.));
    }

    #[test]
    fn ropes_compare_with_strings() {
        let long = "SELECT 1;\n".repeat(2_000);
        assert!(rope_matches(&Rope::from(long.as_str()), &long));
        assert!(!rope_matches(&Rope::from("abc"), "abd"));
        assert!(!rope_matches(&Rope::from("abc"), "ab"));
    }
}
