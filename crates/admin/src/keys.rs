//! Provider keys API. Key rows are strictly owner-scoped: no account, root
//! included, reaches another account's key. Shared keys are superuser-managed
//! and serve every account.

use serde_json::{json, Value};

use crate::auth::{Access, ActorKind};
use crate::http::{error, field_error, json as json_response, Request, Response};
use crate::providers::provider_json;
use crate::users::new_id;
use crate::AdminState;

use gnvipi_store::{upsert_key, KeyRecord, SqlValue};

fn key_json(key: &KeyRecord) -> Value {
    json!({
        "id": key.id,
        "provider_id": key.provider_id,
        "owner_id": key.owner_id,
        "name": key.name,
        "enabled": key.enabled,
        "auth_scheme": key.auth_scheme,
        "auth_header_name": key.auth_header_name.clone().unwrap_or_default(),
        "has_secret": key.secret.is_some(),
        "secret_last4": key.secret.as_ref().map(|secret| secret.last4.clone()),
        "has_key_env": key.key_env.is_some(),
        "has_key_ref": key.key_ref.is_some(),
        "key_env": key.key_env.clone().unwrap_or_default(),
        "key_ref": key.key_ref.clone().unwrap_or_default(),
        "created_at": key.created_at,
        "updated_at": key.updated_at,
    })
}

fn can_reach(access: &Access, key: &KeyRecord) -> bool {
    if access.actor.kind == ActorKind::Local {
        return true;
    }
    match key.owner_id.as_deref() {
        Some(owner) => access.user_id() == Some(owner),
        None => access.is_superuser(),
    }
}

fn can_create_shared(access: &Access) -> bool {
    access.is_superuser() || access.actor.kind == ActorKind::Local
}

fn valid_scheme(scheme: &str) -> bool {
    matches!(scheme, "none" | "bearer" | "header" | "basic")
}

fn valid_key_env(value: &str) -> bool {
    value.starts_with("GNVIPI_KEY_") && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

async fn load(state: &AdminState<'_>) -> Result<gnvipi_store::Snapshot, Response> {
    gnvipi_store::snapshot(state.db)
        .await
        .map_err(|err| error(500, err.to_string()))
}

pub async fn list(state: &AdminState<'_>, access: &Access, provider_id: &str) -> Response {
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    if !snapshot
        .providers
        .iter()
        .any(|provider| provider.id == provider_id)
    {
        return error(404, "provider not found");
    }
    let keys: Vec<Value> = snapshot
        .keys
        .iter()
        .filter(|key| key.provider_id == provider_id && can_reach(access, key))
        .map(key_json)
        .collect();
    json_response(
        200,
        json!({"keys": keys, "provider": snapshot.providers.iter().find(|p| p.id == provider_id).map(provider_json)}),
    )
}

pub async fn create(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    request: &Request,
) -> Response {
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    if !snapshot
        .providers
        .iter()
        .any(|provider| provider.id == provider_id)
    {
        return error(404, "provider not found");
    }
    let shared = matches!(body.get("owner_id"), Some(Value::Null));
    if shared && !can_create_shared(access) {
        return error(403, "superuser role required to create a shared key");
    }
    let owner_id = if shared {
        None
    } else {
        access.user_id().map(str::to_owned)
    };
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name.is_empty() || name.chars().count() > 100 {
        return field_error(400, "name", "Key name must be 1–100 characters");
    }
    let scheme = body
        .get("auth_scheme")
        .and_then(Value::as_str)
        .unwrap_or("none");
    if !valid_scheme(scheme) {
        return field_error(400, "auth_scheme", "Unknown auth scheme");
    }
    let enabled = body.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let key_env = body
        .get("key_env")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(env) = key_env {
        if !valid_key_env(env) {
            return field_error(400, "key_env", "Environment names start with GNVIPI_KEY_");
        }
    }
    if body.get("key_ref").and_then(Value::as_str).is_some() {
        return field_error(
            400,
            "key_ref",
            "key_ref credentials are legacy and cannot be written",
        );
    }
    if scheme == "none"
        && (key_env.is_some() || body.get("secret").and_then(Value::as_str).is_some())
    {
        return field_error(400, "auth_scheme", "A none key carries no credential");
    }
    let secret = body
        .get("secret")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    if scheme != "none" && enabled && secret.is_none() && key_env.is_none() {
        return field_error(400, "secret", "An enabled key needs a secret or key_env");
    }
    let header_name = body
        .get("auth_header_name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    if scheme == "header" && header_name.is_none() {
        return field_error(400, "auth_header_name", "Header auth needs a header name");
    }

    let key = KeyRecord {
        id: new_id(),
        provider_id: provider_id.to_owned(),
        owner_id,
        name: name.to_owned(),
        enabled,
        auth_scheme: scheme.to_owned(),
        auth_header_name: if scheme == "header" {
            header_name.map(str::to_owned)
        } else {
            None
        },
        key_env: key_env.map(str::to_owned),
        key_ref: None,
        secret: None,
        models: Vec::new(),
        created_at: None,
        updated_at: None,
    };
    if let Err(err) = upsert_key(state.db, &key, secret, state.keyring).await {
        return error(400, err.to_string());
    }
    record_audit(
        state,
        access,
        "key.create",
        provider_id,
        &key.id,
        &key.name,
        None,
    )
    .await;
    match load(state).await {
        Ok(snapshot) => match snapshot.keys.iter().find(|stored| stored.id == key.id) {
            Some(stored) => json_response(201, key_json(stored)),
            None => error(500, "created key is missing"),
        },
        Err(response) => response,
    }
}

fn find_key<'a>(
    snapshot: &'a gnvipi_store::Snapshot,
    provider_id: &str,
    id: &str,
) -> Option<&'a KeyRecord> {
    snapshot
        .keys
        .iter()
        .find(|key| key.id == id && key.provider_id == provider_id)
}

