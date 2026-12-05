//! SQLite backend used by native tests (and by any native host).

use std::sync::Mutex;

use async_trait::async_trait;
use rusqlite::types::Value as SqliteValue;
use rusqlite::{params_from_iter, Connection};
use serde_json::{Map, Number, Value};

use crate::sql::{Database, DbError, Row, SqlValue, SCHEMA};

pub struct SqliteDb {
    connection: Mutex<Connection>,
}

impl SqliteDb {
    /// Opens an in-memory database with the D1 schema applied.
    pub fn memory() -> Result<Self, DbError> {
        let connection = Connection::open_in_memory().map_err(db_error)?;
        connection.execute_batch(SCHEMA).map_err(db_error)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn from_connection(connection: Connection) -> Self {
        Self {
            connection: Mutex::new(connection),
        }
    }
}

#[async_trait(?Send)]
impl Database for SqliteDb {
    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<u64, DbError> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| DbError::new("db lock poisoned"))?;
        let values: Vec<SqliteValue> = params.iter().map(to_sqlite).collect();
        connection
            .execute(sql, params_from_iter(values))
            .map(|count| count as u64)
            .map_err(db_error)
    }

    async fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, DbError> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| DbError::new("db lock poisoned"))?;
        let values: Vec<SqliteValue> = params.iter().map(to_sqlite).collect();
        let mut statement = connection.prepare(sql).map_err(db_error)?;
        let columns: Vec<String> = statement
            .column_names()
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        let mut rows = statement
            .query(params_from_iter(values))
            .map_err(db_error)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(db_error)? {
            let mut map = Map::new();
            for (index, column) in columns.iter().enumerate() {
                map.insert(column.clone(), column_value(row, index).map_err(db_error)?);
            }
            out.push(map);
        }
        Ok(out)
    }
}

fn to_sqlite(value: &SqlValue) -> SqliteValue {
    match value {
        SqlValue::Null => SqliteValue::Null,
        SqlValue::Integer(number) => SqliteValue::Integer(*number),
        SqlValue::Real(number) => SqliteValue::Real(*number),
        SqlValue::Text(text) => SqliteValue::Text(text.clone()),
    }
}

fn column_value(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Value> {
    use rusqlite::types::ValueRef;
    Ok(match row.get_ref(index)? {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::Number(number.into()),
        ValueRef::Real(number) => Number::from_f64(number)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(blob) => Value::String(blob.iter().map(|b| format!("{b:02x}")).collect()),
    })
}

fn db_error(error: rusqlite::Error) -> DbError {
    DbError::new(error.to_string())
}
