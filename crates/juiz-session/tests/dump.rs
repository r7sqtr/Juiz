//! Dumps and restores against the docker test databases: round trips of tables with awkward values and the
//! objects around them, files written by mysqldump and pg_dump, failures, cancellation and SSH tunnels.
//! They run only with `JUIZ_ITEST=1`; the timing tests also need `JUIZ_DUMP_SPEED=1`.

mod common;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use juiz_core::{CellValue, ConnectionConfiguration, DatabaseKind};
use juiz_db::Connection;
use juiz_session::SessionFactory;
use juiz_session::dump::{self, CancelToken, DumpError, DumpObjectKind, DumpReport, DumpSelection, DumpTarget, TableSet, TransferProgress, UnsupportedFile};
use common::{TemporaryKnownHosts, text};

/// A fresh temporary directory, removed when dropped.
struct TemporaryDirectory(PathBuf);

impl TemporaryDirectory {
    fn new() -> Self {
        let directory = std::env::temp_dir().join(format!("juiz-dump-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn in_database(configuration: &ConnectionConfiguration, database: &str) -> ConnectionConfiguration {
    ConnectionConfiguration { database: Some(database.to_string()), ..configuration.clone() }
}

async fn connect_to(configuration: &ConnectionConfiguration, database: &str) -> Connection {
    Connection::connect(&in_database(configuration, database)).await.unwrap_or_else(|error| panic!("{database}: {error}"))
}

async fn run(connection: &Connection, sql: &str) {
    connection.execute(sql).await.unwrap_or_else(|error| panic!("{sql}\n{error}"));
}

async fn rows(connection: &Connection, sql: &str) -> Vec<Vec<CellValue>> {
    connection.query_rows(sql).await.unwrap_or_else(|error| panic!("{sql}\n{error}"))
}

async fn column(connection: &Connection, sql: &str) -> Vec<String> {
    rows(connection, sql).await.into_iter().map(|row| row[0].text().unwrap_or_default()).collect()
}

fn target(kind: DatabaseKind, database: &str, schema: Option<&str>) -> DumpTarget {
    DumpTarget { kind, database: database.to_string(), schema: schema.map(str::to_string) }
}

async fn dump_to(connection: &Connection, target: &DumpTarget, selection: &DumpSelection, path: &Path) -> DumpReport {
    dump::dump_with(connection, target, selection, path, &TransferProgress::new(), &CancelToken::new())
        .await
        .unwrap_or_else(|error| panic!("dump of {} failed: {error}", target.database))
}

async fn restore_from(connection: &Connection, database: &str, path: &Path) -> Result<dump::RestoreReport, DumpError> {
    dump::restore_with(connection, database, path, &TransferProgress::new(), &CancelToken::new()).await
}

/// Creates the empty database `name` for a restore, first dropping the `juiz_itest_*` databases earlier runs
/// of these tests left behind when they failed before cleaning up.
async fn fresh_database(admin: &Connection, name: &str) {
    for stale in column(admin, "SELECT datname FROM pg_database WHERE datname LIKE 'juiz\\_itest\\_%'").await {
        run(admin, &format!("DROP DATABASE IF EXISTS \"{stale}\" WITH (FORCE)")).await;
    }
    run(admin, &format!("CREATE DATABASE {name}")).await;
}

/// Drops every table, view, routine and event whose name starts with `prefix`, and `extra` tables.
async fn drop_mysql_objects(connection: &Connection, prefix: &str, extra: &[&str]) {
    run(connection, "SET FOREIGN_KEY_CHECKS = 0").await;
    let pattern = format!("'{}%'", prefix.replace('_', "\\_"));
    for row in rows(connection, &format!("SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME LIKE {pattern}")).await {
        let kind = if row[1] == text("VIEW") { "VIEW" } else { "TABLE" };
        run(connection, &format!("DROP {kind} IF EXISTS `{}`", row[0].text().unwrap())).await;
    }
    for name in extra {
        run(connection, &format!("DROP TABLE IF EXISTS `{name}`")).await;
    }
    for row in rows(connection, &format!("SELECT ROUTINE_TYPE, ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = DATABASE() AND ROUTINE_NAME LIKE {pattern}")).await {
        run(connection, &format!("DROP {} IF EXISTS `{}`", row[0].text().unwrap(), row[1].text().unwrap())).await;
    }
    for name in column(connection, &format!("SELECT EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA = DATABASE() AND EVENT_NAME LIKE {pattern}")).await {
        run(connection, &format!("DROP EVENT IF EXISTS `{name}`")).await;
    }
    run(connection, "SET FOREIGN_KEY_CHECKS = 1").await;
}

/// Runs `sql` unless the server refuses it for lacking SUPER while binary logging is on (MySQL error 1419),
/// as it refuses functions and triggers from the test user on MySQL 8.4. Returns whether it ran.
async fn run_if_permitted(connection: &Connection, name: &str, sql: &str) -> bool {
    match connection.execute(sql).await {
        Ok(_) => true,
        Err(error) if error.code.as_deref() == Some("1419") => {
            println!("[dump] {name}: the server does not let the test user create this object ({error}); skipped");
            false
        }
        Err(error) => panic!("{sql}\n{error}"),
    }
}

fn mysql_targets() -> Vec<common::Target> {
    common::targets().into_iter().filter(common::Target::is_mysql).collect()
}

const MYSQL_SOURCE: &str = "juiz_other";
const MYSQL_DESTINATION: &str = "juiz_test";
const MYSQL_TABLES: [&str; 4] = ["itest_dump_many", "itest_dump_parent", "itest_dump_values", "other_things"];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round_trips_mysql_databases() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let password = common::password();
    for server in mysql_targets() {
        let name = server.name;
        let source = connect_to(&server.configuration, MYSQL_SOURCE).await;
        let destination = connect_to(&server.configuration, MYSQL_DESTINATION).await;
        drop_mysql_objects(&source, "itest_dump", &[]).await;
        drop_mysql_objects(&destination, "itest_dump", &["other_things"]).await;

        for sql in [
            "CREATE TABLE itest_dump_parent (id INT PRIMARY KEY, name VARCHAR(50) NOT NULL, UNIQUE KEY itest_dump_parent_name (name)) DEFAULT CHARSET = utf8mb4",
            "CREATE TABLE itest_dump_values (
                id INT AUTO_INCREMENT PRIMARY KEY,
                parent_id INT NULL,
                c_text TEXT NULL, c_varchar VARCHAR(200) NULL, c_blob BLOB NULL, c_varbinary VARBINARY(16) NULL,
                c_bigint BIGINT NULL, c_ubigint BIGINT UNSIGNED NULL, c_decimal DECIMAL(30,10) NULL, c_double DOUBLE NULL, c_float FLOAT NULL,
                c_date DATE NULL, c_datetime DATETIME(6) NULL, c_timestamp TIMESTAMP(3) NULL, c_time TIME NULL, c_year YEAR NULL,
                c_json JSON NULL, c_bit BIT(10) NULL, c_bool TINYINT(1) NULL, c_enum ENUM('small','large','x''y') NULL, c_set SET('a','b','c') NULL,
                c_generated INT AS (parent_id * 2) VIRTUAL,
                KEY itest_dump_values_bigint (c_bigint),
                CONSTRAINT itest_dump_values_parent FOREIGN KEY (parent_id) REFERENCES itest_dump_parent (id)
            ) DEFAULT CHARSET = utf8mb4",
            "CREATE TABLE itest_dump_many (id INT PRIMARY KEY, payload VARCHAR(400)) DEFAULT CHARSET = utf8mb4",
            "INSERT INTO itest_dump_parent VALUES (1, 'alpha'), (2, 'beta'), (3, 'it''s gamma')",
            "INSERT INTO itest_dump_values (id, parent_id) VALUES (1, NULL)",
            "INSERT INTO itest_dump_values (id, parent_id, c_text, c_varchar, c_blob, c_varbinary, c_bigint, c_ubigint, c_decimal, c_double, c_float, c_date, c_datetime, c_timestamp, c_time, c_year, c_json, c_bit, c_bool, c_enum, c_set)
             VALUES (2, 1, '', '', X'', X'', 0, 0, 0, 0, 0, '1000-01-01', '1000-01-01 00:00:00', '1970-01-02 00:00:00', '-838:59:59', 1901, '{}', b'0', 0, 'small', '')",
            r#"INSERT INTO itest_dump_values (id, parent_id, c_text, c_varchar, c_blob, c_varbinary, c_bigint, c_ubigint, c_decimal, c_double, c_float, c_date, c_datetime, c_timestamp, c_time, c_year, c_json, c_bit, c_bool, c_enum, c_set)
             VALUES (3, 2, CONCAT('it''s "q" \\ back', CHAR(10 USING utf8mb4), 'line', CHAR(13 USING utf8mb4), CHAR(9 USING utf8mb4), CHAR(0 USING utf8mb4), CHAR(26 USING utf8mb4), ' 日本🦌'),
                     'x\'y\\z /* -- ; */', UNHEX('00FF275C0A0D1A80'), X'DEADBEEF', -9223372036854775808, 18446744073709551615,
                     12345678901234567890.0123456789, -1.7976931348623157e308, 3.14, '9999-12-31', '2026-11-28 12:34:56.789012',
                     '2038-01-19 03:14:07.999', '838:59:59', 2155, '{"a": "b\\"c", "n": [1, 2.5, null], "日本": true}', b'1010101010', 1, 'x''y', 'a,c')"#,
        ] {
            run(&source, sql).await;
        }
        for block in 0..5 {
            run(&source, &format!("INSERT INTO itest_dump_many SELECT n + {}, CONCAT(REPEAT('ab;''\\\\\"', 50), n) FROM juiz_test.numbers", block * 1000)).await;
        }
        run(&source, "CREATE VIEW itest_dump_view AS SELECT id, name FROM itest_dump_parent WHERE id > 1").await;
        run(&source, "CREATE VIEW itest_dump_a_view AS SELECT id FROM itest_dump_view").await;
        run(&source, "CREATE PROCEDURE itest_dump_proc(IN x INT) BEGIN SELECT x; SELECT x + 1; END").await;
        run(&source, "CREATE EVENT itest_dump_event ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM itest_dump_many WHERE id < 0").await;
        let has_function = run_if_permitted(&source, name, "CREATE FUNCTION itest_dump_func(x INT) RETURNS INT DETERMINISTIC RETURN x * 3").await;
        let has_trigger = run_if_permitted(&source, name, "CREATE TRIGGER itest_dump_trigger BEFORE INSERT ON itest_dump_parent FOR EACH ROW SET NEW.name = TRIM(NEW.name)").await;

        let directory = TemporaryDirectory::new();
        let file = directory.file("mysql.sql");
        let report = dump_to(&source, &target(DatabaseKind::MySql, MYSQL_SOURCE, None), &DumpSelection::everything(), &file).await;
        let dumped = std::fs::read(&file).unwrap();
        let dumped_text = String::from_utf8_lossy(&dumped);
        assert_eq!(report.bytes, dumped.len() as u64, "{name}");
        assert_eq!(report.tables, 4, "{name}");
        assert_eq!(report.rows, 3 + 3 + 5000 + 1 * column(&source, "SELECT COUNT(*) FROM other_things").await[0].parse::<u64>().unwrap(), "{name}");
        assert!(report.omissions.iter().any(|omission| omission.kind == "users and privileges"), "{name}");
        assert!(!password.is_empty() && !dumped_text.contains(&password), "{name}: the dump contains the password");
        assert!(dumped_text.contains("FOREIGN_KEY_CHECKS=0 */;") && dumped_text.contains("DELIMITER ;;"), "{name}");
        assert!(dumped_text.matches("INSERT INTO `itest_dump_many`").count() >= 2, "{name}: the INSERTs were not split");
        assert!(!dumped_text.contains("DEFINER="), "{name}");
        assert!(dumped_text.find("`itest_dump_view` AS").unwrap() < dumped_text.find("`itest_dump_a_view` AS").unwrap(), "{name}: views out of order");
        println!("[dump] {name}: {} bytes, {} rows", report.bytes, report.rows);

        let restored = restore_from(&destination, MYSQL_DESTINATION, &file).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(restored.statements > 20, "{name}: {restored:?}");
        for table in MYSQL_TABLES {
            let select = format!("SELECT * FROM `{table}` ORDER BY 1");
            assert_eq!(rows(&destination, &select).await, rows(&source, &select).await, "{name}: {table}");
        }
        assert_eq!(rows(&destination, "SELECT * FROM itest_dump_a_view ORDER BY 1").await, vec![vec![text("2")], vec![text("3")]], "{name}");
        let objects = |sql: &'static str| {
            let destination = destination.clone();
            async move { column(&destination, sql).await }
        };
        assert_eq!(objects("SELECT TABLE_NAME FROM information_schema.VIEWS WHERE TABLE_SCHEMA = 'juiz_test' AND TABLE_NAME LIKE 'itest\\_dump%' ORDER BY 1").await, ["itest_dump_a_view", "itest_dump_view"], "{name}");
        let mut routines = vec!["itest_dump_proc"];
        if has_function {
            routines.insert(0, "itest_dump_func");
            assert_eq!(rows(&destination, "SELECT itest_dump_func(4)").await, vec![vec![text("12")]], "{name}");
        }
        assert_eq!(objects("SELECT ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = 'juiz_test' AND ROUTINE_NAME LIKE 'itest\\_dump%' ORDER BY 1").await, routines, "{name}");
        assert_eq!(destination.execute("CALL itest_dump_proc(5)").await.unwrap().iter().filter(|result| result.has_result_set()).count(), 2, "{name}");
        let triggers = objects("SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = 'juiz_test' AND TRIGGER_NAME LIKE 'itest\\_dump%'").await;
        assert_eq!(triggers, if has_trigger { vec!["itest_dump_trigger".to_string()] } else { Vec::new() }, "{name}");
        assert_eq!(objects("SELECT EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA = 'juiz_test' AND EVENT_NAME LIKE 'itest\\_dump%'").await, ["itest_dump_event"], "{name}");
        assert_eq!(objects("SELECT CONSTRAINT_NAME FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = 'juiz_test' AND TABLE_NAME = 'itest_dump_values'").await, ["itest_dump_values_parent"], "{name}");
        assert_eq!(objects("SELECT DISTINCT INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = 'juiz_test' AND TABLE_NAME = 'itest_dump_values' AND INDEX_NAME = 'itest_dump_values_bigint'").await, ["itest_dump_values_bigint"], "{name}");
        assert_eq!(
            objects("SELECT EXTRA FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'juiz_test' AND TABLE_NAME = 'itest_dump_values' AND COLUMN_NAME = 'c_generated'").await,
            objects("SELECT EXTRA FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'juiz_other' AND TABLE_NAME = 'itest_dump_values' AND COLUMN_NAME = 'c_generated'").await,
            "{name}"
        );

        let schema_only = directory.file("schema.sql");
        dump_to(&source, &target(DatabaseKind::MySql, MYSQL_SOURCE, None), &DumpSelection::structure_only(), &schema_only).await;
        let schema_text = std::fs::read_to_string(&schema_only).unwrap();
        assert!(schema_text.contains("CREATE TABLE `itest_dump_values`") && !schema_text.contains("INSERT INTO"), "{name}");
        let data_only = directory.file("data.sql");
        dump_to(&source, &target(DatabaseKind::MySql, MYSQL_SOURCE, None), &DumpSelection::data_only(), &data_only).await;
        let data_text = String::from_utf8_lossy(&std::fs::read(&data_only).unwrap()).into_owned();
        assert!(!data_text.contains("CREATE TABLE") && !data_text.contains("CREATE VIEW") && data_text.contains("INSERT INTO `itest_dump_values`"), "{name}");
        run(&destination, "SET FOREIGN_KEY_CHECKS = 0").await;
        for table in MYSQL_TABLES {
            run(&destination, &format!("DELETE FROM `{table}`")).await;
        }
        run(&destination, "SET FOREIGN_KEY_CHECKS = 1").await;
        restore_from(&destination, MYSQL_DESTINATION, &data_only).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        let select = "SELECT * FROM itest_dump_values ORDER BY 1";
        assert_eq!(rows(&destination, select).await, rows(&source, select).await, "{name}: data only");

        let listed = dump::dumpable_tables_with(&source, &target(DatabaseKind::MySql, MYSQL_SOURCE, None)).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        let listed_names: Vec<&str> = listed.iter().filter(|table| table.name.starts_with("itest_dump")).map(|table| table.name.as_str()).collect();
        assert_eq!(listed_names, ["itest_dump_many", "itest_dump_parent", "itest_dump_values"], "{name}: views are not listed");
        assert!(listed.iter().all(|table| table.holds_rows), "{name}");

        let chosen = directory.file("chosen.sql");
        let selection = DumpSelection {
            table_structure: TableSet::Only(HashSet::from(["itest_dump_parent".to_string()])),
            table_data: TableSet::Only(HashSet::from(["itest_dump_many".to_string()])),
            object_structure: HashSet::from([DumpObjectKind::Triggers]),
            object_data: HashSet::new(),
        };
        let report = dump_to(&source, &target(DatabaseKind::MySql, MYSQL_SOURCE, None), &selection, &chosen).await;
        let chosen_text = String::from_utf8_lossy(&std::fs::read(&chosen).unwrap()).into_owned();
        assert_eq!((report.tables, report.rows), (2, 5000), "{name}");
        assert!(chosen_text.contains("CREATE TABLE `itest_dump_parent`") && !chosen_text.contains("INSERT INTO `itest_dump_parent`"), "{name}");
        assert!(chosen_text.contains("INSERT INTO `itest_dump_many`") && !chosen_text.contains("CREATE TABLE `itest_dump_many`"), "{name}");
        for left_out in ["itest_dump_values", "itest_dump_view", "itest_dump_proc", "itest_dump_func", "itest_dump_event", "other_things"] {
            assert!(!chosen_text.contains(left_out), "{name}: {left_out} was dumped");
        }
        assert_eq!(chosen_text.contains("DROP TRIGGER IF EXISTS `itest_dump_trigger`"), has_trigger, "{name}: the chosen table's trigger");

        drop_mysql_objects(&source, "itest_dump", &[]).await;
        drop_mysql_objects(&destination, "itest_dump", &["other_things"]).await;
        source.close().await.unwrap();
        destination.close().await.unwrap();
    }
}

