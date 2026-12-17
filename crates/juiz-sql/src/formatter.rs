//! Formatting SQL in the "one clause per line" style, and the tokenizer the other SQL tools share.

use std::collections::HashSet;
use std::sync::LazyLock;

use juiz_core::DatabaseKind;

use crate::completion::KEYWORDS;

/// How the formatter writes SQL keywords.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SqlKeywordCase {
    #[default]
    Upper,
    Lower,
    Preserve,
}

impl SqlKeywordCase {
    pub const ALL: [SqlKeywordCase; 3] = [SqlKeywordCase::Upper, SqlKeywordCase::Lower, SqlKeywordCase::Preserve];

    /// The name stored in settings: `upper`, `lower` or `preserve`.
    pub fn raw_value(self) -> &'static str {
        match self {
            SqlKeywordCase::Upper => "upper",
            SqlKeywordCase::Lower => "lower",
            SqlKeywordCase::Preserve => "preserve",
        }
    }

    /// The case a stored name stands for, or `None` for an unknown name.
    pub fn from_raw_value(raw_value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|case| case.raw_value() == raw_value)
    }
}

/// Settings for [`format`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SqlFormatOptions {
    pub keyword_case: SqlKeywordCase,
    /// Spaces per indentation level.
    pub indent_width: usize,
    /// Parenthesized lists and expressions up to this many characters stay on one line.
    pub inline_width: usize,
}

impl Default for SqlFormatOptions {
    /// Upper-case keywords, four spaces per level, and parentheses up to 50 characters kept on one line.
    fn default() -> Self {
        Self { keyword_case: SqlKeywordCase::Upper, indent_width: 4, inline_width: 50 }
    }
}

/// How deep parentheses may be nested in SQL that [`format`] changes.
pub const MAXIMUM_DEPTH: usize = 200;

/// Formats SQL in the common "one clause per line" style: each clause keyword (SELECT, FROM, WHERE, …) on its
/// own line with its contents indented below it, list items one per line, AND/OR starting new lines, JOINs
/// inside the FROM block, and subqueries indented inside their parentheses. Short parenthesized lists stay on
/// one line. Strings, quoted identifiers and comments are kept verbatim. SQL with parentheses nested more than
/// [`MAXIMUM_DEPTH`] deep is returned as it is.
pub fn format(sql: &str, kind: DatabaseKind, options: SqlFormatOptions) -> String {
    let tokens = tokens(sql, kind);
    if nesting_depth(&tokens) > MAXIMUM_DEPTH {
        return sql.to_string();
    }
    let statements: Vec<String> = split_statements(&tokens)
        .into_iter()
        .map(|statement| {
            let starts_with_create = statement.iter().find(|token| token.kind == TokenKind::Word).is_some_and(|token| token.upper() == "CREATE");
            let mut printer = Printer::new(options, starts_with_create);
            printer.block(&parse(&statement), 0, false);
            printer.finish()
        })
        .filter(|statement| !statement.is_empty())
        .collect();
    statements.join("\n\n")
}

const CLAUSES: &[&[&str]] = &[
    &["ON", "DUPLICATE", "KEY", "UPDATE"],
    &["LEFT", "OUTER", "JOIN"],
    &["RIGHT", "OUTER", "JOIN"],
    &["FULL", "OUTER", "JOIN"],
    &["GROUP", "BY"],
    &["ORDER", "BY"],
    &["PARTITION", "BY"],
    &["UNION", "ALL"],
    &["INSERT", "INTO"],
    &["DELETE", "FROM"],
    &["LEFT", "JOIN"],
    &["RIGHT", "JOIN"],
    &["INNER", "JOIN"],
    &["CROSS", "JOIN"],
    &["FULL", "JOIN"],
    &["NATURAL", "JOIN"],
    &["WITH", "RECURSIVE"],
    &["SELECT"],
    &["FROM"],
    &["WHERE"],
    &["HAVING"],
    &["LIMIT"],
    &["OFFSET"],
    &["UNION"],
    &["INTERSECT"],
    &["EXCEPT"],
    &["VALUES"],
    &["UPDATE"],
    &["SET"],
    &["RETURNING"],
    &["WITH"],
    &["JOIN"],
    &["WINDOW"],
    &["STRAIGHT_JOIN"],
];

