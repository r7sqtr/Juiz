use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;
use std::ops::Add;

use crate::CellValue;

const SIGNIFICAND_LIMIT: u128 = 10u128.pow(38);
const SCALE_LIMIT: u128 = 10u128.pow(37);

/// An exact decimal number with up to 38 significant digits, like Foundation's `Decimal`.
/// Equal values always compare equal, whatever trailing zeros they were written with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Decimal {
    negative: bool,
    significand: u128,
    exponent: i32,
}

impl Decimal {
    pub const ZERO: Decimal = Decimal { negative: false, significand: 0, exponent: 0 };

    fn normalized(negative: bool, mut significand: u128, mut exponent: i32) -> Decimal {
        if significand == 0 {
            return Self::ZERO;
        }
        while significand.is_multiple_of(10) {
            significand /= 10;
            exponent += 1;
        }
        Decimal { negative, significand, exponent }
    }

    /// Parses plain decimal text such as `-12.5`, `.5` or `1e-3`. Digits beyond the 38th significant one are
    /// dropped. Returns `None` for anything else, including surrounding whitespace.
    pub fn parse(text: &str) -> Option<Decimal> {
        let bytes = text.as_bytes();
        let digit_at = |index: usize| bytes.get(index).copied().filter(u8::is_ascii_digit).map(|digit| digit - b'0');
        let mut index = 0;
        let negative = match bytes.first() {
            Some(b'-') => {
                index = 1;
                true
            }
            Some(b'+') => {
                index = 1;
                false
            }
            _ => false,
        };
        let mut significand: u128 = 0;
        let mut exponent: i64 = 0;
        let mut saw_digit = false;
        while let Some(digit) = digit_at(index) {
            if significand < SCALE_LIMIT {
                significand = significand * 10 + u128::from(digit);
            } else {
                exponent += 1;
            }
            saw_digit = true;
            index += 1;
        }
        if bytes.get(index) == Some(&b'.') {
            index += 1;
            while let Some(digit) = digit_at(index) {
                if significand < SCALE_LIMIT {
                    significand = significand * 10 + u128::from(digit);
                    exponent -= 1;
                }
                saw_digit = true;
                index += 1;
            }
        }
        if !saw_digit {
            return None;
        }
        if matches!(bytes.get(index), Some(b'e' | b'E')) {
            index += 1;
            let exponent_negative = match bytes.get(index) {
                Some(b'-') => {
                    index += 1;
                    true
                }
                Some(b'+') => {
                    index += 1;
                    false
                }
                _ => false,
            };
            let mut value: i64 = 0;
            let mut exponent_digits = 0;
            while let Some(digit) = digit_at(index) {
                value = (value * 10 + i64::from(digit)).min(1_000_000);
                exponent_digits += 1;
                index += 1;
            }
            if exponent_digits == 0 {
                return None;
            }
            exponent += if exponent_negative { -value } else { value };
        }
        if index != bytes.len() {
            return None;
        }
        let decimal = Self::normalized(negative, significand, i32::try_from(exponent).ok()?);
        (decimal.significand == 0 || (-128..=127).contains(&decimal.exponent)).then_some(decimal)
    }

    fn divided_by(self, divisor: u64) -> Decimal {
        let divisor = u128::from(divisor.max(1));
        let mut quotient = self.significand / divisor;
        let mut remainder = self.significand % divisor;
        let mut exponent = self.exponent;
        while remainder != 0 && quotient < SCALE_LIMIT {
            remainder *= 10;
            quotient = quotient * 10 + remainder / divisor;
            remainder %= divisor;
            exponent -= 1;
        }
        if remainder != 0 && remainder * 2 >= divisor {
            quotient += 1;
        }
        Self::normalized(self.negative, quotient, exponent)
    }

    fn digit_count(&self) -> u32 {
        self.significand.checked_ilog10().map_or(0, |log| log + 1)
    }

    fn signum(&self) -> i8 {
        match (self.significand, self.negative) {
            (0, _) => 0,
            (_, true) => -1,
            (_, false) => 1,
        }
    }