const POSTGRES_SETUP: [&str; 27] = [
    "DROP SCHEMA IF EXISTS itest_dump CASCADE",
    "CREATE SCHEMA itest_dump",
    "COMMENT ON SCHEMA itest_dump IS 'Round trip; test'",
    "CREATE TYPE itest_dump.mood AS ENUM ('sad', 'ok', 'it''s happy')",
    "CREATE DOMAIN itest_dump.positive AS integer CHECK (VALUE > 0)",
    "CREATE TYPE itest_dump.pair AS (a integer, b text)",
    "CREATE SEQUENCE itest_dump.ticket_seq START 100",
    "CREATE FUNCTION itest_dump.touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.updated := 'yes'; RETURN NEW; END; $$",
    "CREATE FUNCTION itest_dump.double_it(x integer) RETURNS integer LANGUAGE sql IMMUTABLE AS $f$ SELECT x * 2 $f$",
    "CREATE TABLE itest_dump.parent (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text NOT NULL UNIQUE, updated text)",
    "CREATE TABLE itest_dump.\"Values\" (
        id bigserial PRIMARY KEY,
        parent_id integer REFERENCES itest_dump.parent (id),
        c_text text, c_bytea bytea, c_int integer, c_bigint bigint, c_numeric numeric, c_double double precision, c_real real,
        c_bool boolean, c_date date, c_ts timestamp, c_tstz timestamptz, c_interval interval, c_json json, c_jsonb jsonb,
        c_int_array integer[], c_text_array text[], c_mood itest_dump.mood, c_uuid uuid, c_inet inet, c_bits bit varying(16),
        c_positive itest_dump.positive, c_pair itest_dump.pair, c_ticket integer DEFAULT nextval('itest_dump.ticket_seq'),
        c_doubled integer GENERATED ALWAYS AS (c_int * 2) STORED,
        c_point point,
        CONSTRAINT values_int_check CHECK (c_int IS NULL OR c_int > -2147483648 OR c_int = -2147483648)
    )",
    "CREATE INDEX values_text_idx ON itest_dump.\"Values\" (lower(c_text))",
    "CREATE VIEW itest_dump.parent_names AS SELECT id, name FROM itest_dump.parent",
    "CREATE VIEW itest_dump.a_names AS SELECT name FROM itest_dump.parent_names WHERE id > 0",
    "CREATE TRIGGER parent_touch BEFORE INSERT OR UPDATE ON itest_dump.parent FOR EACH ROW EXECUTE FUNCTION itest_dump.touch()",
    "CREATE TABLE itest_dump.events (id integer NOT NULL, at date NOT NULL) PARTITION BY RANGE (at)",
    "CREATE TABLE itest_dump.events_2025 PARTITION OF itest_dump.events FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')",
    "CREATE TABLE itest_dump.events_2026 PARTITION OF itest_dump.events FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')",
    "CREATE INDEX events_at_idx ON itest_dump.events (at)",
    "ALTER TABLE itest_dump.events ADD PRIMARY KEY (id, at)",
    "COMMENT ON TABLE itest_dump.parent IS 'Parents, it''s documented'",
    "COMMENT ON COLUMN itest_dump.parent.name IS 'The name'",
    "COMMENT ON FUNCTION itest_dump.double_it(integer) IS 'Doubles'",
    "INSERT INTO itest_dump.parent (name) VALUES ('alpha'), ('beta'), ('it''s gamma')",
    "INSERT INTO itest_dump.\"Values\" (parent_id) VALUES (NULL)",
    r#"INSERT INTO itest_dump."Values" (parent_id, c_text, c_bytea, c_int, c_bigint, c_numeric, c_double, c_real, c_bool, c_date, c_ts, c_tstz, c_interval,
            c_json, c_jsonb, c_int_array, c_text_array, c_mood, c_uuid, c_inet, c_bits, c_positive, c_pair, c_point)
        VALUES (1, E'tab\there\nnew line\\back ''quote'' "dq" 日本🦌 \\. end\r', '\x00ff275c0a'::bytea, -1073741824, 9223372036854775807,
            12345678901234567890.0123456789, 'NaN', '-Infinity', true, 'infinity', '2026-11-28 12:34:56.789012', '2026-11-28 12:34:56+09',
            '1 year 2 mons 3 days 04:05:06.5', '{"a": "b\"c", "dup": 1, "dup": 2}', '{"k": [1, null, "x"]}', '{1,NULL,3}',
            '{"a b",NULL,"q\"uote",""}', 'it''s happy', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '192.168.0.1/24', B'101', 7,
            ROW(5, 'five; ok'), '(1.5,2)')"#,
    "INSERT INTO itest_dump.\"Values\" (parent_id, c_text, c_int) SELECT 2, 'row ' || n, n FROM generate_series(1, 3000) AS n",
];

