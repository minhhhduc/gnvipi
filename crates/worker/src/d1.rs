//! D1 adapter for the shared store dialect.

use async_trait::async_trait;
use gnvipi_store::{Database, DbError, Row, SqlValue};
use serde_json::Value;
use worker::wasm_bindgen::JsValue;
use worker::D1Database;

pub struct D1Db {
    database: D1Database,
}

impl D1Db {
    pub fn new(database: D1Database) -> Self {
        Self { database }
    }
}

fn bind_value(value: &SqlValue) -> JsValue {
    match value {
        SqlValue::Null => JsValue::NULL,
        SqlValue::Integer(number) => JsValue::from_f64(*number as f64),
        SqlValue::Real(number) => JsValue::from_f64(*number),
        SqlValue::Text(text) => JsValue::from_str(text),
    }
}

fn error(error: impl std::fmt::Display) -> DbError {
    DbError::new(error.to_string())
}

#[async_trait(?Send)]
impl Database for D1Db {
    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<u64, DbError> {
        let values: Vec<JsValue> = params.iter().map(bind_value).collect();
        let statement = self.database.prepare(sql).bind(&values).map_err(error)?;
        let result = statement.run().await.map_err(error)?;
        Ok(result
            .meta()
            .ok()
            .flatten()
            .and_then(|meta| meta.changes)
            .unwrap_or(0) as u64)
    }

    async fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, DbError> {
        let values: Vec<JsValue> = params.iter().map(bind_value).collect();
        let statement = self.database.prepare(sql).bind(&values).map_err(error)?;
        let result = statement.all().await.map_err(error)?;
        let values: Vec<Value> = result.results().map_err(error)?;
        Ok(values
            .into_iter()
            .filter_map(|value| match value {
                Value::Object(row) => Some(row),
                _ => None,
            })
            .collect())
    }
}
