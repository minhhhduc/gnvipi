//! Cloudflare Workers backend for the gnvipi gateway (Rust only).
//!
//! Milestone 1 scope: API-key auth, model routing and a streaming
//! OpenAI-Chat pass-through to configured providers. The admin console,
//! provider store and cross-protocol translation stay on the Go server until
//! they are ported; this crate does not depend on any non-Rust application
//! code.

use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
mod admin_glue;
mod d1;
mod gateway_d1;

pub use d1::D1Db;

use worker::*;

/// Requests above this size are rejected before reaching an upstream.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// One upstream provider. `base_url` already points at the API root
/// (for example `https://inference.example.com/openai` or `.../v1`).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ProviderConfig {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    /// Model ids this provider serves. Empty only makes sense with `wildcard`.
    #[serde(default)]
    pub models: Vec<String>,
    /// When true this provider accepts any model id (catch-all).
    #[serde(default)]
    pub wildcard: bool,
}

impl ProviderConfig {
    fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    fn serves(&self, model: &str) -> bool {
        self.wildcard || self.models.iter().any(|candidate| candidate == model)
    }
}

/// Runtime configuration, loaded from Worker vars or secrets.
///
/// - `GNVIPI_API_KEYS`: comma-separated gateway keys.
/// - `GNVIPI_PROVIDERS`: JSON array of [`ProviderConfig`].
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    api_keys: Vec<String>,
    providers: Vec<ProviderConfig>,
}

impl GatewayConfig {
    pub fn new(api_keys: Vec<String>, providers: Vec<ProviderConfig>) -> Result<Self> {
        let api_keys: Vec<String> = api_keys
            .into_iter()
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty())
            .collect();
        if api_keys.is_empty() {
            return Err(Error::RustError("GNVIPI_API_KEYS is empty".into()));
        }
        if providers.is_empty() {
            return Err(Error::RustError("GNVIPI_PROVIDERS is empty".into()));
        }
        Ok(Self {
            api_keys,
            providers,
        })
    }

    pub fn from_env(env: &Env) -> Result<Self> {
        let keys = read_env(env, "GNVIPI_API_KEYS")?;
        let providers: Vec<ProviderConfig> =
            serde_json::from_str(&read_env(env, "GNVIPI_PROVIDERS")?).map_err(|err| {
                Error::RustError(format!("GNVIPI_PROVIDERS is invalid JSON: {err}"))
            })?;
        Self::new(keys.split(',').map(str::to_owned).collect(), providers)
    }

    pub fn provider_for(&self, model: &str) -> Option<&ProviderConfig> {
        self.providers
            .iter()
            .find(|provider| provider.serves(model))
    }

    pub fn providers(&self) -> &[ProviderConfig] {
        &self.providers
    }

    /// (model id, provider name) pairs advertised by `/v1/models`.
    pub fn model_entries(&self) -> Vec<(&str, &str)> {
        self.providers
            .iter()
            .flat_map(|provider| {
                provider
                    .models
                    .iter()
                    .map(move |model| (model.as_str(), provider.name.as_str()))
            })
            .collect()
    }

    /// Constant-time gate: every configured key is compared, even after a hit,
    /// so timing does not reveal which prefix matched.
    pub fn authenticate(&self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let presented = digest(token);
        self.api_keys.iter().fold(false, |matched, key| {
            let expected = digest(key);
            matched | bool::from(presented.ct_eq(&expected))
        })
    }
}

