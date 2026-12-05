//! Gateway/admin token API plus the OTP-verified reveal flow.

use gnvipi_security::auth::{
    generate_api_token, scope_valid, token_digest, token_kind_valid, TOKEN_KIND_ADMIN,
    TOKEN_KIND_GATEWAY,
};
use gnvipi_store::{
    append_audit, create_token, iso_from_ms, list_tokens, revoke_token, shift_minutes, token_by_id,
    token_reveal_cipher, user_by_id, NewAudit, NewToken, TokenRecord,
};
use serde_json::json;

use crate::auth::{Access, ActorKind};
use crate::http::{error, field_error, json as json_response, Request, Response};
use crate::users::{clamp_limit, new_id};
use crate::AdminState;

const ADMIN_DEFAULT_DAYS: i64 = 90;
const GATEWAY_DEFAULT_DAYS: i64 = 365;
const REVEAL_TTL_MINUTES: i64 = 5;
const REVEAL_MAX_ATTEMPTS: i64 = 5;

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn unhex(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0;
    while index + 1 < bytes.len() {
        let Some(high) = (bytes[index] as char).to_digit(16) else {
            break;
        };
        let Some(low) = (bytes[index + 1] as char).to_digit(16) else {
            break;
        };
        out.push(((high << 4) | low) as u8);
        index += 2;
    }
    out
}

fn can_access(access: &Access, token: &TokenRecord) -> bool {
    access.is_superuser()
        || access.user_id() == Some(token.user_id.as_str())
        || access.actor.kind == ActorKind::Local
}

pub async fn list(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let limit = clamp_limit(request.query_i64("limit", 50));
    let offset = request.query_i64("offset", 0).max(0);
    let requested_user = request.query.get("user_id").map(String::as_str);
    let user_filter = if access.is_superuser() {
        requested_user
    } else {
        match access.user_id() {
            Some(id) => Some(id),
            None => return error(403, "forbidden"),
        }
    };
    match list_tokens(state.db, user_filter, limit, offset).await {
        Ok(tokens) => json_response(
            200,
            json!({"tokens": tokens, "limit": limit, "offset": offset}),
        ),
        Err(err) => error(500, err.to_string()),
    }
}

pub async fn create(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if name.is_empty() || name.chars().count() > 100 {
        return field_error(400, "name", "Token name must be 1–100 characters");
    }
    let kind = body
        .get("kind")
        .and_then(|v| v.as_str())
        .unwrap_or(TOKEN_KIND_GATEWAY);
    if !token_kind_valid(kind) {
        return field_error(400, "kind", "Token kind must be gateway or admin");
    }
    let scope = body.get("scope").and_then(|v| v.as_str());
    if kind == TOKEN_KIND_ADMIN && !scope.map(scope_valid).unwrap_or(false) {
        return field_error(400, "scope", "Admin tokens require a read or write scope");
    }
    let target_user = body.get("user_id").and_then(|v| v.as_str());
    let owner = match target_user {
        Some(target) if target != access.user_id().unwrap_or("") => {
            if !access.is_superuser() {
                return error(403, "superuser role required to mint for another account");
            }
            match user_by_id(state.db, target).await {
                Ok(Some(user)) => user.id,
                Ok(None) => return field_error(400, "user_id", "Unknown user"),
                Err(err) => return error(500, err.to_string()),
            }
        }
        _ => match access.user_id() {
            Some(id) => id.to_owned(),
            None => return error(403, "forbidden"),
        },
    };
    let no_expiry = body
        .get("no_expiry")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if no_expiry && kind == TOKEN_KIND_ADMIN {
        return field_error(400, "no_expiry", "Admin tokens require an expiry");
    }
    let expires_ms = if no_expiry {
        None
    } else {
        let days = if kind == TOKEN_KIND_ADMIN {
            ADMIN_DEFAULT_DAYS
        } else {
            GATEWAY_DEFAULT_DAYS
        };
        Some(shift_minutes(state.now_ms, days * 24 * 60))
    };

    let (raw, prefix) = match generate_api_token(kind) {
        Ok(pair) => pair,
        Err(_) => return error(500, "could not generate a token"),
    };
    let id = new_id();
    let digest = hex(&token_digest(&raw));
    let sealed = state
        .keyring
        .encrypt(raw.as_bytes(), &id, &owner, "token")
        .ok()
        .map(|(cipher, nonce, version)| (hex(&cipher), hex(&nonce), version));
    let expires_at = expires_ms.map(iso_from_ms);
    let created = NewToken {
        id: &id,
        user_id: &owner,
        kind,
        name,
        token_prefix: &prefix,
        token_hash_hex: &digest,
        scope: if kind == TOKEN_KIND_ADMIN {
            scope
        } else {
            None
        },
        expires_at: expires_at.as_deref(),
        reveal_cipher: sealed
            .as_ref()
            .map(|(cipher, nonce, version)| (cipher.as_str(), nonce.as_str(), *version)),
        now_ms: state.now_ms,
    };
    if let Err(err) = create_token(state.db, &created).await {
        return error(400, err.to_string());
    }
    let _ = append_audit(
        state.db,
        &NewAudit {
            actor_type: if access.user_id().is_some() {
                "user"
            } else {
                "token"
            },
            actor_id: access.user_id(),
            user_id: Some(&owner),
            key_id: None,
            provider_id: None,
            request_id: None,
            action: "token.create",
            target_type: "token",
            target_id: Some(&id),
            ip: state.ip,
            details: json!({"kind": kind, "name": name, "scope": scope}),
            now_ms: state.now_ms,
        },
    )
    .await;
    match token_by_id(state.db, &id).await {
        Ok(Some(record)) => {
            let mut value = json!(record);
            if let Some(object) = value.as_object_mut() {
                object.insert("token".into(), json!(raw));
            }
            json_response(201, value)
        }
        _ => error(500, "created token is missing"),
    }
}

