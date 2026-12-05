//! Workers glue for the Admin Console: D1 store, keyring from the
//! environment, static assets and the JSON API.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use base64::Engine;
use sha2::{Digest, Sha256};

use gnvipi_admin::{
    asset, handle, AdminConfig, AdminState, Request as AdminRequest, Response as AdminResponse,
};
use gnvipi_security::keyring::{decode_master_key, Keyring};
use serde_json::Value;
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

pub async fn handle_admin(request: worker::Request, env: &Env, method: &str) -> Result<Response> {
    let api = request.path().starts_with("/admin/api");
    let response = admin_response(request, env, method).await?;
    Ok(harden(response, api))
}

/// Security headers for every console response (Cloudflare Workers guidance:
/// strict CSP, no sniffing, no framing, no referrer leakage).
fn harden(mut response: Response, api: bool) -> Response {
    let headers = response.headers_mut();
    let _ = headers.set("x-content-type-options", "nosniff");
    let _ = headers.set("referrer-policy", "no-referrer");
    let _ = headers.set("x-frame-options", "DENY");
    let _ = headers.set("permissions-policy", "camera=(), microphone=(), geolocation=()");
    let _ = headers.set(
        "strict-transport-security",
        "max-age=31536000; includeSubDomains",
    );
    let _ = headers.set("content-security-policy", csp_header());
    if api {
        let _ = headers.set("cache-control", "no-store");
    }
    response
}

fn sha_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// The console shell with cache-busting asset URLs so the bundles can be
/// cached forever: a new deploy changes the hash and therefore the URL.
fn shell_html() -> &'static [u8] {
    static SHELL: OnceLock<Vec<u8>> = OnceLock::new();
    SHELL.get_or_init(|| {
        let base = asset("/").map(|asset| asset.bytes).unwrap_or_default();
        let js = asset("/admin/app.js").map(|asset| asset.bytes).unwrap_or_default();
        let css = asset("/admin/app.css").map(|asset| asset.bytes).unwrap_or_default();
        let js_url = format!("/admin/app.js?v={}", &sha_hex(js)[..12]);
        let css_url = format!("/admin/app.css?v={}", &sha_hex(css)[..12]);
        let with_js = replace_bytes(base, b"/admin/app.js", js_url.as_bytes());
        replace_bytes(&with_js, b"/admin/app.css", css_url.as_bytes())
    })
}

fn replace_bytes(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len() + to.len());
    let mut index = 0;
    while index < haystack.len() {
        if haystack[index..].starts_with(from) {
            out.extend_from_slice(to);
            index += from.len();
        } else {
            out.push(haystack[index]);
            index += 1;
        }
    }
    out
}

fn csp_header() -> &'static str {
    static CSP: OnceLock<String> = OnceLock::new();
    CSP.get_or_init(|| {
        let shell = asset("/").map(|asset| asset.bytes).unwrap_or_default();
        let hash = inline_script_hash(shell);
        format!(
            "default-src 'self'; script-src 'self' 'sha256-{hash}'; style-src 'self' 'unsafe-inline';              img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none';              frame-ancestors 'none'; base-uri 'self'; form-action 'self'"
        )
    })
}

/// CSP hashes the exact bytes between `<script>` and `</script>`; the shell
/// carries one inline script (the theme bootstrap).
fn inline_script_hash(html: &[u8]) -> String {
    let text = String::from_utf8_lossy(html);
    let Some(start) = text.find("<script>") else {
        return String::new();
    };
    let after = start + "<script>".len();
    let Some(end) = text[after..].find("</script>") else {
        return String::new();
    };
    base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&html[after..after + end]))
}

fn header_is(request: &worker::Request, name: &str, etag: &str) -> bool {
    request
        .headers()
        .get(name)
        .ok()
        .flatten()
        .map(|value| value.split(',').any(|part| part.trim() == etag))
        .unwrap_or(false)
}

