//! Admin console backend: access control, sessions, users, tokens, providers,
//! models, config, audit and the embedded SPA assets.
//!
//! Framework-free: callers build a [`Request`] and render a [`Response`]. The
//! worker glue and native tests share the same handler code.

mod assets;
mod audit;
mod auth;
mod http;
mod mail;
mod tokens;
mod users;

pub use assets::{asset, ASSETS};
pub use http::{Request, Response};
pub use mail::{Mailer, NoMailer, SentCode};

use gnvipi_security::keyring::Keyring;
use gnvipi_store::Database;

use auth::Access;
use http::json;

/// Console configuration.
#[derive(Debug, Clone)]
pub struct AdminConfig {
    /// `-admin-token`/`GNVIPI_ADMIN_TOKEN`; empty disables token access.
    pub admin_token: String,
    /// Loopback binds without a token are open (file-mode behaviour).
    pub loopback_open: bool,
    /// Expected browser origin, e.g. `https://gw.example.com`.
    pub allowed_origin: String,
    pub session_idle_minutes: i64,
    pub session_absolute_minutes: i64,
    pub max_body_bytes: usize,
}

impl Default for AdminConfig {
    fn default() -> Self {
        Self {
            admin_token: String::new(),
            loopback_open: true,
            allowed_origin: String::new(),
            session_idle_minutes: 12 * 60,
            session_absolute_minutes: 7 * 24 * 60,
            max_body_bytes: 1 << 20,
        }
    }
}

/// Everything a handler needs for one request.
pub struct AdminState<'a> {
    pub db: &'a dyn Database,
    pub keyring: &'a Keyring,
    pub pepper: &'a [u8],
    pub config: &'a AdminConfig,
    pub mailer: &'a dyn Mailer,
    pub now_ms: i64,
    pub ip: Option<&'a str>,
}

pub async fn handle(state: &AdminState<'_>, request: &Request) -> Response {
    // Accept `path?query` for callers (and tests) that do not split it first.
    let mut owned;
    let request = if request.path.contains('?') {
        owned = request.clone();
        let (path, query) = owned
            .path
            .split_once('?')
            .map(|(path, query)| (path.to_owned(), query.to_owned()))
            .unwrap_or_default();
        owned.path = path;
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            owned
                .query
                .insert(percent_decode(key), percent_decode(value));
        }
        &owned
    } else {
        request
    };

    if request.path == "/admin/api" || request.path == "/admin/api/" {
        return json(404, serde_json::json!({"error": "not found"}));
    }
    if !request.path.starts_with("/admin/api/") {
        return json(404, serde_json::json!({"error": "not found"}));
    }
    if request.body.len() > state.config.max_body_bytes {
        return json(413, serde_json::json!({"error": "request body too large"}));
    }

    // Sign-in is the only unauthenticated route.
    if request.method == "POST" && request.path.trim_end_matches('/') == "/admin/api/auth/login" {
        return auth::login(state, request).await;
    }

    let access = match auth::authorize(state, request).await {
        Ok(access) => access,
        Err(response) => return response,
    };

    if let Err(response) = auth::check_mutation(state, request, &access) {
        return response;
    }
    if !matches!(request.method.as_str(), "GET" | "HEAD" | "OPTIONS")
        && access.actor.kind == auth::ActorKind::Token
        && !access.actor.bootstrap
        && access.scope() != Some("write")
    {
        return json(403, serde_json::json!({"error": "write scope required"}));
    }

    match route(state, request, &access).await {
        Some(response) => response,
        None => json(404, serde_json::json!({"error": "not found"})),
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    index += 3;
                    continue;
                }
                out.push(bytes[index]);
            }
            b'+' => out.push(b' '),
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn route(state: &AdminState<'_>, request: &Request, access: &Access) -> Option<Response> {
    let path = request.path.trim_end_matches('/');
    let method = request.method.as_str();
    match (method, path) {
        ("GET", "/admin/api/auth/session") => Some(auth::session(state, access, request)),
        ("POST", "/admin/api/auth/login") => Some(auth::login(state, request).await),
        ("POST", "/admin/api/auth/logout") => Some(auth::logout(state, access, request).await),
        ("POST", "/admin/api/auth/password") => {
            Some(auth::change_own_password(state, access, request).await)
        }
        ("GET", "/admin/api/users") => Some(users::list(state, access, request).await),
        ("POST", "/admin/api/users") => Some(users::create(state, access, request).await),
        ("GET", "/admin/api/tokens") => Some(tokens::list(state, access, request).await),
        ("POST", "/admin/api/tokens") => Some(tokens::create(state, access, request).await),
        _ => route_with_id(state, request, access, path).await,
    }
}

async fn route_with_id(
    state: &AdminState<'_>,
    request: &Request,
    access: &Access,
    path: &str,
) -> Option<Response> {
    let method = request.method.as_str();
    let rest = path.strip_prefix("/admin/api/")?;
    let mut segments = rest.split('/');
    match segments.next()? {
        "users" => {
            let id = segments.next()?;
            let tail = segments.next();
            match (method, tail) {
                ("GET", None) => Some(users::get(state, access, id).await),
                ("PUT", None) => Some(users::update(state, access, id, request).await),
                ("DELETE", None) => Some(users::delete(state, access, id).await),
                ("POST", Some("password")) => {
                    Some(users::reset_password(state, access, id, request).await)
                }
                _ => None,
            }
        }
        "tokens" => {
            let id = segments.next()?;
            let action = segments.next();
            let sub = segments.next();
            match (method, action, sub) {
                ("DELETE", None, None) => Some(tokens::revoke(state, access, request, id).await),
                ("POST", Some("reveal"), None) => {
                    Some(tokens::reveal(state, access, request, id).await)
                }
                ("POST", Some("reveal"), Some("request")) => {
                    Some(tokens::reveal_request(state, access, request, id).await)
                }
                _ => None,
            }
        }
        "audit" => Some(audit::list(state, access, request).await),
        _ => None,
    }
}
