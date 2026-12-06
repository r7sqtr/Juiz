//! What a statement refers to: the tables it names with their aliases, and the built-in functions completion
//! offers.

use juiz_core::DatabaseKind;

use crate::formatter::{Token, TokenKind, is_keyword, tokens};

/// A table named in a statement, with the alias it goes by.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SqlTableBinding {
    pub schema: Option<String>,
    pub table: String,
    pub alias: Option<String>,
}

impl SqlTableBinding {
    pub fn new(schema: Option<String>, table: impl Into<String>, alias: Option<String>) -> Self {
        Self { schema, table: table.into(), alias }
    }

    /// How the statement refers to the table: the alias, or the table name.
    pub fn name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.table)
    }
}

/// What the statement around a position refers to: the tables in FROM, JOIN, UPDATE and INTO, and the word
/// just before the position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SqlScope {
    pub bindings: Vec<SqlTableBinding>,
    /// The last word before the position, upper-cased, such as `ON` or `WHERE`.
    pub previous_word: Option<String>,
}

impl SqlScope {
    /// The table an alias or table name stands for in this statement. Aliases win over table names.
    pub fn table_named(&self, name: &str) -> Option<&str> {
        self.bindings
            .iter()
            .find(|binding| binding.alias.as_deref().is_some_and(|alias| eq_ignore_case(alias, name)))
            .or_else(|| self.bindings.iter().find(|binding| eq_ignore_case(&binding.table, name)))
            .map(|binding| binding.table.as_str())
    }

    /// The scope of the statement that contains `location`, a UTF-8 byte offset into `text`.
    pub fn analyze(text: &str, location: usize, kind: DatabaseKind) -> SqlScope {
        let tokens = statement_tokens(text, location, kind);
        let before = tokens.iter().rev().find(|token| token.start + token.text.len() <= location && token.kind == TokenKind::Word);
        SqlScope { bindings: references(&tokens).tables.into_iter().map(|(binding, _)| binding).collect(), previous_word: before.map(Token::upper) }
    }
}

/// Compares names case-insensitively.
pub(crate) fn eq_ignore_case(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right) || left.to_lowercase() == right.to_lowercase()
}

/// Tokens of the statement that contains `location`, without comments.
fn statement_tokens(text: &str, location: usize, kind: DatabaseKind) -> Vec<Token<'_>> {
    let mut statement = Vec::new();
    for token in tokens(text, kind) {
        if token.kind == TokenKind::Punctuation && token.text == ";" {
            if token.start >= location {
                return statement;
            }
            statement.clear();
            continue;
        }
        if !matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment) {
            statement.push(token);
        }
    }
    statement
}

/// Tables named after FROM, JOIN, UPDATE and INTO with the token of their name, and the aliases of subqueries in
/// FROM and JOIN.
pub(crate) struct References<'a> {
    pub(crate) tables: Vec<(SqlTableBinding, Token<'a>)>,
    pub(crate) derived_aliases: Vec<String>,
}

pub(crate) fn references<'a>(tokens: &[Token<'a>]) -> References<'a> {
    let mut tables = Vec::new();
    let mut derived_aliases = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let upper = if tokens[index].kind == TokenKind::Word { tokens[index].upper() } else { String::new() };
        let before = if index > 0 { tokens[index - 1].upper() } else { String::new() };
        let introduces_table = matches!(upper.as_str(), "FROM" | "JOIN" | "UPDATE" | "INTO")
            && !(upper == "UPDATE" && matches!(before.as_str(), "KEY" | "FOR" | "DO"));
        if !introduces_table {
            index += 1;
            continue;
        }
        let mut position = index + 1;
        while position < tokens.len() {
            if tokens[position].text == "(" {
                let mut depth = 0i64;
                let mut end = position;
                while end < tokens.len() {
                    if tokens[end].text == "(" {
                        depth += 1;
                    }
                    if tokens[end].text == ")" {
                        depth -= 1;
                    }
                    end += 1;
                    if depth == 0 {
                        break;
                    }
                }
                let mut alias_index = end;
                if alias_index < tokens.len() && tokens[alias_index].upper() == "AS" {
                    alias_index += 1;
                }
                if let Some(alias) = tokens.get(alias_index).and_then(identifier) {
                    derived_aliases.push(alias);
                    alias_index += 1;
                }
                position = alias_index;
            } else if let Some((binding, token, next)) = table_reference(tokens, position) {
                tables.push((binding, token));
                position = next;
            } else {
                break;
            }
            if !(upper == "FROM" && position < tokens.len() && tokens[position].text == ",") {
                break;
            }
            position += 1;
        }
        index = position.max(index + 1);
    }
    References { tables, derived_aliases }
}

