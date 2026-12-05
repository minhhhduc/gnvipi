//! Retention for tables that otherwise grow without bound.
//!
//! D1 has no scheduled SQL, so the worker's cron trigger calls [`prune`] hourly
//! with the cutoffs the deployment wants to keep.

use serde::Serialize;

use crate::sql::{Database, SqlValue};

/// Rows removed by one prune pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct PruneReport {
    pub sessions: u64,
    pub login_attempts: u64,
    pub audit_log: u64,
    pub revoked_tokens: u64,
}

/// Deletes expired sessions, old login attempts, old audit rows and revoked
/// tokens. Every cutoff is an ISO-8601 timestamp supplied by the caller so the
/// policy stays outside the store.
pub async fn prune(
    db: &dyn Database,
    expired_sessions_before: &str,
    login_attempts_before: &str,
    audit_before: &str,
    revoked_tokens_before: &str,
) -> Result<PruneReport, crate::sql::DbError> {
    let param = |value: &str| vec![SqlValue::from(value)];
    Ok(PruneReport {
        sessions: db
            .execute(
                "DELETE FROM sessions WHERE expires_at < ?1",
                &param(expired_sessions_before),
            )
            .await?,
        login_attempts: db
            .execute(
                "DELETE FROM login_attempts WHERE ts < ?1",
                &param(login_attempts_before),
            )
            .await?,
        audit_log: db
            .execute("DELETE FROM audit_log WHERE ts < ?1", &param(audit_before))
            .await?,
        revoked_tokens: db
            .execute(
                "DELETE FROM api_tokens WHERE revoked_at IS NOT NULL AND revoked_at < ?1",
                &param(revoked_tokens_before),
            )
            .await?,
    })
}