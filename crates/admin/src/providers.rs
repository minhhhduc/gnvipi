//! Provider metadata API.

use serde_json::{json, Value};

use crate::auth::Access;
use crate::http::{error, field_error, json as json_response, Request, Response};
use crate::probe::ProbeResult;
use crate::AdminState;

use gnvipi_store::{delete_provider, upsert_provider, ProviderRecord};

fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    id.len() <= 64
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

pub fn provider_json(provider: &ProviderRecord) -> Value {
    json!({
        "id": provider.id,
        "name": provider.name,
        "protocol": provider.protocol,
        "base_url": provider.base_url,
        "proxy_url": provider.proxy_url,
        "enabled": provider.enabled,
        "tls": provider.tls,
        "headers": provider.headers,
        "forward_headers": provider.forward_headers,
        "endpoint_path": provider.endpoint_paths,
        "extra_body": provider.extra_body,
        "extensions": provider.extensions,
        "max_concurrency": provider.max_concurrency,
        "queue_timeout": provider.queue_timeout_ns,
        "timeouts": provider.timeouts,
    })
}

fn json_object(value: Option<&Value>) -> Value {
    value
        .cloned()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn json_array(value: Option<&Value>) -> Value {
    value
        .cloned()
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]))
}

fn parse_provider(body: &Value, id_override: Option<&str>) -> Result<ProviderRecord, Response> {
    let id = id_override
        .map(str::to_owned)
        .or_else(|| body.get("id").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    if !valid_id(&id) {
        return Err(field_error(
            400,
            "id",
            "Provider id must be a lowercase slug",
        ));
    }
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(field_error(400, "name", "Name must be 1–200 characters"));
    }
    let base_url = body
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
        return Err(field_error(400, "base_url", "Base URL must be http(s)"));
    }
    let protocol = body
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or("openai-chat");
    let proxy_url = body.get("proxy_url").and_then(Value::as_str).unwrap_or("");
    let tls = body.get("tls").and_then(Value::as_str).unwrap_or("default");
    if !matches!(tls, "default" | "chrome") {
        return Err(field_error(
            400,
            "tls",
            "TLS profile must be default or chrome",
        ));
    }
    Ok(ProviderRecord {
        id,
        name: name.to_owned(),
        protocol: protocol.to_owned(),
        base_url: base_url.to_owned(),
        proxy_url: proxy_url.to_owned(),
        enabled: body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        tls: tls.to_owned(),
        endpoint_paths: json_object(body.get("endpoint_path")),
        forward_headers: json_array(body.get("forward_headers")),
        headers: json_object(body.get("headers")),
        extra_body: json_object(body.get("extra_body")),
        extensions: json_object(body.get("extensions")),
        max_concurrency: body
            .get("max_concurrency")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0) as u32,
        queue_timeout_ns: body
            .get("queue_timeout")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .max(0),
        timeouts: json_object(body.get("timeouts")),
    })
}

fn can_write(access: &Access) -> bool {
    access.is_admin()
}

async fn load_snapshot(state: &AdminState<'_>) -> Result<gnvipi_store::Snapshot, Response> {
    gnvipi_store::snapshot(state.db)
        .await
        .map_err(|err| error(500, err.to_string()))
}

pub async fn list(state: &AdminState<'_>, _access: &Access) -> Response {
    match load_snapshot(state).await {
        Ok(snapshot) => {
            let providers: Vec<Value> = snapshot.providers.iter().map(provider_json).collect();
            json_response(200, Value::Array(providers))
        }
        Err(response) => response,
    }
}

pub async fn create(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    if !can_write(access) {
        return error(403, "admin role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let provider = match parse_provider(&body, None) {
        Ok(provider) => provider,
        Err(response) => return response,
    };
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    if snapshot
        .providers
        .iter()
        .any(|existing| existing.id == provider.id)
    {
        return field_error(409, "id", "That provider id already exists");
    }
    if let Err(err) = upsert_provider(state.db, &provider).await {
        return error(400, err.to_string());
    }
    json_response(201, provider_json(&provider))
}

pub async fn get(state: &AdminState<'_>, _access: &Access, id: &str) -> Response {
    match load_snapshot(state).await {
        Ok(snapshot) => match snapshot.providers.iter().find(|provider| provider.id == id) {
            Some(provider) => json_response(200, provider_json(provider)),
            None => error(404, "provider not found"),
        },
        Err(response) => response,
    }
}

pub async fn update(
    state: &AdminState<'_>,
    access: &Access,
    id: &str,
    request: &Request,
) -> Response {
    if !can_write(access) {
        return error(403, "admin role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let existing = match load_snapshot(state).await {
        Ok(snapshot) => snapshot
            .providers
            .iter()
            .find(|provider| provider.id == id)
            .cloned(),
        Err(response) => return response,
    };
    let Some(existing) = existing else {
        return error(404, "provider not found");
    };
    // Partial updates: merge the stored record under the request body.
    let mut merged = provider_json(&existing);
    if let (Some(target), Value::Object(source)) = (merged.as_object_mut(), &body) {
        for (key, value) in source {
            if key != "id" {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    let provider = match parse_provider(&merged, Some(id)) {
        Ok(provider) => provider,
        Err(response) => return response,
    };
    if let Err(err) = upsert_provider(state.db, &provider).await {
        return error(400, err.to_string());
    }
    json_response(200, provider_json(&provider))
}

pub async fn remove(state: &AdminState<'_>, access: &Access, id: &str) -> Response {
    if !can_write(access) {
        return error(403, "admin role required");
    }
    match delete_provider(state.db, id).await {
        Ok(true) => json_response(200, json!({"ok": true, "deleted": id})),
        Ok(false) => error(404, "provider not found"),
        Err(err) => error(500, err.to_string()),
    }
}

async fn probe_payload(state: &AdminState<'_>, provider: &ProviderRecord) -> ProbeResult {
    let mut headers: Vec<(String, String)> = Vec::new();
    if let Value::Object(map) = &provider.headers {
        for (name, value) in map {
            if let Some(value) = value.as_str() {
                headers.push((name.clone(), value.to_owned()));
            }
        }
    }
    state.prober.probe(&provider.base_url, &headers).await
}

pub async fn test_unsaved(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    if !can_write(access) {
        return error(403, "admin role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let provider = match parse_provider(&body, None) {
        Ok(provider) => provider,
        Err(response) => return response,
    };
    json_response(200, probe_payload(state, &provider).await.to_json())
}

pub async fn test_saved(state: &AdminState<'_>, access: &Access, id: &str) -> Response {
    if !can_write(access) {
        return error(403, "admin role required");
    }
    match load_snapshot(state).await {
        Ok(snapshot) => match snapshot.providers.iter().find(|provider| provider.id == id) {
            Some(provider) => json_response(200, probe_payload(state, provider).await.to_json()),
            None => error(404, "provider not found"),
        },
        Err(response) => response,
    }
}