pub async fn revoke(
    state: &AdminState<'_>,
    access: &Access,
    _request: &Request,
    id: &str,
) -> Response {
    let token = match token_by_id(state.db, id).await {
        Ok(Some(token)) => token,
        Ok(None) => return error(404, "token not found"),
        Err(err) => return error(500, err.to_string()),
    };
    if !can_access(access, &token) {
        return error(403, "forbidden");
    }
    match revoke_token(state.db, id).await {
        Ok(_) => {
            let _ = append_audit(
                state.db,
                &NewAudit {
                    actor_type: "user",
                    actor_id: access.user_id(),
                    user_id: Some(&token.user_id),
                    key_id: None,
                    provider_id: None,
                    request_id: None,
                    action: "token.revoke",
                    target_type: "token",
                    target_id: Some(id),
                    ip: state.ip,
                    details: json!({"name": token.name, "kind": token.kind}),
                    now_ms: state.now_ms,
                },
            )
            .await;
            json_response(200, json!({"ok": true}))
        }
        Err(err) => error(500, err.to_string()),
    }
}

fn reveal_state_key(id: &str) -> String {
    format!("token_reveal:{id}")
}

pub async fn reveal_request(
    state: &AdminState<'_>,
    access: &Access,
    _request: &Request,
    id: &str,
) -> Response {
    let token = match token_by_id(state.db, id).await {
        Ok(Some(token)) => token,
        Ok(None) => return error(404, "token not found"),
        Err(err) => return error(500, err.to_string()),
    };
    if !can_access(access, &token) {
        return error(403, "forbidden");
    }
    if !token.can_reveal {
        return error(409, "this token was not stored for reveal");
    }
    let owner = match user_by_id(state.db, &token.user_id).await {
        Ok(Some(user)) => user,
        _ => return error(409, "token owner no longer exists"),
    };
    let Some(email) = owner.email.as_deref().filter(|email| email.contains('@')) else {
        return error(400, "the token owner has no email address");
    };
    let code = match six_digit_code() {
        Some(code) => code,
        None => return error(500, "could not generate a verification code"),
    };
    if let Err(message) = state.mailer.send_code(email, &code).await {
        return error(503, message);
    }
    let value = json!({
        "hash": hex(&token_digest(&code)),
        "expires_at": iso_from_ms(shift_minutes(state.now_ms, REVEAL_TTL_MINUTES)),
        "attempts": 0,
    });
    // The reveal state lives in system_state, which is outside the settings
    // allowlist; write it directly through the port.
    if let Err(err) = state
        .db
        .execute(
            "INSERT INTO system_state (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            &[
                reveal_state_key(id).into(),
                gnvipi_store::SqlValue::Text(value.to_string()),
            ],
        )
        .await
    {
        return error(500, err.to_string());
    }
    let _ = append_audit(
        state.db,
        &NewAudit {
            actor_type: "user",
            actor_id: access.user_id(),
            user_id: Some(&token.user_id),
            key_id: None,
            provider_id: None,
            request_id: None,
            action: "token.reveal.request",
            target_type: "token",
            target_id: Some(id),
            ip: state.ip,
            details: json!({"name": token.name}),
            now_ms: state.now_ms,
        },
    )
    .await;
    json_response(200, json!({"ok": true}))
}

