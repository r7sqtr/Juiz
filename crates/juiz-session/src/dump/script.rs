//! Splitting a SQL file into statements line by line as it is read, the way the mysql and psql clients do:
//! delimiters inside strings, quoted names, comments and dollar-quoted bodies are ignored, MySQL `DELIMITER`
//! lines and `/*!...*/` comments are honoured, and PostgreSQL `COPY ... FROM stdin` data is passed on as it is.

use juiz_core::DatabaseKind;

use super::DumpError;

/// COPY data is passed on in blocks of about this size.
const COPY_BLOCK: usize = 256 * 1024;

/// A piece of the script, in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Item {
    /// A statement without its delimiter. `line` is where it starts, 1-based.
    Statement { sql: Vec<u8>, line: u64 },
    /// A `COPY ... FROM stdin` statement. Its data follows as [`Item::CopyData`] blocks and an [`Item::CopyEnd`].
    CopyStart { sql: Vec<u8>, line: u64 },
    /// Whole lines of COPY data.
    CopyData(Vec<u8>),
    CopyEnd,
    /// A MySQL `DELIMITER` line, with the delimiter that ends the statements after it.
    Delimiter(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Normal,
    Quoted { quote: u8, escapes: bool },
    BlockComment { depth: u32 },
    DollarQuoted { tag: Vec<u8> },
}

pub(super) struct Splitter {
    kind: DatabaseKind,
    database: String,
    backslash_escapes: bool,
    /// The escape modes before each `SET sql_mode = '...'`, restored by `SET sql_mode = @variable`.
    saved_escapes: Vec<bool>,
    delimiter: Vec<u8>,
    special: [bool; 256],
    state: State,
    statement: Vec<u8>,
    statement_line: u64,
    line: u64,
    in_copy: bool,
    copy_data: Vec<u8>,
    /// The most bytes one statement may have.
    statement_limit: usize,
}

impl Splitter {
    /// A splitter for a script run against `database`. `backslash_escapes` is whether `\` escapes in strings at
    /// first; `SET sql_mode` and `SET standard_conforming_strings` statements in the script change it.
    pub(super) fn new(kind: DatabaseKind, database: &str, backslash_escapes: bool) -> Self {
        let mut splitter = Self {
            kind,
            database: database.to_string(),
            backslash_escapes,
            saved_escapes: Vec::new(),
            delimiter: b";".to_vec(),
            special: [false; 256],
            state: State::Normal,
            statement: Vec::new(),
            statement_line: 0,
            line: 0,
            in_copy: false,
            copy_data: Vec::new(),
            statement_limit: usize::MAX,
        };
        splitter.update_special();
        splitter
    }

    /// Fails at statements of more than `limit` bytes instead of collecting them.
    pub(super) fn with_statement_limit(self, limit: usize) -> Self {
        Self { statement_limit: limit, ..self }
    }

