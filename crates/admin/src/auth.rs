//! Admin access control, sessions and password endpoints.

use gnvipi_security::auth::{
    hash_password, new_session_token, token_digest, validate_password, verify_password, Params,
};
use gnvipi_security::csrf::{check_origin, new_csrf_token, valid_double_submit};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use gnvipi_store::{
    append_audit, count_users, create_session, failed_attempts_since, lock_user, mark_login,
    record_login, revoke_session, session_user, set_password, touch_session, user_by_username,
    NewAudit, UserRecord,
};
use serde_json::json;

use crate::http::{error, Request, Response};
use crate::AdminState;

pub const SESSION_COOKIE: &str = "gw_session";
pub const CSRF_COOKIE: &str = "gw_csrf";

/// Failed logins allowed inside the window before the account locks.
pub const MAX_FAILED_LOGINS: i64 = 5;
pub const FAILURE_WINDOW_MINUTES: i64 = 15;
pub const LOCKOUT_MINUTES: i64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    User,
    Token,
    Local,
}

#[derive(Debug, Clone)]
pub struct Actor {
    pub kind: ActorKind,
    pub user: Option<UserRecord>,
    /// Only the bootstrap token grants this; it may create the first superuser.
    pub bootstrap: bool,
    /// Admin API-token scope (`read`/`write`); `None` for sessions/local.
    pub scope: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Access {
    pub actor: Actor,
}

impl Access {
    pub fn user(&self) -> Option<&UserRecord> {
        self.actor.user.as_ref()
    }

    pub fn user_id(&self) -> Option<&str> {
        self.user().map(|user| user.id.as_str())
    }

    pub fn role(&self) -> &str {
        match &self.actor.user {
            Some(user) => user.role.as_str(),
            None => "superuser",
        }
    }

    pub fn is_superuser(&self) -> bool {
        matches!(self.role(), "root" | "superuser")
    }

    pub fn is_admin(&self) -> bool {
        self.is_superuser() || self.role() == "admin"
    }

    /// Mutations by a browser session require CSRF; token/local callers do not.
    pub fn needs_csrf(&self) -> bool {
        self.actor.kind == ActorKind::User
    }