const LIST_CLAUSES: &[&str] = &[
    "SELECT",
    "FROM",
    "SET",
    "GROUP BY",
    "ORDER BY",
    "PARTITION BY",
    "VALUES",
    "RETURNING",
    "WITH",
    "WITH RECURSIVE",
    "WINDOW",
    "ON DUPLICATE KEY UPDATE",
];

const CONDITION_CLAUSES: &[&str] = &["WHERE", "HAVING", "FROM"];

const SET_OPERATORS: &[&str] = &["UNION", "UNION ALL", "INTERSECT", "EXCEPT"];

const FUNCTION_KEYWORDS: &[&str] = &[
    "COUNT", "SUM", "AVG", "MIN", "MAX", "COALESCE", "CAST", "CONVERT", "IFNULL", "NULLIF", "IF", "CONCAT", "SUBSTRING", "SUBSTR", "TRIM",
    "LOWER", "UPPER", "LENGTH", "CHAR_LENGTH", "ROUND", "FLOOR", "CEIL", "ABS", "NOW", "DATE", "EXTRACT", "GREATEST", "LEAST", "ROW_NUMBER",
    "RANK", "DENSE_RANK", "LAG", "LEAD", "FIRST_VALUE", "LAST_VALUE", "LEFT", "RIGHT", "REPLACE", "VALUES", "CHAR", "VARCHAR", "DECIMAL",
    "NUMERIC", "INT", "INTEGER", "BIGINT", "TINYINT", "SMALLINT", "MEDIUMINT", "FLOAT", "DOUBLE", "TIMESTAMP", "DATETIME", "TIME", "BINARY",
    "VARBINARY", "BIT", "ENUM", "SET",
];

const EXTRA_KEYWORDS: &[&str] = &[
    "IS", "ILIKE", "ANY", "SOME", "INTERVAL", "FULL", "NATURAL", "LATERAL", "RECURSIVE", "DUPLICATE", "IGNORE", "CASCADE", "RESTRICT",
    "NULLS", "FIRST", "LAST", "INTERSECT", "EXCEPT", "CURRENT_DATE", "CURRENT_TIMESTAMP", "SIMILAR", "TO", "FOR", "OVER", "PARTITION",
    "WINDOW", "TEMPORARY", "TEMP", "IF", "REPLACE", "ESCAPE", "ROWS", "RANGE", "PRECEDING", "FOLLOWING", "UNBOUNDED", "CURRENT", "ROW",
    "FILTER", "WITHIN", "STRAIGHT_JOIN", "INT", "INTEGER", "BIGINT", "SMALLINT", "TEXT", "BOOLEAN", "TIMESTAMP", "DATETIME", "TIME",
    "CONFLICT", "DO", "NOTHING", "MATERIALIZED", "OR", "AND", "NOT",
];

static ALL_KEYWORDS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| KEYWORDS.iter().chain(FUNCTION_KEYWORDS).chain(EXTRA_KEYWORDS).copied().collect());

const CLAUSE_BLOCKERS: &[&str] = &["FOR", "DO", "CHARACTER", "ON", "DELETE", "UPDATE", "KEY", "SKIP", "NOWAIT"];

const OBJECT_INTRODUCERS: &[&str] = &["TABLE", "VIEW", "INTO", "EXISTS", "INDEX"];

/// Whether an upper-cased word is a keyword or built-in function name the formatter knows.
pub(crate) fn is_keyword(upper: &str) -> bool {
    ALL_KEYWORDS.contains(upper)
}

fn nesting_depth(tokens: &[Token<'_>]) -> usize {
    let mut depth = 0usize;
    let mut deepest = 0;
    for token in tokens.iter().filter(|token| token.kind == TokenKind::Punctuation) {
        match token.text {
            "(" => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            ")" => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

fn split_statements<'a>(tokens: &[Token<'a>]) -> Vec<Vec<Token<'a>>> {
    let mut statements: Vec<Vec<Token<'a>>> = Vec::new();
    let mut current: Vec<Token<'a>> = Vec::new();
    let mut depth = 0usize;
    for &token in tokens {
        if token.kind == TokenKind::LineComment
            && !token.newline_before
            && current.is_empty()
            && let Some(last) = statements.last_mut()
        {
            last.push(token);
            continue;
        }
        current.push(token);
        if token.kind == TokenKind::Punctuation {
            match token.text {
                "(" => depth += 1,
                ")" => depth = depth.saturating_sub(1),
                ";" if depth == 0 => statements.push(std::mem::take(&mut current)),
                _ => {}
            }
        }
    }
    if !current.is_empty() {
        statements.push(current);
    }
    statements
}

enum Node<'a> {
    Token(Token<'a>),
    Group { children: Vec<Node<'a>>, is_closed: bool },
}

impl<'a> Node<'a> {
    fn token(&self) -> Option<Token<'a>> {
        match self {
            Node::Token(token) => Some(*token),
            Node::Group { .. } => None,
        }
    }

    fn is_comment(&self) -> bool {
        self.token().is_some_and(|token| matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment))
    }
}

