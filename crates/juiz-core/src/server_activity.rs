//! Lists the server's connections and stops their queries.

use crate::{CellValue, DatabaseKind};

/// One client connection on the server, as `SHOW PROCESSLIST` or `pg_stat_activity` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerProcess {
    pub id: i64,
    pub user: String,
    pub host: String,
    pub database: String,
    /// MySQL's command (`Query`, `Sleep`, …) or PostgreSQL's state (`active`, `idle`, …).
    pub command: String,
    /// Seconds in the current state or statement.
    pub seconds: Option<i64>,
    /// MySQL's state or PostgreSQL's wait event.
    pub state: String,
    pub query: String,
}

impl ServerProcess {
    /// Whether the connection is doing nothing right now.
    pub fn is_idle(&self) -> bool {
        let value = self.command.to_lowercase();
        value == "sleep" || value == "idle"
    }
}

/// The query that lists client connections, longest-running first.
pub fn list_sql(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::MySql => "SELECT ID, USER, HOST, DB, COMMAND, TIME, STATE, INFO\nFROM information_schema.PROCESSLIST\nORDER BY TIME DESC, ID",
        DatabaseKind::PostgreSql => concat!(
            "SELECT pid, usename, COALESCE(client_addr::text, ''), datname, state,\n",
            "       EXTRACT(EPOCH FROM (now() - COALESCE(query_start, backend_start)))::bigint,\n",
            "       COALESCE(wait_event, ''), query\n",
            "FROM pg_stat_activity\n",
            "WHERE backend_type = 'client backend'\n",
            "ORDER BY 6 DESC NULLS LAST, pid",
        ),
    }
}

/// The query that returns the id of the connection running it.
pub fn own_id_sql(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::MySql => "SELECT CONNECTION_ID()",
        DatabaseKind::PostgreSql => "SELECT pg_backend_pid()",
    }
}

/// Reads rows of [`list_sql`]; rows without eight columns or a numeric id are skipped.
pub fn processes(rows: &[Vec<CellValue>]) -> Vec<ServerProcess> {
    rows.iter()
        .filter(|row| row.len() == 8)
        .filter_map(|row| {
            let id = row[0].text()?.parse::<i64>().ok()?;
            Some(ServerProcess {
                id,
                user: row[1].text().unwrap_or_default(),
                host: row[2].text().unwrap_or_default(),
                database: row[3].text().unwrap_or_default(),
                command: row[4].text().unwrap_or_default(),
                seconds: row[5].text().and_then(|text| text.parse::<i64>().ok()),
                state: row[6].text().unwrap_or_default(),
                query: row[7].text().unwrap_or_default(),
            })
        })
        .collect()
}

/// Stops the statement the connection is running; the connection stays open.
pub fn cancel_sql(kind: DatabaseKind, id: i64) -> String {
    match kind {
        DatabaseKind::MySql => format!("KILL QUERY {id}"),
        DatabaseKind::PostgreSql => format!("SELECT pg_cancel_backend({id})"),
    }
}

/// Closes the connection, rolling back its open transaction.
pub fn terminate_sql(kind: DatabaseKind, id: i64) -> String {
    match kind {
        DatabaseKind::MySql => format!("KILL {id}"),
        DatabaseKind::PostgreSql => format!("SELECT pg_terminate_backend({id})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_process_rows_and_builds_kill_statements() {
        let text = |value: &str| CellValue::Text(value.into());
        let null = CellValue::Null;
        let rows = vec![
            vec![text("42"), text("app"), text("10.0.0.5:5123"), text("shop"), text("Query"), text("12"), text("Sending data"), text("SELECT SLEEP(100)")],
            vec![text("7"), text("app"), null.clone(), null.clone(), text("Sleep"), null.clone(), null.clone(), null.clone()],
            vec![text("not a number"), null.clone(), null.clone(), null.clone(), null.clone(), null.clone(), null.clone(), null.clone()],
        ];

        let processes = processes(&rows);

        assert_eq!(processes.iter().map(|process| process.id).collect::<Vec<_>>(), [42, 7]);
        assert_eq!(processes[0].seconds, Some(12));
        assert!(processes[1].is_idle());
        assert!(processes[1].database.is_empty());
        assert_eq!(cancel_sql(DatabaseKind::MySql, 42), "KILL QUERY 42");
        assert_eq!(terminate_sql(DatabaseKind::PostgreSql, 42), "SELECT pg_terminate_backend(42)");
    }
}
