//! Workers glue for the Admin Console: D1 store, keyring from the
//! environment, static assets and the JSON API.

use std::collections::BTreeMap;

use gnvipi_admin::{
    asset, authorize_assets, handle, AdminConfig, AdminState, NoMailer, NoProber,
    Request as AdminRequest, Response as AdminResponse,
};
use gnvipi_security::keyring::{decode_master_key, Keyring};
use worker::{Env, Headers, Response, Result};

use crate::d1::D1Db;

fn env_value(env: &Env, name: &str) -> Option<String> {
    env.var(name)
        .map(|value| value.to_string())
        .ok()
        .or_else(|| env.secret(name).ok().map(|secret| secret.to_string()))
}

fn keyring(env: &Env) -> std::result::Result<Keyring, String> {
    let raw = env_value(env, "GNVIPI_MASTER_KEY")
        .ok_or_else(|| "GNVIPI_MASTER_KEY is not configured".to_owned())?;
    let current = decode_master_key(&raw).map_err(|error| error.to_string())?;
    let version = env_value(env, "GNVIPI_MASTER_KEY_VERSION")
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(1);
    let previous: Vec<(i32, Vec<u8>)> = env_value(env, "GNVIPI_MASTER_KEY_PREVIOUS")
        .and_then(|raw| serde_json::from_str::<Vec<serde_json::Value>>(&raw).ok())
        .map(|entries| {
            entries
                .into_iter()
                .filter_map(|entry| {
                    let version = entry.get("version")?.as_i64()? as i32;
                    let key = entry.get("key")?.as_str()?;
                    Some((version, decode_master_key(key).ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    Keyring::new(version, &current, &previous).map_err(|error| error.to_string())
}

fn admin_config(env: &Env, origin: &str) -> AdminConfig {
    AdminConfig {
        admin_token: env_value(env, "GNVIPI_ADMIN_TOKEN").unwrap_or_default(),
        loopback_open: false,
        allowed_origin: env_value(env, "GNVIPI_ADMIN_ORIGIN").unwrap_or_else(|| origin.to_owned()),
        session_idle_minutes: 12 * 60,
        session_absolute_minutes: 7 * 24 * 60,
        max_body_bytes: 1 << 20,
    }
}

fn to_admin_request(
    request: &worker::Request,
    method: &str,
    path: &str,
    body: Vec<u8>,
    ip: Option<String>,
) -> Result<AdminRequest> {
    let mut headers = BTreeMap::new();
    for (name, value) in request.headers().entries() {
        headers.insert(name.to_ascii_lowercase(), value);
    }
    let mut query = BTreeMap::new();
    if let Ok(url) = request.url() {
        for (key, value) in url.query_pairs() {
            query.insert(key.into_owned(), value.into_owned());
        }
    }
    Ok(AdminRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        query,
        headers,
        body,
        // Workers terminates TLS itself; forwarded scheme is not trusted.
        loopback: false,
    })
    .map(|mut request: AdminRequest| {
        if let Some(ip) = ip {
            request.headers.insert("x-real-ip".into(), ip);
        }
        request
    })
}

fn to_worker_response(response: AdminResponse) -> Result<Response> {
    let AdminResponse {
        status,
        headers,
        body,
    } = response;
    let mut out = Response::from_bytes(body)?.with_status(status);
    for (name, value) in headers {
        let _ = out.headers_mut().append(&name, &value);
    }
    Ok(out)
}

pub async fn handle_admin(
    mut request: worker::Request,
    env: &Env,
    method: &str,
) -> Result<Response> {
    let path = request.path();
    let origin = request
        .url()
        .ok()
        .map(|url| format!("{}://{}", url.scheme(), url.host_str().unwrap_or("")))
        .unwrap_or_default();
    let config = admin_config(env, &origin);
    let ip = request.headers().get("cf-connecting-ip").ok().flatten();

    let database = match env.d1("DB") {
        Ok(database) => D1Db::new(database),
        Err(_) => {
            return Ok(Response::from_json(
                &serde_json::json!({"error": "D1 binding DB is missing"}),
            )?
            .with_status(500))
        }
    };
    let keyring = match keyring(env) {
        Ok(keyring) => keyring,
        Err(message) => {
            return Ok(Response::from_json(&serde_json::json!({"error": message}))?.with_status(500))
        }
    };
    let pepper = env_value(env, "GNVIPI_ADMIN_PEPPER").unwrap_or_default();
    let mailer = NoMailer;
    let prober = NoProber;
    let state = AdminState {
        db: &database,
        keyring: &keyring,
        pepper: pepper.as_bytes(),
        config: &config,
        mailer: &mailer,
        prober: &prober,
        now_ms: worker::Date::now().as_millis() as i64,
        ip: ip.as_deref(),
    };

    if let Some(asset) = asset(&path) {
        if method != "GET" && method != "HEAD" {
            return Ok(Response::empty()?.with_status(405));
        }
        let admin_request = to_admin_request(&request, method, &path, Vec::new(), ip.clone())?;
        if let Err(response) = authorize_assets(&state, &admin_request).await {
            return to_worker_response(response);
        }
        return Ok(Response::from_bytes(asset.bytes.to_vec())?
            .with_status(200)
            .with_headers({
                let headers = Headers::new();
                headers.set("Content-Type", asset.content_type)?;
                headers.set("Cache-Control", "no-store")?;
                headers
            }));
    }

    let body = request.bytes().await?;
    let admin_request = to_admin_request(&request, method, &path, body, ip.clone())?;
    let response = handle(&state, &admin_request).await;
    to_worker_response(response)
}