    fn compare_magnitude(&self, other: &Decimal) -> Ordering {
        let (digits, other_digits) = (self.digit_count(), other.digit_count());
        let leading = i64::from(digits) + i64::from(self.exponent);
        let other_leading = i64::from(other_digits) + i64::from(other.exponent);
        leading.cmp(&other_leading).then_with(|| {
            if digits < other_digits {
                (self.significand * 10u128.pow(other_digits - digits)).cmp(&other.significand)
            } else {
                self.significand.cmp(&(other.significand * 10u128.pow(digits - other_digits)))
            }
        })
    }
}

fn divide_by_power_of_ten_rounding(value: u128, digits: u32) -> u128 {
    if digits == 0 {
        return value;
    }
    if digits > 38 {
        return 0;
    }
    let divisor = 10u128.pow(digits);
    let quotient = value / divisor;
    if (value % divisor) * 2 >= divisor { quotient + 1 } else { quotient }
}

impl Add for Decimal {
    type Output = Decimal;

    fn add(self, other: Decimal) -> Decimal {
        if self.significand == 0 {
            return other;
        }
        if other.significand == 0 {
            return self;
        }
        let (mut high, mut low) = if self.exponent >= other.exponent { (self, other) } else { (other, self) };
        while high.exponent > low.exponent && high.significand < SCALE_LIMIT {
            high.significand *= 10;
            high.exponent -= 1;
        }
        if high.exponent > low.exponent {
            let shift = u32::try_from(i64::from(high.exponent) - i64::from(low.exponent)).unwrap_or(u32::MAX);
            low.significand = divide_by_power_of_ten_rounding(low.significand, shift);
            low.exponent = high.exponent;
        }
        let (negative, mut significand) = if high.negative == low.negative {
            (high.negative, high.significand + low.significand)
        } else if high.significand >= low.significand {
            (high.negative, high.significand - low.significand)
        } else {
            (low.negative, low.significand - high.significand)
        };
        let mut exponent = high.exponent;
        if significand >= SIGNIFICAND_LIMIT {
            significand = divide_by_power_of_ten_rounding(significand, 1);
            exponent += 1;
        }
        Self::normalized(negative, significand, exponent)
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.signum().cmp(&other.signum()).then_with(|| {
            let magnitude = self.compare_magnitude(other);
            if self.negative { magnitude.reverse() } else { magnitude }
        })
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl From<i64> for Decimal {
    fn from(value: i64) -> Self {
        Self::normalized(value < 0, u128::from(value.unsigned_abs()), 0)
    }
}

impl fmt::Display for Decimal {
    /// Plain notation without an exponent, such as `-2.7` or `0.0015`.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.significand.to_string();
        let mut text = String::new();
        if self.negative {
            text.push('-');
        }
        if self.exponent >= 0 {
            text.push_str(&digits);
            text.push_str(&"0".repeat(self.exponent.unsigned_abs() as usize));
        } else {
            let fraction = self.exponent.unsigned_abs() as usize;
            if digits.len() > fraction {
                let (whole, part) = digits.split_at(digits.len() - fraction);
                text.push_str(whole);
                text.push('.');
                text.push_str(part);
            } else {
                text.push_str("0.");
                text.push_str(&"0".repeat(fraction - digits.len()));
                text.push_str(&digits);
            }
        }
        formatter.pad(&text)
    }
}

/// Totals over the selected cells, shown under the grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionStatistics {
    pub cell_count: usize,
    pub null_count: usize,
    pub numeric_count: usize,
    pub sum: Option<Decimal>,
    pub average: Option<Decimal>,
    pub minimum: Option<Decimal>,
    pub maximum: Option<Decimal>,
}

impl SelectionStatistics {
    /// Numbers are summed exactly; text that is not a plain decimal number is counted but not summed.
    pub fn new<'a>(values: impl IntoIterator<Item = &'a CellValue>) -> Self {
        let mut statistics =
            SelectionStatistics { cell_count: 0, null_count: 0, numeric_count: 0, sum: None, average: None, minimum: None, maximum: None };
        let mut total = Decimal::ZERO;
        let mut minimum: Option<Decimal> = None;
        let mut maximum: Option<Decimal> = None;
        for value in values {
            statistics.cell_count += 1;
            match value {
                CellValue::Null => statistics.null_count += 1,
                CellValue::Text(text) => {
                    let Some(number) = Decimal::parse(trim_horizontal_whitespace(text)) else {
                        continue;
                    };
                    statistics.numeric_count += 1;
                    total = total + number;
                    minimum = Some(minimum.map_or(number, |current| current.min(number)));
                    maximum = Some(maximum.map_or(number, |current| current.max(number)));
                }
                CellValue::Binary(_) => {}
            }
        }
        if statistics.numeric_count > 0 {
            statistics.sum = Some(total);
            statistics.average = Some(total.divided_by(statistics.numeric_count as u64));
            statistics.minimum = minimum;
            statistics.maximum = maximum;
        }
        statistics
    }
}