pub async fn update(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    id: &str,
    request: &Request,
) -> Response {
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let Some(existing) = find_key(&snapshot, provider_id, id) else {
        return error(404, "key not found");
    };
    if !can_reach(access, existing) {
        return error(403, "forbidden");
    }
    let scheme = body
        .get("auth_scheme")
        .and_then(Value::as_str)
        .unwrap_or(&existing.auth_scheme);
    if !valid_scheme(scheme) {
        return field_error(400, "auth_scheme", "Unknown auth scheme");
    }
    let enabled = body
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(existing.enabled);
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&existing.name)
        .trim();
    if name.is_empty() || name.chars().count() > 100 {
        return field_error(400, "name", "Key name must be 1–100 characters");
    }
    let new_secret = body
        .get("secret")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let key_env = match body.get("key_env") {
        Some(Value::Null) => None,
        Some(value) => value.as_str().map(str::to_owned),
        None => existing.key_env.clone(),
    };
    if let Some(env) = &key_env {
        if !valid_key_env(env) {
            return field_error(400, "key_env", "Environment names start with GNVIPI_KEY_");
        }
    }
    if body.get("key_ref").and_then(Value::as_str).is_some() {
        return field_error(
            400,
            "key_ref",
            "key_ref credentials are legacy and cannot be written",
        );
    }
    let header_name = body
        .get("auth_header_name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| existing.auth_header_name.clone());
    if scheme == "header" && header_name.as_deref().unwrap_or("").is_empty() {
        return field_error(400, "auth_header_name", "Header auth needs a header name");
    }
    if scheme == "none" && (new_secret.is_some() || key_env.is_some()) {
        return field_error(400, "auth_scheme", "A none key carries no credential");
    }

    let key = KeyRecord {
        id: existing.id.clone(),
        provider_id: existing.provider_id.clone(),
        owner_id: existing.owner_id.clone(),
        name: name.to_owned(),
        enabled,
        auth_scheme: scheme.to_owned(),
        auth_header_name: if scheme == "header" {
            header_name
        } else {
            None
        },
        key_env,
        key_ref: None,
        secret: existing.secret.clone(),
        models: Vec::new(),
        created_at: existing.created_at.clone(),
        updated_at: existing.updated_at.clone(),
    };
    if let Err(err) = upsert_key(state.db, &key, new_secret, state.keyring).await {
        return error(400, err.to_string());
    }
    record_audit(state, access, "key.update", provider_id, id, name, None).await;
    match load(state).await {
        Ok(snapshot) => match find_key(&snapshot, provider_id, id) {
            Some(stored) => json_response(200, key_json(stored)),
            None => error(500, "key disappeared"),
        },
        Err(response) => response,
    }
}