const POSTGRES_TABLES: [&str; 5] = ["itest_dump.parent", "itest_dump.\"Values\"", "itest_dump.events", "itest_dump.events_2025", "itest_dump.events_2026"];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn round_trips_a_postgres_schema() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let configuration = common::postgres();
    let source = connect_to(&configuration, "juiz_test").await;
    for sql in POSTGRES_SETUP {
        run(&source, sql).await;
    }
    run(&source, "INSERT INTO itest_dump.events VALUES (1, '2025-06-01'), (2, '2026-06-01')").await;
    run(&source, "SELECT nextval('itest_dump.ticket_seq')").await;
    run(&source, "CREATE MATERIALIZED VIEW itest_dump.parent_count AS SELECT count(*) FROM itest_dump.parent").await;

    let directory = TemporaryDirectory::new();
    let file = directory.file("postgres.sql");
    let report = dump_to(&source, &target(DatabaseKind::PostgreSql, "juiz_test", Some("itest_dump")), &DumpSelection::everything(), &file).await;
    let dumped = std::fs::read_to_string(&file).unwrap();
    assert_eq!(report.tables, 4);
    assert_eq!(report.rows, 3 + 3002 + 2);
    assert!(report.omissions.iter().any(|omission| omission.kind == "materialized views" && omission.names == ["parent_count"]), "{:?}", report.omissions);
    assert!(dumped.contains("--   materialized views: parent_count"));
    assert!(dumped.contains("COPY itest_dump.\"Values\" (id, parent_id, c_text"), "the COPY lists every stored column");
    assert!(!dumped.contains("c_doubled) FROM stdin"), "generated columns are not copied");
    println!("[dump] PostgreSQL 18: {} bytes, {} rows", report.bytes, report.rows);

    let listed = dump::dumpable_tables_with(&source, &target(DatabaseKind::PostgreSql, "juiz_test", Some("itest_dump"))).await.unwrap_or_else(|error| panic!("{error}"));
    let mut listed: Vec<(String, bool)> = listed.into_iter().map(|table| (table.name, table.holds_rows)).collect();
    listed.sort();
    let expected: Vec<(String, bool)> = [("Values", true), ("events", false), ("events_2025", true), ("events_2026", true), ("parent", true)].iter().map(|(name, rows)| (name.to_string(), *rows)).collect();
    assert_eq!(listed, expected, "views and materialized views are not listed; partitioned tables hold no rows");

    let chosen = directory.file("chosen.sql");
    let selection = DumpSelection {
        table_structure: TableSet::Only(HashSet::from(["Values".to_string(), "events".to_string(), "events_2025".to_string()])),
        table_data: TableSet::Only(HashSet::from(["parent".to_string(), "events_2025".to_string()])),
        object_structure: HashSet::from([DumpObjectKind::Triggers]),
        object_data: HashSet::new(),
    };
    let chosen_report = dump_to(&source, &target(DatabaseKind::PostgreSql, "juiz_test", Some("itest_dump")), &selection, &chosen).await;
    let chosen_text = std::fs::read_to_string(&chosen).unwrap();
    assert_eq!((chosen_report.tables, chosen_report.rows), (3, 3 + 1));
    for present in [
        "CREATE TABLE itest_dump.\"Values\"",
        "CREATE TABLE itest_dump.events_2025 PARTITION OF itest_dump.events",
        "CREATE SEQUENCE itest_dump.\"Values_id_seq\"",
        "COPY itest_dump.parent ",
        "COPY itest_dump.events_2025 ",
        "setval('itest_dump.parent_id_seq'",
        "values_text_idx",
        "events_at_idx",
        "\"Values_parent_id_fkey\"",
        "COMMENT ON SCHEMA itest_dump",
    ] {
        assert!(chosen_text.contains(present), "{present} is missing");
    }
    for absent in [
        "CREATE TABLE itest_dump.parent",
        "CREATE TABLE itest_dump.events_2026",
        "COPY itest_dump.\"Values\"",
        "COPY itest_dump.events_2026",
        "setval('itest_dump.\"Values_id_seq\"'",
        "CREATE SEQUENCE itest_dump.ticket_seq",
        "setval('itest_dump.ticket_seq'",
        "CREATE TYPE",
        "CREATE DOMAIN",
        "CREATE VIEW",
        "CREATE FUNCTION",
        "CREATE OR REPLACE FUNCTION",
        "parent_touch",
        "COMMENT ON TABLE itest_dump.parent",
        "COMMENT ON FUNCTION",
    ] {
        assert!(!chosen_text.contains(absent), "{absent} was dumped");
    }

    let database = format!("juiz_itest_dump_{}", std::process::id());
    fresh_database(&source, &database).await;
    let destination = connect_to(&configuration, &database).await;
    let restored = restore_from(&destination, &database, &file).await.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(restored.copied_rows, report.rows);

    for table in POSTGRES_TABLES {
        let select = format!("SELECT * FROM {table} ORDER BY 1");
        assert_eq!(rows(&destination, &select).await, rows(&source, &select).await, "{table}");
    }
    for sql in [
        "SELECT viewname FROM pg_views WHERE schemaname = 'itest_dump' ORDER BY 1",
        "SELECT proname FROM pg_proc WHERE pronamespace = 'itest_dump'::regnamespace ORDER BY 1",
        "SELECT tgname FROM pg_trigger WHERE tgrelid = 'itest_dump.parent'::regclass AND NOT tgisinternal",
        "SELECT indexname || ' ' || indexdef FROM pg_indexes WHERE schemaname = 'itest_dump' ORDER BY 1",
        "SELECT conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint WHERE connamespace = 'itest_dump'::regnamespace AND contype IN ('p', 'u', 'c', 'f', 'x') ORDER BY 1",
        "SELECT t.typname || ' ' || t.typtype::text FROM pg_type t LEFT JOIN pg_class c ON c.oid = t.typrelid WHERE t.typnamespace = 'itest_dump'::regnamespace AND (t.typtype IN ('e', 'd') OR c.relkind = 'c') ORDER BY 1",
        "SELECT obj_description('itest_dump.parent'::regclass, 'pg_class') || ' / ' || col_description('itest_dump.parent'::regclass, 2) || ' / ' || obj_description('itest_dump'::regnamespace, 'pg_namespace')",
        "SELECT obj_description('itest_dump.double_it(integer)'::regprocedure, 'pg_proc')",
        "SELECT attname || attgenerated::text FROM pg_attribute WHERE attrelid = 'itest_dump.\"Values\"'::regclass AND attgenerated <> ''",
        "SELECT attname || attidentity::text FROM pg_attribute WHERE attrelid = 'itest_dump.parent'::regclass AND attidentity <> ''",
        "SELECT last_value || ' ' || is_called FROM itest_dump.ticket_seq",
        "SELECT last_value || ' ' || is_called FROM itest_dump.\"Values_id_seq\"",
        "SELECT pg_get_serial_sequence('itest_dump.\"Values\"', 'id')",
        "SELECT relname || ' ' || pg_get_expr(relpartbound, oid) FROM pg_class WHERE relispartition AND relnamespace = 'itest_dump'::regnamespace ORDER BY 1",
        "SELECT itest_dump.double_it(21)",
    ] {
        let expected = column(&source, sql).await;
        assert!(!expected.is_empty(), "{sql} found nothing in the source");
        assert_eq!(column(&destination, sql).await, expected, "{sql}");
    }
    assert_eq!(column(&destination, "SELECT count(*) FROM pg_matviews WHERE schemaname = 'itest_dump'").await, ["0"]);
    let next = "INSERT INTO itest_dump.parent (name) VALUES ('delta') RETURNING id, updated";
    assert_eq!(rows(&destination, next).await, rows(&source, next).await, "identity and trigger after the restore");

    destination.close().await.unwrap();
    run(&source, &format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)")).await;
    run(&source, "DROP SCHEMA itest_dump CASCADE").await;
    source.close().await.unwrap();
}