/// A cell of a result, by row and column index in the result's own order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CellPosition {
    pub row: usize,
    pub column: usize,
}

impl CellPosition {
    pub fn new(row: usize, column: usize) -> Self {
        Self { row, column }
    }
}

/// How many matches [`search_matches`] collects at most in the grid's search bar.
pub const SEARCH_LIMIT: usize = 100_000;

/// Cells whose shown text contains `text`, ignoring case and width, in reading order (row by row),
/// stopping after `limit` matches.
pub fn search_matches(rows: &[Vec<CellValue>], text: &str, limit: usize) -> Vec<CellPosition> {
    let needle = fold_case_and_width(text.trim());
    if needle.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        for (column_index, value) in row.iter().enumerate() {
            if fold_case_and_width(&value.display_string()).contains(&needle) {
                found.push(CellPosition::new(row_index, column_index));
                if found.len() >= limit {
                    return found;
                }
            }
        }
    }
    found
}

const HALFWIDTH_KATAKANA: &str =
    "。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン\u{3099}\u{309A}";

fn fold_width(character: char) -> char {
    match character {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(character as u32 - 0xFEE0).unwrap_or(character),
        '\u{3000}' => ' ',
        '\u{FF61}'..='\u{FF9F}' => HALFWIDTH_KATAKANA.chars().nth(character as usize - 0xFF61).unwrap_or(character),
        '\u{FFE0}' => '\u{A2}',
        '\u{FFE1}' => '\u{A3}',
        '\u{FFE2}' => '\u{AC}',
        '\u{FFE3}' => '\u{AF}',
        '\u{FFE4}' => '\u{A6}',
        '\u{FFE5}' => '\u{A5}',
        '\u{FFE6}' => '\u{20A9}',
        other => other,
    }
}

fn compose_sound_mark(base: char, mark: char) -> Option<char> {
    let code = base as u32;
    let voiced = matches!(mark, '\u{3099}' | '\u{FF9E}');
    let semi_voiced = matches!(mark, '\u{309A}' | '\u{FF9F}');
    let composed = match code {
        0x304B..=0x3062 | 0x30AB..=0x30C2 if voiced && code % 2 == 1 => code + 1,
        0x3064 | 0x3066 | 0x3068 | 0x30C4 | 0x30C6 | 0x30C8 if voiced => code + 1,
        0x306F | 0x3072 | 0x3075 | 0x3078 | 0x307B | 0x30CF | 0x30D2 | 0x30D5 | 0x30D8 | 0x30DB if voiced => code + 1,
        0x306F | 0x3072 | 0x3075 | 0x3078 | 0x307B | 0x30CF | 0x30D2 | 0x30D5 | 0x30D8 | 0x30DB if semi_voiced => code + 2,
        0x3046 if voiced => 0x3094,
        0x30A6 if voiced => 0x30F4,
        0x309D | 0x30FD if voiced => code + 1,
        0x30EF..=0x30F2 if voiced => code + 8,
        _ => return None,
    };
    char::from_u32(composed)
}

fn fold_case_and_width(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        let mut folded = fold_width(character);
        if let Some(composed) = characters.peek().and_then(|mark| compose_sound_mark(folded, *mark)) {
            folded = composed;
            characters.next();
        }
        output.extend(folded.to_lowercase());
    }
    output
}

