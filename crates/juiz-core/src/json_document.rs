use std::borrow::Cow;
use std::fmt;

/// Indented text may be this much longer than eight times the text without whitespace.
const PRETTY_ALLOWANCE: usize = 1024 * 1024;

/// `text` indented like [`JsonNode::pretty_printed`], or as it is when it is not JSON or when it is nested so deeply
/// that indenting would make it many times longer.
pub fn pretty_text(text: &str) -> Cow<'_, str> {
    match JsonNode::parse(text).ok().and_then(|node| node.indented(node.compact().len())) {
        Some(indented) => Cow::Owned(indented),
        None => Cow::Borrowed(text),
    }
}

/// A parsed JSON value that keeps object keys in their original order and numbers exactly as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonNode {
    Object(Vec<(String, JsonNode)>),
    Array(Vec<JsonNode>),
    String(String),
    Number(String),
    Bool(bool),
    Null,
}

impl JsonNode {
    /// Parses `text` as one JSON value. Whitespace around it is allowed; anything else after it is an error.
    pub fn parse(text: &str) -> Result<JsonNode, JsonParseError> {
        let mut parser = JsonParser { units: text.as_bytes(), position: 0 };
        parser.skip_whitespace();
        let value = parser.value(0)?;
        parser.skip_whitespace();
        if parser.position != parser.units.len() {
            return Err(parser.error("Unexpected text after the JSON value"));
        }
        Ok(value)
    }

    /// Indented with two spaces, one member or element per line. A value nested so deeply that this would make it
    /// many times longer is written like [`JsonNode::compact`] instead; see [`pretty_text`] to keep its own text.
    pub fn pretty_printed(&self) -> String {
        let compact = self.compact();
        self.indented(compact.len()).unwrap_or(compact)
    }

    /// Without any whitespace.
    pub fn compact(&self) -> String {
        let mut output = String::new();
        self.write(&mut output, 0, false, usize::MAX);
        output
    }

    /// The indented text, or `None` when it would be far longer than the `compact_length` bytes of the compact one.
    fn indented(&self, compact_length: usize) -> Option<String> {
        let mut output = String::new();
        let limit = compact_length.saturating_mul(8).saturating_add(PRETTY_ALLOWANCE);
        self.write(&mut output, 0, true, limit).then_some(output)
    }

    /// Children for an outline view: object members are labelled with their key, array elements with their index.
    pub fn children(&self) -> Option<Vec<(String, &JsonNode)>> {
        match self {
            JsonNode::Object(members) => Some(members.iter().map(|(key, value)| (key.clone(), value)).collect()),
            JsonNode::Array(elements) => Some(elements.iter().enumerate().map(|(offset, element)| (format!("[{offset}]"), element)).collect()),
            _ => None,
        }
    }

    /// A one-line description for an outline row.
    pub fn summary(&self) -> String {
        match self {
            JsonNode::Object(members) => format!("{{ {} key{} }}", members.len(), if members.len() == 1 { "" } else { "s" }),
            JsonNode::Array(elements) => format!("[ {} item{} ]", elements.len(), if elements.len() == 1 { "" } else { "s" }),
            JsonNode::String(string) => quoted(string),
            JsonNode::Number(number) => number.clone(),
            JsonNode::Bool(value) => if *value { "true" } else { "false" }.to_string(),
            JsonNode::Null => "null".to_string(),
        }
    }