async fn admin_response(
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
    let mailer = super::mailer::transport(
        env,
        env_value(env, "GNVIPI_MAIL_FROM").unwrap_or_default(),
    );
    let prober = super::prober::FetchProber;
    let state = AdminState {
        db: &database,
        keyring: &keyring,
        pepper: pepper.as_bytes(),
        config: &config,
        mailer: mailer.as_ref(),
        prober: &prober,
        now_ms: worker::Date::now().as_millis() as i64,
        ip: ip.as_deref(),
    };

    if let Some(response) = nvidia_routes(&state, &database, env, &mut request, method, &path).await
    {
        return response;
    }

    // The console moved to the site root; keep old bookmarks working.
    if matches!(method, "GET" | "HEAD") && matches!(path.as_str(), "/admin" | "/admin/") {
        let headers = Headers::new();
        headers.set("Location", "/")?;
        headers.set("Cache-Control", "no-store")?;
        return Ok(Response::empty()?
            .with_status(303)
            .with_headers(headers));
    }

    if let Some(entry) = asset(&path) {
        if method != "GET" && method != "HEAD" {
            return Ok(Response::empty()?.with_status(405));
        }
        let shell = entry.path == "/";
        let body = if shell { shell_html() } else { entry.bytes };
        let etag = format!("\"{}\"", sha_hex(body));
        let cache = if shell {
            "no-cache"
        } else {
            "public, max-age=31536000, immutable"
        };
        let headers = Headers::new();
        headers.set("Content-Type", entry.content_type)?;
        headers.set("Cache-Control", cache)?;
        headers.set("ETag", &etag)?;
        if header_is(&request, "if-none-match", &etag) {
            return Ok(Response::empty()?.with_status(304).with_headers(headers));
        }
        return Ok(Response::from_bytes(body.to_vec())?
            .with_status(200)
            .with_headers(headers));
    }

    let body = request.bytes().await?;
    let admin_request = to_admin_request(&request, method, &path, body, ip.clone())?;
    let response = handle(&state, &admin_request).await;
    to_worker_response(response)
}

async fn nvidia_routes(
    state: &AdminState<'_>,
    db: &D1Db,
    env: &Env,
    request: &mut worker::Request,
    method: &str,
    path: &str,
) -> Option<Result<Response>> {
    let rescan = path == "/admin/api/nvidia/models/rescan" && method == "POST";
    let playground = path == "/admin/api/playground/models" && method == "GET";
    let playground_chat = path == "/admin/api/playground/chat" && method == "POST";
    if !rescan && !playground && !playground_chat {
        return None;
    }
    let admin_request = match to_admin_request(request, method, path, Vec::new(), None) {
        Ok(request) => request,
        Err(error) => return Some(Err(error)),
    };
    if playground || playground_chat {
        let Some(user) = gnvipi_admin::session_user(state, &admin_request).await else {
            return Some(
                Response::from_json(&serde_json::json!({"error": "authentication required"}))
                    .map(|response| response.with_status(401)),
            );
        };
        // The session's own account unless a superuser names another one.
        let requested = admin_request.query.get("user_id").map(String::as_str);
        let owner = match gnvipi_admin::playground_target(&user.role, &user.id, requested) {
            Ok(owner) => owner,
            Err(message) => {
                return Some(
                    Response::from_json(&serde_json::json!({"error": message}))
                        .map(|response| response.with_status(403)),
                )
            }
        };
        if !playground_chat {
            return Some(
                match crate::nvidia::playground_models(db, Some(&owner)).await {
                    Ok(models) => Response::from_json(&serde_json::json!({
                        "models": models, "off": [], "deleted": [], "user_id": owner,
                    })),
                    Err(message) => Response::from_json(&serde_json::json!({"error": message}))
                        .map(|response| response.with_status(500)),
                },
            );
        }
        let body = match request.bytes().await {
            Ok(body) => body,
            Err(error) => return Some(Err(error)),
        };
        let payload: Value = match serde_json::from_slice(&body) {
            Ok(payload) => payload,
            Err(_) => {
                return Some(
                    Response::from_json(&serde_json::json!({"error": "invalid JSON body"}))
                        .map(|response| response.with_status(400)),
                )
            }
        };
        let model = payload.get("model").and_then(Value::as_str).unwrap_or("");
        if model.is_empty() {
            return Some(
                Response::from_json(&serde_json::json!({"error": "model is required"}))
                    .map(|response| response.with_status(400)),
            );
        }
        return Some(crate::inbound::playground_chat(body, env, db, &owner, model).await);
    }
    if let Err(response) = gnvipi_admin::authorize_admin(state, &admin_request).await {
        return Some(to_worker_response(response));
    }
    let html = match crate::nvidia::fetch_catalog(env).await {
        Ok(html) => html,
        Err(message) => {
            return Some(
                Response::from_json(&serde_json::json!({"error": message}))
                    .map(|response| response.with_status(503)),
            )
        }
    };
    if crate::nvidia::detect_challenge(&html) {
        return Some(
            Response::from_json(&serde_json::json!({"error": "captcha required"}))
                .map(|response| response.with_status(503)),
        );
    }
    Some(
        match crate::nvidia::rescan(db, &crate::nvidia::parse_catalog(&html)).await {
            Ok(result) => Response::from_json(&serde_json::json!({
                "added": result.added,
                "updated": result.updated,
                "removed": result.removed,
                "scanned_at": gnvipi_store::iso_from_ms(worker::Date::now().as_millis() as i64),
            })),
            Err(message) => Response::from_json(&serde_json::json!({"error": message}))
                .map(|response| response.with_status(500)),
        },
    )
}