/// Whether `character` breaks a line, as Swift's `Character.isNewline` defines it.
pub(crate) fn is_newline(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// `text` without leading and trailing spaces and tabs, keeping line breaks (Foundation's `.whitespaces`).
pub(crate) fn trim_horizontal_whitespace(text: &str) -> &str {
    text.trim_matches(|character: char| character.is_whitespace() && !is_newline(character))
}

/// Quotes a field when it holds the delimiter, a quote, or a line break, doubling inner quotes (RFC 4180).
pub fn delimited_field(text: &str, delimiter: char) -> String {
    if !text.chars().any(|character| character == delimiter || character == '"' || is_newline(character)) {
        return text.to_string();
    }
    format!("\"{}\"", text.replace('"', "\"\""))
}

/// `text` with a `'` in front when a spreadsheet would run it as a formula: text that is not a number and starts with
/// `=`, `+`, `-`, `@`, a tab or a carriage return.
pub fn formula_safe(text: &str) -> Cow<'_, str> {
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) && Decimal::parse(text).is_none() {
        Cow::Owned(format!("'{text}"))
    } else {
        Cow::Borrowed(text)
    }
}

/// One line of delimiter-separated text, without a line break at the end.
pub fn delimited_line(fields: &[impl AsRef<str>], delimiter: char) -> String {
    let quoted: Vec<String> = fields.iter().map(|field| delimited_field(field.as_ref(), delimiter)).collect();
    quoted.join(delimiter.encode_utf8(&mut [0; 4]))
}

/// Parses RFC 4180 text: quoted fields may hold delimiters, doubled quotes and line breaks.
/// Accepts LF and CRLF line ends and ignores a trailing line break and a UTF-8 byte order mark.
pub fn parse_delimited(text: &str, delimiter: char) -> Result<Vec<Vec<String>>, DelimitedTextError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut is_quoted = false;
    let mut field_started = false;
    let mut line = 1;
    let mut quote_line = 1;
    let mut characters = text.chars().peekable();

    while let Some(character) = characters.next() {
        if is_quoted {
            if character == '"' {
                if characters.next_if_eq(&'"').is_some() {
                    field.push('"');
                } else {
                    is_quoted = false;
                }
            } else {
                if is_newline(character) {
                    line += 1;
                }
                field.push(character);
                if character == '\r' && characters.next_if_eq(&'\n').is_some() {
                    field.push('\n');
                }
            }
            continue;
        }
        match character {
            '"' if !field_started => {
                is_quoted = true;
                field_started = true;
                quote_line = line;
            }
            separator if separator == delimiter => {
                row.push(std::mem::take(&mut field));
                field_started = false;
            }
            '\r' | '\n' => {
                if character == '\r' {
                    characters.next_if_eq(&'\n');
                }
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                field_started = false;
                line += 1;
            }
            '"' => return Err(DelimitedTextError::new("A quote appears inside an unquoted field", line)),
            other => {
                field.push(other);
                field_started = true;
            }
        }
    }
    if is_quoted {
        return Err(DelimitedTextError::new("A quoted field is not closed", quote_line));
    }
    if field_started || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

/// Why delimiter-separated text could not be read, with the 1-based line it happened on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelimitedTextError {
    pub message: String,
    pub line: usize,
}

impl DelimitedTextError {
    pub fn new(message: impl Into<String>, line: usize) -> Self {
        Self { message: message.into(), line }
    }
}

impl fmt::Display for DelimitedTextError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} (line {})", self.message, self.line)
    }
}

