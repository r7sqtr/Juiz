use crate::{ColumnDefinition, DatabaseKind, SqlDialect, TableReference};

/// A column as the structure editor's form describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnDraft {
    pub name: String,
    pub type_name: String,
    pub is_nullable: bool,
    /// The default as SQL, such as `0`, `'new'` or `CURRENT_TIMESTAMP`; `None` for none.
    pub default_expression: Option<String>,
    pub comment: Option<String>,
}

impl ColumnDraft {
    pub fn new(
        name: impl Into<String>,
        type_name: impl Into<String>,
        is_nullable: bool,
        default_expression: Option<String>,
        comment: Option<String>,
    ) -> Self {
        Self { name: name.into(), type_name: type_name.into(), is_nullable, default_expression, comment }
    }
}

/// One change made from the structure view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaChange {
    AddColumn(ColumnDraft),
    ModifyColumn { original: ColumnDefinition, draft: ColumnDraft },
    DropColumn(String),
    AddIndex { name: String, columns: Vec<String>, is_unique: bool },
    DropIndex(String),
}

impl SchemaChange {
    /// The ALTER TABLE, CREATE INDEX and DROP INDEX statements that make this change to `table`.
    pub fn statements(&self, table: &TableReference, dialect: &SqlDialect) -> Vec<String> {
        let target = dialect.qualified_name(table);
        match self {
            SchemaChange::AddColumn(draft) => {
                let mut statements = vec![format!("ALTER TABLE {target} ADD COLUMN {}", column_definition(draft, None, dialect))];
                if let (DatabaseKind::PostgreSql, Some(comment)) = (dialect.kind, non_empty(draft.comment.as_deref())) {
                    statements.push(format!(
                        "COMMENT ON COLUMN {target}.{} IS {}",
                        dialect.quote_identifier(&draft.name),
                        dialect.string_literal(comment)
                    ));
                }
                statements
            }
            SchemaChange::ModifyColumn { original, draft } => match dialect.kind {
                DatabaseKind::MySql => vec![format!(
                    "ALTER TABLE {target} CHANGE COLUMN {} {}",
                    dialect.quote_identifier(&original.name),
                    column_definition(draft, Some(original), dialect)
                )],
                DatabaseKind::PostgreSql => postgres_modification(original, draft, &target, dialect),
            },
            SchemaChange::DropColumn(name) => vec![format!("ALTER TABLE {target} DROP COLUMN {}", dialect.quote_identifier(name))],
            SchemaChange::AddIndex { name, columns, is_unique } => {
                let list: Vec<String> = columns.iter().map(|column| dialect.quote_identifier(column)).collect();
                vec![format!(
                    "CREATE {}INDEX {} ON {target} ({})",
                    if *is_unique { "UNIQUE " } else { "" },
                    dialect.quote_identifier(name),
                    list.join(", ")
                )]
            }
            SchemaChange::DropIndex(name) => match dialect.kind {
                DatabaseKind::MySql => vec![format!("DROP INDEX {} ON {target}", dialect.quote_identifier(name))],
                DatabaseKind::PostgreSql => {
                    vec![format!("DROP INDEX {}", dialect.qualified_name(&TableReference::new(table.schema.clone(), name.clone())))]
                }
            },
        }
    }
}

/// A change to a whole table, made from the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableChange {
    /// Renames the table within its schema.
    Rename(String),
    Drop,
}

impl TableChange {
    /// The RENAME TABLE, ALTER TABLE or DROP TABLE statement that makes this change to `table`.
    pub fn statements(&self, table: &TableReference, dialect: &SqlDialect) -> Vec<String> {
        let target = dialect.qualified_name(table);
        match self {
            TableChange::Rename(name) => match dialect.kind {
                DatabaseKind::MySql => {
                    vec![format!("RENAME TABLE {target} TO {}", dialect.qualified_name(&TableReference::new(table.schema.clone(), name.clone())))]
                }
                DatabaseKind::PostgreSql => vec![format!("ALTER TABLE {target} RENAME TO {}", dialect.quote_identifier(name))],
            },
            TableChange::Drop => vec![format!("DROP TABLE {target}")],
        }
    }
}

