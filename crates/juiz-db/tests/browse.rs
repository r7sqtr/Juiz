//! Ports of `BrowseIntegrationTests`, `ColumnSourceIntegrationTests` and the catalog half of
//! `StructureIntegrationTests`, run against every test database.

mod common;

use std::collections::BTreeSet;

use juiz_core::{
    ColumnFilter, ColumnSort, ColumnSource, FilterOperator, RowFilter, SchemaObjectKind, TablePageRequest,
};
use juiz_db::Connection;
use common::text;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lists_databases_and_schemas() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let databases = connection.databases().await.unwrap();
        let schemas = connection.schemas().await.unwrap();

        assert!(databases.contains(&"juiz_test".to_string()), "{}", target.name);
        assert_eq!(connection.current_database().await.unwrap().as_deref(), Some("juiz_test"), "{}", target.name);
        if target.is_mysql() {
            assert!(databases.contains(&"juiz_other".to_string()), "{}", target.name);
            assert!(schemas.is_empty(), "{}", target.name);
        } else {
            assert!(schemas.contains(&"public".to_string()), "{}", target.name);
            assert!(schemas.contains(&"other_schema".to_string()), "{}", target.name);
        }
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lists_objects_by_kind() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let objects = connection.objects(target.schema).await.unwrap();
        let names = |kind: SchemaObjectKind| -> BTreeSet<String> {
            objects.iter().filter(|object| object.kind == kind).map(|object| object.name.clone()).collect()
        };

        let tables = names(SchemaObjectKind::Table);
        for expected in ["numbers", "order_items", "filter_samples", "edit_samples", target.odd_table] {
            assert!(tables.contains(expected), "{}: missing table {expected}", target.name);
        }
        assert!(names(SchemaObjectKind::View).contains("v_edit_samples"), "{}", target.name);
        assert!(names(SchemaObjectKind::Function).contains("add_one"), "{}", target.name);
        assert!(names(SchemaObjectKind::Procedure).contains(target.procedure), "{}", target.name);
        assert_eq!(objects.first().map(|object| object.kind), Some(SchemaObjectKind::Table), "{}", target.name);

        let other = connection.objects(target.other_schema).await.unwrap();
        assert_eq!(other.iter().map(|object| object.name.as_str()).collect::<Vec<_>>(), ["other_things"], "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn describes_columns_and_primary_key() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let columns = connection.columns(&target.table("order_items")).await.unwrap();

        assert_eq!(columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["order_id", "line_no", "sku"], "{}", target.name);
        assert_eq!(columns.iter().map(|column| column.is_primary_key).collect::<Vec<_>>(), [true, true, false], "{}", target.name);
        assert!(columns.iter().all(|column| !column.is_nullable), "{}", target.name);
        assert!(columns[2].default_value.as_deref().is_some_and(|default| default.contains("none")), "{}", target.name);
        assert!(columns[2].type_name.contains("20"), "{}", target.name);

        let keys = connection.primary_keys(target.schema).await.unwrap();
        assert_eq!(keys.get("order_items"), Some(&vec!["order_id".to_string(), "line_no".to_string()]), "{}", target.name);
        let names = connection.column_names(target.schema).await.unwrap();
        assert_eq!(names.get("order_items"), Some(&vec!["order_id".to_string(), "line_no".to_string(), "sku".to_string()]), "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pages_are_contiguous() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let page = |offset: usize| {
            let mut request = TablePageRequest::new(target.table("numbers"));
            request.fallback_order = vec!["n".into()];
            request.offset = offset;
            request
        };
        let second = connection.fetch_page(&page(300)).await.unwrap();
        let last = connection.fetch_page(&page(900)).await.unwrap();

        assert_eq!(second.rows.len(), 300, "{}", target.name);
        assert_eq!(second.rows.first(), Some(&vec![text("300")]), "{}", target.name);
        assert_eq!(last.rows.len(), 100, "{}", target.name);
        assert_eq!(last.rows.last(), Some(&vec![text("999")]), "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sorts_on_the_server() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let mut request = TablePageRequest::new(target.table("numbers"));
        request.sort = Some(ColumnSort { column: "n".into(), ascending: false });
        request.limit = 3;
        let page = connection.fetch_page(&request).await.unwrap();

        assert_eq!(page.rows, vec![vec![text("999")], vec![text("998")], vec![text("997")]], "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn filters_values_with_special_characters() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let ids = async |filter: RowFilter| -> Vec<String> {
            let mut request = TablePageRequest::new(target.table("filter_samples"));
            request.filter = filter;
            request.fallback_order = vec!["id".into()];
            connection.fetch_page(&request).await.unwrap().rows.iter().filter_map(|row| row.first().and_then(|cell| cell.text())).collect()
        };
        let condition = |comparison: FilterOperator, value: &str| RowFilter::Conditions(vec![ColumnFilter::new("label", comparison, value)]);

        assert_eq!(ids(condition(FilterOperator::Equals, "it's")).await, ["1"], "{}", target.name);
        assert_eq!(ids(condition(FilterOperator::Contains, "\\")).await, ["2"], "{}", target.name);
        assert_eq!(ids(condition(FilterOperator::Contains, "%")).await, ["3"], "{}", target.name);
        assert_eq!(ids(condition(FilterOperator::Contains, "_")).await, ["4"], "{}", target.name);
        assert_eq!(ids(condition(FilterOperator::BeginsWith, "pl")).await, ["5"], "{}", target.name);
        assert_eq!(ids(condition(FilterOperator::IsNull, "")).await, ["6"], "{}", target.name);
        assert_eq!(ids(condition(FilterOperator::IsIn, "plain, it's")).await, ["1", "5"], "{}", target.name);
        let at_least_five = RowFilter::Conditions(vec![ColumnFilter::new("id", FilterOperator::GreaterThanOrEqual, "5")]);
        assert_eq!(ids(at_least_five).await, ["5", "6"], "{}", target.name);
        assert_eq!(ids(RowFilter::RawWhere("id < 3".into())).await, ["1", "2"], "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn counts_rows_exactly() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let all = connection.count_rows(&target.table("numbers"), &RowFilter::None).await.unwrap();
        let filtered = connection
            .count_rows(
                &target.table("numbers"),
                &RowFilter::Conditions(vec![ColumnFilter::new("n", FilterOperator::GreaterThanOrEqual, "990")]),
            )
            .await
            .unwrap();

        assert_eq!(all, 1000, "{}", target.name);
        assert_eq!(filtered, 10, "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_oddly_named_table() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let columns = connection.columns(&target.table(target.odd_table)).await.unwrap();
        let mut request = TablePageRequest::new(target.table(target.odd_table));
        request.sort = Some(ColumnSort { column: "it's".into(), ascending: true });
        let page = connection.fetch_page(&request).await.unwrap();

        assert_eq!(columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["id", "it's"], "{}", target.name);
        assert_eq!(page.rows, vec![vec![text("1"), text("x")]], "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shows_routine_and_view_definitions() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let objects = connection.objects(target.schema).await.unwrap();
        let function = objects.iter().find(|object| object.kind == SchemaObjectKind::Function && object.name == "add_one").unwrap();
        let view = objects.iter().find(|object| object.kind == SchemaObjectKind::View && object.name == "v_edit_samples").unwrap();

        let function_definition = connection.definition(function).await.unwrap().unwrap_or_default();
        let view_definition = connection.definition(view).await.unwrap().unwrap_or_default();
        assert!(function_definition.contains("add_one"), "{}", target.name);
        assert!(view_definition.to_lowercase().contains("edit_samples"), "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn traces_result_columns_back_to_their_table() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection = target.connect().await;
        let result = connection.execute("SELECT id, label AS renamed, 1 + 1 AS two FROM edit_samples").await.unwrap().remove(0);
        let sources = connection.column_sources(&result.columns).await.unwrap();
        let source = |column: &str| Some(ColumnSource { schema: Some(target.schema.to_string()), table: "edit_samples".into(), column: column.into() });

        assert_eq!(sources.len(), 3, "{}", target.name);
        assert_eq!(sources[0], source("id"), "{}", target.name);
        assert_eq!(sources[1], source("label"), "{}", target.name);
        assert_eq!(sources[2], None, "{}", target.name);
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_indexes_foreign_keys_and_triggers() {
    if !common::enabled() {
        return;
    }
    for target in common::targets() {
        let connection: Connection = target.connect().await;
        let books = target.table("books");

        let indexes = connection.indexes(&books).await.unwrap();
        assert_eq!(indexes.first().map(|index| index.is_primary), Some(true), "{}", target.name);
        let unique = indexes.iter().find(|index| index.name == "books_title_unique").unwrap();
        assert_eq!(unique.columns, ["author_id", "title"], "{}", target.name);
        assert!(unique.is_unique, "{}", target.name);
        assert!(
            indexes.iter().any(|index| index.name == "books_title_index" && !index.is_unique && !index.belongs_to_constraint),
            "{}",
            target.name
        );

        let keys = connection.foreign_keys(&books).await.unwrap();
        assert_eq!(keys.len(), 1, "{}", target.name);
        assert_eq!(keys[0].columns, ["author_id"], "{}", target.name);
        assert_eq!(keys[0].referenced_table.name, "authors", "{}", target.name);
        assert_eq!(keys[0].referenced_columns, ["id"], "{}", target.name);
        assert_eq!(keys[0].on_delete, "CASCADE", "{}", target.name);
        let in_schema = connection.foreign_keys_in_schema(target.schema).await.unwrap();
        assert!(in_schema.iter().any(|key| key.name == "books_author_fk"), "{}", target.name);

        let triggers = connection.triggers(&books).await.unwrap();
        assert_eq!(triggers.iter().map(|trigger| trigger.name.as_str()).collect::<Vec<_>>(), ["books_trim_title"], "{}", target.name);
        assert_eq!(triggers[0].timing, "BEFORE", "{}", target.name);
        assert_eq!(triggers[0].event, "INSERT", "{}", target.name);

        let columns = connection.columns(&books).await.unwrap();
        let title = columns.iter().find(|column| column.name == "title").unwrap();
        assert_eq!(title.comment.as_deref(), Some("display title"), "{}", target.name);
        connection.close().await.unwrap();
    }
}
