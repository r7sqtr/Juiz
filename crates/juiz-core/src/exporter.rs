use std::borrow::Cow;

use crate::json_document::{JsonNode, quoted};
use crate::result_tools::{delimited_line, formula_safe, trim_horizontal_whitespace};
use crate::{CellValue, ResultColumn, SqlDialect, TableReference};

/// The file formats a result can be exported to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExportFormat {
    Csv,
    Tsv,
    Json,
    SqlInsert,
    Markdown,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 5] = [ExportFormat::Csv, ExportFormat::Tsv, ExportFormat::Json, ExportFormat::SqlInsert, ExportFormat::Markdown];

    /// The name used to identify the format in menus and settings.
    pub fn raw_value(self) -> &'static str {
        match self {
            ExportFormat::Csv => "csv",
            ExportFormat::Tsv => "tsv",
            ExportFormat::Json => "json",
            ExportFormat::SqlInsert => "sqlInsert",
            ExportFormat::Markdown => "markdown",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ExportFormat::Csv => "CSV",
            ExportFormat::Tsv => "TSV (tab-separated)",
            ExportFormat::Json => "JSON",
            ExportFormat::SqlInsert => "SQL INSERT statements",
            ExportFormat::Markdown => "Markdown table",
        }
    }

    pub fn file_extension(self) -> &'static str {
        match self {
            ExportFormat::Csv => "csv",
            ExportFormat::Tsv => "tsv",
            ExportFormat::Json => "json",
            ExportFormat::SqlInsert => "sql",
            ExportFormat::Markdown => "md",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// CSV and TSV: write the column names as the first line.
    pub include_header: bool,
    /// CSV and TSV: what NULL becomes. An empty field by default.
    pub null_text: String,
    /// CSV: start with a UTF-8 byte order mark so Excel reads non-ASCII text correctly.
    pub byte_order_mark: bool,
    /// CSV and TSV: put a `'` in front of names and values a spreadsheet would run as a formula, as [`formula_safe`]
    /// does. Off by default, since it changes the text.
    pub escape_formulas: bool,
    /// SQL: the table the INSERT statements write to.
    pub insert_table: TableReference,
    /// SQL: rows per INSERT statement.
    pub rows_per_insert: usize,
}

