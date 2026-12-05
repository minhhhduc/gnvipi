//! Admin console backend: access control, sessions, users, tokens, providers,
//! models, config, audit and the embedded SPA assets.
//!
//! Framework-free: callers build a [`Request`] and render a [`Response`]. The
//! worker glue and native tests share the same handler code.

mod assets;
mod audit;
mod auth;
mod chromes;
mod config;
mod http;
mod keys;
mod mail;
mod models;
mod otp;
mod probe;
mod providers;
mod stats;
mod tokens;
mod users;

pub use assets::{asset, ASSETS};
pub use http::{Request, Response};
pub use mail::{Mailer, NoMailer, SentCode};
pub use probe::{FakeProber, NoProber, ProbeResult, Prober};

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
    pub prober: &'a dyn Prober,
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
    // The console shell is static markup: it carries no account data, and the
    // browser needs it before it can sign in. Deep links (`/models`, `/audit`)
    // resolve to the same shell so the client router can take over; the JSON
    // API keeps its own guard.
    if matches!(request.method.as_str(), "GET" | "HEAD") && spa_index_for(&request.path) {
        let shell = assets::asset("/").expect("embedded console shell");
        return Response::new(200, shell.bytes.to_vec())
            .header("Content-Type", shell.content_type)
            .header("Cache-Control", "no-store");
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
        ("GET", "/admin/api/providers") => Some(providers::list(state, access).await),
        ("POST", "/admin/api/providers") => Some(providers::create(state, access, request).await),
        ("POST", "/admin/api/providers/test") => {
            Some(providers::test_unsaved(state, access, request).await)
        }
        ("GET", "/admin/api/models") => Some(models::catalog(state, access).await),
        ("POST", "/admin/api/models") => Some(models::masks(state, access, request).await),
        ("GET", "/admin/api/config/automode") => {
            Some(config::get_automode(state, access, request).await)
        }
        ("POST", "/admin/api/config/automode") => {
            Some(config::set_automode(state, access, request).await)
        }
        ("GET", "/admin/api/config/cycle") => Some(config::get_cycle(state, access, request).await),
        ("POST", "/admin/api/config/cycle") => {
            Some(config::set_cycle(state, access, request).await)
        }
        ("GET", "/admin/api/config/search") => Some(config::get_search(state).await),
        ("POST", "/admin/api/config/search") => {
            Some(config::set_search(state, access, request).await)
        }
        ("GET", "/admin/api/stats") => Some(stats::stats(state, request).await),
        ("GET", "/admin/api/chromes") => Some(chromes::status(state, access)),
        ("POST", "/admin/api/chromes") => Some(chromes::control(state, access)),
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
    let head = segments.next()?;
    match head {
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
        "providers" => {
            let provider_id = segments.next()?;
            let child = segments.next();
            let child_id = segments.next();
            match (method, child, child_id) {
                ("GET", None, None) => Some(providers::get(state, access, provider_id).await),
                ("PUT", None, None) => {
                    Some(providers::update(state, access, provider_id, request).await)
                }
                ("DELETE", None, None) => Some(providers::remove(state, access, provider_id).await),
                ("POST", Some("test"), None) => {
                    Some(providers::test_saved(state, access, provider_id).await)
                }
                ("GET", Some("keys"), None) => Some(keys::list(state, access, provider_id).await),
                ("POST", Some("keys"), None) => {
                    Some(keys::create(state, access, provider_id, request).await)
                }
                ("GET", Some("models"), None) => {
                    Some(models::list_provider_models(state, access, provider_id).await)
                }
                ("POST", Some("models"), None) => {
                    Some(models::create_provider_model(state, access, provider_id, request).await)
                }
                ("PUT", Some("models"), None) => {
                    Some(models::update_provider_model(state, access, provider_id, request).await)
                }
                ("DELETE", Some("models"), None) => {
                    Some(models::delete_provider_model(state, access, provider_id, request).await)
                }
                _ => {
                    let key_id = child_id?;
                    let action = segments.next();
                    match (method, child, action) {
                        ("PUT", Some("keys"), None) => {
                            Some(keys::update(state, access, provider_id, key_id, request).await)
                        }
                        ("DELETE", Some("keys"), None) => {
                            Some(keys::remove(state, access, provider_id, key_id).await)
                        }
                        ("PUT", Some("keys"), Some("owner")) => {
                            Some(keys::set_owner(state, access, provider_id, key_id, request).await)
                        }
                        ("POST", Some("keys"), Some("test")) => {
                            Some(keys::test(state, access, provider_id, key_id).await)
                        }
                        ("POST", Some("keys"), Some("reveal")) => match segments.next() {
                            None => Some(
                                keys::reveal(state, access, provider_id, key_id, request).await,
                            ),
                            Some("request") => {
                                Some(keys::reveal_request(state, access, provider_id, key_id).await)
                            }
                            _ => None,
                        },
                        _ => None,
                    }
                }
            }
        }
        "models" => {
            // Catch-all model id; `restore` is the last segment.
            let remainder: Vec<&str> = segments.collect();
            if remainder.is_empty() {
                return None;
            }
            let restore = remainder.last() == Some(&"restore");
            let id = if restore {
                remainder[..remainder.len() - 1].join("/")
            } else {
                remainder.join("/")
            };
            match method {
                "DELETE" => Some(models::mark_deleted(state, access, &id, false).await),
                "POST" if restore => Some(models::mark_deleted(state, access, &id, true).await),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Guards `/admin` assets with the same access rules as the JSON API.
pub async fn authorize_assets(state: &AdminState<'_>, request: &Request) -> Result<(), Response> {
    auth::authorize(state, request).await.map(|_| ())
}

/// Authenticates and requires the admin role (provider/config/chrome writes).
pub async fn authorize_admin(state: &AdminState<'_>, request: &Request) -> Result<(), Response> {
    let access = auth::authorize(state, request).await?;
    if access.is_admin() || access.actor.kind == auth::ActorKind::Local {
        Ok(())
    } else {
        Err(json(
            403,
            serde_json::json!({"error": "admin role required"}),
        ))
    }
}

/// Returns the signed-in user for cookie/token access, if any.
pub async fn session_user(
    state: &AdminState<'_>,
    request: &Request,
) -> Option<gnvipi_store::UserRecord> {
    auth::authorize(state, request)
        .await
        .ok()
        .and_then(|access| access.user().cloned())
}

/// Whether `path` addresses the console shell rather than the JSON API, an
/// embedded asset or a gateway route. The console lives at the site root and
/// uses clean paths; `/admin` itself is a redirect, handled by the caller.
pub fn spa_index_for(path: &str) -> bool {
    let path = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };
    // Must stay in step with PAGE_PATHS in web/admin/src/lib/router.ts.
    matches!(
        path,
        "/" | "/login"
            | "/playground"
            | "/stats"
            | "/models"
            | "/tokens"
            | "/api"
            | "/usage"
            | "/docs"
            | "/config"
            | "/chromes"
            | "/users"
            | "/audit"
    )
}

/// Resolves the account a playground request acts for.
///
/// Without a requested id the session account is used. Naming a different
/// account is impersonation: only a superuser (or the built-in root) may do it.
pub fn playground_target(
    session_role: &str,
    session_id: &str,
    requested: Option<&str>,
) -> Result<String, &'static str> {
    match requested.map(str::trim).filter(|id| !id.is_empty()) {
        None => Ok(session_id.to_owned()),
        Some(id) if id == session_id => Ok(id.to_owned()),
        Some(id) if matches!(session_role, "root" | "superuser") => Ok(id.to_owned()),
        Some(_) => Err("forbidden"),
    }
}