fn table_reference<'a>(tokens: &[Token<'a>], start: usize) -> Option<(SqlTableBinding, Token<'a>, usize)> {
    let mut name_token = *tokens.get(start)?;
    let mut name = identifier(&name_token)?;
    let mut schema = None;
    let mut position = start + 1;
    if position + 1 < tokens.len()
        && tokens[position].text == "."
        && let Some(qualified) = identifier(&tokens[position + 1])
    {
        schema = Some(name);
        name = qualified;
        name_token = tokens[position + 1];
        position += 2;
    }
    if position < tokens.len() && tokens[position].text == "(" {
        return None;
    }
    let mut alias = None;
    if position < tokens.len()
        && tokens[position].kind == TokenKind::Word
        && tokens[position].upper() == "AS"
        && let Some(named) = tokens.get(position + 1).and_then(identifier)
    {
        alias = Some(named);
        position += 2;
    } else if let Some(named) = tokens.get(position).and_then(identifier) {
        alias = Some(named);
        position += 1;
    }
    Some((SqlTableBinding { schema, table: name, alias }, name_token, position))
}

/// The name a word or quoted identifier spells, or `None` for keywords and other tokens.
pub(crate) fn identifier(token: &Token<'_>) -> Option<String> {
    match token.kind {
        TokenKind::Word => {
            let is_name = !is_keyword(&token.upper()) && !token.text.starts_with(['@', '$', ':']);
            is_name.then(|| token.text.to_string())
        }
        TokenKind::QuotedIdentifier => {
            let mut characters = token.text.chars();
            let quote = characters.next()?;
            characters.next_back()?;
            let doubled: String = [quote, quote].iter().collect();
            Some(characters.as_str().replace(&doubled, &quote.to_string()))
        }
        _ => None,
    }
}

/// A built-in function offered by completion, with its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SqlFunctionSignature {
    pub name: &'static str,
    pub signature: &'static str,
}

impl SqlFunctionSignature {
    /// Inserted text: the name and an opening parenthesis, or the whole call when it takes no arguments.
    pub fn insert_text(&self) -> String {
        let takes_no_arguments = self.signature.strip_prefix(self.name).is_some_and(|rest| rest.starts_with("()"));
        if !takes_no_arguments {
            return format!("{}(", self.name);
        }
        if self.signature.contains(" OVER ") { format!("{}() OVER (", self.name) } else { format!("{}()", self.name) }
    }
}

/// The built-in functions completion offers for an engine: the common ones, then the engine's own.
pub fn function_signatures(kind: DatabaseKind) -> Vec<SqlFunctionSignature> {
    let specific = match kind {
        DatabaseKind::MySql => MYSQL_FUNCTIONS,
        DatabaseKind::PostgreSql => POSTGRESQL_FUNCTIONS,
    };
    COMMON_FUNCTIONS
        .iter()
        .chain(specific)
        .map(|signature| SqlFunctionSignature { name: signature.split('(').next().unwrap_or(signature), signature })
        .collect()
}

const COMMON_FUNCTIONS: &[&str] = &[
    "COUNT(expr)",
    "SUM(expr)",
    "AVG(expr)",
    "MIN(expr)",
    "MAX(expr)",
    "COALESCE(value, …)",
    "NULLIF(a, b)",
    "GREATEST(a, b, …)",
    "LEAST(a, b, …)",
    "CONCAT(text, …)",
    "CONCAT_WS(separator, text, …)",
    "LENGTH(text)",
    "CHAR_LENGTH(text)",
    "LOWER(text)",
    "UPPER(text)",
    "TRIM(text)",
    "REPLACE(text, from, to)",
    "LEFT(text, n)",
    "RIGHT(text, n)",
    "SUBSTRING(text, start, length)",
    "ROUND(number, digits)",
    "FLOOR(number)",
    "CEIL(number)",
    "ABS(number)",
    "NOW()",
    "CAST(expr AS type)",
    "ROW_NUMBER() OVER (…)",
    "RANK() OVER (…)",
    "DENSE_RANK() OVER (…)",
    "LAG(expr, offset) OVER (…)",
    "LEAD(expr, offset) OVER (…)",
];

const MYSQL_FUNCTIONS: &[&str] = &[
    "IFNULL(expr, fallback)",
    "IF(condition, then, else)",
    "GROUP_CONCAT(expr SEPARATOR ',')",
    "CURDATE()",
    "DATE(expr)",
    "DATE_FORMAT(date, format)",
    "DATE_ADD(date, INTERVAL n unit)",
    "DATE_SUB(date, INTERVAL n unit)",
    "DATEDIFF(a, b)",
    "TIMESTAMPDIFF(unit, a, b)",
    "STR_TO_DATE(text, format)",
    "UNIX_TIMESTAMP(date)",
    "FROM_UNIXTIME(seconds)",
    "JSON_EXTRACT(document, path)",
    "JSON_UNQUOTE(json)",
    "JSON_OBJECT(key, value, …)",
    "JSON_ARRAYAGG(expr)",
    "CONVERT(expr, type)",
    "UUID()",
    "RAND()",
    "LAST_INSERT_ID()",
];