fn parse<'a>(tokens: &[Token<'a>]) -> Vec<Node<'a>> {
    let mut parents: Vec<Vec<Node<'a>>> = Vec::new();
    let mut current: Vec<Node<'a>> = Vec::new();
    for &token in tokens {
        if token.kind == TokenKind::Punctuation && token.text == "(" {
            parents.push(std::mem::take(&mut current));
        } else if token.kind == TokenKind::Punctuation
            && token.text == ")"
            && let Some(mut parent) = parents.pop()
        {
            parent.push(Node::Group { children: current, is_closed: true });
            current = parent;
        } else {
            current.push(Node::Token(token));
        }
    }
    while let Some(mut parent) = parents.pop() {
        parent.push(Node::Group { children: current, is_closed: false });
        current = parent;
    }
    current
}

fn is_subquery(children: &[Node<'_>]) -> bool {
    for child in children {
        let Some(token) = child.token() else {
            return false;
        };
        if matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment) {
            continue;
        }
        return token.kind == TokenKind::Word && matches!(token.upper().as_str(), "SELECT" | "WITH");
    }
    false
}

fn clause_at(index: usize, nodes: &[Node<'_>]) -> Option<(String, usize)> {
    CLAUSES
        .iter()
        .find(|words| {
            index + words.len() <= nodes.len()
                && words.iter().enumerate().all(|(offset, word)| {
                    nodes[index + offset].token().is_some_and(|token| token.kind == TokenKind::Word && token.upper() == *word)
                })
        })
        .map(|words| (words.join(" "), words.len()))
}

fn punctuation(text: &'static str) -> Token<'static> {
    Token { kind: TokenKind::Punctuation, text, newline_before: false, start: 0 }
}

/// Writes lines; each token is placed by the rules of the block it belongs to.
struct Printer<'a> {
    options: SqlFormatOptions,
    starts_with_create: bool,
    lines: Vec<(usize, String)>,
    current: String,
    current_indent: usize,
    previous: Option<Token<'a>>,
    last_written: Option<Token<'a>>,
    before_last_written: Option<Token<'a>>,
    last_was_unary: bool,
}

impl<'a> Printer<'a> {
    fn new(options: SqlFormatOptions, starts_with_create: bool) -> Self {
        Self {
            options,
            starts_with_create,
            lines: Vec::new(),
            current: String::new(),
            current_indent: 0,
            previous: None,
            last_written: None,
            before_last_written: None,
            last_was_unary: false,
        }
    }

    fn finish(mut self) -> String {
        self.newline(0);
        let unit = " ".repeat(self.options.indent_width);
        let lines: Vec<String> = self.lines.iter().map(|(indent, text)| format!("{}{text}", unit.repeat(*indent))).collect();
        lines.join("\n")
    }

    fn newline(&mut self, indent: usize) {
        if !self.current.is_empty() {
            self.lines.push((self.current_indent, std::mem::take(&mut self.current)));
        }
        self.current_indent = indent;
        self.previous = None;
    }

    fn block(&mut self, nodes: &[Node<'a>], indent: usize, list: bool) {
        let mut clause: Option<String> = None;
        let mut between_pending = false;
        let mut case_indents: Vec<usize> = Vec::new();
        let mut has_written = false;
        let mut index = 0;
        while index < nodes.len() {
            let wrote_before = has_written;
            if !nodes[index].is_comment() {
                has_written = true;
            }
            let content_indent = if clause.is_none() { indent } else { indent + 1 };
            let token = match &nodes[index] {
                Node::Group { children, is_closed } => {
                    self.group(children, *is_closed);
                    index += 1;
                    continue;
                }
                Node::Token(token) => *token,
            };
            if token.kind == TokenKind::Word
                && case_indents.is_empty()
                && let Some((name, length)) = clause_at(index, nodes)
                && self.starts_clause(&name, wrote_before)
            {
                let words: Vec<Token<'a>> = nodes[index..index + length].iter().filter_map(Node::token).collect();
                let text = words.iter().map(|word| self.cased(word)).collect::<Vec<_>>().join(" ");
                let last = words.last().copied().unwrap_or(token);
                if name.ends_with("JOIN") {
                    self.newline(indent + 1);
                    self.write(&text, last, None);
                    if clause.is_none() {
                        clause = Some("FROM".to_string());
                    }
                } else {
                    self.newline(indent);
                    self.write(&text, last, None);
                    if SET_OPERATORS.contains(&name.as_str()) {
                        clause = None;
                        self.newline(indent);
                    } else {
                        clause = Some(name);
                        self.newline(indent + 1);
                    }
                }
                between_pending = false;
                index += length;
                continue;
            }
            let upper = token.upper();
            match token.kind {
                TokenKind::LineComment => {
                    if token.newline_before || self.current.is_empty() {
                        self.newline(content_indent);
                    }
                    self.write(token.text, token, None);
                    self.newline(content_indent);
                }
                TokenKind::BlockComment if token.newline_before => {
                    self.newline(content_indent);
                    self.write(token.text, token, None);
                    self.newline(content_indent);
                }
                TokenKind::Punctuation if token.text == "," => {
                    self.write(",", token, None);
                    if case_indents.is_empty() && clause.as_deref().map_or(list, |clause| LIST_CLAUSES.contains(&clause)) {
                        self.newline(content_indent);
                    }
                }
                TokenKind::Word if upper == "AND" || upper == "OR" => {
                    if upper == "AND" && between_pending {
                        between_pending = false;
                    } else if case_indents.is_empty() && clause.as_deref().map_or(list, |clause| CONDITION_CLAUSES.contains(&clause)) {
                        self.newline(content_indent);
                    }
                    let text = self.cased(&token);
                    self.write(&text, token, None);
                }
                TokenKind::Word if upper == "BETWEEN" => {
                    between_pending = true;
                    let text = self.cased(&token);
                    self.write(&text, token, None);
                }
                TokenKind::Word if upper == "CASE" => {
                    let text = self.cased(&token);
                    self.write(&text, token, None);
                    case_indents.push(self.current_indent);
                }
                TokenKind::Word if (upper == "WHEN" || upper == "ELSE") && !case_indents.is_empty() => {
                    let case_indent = case_indents.last().copied().unwrap_or_default();
                    self.newline(case_indent + 1);
                    let text = self.cased(&token);
                    self.write(&text, token, None);
                }
                TokenKind::Word if upper == "END" && !case_indents.is_empty() => {
                    let case_indent = case_indents.pop().unwrap_or_default();
                    self.newline(case_indent);
                    let text = self.cased(&token);
                    self.write(&text, token, None);
                }
                _ => {
                    let text = if token.kind == TokenKind::Word { self.cased(&token) } else { token.text.to_string() };
                    self.write(&text, token, None);
                }
            }
            index += 1;
        }
    }

    fn group(&mut self, children: &[Node<'a>], is_closed: bool) {
        let open = punctuation("(");
        let close = punctuation(")");
        if !is_subquery(children)
            && let Some(inline) = self.inline_text(children)
            && inline.chars().count() <= self.options.inline_width
        {
            let text = format!("({inline}{}", if is_closed { ")" } else { "" });
            self.write(&text, if is_closed { close } else { open }, Some(open));
            return;
        }
        self.write("(", open, None);
        let base = self.current_indent;
        self.newline(base + 1);
        self.block(children, base + 1, !is_subquery(children));
        if !is_closed {
            return;
        }
        self.newline(base);
        self.write(")", close, None);
    }

    /// The children of a parenthesis on one line, or `None` when they hold a line comment.
    fn inline_text(&self, nodes: &[Node<'a>]) -> Option<String> {
        let mut printer = Printer::new(self.options, self.starts_with_create);
        printer.last_written = Some(punctuation("("));
        for node in nodes {
            match node {
                Node::Group { children, is_closed } => {
                    let inner = printer.inline_text(children)?;
                    let text = format!("({inner}{}", if *is_closed { ")" } else { "" });
                    printer.write(&text, if *is_closed { punctuation(")") } else { punctuation("(") }, Some(punctuation("(")));
                }
                Node::Token(token) => {
                    if token.kind == TokenKind::LineComment {
                        return None;
                    }
                    let text = if token.kind == TokenKind::Word { printer.cased(token) } else { token.text.to_string() };
                    printer.write(&text, *token, None);
                }
            }
        }
        Some(printer.current)
    }

    /// Whether a clause keyword really starts a clause here, rather than being part of an expression
    /// (`= VALUES(a)`, `FOR UPDATE`, `ON DELETE SET NULL`, `timestamp WITH TIME ZONE`).
    fn starts_clause(&self, name: &str, has_written: bool) -> bool {
        if name.starts_with("WITH") {
            return !has_written;
        }
        let Some(last) = self.last_written else {
            return true;
        };
        match last.kind {
            TokenKind::Symbol => last.text == "*",
            TokenKind::Word => !CLAUSE_BLOCKERS.contains(&last.upper().as_str()),
            _ => true,
        }
    }

    fn cased(&self, token: &Token<'_>) -> String {
        if token.kind != TokenKind::Word {
            return token.text.to_string();
        }
        let upper = token.upper();
        if !is_keyword(&upper) {
            return token.text.to_string();
        }
        match self.options.keyword_case {
            SqlKeywordCase::Upper => upper,
            SqlKeywordCase::Lower => token.text.to_lowercase(),
            SqlKeywordCase::Preserve => token.text.to_string(),
        }
    }

    fn write(&mut self, text: &str, token: Token<'a>, spacing_token: Option<Token<'a>>) {
        let placed = spacing_token.unwrap_or(token);
        if !self.current.is_empty() && self.needs_space(&placed) {
            self.current.push(' ');
        }
        self.current.push_str(text);
        self.last_was_unary =
            token.kind == TokenKind::Symbol && (token.text == "-" || token.text == "+") && Self::is_unary_position(self.last_written.as_ref());
        self.before_last_written = self.last_written;
        self.last_written = Some(token);
        self.previous = Some(token);
    }

    fn is_unary_position(before: Option<&Token<'_>>) -> bool {
        let Some(before) = before else {
            return true;
        };
        match before.kind {
            TokenKind::Symbol => true,
            TokenKind::Punctuation => before.text == "(" || before.text == ",",
            TokenKind::Word => {
                let upper = before.upper();
                is_keyword(&upper) && !matches!(upper.as_str(), "END" | "NULL" | "TRUE" | "FALSE")
            }
            _ => false,
        }
    }

    fn needs_space(&self, token: &Token<'_>) -> bool {
        let Some(previous) = self.previous else {
            return false;
        };
        if matches!(token.text, "," | ";" | ")" | "." | "::" | "]") {
            return false;
        }
        if matches!(previous.text, "(" | "." | "::" | "[") {
            return false;
        }
        if self.last_was_unary {
            return joins_into_operator(token);
        }
        if token.text != "(" {
            return true;
        }
        let introduced_by = |also_after_create_on: bool| {
            self.before_last_written.is_some_and(|before| {
                let upper = before.upper();
                before.kind == TokenKind::Word
                    && (OBJECT_INTRODUCERS.contains(&upper.as_str()) || (also_after_create_on && self.starts_with_create && upper == "ON"))
            })
        };
        match previous.kind {
            TokenKind::Word => {
                if introduced_by(true) {
                    return true;
                }
                let upper = previous.upper();
                is_keyword(&upper) && !FUNCTION_KEYWORDS.contains(&upper.as_str())
            }
            TokenKind::QuotedIdentifier => introduced_by(false),
            _ => true,
        }
    }
}

/// Whether `token` right after a `-` or `+` would be read as one operator or comment with it, as `- -1` would.
fn joins_into_operator(token: &Token<'_>) -> bool {
    matches!(token.kind, TokenKind::Symbol | TokenKind::LineComment | TokenKind::BlockComment) || token.text.starts_with('@')
}

/// What a token of SQL is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TokenKind {
    Word,
    QuotedIdentifier,
    String,
    Number,
    LineComment,
    BlockComment,
    Punctuation,
    Symbol,
}

/// A piece of SQL as written. Whitespace is not a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Token<'a> {
    pub(crate) kind: TokenKind,
    /// The source text; line comments are trimmed of surrounding whitespace.
    pub(crate) text: &'a str,
    /// Whether a line break separated this token from the one before it in the source.
    pub(crate) newline_before: bool,
    /// UTF-8 byte offset of the token in the source.
    pub(crate) start: usize,
}

impl Token<'_> {
    /// The text upper-cased.
    pub(crate) fn upper(&self) -> String {
        self.text.to_uppercase()
    }
}

/// Splits SQL into tokens. Whitespace is dropped; everything else is kept as written.
pub(crate) fn tokens(sql: &str, kind: DatabaseKind) -> Vec<Token<'_>> {
    let bytes = sql.as_bytes();
    let count = bytes.len();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut saw_newline = false;
    while index < count {
        let unit = bytes[index];
        let next = bytes.get(index + 1).copied();
        if matches!(unit, b' ' | b'\t' | b'\n' | b'\r') {
            if unit == b'\n' || unit == b'\r' {
                saw_newline = true;
            }
            index += 1;
            continue;
        }
        let (end, token_kind) = match unit {
            b'\'' => (quoted_end(bytes, index, b'\'', kind == DatabaseKind::MySql), TokenKind::String),
            b'"' => {
                let token_kind = if kind == DatabaseKind::MySql { TokenKind::String } else { TokenKind::QuotedIdentifier };
                (quoted_end(bytes, index, b'"', false), token_kind)
            }
            b'`' if kind == DatabaseKind::MySql => (quoted_end(bytes, index, b'`', false), TokenKind::QuotedIdentifier),
            b'-' if next == Some(b'-') => (scan(bytes, index + 1, |unit| unit != b'\n'), TokenKind::LineComment),
            b'#' if kind == DatabaseKind::MySql => (scan(bytes, index + 1, |unit| unit != b'\n'), TokenKind::LineComment),
            b'/' if next == Some(b'*') => (block_comment_end(bytes, index), TokenKind::BlockComment),
            b'$' if kind == DatabaseKind::PostgreSql && next.is_some_and(|next| !next.is_ascii_digit()) => match dollar_quoted_end(bytes, index) {
                Some(end) => (end, TokenKind::String),
                None => (index + 1, TokenKind::Symbol),
            },
            b'(' | b')' | b',' | b';' | b'.' => (index + 1, TokenKind::Punctuation),
            b':' if next == Some(b':') => (index + 2, TokenKind::Symbol),
            _ if unit.is_ascii_digit() => (scan(bytes, index + 1, |unit| is_word_unit(unit) || unit == b'.'), TokenKind::Number),
            _ if is_word_unit(unit) || matches!(unit, b'@' | b'$' | b':') => {
                (scan(bytes, index + 1, |unit| is_word_unit(unit) || unit == b'$'), TokenKind::Word)
            }
            _ if is_operator_unit(unit) => (scan(bytes, index + 1, is_operator_unit), TokenKind::Symbol),
            _ => (index + 1, TokenKind::Symbol),
        };
        let end = end.min(count);
        let source = sql.get(index..end).unwrap_or_default();
        let text = if token_kind == TokenKind::LineComment { source.trim() } else { source };
        tokens.push(Token { kind: token_kind, text, newline_before: saw_newline, start: index });
        saw_newline = false;
        index = end;
    }
    tokens
}

