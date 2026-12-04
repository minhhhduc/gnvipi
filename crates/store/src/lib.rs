//! D1/SQLite store: providers, keys, models, settings and routing snapshots.
//!
//! The same SQLite dialect runs in two places: Cloudflare D1 in the worker and
//! `rusqlite` in native tests. Statements and row decoding live here; the D1
//! binding adapter lives in the worker crate.

mod model;
mod ops;
mod snapshot;
mod sql;

#[cfg(not(target_arch = "wasm32"))]
mod sqlite;

pub use model::{
    KeyRecord, ModelRecord, ModelState, ProviderRecord, RoutingPrefs, SecretCipher, Settings,
};
pub use ops::{
    config_version, delete_model, delete_provider, set_model_hidden, set_routing_prefs,
    set_setting, snapshot, upsert_key, upsert_model, upsert_provider,
};
pub use snapshot::Snapshot;
pub use sql::{Database, DbError, Row, SqlValue, SCHEMA};
#[cfg(not(target_arch = "wasm32"))]
pub use sqlite::SqliteDb;
