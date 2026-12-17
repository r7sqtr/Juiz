//! Spelling names and values in the dump file.

use juiz_core::CellValue;

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// `name` in backquotes, as MySQL writes identifiers.
pub(super) fn mysql_identifier(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// A MySQL string literal for sessions with backslash escapes on, which the dump header sets.
pub(super) fn mysql_string(value: &str) -> String {
    let mut out = Vec::with_capacity(value.len() + 2);
    push_mysql_string(&mut out, value.as_bytes());
    String::from_utf8(out).unwrap_or_default()
}

/// A PostgreSQL string literal for sessions with `standard_conforming_strings` on, which the dump header sets.
pub(super) fn postgres_string(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// How a MySQL column's values are spelled in an INSERT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ValueStyle {
    /// Numbers are written as they are.
    Number,
    /// BIT values are written as `b'0101'`.
    Bits,
    /// Everything else is a quoted string, or `X'..'` when it arrives as raw bytes.
    Quoted,
}

impl ValueStyle {
    /// The style for a column with the type name the connection reports, such as `INT UNSIGNED` or `BIT`.
    pub(super) fn for_type(type_name: &str) -> Self {
        match type_name.split(' ').next().unwrap_or_default() {
            "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "BIGINT" | "FLOAT" | "DOUBLE" | "DECIMAL" | "YEAR" => ValueStyle::Number,
            "BIT" => ValueStyle::Bits,
            _ => ValueStyle::Quoted,
        }
    }
}

/// Appends one value as MySQL reads it back: `NULL`, a number, `b'..'`, `X'..'` or an escaped string.
pub(super) fn push_mysql_value(out: &mut Vec<u8>, value: &CellValue, style: ValueStyle) {
    match value {
        CellValue::Null => out.extend_from_slice(b"NULL"),
        CellValue::Text(text) if style == ValueStyle::Number && is_plain_number(text) => out.extend_from_slice(text.as_bytes()),
        CellValue::Text(text) => push_mysql_string(out, text.as_bytes()),
        CellValue::Binary(bytes) if style == ValueStyle::Bits => {
            out.extend_from_slice(b"b'");
            for byte in bytes {
                for bit in (0..8).rev() {
                    out.push(if byte >> bit & 1 == 1 { b'1' } else { b'0' });
                }
            }
            out.push(b'\'');
        }
        CellValue::Binary(bytes) if bytes.is_empty() => out.extend_from_slice(b"''"),
        CellValue::Binary(bytes) => {
            out.reserve(bytes.len() * 2 + 3);
            out.extend_from_slice(b"X'");
            for byte in bytes {
                out.push(HEX[usize::from(byte >> 4)]);
                out.push(HEX[usize::from(byte & 0x0F)]);
            }
            out.push(b'\'');
        }
    }
}

/// Appends `value` in single quotes, escaping what mysqldump escapes: NUL, quotes, backslash, CR, LF and Ctrl-Z.
pub(super) fn push_mysql_string(out: &mut Vec<u8>, value: &[u8]) {
    out.reserve(value.len() + 2);
    out.push(b'\'');
    let mut rest = value;
    while let Some(position) = rest.iter().position(|byte| matches!(byte, 0 | b'\'' | b'"' | b'\\' | b'\n' | b'\r' | 0x1A)) {
        out.extend_from_slice(&rest[..position]);
        out.extend_from_slice(match rest[position] {
            0 => b"\\0",
            b'\'' => b"\\'",
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            _ => b"\\Z",
        });
        rest = &rest[position + 1..];
    }
    out.extend_from_slice(rest);
    out.push(b'\'');
}

/// Whether `text` can be written without quotes: digits with an optional sign, point and exponent.
fn is_plain_number(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().any(|byte| byte.is_ascii_digit())
        && text.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E'))
}

/// `statement` without its `DEFINER=user@host` clause, so the restoring user becomes the definer instead of
/// needing the privilege to name another one.
pub(super) fn without_definer(statement: &str) -> String {
    let upper = statement.to_ascii_uppercase();
    let Some(start) = upper.find("DEFINER=").filter(|&start| start == 0 || statement.as_bytes()[start - 1].is_ascii_whitespace()) else {
        return statement.to_string();
    };
    let bytes = statement.as_bytes();
    let mut end = skip_account_part(bytes, start + "DEFINER=".len());
    if bytes.get(end) == Some(&b'@') {
        end = skip_account_part(bytes, end + 1);
    }
    while bytes.get(end).is_some_and(|byte| *byte == b' ') {
        end += 1;
    }
    format!("{}{}", &statement[..start], &statement[end..])
}

fn skip_account_part(bytes: &[u8], start: usize) -> usize {
    match bytes.get(start) {
        Some(&quote @ (b'`' | b'\'' | b'"')) => {
            let mut position = start + 1;
            while position < bytes.len() {
                if bytes[position] == quote {
                    if bytes.get(position + 1) == Some(&quote) {
                        position += 2;
                        continue;
                    }
                    return position + 1;
                }
                position += 1;
            }
            position
        }
        _ => {
            let mut position = start;
            while position < bytes.len() && !bytes[position].is_ascii_whitespace() && bytes[position] != b'@' {
                position += 1;
            }
            position
        }
    }
}

/// A `DELIMITER` for a routine, trigger or event body that does not contain it.
pub(super) fn body_delimiter(body: &str) -> String {
    let usual = [";;", "$$", "//", ";;;;", "$$$$"].into_iter().find(|candidate| !body.contains(candidate));
    let mut delimiter = usual.unwrap_or("$$$$$$$$").to_string();
    while body.contains(&delimiter) {
        delimiter.push('$');
    }
    delimiter
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(value: CellValue, style: ValueStyle) -> String {
        let mut out = Vec::new();
        push_mysql_value(&mut out, &value, style);
        String::from_utf8(out).unwrap()
    }

    fn text(value: &str) -> CellValue {
        CellValue::Text(value.to_string())
    }

    #[test]
    fn escapes_strings_like_mysqldump() {
        assert_eq!(value(text("it's"), ValueStyle::Quoted), r"'it\'s'");
        assert_eq!(value(text("a\\b\"c"), ValueStyle::Quoted), r#"'a\\b\"c'"#);
        assert_eq!(value(text("line\nnext\r\0end\u{1A}"), ValueStyle::Quoted), r"'line\nnext\r\0end\Z'");
        assert_eq!(value(text("tab\there 日本🦌"), ValueStyle::Quoted), "'tab\there 日本🦌'");
        assert_eq!(value(text(""), ValueStyle::Quoted), "''");
        assert_eq!(value(text(r#"{"a": "b\"c"}"#), ValueStyle::Quoted), r#"'{\"a\": \"b\\\"c\"}'"#);
        assert_eq!(mysql_string("x'y"), r"'x\'y'");
    }

    #[test]
    fn writes_nulls_numbers_bits_and_bytes() {
        assert_eq!(value(CellValue::Null, ValueStyle::Number), "NULL");
        assert_eq!(value(text("-12.50"), ValueStyle::Number), "-12.50");
        assert_eq!(value(text("18446744073709551615"), ValueStyle::Number), "18446744073709551615");
        assert_eq!(value(text("1.5e-7"), ValueStyle::Number), "1.5e-7");
        assert_eq!(value(text("1); DROP"), ValueStyle::Number), "'1); DROP'");
        assert_eq!(value(text("2024-01-02"), ValueStyle::Quoted), "'2024-01-02'");
        assert_eq!(value(CellValue::Binary(vec![0x05, 0x80]), ValueStyle::Bits), "b'0000010110000000'");
        assert_eq!(value(CellValue::Binary(vec![0x00, 0xFF, 0x27, 0x5C]), ValueStyle::Quoted), "X'00FF275C'");
        assert_eq!(value(CellValue::Binary(Vec::new()), ValueStyle::Quoted), "''");
    }

    #[test]
    fn picks_styles_from_type_names() {
        assert_eq!(ValueStyle::for_type("INT UNSIGNED"), ValueStyle::Number);
        assert_eq!(ValueStyle::for_type("DECIMAL"), ValueStyle::Number);
        assert_eq!(ValueStyle::for_type("BIT"), ValueStyle::Bits);
        assert_eq!(ValueStyle::for_type("JSON"), ValueStyle::Quoted);
        assert_eq!(ValueStyle::for_type("DATETIME"), ValueStyle::Quoted);
    }

    #[test]
    fn quotes_names_and_postgres_strings() {
        assert_eq!(mysql_identifier("odd`name"), "`odd``name`");
        assert_eq!(postgres_string("it's \\ fine"), "'it''s \\ fine'");
    }

    #[test]
    fn removes_definer_clauses() {
        assert_eq!(without_definer("CREATE DEFINER=`root`@`%` PROCEDURE `p`() SELECT 1"), "CREATE PROCEDURE `p`() SELECT 1");
        assert_eq!(
            without_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`a``b`@`local host` SQL SECURITY DEFINER VIEW `v` AS select 1"),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1"
        );
        assert_eq!(without_definer("CREATE DEFINER=`role_only` TRIGGER t"), "CREATE TRIGGER t");
        assert_eq!(without_definer("CREATE DEFINER=root@localhost EVENT e"), "CREATE EVENT e");
        assert_eq!(without_definer("CREATE TABLE t (definer_x INT)"), "CREATE TABLE t (definer_x INT)");
    }

    #[test]
    fn picks_a_delimiter_missing_from_the_body() {
        assert_eq!(body_delimiter("BEGIN SELECT 1; END"), ";;");
        assert_eq!(body_delimiter("BEGIN SELECT ';;'; END"), "$$");
        assert_eq!(body_delimiter(";;;; // $$$$"), "$$$$$$$$");
        assert_eq!(body_delimiter(&format!(";;;; // {}", "$".repeat(12))), "$".repeat(13));
    }
}