fn scan(bytes: &[u8], from: usize, continues: impl Fn(u8) -> bool) -> usize {
    let mut end = from;
    while end < bytes.len() && continues(bytes[end]) {
        end += 1;
    }
    end
}

fn quoted_end(bytes: &[u8], start: usize, closing: u8, backslash: bool) -> usize {
    let mut position = start + 1;
    while position < bytes.len() {
        if backslash && bytes[position] == b'\\' {
            position += 2;
            continue;
        }
        if bytes[position] == closing {
            if bytes.get(position + 1) == Some(&closing) {
                position += 2;
                continue;
            }
            return position + 1;
        }
        position += 1;
    }
    bytes.len()
}

fn block_comment_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start + 2;
    while end + 1 < bytes.len() && !(bytes[end] == b'*' && bytes[end + 1] == b'/') {
        end += 1;
    }
    (end + 2).min(bytes.len())
}

fn dollar_quoted_end(bytes: &[u8], start: usize) -> Option<usize> {
    let tag_end = scan(bytes, start + 1, is_word_unit);
    if bytes.get(tag_end) != Some(&b'$') {
        return None;
    }
    let tag = &bytes[start..=tag_end];
    let mut end = tag_end + 1;
    while end + tag.len() <= bytes.len() && &bytes[end..end + tag.len()] != tag {
        end += 1;
    }
    Some((end + tag.len()).min(bytes.len()))
}