/// The test fixture `mysqldump.sql`, with a row of raw binary bytes the way mysqldump writes BLOBs without
/// `--hex-blob`, and on MariaDB the sandbox line and a trigger.
fn mysqldump_fixture(mariadb: bool) -> (Vec<u8>, Vec<u8>) {
    let mut photo: Vec<u8> = (0x80..=0xFF).collect();
    photo.extend_from_slice(&[0x00, b'\'', b'\\', b'\n', b'\r', 0x1A]);
    let mut written: Vec<u8> = (0x80..=0xFF).collect();
    written.extend_from_slice(b"\\0\\'\\\\\\n\\r\\Z");
    let mut file = Vec::new();
    if mariadb {
        file.extend_from_slice(b"/*M!999999\\- enable the sandbox mode */ \n");
    }
    file.extend_from_slice(&std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mysqldump.sql")).unwrap());
    file.extend_from_slice(b"\nLOCK TABLES `itest_fixture_customers` WRITE;\nINSERT INTO `itest_fixture_customers` VALUES (4,'Bin',NULL,_binary '");
    file.extend_from_slice(&written);
    file.extend_from_slice(b"',NULL);\nUNLOCK TABLES;\n");
    if mariadb {
        file.extend_from_slice(
            b"/*!50003 SET @saved_sql_mode       = @@sql_mode */ ;\n\
/*!50003 SET sql_mode              = 'STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION' */ ;\n\
DELIMITER ;;\n\
/*!50003 CREATE*/ /*!50017 DEFINER=`juiz`@`%`*/ /*!50003 TRIGGER `itest_fixture_orders_check` BEFORE INSERT ON `itest_fixture_orders` FOR EACH ROW BEGIN\n\
  IF NEW.amount < 0 THEN\n\
    SET NEW.amount = 0;\n\
  END IF;\n\
END */;;\n\
DELIMITER ;\n\
/*!50003 SET sql_mode              = @saved_sql_mode */ ;\n",
        );
    }
    (file, photo)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restores_files_written_by_mysqldump() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    for server in mysql_targets() {
        let name = server.name;
        let mariadb = name.starts_with("MariaDB");
        let connection = connect_to(&server.configuration, MYSQL_DESTINATION).await;
        drop_mysql_objects(&connection, "itest_fixture", &[]).await;
        let directory = TemporaryDirectory::new();
        let file = directory.file("mysqldump.sql");
        let (contents, photo) = mysqldump_fixture(mariadb);
        std::fs::write(&file, contents).unwrap();

        let report = restore_from(&connection, MYSQL_DESTINATION, &file).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(report.statements > 30, "{name}: {report:?}");
        assert_eq!(
            rows(&connection, "SELECT id, name, note, created_at FROM itest_fixture_customers WHERE id < 4 ORDER BY id").await,
            vec![
                vec![text("1"), text("Ann"), text("it's \"quoted\" \\path\nnext line"), text("2024-01-02 03:04:05")],
                vec![text("2"), text("Bob;Semi"), CellValue::Null, CellValue::Null],
                vec![text("3"), text("日本語🦌"), text("-- not a comment; /* nor this */ # nor this"), text("2025-12-31 23:59:59")],
            ],
            "{name}"
        );
        assert_eq!(rows(&connection, "SELECT photo FROM itest_fixture_customers WHERE id = 4").await, vec![vec![CellValue::Binary(photo)]], "{name}");
        assert_eq!(
            rows(&connection, "SELECT id, customer_id, amount, flags + 0 FROM itest_fixture_orders ORDER BY id").await,
            vec![
                vec![text("10"), text("1"), text("12.50"), text("10")],
                vec![text("11"), text("3"), text("-0.01"), CellValue::Null],
                vec![text("12"), text("2"), text("99999999.99"), text("0")],
            ],
            "{name}"
        );
        assert_eq!(rows(&connection, "SELECT id, name FROM itest_fixture_names ORDER BY id LIMIT 1").await, vec![vec![text("1"), text("Ann")]], "{name}");
        run(&connection, "CALL itest_fixture_count(@total)").await;
        assert_eq!(rows(&connection, "SELECT @total").await, vec![vec![text("4")]], "{name}");
        assert_eq!(
            column(&connection, "SELECT CONSTRAINT_NAME FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = 'juiz_test' AND TABLE_NAME = 'itest_fixture_orders'").await,
            ["itest_fixture_orders_customer"],
            "{name}"
        );
        if mariadb {
            run(&connection, "INSERT INTO itest_fixture_orders VALUES (13, 1, -5, NULL)").await;
            assert_eq!(rows(&connection, "SELECT amount FROM itest_fixture_orders WHERE id = 13").await, vec![vec![text("0.00")]], "{name}: trigger");
        }
        drop_mysql_objects(&connection, "itest_fixture", &[]).await;

        let elsewhere = directory.file("elsewhere.sql");
        std::fs::write(
            &elsewhere,
            format!("CREATE DATABASE IF NOT EXISTS `{MYSQL_DESTINATION}`;\nUSE `{MYSQL_DESTINATION}`;\nCREATE TABLE itest_use_probe (id int);\n\nUSE mysql;\nSELECT 1;\n"),
        )
        .unwrap();
        let error = restore_from(&connection, MYSQL_DESTINATION, &elsewhere).await.unwrap_err();
        assert_eq!(error, DumpError::OtherDatabase { line: 5, statement: "USE mysql".into() }, "{name}");
        assert_eq!(column(&connection, "SELECT count(*) FROM information_schema.TABLES WHERE TABLE_NAME = 'itest_use_probe'").await, ["0"], "{name}: a statement ran");
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restores_files_written_by_pg_dump() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let configuration = common::postgres();
    let admin = connect_to(&configuration, "juiz_test").await;
    let database = format!("juiz_itest_fixture_{}", std::process::id());
    fresh_database(&admin, &database).await;
    let connection = connect_to(&configuration, &database).await;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pg_dump.sql");

    let report = restore_from(&connection, &database, &fixture).await.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(report.copied_rows, 5);
    assert_eq!(
        rows(&connection, "SELECT id, name, note, status, tags, payload FROM itest_fixture.items ORDER BY id").await,
        vec![
            vec![text("1"), text("Ann"), text("tab\there and new\nline"), text("new"), text("{a,\"b c\"}"), text("\\x00ff27")],
            vec![text("2"), text("Bob; Semi"), CellValue::Null, text("it's done"), CellValue::Null, CellValue::Null],
            vec![text("3"), text("日本語🦌"), text("back\\slash \\. not the end"), text("new"), text("{}"), text("\\x")],
        ]
    );
    assert_eq!(rows(&connection, "SELECT body FROM itest_fixture.notes ORDER BY id").await, vec![vec![text("first")], vec![text("-- not a comment; really")]]);
    assert_eq!(rows(&connection, "INSERT INTO itest_fixture.items (name) VALUES ('Dan') RETURNING id, note").await, vec![vec![text("4"), text("it's $ fine; ok")]]);
    assert_eq!(rows(&connection, "SELECT obj_description('itest_fixture.items'::regclass, 'pg_class')").await, vec![vec![text("Items; with a semicolon")]]);
    assert_eq!(column(&connection, "SELECT conname FROM pg_constraint WHERE conrelid = 'itest_fixture.notes'::regclass AND contype = 'f'").await, ["notes_item_id_fkey"]);
    assert_eq!(column(&connection, "SELECT name FROM itest_fixture.item_names ORDER BY id LIMIT 1").await, ["Ann"]);

    let directory = TemporaryDirectory::new();
    let elsewhere = directory.file("connect.sql");
    std::fs::write(&elsewhere, "CREATE TABLE public.itest_connect_probe (id integer);\n\n\\connect other_database\nSELECT 1;\n").unwrap();
    let error = restore_from(&connection, &database, &elsewhere).await.unwrap_err();
    assert_eq!(error, DumpError::UnsupportedCommand { line: 3, command: "\\connect other_database".into() });
    assert_eq!(column(&connection, "SELECT count(*) FROM pg_class WHERE relname = 'itest_connect_probe'").await, ["0"], "the restore was not rolled back");

    connection.close().await.unwrap();
    run(&admin, &format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)")).await;
    admin.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restores_tables_whose_names_hold_line_breaks() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let directory = TemporaryDirectory::new();
    let odd = "itest_lines\nTHIS IS NOT SQL;\r\nNOR THIS;\r-- x";
    for server in common::targets() {
        let name = server.name;
        let connection = server.connect().await;
        let dialect = connection.dialect();
        let (schema, quoted) = if server.is_mysql() {
            (None, dialect.quote_identifier(odd))
        } else {
            run(&connection, "DROP SCHEMA IF EXISTS itest_lines CASCADE").await;
            run(&connection, "CREATE SCHEMA itest_lines").await;
            (Some("itest_lines"), format!("itest_lines.{}", dialect.quote_identifier(odd)))
        };
        run(&connection, &format!("DROP TABLE IF EXISTS {quoted}")).await;
        run(&connection, &format!("CREATE TABLE {quoted} (id INT)")).await;
        run(&connection, &format!("INSERT INTO {quoted} VALUES (1), (2)")).await;
        let selection = DumpSelection { table_structure: TableSet::Only(HashSet::from([odd.to_string()])), ..DumpSelection::structure_only() };
        let selection = DumpSelection { table_data: selection.table_structure.clone(), object_structure: HashSet::new(), ..selection };
        let file = directory.file(&format!("{}.sql", uuid::Uuid::new_v4()));

        let source = server.connect().await;
        let report = dump_to(&source, &target(server.configuration.kind, "juiz_test", schema), &selection, &file).await;
        source.close().await.unwrap();
        assert_eq!((report.tables, report.rows), (1, 2), "{name}");

        run(&connection, &format!("DROP TABLE {quoted}")).await;
        let restoring = server.connect().await;
        let restored = restore_from(&restoring, "juiz_test", &file).await;
        restoring.close().await.unwrap();
        let count = connection.query_rows(&format!("SELECT count(*) FROM {quoted}")).await;

        run(&connection, &format!("DROP TABLE IF EXISTS {quoted}")).await;
        if !server.is_mysql() {
            run(&connection, "DROP SCHEMA IF EXISTS itest_lines CASCADE").await;
        }
        connection.close().await.unwrap();
        restored.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(count.unwrap(), vec![vec![text("2")]], "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reports_the_failing_line() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let directory = TemporaryDirectory::new();
    let file = directory.file("failing.sql");
    std::fs::write(&file, "CREATE TABLE itest_error_probe (id INT);\nINSERT INTO itest_error_probe VALUES (1);\n\n-- next\nTHIS IS\n  NOT SQL;\nINSERT INTO itest_error_probe VALUES (2);\n").unwrap();
    for server in common::targets() {
        let name = server.name;
        let connection = server.connect().await;
        run(&connection, "DROP TABLE IF EXISTS itest_error_probe").await;
        let error = restore_from(&connection, "juiz_test", &file).await.unwrap_err();
        let DumpError::Statement { line, statement, .. } = &error else {
            panic!("{name}: expected a statement error, got {error:?}");
        };
        assert_eq!((*line, statement.as_str()), (5, "THIS IS NOT SQL"), "{name}");
        assert!(error.to_string().starts_with("Line 5: "), "{name}: {error}");
        let left = connection.query_rows("SELECT count(*) FROM itest_error_probe").await;
        if server.is_mysql() {
            assert_eq!(left.unwrap(), vec![vec![text("1")]], "{name}: MySQL keeps what ran before the error");
        } else {
            assert!(left.is_err(), "{name}: PostgreSQL rolls the whole restore back");
        }
        run(&connection, "DROP TABLE IF EXISTS itest_error_probe").await;
        connection.close().await.unwrap();
    }
}

/// The bytes the server has received on `connection`'s session, counting four bytes of header per packet.
async fn bytes_received(connection: &Connection) -> u64 {
    rows(connection, "SHOW SESSION STATUS LIKE 'Bytes_received'").await[0][1].text().unwrap().parse().unwrap()
}

/// A script in the style of `mysqldump --skip-extended-insert` that creates `table` and inserts one row per
/// statement: the id `index + 1` and the note at `index` of `notes`.
fn one_row_inserts(table: &str, notes: &[Option<String>]) -> String {
    let mut script = format!(
        "CREATE TABLE `{table}` (`id` int NOT NULL, `note` text, PRIMARY KEY (`id`)) DEFAULT CHARSET=utf8mb4;\nLOCK TABLES `{table}` WRITE;\n/*!40000 ALTER TABLE `{table}` DISABLE KEYS */;\n"
    );
    for (index, note) in notes.iter().enumerate() {
        let value = match note {
            Some(note) => format!("'{}'", note.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', "\\n")),
            None => "NULL".to_string(),
        };
        script.push_str(&format!("INSERT INTO `{table}` VALUES ({},{value});\n", index + 1));
    }
    script.push_str(&format!("/*!40000 ALTER TABLE `{table}` ENABLE KEYS */;\nUNLOCK TABLES;\n"));
    script
}

/// Statements a MySQL restore sends one per request between INSERTs it sends together: SET, SELECT, CALL, a
/// procedure defined under `DELIMITER ;;`, and two INSERTs that `;;` ends as one statement. The last statement has
/// no delimiter.
const MIXED_SCRIPT: &str = "\
CREATE TABLE itest_batch_mixed (id INT PRIMARY KEY, note VARCHAR(100));
SET @counter = 0;
INSERT INTO itest_batch_mixed VALUES (1, 'a;b');
INSERT INTO itest_batch_mixed VALUES (2, 'it''s');
SELECT COUNT(*) FROM itest_batch_mixed;
INSERT INTO itest_batch_mixed VALUES (3, @counter);
DELIMITER ;;
CREATE PROCEDURE itest_batch_proc() BEGIN SELECT 1; SET @counter = @counter + 1; INSERT INTO itest_batch_mixed VALUES (100 + @counter, 'proc'); END;;
INSERT INTO itest_batch_mixed VALUES (4, 'one'); INSERT INTO itest_batch_mixed VALUES (5, 'statement');;
DELIMITER ;
CALL itest_batch_proc();
INSERT INTO itest_batch_mixed VALUES (6, @counter);
REPLACE INTO itest_batch_mixed VALUES (6, CONCAT('replaced ', @counter));
CALL itest_batch_proc();
SET @counter = @counter + 10;
INSERT INTO itest_batch_mixed VALUES (7, @counter);
INSERT INTO itest_batch_mixed VALUES (8, 'last')
";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restores_one_row_inserts_sent_together() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let notes: Vec<Option<String>> = (1..=3000u32)
        .map(|id| match id % 5 {
            0 => None,
            1 => Some(format!("plain {id}")),
            2 => Some(format!("semi;colon {id}; -- not a comment")),
            3 => Some(format!("it's \"quoted\" \\ back\nnew line {id}")),
            _ => Some(format!("日本語🦌 {id} /* not a comment */ #")),
        })
        .collect();
    let directory = TemporaryDirectory::new();
    let file = directory.file("one_row.sql");
    let script = one_row_inserts("itest_batch_rows", &notes);
    std::fs::write(&file, &script).unwrap();
    let mixed = directory.file("mixed.sql");
    std::fs::write(&mixed, MIXED_SCRIPT).unwrap();
    let expected: Vec<Vec<CellValue>> =
        notes.iter().enumerate().map(|(index, note)| vec![text(&(index + 1).to_string()), note.as_deref().map_or(CellValue::Null, text)]).collect();
    for server in mysql_targets() {
        let name = server.name;
        let connection = server.connect().await;
        drop_mysql_objects(&connection, "itest_batch", &[]).await;

        let before = bytes_received(&connection).await;
        let report = restore_from(&connection, MYSQL_DESTINATION, &file).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        let received = bytes_received(&connection).await - before;
        assert_eq!(report.statements, 3000 + 5, "{name}");
        assert!(received < script.len() as u64, "{name}: {received} bytes for a {} byte script, so the INSERTs were sent one per request", script.len());
        assert_eq!(rows(&connection, "SELECT id, note FROM itest_batch_rows ORDER BY id").await, expected, "{name}");

        let report = restore_from(&connection, MYSQL_DESTINATION, &mixed).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(report.statements, 15, "{name}");
        assert_eq!(
            rows(&connection, "SELECT id, note FROM itest_batch_mixed ORDER BY id").await,
            [("1", "a;b"), ("2", "it's"), ("3", "0"), ("4", "one"), ("5", "statement"), ("6", "replaced 1"), ("7", "12"), ("8", "last"), ("101", "proc"), ("102", "proc")]
                .map(|(id, note)| vec![text(id), text(note)]),
            "{name}"
        );
        drop_mysql_objects(&connection, "itest_batch", &[]).await;
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stops_at_the_failing_statement_of_inserts_sent_together() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let directory = TemporaryDirectory::new();
    let failing = directory.file("failing_insert.sql");
    std::fs::write(&failing, "CREATE TABLE itest_batch_probe (id INT PRIMARY KEY);\nINSERT INTO itest_batch_probe VALUES (1);\nINSERT INTO itest_batch_probe VALUES (2);\nINSERT INTO itest_batch_probe VALUES (2);\nINSERT INTO itest_batch_probe VALUES (3);\n").unwrap();
    let mut longer = String::from("CREATE TABLE itest_batch_probe (id INT PRIMARY KEY);\n");
    for id in 1..=500 {
        longer.push_str(&format!("INSERT INTO itest_batch_probe VALUES ({id});\n"));
        if id == 300 {
            longer.push_str("INSERT INTO itest_batch_probe VALUES (250);\n");
        }
    }
    let failing_later = directory.file("failing_later.sql");
    std::fs::write(&failing_later, &longer).unwrap();
    let managed = directory.file("managed.sql");
    std::fs::write(&managed, "CREATE TABLE itest_batch_probe (id INT PRIMARY KEY);\nSTART TRANSACTION;\nINSERT INTO itest_batch_probe VALUES (10);\nROLLBACK;\nINSERT INTO itest_batch_probe VALUES (11);\n").unwrap();
    for server in mysql_targets() {
        let name = server.name;
        let connection = server.connect().await;
        let observer = server.connect().await;
        run(&connection, "DROP TABLE IF EXISTS itest_batch_probe").await;
        let error = restore_from(&connection, "juiz_test", &failing).await.unwrap_err();
        assert!(matches!(&error, DumpError::Statement { line: 4, .. }), "{name}: {error:?}");
        assert_eq!(column(&connection, "SELECT id FROM itest_batch_probe ORDER BY id").await, ["1", "2"], "{name}: the INSERTs before the failure were not kept");
        assert_eq!(column(&connection, "SELECT @@autocommit").await, ["1"], "{name}");

        run(&connection, "DROP TABLE IF EXISTS itest_batch_probe").await;
        let before = bytes_received(&connection).await;
        let error = restore_from(&connection, "juiz_test", &failing_later).await.unwrap_err();
        let received = bytes_received(&connection).await - before;
        let DumpError::Statement { line, statement, error: cause } = &error else {
            panic!("{name}: expected a statement error, got {error:?}");
        };
        assert_eq!((*line, statement.as_str(), cause.code.as_deref()), (302, "INSERT INTO itest_batch_probe VALUES (250)", Some("1062")), "{name}: {error}");
        assert!(error.to_string().starts_with("Line 302: ") && error.to_string().contains("Duplicate entry '250'"), "{name}: {error}");
        assert!(received < longer.len() as u64, "{name}: {received} bytes for a {} byte script, so the INSERTs were sent one per request", longer.len());
        assert_eq!(
            rows(&observer, "SELECT COUNT(*), MIN(id), MAX(id) FROM itest_batch_probe").await,
            vec![vec![text("300"), text("1"), text("300")]],
            "{name}: another session sees the rows before the failure and none after it"
        );
        assert_eq!(column(&connection, "SELECT @@autocommit").await, ["1"], "{name}");

        run(&connection, "DROP TABLE IF EXISTS itest_batch_probe").await;
        restore_from(&connection, "juiz_test", &managed).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(column(&connection, "SELECT id FROM itest_batch_probe ORDER BY id").await, ["11"], "{name}: the script's own transaction was not honoured");
        assert_eq!(column(&connection, "SELECT @@autocommit").await, ["1"], "{name}");
        run(&connection, "DROP TABLE IF EXISTS itest_batch_probe").await;
        observer.close().await.unwrap();
        connection.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_mysql_restore_stops_inserts_sent_together() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let directory = TemporaryDirectory::new();
    let file = directory.file("cancelled.sql");
    let notes: Vec<Option<String>> = (1..=200_000u32).map(|id| Some(format!("row {id}"))).collect();
    std::fs::write(&file, one_row_inserts("itest_batch_cancel", &notes)).unwrap();
    for server in mysql_targets() {
        let name = server.name;
        let connection = server.connect().await;
        drop_mysql_objects(&connection, "itest_batch", &[]).await;
        let cancel = CancelToken::new();
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            stopper.cancel();
        });
        let started = Instant::now();
        let outcome = dump::restore_with(&connection, MYSQL_DESTINATION, &file, &TransferProgress::new(), &cancel).await;
        assert_eq!(outcome, Err(DumpError::Cancelled), "{name}");
        assert!(started.elapsed() < Duration::from_secs(10), "{name}");
        run(&connection, "UNLOCK TABLES").await;
        let kept = column(&connection, "SELECT COUNT(*) FROM itest_batch_cancel").await[0].parse::<u64>().unwrap();
        println!("[cancel] {name}: {kept} rows kept, the connection answered after {:?}", started.elapsed());
        assert!(kept > 0 && kept < 200_000, "{name}: {kept} rows");
        drop_mysql_objects(&connection, "itest_batch", &[]).await;
        connection.close().await.unwrap();
    }
}

#[tokio::test]
async fn refuses_archives_and_compressed_files() {
    let directory = TemporaryDirectory::new();
    let archive = directory.file("shop.dump");
    std::fs::write(&archive, b"PGDMP\x01\x10\x00\x04\x08").unwrap();
    assert_eq!(dump::check_restore_file(&archive), Err(DumpError::UnsupportedFile(UnsupportedFile::PostgresArchive)));
    let compressed = directory.file("shop.sql.gz");
    std::fs::write(&compressed, [0x1F, 0x8B, 0x08, 0x00]).unwrap();
    assert_eq!(dump::check_restore_file(&compressed), Err(DumpError::UnsupportedFile(UnsupportedFile::Compressed)));
    let plain = directory.file("shop.sql");
    std::fs::write(&plain, "SELECT 1;\n").unwrap();
    assert_eq!(dump::check_restore_file(&plain), Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_stops_dumps_and_restores() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let configuration = common::postgres();
    let connection = connect_to(&configuration, "juiz_test").await;
    run(&connection, "DROP SCHEMA IF EXISTS itest_cancel CASCADE").await;
    run(&connection, "CREATE SCHEMA itest_cancel").await;
    run(&connection, "CREATE TABLE itest_cancel.big AS SELECT n AS id, repeat('x', 100) AS note FROM generate_series(1, 1000000) AS n").await;
    let directory = TemporaryDirectory::new();
    let file = directory.file("cancelled.sql");
    let cancel = CancelToken::new();
    let stopper = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        stopper.cancel();
    });
    let dumper = connect_to(&configuration, "juiz_test").await;
    let started = Instant::now();
    let outcome = dump::dump_with(&dumper, &target(DatabaseKind::PostgreSql, "juiz_test", Some("itest_cancel")), &DumpSelection::everything(), &file, &TransferProgress::new(), &cancel).await;
    assert_eq!(outcome, Err(DumpError::Cancelled));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!file.exists(), "a cancelled dump left its file");
    assert_eq!(rows(&dumper, "SELECT 1").await, vec![vec![text("1")]], "the dump's connection is still usable");
    dumper.close().await.unwrap();
    run(&connection, "DROP SCHEMA itest_cancel CASCADE").await;

    let script = directory.file("big.sql");
    let mut contents = String::from("CREATE TABLE public.itest_cancel_probe (id integer, note text);\nCOPY public.itest_cancel_probe (id, note) FROM stdin;\n");
    for row in 0..1_500_000 {
        contents.push_str(&format!("{row}\tsome text for the row\n"));
    }
    contents.push_str("\\.\n");
    std::fs::write(&script, contents).unwrap();
    let cancel = CancelToken::new();
    let stopper = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        stopper.cancel();
    });
    let progress = TransferProgress::new();
    let outcome = dump::restore_with(&connection, "juiz_test", &script, &progress, &cancel).await;
    assert_eq!(outcome, Err(DumpError::Cancelled));
    assert!(progress.snapshot().total_bytes > 0);
    assert_eq!(column(&connection, "SELECT count(*) FROM pg_class WHERE relname = 'itest_cancel_probe'").await, ["0"], "the cancelled restore was not rolled back");
    connection.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dumps_and_restores_through_an_ssh_tunnel() {
    if !common::enabled() {
        return;
    }
    let _serial = common::serial().await;
    let password = common::password();
    let known_hosts = TemporaryKnownHosts::new();
    let factory = SessionFactory::new(known_hosts.ssh_options());
    let servers = common::ssh_targets();
    factory.trust(&factory.probe_host_key(&common::ssh_profile(&servers[0])).await.unwrap()).unwrap();
    for server in servers {
        let name = server.name;
        let profile = common::ssh_profile(&server);
        let session = factory.open(&profile, Some(password.clone()), None).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(session.tunnel_port().is_some(), "{name}");

        let directory = TemporaryDirectory::new();
        let file = directory.file("tunnel.sql");
        let schema = (server.kind == DatabaseKind::PostgreSql).then_some("public");
        let dump_target = target(server.kind, "juiz_test", schema);
        let progress = TransferProgress::new();
        let report = dump::dump(&session, Some(password.clone()), &dump_target, &DumpSelection::everything(), &file, &progress, &CancelToken::new())
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(report.tables >= 5 && report.rows > 1000, "{name}: {report:?}");
        assert_eq!(progress.snapshot().bytes, report.bytes, "{name}");

        if server.kind == DatabaseKind::PostgreSql {
            let configuration = common::postgres();
            let admin = connect_to(&configuration, "juiz_test").await;
            let database = format!("juiz_itest_tunnel_{}", std::process::id());
            fresh_database(&admin, &database).await;
            let restore_target = target(DatabaseKind::PostgreSql, &database, None);
            let restored = dump::restore(&session, Some(password.clone()), &restore_target, &file, &TransferProgress::new(), &CancelToken::new())
                .await
                .unwrap_or_else(|error| panic!("{name}: restoring the fixture schema: {error}"));
            assert_eq!(restored.copied_rows, report.rows, "{name}");
            let copy = connect_to(&configuration, &database).await;
            let tables = "SELECT relname FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r', 'p', 'v') ORDER BY 1";
            assert_eq!(column(&copy, tables).await, column(&admin, tables).await, "{name}");
            for table in column(&admin, "SELECT format('%I', relname) FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relkind = 'r' ORDER BY 1").await {
                let count = format!("SELECT count(*) FROM public.{table}");
                assert_eq!(column(&copy, &count).await, column(&admin, &count).await, "{name}: {table}");
            }
            copy.close().await.unwrap();
            run(&admin, &format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)")).await;
            admin.close().await.unwrap();
        } else {
            let script = directory.file("probe.sql");
            std::fs::write(&script, "DROP TABLE IF EXISTS itest_tunnel_probe;\nCREATE TABLE itest_tunnel_probe (id INT);\nINSERT INTO itest_tunnel_probe VALUES (7);\n").unwrap();
            dump::restore(&session, Some(password.clone()), &target(server.kind, "juiz_test", None), &script, &TransferProgress::new(), &CancelToken::new())
                .await
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(rows(session.connection(), "SELECT id FROM itest_tunnel_probe").await, vec![vec![text("7")]], "{name}");
            run(session.connection(), "DROP TABLE itest_tunnel_probe").await;
        }

        let wrong = dump::dump(&session, Some("definitely-wrong".into()), &dump_target, &DumpSelection::structure_only(), &directory.file("wrong.sql"), &TransferProgress::new(), &CancelToken::new()).await;
        assert!(matches!(&wrong, Err(DumpError::Database(error)) if error.to_string().to_lowercase().contains("password") || error.to_string().contains("denied")), "{name}: {wrong:?}");
        assert!(!directory.file("wrong.sql").exists(), "{name}");
        session.close().await;
    }
}

/// Times a dump and a restore of a million rows on each server. Run with `JUIZ_DUMP_SPEED=1` and `--release`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn measures_dump_and_restore_speed() {
    if !common::enabled() || std::env::var("JUIZ_DUMP_SPEED").as_deref() != Ok("1") {
        return;
    }
    let _serial = common::serial().await;
    let directory = TemporaryDirectory::new();
    for server in common::targets() {
        let name = server.name;
        let file = directory.file("speed.sql");
        let (source, destination, dump_target, database) = if server.is_mysql() {
            let source = connect_to(&server.configuration, MYSQL_SOURCE).await;
            let destination = connect_to(&server.configuration, MYSQL_DESTINATION).await;
            drop_mysql_objects(&source, "itest_speed", &[]).await;
            drop_mysql_objects(&destination, "itest_speed", &["other_things"]).await;
            run(&source, "CREATE TABLE itest_speed (id INT PRIMARY KEY, name VARCHAR(40), amount DECIMAL(12,2), created DATETIME, note VARCHAR(100)) DEFAULT CHARSET = utf8mb4").await;
            run(
                &source,
                "INSERT INTO itest_speed SELECT a.n * 1000 + b.n, CONCAT('name-', a.n, '-', b.n), (a.n * 1000 + b.n) / 100, '2026-01-01' + INTERVAL (a.n * 1000 + b.n) SECOND, REPEAT('note ', 10) FROM juiz_test.numbers a, juiz_test.numbers b",
            )
            .await;
            (source, destination, target(DatabaseKind::MySql, MYSQL_SOURCE, None), MYSQL_DESTINATION.to_string())
        } else {
            let source = connect_to(&server.configuration, "juiz_test").await;
            run(&source, "DROP SCHEMA IF EXISTS itest_speed CASCADE").await;
            run(&source, "CREATE SCHEMA itest_speed").await;
            run(&source, "CREATE TABLE itest_speed.rows (id integer PRIMARY KEY, name varchar(40), amount numeric(12,2), created timestamp, note varchar(100))").await;
            run(
                &source,
                "INSERT INTO itest_speed.rows SELECT n, 'name-' || n, n / 100.0, '2026-01-01'::timestamp + n * interval '1 second', repeat('note ', 10) FROM generate_series(0, 999999) AS n",
            )
            .await;
            let database = format!("juiz_itest_speed_{}", std::process::id());
            fresh_database(&source, &database).await;
            let destination = connect_to(&server.configuration, &database).await;
            (source, destination, target(DatabaseKind::PostgreSql, "juiz_test", Some("itest_speed")), database)
        };

        let started = Instant::now();
        let report = dump_to(&source, &dump_target, &DumpSelection::everything(), &file).await;
        let dumped_in = started.elapsed();
        let started = Instant::now();
        let restored = restore_from(&destination, &database, &file).await.unwrap_or_else(|error| panic!("{name}: {error}"));
        let restored_in = started.elapsed();
        let megabytes = report.bytes as f64 / 1_000_000.0;
        println!(
            "[speed] {name}: {} rows, {megabytes:.1} MB; dump {:.2} s ({:.1} MB/s); restore {:.2} s ({:.1} MB/s, {} statements)",
            report.rows,
            dumped_in.as_secs_f64(),
            megabytes / dumped_in.as_secs_f64(),
            restored_in.as_secs_f64(),
            megabytes / restored_in.as_secs_f64(),
            restored.statements
        );
        assert!(report.rows >= 1_000_000, "{name}");

        if server.is_mysql() {
            assert_eq!(column(&destination, "SELECT COUNT(*) FROM itest_speed").await, ["1000000"], "{name}");
            drop_mysql_objects(&source, "itest_speed", &[]).await;
            drop_mysql_objects(&destination, "itest_speed", &["other_things"]).await;
            destination.close().await.unwrap();
        } else {
            assert_eq!(column(&destination, "SELECT count(*) FROM itest_speed.rows").await, ["1000000"], "{name}");
            destination.close().await.unwrap();
            run(&source, &format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)")).await;
            run(&source, "DROP SCHEMA itest_speed CASCADE").await;
        }
        source.close().await.unwrap();
    }
}

