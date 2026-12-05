//! Retention for tables that otherwise grow without bound.
//!
//! Mirrors the Go gateway's `internal/auth` retention design: expired, idle and
//! revoked sessions go first, lockout evidence is kept 30 days, audit rows are
//! kept 30 days by default (operator-overridable) and capped at a rolling row
//! count that never evicts the newest week.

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

/// One batch never deletes more than this many audit rows, so a backlog drains
/// over several ticks instead of one long statement (the Go gateway does the
/// same with `auditDeleteBatch`).
const AUDIT_BATCH: i64 = 500;

pub struct PruneWindow<'a> {
    /// Sessions that expire at or before this instant are removed.
    pub now: &'a str,
    /// Idle sessions last seen at or before this instant are removed.
    pub idle_before: &'a str,
    /// Login attempts older than this are removed.
    pub attempts_before: &'a str,
    /// Audit rows older than this are removed.
    pub audit_before: &'a str,
    /// Revoked tokens older than this are removed.
    pub revoked_tokens_before: &'a str,
    /// Newest audit rows to keep regardless of age.
    pub audit_max_rows: i64,
    /// The row cap only touches rows older than this, protecting recent
    /// evidence from a write flood.
    pub audit_floor: &'a str,
}

pub async fn prune(db: &dyn Database, window: &PruneWindow<'_>) -> Result<PruneReport, crate::sql::DbError> {
    let one = |value: &str| vec![SqlValue::from(value)];
    let sessions = db
        .execute(
            "DELETE FROM sessions
             WHERE expires_at <= ?1 OR last_seen_at <= ?2 OR revoked_at IS NOT NULL",
            &[window.now.into(), window.idle_before.into()],
        )
        .await?;
    let login_attempts = db
        .execute(
            "DELETE FROM login_attempts WHERE ts < ?1",
            &one(window.attempts_before),
        )
        .await?;
    let audit_aged = db
        .execute(
            "DELETE FROM audit_log WHERE id IN (
                 SELECT id FROM audit_log WHERE ts < ?1 ORDER BY id LIMIT ?2
             )",
            &[window.audit_before.into(), AUDIT_BATCH.into()],
        )
        .await?;
    let audit_capped = db
        .execute(
            "DELETE FROM audit_log WHERE id IN (
                 SELECT id FROM audit_log
                 WHERE ts < ?1
                   AND id NOT IN (SELECT id FROM audit_log ORDER BY id DESC LIMIT ?2)
                 ORDER BY id LIMIT ?3
             )",
            &[
                window.audit_floor.into(),
                window.audit_max_rows.into(),
                AUDIT_BATCH.into(),
            ],
        )
        .await?;
    let revoked_tokens = db
        .execute(
            "DELETE FROM api_tokens WHERE revoked_at IS NOT NULL AND revoked_at < ?1",
            &one(window.revoked_tokens_before),
        )
        .await?;
    Ok(PruneReport {
        sessions,
        login_attempts,
        audit_log: audit_aged + audit_capped,
        revoked_tokens,
    })
}