pub async fn set_owner(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    id: &str,
    request: &Request,
) -> Response {
    if !can_create_shared(access) {
        return error(403, "superuser role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let shared = body.get("shared").and_then(Value::as_bool).unwrap_or(false);
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let Some(existing) = find_key(&snapshot, provider_id, id) else {
        return error(404, "key not found");
    };
    if existing.owner_id.is_none() == shared {
        return json_response(200, key_json(existing));
    }
    let new_owner = if shared {
        None
    } else {
        match access.user_id() {
            Some(id) => Some(id.to_owned()),
            None => return error(403, "sign in as the account that should own this key"),
        }
    };
    // The schema forbids rewriting a key's scope, so ownership changes recreate
    // the row with a fresh id and carry the sealed credential and models over.
    let new_id = new_id();
    let owner_param = new_owner.clone().map_or(SqlValue::Null, SqlValue::Text);
    let copied = state
        .db
        .execute(
            "INSERT INTO provider_keys
                (id, provider_id, owner_id, name, enabled, auth_scheme,
                 auth_header_name, key_env, key_ref, secret_enc, secret_nonce,
                 secret_kver, secret_last4)
             SELECT ?1, provider_id, ?2, name, enabled, auth_scheme,
                    auth_header_name, key_env, key_ref, secret_enc, secret_nonce,
                    secret_kver, secret_last4
             FROM provider_keys WHERE id = ?3",
            &[new_id.as_str().into(), owner_param, id.into()],
        )
        .await;
    match copied {
        Ok(0) => return error(404, "key not found"),
        Ok(_) => {}
        Err(err) => return error(409, err.to_string()),
    }
    if let Err(err) = state
        .db
        .execute(
            "INSERT INTO key_models
                (key_id, provider_id, owner_id, alias, upstream_model, hidden,
                 fallbacks, fallback_statuses, allow_shadow, legacy_position)
             SELECT ?1, provider_id, owner_id, alias, upstream_model, hidden,
                    fallbacks, fallback_statuses, allow_shadow, legacy_position
             FROM key_models WHERE key_id = ?2",
            &[new_id.as_str().into(), id.into()],
        )
        .await
    {
        return error(500, err.to_string());
    }
    if let Err(err) = state
        .db
        .execute("DELETE FROM provider_keys WHERE id = ?1", &[id.into()])
        .await
    {
        return error(500, err.to_string());
    }
    record_audit(
        state,
        access,
        "key.owner",
        provider_id,
        &new_id,
        &existing.name,
        Some(shared),
    )
    .await;
    match load(state).await {
        Ok(snapshot) => match find_key(&snapshot, provider_id, &new_id) {
            Some(stored) => json_response(200, key_json(stored)),
            None => error(500, "key disappeared"),
        },
        Err(response) => response,
    }
}

pub async fn remove(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    id: &str,
) -> Response {
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let Some(existing) = find_key(&snapshot, provider_id, id) else {
        return error(404, "key not found");
    };
    if !can_reach(access, existing) {
        return error(403, "forbidden");
    }
    match state
        .db
        .execute("DELETE FROM provider_keys WHERE id = ?1", &[id.into()])
        .await
    {
        Ok(0) => error(404, "key not found"),
        Ok(_) => {
            record_audit(
                state,
                access,
                "key.delete",
                provider_id,
                id,
                &existing.name,
                None,
            )
            .await;
            json_response(200, json!({"ok": true, "deleted": id}))
        }
        Err(err) => error(500, err.to_string()),
    }
}

pub async fn test(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    id: &str,
) -> Response {
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let Some(key) = find_key(&snapshot, provider_id, id) else {
        return error(404, "key not found");
    };
    if !can_reach(access, key) {
        return error(403, "forbidden");
    }
    let provider = match snapshot.providers.iter().find(|p| p.id == provider_id) {
        Some(provider) => provider,
        None => return error(404, "provider not found"),
    };
    let mut headers: Vec<(String, String)> = Vec::new();
    if let Ok(Some(secret)) = key.decrypt_secret(state.keyring) {
        match key.auth_scheme.as_str() {
            "bearer" | "basic" => {
                headers.push(("Authorization".into(), format!("Bearer {secret}")))
            }
            "header" => headers.push((
                key.auth_header_name
                    .clone()
                    .unwrap_or_else(|| "x-api-key".into()),
                secret,
            )),
            _ => {}
        }
    }
    let result = state.prober.probe(&provider.base_url, &headers).await;
    json_response(200, result.to_json())
}

async fn record_audit(
    state: &AdminState<'_>,
    access: &Access,
    action: &str,
    provider_id: &str,
    key_id: &str,
    name: &str,
    shared: Option<bool>,
) {
    let details = match shared {
        Some(shared) => json!({"key_name": name, "shared": shared}),
        None => json!({"key_name": name}),
    };
    let _ = gnvipi_store::append_audit(
        state.db,
        &gnvipi_store::NewAudit {
            actor_type: "user",
            actor_id: access.user_id(),
            user_id: access.user_id(),
            key_id: Some(key_id),
            provider_id: Some(provider_id),
            request_id: None,
            action,
            target_type: "provider_key",
            target_id: Some(key_id),
            ip: state.ip,
            details,
            now_ms: state.now_ms,
        },
    )
    .await;
}

pub async fn reveal_request(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    id: &str,
) -> Response {
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let Some(key) = find_key(&snapshot, provider_id, id) else {
        return error(404, "key not found");
    };
    if !can_reach(access, key) {
        return error(403, "forbidden");
    }
    if key.secret.is_none() {
        return error(409, "this key has no stored secret");
    }
    let recipient = match &key.owner_id {
        Some(owner) => match gnvipi_store::user_by_id(state.db, owner).await {
            Ok(Some(user)) => user,
            _ => return error(409, "key owner no longer exists"),
        },
        None => match access.user() {
            Some(user) => user.clone(),
            None => return error(403, "sign in as a superuser to reveal a shared key"),
        },
    };
    let Some(email) = recipient
        .email
        .as_deref()
        .filter(|email| email.contains('@'))
    else {
        return error(400, "the key owner has no email address");
    };
    let Some(code) = crate::otp::six_digit_code() else {
        return error(500, "could not generate a verification code");
    };
    if let Err(message) = state.mailer.send_code(email, &code).await {
        return error(503, message);
    }
    let state_key = crate::otp::state_key("key_reveal", id);
    let requester = access.user_id().unwrap_or("");
    if let Err(message) =
        crate::otp::issue(state.db, &state_key, &code, requester, state.now_ms).await
    {
        return error(500, message);
    }
    record_audit(
        state,
        access,
        "key.reveal.request",
        provider_id,
        id,
        &key.name,
        None,
    )
    .await;
    json_response(200, json!({"to": email}))
}

pub async fn reveal(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    id: &str,
    request: &Request,
) -> Response {
    let snapshot = match load(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let Some(key) = find_key(&snapshot, provider_id, id) else {
        return error(404, "key not found");
    };
    if !can_reach(access, key) {
        return error(403, "forbidden");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let otp = body.get("otp").and_then(Value::as_str).unwrap_or("").trim();
    if otp.len() != 6 {
        return field_error(400, "otp", "Enter the six-digit code");
    }
    let state_key = crate::otp::state_key("key_reveal", id);
    match crate::otp::verify(state.db, &state_key, otp, state.now_ms).await {
        Ok(()) => {}
        Err(crate::otp::VerifyError::Wrong) => {
            return field_error(400, "otp", "Incorrect verification code")
        }
        Err(crate::otp::VerifyError::Expired) => return error(400, "verification code expired"),
        Err(crate::otp::VerifyError::TooMany) => {
            return error(429, "too many attempts; request a new code")
        }
        Err(crate::otp::VerifyError::Missing) => {
            return error(400, "request a new verification code")
        }
    }
    let decrypted = match key.decrypt_secret(state.keyring) {
        Ok(Some(secret)) => secret,
        Ok(None) => return error(409, "this key has no stored secret"),
        Err(err) => return error(500, err.to_string()),
    };
    crate::otp::consume(state.db, &state_key).await;
    record_audit(
        state,
        access,
        "key.reveal",
        provider_id,
        id,
        &key.name,
        None,
    )
    .await;
    json_response(200, json!({"secret": decrypted}))
}