    /// Takes one line of the file, with its line ending, and appends what it completes to `items`.
    pub(super) fn push_line(&mut self, line: &[u8], items: &mut Vec<Item>) -> Result<(), DumpError> {
        self.line += 1;
        let line = if self.line == 1 { line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line) } else { line };
        if self.in_copy {
            if trim_line_end(line) == b"\\." {
                self.end_copy(items);
            } else {
                self.copy_data.extend_from_slice(line);
                if self.copy_data.len() >= COPY_BLOCK {
                    items.push(Item::CopyData(std::mem::take(&mut self.copy_data)));
                }
            }
            return Ok(());
        }
        if self.statement.is_empty() && self.state == State::Normal && self.client_command(line, items)? {
            return Ok(());
        }
        let first = items.len();
        self.scan(line, items);
        let finished = items[first..].iter().find_map(|item| match item {
            Item::Statement { sql, line } | Item::CopyStart { sql, line } if sql.len() > self.statement_limit => Some(*line),
            _ => None,
        });
        match finished.or((self.statement.len() > self.statement_limit).then_some(self.statement_line)) {
            Some(line) => Err(too_long("statement", line, self.statement_limit)),
            None => Ok(()),
        }
    }

    /// Ends the script, appending a last statement that has no delimiter.
    pub(super) fn finish(&mut self, items: &mut Vec<Item>) {
        if !self.in_copy {
            self.finish_statement(items);
        }
        if self.in_copy {
            self.end_copy(items);
        }
    }

    fn end_copy(&mut self, items: &mut Vec<Item>) {
        if !self.copy_data.is_empty() {
            items.push(Item::CopyData(std::mem::take(&mut self.copy_data)));
        }
        items.push(Item::CopyEnd);
        self.in_copy = false;
    }

    /// Handles a `DELIMITER` line or a psql backslash command. Returns whether the line was one.
    fn client_command(&mut self, line: &[u8], items: &mut Vec<Item>) -> Result<bool, DumpError> {
        let trimmed = trim_blanks(line);
        match self.kind {
            DatabaseKind::MySql => {
                const KEYWORD: &[u8] = b"delimiter";
                if trimmed.starts_with(b"/*M!999999\\-") {
                    return Ok(true);
                }
                if trimmed.len() > KEYWORD.len() && trimmed[..KEYWORD.len()].eq_ignore_ascii_case(KEYWORD) && is_blank(trimmed[KEYWORD.len()]) {
                    let token: Vec<u8> = trim_blanks(&trimmed[KEYWORD.len()..]).iter().take_while(|byte| !byte.is_ascii_whitespace()).copied().collect();
                    if !token.is_empty() {
                        items.push(Item::Delimiter(token.clone()));
                        self.delimiter = token;
                        self.update_special();
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            DatabaseKind::PostgreSql => {
                if trimmed.first() != Some(&b'\\') {
                    return Ok(false);
                }
                let command = String::from_utf8_lossy(trim_line_end(trimmed)).trim_end().to_string();
                let mut words = command[1..].split_whitespace();
                let name = words.next().unwrap_or_default();
                let unsupported = || Err(DumpError::UnsupportedCommand { line: self.line, command: command.clone() });
                match name {
                    "restrict" | "unrestrict" | "set" | "unset" | "pset" | "echo" | "qecho" | "timing" | "." => Ok(true),
                    "encoding" if words.next().is_some_and(|encoding| encoding.eq_ignore_ascii_case("UTF8") || encoding.eq_ignore_ascii_case("UTF-8")) => Ok(true),
                    "connect" | "c" => match connect_database(&command) {
                        Some(database) if database != self.database && database != "-" => unsupported(),
                        _ => Ok(true),
                    },
                    _ => unsupported(),
                }
            }
        }
    }

    fn scan(&mut self, line: &[u8], items: &mut Vec<Item>) {
        let mut index = 0;
        while index < line.len() {
            match &self.state {
                State::Quoted { quote, escapes } => {
                    let (quote, escapes) = (*quote, *escapes);
                    let rest = &line[index..];
                    match rest.iter().position(|&byte| byte == quote || (escapes && byte == b'\\')) {
                        None => {
                            self.statement.extend_from_slice(rest);
                            index = line.len();
                        }
                        Some(offset) => {
                            let at = index + offset;
                            let end = if line[at] == b'\\' || line.get(at + 1) == Some(&quote) {
                                (at + 2).min(line.len())
                            } else {
                                self.state = State::Normal;
                                at + 1
                            };
                            self.statement.extend_from_slice(&line[index..end]);
                            index = end;
                        }
                    }
                }
                State::BlockComment { depth } => {
                    let depth = *depth;
                    let nests = self.kind == DatabaseKind::PostgreSql;
                    let rest = &line[index..];
                    let found = rest.windows(2).position(|pair| pair == b"*/" || (nests && pair == b"/*"));
                    match found {
                        None => index = line.len(),
                        Some(offset) => {
                            index += offset + 2;
                            if rest[offset] == b'/' {
                                self.state = State::BlockComment { depth: depth + 1 };
                            } else if depth > 1 {
                                self.state = State::BlockComment { depth: depth - 1 };
                            } else {
                                self.state = State::Normal;
                                if !self.statement.is_empty() {
                                    self.statement.push(b' ');
                                }
                            }
                        }
                    }
                }
                State::DollarQuoted { tag } => {
                    let rest = &line[index..];
                    match rest.windows(tag.len()).position(|window| window == tag.as_slice()) {
                        None => {
                            self.statement.extend_from_slice(rest);
                            index = line.len();
                        }
                        Some(offset) => {
                            let end = index + offset + tag.len();
                            self.statement.extend_from_slice(&line[index..end]);
                            index = end;
                            self.state = State::Normal;
                        }
                    }
                }
                State::Normal => {
                    if line[index..].starts_with(&self.delimiter) {
                        index += self.delimiter.len();
                        if self.finish_statement(items) {
                            return;
                        }
                        continue;
                    }
                    let byte = line[index];
                    if !self.special[usize::from(byte)] {
                        let run = line[index..].iter().position(|&next| self.special[usize::from(next)]).unwrap_or(line.len() - index);
                        let text = &line[index..index + run];
                        if self.statement.is_empty() {
                            let content = text.iter().position(|next| !next.is_ascii_whitespace()).unwrap_or(text.len());
                            self.push_content(&text[content..]);
                        } else {
                            self.statement.extend_from_slice(text);
                        }
                        index += run;
                        continue;
                    }
                    index = self.scan_special(line, index);
                    if index == usize::MAX {
                        return;
                    }
                }
            }
        }
    }

    /// Handles a quote, comment or dollar sign at `index` in the normal state. Returns where scanning goes on, or
    /// `usize::MAX` when the rest of the line is a comment.
    fn scan_special(&mut self, line: &[u8], index: usize) -> usize {
        let mysql = self.kind == DatabaseKind::MySql;
        let byte = line[index];
        let next = line.get(index + 1).copied();
        match byte {
            b'\'' => {
                let escapes = self.backslash_escapes || (!mysql && self.follows_escape_prefix());
                self.push_content(&[byte]);
                self.state = State::Quoted { quote: byte, escapes };
                index + 1
            }
            b'"' => {
                self.push_content(&[byte]);
                self.state = State::Quoted { quote: byte, escapes: mysql && self.backslash_escapes };
                index + 1
            }
            b'`' if mysql => {
                self.push_content(&[byte]);
                self.state = State::Quoted { quote: byte, escapes: false };
                index + 1
            }
            b'-' if next == Some(b'-') && (!mysql || line.get(index + 2).is_none_or(|after| after.is_ascii_whitespace() || *after < 0x20)) => {
                self.end_line_comment();
                usize::MAX
            }
            b'#' if mysql => {
                self.end_line_comment();
                usize::MAX
            }
            b'/' if next == Some(b'*') => {
                let third = line.get(index + 2).copied();
                let executable = mysql && (matches!(third, Some(b'!' | b'+')) || (third == Some(b'M') && line.get(index + 3) == Some(&b'!')));
                if executable {
                    self.push_content(b"/*");
                } else {
                    self.state = State::BlockComment { depth: 1 };
                }
                index + 2
            }
            b'$' if !mysql => match dollar_tag(line, index, self.statement.last().copied()) {
                Some(tag) => {
                    self.push_content(&tag);
                    let length = tag.len();
                    self.state = State::DollarQuoted { tag };
                    index + length
                }
                None => {
                    self.push_content(&[byte]);
                    index + 1
                }
            },
            _ => {
                self.push_content(&[byte]);
                index + 1
            }
        }
    }

    fn end_line_comment(&mut self) {
        if !self.statement.is_empty() {
            self.statement.push(b'\n');
        }
    }

    fn push_content(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.statement.is_empty() {
            self.statement_line = self.line;
        }
        self.statement.extend_from_slice(bytes);
    }

    fn follows_escape_prefix(&self) -> bool {
        match self.statement.as_slice() {
            [.., before, b'E' | b'e'] => !is_identifier_byte(*before),
            [b'E' | b'e'] => true,
            _ => false,
        }
    }

    /// Emits the statement collected so far. Returns whether it starts COPY data.
    fn finish_statement(&mut self, items: &mut Vec<Item>) -> bool {
        while self.statement.last().is_some_and(u8::is_ascii_whitespace) {
            self.statement.pop();
        }
        if self.statement.is_empty() {
            return false;
        }
        let sql = std::mem::take(&mut self.statement);
        self.follow_settings(&sql);
        if self.kind == DatabaseKind::PostgreSql && is_copy_from_stdin(&sql) {
            items.push(Item::CopyStart { sql, line: self.statement_line });
            self.in_copy = true;
            return true;
        }
        items.push(Item::Statement { sql, line: self.statement_line });
        false
    }

    /// Follows `SET` statements that change whether `\` escapes in strings, including mysqldump's
    /// `/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='...' */` and the later `SET SQL_MODE=@OLD_SQL_MODE`.
    fn follow_settings(&mut self, sql: &[u8]) {
        if sql.len() > 1024 {
            return;
        }
        let lower = String::from_utf8_lossy(sql).to_ascii_lowercase();
        let unwrapped = match lower.strip_prefix("/*!") {
            Some(rest) => rest.trim_start_matches(|character: char| character.is_ascii_digit()).trim_end().trim_end_matches("*/"),
            None => lower.as_str(),
        };
        let Some(assignments) = unwrapped.trim().strip_prefix("set ") else {
            return;
        };
        match self.kind {
            DatabaseKind::MySql => {
                for assignment in split_outside_quotes(assignments, b',') {
                    let Some((target, value)) = assignment.split_once('=') else {
                        continue;
                    };
                    let target = target.trim().trim_start_matches("session ").trim_start_matches("@@session.").trim_start_matches("@@");
                    if target != "sql_mode" {
                        continue;
                    }
                    let value = value.trim();
                    if value.starts_with('\'') || value.starts_with('"') {
                        self.saved_escapes.push(self.backslash_escapes);
                        self.backslash_escapes = !value.contains("no_backslash_escapes");
                    } else if let Some(previous) = self.saved_escapes.pop() {
                        self.backslash_escapes = previous;
                    }
                }
            }
            DatabaseKind::PostgreSql => {
                if let Some(value) = assignments.trim_start().strip_prefix("standard_conforming_strings") {
                    self.backslash_escapes = value.contains("off") || value.contains("false");
                }
            }
        }
    }

    fn update_special(&mut self) {
        self.special = [false; 256];
        for byte in [b'\'', b'"', b'`', b'-', b'#', b'/', b'$'] {
            self.special[usize::from(byte)] = true;
        }
        if let Some(first) = self.delimiter.first() {
            self.special[usize::from(*first)] = true;
        }
    }
}

/// The error for a line or statement of the script that starts on `line` and has more than `limit` bytes.
pub(super) fn too_long(part: &str, line: u64, limit: usize) -> DumpError {
    const GIBIBYTE: usize = 1024 * 1024 * 1024;
    let size = if limit.is_multiple_of(GIBIBYTE) { format!("{} GiB", limit / GIBIBYTE) } else { format!("{limit} bytes") };
    DumpError::Io(format!("Line {line}: the {part} that starts here is longer than {size}, the most a restore can read. The file may be damaged or not a SQL script."))
}

/// `text` split at `separator` where it is not inside single or double quotes.
fn split_outside_quotes(text: &str, separator: u8) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut quote: Option<u8> = None;
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'\'' || byte == b'"' => quote = Some(byte),
            None if byte == separator => {
                parts.push(&text[start..index]);
                start = index + 1;
            }
            None => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// The opening `$tag$` of a dollar-quoted string at `index`, unless the `$` belongs to a name or a parameter.
fn dollar_tag(line: &[u8], index: usize, before: Option<u8>) -> Option<Vec<u8>> {
    if before.is_some_and(is_identifier_byte) {
        return None;
    }
    let mut position = index + 1;
    if line.get(position).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    while line.get(position).is_some_and(|byte| is_identifier_byte(*byte)) {
        position += 1;
    }
    (line.get(position) == Some(&b'$')).then(|| line[index..=position].to_vec())
}

/// Whether `sql` is `COPY ... FROM stdin`, looking at words outside quotes.
fn is_copy_from_stdin(sql: &[u8]) -> bool {
    if sql.len() < 4 || !sql[..4].eq_ignore_ascii_case(b"copy") || sql.get(4).is_some_and(|byte| is_identifier_byte(*byte)) {
        return false;
    }
    let mut words: Vec<&[u8]> = Vec::new();
    let mut index = 0;
    while index < sql.len() {
        let byte = sql[index];
        if byte == b'\'' || byte == b'"' {
            index += 1;
            while index < sql.len() && sql[index] != byte {
                index += 1;
            }
            index += 1;
            words.push(b"");
        } else if is_identifier_byte(byte) {
            let start = index;
            while index < sql.len() && is_identifier_byte(sql[index]) {
                index += 1;
            }
            words.push(&sql[start..index]);
        } else {
            index += 1;
        }
    }
    words.windows(2).any(|pair| pair[0].eq_ignore_ascii_case(b"from") && pair[1].eq_ignore_ascii_case(b"stdin"))
}

/// The database a psql `\connect` line names: `\connect name`, `\c "name"` or
/// `\connect -reuse-previous=on "dbname='name'"`. `None` when it names none.
fn connect_database(command: &str) -> Option<String> {
    let arguments = command.split_once(char::is_whitespace).map(|(_, rest)| rest).unwrap_or_default();
    let first = shell_words(arguments).into_iter().find(|word| !word.starts_with("-reuse-previous"))?;
    let Some(start) = first.find("dbname=") else {
        return Some(first);
    };
    let value = &first[start + "dbname=".len()..];
    match value.strip_prefix('\'') {
        Some(quoted) => {
            let mut name = String::new();
            let mut characters = quoted.chars();
            while let Some(character) = characters.next() {
                match character {
                    '\\' => name.extend(characters.next()),
                    '\'' => break,
                    other => name.push(other),
                }
            }
            Some(name)
        }
        None => Some(value.split_whitespace().next().unwrap_or_default().to_string()),
    }
}

/// Words split on whitespace, with single- and double-quoted parts kept together and their quotes removed.
fn shell_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for character in text.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => word.push(character),
            None if character == '"' || character == '\'' => {
                quote = Some(character);
                started = true;
            }
            None if character.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            None => {
                word.push(character);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

fn trim_line_end(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && matches!(line[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    &line[..end]
}

fn trim_blanks(line: &[u8]) -> &[u8] {
    let start = line.iter().position(|byte| !is_blank(*byte)).unwrap_or(line.len());
    &line[start..]
}

fn is_blank(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(kind: DatabaseKind, script: &[u8]) -> Result<Vec<Item>, DumpError> {
        let mut splitter = Splitter::new(kind, "shop", kind == DatabaseKind::MySql);
        let mut items = Vec::new();
        for line in script.split_inclusive(|byte| *byte == b'\n') {
            splitter.push_line(line, &mut items)?;
        }
        splitter.finish(&mut items);
        Ok(items)
    }

    fn statements(kind: DatabaseKind, script: &str) -> Vec<(String, u64)> {
        split(kind, script.as_bytes())
            .unwrap()
            .into_iter()
            .filter_map(|item| match item {
                Item::Statement { sql, line } | Item::CopyStart { sql, line } => Some((String::from_utf8(sql).unwrap(), line)),
                _ => None,
            })
            .collect()
    }

    fn texts(kind: DatabaseKind, script: &str) -> Vec<String> {
        statements(kind, script).into_iter().map(|(sql, _)| sql).collect()
    }

    #[test]
    fn splits_statements_and_reports_their_first_line() {
        let script = "-- header\n\nSELECT 1;\n  SELECT\n    2 ; SELECT 3\n";
        assert_eq!(statements(DatabaseKind::MySql, script), [("SELECT 1".to_string(), 3), ("SELECT\n    2".to_string(), 4), ("SELECT 3".to_string(), 5)]);
    }

    #[test]
    fn ignores_delimiters_in_strings_names_and_comments() {
        let script = "INSERT INTO t VALUES ('a;b', \"c;d\", `e;f`); -- x; y\n# hash; comment\n/* block;\n comment */ SELECT 'it''s; ok';\n";
        assert_eq!(texts(DatabaseKind::MySql, script), ["INSERT INTO t VALUES ('a;b', \"c;d\", `e;f`)", "SELECT 'it''s; ok'"]);
    }

    #[test]
    fn keeps_strings_spanning_lines_and_follows_backslash_escapes() {
        let script = "INSERT INTO t VALUES ('line one;\nline \\' two;', 'x');\nSELECT 2;\n";
        assert_eq!(texts(DatabaseKind::MySql, script), ["INSERT INTO t VALUES ('line one;\nline \\' two;', 'x')", "SELECT 2"]);
        let off = "SET SQL_MODE='NO_BACKSLASH_ESCAPES';\nSELECT 'a\\';\nSELECT 2;\n";
        assert_eq!(texts(DatabaseKind::MySql, off), ["SET SQL_MODE='NO_BACKSLASH_ESCAPES'", "SELECT 'a\\'", "SELECT 2"]);
        let restored = [
            "/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO,NO_BACKSLASH_ESCAPES' */;",
            "SELECT 'a\\';",
            "/*!50003 SET @saved_sql_mode = @@sql_mode */ ;",
            "/*!50003 SET sql_mode = 'STRICT_TRANS_TABLES' */ ;",
            "SELECT 'b\\';';",
            "/*!50003 SET sql_mode = @saved_sql_mode */ ;",
            "SELECT 'c\\';",
            "SET SQL_MODE=@OLD_SQL_MODE;",
            "SELECT 'd\\';';",
        ]
        .join("\n");
        let found = texts(DatabaseKind::MySql, &restored);
        assert_eq!(found[1], "SELECT 'a\\'");
        assert_eq!(found[4], "SELECT 'b\\';'");
        assert_eq!(found[6], "SELECT 'c\\'");
        assert_eq!(found[8], "SELECT 'd\\';'");
    }

    #[test]
    fn honours_delimiter_lines_and_conditional_comments() {
        let script = [
            "/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */;",
            "/*M!999999\\- enable the sandbox mode */ ",
            "DELIMITER ;;",
            "/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER `tr` BEFORE INSERT ON `t` FOR EACH ROW BEGIN",
            "  SET NEW.a = 1;",
            "  SET NEW.b = 'x;;y';",
            "END */;;",
            "delimiter ;",
            "/*!40000 ALTER TABLE `t` ENABLE KEYS */;",
        ]
        .join("\n");
        let found = texts(DatabaseKind::MySql, &script);
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[0], "/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */");
        assert!(found[1].starts_with("/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER"), "{}", found[1]);
        assert!(found[1].ends_with("SET NEW.b = 'x;;y';\nEND */"), "{}", found[1]);
        assert_eq!(found[2], "/*!40000 ALTER TABLE `t` ENABLE KEYS */");
    }

    #[test]
    fn reports_delimiter_changes_in_file_order() {
        let items = split(DatabaseKind::MySql, b"INSERT INTO t VALUES (1);\nDELIMITER ;;\nINSERT INTO t VALUES (2); INSERT INTO t VALUES (3);;\nDELIMITER ;\nINSERT INTO t VALUES (4);\n").unwrap();
        assert_eq!(
            items,
            [
                Item::Statement { sql: b"INSERT INTO t VALUES (1)".to_vec(), line: 1 },
                Item::Delimiter(b";;".to_vec()),
                Item::Statement { sql: b"INSERT INTO t VALUES (2); INSERT INTO t VALUES (3)".to_vec(), line: 3 },
                Item::Delimiter(b";".to_vec()),
                Item::Statement { sql: b"INSERT INTO t VALUES (4)".to_vec(), line: 5 },
            ]
        );
    }

    #[test]
    fn requires_a_space_after_double_dash_on_mysql() {
        assert_eq!(texts(DatabaseKind::MySql, "SELECT 1--1;\nSELECT 2;\n"), ["SELECT 1--1", "SELECT 2"]);
        assert_eq!(texts(DatabaseKind::PostgreSql, "SELECT 1--1;\nSELECT 2;\n"), ["SELECT 1\nSELECT 2"]);
    }

    #[test]
    fn keeps_dollar_quoted_bodies_and_escape_strings_together() {
        let script = [
            "CREATE FUNCTION f() RETURNS integer LANGUAGE plpgsql AS $_$",
            "BEGIN",
            "  RETURN 1; -- not a comment end;",
            "END;",
            "$_$;",
            "SELECT $1, a$b$c, E'it\\'s;';",
            "SELECT 'plain\\';",
            "/* outer /* inner; */ still; */ SELECT 3;",
        ]
        .join("\n");
        let found = texts(DatabaseKind::PostgreSql, &script);
        assert_eq!(found.len(), 4, "{found:?}");
        assert!(found[0].ends_with("END;\n$_$"), "{}", found[0]);
        assert!(found[0].contains("RETURN 1; -- not a comment end;"));
        assert_eq!(found[1], "SELECT $1, a$b$c, E'it\\'s;'");
        assert_eq!(found[2], "SELECT 'plain\\'");
        assert_eq!(found[3], "SELECT 3");
    }

    #[test]
    fn passes_copy_data_through_until_the_end_marker() {
        let script = b"COPY public.t (id, note) FROM stdin;\n1\tsemi; colon\n2\t\\N\n3\tback\\\\slash\\nline\n\\.\nSELECT 1;\n";
        let items = split(DatabaseKind::PostgreSql, script).unwrap();
        assert_eq!(
            items,
            [
                Item::CopyStart { sql: b"COPY public.t (id, note) FROM stdin".to_vec(), line: 1 },
                Item::CopyData(b"1\tsemi; colon\n2\t\\N\n3\tback\\\\slash\\nline\n".to_vec()),
                Item::CopyEnd,
                Item::Statement { sql: b"SELECT 1".to_vec(), line: 6 },
            ]
        );
        let unterminated = split(DatabaseKind::PostgreSql, b"copy t from STDIN;\n1\n").unwrap();
        assert_eq!(unterminated.last(), Some(&Item::CopyEnd));
        assert!(matches!(&split(DatabaseKind::PostgreSql, b"COPY t TO STDOUT;\n").unwrap()[0], Item::Statement { .. }));
        assert!(matches!(&split(DatabaseKind::PostgreSql, b"COPY t (\"from\", stdin) TO STDOUT;\n").unwrap()[0], Item::Statement { .. }));
    }

    #[test]
    fn refuses_statements_longer_than_the_limit() {
        let run = |script: &str| {
            let mut splitter = Splitter::new(DatabaseKind::MySql, "shop", true).with_statement_limit(12);
            let mut items = Vec::new();
            script.split_inclusive('\n').try_for_each(|line| splitter.push_line(line.as_bytes(), &mut items))
        };
        assert_eq!(run("SELECT 1234;\nSELECT 1234;\n-- a long comment is dropped\nSELECT 1\n;\n"), Ok(()));
        assert_eq!(run("SELECT 1;\nSELECT 123456;\n"), Err(too_long("statement", 2, 12)));
        assert_eq!(run("SELECT 1;\n\nSELECT '\n;;;;\n;;;;\n"), Err(too_long("statement", 3, 12)));
        assert!(too_long("line", 7, 1024 * 1024 * 1024).to_string().starts_with("Line 7: the line that starts here is longer than 1 GiB,"));
    }

    #[test]
    fn splits_copy_data_into_blocks() {
        let mut script = b"COPY t FROM stdin;\n".to_vec();
        for row in 0..40_000 {
            script.extend_from_slice(format!("{row}\tsome text for the row\n").as_bytes());
        }
        script.extend_from_slice(b"\\.\n");
        let items = split(DatabaseKind::PostgreSql, &script).unwrap();
        let blocks: Vec<&Vec<u8>> = items.iter().filter_map(|item| if let Item::CopyData(data) = item { Some(data) } else { None }).collect();
        assert!(blocks.len() > 1);
        assert!(blocks.iter().all(|block| block.ends_with(b"\n")));
        assert_eq!(blocks.iter().map(|block| block.len()).sum::<usize>(), script.len() - b"COPY t FROM stdin;\n\\.\n".len());
    }

    #[test]
    fn ignores_harmless_psql_commands_and_refuses_others() {
        let script = "\\restrict abc123\nSET x = 1;\n\\connect -reuse-previous=on \"dbname='shop'\"\n\\c shop\n\\unrestrict abc123\n";
        assert_eq!(texts(DatabaseKind::PostgreSql, script), ["SET x = 1"]);
        let other = split(DatabaseKind::PostgreSql, b"SELECT 1;\n\\connect other\n");
        assert_eq!(other, Err(DumpError::UnsupportedCommand { line: 2, command: "\\connect other".into() }));
        let include = split(DatabaseKind::PostgreSql, b"\\i more.sql\n");
        assert_eq!(include, Err(DumpError::UnsupportedCommand { line: 1, command: "\\i more.sql".into() }));
        assert_eq!(texts(DatabaseKind::PostgreSql, "SELECT '\n\\i inside a string';\n"), ["SELECT '\n\\i inside a string'"]);
    }

    #[test]
    fn reads_connect_targets() {
        assert_eq!(connect_database("\\connect -reuse-previous=on \"dbname='it\\'s db'\""), Some("it's db".into()));
        assert_eq!(connect_database("\\c \"My DB\""), Some("My DB".into()));
        assert_eq!(connect_database("\\connect shop user"), Some("shop".into()));
        assert_eq!(connect_database("\\connect"), None);
    }

    #[test]
    fn drops_a_byte_order_mark_and_keeps_raw_bytes() {
        let items = split(DatabaseKind::MySql, b"\xEF\xBB\xBFINSERT INTO t VALUES (_binary '\xFF\x00\\'');\n").unwrap();
        assert_eq!(items, [Item::Statement { sql: b"INSERT INTO t VALUES (_binary '\xFF\x00\\'')".to_vec(), line: 1 }]);
    }

    #[test]
    fn handles_crlf_line_endings() {
        assert_eq!(texts(DatabaseKind::MySql, "SELECT 1;\r\nSELECT 2;\r\n"), ["SELECT 1", "SELECT 2"]);
        let items = split(DatabaseKind::PostgreSql, b"COPY t FROM stdin;\r\n1\r\n\\.\r\nSELECT 2;\r\n").unwrap();
        assert_eq!(items[2], Item::CopyEnd);
        assert_eq!(items[3], Item::Statement { sql: b"SELECT 2".to_vec(), line: 4 });
    }
}
