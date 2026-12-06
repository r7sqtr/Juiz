//! Completion in the SQL editor: columns (resolving aliases), JOIN conditions, tables, functions and keywords from
//! juiz-sql, with the catalog and dialect the views of the text share.

use std::rc::Rc;

use anyhow::Result;
use juiz_sql::completion::{DEFAULT_SUGGESTION_LIMIT, context, suggestions_in};
use juiz_sql::{SqlCompletionCatalog, SqlCompletionItem, SqlCompletionItemKind};
use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt as _};
use gpui_kit::{App, SharedString, Task, Window};
use lsp_types::{CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit, TextEdit};

use super::SharedText;
use crate::i18n::{tr, trf};

/// Offers completions for the text of one or more views.
pub struct SqlCompletion {
    shared: SharedText,
}

impl SqlCompletion {
    pub fn new(shared: SharedText) -> Rc<dyn CompletionProvider> {
        Rc::new(Self { shared })
    }
}

impl CompletionProvider for SqlCompletion {
    fn completions(&self, text: &Rope, offset: usize, _: CompletionContext, _: &mut Window, _: &mut App) -> Task<Result<CompletionResponse>> {
        let source = text.to_string();
        let mut offset = offset.min(source.len());
        while !source.is_char_boundary(offset) {
            offset -= 1;
        }
        let word = context(&source, offset);
        let (kind, catalog) = {
            let shared = self.shared.inner.borrow();
            (shared.dialect.map(|dialect| dialect.kind), shared.catalog.clone())
        };
        let empty = SqlCompletionCatalog::default();
        let items = suggestions_in(&word, &source, kind, catalog.as_deref().unwrap_or(&empty), DEFAULT_SUGGESTION_LIMIT);
        let range = lsp_types::Range { start: text.offset_to_position(word.word_start), end: text.offset_to_position(offset) };
        Task::ready(Ok(CompletionResponse::Array(items.iter().map(|item| completion_item(item, range)).collect())))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !self.shared.applying.get() && is_trigger(new_text)
    }
}

/// Whether typing `new_text` asks for completions: a letter, digit or underscore of a name, a dot before a column,
/// or a space, after which `ON` offers JOIN conditions.
fn is_trigger(new_text: &str) -> bool {
    new_text.chars().last().is_some_and(|character| character.is_alphanumeric() || matches!(character, '_' | '.' | ' '))
}

/// What the menu shows next to an item: "table" for tables, the table or alias of a column, a function's
/// signature, the foreign key a JOIN condition comes from.
fn detail(item: &SqlCompletionItem) -> Option<SharedString> {
    match item.kind {
        SqlCompletionItemKind::Table => Some(tr("table")),
        SqlCompletionItemKind::Column | SqlCompletionItemKind::Function => item.detail.clone().map(SharedString::from),
        SqlCompletionItemKind::Join => Some(trf("foreign key %@", &[&item.detail.clone().unwrap_or_default()])),
        SqlCompletionItemKind::Keyword => None,
    }
}

/// The text an item puts in place of the word being typed.
fn inserted_text(item: &SqlCompletionItem) -> &str {
    item.insert_text.as_deref().unwrap_or(&item.label)
}

fn completion_item(item: &SqlCompletionItem, range: lsp_types::Range) -> CompletionItem {
    let kind = match item.kind {
        SqlCompletionItemKind::Table => CompletionItemKind::STRUCT,
        SqlCompletionItemKind::Column => CompletionItemKind::FIELD,
        SqlCompletionItemKind::Keyword => CompletionItemKind::KEYWORD,
        SqlCompletionItemKind::Function => CompletionItemKind::FUNCTION,
        SqlCompletionItemKind::Join => CompletionItemKind::REFERENCE,
    };
    CompletionItem {
        label: item.label.clone(),
        kind: Some(kind),
        detail: detail(item).map(|detail| detail.to_string()),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text: inserted_text(item).to_string() })),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use juiz_sql::{SqlCompletionItem, SqlCompletionItemKind};

    use super::{detail, inserted_text, is_trigger};

    #[test]
    fn names_dots_and_spaces_ask_for_completions() {
        assert!(is_trigger("s"));
        assert!(is_trigger("_"));
        assert!(is_trigger("."));
        assert!(is_trigger(" "));
        assert!(!is_trigger("("));
        assert!(!is_trigger(""));
    }

    #[test]
    fn items_insert_their_text_over_the_word() {
        let function = SqlCompletionItem::new("COUNT", SqlCompletionItemKind::Function).with_detail("COUNT(expr)").with_insert_text("COUNT(");
        assert_eq!(inserted_text(&function), "COUNT(");
        assert_eq!(detail(&function).as_deref(), Some("COUNT(expr)"));
        let keyword = SqlCompletionItem::new("SELECT", SqlCompletionItemKind::Keyword);
        assert_eq!(inserted_text(&keyword), "SELECT");
        assert_eq!(detail(&keyword), None);
    }
}