/// Times restoring 20,000 one-row INSERT statements on MySQL and MariaDB, sent one per request (split at `;;`,
/// which keeps a restore from sending statements together) and sent together. Run with `JUIZ_DUMP_SPEED=1`
/// and `--release`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn measures_one_row_insert_restore_speed() {
    if !common::enabled() || std::env::var("JUIZ_DUMP_SPEED").as_deref() != Ok("1") {
        return;
    }
    let _serial = common::serial().await;
    let directory = TemporaryDirectory::new();
    let notes: Vec<Option<String>> = (1..=20_000u32).map(|id| Some(format!("name-{id} {}", "note ".repeat(10)))).collect();
    let together = one_row_inserts("itest_speed_rows", &notes);
    let alone = format!("DELIMITER ;;\n{}", together.replace(";\n", ";;\n"));
    for server in mysql_targets() {
        let name = server.name;
        let connection = connect_to(&server.configuration, MYSQL_DESTINATION).await;
        for (label, script) in [("one per request", &alone), ("sent together", &together)] {
            drop_mysql_objects(&connection, "itest_speed", &[]).await;
            let file = directory.file("one_row_speed.sql");
            std::fs::write(&file, script).unwrap();
            let started = Instant::now();
            let restored = restore_from(&connection, MYSQL_DESTINATION, &file).await.unwrap_or_else(|error| panic!("{name}: {error}"));
            let elapsed = started.elapsed();
            assert_eq!(column(&connection, "SELECT COUNT(*) FROM itest_speed_rows").await, ["20000"], "{name}: {label}");
            println!("[speed] {name}: 20000 one-row INSERTs {label}: {:.2} s ({} statements)", elapsed.as_secs_f64(), restored.statements);
        }
        drop_mysql_objects(&connection, "itest_speed", &[]).await;
        connection.close().await.unwrap();
    }
}
