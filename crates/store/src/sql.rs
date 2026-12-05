//! Minimal database port shared by D1 (worker) and SQLite (native tests).

use std::fmt;

use async_trait::async_trait;
use serde_json::{Map, Value};

/// Bound parameter.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}

impl From<&str> for SqlValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for SqlValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<i64> for SqlValue {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<i32> for SqlValue {
    fn from(value: i32) -> Self {
        Self::Integer(value.into())
    }
}

impl From<bool> for SqlValue {
    fn from(value: bool) -> Self {
        Self::Integer(if value { 1 } else { 0 })
    }
}

impl From<Option<String>> for SqlValue {
    fn from(value: Option<String>) -> Self {
        value.map_or(Self::Null, Self::Text)
    }
}

impl From<Option<&str>> for SqlValue {
    fn from(value: Option<&str>) -> Self {
        value.map_or(Self::Null, |text| Self::Text(text.to_owned()))
    }
}

impl From<f64> for SqlValue {
    fn from(value: f64) -> Self {
        Self::Real(value)
    }
}

/// One result row keyed by column name.
pub type Row = Map<String, Value>;

#[derive(Debug)]
pub struct DbError {
    pub message: String,
}

impl DbError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}

impl std::error::Error for DbError {}

/// Async database access. Implemented by D1 in the worker and by SQLite in
/// native tests; both speak the same SQLite dialect.
#[async_trait(?Send)]
pub trait Database {
    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<u64, DbError>;
    async fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, DbError>;
}

/// Applies the embedded schema (native tests and bootstrap only; D1 applies
/// migrations through `wrangler d1 migrations apply`).
pub const SCHEMA: &str = concat!(
    include_str!("../../../migrations-d1/0001_schema.sql"),
    "
",
    include_str!("../../../migrations-d1/0002_stats.sql"),
);

pub(crate) fn text(row: &Row, column: &str) -> String {
    row.get(column)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

pub(crate) fn opt_text(row: &Row, column: &str) -> Option<String> {
    row.get(column).and_then(Value::as_str).map(str::to_owned)
}

pub(crate) fn integer(row: &Row, column: &str) -> i64 {
    row.get(column)
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_f64().map(|number| number as i64))
                .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
        })
        .unwrap_or(0)
}

pub(crate) fn boolean(row: &Row, column: &str) -> bool {
    integer(row, column) != 0
}