/// Letters, digits, `_` and every byte of a non-ASCII character.
pub(crate) fn is_word_unit(unit: u8) -> bool {
    unit.is_ascii_alphanumeric() || unit == b'_' || unit >= 0x80
}

fn is_operator_unit(unit: u8) -> bool {
    matches!(unit, b'<' | b'>' | b'=' | b'!' | b'|' | b'&' | b'+' | b'-' | b'*' | b'/' | b'%' | b'~' | b'^')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(lines: &[&str]) -> String {
        lines.join("\n")
    }

    #[test]
    fn puts_each_clause_on_its_own_line_with_indented_contents() {
        let sql = "select a, b from t where x = 1 and y = 'it''s' order by a desc limit 10";

        assert_eq!(
            format(sql, DatabaseKind::MySql, SqlFormatOptions::default()),
            lines(&[
                "SELECT",
                "    a,",
                "    b",
                "FROM",
                "    t",
                "WHERE",
                "    x = 1",
                "    AND y = 'it''s'",
                "ORDER BY",
                "    a DESC",
                "LIMIT",
                "    10",
            ])
        );
    }

    #[test]
    fn indents_subqueries_inside_their_parentheses() {
        assert_eq!(
            format("select * from (select id from t) s", DatabaseKind::PostgreSql, SqlFormatOptions::default()),
            lines(&[
                "SELECT",
                "    *",
                "FROM",
                "    (",
                "        SELECT",
                "            id",
                "        FROM",
                "            t",
                "    ) s",
            ])
        );
    }

    #[test]
    fn formats_nested_conditions_like_hand_written_queries() {
        let sql = lines(&[
            "-- 最新の注文が無い顧客",
            "create temporary table lost as",
            "select c.customer_id from customers c",
            "where",
            "  -- 最新の注文",
            "  not exists (select 1 from orders o where c.customer_id = o.customer_id and (o.customer_number, o.version_number, o.branch_number) in (select customer_id, max(version) as max_version from orders where deleted_at is null group by customer_id))",
            "  and c.deleted_at is null",
            "group by customer_id;",
        ]);

        assert_eq!(
            format(&sql, DatabaseKind::MySql, SqlFormatOptions::default()),
            lines(&[
                "-- 最新の注文が無い顧客",
                "CREATE TEMPORARY TABLE lost AS",
                "SELECT",
                "    c.customer_id",
                "FROM",
                "    customers c",
                "WHERE",
                "    -- 最新の注文",
                "    NOT EXISTS (",
                "        SELECT",
                "            1",
                "        FROM",
                "            orders o",
                "        WHERE",
                "            c.customer_id = o.customer_id",
                "            AND (",
                "                o.customer_number,",
                "                o.version_number,",
                "                o.branch_number",
                "            ) IN (",
                "                SELECT",
                "                    customer_id,",
                "                    MAX(version) AS max_version",
                "                FROM",
                "                    orders",
                "                WHERE",
                "                    deleted_at IS NULL",
                "                GROUP BY",
                "                    customer_id",
                "            )",
                "    )",
                "    AND c.deleted_at IS NULL",
                "GROUP BY",
                "    customer_id;",
            ])
        );
    }

    #[test]
    fn keeps_joins_inside_from_with_their_conditions() {
        let sql = "select * from a left join (select a_id, max(v) as v from b group by a_id) as mb on a.id = mb.a_id and a.v = mb.v join c on c.id = a.c_id";

        assert_eq!(
            format(sql, DatabaseKind::PostgreSql, SqlFormatOptions::default()),
            lines(&[
                "SELECT",
                "    *",
                "FROM",
                "    a",
                "    LEFT JOIN (",
                "        SELECT",
                "            a_id,",
                "            MAX(v) AS v",
                "        FROM",
                "            b",
                "        GROUP BY",
                "            a_id",
                "    ) AS mb ON a.id = mb.a_id",
                "    AND a.v = mb.v",
                "    JOIN c ON c.id = a.c_id",
            ])
        );
    }

    #[test]
    fn keeps_short_lists_function_calls_and_casts_tight() {
        let sql = "select count(*), t.id::text, row_number() over (partition by a order by b) as rn from t where a = -1 and b in (1, 2) and c between 1 and 5";

        assert_eq!(
            format(sql, DatabaseKind::PostgreSql, SqlFormatOptions::default()),
            lines(&[
                "SELECT",
                "    COUNT(*),",
                "    t.id::TEXT,",
                "    ROW_NUMBER() OVER (PARTITION BY a ORDER BY b) AS rn",
                "FROM",
                "    t",
                "WHERE",
                "    a = -1",
                "    AND b IN (1, 2)",
                "    AND c BETWEEN 1 AND 5",
            ])
        );
    }

    #[test]
    fn keeps_repeated_signs_apart() {
        for (sql, expression) in [
            ("select - -1", "- -1"),
            ("select 2 - - 1", "2 - -1"),
            ("select - - -a", "- - -a"),
            ("select + -1", "+ -1"),
            ("select (- -1)", "(- -1)"),
            ("select - @a", "- @a"),
        ] {
            for kind in DatabaseKind::ALL {
                assert_eq!(format(sql, kind, SqlFormatOptions::default()), format!("SELECT\n    {expression}"), "{sql}");
            }
        }
    }

    #[test]
    fn returns_deeply_nested_sql_unchanged() {
        let nested = |depth: usize| format!("select {}1{}", "(".repeat(depth), ")".repeat(depth));
        assert!(format(&nested(MAXIMUM_DEPTH), DatabaseKind::MySql, SqlFormatOptions::default()).starts_with("SELECT\n"));
        for sql in [nested(MAXIMUM_DEPTH + 1), nested(200_000), "(".repeat(200_000)] {
            assert_eq!(format(&sql, DatabaseKind::PostgreSql, SqlFormatOptions::default()), sql);
        }
    }

    #[test]
    fn breaks_case_expressions() {
        assert_eq!(
            format("select case when a = 1 then 'x' else 'y' end as label from t", DatabaseKind::MySql, SqlFormatOptions::default()),
            lines(&["SELECT", "    CASE", "        WHEN a = 1 THEN 'x'", "        ELSE 'y'", "    END AS label", "FROM", "    t"])
        );
    }

    #[test]
    fn preserves_comments_strings_and_identifier_case() {
        let formatted =
            format("select `MixedCase` -- keep me\nfrom Users where name = 'select from'", DatabaseKind::MySql, SqlFormatOptions::default());

        assert_eq!(
            formatted,
            lines(&["SELECT", "    `MixedCase` -- keep me", "FROM", "    Users", "WHERE", "    name = 'select from'"])
        );
    }

    #[test]
    fn separates_statements_with_one_blank_line() {
        assert_eq!(format("select 1; select 2", DatabaseKind::MySql, SqlFormatOptions::default()), "SELECT\n    1;\n\nSELECT\n    2");
    }

    #[test]
    fn puts_insert_targets_and_rows_in_their_clauses() {
        let sql = "insert into t (a, b) values (1, 'x'), (2, 'y') on duplicate key update b = values(b)";

        assert_eq!(
            format(sql, DatabaseKind::MySql, SqlFormatOptions::default()),
            lines(&["INSERT INTO", "    t (a, b)", "VALUES", "    (1, 'x'),", "    (2, 'y')", "ON DUPLICATE KEY UPDATE", "    b = VALUES(b)"])
        );
    }

    #[test]
    fn breaks_long_column_definitions() {
        let sql = "create table t (id int primary key, name varchar(50) not null, created_at timestamp)";

        assert_eq!(
            format(sql, DatabaseKind::MySql, SqlFormatOptions::default()),
            lines(&["CREATE TABLE t (", "    id INT PRIMARY KEY,", "    name VARCHAR(50) NOT NULL,", "    created_at TIMESTAMP", ")"])
        );
    }

    #[test]
    fn leaves_locking_clauses_on_their_line() {
        assert_eq!(
            format("select * from t where id = 1 for update", DatabaseKind::MySql, SqlFormatOptions::default()),
            lines(&["SELECT", "    *", "FROM", "    t", "WHERE", "    id = 1 FOR UPDATE"])
        );
    }

    #[test]
    fn applies_the_chosen_keyword_case() {
        let lower = SqlFormatOptions { keyword_case: SqlKeywordCase::Lower, ..SqlFormatOptions::default() };
        assert_eq!(
            format("SELECT a FROM t WHERE b IS NULL", DatabaseKind::MySql, lower),
            lines(&["select", "    a", "from", "    t", "where", "    b is null"])
        );
        let preserve = SqlFormatOptions { keyword_case: SqlKeywordCase::Preserve, indent_width: 2, ..SqlFormatOptions::default() };
        assert_eq!(format("Select a From t", DatabaseKind::MySql, preserve), "Select\n  a\nFrom\n  t");
    }
}