    /// Appends the value to `output`. Stops and returns false once `output` is longer than `limit`.
    fn write(&self, output: &mut String, indent: usize, pretty: bool, limit: usize) -> bool {
        let newline = if pretty { "\n" } else { "" };
        let padding = if pretty { "  ".repeat(indent + 1) } else { String::new() };
        let closing_padding = if pretty { "  ".repeat(indent) } else { String::new() };
        match self {
            JsonNode::Object(members) => {
                if members.is_empty() {
                    output.push_str("{}");
                    return true;
                }
                output.push('{');
                output.push_str(newline);
                for (offset, (key, value)) in members.iter().enumerate() {
                    output.push_str(&padding);
                    output.push_str(&quoted(key));
                    output.push_str(if pretty { ": " } else { ":" });
                    if !value.write(output, indent + 1, pretty, limit) || output.len() > limit {
                        return false;
                    }
                    if offset < members.len() - 1 {
                        output.push(',');
                    }
                    output.push_str(newline);
                }
                output.push_str(&closing_padding);
                output.push('}');
            }
            JsonNode::Array(elements) => {
                if elements.is_empty() {
                    output.push_str("[]");
                    return true;
                }
                output.push('[');
                output.push_str(newline);
                for (offset, element) in elements.iter().enumerate() {
                    output.push_str(&padding);
                    if !element.write(output, indent + 1, pretty, limit) || output.len() > limit {
                        return false;
                    }
                    if offset < elements.len() - 1 {
                        output.push(',');
                    }
                    output.push_str(newline);
                }
                output.push_str(&closing_padding);
                output.push(']');
            }
            _ => output.push_str(&self.summary()),
        }
        true
    }
}

/// `string` as a JSON string literal, escaping quotes, backslashes and control characters.
pub(crate) fn quoted(string: &str) -> String {
    let mut output = String::with_capacity(string.len() + 2);
    output.push('"');
    for character in string.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0C}' => output.push_str("\\f"),
            control if (control as u32) < 0x20 => output.push_str(&format!("\\u{:04x}", control as u32)),
            other => output.push(other),
        }
    }
    output.push('"');
    output
}

/// Where and why JSON text could not be parsed. `line` and `column` are 1-based; the column counts characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonParseError {
    pub message: String,
    pub line: usize,
    pub column: usize,
}

impl JsonParseError {
    pub fn new(message: impl Into<String>, line: usize, column: usize) -> Self {
        Self { message: message.into(), line, column }
    }
}

impl fmt::Display for JsonParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} (line {}, column {})", self.message, self.line, self.column)
    }
}

impl std::error::Error for JsonParseError {}

struct JsonParser<'a> {
    units: &'a [u8],
    position: usize,
}

