//! Model catalog and provider-model APIs.

use serde_json::{json, Value};

use gnvipi_store::{upsert_model, ModelRecord, SqlValue};

use crate::auth::{Access, ActorKind};
use crate::http::{error, field_error, json as json_response, Request, Response};
use crate::users::new_id;
use crate::AdminState;

fn model_json(key: &gnvipi_store::KeyRecord, model: &ModelRecord) -> Value {
    json!({
        "alias": model.alias,
        "upstream_model": model.upstream_model,
        "hidden": model.hidden,
        "fallbacks": model.fallbacks,
        "fallback_statuses": model.fallback_statuses,
        "allow_shadow": model.allow_shadow,
        "legacy_position": model.legacy_position,
        "key_id": key.id,
        "key_name": key.name,
        "key_auth_scheme": key.auth_scheme,
        "key_last4": key.secret.as_ref().map(|secret| secret.last4.clone()),
        "key_owner_id": key.owner_id,
    })
}

fn visible(access: &Access, key: &gnvipi_store::KeyRecord) -> bool {
    if access.actor.kind == ActorKind::Local || access.is_superuser() {
        return true;
    }
    match key.owner_id.as_deref() {
        Some(owner) => access.user_id() == Some(owner),
        None => false,
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn status_list(value: Option<&Value>) -> Vec<u16> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_i64)
                .filter_map(|status| u16::try_from(status).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_model(body: &Value, alias_override: Option<&str>) -> Result<ModelRecord, Response> {
    let alias = alias_override
        .map(str::to_owned)
        .or_else(|| body.get("alias").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    let alias = alias.trim();
    if alias.is_empty() || alias.chars().count() > 200 {
        return Err(field_error(
            400,
            "alias",
            "Model alias must be 1–200 characters",
        ));
    }
    if alias.contains('*') && !(alias.ends_with("/*") && alias != "/*") {
        return Err(field_error(
            400,
            "alias",
            "Only trailing /* wildcards are allowed",
        ));
    }
    let upstream = body
        .get("upstream_model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let upstream = if upstream.is_empty() && !alias.ends_with("/*") {
        alias
    } else {
        upstream
    };
    if upstream.is_empty() && !alias.ends_with("/*") {
        return Err(field_error(
            400,
            "upstream_model",
            "Upstream model is required",
        ));
    }
    Ok(ModelRecord {
        alias: alias.to_owned(),
        upstream_model: upstream.to_owned(),
        hidden: body.get("hidden").and_then(Value::as_bool).unwrap_or(false),
        fallbacks: string_list(body.get("fallbacks")),
        fallback_statuses: status_list(body.get("fallback_statuses")),
        allow_shadow: body
            .get("allow_shadow")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        legacy_position: body
            .get("legacy_position")
            .and_then(Value::as_i64)
            .unwrap_or(0) as i32,
    })
}

async fn load_snapshot(state: &AdminState<'_>) -> Result<gnvipi_store::Snapshot, Response> {
    gnvipi_store::snapshot(state.db)
        .await
        .map_err(|err| error(500, err.to_string()))
}

pub async fn list_provider_models(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
) -> Response {
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    if !snapshot.providers.iter().any(|p| p.id == provider_id) {
        return error(404, "provider not found");
    }
    let models: Vec<Value> = snapshot
        .keys
        .iter()
        .filter(|key| key.provider_id == provider_id && visible(access, key))
        .flat_map(|key| key.models.iter().map(move |model| model_json(key, model)))
        .collect();
    json_response(200, json!({"models": models}))
}

fn owner_scope(access: &Access, body: &Value) -> Result<Option<String>, Response> {
    match body.get("owner_id") {
        Some(Value::Null) => {
            if !(access.is_superuser() || access.actor.kind == ActorKind::Local) {
                return Err(error(403, "superuser role required for a shared model"));
            }
            Ok(None)
        }
        _ => Ok(access.user_id().map(str::to_owned)),
    }
}

pub async fn create_provider_model(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    request: &Request,
) -> Response {
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    if !snapshot.providers.iter().any(|p| p.id == provider_id) {
        return error(404, "provider not found");
    }
    let model = match parse_model(&body, None) {
        Ok(model) => model,
        Err(response) => return response,
    };
    let shared = matches!(body.get("owner_id"), Some(Value::Null))
        || body.get("shared").and_then(Value::as_bool) == Some(true);
    let owner = if shared {
        if !(access.is_superuser() || access.actor.kind == ActorKind::Local) {
            return error(403, "superuser role required for a shared model");
        }
        None
    } else {
        owner_scope(access, &json!({})).unwrap_or(None)
    };

    // Pick the key that will serve this model: an explicit key_id, a visible
    // key with the requested name, or a key created from the dialog fields.
    let key_id = if let Some(id) = body.get("key_id").and_then(Value::as_str) {
        if !snapshot
            .keys
            .iter()
            .any(|key| key.id == id && key.provider_id == provider_id && visible(access, key))
        {
            return field_error(400, "key_id", "Unknown key");
        }
        id.to_owned()
    } else {
        let key_name = body.get("key_name").and_then(Value::as_str).unwrap_or("");
        let existing = snapshot.keys.iter().find(|key| {
            key.provider_id == provider_id
                && key.enabled
                && key.owner_id == owner
                && (key_name.is_empty() || key.name == key_name)
        });
        match existing {
            Some(key) => key.id.clone(),
            None => {
                let scheme = body
                    .get("auth_scheme")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let secret = body
                    .get("secret")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty());
                let name = if key_name.is_empty() {
                    &model.alias
                } else {
                    key_name
                };
                let key = gnvipi_store::KeyRecord {
                    id: new_id(),
                    provider_id: provider_id.to_owned(),
                    owner_id: owner.clone(),
                    name: name.to_owned(),
                    enabled: true,
                    auth_scheme: scheme.to_owned(),
                    auth_header_name: body
                        .get("auth_header_name")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    key_env: None,
                    key_ref: None,
                    secret: None,
                    models: Vec::new(),
                    created_at: None,
                    updated_at: None,
                };
                if let Err(err) =
                    gnvipi_store::upsert_key(state.db, &key, secret, state.keyring).await
                {
                    return error(400, err.to_string());
                }
                key.id
            }
        }
    };
    if let Err(err) = upsert_model(state.db, &key_id, &model).await {
        return error(400, err.to_string());
    }
    match load_snapshot(state).await {
        Ok(snapshot) => match snapshot
            .keys
            .iter()
            .find(|key| key.id == key_id)
            .and_then(|key| {
                key.models
                    .iter()
                    .find(|m| m.alias == model.alias)
                    .map(|m| model_json(key, m))
            }) {
            Some(value) => json_response(201, value),
            None => error(500, "created model is missing"),
        },
        Err(response) => response,
    }
}

pub async fn update_provider_model(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    request: &Request,
) -> Response {
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let from_alias = body
        .get("from_alias")
        .and_then(Value::as_str)
        .or_else(|| body.get("alias").and_then(Value::as_str))
        .unwrap_or("");
    let owner_filter = body.get("key_owner_id").and_then(Value::as_str);
    let model = match parse_model(&body, None) {
        Ok(model) => model,
        Err(response) => return response,
    };
    let targets: Vec<&gnvipi_store::KeyRecord> = snapshot
        .keys
        .iter()
        .filter(|key| key.provider_id == provider_id && visible(access, key))
        .filter(|key| match owner_filter {
            None => true,
            Some("") => key.owner_id.is_none(),
            Some(owner) => key.owner_id.as_deref() == Some(owner),
        })
        .filter(|key| key.models.iter().any(|m| m.alias == from_alias))
        .collect();
    if targets.is_empty() {
        return error(404, "model not found");
    }
    for key in targets {
        if model.alias != from_alias {
            if let Err(err) = gnvipi_store::delete_model(state.db, &key.id, from_alias).await {
                return error(500, err.to_string());
            }
        }
        if let Err(err) = upsert_model(state.db, &key.id, &model).await {
            return error(400, err.to_string());
        }
    }
    match load_snapshot(state).await {
        Ok(snapshot) => {
            let rows: Vec<Value> = snapshot
                .keys
                .iter()
                .filter(|key| key.provider_id == provider_id && visible(access, key))
                .filter(|key| key.models.iter().any(|m| m.alias == model.alias))
                .flat_map(|key| {
                    key.models
                        .iter()
                        .filter(|m| m.alias == model.alias)
                        .map(move |m| model_json(key, m))
                })
                .collect();
            match rows.first() {
                Some(value) => json_response(200, value.clone()),
                None => error(500, "model disappeared"),
            }
        }
        Err(response) => response,
    }
}

pub async fn delete_provider_model(
    state: &AdminState<'_>,
    access: &Access,
    provider_id: &str,
    request: &Request,
) -> Response {
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let alias = body.get("alias").and_then(Value::as_str).unwrap_or("");
    if alias.is_empty() {
        return field_error(400, "alias", "Model alias is required");
    }
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let key_id = body.get("key_id").and_then(Value::as_str);
    let owner_filter = body.get("key_owner_id").and_then(Value::as_str);
    let targets: Vec<&gnvipi_store::KeyRecord> = snapshot
        .keys
        .iter()
        .filter(|key| key.provider_id == provider_id && visible(access, key))
        .filter(|key| key.models.iter().any(|m| m.alias == alias))
        .filter(|key| match key_id {
            Some(id) => key.id == id,
            None => match owner_filter {
                None => true,
                Some("") => key.owner_id.is_none(),
                Some(owner) => key.owner_id.as_deref() == Some(owner),
            },
        })
        .collect();
    if targets.is_empty() {
        return error(404, "model not found");
    }
    for key in targets {
        if let Err(err) = gnvipi_store::delete_model(state.db, &key.id, alias).await {
            return error(500, err.to_string());
        }
    }
    json_response(200, json!({"deleted": alias}))
}

// --- catalog ---------------------------------------------------------------

pub async fn catalog(state: &AdminState<'_>, access: &Access) -> Response {
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let mut models: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for provider in &snapshot.providers {
        for key in snapshot
            .keys
            .iter()
            .filter(|key| key.provider_id == provider.id && visible(access, key))
        {
            for model in &key.models {
                if seen.contains(&model.alias) {
                    continue;
                }
                seen.push(model.alias.clone());
                let state_row = snapshot
                    .model_state
                    .get(&model.alias)
                    .copied()
                    .unwrap_or_default();
                if state_row.deleted {
                    continue;
                }
                models.push(json!({
                    "id": model.alias,
                    "name": model.alias,
                    "publisher": provider.id,
                    "hidden": model.hidden || state_row.hidden,
                    "deleted": false,
                    "custom": true,
                    "routable": true,
                    "base_url": provider.base_url,
                }));
            }
        }
    }
    if let Ok(rows) = state
        .db
        .query(
            "SELECT model, slug, namespace FROM nvidia_models ORDER BY model",
            &[],
        )
        .await
    {
        for row in rows {
            let id = row.get("model").and_then(Value::as_str).unwrap_or("");
            // A configured alias appears twice on purpose: once as its provider
            // mapping and once as the catalog entry the playground lists.
            if id.is_empty() {
                continue;
            }
            let state_row = snapshot.model_state.get(id).copied().unwrap_or_default();
            if state_row.deleted {
                continue;
            }
            models.push(json!({
                "id": id,
                "name": row.get("slug").and_then(Value::as_str).unwrap_or(id),
                "publisher": row.get("namespace").and_then(Value::as_str).unwrap_or("nvidia"),
                "hidden": state_row.hidden,
                "deleted": false,
                "custom": false,
                // Catalog presence is not routability: only a configured key
                // mapping (exact alias or a trailing /* wildcard) can serve it.
                "routable": snapshot.providers.iter().any(|provider| {
                    provider.enabled
                        && snapshot.keys.iter().any(|key| {
                            key.provider_id == provider.id
                                && visible(access, key)
                                && key.models.iter().any(|mapping| {
                                    mapping.alias == id
                                        || (mapping.alias.ends_with("/*")
                                            && id.starts_with(&mapping.alias[..mapping.alias.len() - 1]))
                                })
                        })
                }),
            }));
        }
    }
    let off: Vec<String> = models
        .iter()
        .filter(|model| model["hidden"] == true)
        .filter_map(|model| model["id"].as_str().map(str::to_owned))
        .collect();
    let deleted: Vec<String> = snapshot
        .model_state
        .iter()
        .filter(|(_, state_row)| state_row.deleted)
        .map(|(id, _)| id.clone())
        .collect();
    json_response(
        200,
        json!({"models": models, "off": off, "deleted": deleted}),
    )
}

pub async fn masks(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    if !access.is_admin() {
        return error(403, "admin role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let masked = string_list(body.get("masks_id"));
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    for (id, state_row) in &snapshot.model_state {
        if state_row.hidden && !masked.contains(id) {
            if let Err(err) = gnvipi_store::set_model_hidden(state.db, id, false).await {
                return error(500, err.to_string());
            }
        }
    }
    for id in &masked {
        if let Err(err) = gnvipi_store::set_model_hidden(state.db, id, true).await {
            return error(500, err.to_string());
        }
    }
    json_response(200, json!({"off": masked}))
}

pub async fn mark_deleted(
    state: &AdminState<'_>,
    access: &Access,
    id: &str,
    restore: bool,
) -> Response {
    if !access.is_admin() {
        return error(403, "admin role required");
    }
    let statement = if restore {
        "UPDATE model_state SET deleted_at = NULL WHERE model_id = ?1"
    } else {
        "INSERT INTO model_state (model_id, hidden, deleted_at)
         VALUES (?1, 0, ?2)
         ON CONFLICT (model_id) DO UPDATE SET deleted_at = excluded.deleted_at"
    };
    let params: Vec<SqlValue> = if restore {
        vec![id.into()]
    } else {
        vec![id.into(), gnvipi_store::iso_from_ms(state.now_ms).into()]
    };
    match state.db.execute(statement, &params).await {
        Ok(0) if restore => error(404, "model not found"),
        Ok(_) => {
            if restore {
                json_response(200, json!({"restored": id}))
            } else {
                json_response(200, json!({"deleted": id}))
            }
        }
        Err(err) => error(500, err.to_string()),
    }
}
