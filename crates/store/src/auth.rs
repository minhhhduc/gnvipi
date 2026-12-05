//! Identity persistence: users, sessions, API tokens, login attempts and audit.
//!
//! Time is passed in as UTC milliseconds so the same code runs in the worker
//! and in native tests.

use serde::Serialize;
use serde_json::Value;

use crate::clock::iso_from_ms;
use crate::sql::{boolean, integer, opt_text, text, Database, DbError, SqlValue};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserRecord {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub display_name: String,
    pub role: String,
    pub status: String,
    pub must_change_password: bool,
    pub failed_attempts: i64,
    pub locked_until: Option<String>,
    pub last_login_at: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub created_by: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UserCredential {
    pub user: UserRecord,
    pub password_hash: String,
}

#[derive(Debug, Clone)]
pub struct NewUser<'a> {
    pub id: &'a str,
    pub username: &'a str,
    pub email: Option<&'a str>,
    pub display_name: &'a str,
    pub role: &'a str,
    pub password_hash: &'a str,
    pub must_change_password: bool,
    pub created_by: Option<&'a str>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TokenRecord {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub name: String,
    pub token_prefix: String,
    pub scope: Option<String>,
    pub expires_at: Option<String>,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: Option<String>,
    pub can_reveal: bool,
}

#[derive(Debug, Clone)]
pub struct NewToken<'a> {
    pub id: &'a str,
    pub user_id: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
    pub token_prefix: &'a str,
    pub token_hash_hex: &'a str,
    pub scope: Option<&'a str>,
    pub expires_at: Option<&'a str>,
    pub reveal_cipher: Option<(&'a str, &'a str, i32)>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: String,
    pub actor_type: String,
    pub actor_id: Option<String>,
    pub user_id: Option<String>,
    pub key_id: Option<String>,
    pub provider_id: Option<String>,
    pub request_id: Option<String>,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<String>,
    pub ip: Option<String>,
    pub details: Value,
}

#[derive(Debug, Clone)]
pub struct NewAudit<'a> {
    pub actor_type: &'a str,
    pub actor_id: Option<&'a str>,
    pub user_id: Option<&'a str>,
    pub key_id: Option<&'a str>,
    pub provider_id: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub action: &'a str,
    pub target_type: &'a str,
    pub target_id: Option<&'a str>,
    pub ip: Option<&'a str>,
    pub details: Value,
    pub now_ms: i64,
}

pub const USER_COLUMNS: &str = "id, username, email, display_name, role, status,
    must_change_password, failed_attempts, locked_until, last_login_at,
    created_at, updated_at, created_by";

fn user_from_row(row: &crate::sql::Row) -> UserRecord {
    UserRecord {
        id: text(row, "id"),
        username: text(row, "username"),
        email: opt_text(row, "email"),
        display_name: text(row, "display_name"),
        role: text(row, "role"),
        status: text(row, "status"),
        must_change_password: boolean(row, "must_change_password"),
        failed_attempts: integer(row, "failed_attempts"),
        locked_until: opt_text(row, "locked_until"),
        last_login_at: opt_text(row, "last_login_at"),
        created_at: opt_text(row, "created_at"),
        updated_at: opt_text(row, "updated_at"),
        created_by: opt_text(row, "created_by"),
    }
}

fn token_from_row(row: &crate::sql::Row) -> TokenRecord {
    TokenRecord {
        id: text(row, "id"),
        user_id: text(row, "user_id"),
        kind: text(row, "kind"),
        name: text(row, "name"),
        token_prefix: text(row, "token_prefix"),
        scope: opt_text(row, "scope"),
        expires_at: opt_text(row, "expires_at"),
        last_used_at: opt_text(row, "last_used_at"),
        revoked_at: opt_text(row, "revoked_at"),
        created_at: opt_text(row, "created_at"),
        can_reveal: row
            .get("token_enc")
            .map(|value| !value.is_null())
            .unwrap_or(false),
    }
}

// --- users ------------------------------------------------------------------

pub async fn user_by_username(
    db: &dyn Database,
    username: &str,
) -> Result<Option<UserCredential>, DbError> {
    let sql = format!(
        "SELECT {USER_COLUMNS}, password_hash FROM users WHERE username = ?1 COLLATE NOCASE"
    );
    let rows = db.query(&sql, &[username.into()]).await?;
    Ok(rows.first().map(|row| UserCredential {
        user: user_from_row(row),
        password_hash: text(row, "password_hash"),
    }))
}