const POSTGRESQL_FUNCTIONS: &[&str] = &[
    "STRING_AGG(expr, delimiter)",
    "ARRAY_AGG(expr)",
    "BTRIM(text)",
    "SPLIT_PART(text, delimiter, n)",
    "REGEXP_REPLACE(text, pattern, replacement)",
    "DATE_TRUNC(field, timestamp)",
    "EXTRACT(field FROM source)",
    "AGE(a, b)",
    "TO_CHAR(value, format)",
    "TO_DATE(text, format)",
    "TO_TIMESTAMP(text, format)",
    "JSONB_BUILD_OBJECT(key, value, …)",
    "JSONB_AGG(expr)",
    "JSON_AGG(expr)",
    "JSONB_EXTRACT_PATH_TEXT(json, key, …)",
    "GEN_RANDOM_UUID()",
    "GENERATE_SERIES(start, stop)",
    "UNNEST(array)",
    "CURRENT_SETTING(name)",
];

#[cfg(test)]
mod tests {
    use juiz_core::{ForeignKeyDefinition, TableReference};

    use super::*;
    use crate::completion::{DEFAULT_SUGGESTION_LIMIT, SqlCompletionCatalog, SqlCompletionItem, SqlCompletionItemKind, context, suggestions_in};

    fn catalog() -> SqlCompletionCatalog {
        SqlCompletionCatalog {
            tables: vec!["users".into(), "orders".into()],
            columns_by_table: [
                ("users".to_string(), vec!["id".to_string(), "name".to_string()]),
                ("orders".to_string(), vec!["id".to_string(), "user_id".to_string(), "total".to_string()]),
            ]
            .into(),
            foreign_keys: vec![ForeignKeyDefinition {
                name: "orders_user_fk".into(),
                table: TableReference::new(Some("app".into()), "orders"),
                columns: vec!["user_id".into()],
                referenced_table: TableReference::new(Some("app".into()), "users"),
                referenced_columns: vec!["id".into()],
                on_update: "NO ACTION".into(),
                on_delete: "CASCADE".into(),
            }],
        }
    }

    fn labels(items: &[SqlCompletionItem]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn resolves_aliases_anywhere_in_the_statement() {
        let text = "SELECT o.to FROM `app`.`orders` AS o JOIN users u ON u.id = o.user_id; SELECT 1 FROM users";
        let completion_context = context(text, 11);

        let scope = SqlScope::analyze(text, 11, DatabaseKind::MySql);
        assert_eq!(
            scope.bindings,
            [
                SqlTableBinding::new(Some("app".into()), "orders", Some("o".into())),
                SqlTableBinding::new(None, "users", Some("u".into())),
            ]
        );
        let items = suggestions_in(&completion_context, text, Some(DatabaseKind::MySql), &catalog(), DEFAULT_SUGGESTION_LIMIT);
        assert_eq!(labels(&items), ["total"]);
    }

    #[test]
    fn suggests_join_conditions_from_foreign_keys() {
        let text = "SELECT * FROM users u JOIN orders o ON ";
        let completion_context = context(text, text.len());

        let items = suggestions_in(&completion_context, text, Some(DatabaseKind::PostgreSql), &catalog(), DEFAULT_SUGGESTION_LIMIT);

        assert_eq!(
            items.first(),
            Some(&SqlCompletionItem::new("o.user_id = u.id", SqlCompletionItemKind::Join).with_detail("orders_user_fk"))
        );
    }

    #[test]
    fn ranks_columns_of_the_statement_first_and_offers_functions() {
        let text = "SELECT co FROM orders";
        let items = suggestions_in(&context(text, 9), text, Some(DatabaseKind::MySql), &catalog(), DEFAULT_SUGGESTION_LIMIT);

        assert!(items.contains(
            &SqlCompletionItem::new("COUNT", SqlCompletionItemKind::Function).with_detail("COUNT(expr)").with_insert_text("COUNT(")
        ));
        let user_text = "SELECT u FROM orders";
        let user_items = suggestions_in(&context(user_text, 8), user_text, Some(DatabaseKind::MySql), &catalog(), DEFAULT_SUGGESTION_LIMIT);
        assert_eq!(user_items.first().map(|item| item.label.as_str()), Some("user_id"));
        assert_eq!(
            function_signatures(DatabaseKind::PostgreSql).iter().find(|function| function.name == "ROW_NUMBER").map(SqlFunctionSignature::insert_text),
            Some("ROW_NUMBER() OVER (".to_string())
        );
    }
}
