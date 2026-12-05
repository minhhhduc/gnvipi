//! D1/SQLite store: providers, keys, models, settings, identity and snapshots.
//!
//! The same SQLite dialect runs in two places: Cloudflare D1 in the worker and
//! `rusqlite` in native tests. Statements and row decoding live here; the D1
//! binding adapter lives in the worker crate.

mod auth;
mod clock;
mod maintenance;
mod model;
mod ops;
mod snapshot;
mod sql;
mod stats;

#[cfg(not(target_arch = "wasm32"))]
mod sqlite;

pub use auth::{
    append_audit, count_users, create_session, create_token, create_user, delete_token, delete_user,
    failed_attempts_since, list_audit, list_tokens, list_users, lock_user, mark_login,
    record_login, revoke_session, revoke_token, revoke_user_sessions, session_user, set_password,
    token_by_hash, token_by_id, token_reveal_cipher, touch_session, touch_token, update_user,
    user_by_id, user_by_username, AuditEntry, NewAudit, NewToken, NewUser, TokenRecord,
    UserCredential, UserRecord,
};
pub use clock::{iso_from_ms, shift_minutes};
pub use maintenance::{prune, PruneReport, PruneWindow};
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
pub use stats::{recent_stats, record_stats, StatsEvent, MAX_EVENTS as MAX_STATS_EVENTS};