pub async fn reveal(
    state: &AdminState<'_>,
    access: &Access,
    request: &Request,
    id: &str,
) -> Response {
    let token = match token_by_id(state.db, id).await {
        Ok(Some(token)) => token,
        Ok(None) => return error(404, "token not found"),
        Err(err) => return error(500, err.to_string()),
    };
    if !can_access(access, &token) {
        return error(403, "forbidden");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let otp = body
        .get("otp")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if otp.len() != 6 {
        return field_error(400, "otp", "Enter the six-digit code");
    }
    let rows = match state
        .db
        .query(
            "SELECT value FROM system_state WHERE key = ?1",
            &[reveal_state_key(id).into()],
        )
        .await
    {
        Ok(rows) => rows,
        Err(err) => return error(500, err.to_string()),
    };
    let Some(row) = rows.first() else {
        return error(400, "request a new verification code");
    };
    let stored: serde_json::Value = row
        .get("value")
        .and_then(|value| value.as_str())
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(serde_json::Value::Null);
    let attempts = stored.get("attempts").and_then(|v| v.as_i64()).unwrap_or(0);
    let expires = stored
        .get("expires_at")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if attempts >= REVEAL_MAX_ATTEMPTS {
        return error(429, "too many attempts; request a new code");
    }
    if expires <= iso_from_ms(state.now_ms).as_str() {
        return error(400, "verification code expired");
    }
    let expected = stored.get("hash").and_then(|v| v.as_str()).unwrap_or("");
    if !constant_eq(&hex(&token_digest(otp)), expected) {
        let value = json!({
            "hash": expected,
            "expires_at": expires,
            "attempts": attempts + 1,
        });
        let _ = state
            .db
            .execute(
                "UPDATE system_state SET value = ?2 WHERE key = ?1",
                &[
                    reveal_state_key(id).into(),
                    gnvipi_store::SqlValue::Text(value.to_string()),
                ],
            )
            .await;
        return field_error(400, "otp", "Incorrect verification code");
    }
    let cipher = match token_reveal_cipher(state.db, id).await {
        Ok(Some(cipher)) => cipher,
        _ => return error(409, "this token was not stored for reveal"),
    };
    let decrypted = state.keyring.decrypt(
        &unhex(&cipher.0),
        &unhex(&cipher.1),
        id,
        &token.user_id,
        "token",
        cipher.2,
    );
    let _ = state
        .db
        .execute(
            "DELETE FROM system_state WHERE key = ?1",
            &[reveal_state_key(id).into()],
        )
        .await;
    match decrypted {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(raw) => {
                let _ = append_audit(
                    state.db,
                    &NewAudit {
                        actor_type: "user",
                        actor_id: access.user_id(),
                        user_id: Some(&token.user_id),
                        key_id: None,
                        provider_id: None,
                        request_id: None,
                        action: "token.reveal",
                        target_type: "token",
                        target_id: Some(id),
                        ip: state.ip,
                        details: json!({"name": token.name}),
                        now_ms: state.now_ms,
                    },
                )
                .await;
                json_response(200, json!({"token": raw}))
            }
            Err(_) => error(500, "stored token is not valid UTF-8"),
        },
        Err(err) => error(500, err.to_string()),
    }
}

fn constant_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

fn six_digit_code() -> Option<String> {
    let mut bytes = [0u8; 4];
    getrandom::getrandom(&mut bytes).ok()?;
    let number = u32::from_le_bytes(bytes) % 1_000_000;
    Some(format!("{number:06}"))
}