    pub fn scope(&self) -> Option<&str> {
        self.actor.scope.as_deref()
    }
}

fn session_hash(raw: &str) -> String {
    let digest = token_digest(raw);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub async fn authorize(state: &AdminState<'_>, request: &Request) -> Result<Access, Response> {
    if !state.config.admin_token.is_empty() {
        let bearer = request
            .header("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .or_else(|| request.header("authorization"))
            .unwrap_or("");
        let header_token = request.header("x-admin-token").unwrap_or("");
        let supplied = if !bearer.is_empty() {
            bearer
        } else {
            header_token
        };
        // Compare digests in constant time so the bootstrap secret does not
        // leak through response timing.
        let matches = !supplied.is_empty()
            && supplied.len() == state.config.admin_token.len()
            && bool::from(
                Sha256::digest(supplied.as_bytes())
                    .ct_eq(&Sha256::digest(state.config.admin_token.as_bytes())),
            );
        if matches {
            let users = count_users(state.db).await.unwrap_or(0);
            if users > 0 {
                // In database mode the configured token is bootstrap-only.
                return Err(error(401, "authentication required"));
            }
            let access = Access {
                actor: Actor {
                    kind: ActorKind::Token,
                    user: None,
                    bootstrap: true,
                    scope: None,
                },
            };
            if !is_bootstrap_route(request) {
                return Err(error(
                    403,
                    "bootstrap token may only create the first superuser",
                ));
            }
            return Ok(access);
        }

        // Database admin tokens are `adm_` API tokens.
        if !supplied.is_empty() {
            let digest = session_hash(supplied);
            if let Ok(Some(token)) =
                gnvipi_store::token_by_hash(state.db, &digest, state.now_ms).await
            {
                if token.kind == "admin" {
                    let user = gnvipi_store::user_by_id(state.db, &token.user_id)
                        .await
                        .ok()
                        .flatten();
                    return Ok(Access {
                        actor: Actor {
                            kind: ActorKind::Token,
                            user,
                            bootstrap: false,
                            scope: token.scope.clone(),
                        },
                    });
                }
            }
            return Err(error(401, "authentication required"));
        }
    }

    if let Some(raw) = request.cookie(SESSION_COOKIE) {
        if let Some(user) = session_user(state.db, &session_hash(raw), state.now_ms)
            .await
            .unwrap_or(None)
        {
            let _ = touch_session(state.db, &session_hash(raw), state.now_ms).await;
            if user.must_change_password && !is_password_change_route(request) {
                return Err(error(403, "password change required"));
            }
            return Ok(Access {
                actor: Actor {
                    kind: ActorKind::User,
                    user: Some(user),
                    bootstrap: false,
                    scope: None,
                },
            });
        }
    }

    if state.config.loopback_open && request.loopback {
        return Ok(Access {
            actor: Actor {
                kind: ActorKind::Local,
                user: None,
                bootstrap: false,
                scope: None,
            },
        });
    }

    Err(error(401, "authentication required"))
}

fn is_bootstrap_route(request: &Request) -> bool {
    request.method == "POST" && request.path.trim_end_matches('/') == "/admin/api/users"
}

fn is_password_change_route(request: &Request) -> bool {
    let path = request.path.trim_end_matches('/');
    matches!(
        (request.method.as_str(), path),
        ("GET", "/admin/api/auth/session")
            | ("POST", "/admin/api/auth/logout")
            | ("POST", "/admin/api/auth/password")
    )
}

fn request_origin(request: &Request) -> Option<String> {
    if let Some(origin) = request.header("origin") {
        return Some(origin.to_owned());
    }
    let referer = request.header("referer")?;
    let rest = referer.split_once("://")?.1;
    let host = rest.split('/').next()?;
    Some(format!("{}://{host}", referer.split_once("://")?.0))
}

pub fn check_mutation(
    state: &AdminState<'_>,
    request: &Request,
    access: &Access,
) -> Result<(), Response> {
    if matches!(request.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
        return Ok(());
    }
    if access.needs_csrf() {
        let cookie = request.cookie(CSRF_COOKIE).unwrap_or("");
        let header = request.header("x-csrf-token").unwrap_or("");
        if !valid_double_submit(cookie, header) {
            return Err(error(403, "csrf token mismatch"));
        }
    }
    let origin = request_origin(request);
    let site = request.header("sec-fetch-site").map(str::to_owned);
    if origin.is_none() && site.is_none() {
        // Non-browser client (curl, SDK): same-origin is the only thing a
        // browser adds; the credential itself still has to be valid.
        return Ok(());
    }
    let expected = if !state.config.allowed_origin.is_empty() {
        state.config.allowed_origin.clone()
    } else {
        let host = request.header("host").unwrap_or("localhost");
        format!("http://{host}")
    };
    let sites: Vec<&str> = site.as_deref().into_iter().collect();
    let origins: Vec<&str> = origin.as_deref().into_iter().collect();
    if check_origin(&sites, &origins, &expected) {
        Ok(())
    } else {
        Err(error(403, "cross-origin request refused"))
    }
}

pub fn session_cookies(
    raw_session: &str,
    csrf: &str,
    loopback: bool,
    max_age: i64,
) -> Vec<(String, String)> {
    let secure = if loopback { "" } else { "; Secure" };
    vec![
        (
            "Set-Cookie".to_owned(),
            format!(
                "{SESSION_COOKIE}={raw_session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
            ),
        ),
        (
            "Set-Cookie".to_owned(),
            format!("{CSRF_COOKIE}={csrf}; Path=/; SameSite=Strict; Max-Age={max_age}{secure}"),
        ),
    ]
}

fn session_payload(user: &UserRecord, csrf: &str) -> serde_json::Value {
    json!({
        "user": user,
        "csrf_token": csrf,
    })
}

pub fn session(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let Some(user) = access.user() else {
        return error(401, "authentication required");
    };
    let csrf = new_csrf_token().unwrap_or_default();
    let max_age = state.config.session_idle_minutes * 60;
    let secure = if request.loopback { "" } else { "; Secure" };
    Response::json(200, &session_payload(user, &csrf))
        .no_store()
        .header(
            "Set-Cookie",
            format!("{CSRF_COOKIE}={csrf}; Path=/; SameSite=Strict; Max-Age={max_age}{secure}"),
        )
}

pub async fn login(state: &AdminState<'_>, request: &Request) -> Response {
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let username = body.get("username").and_then(|v| v.as_str()).unwrap_or("");
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if username.is_empty() || password.is_empty() {
        return error(400, "username and password are required");
    }

    let credential = match user_by_username(state.db, username).await {
        Ok(Some(credential)) => credential,
        Ok(None) => {
            let _ = record_login(state.db, username, state.ip, false, state.now_ms).await;
            return error(401, "invalid credentials");
        }
        Err(err) => return error(500, err.to_string()),
    };
    let user = credential.user;
    if user.status != "active" {
        return error(403, "account is disabled");
    }
    if let Some(locked_until) = &user.locked_until {
        if locked_until.as_str() > gnvipi_store::iso_from_ms(state.now_ms).as_str() {
            return error(403, "account is locked");
        }
    }

    let params = Params::default();
    let verified = verify_password(password, &credential.password_hash, params, state.pepper);
    let (ok, needs_rehash) = verified.unwrap_or_default();
    if !ok {
        let _ = record_login(state.db, username, state.ip, false, state.now_ms).await;
        let window = gnvipi_store::shift_minutes(state.now_ms, -FAILURE_WINDOW_MINUTES);
        let failures = failed_attempts_since(state.db, username, window)
            .await
            .unwrap_or(MAX_FAILED_LOGINS);
        if failures >= MAX_FAILED_LOGINS {
            let until = gnvipi_store::shift_minutes(state.now_ms, LOCKOUT_MINUTES);
            let _ = lock_user(state.db, &user.id, until, failures).await;
            let _ = append_audit(
                state.db,
                &NewAudit {
                    actor_type: "user",
                    actor_id: Some(&user.id),
                    user_id: Some(&user.id),
                    key_id: None,
                    provider_id: None,
                    request_id: None,
                    action: "auth.lockout",
                    target_type: "user",
                    target_id: Some(&user.id),
                    ip: state.ip,
                    details: json!({"failed_attempts": failures}),
                    now_ms: state.now_ms,
                },
            )
            .await;
        }
        return error(401, "invalid credentials");
    }

    if needs_rehash {
        if let Ok(rehashed) = hash_password(password, params, state.pepper) {
            let _ = set_password(state.db, &user.id, &rehashed, false, state.now_ms).await;
        }
    }
    let _ = record_login(state.db, username, state.ip, true, state.now_ms).await;
    let _ = mark_login(state.db, &user.id, state.now_ms).await;

    let raw_session = match new_session_token() {
        Ok(token) => token,
        Err(_) => return error(500, "could not create a session"),
    };
    let csrf = new_csrf_token().unwrap_or_default();
    let max_age = state.config.session_idle_minutes * 60;
    let expires = gnvipi_store::shift_minutes(state.now_ms, state.config.session_idle_minutes);
    let user_agent = request.header("user-agent").unwrap_or("");
    if let Err(err) = create_session(
        state.db,
        &session_hash(&raw_session),
        &user.id,
        expires,
        state.ip,
        user_agent,
        state.now_ms,
    )
    .await
    {
        return error(500, err.to_string());
    }

    let mut response = Response::json(200, &session_payload(&user, &csrf)).no_store();
    for (name, value) in session_cookies(&raw_session, &csrf, request.loopback, max_age) {
        response.with_header(name, value);
    }
    response
}

pub async fn logout(state: &AdminState<'_>, _access: &Access, request: &Request) -> Response {
    if let Some(raw) = request.cookie(SESSION_COOKIE) {
        let _ = revoke_session(state.db, &session_hash(raw)).await;
    }
    let mut response = Response::new(204, Vec::new()).no_store();
    for (name, value) in session_cookies("", "", request.loopback, 0) {
        response.with_header(name, value);
    }
    response
}

pub async fn change_own_password(
    state: &AdminState<'_>,
    access: &Access,
    request: &Request,
) -> Response {
    let Some(actor_user) = access.user() else {
        return error(401, "authentication required");
    };
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    let current = body
        .get("current_password")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let credential = match user_by_username(state.db, &actor_user.username).await {
        Ok(Some(credential)) => credential,
        _ => return error(401, "authentication required"),
    };
    if verify_password(
        current,
        &credential.password_hash,
        Params::default(),
        state.pepper,
    )
    .map(|(ok, _)| !ok)
    .unwrap_or(true)
    {
        return error(403, "current password is incorrect");
    }
    let email_local = actor_user
        .email
        .as_deref()
        .and_then(|email| email.split('@').next())
        .unwrap_or("");
    if let Err(err) = validate_password(password, &actor_user.username, email_local) {
        return error(400, err.to_string());
    }
    let hash = match hash_password(password, Params::default(), state.pepper) {
        Ok(hash) => hash,
        Err(_) => return error(500, "could not hash the password"),
    };
    if let Err(err) = set_password(state.db, &actor_user.id, &hash, false, state.now_ms).await {
        return error(500, err.to_string());
    }
    let _ = append_audit(
        state.db,
        &NewAudit {
            actor_type: "user",
            actor_id: Some(&actor_user.id),
            user_id: Some(&actor_user.id),
            key_id: None,
            provider_id: None,
            request_id: None,
            action: "auth.password.change",
            target_type: "user",
            target_id: Some(&actor_user.id),
            ip: state.ip,
            details: json!({}),
            now_ms: state.now_ms,
        },
    )
    .await;
    Response::new(204, Vec::new()).no_store()
}