/// The column's current default written as SQL, for the form. MySQL reports string defaults unquoted and
/// expression defaults bare; MariaDB and PostgreSQL report SQL already.
pub fn default_expression(column: &ColumnDefinition, dialect: &SqlDialect, is_maria_db: bool) -> Option<String> {
    let value = column.default_value.as_ref()?;
    if dialect.kind != DatabaseKind::MySql || is_maria_db {
        return Some(value.clone());
    }
    let extra = column.extra.as_deref().unwrap_or("").to_lowercase();
    if extra.contains("default_generated") {
        let upper = value.to_uppercase();
        let is_bare = upper.starts_with("CURRENT_TIMESTAMP") || upper.starts_with("NOW(") || value.starts_with('(');
        return Some(if is_bare { value.clone() } else { format!("({value})") });
    }
    if is_numeric(&column.type_name) && (value.parse::<f64>().is_ok() || value.starts_with("b'")) {
        return Some(value.clone());
    }
    Some(dialect.string_literal(value))
}

fn non_empty(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

fn column_definition(draft: &ColumnDraft, original: Option<&ColumnDefinition>, dialect: &SqlDialect) -> String {
    let mut parts = vec![dialect.quote_identifier(&draft.name), draft.type_name.clone()];
    if dialect.kind == DatabaseKind::MySql
        && let Some(original) = original
        && let Some(collation) = &original.collation
        && original.type_name.to_lowercase() == draft.type_name.to_lowercase()
    {
        parts.push(format!("COLLATE {collation}"));
    }
    parts.push(if draft.is_nullable { "NULL" } else { "NOT NULL" }.to_string());
    if let Some(default_expression) = non_empty(draft.default_expression.as_deref().map(str::trim)) {
        parts.push(format!("DEFAULT {default_expression}"));
    }
    if dialect.kind == DatabaseKind::MySql {
        let extra = original.and_then(|original| original.extra.as_deref());
        if extra.is_some_and(|extra| extra.to_lowercase().contains("auto_increment")) {
            parts.push("AUTO_INCREMENT".to_string());
        }
        if let Some(on_update) = extra.and_then(|extra| text_after_ignoring_ascii_case(extra, "on update ")) {
            parts.push(format!("ON UPDATE {on_update}"));
        }
        if let Some(comment) = non_empty(draft.comment.as_deref()) {
            parts.push(format!("COMMENT {}", dialect.string_literal(comment)));
        }
    }
    parts.join(" ")
}

fn text_after_ignoring_ascii_case<'a>(text: &'a str, needle: &str) -> Option<&'a str> {
    let needle = needle.as_bytes();
    let start = text.as_bytes().windows(needle.len()).position(|window| window.eq_ignore_ascii_case(needle))?;
    text.get(start + needle.len()..)
}

fn postgres_modification(original: &ColumnDefinition, draft: &ColumnDraft, target: &str, dialect: &SqlDialect) -> Vec<String> {
    let mut statements = Vec::new();
    let column = dialect.quote_identifier(&draft.name);
    if original.name != draft.name {
        statements.push(format!("ALTER TABLE {target} RENAME COLUMN {} TO {column}", dialect.quote_identifier(&original.name)));
    }
    if original.type_name != draft.type_name {
        statements.push(format!("ALTER TABLE {target} ALTER COLUMN {column} TYPE {}", draft.type_name));
    }
    if original.is_nullable != draft.is_nullable {
        let action = if draft.is_nullable { "DROP NOT NULL" } else { "SET NOT NULL" };
        statements.push(format!("ALTER TABLE {target} ALTER COLUMN {column} {action}"));
    }
    let new_default = non_empty(draft.default_expression.as_deref().map(str::trim));
    if original.default_value.as_deref() != new_default {
        statements.push(match new_default {
            Some(expression) => format!("ALTER TABLE {target} ALTER COLUMN {column} SET DEFAULT {expression}"),
            None => format!("ALTER TABLE {target} ALTER COLUMN {column} DROP DEFAULT"),
        });
    }
    let new_comment = non_empty(draft.comment.as_deref());
    if non_empty(original.comment.as_deref()) != new_comment {
        let literal = new_comment.map_or_else(|| "NULL".to_string(), |comment| dialect.string_literal(comment));
        statements.push(format!("COMMENT ON COLUMN {target}.{column} IS {literal}"));
    }
    statements
}