pub async fn user_by_id(db: &dyn Database, id: &str) -> Result<Option<UserRecord>, DbError> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1");
    let rows = db.query(&sql, &[id.into()]).await?;
    Ok(rows.first().map(user_from_row))
}

pub async fn count_users(db: &dyn Database) -> Result<i64, DbError> {
    let rows = db.query("SELECT count(*) AS total FROM users", &[]).await?;
    Ok(rows.first().map(|row| integer(row, "total")).unwrap_or(0))
}

pub async fn list_users(
    db: &dyn Database,
    limit: i64,
    offset: i64,
) -> Result<(Vec<UserRecord>, i64), DbError> {
    let sql = format!(
        "SELECT {USER_COLUMNS} FROM users ORDER BY username COLLATE NOCASE, id LIMIT ?1 OFFSET ?2"
    );
    let rows = db
        .query(&sql, &[SqlValue::Integer(limit), SqlValue::Integer(offset)])
        .await?;
    let total = count_users(db).await?;
    Ok((rows.iter().map(user_from_row).collect(), total))
}

pub async fn create_user(db: &dyn Database, user: &NewUser<'_>) -> Result<(), DbError> {
    let now = iso_from_ms(user.now_ms);
    db.execute(
        "INSERT INTO users
            (id, username, email, display_name, role, status, password_hash,
             password_updated_at, must_change_password, created_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7, ?8, ?9, ?7, ?7)",
        &[
            user.id.into(),
            user.username.into(),
            user.email.into(),
            user.display_name.into(),
            user.role.into(),
            user.password_hash.into(),
            now.into(),
            user.must_change_password.into(),
            user.created_by.into(),
        ],
    )
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn update_user(
    db: &dyn Database,
    id: &str,
    email: Option<&str>,
    display_name: &str,
    role: &str,
    status: &str,
    must_change_password: bool,
) -> Result<bool, DbError> {
    Ok(db
        .execute(
            "UPDATE users SET email = ?2, display_name = ?3, role = ?4,
                    status = ?5, must_change_password = ?6
             WHERE id = ?1",
            &[
                id.into(),
                email.into(),
                display_name.into(),
                role.into(),
                status.into(),
                must_change_password.into(),
            ],
        )
        .await?
        > 0)
}

pub async fn set_password(
    db: &dyn Database,
    id: &str,
    password_hash: &str,
    must_change_password: bool,
    now_ms: i64,
) -> Result<bool, DbError> {
    Ok(db
        .execute(
            "UPDATE users SET password_hash = ?2, password_updated_at = ?3,
                    must_change_password = ?4, failed_attempts = 0, locked_until = NULL
             WHERE id = ?1",
            &[
                id.into(),
                password_hash.into(),
                iso_from_ms(now_ms).into(),
                must_change_password.into(),
            ],
        )
        .await?
        > 0)
}

pub async fn delete_user(db: &dyn Database, id: &str) -> Result<bool, DbError> {
    Ok(db
        .execute("DELETE FROM users WHERE id = ?1", &[id.into()])
        .await?
        > 0)
}
pub async fn record_login(
    db: &dyn Database,
    username: &str,
    ip: Option<&str>,
    success: bool,
    now_ms: i64,
) -> Result<(), DbError> {
    db.execute(
        "INSERT INTO login_attempts (ts, username, ip, success) VALUES (?1, ?2, ?3, ?4)",
        &[
            iso_from_ms(now_ms).into(),
            username.into(),
            ip.into(),
            success.into(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn failed_attempts_since(
    db: &dyn Database,
    username: &str,
    since_ms: i64,
) -> Result<i64, DbError> {
    let rows = db
        .query(
            "SELECT count(*) AS total FROM login_attempts
             WHERE username = ?1 COLLATE NOCASE AND success = 0 AND ts >= ?2",
            &[username.into(), iso_from_ms(since_ms).into()],
        )
        .await?;
    Ok(rows.first().map(|row| integer(row, "total")).unwrap_or(0))
}

pub async fn lock_user(
    db: &dyn Database,
    id: &str,
    until_ms: i64,
    failed_attempts: i64,
) -> Result<(), DbError> {
    db.execute(
        "UPDATE users SET locked_until = ?2, failed_attempts = ?3 WHERE id = ?1",
        &[
            id.into(),
            iso_from_ms(until_ms).into(),
            SqlValue::Integer(failed_attempts),
        ],
    )
    .await?;
    Ok(())
}

pub async fn mark_login(db: &dyn Database, id: &str, now_ms: i64) -> Result<(), DbError> {
    db.execute(
        "UPDATE users SET last_login_at = ?2, failed_attempts = 0, locked_until = NULL
         WHERE id = ?1",
        &[id.into(), iso_from_ms(now_ms).into()],
    )
    .await?;
    Ok(())
}

// --- sessions ---------------------------------------------------------------

pub async fn create_session(
    db: &dyn Database,
    token_hash_hex: &str,
    user_id: &str,
    expires_ms: i64,
    ip: Option<&str>,
    user_agent: &str,
    now_ms: i64,
) -> Result<(), DbError> {
    db.execute(
        "INSERT INTO sessions (token_hash, user_id, created_at, last_seen_at, expires_at, ip, user_agent)
         VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6)",
        &[
            token_hash_hex.into(),
            user_id.into(),
            iso_from_ms(now_ms).into(),
            iso_from_ms(expires_ms).into(),
            ip.into(),
            user_agent.into(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn session_user(
    db: &dyn Database,
    token_hash_hex: &str,
    now_ms: i64,
) -> Result<Option<UserRecord>, DbError> {
    let columns = USER_COLUMNS
        .split(',')
        .map(str::trim)
        .map(|column| format!("u.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {columns} FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = ?1 AND s.revoked_at IS NULL
           AND s.expires_at > ?2 AND u.status = 'active'"
    );
    let rows = db
        .query(&sql, &[token_hash_hex.into(), iso_from_ms(now_ms).into()])
        .await?;
    Ok(rows.first().map(user_from_row))
}

pub async fn touch_session(
    db: &dyn Database,
    token_hash_hex: &str,
    now_ms: i64,
) -> Result<(), DbError> {
    db.execute(
        "UPDATE sessions SET last_seen_at = ?2 WHERE token_hash = ?1",
        &[token_hash_hex.into(), iso_from_ms(now_ms).into()],
    )
    .await?;
    Ok(())
}

pub async fn revoke_session(db: &dyn Database, token_hash_hex: &str) -> Result<(), DbError> {
    db.execute(
        "UPDATE sessions SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE token_hash = ?1 AND revoked_at IS NULL",
        &[token_hash_hex.into()],
    )
    .await?;
    Ok(())
}

pub async fn revoke_user_sessions(db: &dyn Database, user_id: &str) -> Result<(), DbError> {
    db.execute(
        "UPDATE sessions SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE user_id = ?1 AND revoked_at IS NULL",
        &[user_id.into()],
    )
    .await?;
    Ok(())
}

// --- api tokens -------------------------------------------------------------

pub async fn create_token(db: &dyn Database, token: &NewToken<'_>) -> Result<(), DbError> {
    let (enc, nonce, version) = token.reveal_cipher.unwrap_or(("", "", 0));
    db.execute(
        "INSERT INTO api_tokens
            (id, user_id, kind, name, token_prefix, token_hash, scope, expires_at,
             token_enc, token_nonce, token_kver, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                 NULLIF(?9, ''), NULLIF(?10, ''), NULLIF(?11, 0), ?12)",
        &[
            token.id.into(),
            token.user_id.into(),
            token.kind.into(),
            token.name.into(),
            token.token_prefix.into(),
            token.token_hash_hex.into(),
            token.scope.into(),
            token.expires_at.into(),
            enc.into(),
            nonce.into(),
            SqlValue::Integer(version.into()),
            iso_from_ms(token.now_ms).into(),
        ],
    )
    .await?;
    Ok(())
}

pub async fn list_tokens(
    db: &dyn Database,
    user_id: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Vec<TokenRecord>, DbError> {
    let rows = db
        .query(
            "SELECT id, user_id, kind, name, token_prefix, scope, expires_at,
                    last_used_at, revoked_at, created_at, token_enc
             FROM api_tokens
             WHERE (?1 IS NULL OR user_id = ?1)
             ORDER BY created_at DESC, id
             LIMIT ?2 OFFSET ?3",
            &[
                user_id.into(),
                SqlValue::Integer(limit),
                SqlValue::Integer(offset),
            ],
        )
        .await?;
    Ok(rows.iter().map(token_from_row).collect())
}

pub async fn token_by_id(db: &dyn Database, id: &str) -> Result<Option<TokenRecord>, DbError> {
    let rows = db
        .query(
            "SELECT id, user_id, kind, name, token_prefix, scope, expires_at,
                    last_used_at, revoked_at, created_at, token_enc
             FROM api_tokens WHERE id = ?1",
            &[id.into()],
        )
        .await?;
    Ok(rows.first().map(token_from_row))
}

/// Removes a token row outright. Revoking keeps the row for the audit trail;
/// deleting is for operators clearing a token they no longer want stored.
pub async fn delete_token(db: &dyn Database, id: &str) -> Result<bool, DbError> {
    Ok(db
        .execute("DELETE FROM api_tokens WHERE id = ?1", &[id.into()])
        .await?
        > 0)
}

pub async fn revoke_token(db: &dyn Database, id: &str) -> Result<bool, DbError> {
    Ok(db
        .execute(
            "UPDATE api_tokens SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1 AND revoked_at IS NULL",
            &[id.into()],
        )
        .await?
        > 0)
}

/// Looks up an active token by its SHA-256 hex digest (gateway auth).
pub async fn token_by_hash(
    db: &dyn Database,
    token_hash_hex: &str,
    now_ms: i64,
) -> Result<Option<TokenRecord>, DbError> {
    let rows = db
        .query(
            "SELECT id, user_id, kind, name, token_prefix, scope, expires_at,
                    last_used_at, revoked_at, created_at, token_enc
             FROM api_tokens
             WHERE token_hash = ?1 AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > ?2)",
            &[token_hash_hex.into(), iso_from_ms(now_ms).into()],
        )
        .await?;
    Ok(rows.first().map(token_from_row))
}

pub async fn touch_token(db: &dyn Database, id: &str, now_ms: i64) -> Result<(), DbError> {
    db.execute(
        "UPDATE api_tokens SET last_used_at = ?2 WHERE id = ?1",
        &[id.into(), iso_from_ms(now_ms).into()],
    )
    .await?;
    Ok(())
}

pub async fn token_reveal_cipher(
    db: &dyn Database,
    id: &str,
) -> Result<Option<(String, String, i32)>, DbError> {
    let rows = db
        .query(
            "SELECT token_enc, token_nonce, token_kver FROM api_tokens WHERE id = ?1",
            &[id.into()],
        )
        .await?;
    Ok(rows.first().and_then(|row| {
        Some((
            opt_text(row, "token_enc")?,
            opt_text(row, "token_nonce")?,
            row.get("token_kver").and_then(Value::as_i64)? as i32,
        ))
    }))
}

// --- audit ------------------------------------------------------------------

pub async fn append_audit(db: &dyn Database, entry: &NewAudit<'_>) -> Result<i64, DbError> {
    let rows = db
        .query(
            "INSERT INTO audit_log
                (ts, actor_type, actor_id, user_id, key_id, provider_id, request_id,
                 action, target_type, target_id, ip, details)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             RETURNING id",
            &[
                iso_from_ms(entry.now_ms).into(),
                entry.actor_type.into(),
                entry.actor_id.into(),
                entry.user_id.into(),
                entry.key_id.into(),
                entry.provider_id.into(),
                entry.request_id.into(),
                entry.action.into(),
                entry.target_type.into(),
                entry.target_id.into(),
                entry.ip.into(),
                SqlValue::Text(entry.details.to_string()),
            ],
        )
        .await?;
    Ok(rows.first().map(|row| integer(row, "id")).unwrap_or(0))
}

/// Cursor pagination: `before` returns older rows, `after` newer rows.
pub async fn list_audit(
    db: &dyn Database,
    limit: i64,
    before: Option<i64>,
    after: Option<i64>,
) -> Result<Vec<AuditEntry>, DbError> {
    let (condition, order) = if after.is_some() {
        ("id > ?1", "ASC")
    } else {
        ("(?1 IS NULL OR id < ?1)", "DESC")
    };
    let cursor = after.or(before).map_or(SqlValue::Null, SqlValue::Integer);
    let sql = format!(
        "SELECT id, ts, actor_type, actor_id, user_id, key_id, provider_id,
                request_id, action, target_type, target_id, ip, details
         FROM audit_log WHERE {condition} ORDER BY id {order} LIMIT ?2"
    );
    let rows = db.query(&sql, &[cursor, SqlValue::Integer(limit)]).await?;
    Ok(rows
        .iter()
        .map(|row| AuditEntry {
            id: integer(row, "id"),
            ts: text(row, "ts"),
            actor_type: text(row, "actor_type"),
            actor_id: opt_text(row, "actor_id"),
            user_id: opt_text(row, "user_id"),
            key_id: opt_text(row, "key_id"),
            provider_id: opt_text(row, "provider_id"),
            request_id: opt_text(row, "request_id"),
            action: text(row, "action"),
            target_type: text(row, "target_type"),
            target_id: opt_text(row, "target_id"),
            ip: opt_text(row, "ip"),
            details: row
                .get("details")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or(Value::Object(Default::default())),
        })
        .collect())
}
