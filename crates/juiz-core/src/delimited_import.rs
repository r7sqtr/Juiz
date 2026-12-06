use std::collections::HashMap;

use crate::change_set::{ChangeStatement, ChangeStatementKind};
use crate::result_tools::{DelimitedTextError, is_newline, parse_delimited, trim_horizontal_whitespace};
use crate::{SqlDialect, TableReference};

/// How many rows [`DelimitedImport::statements`] puts in one INSERT unless told otherwise.
pub const DEFAULT_ROWS_PER_STATEMENT: usize = 500;

/// A table column filled from one column of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportColumn {
    pub name: String,
    /// Index into the file's columns.
    pub source: usize,
}

impl ImportColumn {
    pub fn new(name: impl Into<String>, source: usize) -> Self {
        Self { name: name.into(), source }
    }
}

/// A CSV or TSV file read for importing into a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelimitedImport {
    /// Names from the header line, or "Column 1", "Column 2", … without one.
    pub source_columns: Vec<String>,
    /// Data lines, without the header and without blank lines.
    pub rows: Vec<Vec<String>>,
}

impl DelimitedImport {
    pub fn parse(text: &str, delimiter: char, first_row_is_header: bool) -> Result<Self, DelimitedTextError> {
        let mut lines: Vec<Vec<String>> = parse_delimited(text, delimiter)?.into_iter().filter(|line| !(line.len() == 1 && line[0].is_empty())).collect();
        let width = lines.iter().map(Vec::len).max().unwrap_or(0);
        let source_columns = if first_row_is_header && !lines.is_empty() {
            let header = lines.remove(0);
            (0..width)
                .map(|index| {
                    let name = header.get(index).map_or("", |name| trim_horizontal_whitespace(name));
                    if name.is_empty() { format!("Column {}", index + 1) } else { name.to_string() }
                })
                .collect()
        } else {
            (0..width).map(|index| format!("Column {}", index + 1)).collect()
        };
        Ok(Self { source_columns, rows: lines })
    }

    /// Guesses the delimiter from the first line: tab, semicolon or comma, whichever appears most.
    pub fn guess_delimiter(text: &str) -> char {
        let first_line: String = text.chars().take_while(|character| !is_newline(*character)).collect();
        let mut best = (',', 0);
        for delimiter in ['\t', ';', ','] {
            let count = first_line.chars().filter(|character| *character == delimiter).count();
            if count > best.1 {
                best = (delimiter, count);
            }
        }
        best.0
    }

    /// Matches table columns to source columns by name, ignoring case, spaces, hyphens and underscores.
    pub fn automatic_mapping(&self, table_columns: &[String]) -> HashMap<String, usize> {
        fn normalized(name: &str) -> String {
            name.to_lowercase().chars().filter(|character| !matches!(character, '_' | ' ' | '-')).collect()
        }
        let mut sources: HashMap<String, usize> = HashMap::new();
        for (offset, name) in self.source_columns.iter().enumerate() {
            sources.entry(normalized(name)).or_insert(offset);
        }
        table_columns
            .iter()
            .filter_map(|column| sources.get(&normalized(column)).map(|source| (column.clone(), *source)))
            .collect()
    }

    /// Multi-row INSERT statements for the mapped columns, in file order, `rows_per_statement` rows each.
    /// Columns without a source are left out so the server fills in their defaults.
    pub fn statements(
        &self,
        table: &TableReference,
        columns: &[ImportColumn],
        empty_as_null: bool,
        dialect: &SqlDialect,
        rows_per_statement: usize,
    ) -> Vec<ChangeStatement> {
        if columns.is_empty() || self.rows.is_empty() {
            return Vec::new();
        }
        let names: Vec<String> = columns.iter().map(|column| dialect.quote_identifier(&column.name)).collect();
        let prefix = format!("INSERT INTO {} ({}) VALUES ", dialect.qualified_name(table), names.join(", "));
        self.rows
            .chunks(rows_per_statement.max(1))
            .map(|batch| {
                let values: Vec<String> = batch
                    .iter()
                    .map(|row| {
                        let fields: Vec<String> = columns
                            .iter()
                            .map(|column| {
                                let field = row.get(column.source).map_or("", String::as_str);
                                if empty_as_null && field.is_empty() { "NULL".to_string() } else { dialect.string_literal(field) }
                            })
                            .collect();
                        format!("({})", fields.join(", "))
                    })
                    .collect();
                ChangeStatement::new(ChangeStatementKind::Insert, format!("{prefix}{}", values.join(", ")))
            })
            .collect()
    }

    /// Decodes file bytes as UTF-8, falling back to Shift_JIS (CSV saved by Japanese Excel).
    /// `None` when the bytes are neither.
    pub fn decode(data: &[u8]) -> Option<String> {
        if let Ok(text) = std::str::from_utf8(data) {
            return Some(text.to_string());
        }
        encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(data).map(|text| text.into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DatabaseKind;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn reads_header_and_skips_blank_lines() {
        let file = DelimitedImport::parse("ID,Display Name\n1,Alice\n\n2,\"Bob, Jr\",extra\n", ',', true).unwrap();

        assert_eq!(file.source_columns, ["ID", "Display Name", "Column 3"]);
        assert_eq!(file.rows, [strings(&["1", "Alice"]), strings(&["2", "Bob, Jr", "extra"])]);
        assert_eq!(
            file.automatic_mapping(&strings(&["id", "display_name", "created_at"])),
            HashMap::from([("id".to_string(), 0), ("display_name".to_string(), 1)])
        );
    }

    #[test]
    fn builds_batched_inserts_with_nulls() {
        let file = DelimitedImport::parse("1\tAlice\n2\t\n3\tO'Hara", '\t', false).unwrap();
        let dialect = SqlDialect::new(DatabaseKind::MySql, true);

        let statements = file.statements(
            &TableReference::new(Some("app".into()), "people"),
            &[ImportColumn::new("name", 1), ImportColumn::new("id", 0)],
            true,
            &dialect,
            2,
        );

        let sql: Vec<&str> = statements.iter().map(|statement| statement.sql.as_str()).collect();
        assert_eq!(
            sql,
            [
                "INSERT INTO `app`.`people` (`name`, `id`) VALUES ('Alice', '1'), (NULL, '2')",
                "INSERT INTO `app`.`people` (`name`, `id`) VALUES ('O''Hara', '3')",
            ]
        );
        assert!(statements.iter().all(|statement| statement.kind == ChangeStatementKind::Insert));
    }

    #[test]
    fn guesses_delimiter() {
        assert_eq!(DelimitedImport::guess_delimiter("a\tb\tc\n1,2"), '\t');
        assert_eq!(DelimitedImport::guess_delimiter("a;b\n"), ';');
        assert_eq!(DelimitedImport::guess_delimiter("single\n"), ',');
        assert_eq!(DelimitedImport::decode("名前,値\n".as_bytes()), Some("名前,値\n".to_string()));
    }

    #[test]
    fn decodes_shift_jis() {
        let shift_jis = [0x96, 0xBC, 0x91, 0x4F, 0x2C, 0x92, 0x6C, 0x0A];
        assert_eq!(DelimitedImport::decode(&shift_jis), Some("名前,値\n".to_string()));
    }
}