impl std::error::Error for DelimitedTextError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> CellValue {
        CellValue::Text(value.into())
    }

    fn decimal(value: &str) -> Option<Decimal> {
        Decimal::parse(value)
    }

    #[test]
    fn sums_numbers_exactly_and_counts_the_rest() {
        let statistics = SelectionStatistics::new(&[text("0.1"), text("0.2"), text("-3"), CellValue::Null, text("abc"), text("2024-01-01")]);

        assert_eq!(statistics.cell_count, 6);
        assert_eq!(statistics.null_count, 1);
        assert_eq!(statistics.numeric_count, 3);
        assert_eq!(statistics.sum, decimal("-2.7"));
        assert_eq!(statistics.average, decimal("-0.9"));
        assert_eq!(statistics.minimum, Some(Decimal::from(-3)));
        assert_eq!(statistics.maximum, decimal("0.2"));
    }

    #[test]
    fn leaves_totals_empty_without_numbers() {
        let statistics = SelectionStatistics::new(&[text("a"), CellValue::Null]);

        assert_eq!(statistics.numeric_count, 0);
        assert_eq!(statistics.sum, None);
        assert_eq!(statistics.average, None);
    }

    #[test]
    fn parses_and_prints_decimals_exactly() {
        assert_eq!(decimal("1.50"), decimal("1.5"));
        assert_eq!(decimal("1e-3").map(|value| value.to_string()), Some("0.001".to_string()));
        assert_eq!(decimal("-12E2").map(|value| value.to_string()), Some("-1200".to_string()));
        assert_eq!(decimal(".5").map(|value| value.to_string()), Some("0.5".to_string()));
        assert_eq!(decimal("-0"), Some(Decimal::ZERO));
        assert_eq!(decimal("1e"), None);
        assert_eq!(decimal("."), None);
        assert_eq!(decimal(" 1"), None);
        assert_eq!(Decimal::from(1).divided_by(3).to_string(), format!("0.{}", "3".repeat(38)));
        assert!(Decimal::from(-3) < Decimal::from(-2));
        assert!(decimal("0.25") > decimal("0.2"));
    }

    #[test]
    fn finds_cells_in_reading_order_ignoring_case() {
        let rows = vec![vec![text("Alice"), text("tokyo")], vec![CellValue::Null, text("ALICE in Tokyo")]];

        assert_eq!(search_matches(&rows, "tokyo", SEARCH_LIMIT), [CellPosition::new(0, 1), CellPosition::new(1, 1)]);
        assert_eq!(search_matches(&rows, "null", SEARCH_LIMIT), [CellPosition::new(1, 0)]);
        assert!(search_matches(&rows, "  ", SEARCH_LIMIT).is_empty());
    }

    #[test]
    fn finds_cells_ignoring_width() {
        let rows = vec![vec![text("ＡＢＣ"), text("ガイド"), text("ｶﾞｲﾄﾞ"), text("カイト")]];

        assert_eq!(search_matches(&rows, "abc", SEARCH_LIMIT), [CellPosition::new(0, 0)]);
        assert_eq!(search_matches(&rows, "ｶﾞｲﾄﾞ", SEARCH_LIMIT), [CellPosition::new(0, 1), CellPosition::new(0, 2)]);
        assert_eq!(HALFWIDTH_KATAKANA.chars().count(), 0xFF9F - 0xFF61 + 1);
    }

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(delimited_line(&["a", "b,c", "say \"hi\"", "two\nlines"], ','), "a,\"b,c\",\"say \"\"hi\"\"\",\"two\nlines\"");
        assert_eq!(delimited_line(&["a,b", "c"], '\t'), "a,b\tc");
    }

    #[test]
    fn puts_an_apostrophe_before_formulas_but_not_numbers() {
        for formula in ["=1+1", "+cmd", "-2+3", "@SUM(A1)", "\t=1", "\r=1", "-", "+81-3-1234"] {
            assert_eq!(formula_safe(formula), format!("'{formula}"));
        }
        for plain in ["", "-12.5", "+3", "-1e5", "a=1", " =1", "2024-01-01", "日本"] {
            assert_eq!(formula_safe(plain), plain);
        }
    }

    #[test]
    fn parses_quoted_fields_and_line_ends() {
        let text = "\u{FEFF}id,name,note\r\n1,\"Smith, J\",\"line1\nline2\"\r\n2,,\"\"\"quoted\"\"\"\n";

        assert_eq!(
            parse_delimited(text, ','),
            Ok(vec![
                vec!["id".to_string(), "name".to_string(), "note".to_string()],
                vec!["1".to_string(), "Smith, J".to_string(), "line1\nline2".to_string()],
                vec!["2".to_string(), String::new(), "\"quoted\"".to_string()],
            ])
        );
    }

    #[test]
    fn round_trips_what_it_writes() {
        let rows: Vec<Vec<String>> = vec![
            vec!["a".into(), "b,\"c\"".into(), String::new()],
            vec!["x\ny".into(), String::new(), "z".into()],
        ];
        let text: Vec<String> = rows.iter().map(|row| delimited_line(row, ',')).collect();

        assert_eq!(parse_delimited(&text.join("\n"), ','), Ok(rows));
    }

    #[test]
    fn rejects_unclosed_quotes() {
        assert_eq!(parse_delimited("a,b\n\"c,d\n", ','), Err(DelimitedTextError::new("A quoted field is not closed", 2)));
    }
}
