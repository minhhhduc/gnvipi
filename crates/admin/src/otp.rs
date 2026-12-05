//! Single-use OTP state for the secret reveal flows.

use serde_json::{json, Value};

use gnvipi_security::auth::token_digest;
use gnvipi_store::{iso_from_ms, shift_minutes, Database, SqlValue};

pub(crate) const TTL_MINUTES: i64 = 5;
pub(crate) const MAX_ATTEMPTS: i64 = 5;

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub(crate) fn six_digit_code() -> Option<String> {
    let mut bytes = [0u8; 4];
    getrandom::getrandom(&mut bytes).ok()?;
    let number = u32::from_le_bytes(bytes) % 1_000_000;
    Some(format!("{number:06}"))
}

pub(crate) fn code_hash(code: &str) -> String {
    hex(&token_digest(code))
}

pub(crate) fn constant_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

pub(crate) fn state_key(prefix: &str, id: &str) -> String {
    format!("{prefix}:{id}")
}

pub(crate) async fn read_state(db: &dyn Database, key: &str) -> Option<Value> {
    let rows = db
        .query(
            "SELECT value FROM system_state WHERE key = ?1",
            &[key.into()],
        )
        .await
        .ok()?;
    rows.first()
        .and_then(|row| row.get("value"))
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str(raw).ok())
}

pub(crate) async fn issue(
    db: &dyn Database,
    key: &str,
    code: &str,
    requester: &str,
    now_ms: i64,
) -> Result<(), String> {
    let value = json!({
        "hash": code_hash(code),
        "expires_at": iso_from_ms(shift_minutes(now_ms, TTL_MINUTES)),
        "attempts": 0,
        "requester": requester,
    });
    db.execute(
        "INSERT INTO system_state (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        &[key.into(), SqlValue::Text(value.to_string())],
    )
    .await
    .map(|_| ())
    .map_err(|error| error.to_string())
}

pub(crate) enum VerifyError {
    Missing,
    Expired,
    TooMany,
    Wrong,
}

pub(crate) async fn verify(
    db: &dyn Database,
    key: &str,
    otp: &str,
    now_ms: i64,
) -> Result<(), VerifyError> {
    let stored = read_state(db, key).await.ok_or(VerifyError::Missing)?;
    let attempts = stored.get("attempts").and_then(Value::as_i64).unwrap_or(0);
    let expires = stored
        .get("expires_at")
        .and_then(Value::as_str)
        .unwrap_or("");
    if attempts >= MAX_ATTEMPTS {
        return Err(VerifyError::TooMany);
    }
    if expires <= iso_from_ms(now_ms).as_str() {
        return Err(VerifyError::Expired);
    }
    let expected = stored.get("hash").and_then(Value::as_str).unwrap_or("");
    if !constant_eq(&code_hash(otp), expected) {
        let value = json!({
            "hash": expected,
            "expires_at": expires,
            "attempts": attempts + 1,
            "requester": stored.get("requester").cloned().unwrap_or(Value::Null),
        });
        let _ = db
            .execute(
                "UPDATE system_state SET value = ?2 WHERE key = ?1",
                &[key.into(), SqlValue::Text(value.to_string())],
            )
            .await;
        return Err(VerifyError::Wrong);
    }
    Ok(())
}

pub(crate) async fn consume(db: &dyn Database, key: &str) {
    let _ = db
        .execute("DELETE FROM system_state WHERE key = ?1", &[key.into()])
        .await;
}