impl ExportOptions {
    /// Options with a header line, empty NULLs, no byte order mark, and 100-row INSERTs into `exported_rows`.
    pub fn new(format: ExportFormat) -> Self {
        Self {
            format,
            include_header: true,
            null_text: String::new(),
            byte_order_mark: false,
            escape_formulas: false,
            insert_table: TableReference::new(None, "exported_rows"),
            rows_per_insert: 100,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColumnValueKind {
    Number,
    Boolean,
    Json,
    Other,
}

impl ColumnValueKind {
    const NUMBERS: [&'static str; 19] = [
        "tinyint",
        "smallint",
        "mediumint",
        "int",
        "integer",
        "bigint",
        "int2",
        "int4",
        "int8",
        "decimal",
        "numeric",
        "float",
        "float4",
        "float8",
        "double",
        "double precision",
        "real",
        "year",
        "oid",
    ];

    fn new(type_name: &str) -> Self {
        let mut base = type_name.to_lowercase();
        if let Some(parenthesis) = base.find('(') {
            base.truncate(parenthesis);
        }
        for suffix in [" unsigned", " zerofill"] {
            base = base.replace(suffix, "");
        }
        match trim_horizontal_whitespace(&base) {
            base if Self::NUMBERS.contains(&base) => ColumnValueKind::Number,
            "bool" | "boolean" => ColumnValueKind::Boolean,
            "json" | "jsonb" => ColumnValueKind::Json,
            _ => ColumnValueKind::Other,
        }
    }
}

/// Turns result rows into file text, a batch at a time, so large exports never sit in memory at once.
#[derive(Clone, Debug)]
pub struct ResultExporter {
    columns: Vec<ResultColumn>,
    options: ExportOptions,
    dialect: SqlDialect,
    row_count: usize,
    kinds: Vec<ColumnValueKind>,
    pending_insert_rows: Vec<String>,
}

impl ResultExporter {
    pub fn new(columns: Vec<ResultColumn>, options: ExportOptions, dialect: SqlDialect) -> Self {
        let kinds = columns.iter().map(|column| ColumnValueKind::new(&column.type_name)).collect();
        Self { columns, options, dialect, row_count: 0, kinds, pending_insert_rows: Vec::new() }
    }

    pub fn columns(&self) -> &[ResultColumn] {
        &self.columns
    }

    pub fn options(&self) -> &ExportOptions {
        &self.options
    }

    pub fn dialect(&self) -> &SqlDialect {
        &self.dialect
    }

    /// Rows written so far.
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    /// Text before the first row.
    pub fn begin(&self) -> String {
        match self.options.format {
            ExportFormat::Csv | ExportFormat::Tsv => {
                let bom = if self.options.format == ExportFormat::Csv && self.options.byte_order_mark { "\u{FEFF}" } else { "" };
                if !self.options.include_header {
                    return bom.to_string();
                }
                let names: Vec<Cow<'_, str>> = self.columns.iter().map(|column| self.spreadsheet_text(&column.name)).collect();
                format!("{bom}{}\n", delimited_line(&names, self.delimiter()))
            }
            ExportFormat::Json => "[".to_string(),
            ExportFormat::SqlInsert => String::new(),
            ExportFormat::Markdown => {
                let names: Vec<String> = self.columns.iter().map(|column| markdown_cell(&column.name)).collect();
                format!("| {} |\n|{}\n", names.join(" | "), " --- |".repeat(self.columns.len()))
            }
        }
    }

    pub fn write(&mut self, rows: &[Vec<CellValue>]) -> String {
        let mut output = String::new();
        for row in rows {
            match self.options.format {
                ExportFormat::Csv | ExportFormat::Tsv => {
                    let fields: Vec<String> = row.iter().map(|value| self.delimited_field(value)).collect();
                    output.push_str(&delimited_line(&fields, self.delimiter()));
                    output.push('\n');
                }
                ExportFormat::Json => {
                    output.push_str(if self.row_count == 0 { "\n  " } else { ",\n  " });
                    output.push_str(&self.json_object(row));
                }
                ExportFormat::Markdown => {
                    let cells: Vec<String> = row.iter().map(|value| markdown_cell(&value.display_string())).collect();
                    output.push_str(&format!("| {} |\n", cells.join(" | ")));
                }
                ExportFormat::SqlInsert => {
                    let values: Vec<String> = row.iter().map(|value| self.dialect.literal(value)).collect();
                    self.pending_insert_rows.push(format!("({})", values.join(", ")));
                    if self.pending_insert_rows.len() >= self.options.rows_per_insert.max(1) {
                        output.push_str(&self.flush_insert());
                    }
                }
            }
            self.row_count += 1;
        }
        output
    }

    /// Text after the last row.
    pub fn finish(&mut self) -> String {
        match self.options.format {
            ExportFormat::Csv | ExportFormat::Tsv | ExportFormat::Markdown => String::new(),
            ExportFormat::Json => if self.row_count == 0 { "]\n" } else { "\n]\n" }.to_string(),
            ExportFormat::SqlInsert => self.flush_insert(),
        }
    }

    fn delimiter(&self) -> char {
        if self.options.format == ExportFormat::Tsv { '\t' } else { ',' }
    }

    fn delimited_field(&self, value: &CellValue) -> String {
        if value.is_null() {
            return self.options.null_text.clone();
        }
        let text = value.display_string();
        match self.spreadsheet_text(&text) {
            Cow::Owned(escaped) => escaped,
            Cow::Borrowed(_) => text,
        }
    }

    fn spreadsheet_text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.options.escape_formulas { formula_safe(text) } else { Cow::Borrowed(text) }
    }

    fn flush_insert(&mut self) -> String {
        if self.pending_insert_rows.is_empty() {
            return String::new();
        }
        let names: Vec<String> = self.columns.iter().map(|column| self.dialect.quote_identifier(&column.name)).collect();
        let statement = format!(
            "INSERT INTO {} ({}) VALUES\n  {};\n",
            self.dialect.qualified_name(&self.options.insert_table),
            names.join(", "),
            self.pending_insert_rows.join(",\n  ")
        );
        self.pending_insert_rows.clear();
        statement
    }

    fn json_object(&self, row: &[CellValue]) -> String {
        let members: Vec<String> = self
            .columns
            .iter()
            .zip(&self.kinds)
            .zip(row)
            .map(|((column, kind), value)| format!("{}: {}", quoted(&column.name), json_value(value, *kind)))
            .collect();
        format!("{{{}}}", members.join(", "))
    }
}

fn markdown_cell(text: &str) -> String {
    text.replace('\\', "\\\\").replace('|', "\\|").replace("\r\n", "<br>").replace('\n', "<br>")
}

fn json_value(value: &CellValue, kind: ColumnValueKind) -> String {
    match value {
        CellValue::Null => "null".to_string(),
        CellValue::Binary(bytes) => quoted(&base64(bytes)),
        CellValue::Text(text) => {
            match kind {
                ColumnValueKind::Number => {
                    if let Ok(JsonNode::Number(literal)) = JsonNode::parse(text) {
                        return literal;
                    }
                }
                ColumnValueKind::Boolean => match text.to_lowercase().as_str() {
                    "t" | "true" | "1" => return "true".to_string(),
                    "f" | "false" | "0" => return "false".to_string(),
                    _ => {}
                },
                ColumnValueKind::Json => {
                    if let Ok(node) = JsonNode::parse(text) {
                        return node.compact();
                    }
                }
                ColumnValueKind::Other => {}
            }
            quoted(text)
        }
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = chunk.iter().enumerate().fold(0u32, |group, (index, byte)| group | (u32::from(*byte) << (16 - 8 * index)));
        let symbol = |shift: u32| char::from(ALPHABET[((group >> shift) & 63) as usize]);
        output.push(symbol(18));
        output.push(symbol(12));
        output.push(if chunk.len() > 1 { symbol(6) } else { '=' });
        output.push(if chunk.len() > 2 { symbol(0) } else { '=' });
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DatabaseKind;

    fn columns() -> Vec<ResultColumn> {
        vec![ResultColumn::new("id", "INT UNSIGNED"), ResultColumn::new("name", "VARCHAR"), ResultColumn::new("active", "bool"), ResultColumn::new("meta", "jsonb")]
    }

    fn rows() -> Vec<Vec<CellValue>> {
        let text = |value: &str| CellValue::Text(value.into());
        vec![
            vec![text("1"), text("Smith, \"J\""), text("t"), text(r#"{"b": 1, "a": [true]}"#)],
            vec![text("2"), CellValue::Null, text("f"), CellValue::Null],
        ]
    }

    fn mysql() -> SqlDialect {
        SqlDialect::new(DatabaseKind::MySql, true)
    }

    fn export(options: ExportOptions, dialect: Option<SqlDialect>, batches: usize) -> String {
        let mut exporter = ResultExporter::new(columns(), options, dialect.unwrap_or_else(mysql));
        let rows = rows();
        let mut text = exporter.begin();
        if batches == 2 {
            text += &exporter.write(&rows[..1]);
            text += &exporter.write(&rows[1..]);
        } else {
            text += &exporter.write(&rows);
        }
        text + &exporter.finish()
    }

    #[test]
    fn writes_csv_with_header_and_quoting() {
        let mut options = ExportOptions::new(ExportFormat::Csv);
        options.byte_order_mark = true;

        assert_eq!(export(options, None, 2), "\u{FEFF}id,name,active,meta\n1,\"Smith, \"\"J\"\"\",t,\"{\"\"b\"\": 1, \"\"a\"\": [true]}\"\n2,,f,\n");
    }

    #[test]
    fn writes_tsv_with_null_text() {
        let mut options = ExportOptions::new(ExportFormat::Tsv);
        options.include_header = false;
        options.null_text = "NULL".into();

        assert_eq!(export(options, None, 2), "1\t\"Smith, \"\"J\"\"\"\tt\t\"{\"\"b\"\": 1, \"\"a\"\": [true]}\"\n2\tNULL\tf\tNULL\n");
    }

    #[test]
    fn escapes_formulas_only_when_asked() {
        let columns = vec![ResultColumn::new("=x", "TEXT"), ResultColumn::new("n", "INT")];
        let text = |value: &str| CellValue::Text(value.into());
        let rows = [vec![text("=HYPERLINK(\"u\",\"a\")"), text("-5")], vec![text("\t@a"), CellValue::Null]];
        let write = |format: ExportFormat, escape_formulas: bool| {
            let options = ExportOptions { escape_formulas, null_text: "-".into(), ..ExportOptions::new(format) };
            let mut exporter = ResultExporter::new(columns.clone(), options, mysql());
            exporter.begin() + &exporter.write(&rows)
        };

        assert_eq!(write(ExportFormat::Csv, true), "'=x,n\n\"'=HYPERLINK(\"\"u\"\",\"\"a\"\")\",-5\n'\t@a,-\n");
        assert_eq!(write(ExportFormat::Tsv, true), "'=x\tn\n\"'=HYPERLINK(\"\"u\"\",\"\"a\"\")\"\t-5\n\"'\t@a\"\t-\n");
        assert_eq!(write(ExportFormat::Csv, false), "=x,n\n\"=HYPERLINK(\"\"u\"\",\"\"a\"\")\",-5\n\t@a,-\n");
    }

    #[test]
    fn writes_json_with_typed_values() {
        assert_eq!(
            export(ExportOptions::new(ExportFormat::Json), None, 2),
            "[\n  {\"id\": 1, \"name\": \"Smith, \\\"J\\\"\", \"active\": true, \"meta\": {\"b\":1,\"a\":[true]}},\n  {\"id\": 2, \"name\": null, \"active\": false, \"meta\": null}\n]\n"
        );
    }

    #[test]
    fn writes_empty_json_array() {
        let mut exporter = ResultExporter::new(columns(), ExportOptions::new(ExportFormat::Json), mysql());
        assert_eq!(exporter.begin() + &exporter.finish(), "[]\n");
    }

    #[test]
    fn batches_insert_statements() {
        let mut options = ExportOptions::new(ExportFormat::SqlInsert);
        options.insert_table = TableReference::new(Some("app".into()), "people");
        options.rows_per_insert = 1;

        let postgres = SqlDialect::new(DatabaseKind::PostgreSql, false);
        assert_eq!(
            export(options, Some(postgres), 1),
            concat!(
                "INSERT INTO \"app\".\"people\" (\"id\", \"name\", \"active\", \"meta\") VALUES\n",
                "  ('1', 'Smith, \"J\"', 't', '{\"b\": 1, \"a\": [true]}');\n",
                "INSERT INTO \"app\".\"people\" (\"id\", \"name\", \"active\", \"meta\") VALUES\n",
                "  ('2', NULL, 'f', NULL);\n",
            )
        );
    }

    #[test]
    fn escapes_pipes_and_line_breaks() {
        let columns = vec![ResultColumn::new("a|b", "TEXT"), ResultColumn::new("n", "INT")];
        let mut exporter = ResultExporter::new(columns, ExportOptions::new(ExportFormat::Markdown), mysql());

        let text = exporter.begin() + &exporter.write(&[vec![CellValue::Text("x|y\nz".into()), CellValue::Null]]) + &exporter.finish();

        assert_eq!(text, "| a\\|b | n |\n| --- | --- |\n| x\\|y<br>z | NULL |\n");
    }

    #[test]
    fn writes_binary_values_as_base64_in_json() {
        let mut exporter = ResultExporter::new(vec![ResultColumn::new("b", "BLOB")], ExportOptions::new(ExportFormat::Json), mysql());

        let text = exporter.begin()
            + &exporter.write(&[vec![CellValue::Binary(b"M".to_vec())], vec![CellValue::Binary(b"Ma".to_vec())], vec![CellValue::Binary(b"Man".to_vec())]])
            + &exporter.finish();

        assert_eq!(text, "[\n  {\"b\": \"TQ==\"},\n  {\"b\": \"TWE=\"},\n  {\"b\": \"TWFu\"}\n]\n");
    }
}