impl JsonParser<'_> {
    const MAXIMUM_DEPTH: usize = 512;

    fn skip_whitespace(&mut self) {
        while self.position < self.units.len() && matches!(self.units[self.position], b' ' | b'\t' | b'\n' | b'\r') {
            self.position += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.units.get(self.position).copied()
    }

    fn error(&self, message: &str) -> JsonParseError {
        let end = self.position.min(self.units.len());
        let mut line = 1;
        let mut line_start = 0;
        for (index, unit) in self.units[..end].iter().enumerate() {
            if *unit == b'\n' {
                line += 1;
                line_start = index + 1;
            }
        }
        let column = String::from_utf8_lossy(&self.units[line_start..end]).chars().count() + 1;
        JsonParseError::new(message, line, column)
    }

    fn value(&mut self, depth: usize) -> Result<JsonNode, JsonParseError> {
        if depth >= Self::MAXIMUM_DEPTH {
            return Err(self.error("Nested too deeply"));
        }
        match self.peek() {
            None => Err(self.error("Unexpected end of text")),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(JsonNode::String(self.string()?)),
            Some(b't') => self.literal(b"true", JsonNode::Bool(true)),
            Some(b'f') => self.literal(b"false", JsonNode::Bool(false)),
            Some(b'n') => self.literal(b"null", JsonNode::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.error("Unexpected character")),
        }
    }

    fn literal(&mut self, word: &[u8], node: JsonNode) -> Result<JsonNode, JsonParseError> {
        if !self.units[self.position..].starts_with(word) {
            return Err(self.error("Unexpected character"));
        }
        self.position += word.len();
        Ok(node)
    }

    fn object(&mut self, depth: usize) -> Result<JsonNode, JsonParseError> {
        self.position += 1;
        let mut members = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.position += 1;
            return Ok(JsonNode::Object(members));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err(self.error("Expected a quoted key"));
            }
            let key = self.string()?;
            self.skip_whitespace();
            if self.peek() != Some(b':') {
                return Err(self.error("Expected ':' after the key"));
            }
            self.position += 1;
            self.skip_whitespace();
            let value = self.value(depth + 1)?;
            members.push((key, value));
            self.skip_whitespace();
            match self.peek() {
                None => return Err(self.error("Unexpected end of text")),
                Some(b',') => self.position += 1,
                Some(b'}') => {
                    self.position += 1;
                    return Ok(JsonNode::Object(members));
                }
                Some(_) => return Err(self.error("Expected ',' or '}'")),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<JsonNode, JsonParseError> {
        self.position += 1;
        let mut elements = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.position += 1;
            return Ok(JsonNode::Array(elements));
        }
        loop {
            self.skip_whitespace();
            elements.push(self.value(depth + 1)?);
            self.skip_whitespace();
            match self.peek() {
                None => return Err(self.error("Unexpected end of text")),
                Some(b',') => self.position += 1,
                Some(b']') => {
                    self.position += 1;
                    return Ok(JsonNode::Array(elements));
                }
                Some(_) => return Err(self.error("Expected ',' or ']'")),
            }
        }
    }

    fn string(&mut self) -> Result<String, JsonParseError> {
        self.position += 1;
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(unit) = self.peek() {
            match unit {
                b'"' => {
                    self.position += 1;
                    return Ok(String::from_utf8_lossy(&bytes).into_owned());
                }
                b'\\' => {
                    self.position += 1;
                    let Some(escaped) = self.peek() else {
                        return Err(self.error("Unexpected end of text"));
                    };
                    self.position += 1;
                    match escaped {
                        b'"' => bytes.push(b'"'),
                        b'\\' => bytes.push(b'\\'),
                        b'/' => bytes.push(b'/'),
                        b'b' => bytes.push(0x08),
                        b'f' => bytes.push(0x0C),
                        b'n' => bytes.push(b'\n'),
                        b'r' => bytes.push(b'\r'),
                        b't' => bytes.push(b'\t'),
                        b'u' => {
                            let mut scalar_value = self.hex_quad()?;
                            if (0xD800..=0xDBFF).contains(&scalar_value) {
                                if self.units.get(self.position) != Some(&b'\\') || self.units.get(self.position + 1) != Some(&b'u') {
                                    return Err(self.error("Unpaired surrogate in \\u escape"));
                                }
                                self.position += 2;
                                let low = self.hex_quad()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(self.error("Unpaired surrogate in \\u escape"));
                                }
                                scalar_value = 0x10000 + ((scalar_value - 0xD800) << 10) + (low - 0xDC00);
                            }
                            let Some(scalar) = char::from_u32(scalar_value) else {
                                return Err(self.error("Invalid \\u escape"));
                            };
                            let mut buffer = [0u8; 4];
                            bytes.extend_from_slice(scalar.encode_utf8(&mut buffer).as_bytes());
                        }
                        _ => return Err(self.error("Invalid escape")),
                    }
                }
                0x00..=0x1F => return Err(self.error("Control character in a string")),
                _ => {
                    bytes.push(unit);
                    self.position += 1;
                }
            }
        }
        Err(self.error("Unterminated string"))
    }

    fn hex_quad(&mut self) -> Result<u32, JsonParseError> {
        let value = self.units.get(self.position..self.position + 4).and_then(parse_hex_quad);
        let Some(value) = value else {
            return Err(self.error("Invalid \\u escape"));
        };
        self.position += 4;
        Ok(value)
    }

    fn digits(&mut self) -> usize {
        let begin = self.position;
        while self.peek().is_some_and(|unit| unit.is_ascii_digit()) {
            self.position += 1;
        }
        self.position - begin
    }

    fn number(&mut self) -> Result<JsonNode, JsonParseError> {
        let start = self.position;
        if self.peek() == Some(b'-') {
            self.position += 1;
        }
        match self.peek() {
            None => return Err(self.error("Invalid number")),
            Some(b'0') => self.position += 1,
            Some(_) => {
                if self.digits() == 0 {
                    return Err(self.error("Invalid number"));
                }
            }
        }
        if self.peek() == Some(b'.') {
            self.position += 1;
            if self.digits() == 0 {
                return Err(self.error("Invalid number"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.position += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.position += 1;
            }
            if self.digits() == 0 {
                return Err(self.error("Invalid number"));
            }
        }
        Ok(JsonNode::Number(String::from_utf8_lossy(&self.units[start..self.position]).into_owned()))
    }
}

/// Reads four bytes as a hexadecimal number the way Swift's `UInt32(_:radix:)` does, which also accepts a leading
/// `+`, or a leading `-` when the value is zero.
fn parse_hex_quad(quad: &[u8]) -> Option<u32> {
    let (negative, digits) = match quad.split_first() {
        Some((b'+', rest)) => (false, rest),
        Some((b'-', rest)) => (true, rest),
        _ => (false, quad),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let value = digits.iter().try_fold(0u32, |value, digit| Some(value * 16 + char::from(*digit).to_digit(16)?))?;
    if negative && value != 0 { None } else { Some(value) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_key_order_and_numbers_as_written() {
        let node = JsonNode::parse(r#"{"z": 1, "a": [true, null, 12345678901234567890.50], "s": "é\n"}"#).unwrap();

        assert_eq!(node.compact(), r#"{"z":1,"a":[true,null,12345678901234567890.50],"s":"é\n"}"#);
        assert_eq!(
            node.pretty_printed(),
            "{\n  \"z\": 1,\n  \"a\": [\n    true,\n    null,\n    12345678901234567890.50\n  ],\n  \"s\": \"é\\n\"\n}"
        );
    }

    #[test]
    fn decodes_surrogate_pairs_and_empty_containers() {
        let node = JsonNode::parse(r#"[{}, [], "😀"]"#).unwrap();

        assert_eq!(node, JsonNode::Array(vec![JsonNode::Object(vec![]), JsonNode::Array(vec![]), JsonNode::String("😀".into())]));
        assert_eq!(node.pretty_printed(), "[\n  {},\n  [],\n  \"😀\"\n]");
    }

    #[test]
    fn reports_where_parsing_failed() {
        assert_eq!(JsonNode::parse("{\"a\": 1,\n \"b\": 2 \"c\": 3}"), Err(JsonParseError::new("Expected ',' or '}'", 2, 9)));
        assert!(JsonNode::parse("{\"a\": 01}").is_err());
        assert!(JsonNode::parse("[1,]").is_err());
        assert!(JsonNode::parse("\"a\" x").is_err());
    }

    #[test]
    fn leaves_text_that_indenting_would_blow_up_as_it_is() {
        let deep = format!("{}{}{}", "[ ".repeat(510), vec!["1"; 20_000].join(","), "]".repeat(510));
        let node = JsonNode::parse(&deep).unwrap();

        assert_eq!(node.pretty_printed(), node.compact());
        assert!(matches!(pretty_text(&deep), Cow::Borrowed(text) if text == deep));
        assert_eq!(pretty_text("[1]"), "[\n  1\n]");
        assert_eq!(pretty_text("[1"), "[1");
        let wide = format!("[{}]", vec!["{\"a\":[1]}"; 100_000].join(","));
        assert!(matches!(pretty_text(&wide), Cow::Owned(text) if text.starts_with("[\n  {\n    \"a\": [\n      1\n")));
    }

    #[test]
    fn labels_children_for_the_tree() {
        let node = JsonNode::parse(r#"{"list": [1, "x"]}"#).unwrap();

        let children = node.children().unwrap();
        assert_eq!(children.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>(), ["list"]);
        assert_eq!(children[0].1.summary(), "[ 2 items ]");
        let grandchildren = children[0].1.children().unwrap();
        assert_eq!(grandchildren.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>(), ["[0]", "[1]"]);
    }
}