fn is_numeric(type_name: &str) -> bool {
    let base = type_name.to_lowercase();
    ["int", "decimal", "numeric", "float", "double", "real", "year", "bit"]
        .iter()
        .any(|prefix| base.starts_with(prefix) || base.contains(&format!(" {prefix}")))
        || ["tinyint", "smallint", "mediumint", "bigint"].iter().any(|prefix| base.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mysql() -> SqlDialect {
        SqlDialect::new(DatabaseKind::MySql, true)
    }

    fn postgres() -> SqlDialect {
        SqlDialect::new(DatabaseKind::PostgreSql, false)
    }

    fn table() -> TableReference {
        TableReference::new(Some("app".into()), "people")
    }

    fn some(text: &str) -> Option<String> {
        Some(text.to_string())
    }

    fn definition(name: &str, type_name: &str, is_nullable: bool, default_value: Option<String>, is_primary_key: bool) -> ColumnDefinition {
        ColumnDefinition { name: name.into(), type_name: type_name.into(), is_nullable, default_value, is_primary_key, ..ColumnDefinition::default() }
    }

    #[test]
    fn keeps_mysql_column_attributes_when_changing_a_column() {
        let original = ColumnDefinition {
            extra: some("DEFAULT_GENERATED on update CURRENT_TIMESTAMP(6)"),
            comment: some("last change"),
            ..definition("updated_at", "datetime(6)", false, some("CURRENT_TIMESTAMP(6)"), false)
        };
        let draft = ColumnDraft::new("changed_at", "datetime(6)", false, some("CURRENT_TIMESTAMP(6)"), some("last change"));

        assert_eq!(
            SchemaChange::ModifyColumn { original, draft }.statements(&table(), &mysql()),
            [
                "ALTER TABLE `app`.`people` CHANGE COLUMN `updated_at` `changed_at` datetime(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6) COMMENT 'last change'"
            ]
        );
    }

    #[test]
    fn keeps_auto_increment_and_collation() {
        let id = ColumnDefinition { extra: some("auto_increment"), ..definition("id", "int unsigned", false, None, true) };
        let name = ColumnDefinition { collation: some("utf8mb4_bin"), ..definition("name", "varchar(50)", true, some("x"), false) };

        assert_eq!(
            SchemaChange::ModifyColumn { original: id, draft: ColumnDraft::new("id", "bigint unsigned", false, None, None) }.statements(&table(), &mysql()),
            ["ALTER TABLE `app`.`people` CHANGE COLUMN `id` `id` bigint unsigned NOT NULL AUTO_INCREMENT"]
        );
        assert_eq!(
            SchemaChange::ModifyColumn { original: name, draft: ColumnDraft::new("name", "varchar(50)", false, some("'x'"), None) }
                .statements(&table(), &mysql()),
            ["ALTER TABLE `app`.`people` CHANGE COLUMN `name` `name` varchar(50) COLLATE utf8mb4_bin NOT NULL DEFAULT 'x'"]
        );
    }

    #[test]
    fn splits_postgres_changes_into_separate_statements() {
        let original = definition("name", "text", true, some("'x'::text"), false);
        let draft = ColumnDraft::new("title", "varchar(100)", false, some(""), some("shown"));

        assert_eq!(
            SchemaChange::ModifyColumn { original: original.clone(), draft }.statements(&table(), &postgres()),
            [
                r#"ALTER TABLE "app"."people" RENAME COLUMN "name" TO "title""#,
                r#"ALTER TABLE "app"."people" ALTER COLUMN "title" TYPE varchar(100)"#,
                r#"ALTER TABLE "app"."people" ALTER COLUMN "title" SET NOT NULL"#,
                r#"ALTER TABLE "app"."people" ALTER COLUMN "title" DROP DEFAULT"#,
                r#"COMMENT ON COLUMN "app"."people"."title" IS 'shown'"#,
            ]
        );
        assert!(
            SchemaChange::ModifyColumn { original, draft: ColumnDraft::new("name", "text", true, some("'x'::text"), None) }
                .statements(&table(), &postgres())
                .is_empty()
        );
    }

    #[test]
    fn builds_column_and_index_statements() {
        assert_eq!(
            SchemaChange::AddColumn(ColumnDraft::new("age", "int", false, some("0"), some("years"))).statements(&table(), &postgres()),
            [r#"ALTER TABLE "app"."people" ADD COLUMN "age" int NOT NULL DEFAULT 0"#, r#"COMMENT ON COLUMN "app"."people"."age" IS 'years'"#]
        );
        assert_eq!(SchemaChange::DropColumn("age".into()).statements(&table(), &mysql()), ["ALTER TABLE `app`.`people` DROP COLUMN `age`"]);
        assert_eq!(
            SchemaChange::AddIndex { name: "people_name".into(), columns: vec!["last".into(), "first".into()], is_unique: true }
                .statements(&table(), &mysql()),
            ["CREATE UNIQUE INDEX `people_name` ON `app`.`people` (`last`, `first`)"]
        );
        assert_eq!(SchemaChange::DropIndex("people_name".into()).statements(&table(), &mysql()), ["DROP INDEX `people_name` ON `app`.`people`"]);
        assert_eq!(SchemaChange::DropIndex("people_name".into()).statements(&table(), &postgres()), [r#"DROP INDEX "app"."people_name""#]);
    }

    #[test]
    fn renames_and_drops_tables_within_their_schema() {
        assert_eq!(TableChange::Rename("members".into()).statements(&table(), &mysql()), ["RENAME TABLE `app`.`people` TO `app`.`members`"]);
        assert_eq!(TableChange::Rename("members".into()).statements(&table(), &postgres()), [r#"ALTER TABLE "app"."people" RENAME TO "members""#]);
        assert_eq!(TableChange::Rename("we`ird".into()).statements(&table(), &mysql()), ["RENAME TABLE `app`.`people` TO `app`.`we``ird`"]);
        assert_eq!(TableChange::Drop.statements(&table(), &mysql()), ["DROP TABLE `app`.`people`"]);
        assert_eq!(TableChange::Drop.statements(&table(), &postgres()), [r#"DROP TABLE "app"."people""#]);
    }

    #[test]
    fn writes_mysql_defaults_as_sql() {
        let column = |type_name: &str, value: Option<&str>, extra: Option<&str>| ColumnDefinition {
            extra: extra.map(str::to_string),
            ..definition("c", type_name, true, value.map(str::to_string), false)
        };

        assert_eq!(default_expression(&column("varchar(10)", Some("it's"), None), &mysql(), false), some("'it''s'"));
        assert_eq!(default_expression(&column("int", Some("0"), None), &mysql(), false), some("0"));
        assert_eq!(
            default_expression(&column("datetime", Some("CURRENT_TIMESTAMP"), Some("DEFAULT_GENERATED")), &mysql(), false),
            some("CURRENT_TIMESTAMP")
        );
        assert_eq!(default_expression(&column("json", Some("json_array()"), Some("DEFAULT_GENERATED")), &mysql(), false), some("(json_array())"));
        assert_eq!(default_expression(&column("varchar(10)", Some("'x'"), None), &mysql(), true), some("'x'"));
        assert_eq!(default_expression(&column("varchar(10)", None, None), &mysql(), false), None);
    }
}
