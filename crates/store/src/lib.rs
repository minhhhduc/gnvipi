//! Postgres-backed provider/key/model store.
//!
//! Scope: the v2 admin schema (`migrations/`), a golang-migrate compatible
//! migration runner guarded by an advisory lock, credential sealing through
//! [`gnvipi_security::keyring`], and a routing [`Snapshot`] that converts into
//! `gnvipi-dispatch` structures without touching the database.
//!
//! This crate is native-only: the wasm worker receives its routing snapshot
//! over the wire instead of connecting to Postgres directly.

mod migrations;
mod model;
mod pg;
mod snapshot;

pub use migrations::{run_migrations, Migration, MigrationError, MIGRATIONS};
pub use model::{
    KeyRecord, ModelRecord, ModelState, ProviderRecord, RoutingPrefs, SecretCipher, Settings,
};
pub use pg::{PgStore, StoreError};
pub use snapshot::Snapshot;
