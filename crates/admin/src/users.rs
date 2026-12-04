//! Users API (superuser-level), including the bootstrap first-superuser path.

use gnvipi_security::auth::{hash_password, validate_password, Params};
use gnvipi_store::{
    append_audit, count_users, create_user, delete_user, list_users, set_password, update_user,
    user_by_id, NewAudit, NewUser, UserRecord,
};
use serde_json::json;

use crate::auth::{Access, ActorKind};
use crate::http::{error, field_error, json as json_response, Request, Response};
use crate::AdminState;

const MAX_LIMIT: i64 = 200;

pub fn clamp_limit(value: i64) -> i64 {
    if value < 1 {
        50
    } else {
        value.min(MAX_LIMIT)
    }
}

fn can_read(access: &Access, target: &str) -> bool {
    access.is_superuser()
        || access.user_id() == Some(target)
        || access.actor.kind == ActorKind::Local
}

fn valid_role(role: &str) -> bool {
    matches!(role, "superuser" | "admin" | "user")
}

fn user_json(user: &UserRecord) -> serde_json::Value {
    json!(user)
}

pub async fn list(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    if !access.is_superuser() {
        return error(403, "superuser role required");
    }
    let limit = clamp_limit(request.query_i64("limit", 50));
    let offset = request.query_i64("offset", 0).max(0);
    match list_users(state.db, limit, offset).await {
        Ok((users, total)) => json_response(
            200,
            json!({
                "users": users,
                "total": total,
                "limit": limit,
                "offset": offset,
            }),
        ),
        Err(err) => error(500, err.to_string()),
    }
}

