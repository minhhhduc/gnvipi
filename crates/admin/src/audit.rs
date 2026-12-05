//! Audit log endpoint (superuser-only), newest-first cursor pagination.

use serde_json::Value;

use crate::auth::Access;
use crate::http::{error, json as json_response, Request, Response};
use crate::users::clamp_limit;
use crate::AdminState;

const COLUMNS: &str = "id, ts, actor_type, actor_id, user_id, key_id, provider_id,
    request_id, action, target_type, target_id, ip, details";

pub struct AuditRow {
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

pub fn parse_row(row: &gnvipi_store::Row) -> AuditRow {
    let text = |name: &str| {
        row.get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let opt = |name: &str| row.get(name).and_then(Value::as_str).map(str::to_owned);
    AuditRow {
        id: row.get("id").and_then(Value::as_i64).unwrap_or(0),
        ts: text("ts"),
        actor_type: text("actor_type"),
        actor_id: opt("actor_id"),
        user_id: opt("user_id"),
        key_id: opt("key_id"),
        provider_id: opt("provider_id"),
        request_id: opt("request_id"),
        action: text("action"),
        target_type: text("target_type"),
        target_id: opt("target_id"),
        ip: opt("ip"),
        details: row
            .get("details")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or(Value::Object(Default::default())),
    }
}

impl AuditRow {
    fn to_json(&self) -> Value {
        serde_json::json!({
            "id": self.id,
            "ts": self.ts,
            "actor_type": self.actor_type,
            "actor_id": self.actor_id,
            "user_id": self.user_id,
            "key_id": self.key_id,
            "provider_id": self.provider_id,
            "request_id": self.request_id,
            "action": self.action,
            "target_type": self.target_type,
            "target_id": self.target_id,
            "ip": self.ip,
            "details": self.details,
        })
    }
}

pub async fn list(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    if !access.is_superuser() {
        return error(403, "superuser role required");
    }
    let limit = clamp_limit(request.query_i64("limit", 50));
    let after = request
        .query
        .get("after")
        .and_then(|v| v.parse::<i64>().ok());
    let before = request
        .query
        .get("before")
        .and_then(|v| v.parse::<i64>().ok());
    if after.is_some() && before.is_some() {
        return error(400, "pass either after or before, not both");
    }

    let (sql, param) = if let Some(cursor) = before {
        (
            format!("SELECT {COLUMNS} FROM audit_log WHERE id > ?1 ORDER BY id ASC LIMIT ?2"),
            cursor,
        )
    } else {
        (
            format!(
                "SELECT {COLUMNS} FROM audit_log WHERE (?1 IS NULL OR id < ?1) ORDER BY id DESC LIMIT ?2"
            ),
            after.unwrap_or(0),
        )
    };
    let cursor_param = if before.is_some() || after.is_some() {
        gnvipi_store::SqlValue::Integer(param)
    } else {
        gnvipi_store::SqlValue::Null
    };
    let rows = match state
        .db
        .query(
            &sql,
            &[cursor_param, gnvipi_store::SqlValue::Integer(limit + 1)],
        )
        .await
    {
        Ok(rows) => rows,
        Err(err) => return error(500, err.to_string()),
    };
    let mut entries: Vec<AuditRow> = rows.iter().map(parse_row).collect();
    let has_extra = entries.len() as i64 > limit;
    entries.truncate(limit as usize);
    if before.is_some() {
        entries.reverse();
    }

    let next_cursor = entries.last().map(|entry| entry.id.to_string());
    let before_cursor = entries.first().map(|entry| entry.id.to_string());
    // A backward page always has a newer page above it (the one we came from).
    let has_more = if before.is_some() { true } else { has_extra };
    json_response(
        200,
        serde_json::json!({
            "entries": entries.iter().map(AuditRow::to_json).collect::<Vec<_>>(),
            "has_more": has_more,
            "limit": limit,
            "next_cursor": next_cursor,
            "before_cursor": before_cursor,
        }),
    )
}