fn digest(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

fn read_env(env: &Env, name: &str) -> Result<String> {
    if let Ok(value) = env.var(name) {
        return Ok(value.to_string());
    }
    env.secret(name)
        .map(|secret| secret.to_string())
        .map_err(|_| Error::RustError(format!("{name} is not configured")))
}

/// Extracts the bearer token from an `Authorization` header value.
pub fn bearer_token(header: Option<&str>) -> Option<&str> {
    let value = header?;
    let mut parts = value.split_whitespace();
    let scheme = parts.next()?;
    let token = parts.next()?;
    if parts.next().is_some() || !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    Some(token)
}

fn error_json(status: u16, kind: &str, message: &str) -> Result<Response> {
    let body = json!({"error": {"message": message, "type": kind}});
    Ok(Response::from_json(&body)?.with_status(status))
}

#[event(fetch)]
pub async fn main(request: Request, env: Env, _ctx: Context) -> Result<Response> {
    route(request, &env).await
}

async fn route(request: Request, env: &Env) -> Result<Response> {
    if request.method() == Method::Get && request.path() == "/healthz" {
        return Response::from_json(&json!({"ok": true}));
    }

    // The Admin Console has its own credential domain (sessions, admin tokens,
    // CSRF) and never accepts gateway API keys.
    let path = request.path();
    if path == "/admin" || path.starts_with("/admin/") {
        let method = request.method().to_string();
        return admin_glue::handle_admin(request, env, &method).await;
    }

    let config = GatewayConfig::from_env(env).ok();
    let db = env.d1("DB").ok().map(D1Db::new);
    let header = request.headers().get("authorization").ok().flatten();
    let token = bearer_token(header.as_deref()).unwrap_or("");

    // Env keys keep working for local/dev; database `gw_` tokens are the
    // account-scoped path and resolve the routing owner.
    let mut owner: Option<String> = None;
    let mut authorized = config
        .as_ref()
        .map(|config| config.authenticate(token))
        .unwrap_or(false);
    if !authorized {
        if let Some(db) = &db {
            if let Some(record) = gateway_d1::token_user(db, token, now_ms()).await {
                let _ = gnvipi_store::touch_token(db, &record.id, now_ms()).await;
                owner = Some(record.user_id.clone());
                authorized = true;
            }
        }
    }
    if !authorized {
        return error_json(
            401,
            "authentication_error",
            "invalid or missing gateway API key",
        );
    }

    match (request.method(), path.as_str()) {
        (Method::Get, "/v1/models") => {
            list_models(db.as_ref(), owner.as_deref(), config.as_ref()).await
        }
        (Method::Post, "/v1/chat/completions") => {
            proxy_chat(request, env, db.as_ref(), owner.as_deref(), config.as_ref()).await
        }
        _ => error_json(404, "not_found", "unknown route"),
    }
}

fn now_ms() -> i64 {
    worker::Date::now().as_millis() as i64
}

async fn list_models(
    db: Option<&D1Db>,
    owner: Option<&str>,
    config: Option<&GatewayConfig>,
) -> Result<Response> {
    if let Some(db) = db {
        if let Ok(entries) = gateway_d1::catalog(db, owner).await {
            if !entries.is_empty() {
                let data: Vec<Value> = entries
                    .into_iter()
                    .map(|(model, provider)| json!({"id": model, "object": "model", "owned_by": provider}))
                    .collect();
                return Response::from_json(&json!({"object": "list", "data": data}));
            }
        }
    }
    match config {
        Some(config) => list_models_env(config),
        None => Response::from_json(&json!({"object": "list", "data": []})),
    }
}

fn list_models_env(config: &GatewayConfig) -> Result<Response> {
    let data: Vec<Value> = config
        .model_entries()
        .into_iter()
        .map(|(model, provider)| json!({"id": model, "object": "model", "owned_by": provider}))
        .collect();
    Response::from_json(&json!({"object": "list", "data": data}))
}

async fn proxy_chat(
    mut request: Request,
    env: &Env,
    db: Option<&D1Db>,
    owner: Option<&str>,
    config: Option<&GatewayConfig>,
) -> Result<Response> {
    let body = request.bytes().await?;
    if body.len() > MAX_BODY_BYTES {
        return error_json(413, "invalid_request", "request body is too large");
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(_) => return error_json(400, "invalid_request", "request body is not valid JSON"),
    };
    let model = payload.get("model").and_then(Value::as_str).unwrap_or("");
    if model.is_empty() {
        return error_json(400, "invalid_request", "model is required");
    }

    if let Some(db) = db {
        match gateway_d1::resolve(env, db, owner, model).await {
            Ok(Some(upstream)) => {
                if upstream.protocol != "openai-chat" {
                    return error_json(
                        502,
                        "upstream_protocol_unavailable",
                        "cross-protocol streaming is not wired for this provider",
                    );
                }
                let mut payload = payload;
                merge_extra_body(&mut payload, &upstream.extra_body);
                let body = match serde_json::to_string(&payload) {
                    Ok(body) => body,
                    Err(_) => return error_json(500, "internal_error", "could not encode request"),
                };
                return send_upstream(body, &upstream.url, &upstream.headers).await;
            }
            Ok(None) => {}
            Err(message) => return error_json(503, "provider_unavailable", &message),
        }
    }

    let Some(config) = config else {
        return error_json(404, "model_not_found", "no provider serves this model");
    };
    let provider = match config.provider_for(model) {
        Some(provider) => provider,
        None => return error_json(404, "model_not_found", "no provider serves this model"),
    };
    let text = match String::from_utf8(body) {
        Ok(text) => text,
        Err(_) => return error_json(400, "invalid_request", "request body must be UTF-8"),
    };
    send_upstream(
        text,
        &provider.chat_url(),
        &[(
            "authorization".into(),
            format!("Bearer {}", provider.api_key),
        )],
    )
    .await
}

fn merge_extra_body(payload: &mut Value, extra: &Value) {
    let (Some(payload), Value::Object(extra)) = (payload.as_object_mut(), extra) else {
        return;
    };
    for (key, value) in extra {
        if key != "model" && key != "stream" {
            payload.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

async fn send_upstream(body: String, url: &str, headers: &[(String, String)]) -> Result<Response> {
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(worker::wasm_bindgen::JsValue::from_str(&body)));
    let mut upstream = Request::new_with_init(url, &init)?;
    upstream
        .headers_mut()?
        .set("content-type", "application/json")?;
    for (name, value) in headers {
        upstream.headers_mut()?.set(name, value)?;
    }

    let mut response = Fetch::Request(upstream).send().await?;
    let status = response.status_code();
    let content_type = response.headers().get("content-type").ok().flatten();

    if content_type
        .as_deref()
        .map(|value| value.starts_with("text/event-stream"))
        .unwrap_or(false)
    {
        let mut out = Response::from_stream(response.stream()?)?.with_status(status);
        out.headers_mut().set("content-type", "text/event-stream")?;
        out.headers_mut().set("cache-control", "no-store")?;
        out.headers_mut().set("x-accel-buffering", "no")?;
        return Ok(out);
    }

    let bytes = response.bytes().await?;
    let mut out = Response::from_bytes(bytes)?.with_status(status);
    if let Some(content_type) = content_type {
        out.headers_mut().set("content-type", &content_type)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str, base_url: &str, models: &[&str], wildcard: bool) -> ProviderConfig {
        ProviderConfig {
            name: name.into(),
            base_url: base_url.into(),
            api_key: format!("{name}-secret"),
            models: models.iter().map(|model| model.to_string()).collect(),
            wildcard,
        }
    }

    fn config() -> GatewayConfig {
        GatewayConfig::new(
            vec!["first".into(), " second ".into(), "".into()],
            vec![
                provider("exact", "https://a.example/v1/", &["model-a"], false),
                provider("any", "https://b.example", &[], true),
            ],
        )
        .expect("valid config")
    }

    #[test]
    fn rejects_empty_configuration() {
        assert!(GatewayConfig::new(vec![], vec![]).is_err());
        assert!(GatewayConfig::new(vec!["k".into()], vec![]).is_err());
    }

    #[test]
    fn authenticates_every_configured_key() {
        let config = config();
        assert!(config.authenticate("first"));
        assert!(config.authenticate("second"));
        assert!(!config.authenticate("first "));
        assert!(!config.authenticate(""));
        assert!(!config.authenticate("FIRST"));
    }

    #[test]
    fn routes_models_to_exact_then_wildcard() {
        let config = config();
        assert_eq!(config.provider_for("model-a").unwrap().name, "exact");
        assert_eq!(config.provider_for("model-b").unwrap().name, "any");
    }

    #[test]
    fn extracts_only_well_formed_bearer_tokens() {
        assert_eq!(bearer_token(Some("Bearer abc")), Some("abc"));
        assert_eq!(bearer_token(Some("bearer abc")), Some("abc"));
        assert_eq!(bearer_token(Some("Bearer")), None);
        assert_eq!(bearer_token(Some("Basic abc")), None);
        assert_eq!(bearer_token(Some("Bearer a b")), None);
        assert_eq!(bearer_token(None), None);
    }

    #[test]
    fn chat_url_trims_trailing_slashes() {
        assert_eq!(
            provider("p", "https://x.example/v1/", &[], true).chat_url(),
            "https://x.example/v1/chat/completions"
        );
    }

    #[test]
    fn model_entries_are_flat_and_provider_owned() {
        let config = config();
        assert_eq!(config.model_entries(), vec![("model-a", "exact")]);
    }
}
