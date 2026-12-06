use std::collections::{BTreeMap, HashMap};

use juiz_core::{
    CellValue, ColumnDefinition, ColumnSource, DatabaseError, DatabaseKind, ForeignKeyDefinition, IndexDefinition,
    ResultColumn, SchemaObject, TableReference, TriggerDefinition,
};

use crate::{Connection, mysql_catalog, postgres_catalog};

/// The text of column `index` of a catalog row, or `None` for NULL or a missing column.
pub(crate) fn text(row: &[CellValue], index: usize) -> Option<String> {
    match row.get(index)? {
        CellValue::Binary(bytes) => String::from_utf8(bytes.clone()).ok(),
        value => value.text(),
    }
}

impl Connection {
    /// Databases on the server the user can see.
    pub async fn databases(&self) -> Result<Vec<String>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::databases(self).await,
            DatabaseKind::PostgreSql => postgres_catalog::databases(self).await,
        }
    }

    pub async fn current_database(&self) -> Result<Option<String>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::current_database(self).await,
            DatabaseKind::PostgreSql => postgres_catalog::current_database(self).await,
        }
    }

    /// Schemas of the current database on PostgreSQL. Empty on MySQL, where databases play that role.
    pub async fn schemas(&self) -> Result<Vec<String>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => Ok(Vec::new()),
            DatabaseKind::PostgreSql => postgres_catalog::schemas(self).await,
        }
    }

    /// Tables, views and routines in a schema (a database on MySQL), sorted by kind and name.
    pub async fn objects(&self, schema: &str) -> Result<Vec<SchemaObject>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::objects(self, schema).await,
            DatabaseKind::PostgreSql => postgres_catalog::objects(self, schema).await,
        }
    }

    pub async fn columns(&self, table: &TableReference) -> Result<Vec<ColumnDefinition>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::columns(self, table).await,
            DatabaseKind::PostgreSql => postgres_catalog::columns(self, table).await,
        }
    }

    /// The CREATE statement of a table, view or routine on MySQL; the view or routine body on PostgreSQL.
    pub async fn definition(&self, object: &SchemaObject) -> Result<Option<String>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::definition(self, object).await,
            DatabaseKind::PostgreSql => postgres_catalog::definition(self, object).await,
        }
    }

    /// Column names of every table and view in a schema, keyed by table name. Used for completion.
    pub async fn column_names(&self, schema: &str) -> Result<BTreeMap<String, Vec<String>>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::column_names(self, schema).await,
            DatabaseKind::PostgreSql => postgres_catalog::column_names(self, schema).await,
        }
    }

    /// Names for type OIDs the driver could not name (result columns typed `OID <n>`). Empty on MySQL.
    pub async fn type_names(&self, oids: &[u32]) -> Result<HashMap<u32, String>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => Ok(HashMap::new()),
            DatabaseKind::PostgreSql => postgres_catalog::type_names(self, oids).await,
        }
    }

    /// The table column each result column was read from, or `None` for expressions.
    pub async fn column_sources(&self, columns: &[ResultColumn]) -> Result<Vec<Option<ColumnSource>>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => Ok(columns.iter().map(|column| column.source.clone()).collect()),
            DatabaseKind::PostgreSql => postgres_catalog::column_sources(self, columns).await,
        }
    }

    /// Indexes of a table, the primary key first.
    pub async fn indexes(&self, table: &TableReference) -> Result<Vec<IndexDefinition>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::indexes(self, table).await,
            DatabaseKind::PostgreSql => postgres_catalog::indexes(self, table).await,
        }
    }

    /// Foreign keys defined on `table`.
    pub async fn foreign_keys(&self, table: &TableReference) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::foreign_keys(self, table).await,
            DatabaseKind::PostgreSql => postgres_catalog::foreign_keys(self, table).await,
        }
    }

    /// Every foreign key defined on a table of `schema`, for completion.
    pub async fn foreign_keys_in_schema(&self, schema: &str) -> Result<Vec<ForeignKeyDefinition>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::foreign_keys_in_schema(self, schema).await,
            DatabaseKind::PostgreSql => postgres_catalog::foreign_keys_in_schema(self, schema).await,
        }
    }

    pub async fn triggers(&self, table: &TableReference) -> Result<Vec<TriggerDefinition>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::triggers(self, table).await,
            DatabaseKind::PostgreSql => postgres_catalog::triggers(self, table).await,
        }
    }

    /// Primary key column names of every table in a schema, keyed by table name, in key order.
    pub async fn primary_keys(&self, schema: &str) -> Result<BTreeMap<String, Vec<String>>, DatabaseError> {
        match self.kind() {
            DatabaseKind::MySql => mysql_catalog::primary_keys(self, schema).await,
            DatabaseKind::PostgreSql => postgres_catalog::primary_keys(self, schema).await,
        }
    }
}