pub async fn create(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let bootstrap = access.actor.bootstrap;
    if !access.is_superuser() && !bootstrap {
        return error(403, "superuser role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let username = body
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    let role = body.get("role").and_then(|v| v.as_str()).unwrap_or("user");
    let email = body
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let display_name = body
        .get("display_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    if bootstrap {
        let users = count_users(state.db).await.unwrap_or(1);
        if users > 0 {
            return error(403, "bootstrap is closed");
        }
        if role != "superuser" {
            return field_error(400, "role", "the bootstrap account must be a superuser");
        }
    }
    let length = username.chars().count();
    if !(3..=64).contains(&length) {
        return field_error(400, "username", "Username must be 3–64 characters");
    }
    if display_name.chars().count() > 200 {
        return field_error(
            400,
            "display_name",
            "Display name must be at most 200 characters",
        );
    }
    if !valid_role(role) {
        return field_error(400, "role", "Role must be superuser, admin or user");
    }
    let email_local = email
        .and_then(|email| email.split('@').next())
        .unwrap_or("");
    if let Err(err) = validate_password(password, username, email_local) {
        return field_error(400, "password", err.to_string());
    }
    let hash = match hash_password(password, Params::default(), state.pepper) {
        Ok(hash) => hash,
        Err(_) => return error(500, "could not hash the password"),
    };

    let id = new_id();
    let actor_id = access.user_id();
    let created = NewUser {
        id: &id,
        username,
        email,
        display_name,
        role,
        password_hash: &hash,
        must_change_password: false,
        created_by: actor_id,
        now_ms: state.now_ms,
    };
    if let Err(err) = create_user(state.db, &created).await {
        let message = err.to_string();
        if message.contains("UNIQUE") {
            return field_error(409, "username", "That username or email is already taken");
        }
        return error(400, message);
    }
    let _ = append_audit(
        state.db,
        &NewAudit {
            actor_type: if bootstrap { "token" } else { "user" },
            actor_id,
            user_id: Some(&id),
            key_id: None,
            provider_id: None,
            request_id: None,
            action: if bootstrap {
                "user.root.create"
            } else {
                "user.create"
            },
            target_type: "user",
            target_id: Some(&id),
            ip: state.ip,
            details: json!({"username": username, "role": role}),
            now_ms: state.now_ms,
        },
    )
    .await;
    match user_by_id(state.db, &id).await {
        Ok(Some(user)) => json_response(201, user_json(&user)),
        _ => error(500, "created user is missing"),
    }
}

pub async fn get(state: &AdminState<'_>, access: &Access, id: &str) -> Response {
    if !can_read(access, id) {
        return error(403, "forbidden");
    }
    match user_by_id(state.db, id).await {
        Ok(Some(user)) => json_response(200, user_json(&user)),
        Ok(None) => error(404, "user not found"),
        Err(err) => error(500, err.to_string()),
    }
}

pub async fn update(
    state: &AdminState<'_>,
    access: &Access,
    id: &str,
    request: &Request,
) -> Response {
    if !can_read(access, id) {
        return error(403, "forbidden");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let existing = match user_by_id(state.db, id).await {
        Ok(Some(user)) => user,
        Ok(None) => return error(404, "user not found"),
        Err(err) => return error(500, err.to_string()),
    };
    let self_edit = access.user_id() == Some(id);
    let display_name = body
        .get("display_name")
        .and_then(|v| v.as_str())
        .unwrap_or(&existing.display_name);
    let email = match body.get("email") {
        Some(serde_json::Value::Null) => None,
        Some(value) => value.as_str(),
        None => existing.email.as_deref(),
    };
    let role = body
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or(&existing.role);
    let status = body
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or(&existing.status);
    let must_change = body
        .get("must_change_password")
        .and_then(|v| v.as_bool())
        .unwrap_or(existing.must_change_password);

    if !access.is_superuser() && !self_edit {
        return error(403, "superuser role required");
    }
    if self_edit && (role != existing.role || status != existing.status) {
        return error(403, "you cannot change your own role or status");
    }
    if role == "root" {
        return error(403, "the root role is not assignable");
    }
    if !valid_role(role) {
        return field_error(400, "role", "Role must be superuser, admin or user");
    }
    if display_name.chars().count() > 200 {
        return field_error(
            400,
            "display_name",
            "Display name must be at most 200 characters",
        );
    }
    match update_user(state.db, id, email, display_name, role, status, must_change).await {
        Ok(true) => match user_by_id(state.db, id).await {
            Ok(Some(user)) => {
                let _ = append_audit(
                    state.db,
                    &NewAudit {
                        actor_type: "user",
                        actor_id: access.user_id(),
                        user_id: Some(id),
                        key_id: None,
                        provider_id: None,
                        request_id: None,
                        action: "user.update",
                        target_type: "user",
                        target_id: Some(id),
                        ip: state.ip,
                        details: json!({"role": role, "status": status}),
                        now_ms: state.now_ms,
                    },
                )
                .await;
                json_response(200, user_json(&user))
            }
            _ => error(500, "user disappeared"),
        },
        Ok(false) => error(404, "user not found"),
        Err(err) => {
            let message = err.to_string();
            if message.contains("root account") {
                json_response(403, json!({"code": "root_protected", "error": message}))
            } else if message.contains("last active superuser") {
                error(409, message)
            } else {
                error(400, message)
            }
        }
    }
}

pub async fn delete(state: &AdminState<'_>, access: &Access, id: &str) -> Response {
    if !access.is_superuser() {
        return error(403, "superuser role required");
    }
    match delete_user(state.db, id).await {
        Ok(true) => {
            let _ = append_audit(
                state.db,
                &NewAudit {
                    actor_type: "user",
                    actor_id: access.user_id(),
                    user_id: Some(id),
                    key_id: None,
                    provider_id: None,
                    request_id: None,
                    action: "user.delete",
                    target_type: "user",
                    target_id: Some(id),
                    ip: state.ip,
                    details: json!({}),
                    now_ms: state.now_ms,
                },
            )
            .await;
            json_response(200, json!({"deleted": id}))
        }
        Ok(false) => error(404, "user not found"),
        Err(err) => {
            let message = err.to_string();
            if message.contains("root account") {
                json_response(403, json!({"code": "root_protected", "error": message}))
            } else if message.contains("last active superuser") {
                error(409, message)
            } else {
                error(400, message)
            }
        }
    }
}

pub async fn reset_password(
    state: &AdminState<'_>,
    access: &Access,
    id: &str,
    request: &Request,
) -> Response {
    if !access.is_superuser() {
        return error(403, "superuser role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    let target = match user_by_id(state.db, id).await {
        Ok(Some(user)) => user,
        Ok(None) => return error(404, "user not found"),
        Err(err) => return error(500, err.to_string()),
    };
    let email_local = target
        .email
        .as_deref()
        .and_then(|email| email.split('@').next())
        .unwrap_or("");
    if let Err(err) = validate_password(password, &target.username, email_local) {
        return field_error(400, "password", err.to_string());
    }
    let hash = match hash_password(password, Params::default(), state.pepper) {
        Ok(hash) => hash,
        Err(_) => return error(500, "could not hash the password"),
    };
    match set_password(state.db, id, &hash, true, state.now_ms).await {
        Ok(true) => {
            let _ = append_audit(
                state.db,
                &NewAudit {
                    actor_type: "user",
                    actor_id: access.user_id(),
                    user_id: Some(id),
                    key_id: None,
                    provider_id: None,
                    request_id: None,
                    action: "user.password.reset",
                    target_type: "user",
                    target_id: Some(id),
                    ip: state.ip,
                    details: json!({}),
                    now_ms: state.now_ms,
                },
            )
            .await;
            Response::new(204, Vec::new())
        }
        Ok(false) => error(404, "user not found"),
        Err(err) => error(500, err.to_string()),
    }
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
