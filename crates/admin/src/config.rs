//! Virtual-model configuration: automode, cycle and web search.

use serde_json::{json, Value};

use crate::auth::Access;
use crate::http::{error, field_error, json as json_response, Request, Response};
use crate::AdminState;

async fn load_snapshot(state: &AdminState<'_>) -> Result<gnvipi_store::Snapshot, Response> {
    gnvipi_store::snapshot(state.db)
        .await
        .map_err(|err| error(500, err.to_string()))
}

/// Account whose settings are addressed: `?user_id=` (superuser only) or self.
fn target_user(access: &Access, request: &Request) -> Result<Option<String>, Response> {
    let Some(requested) = request.query.get("user_id") else {
        return Ok(access.user_id().map(str::to_owned));
    };
    if requested.is_empty() || access.user_id() == Some(requested.as_str()) {
        return Ok(access.user_id().map(str::to_owned));
    }
    if !access.is_superuser() {
        return Err(error(
            403,
            "superuser role required to edit another account",
        ));
    }
    Ok(Some(requested.clone()))
}

fn setting_bool(snapshot: &gnvipi_store::Snapshot, key: &str, field: &str) -> bool {
    snapshot
        .settings
        .values
        .get(key)
        .and_then(|value| value.get(field))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub async fn get_automode(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let user = match target_user(access, request) {
        Ok(user) => user,
        Err(response) => return response,
    };
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let virtual_models = snapshot.virtual_models(user.as_deref());
    json_response(
        200,
        json!({
            "model": virtual_models.automode.unwrap_or_default(),
            "chat_responses": setting_bool(&snapshot, "automode", "chat_responses"),
        }),
    )
}

pub async fn set_automode(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let user = match target_user(access, request) {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(user) = user else {
        return error(403, "an account is required");
    };
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    if !model.is_empty() && model != "cycle" {
        match snapshot.resolver_for(Some(&user)).resolve(model) {
            Ok(route) if !route.hidden => {}
            _ => return field_error(400, "model", "Choose an enabled model or cycle"),
        }
    }
    let mut prefs = snapshot
        .routing_prefs
        .get(&user)
        .cloned()
        .unwrap_or_default();
    prefs.auto_model = model.to_owned();
    if let Err(err) = gnvipi_store::set_routing_prefs(state.db, &user, &prefs).await {
        return error(500, err.to_string());
    }
    if let Some(chat_responses) = body.get("chat_responses").and_then(Value::as_bool) {
        if !access.is_admin() {
            return error(403, "admin role required to change chat_responses");
        }
        let mut value = snapshot
            .settings
            .values
            .get("automode")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({"model": ""}));
        if let Some(object) = value.as_object_mut() {
            object.insert("chat_responses".into(), chat_responses.into());
        }
        if let Err(err) = gnvipi_store::set_setting(state.db, "automode", &value).await {
            return error(500, err.to_string());
        }
    }
    json_response(200, json!({"model": model}))
}

pub async fn get_cycle(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let user = match target_user(access, request) {
        Ok(user) => user,
        Err(response) => return response,
    };
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let virtual_models = snapshot.virtual_models(user.as_deref());
    let available: Vec<String> = snapshot
        .catalog(user.as_deref())
        .into_iter()
        .map(|route| route.alias)
        .collect();
    let current = virtual_models.cycle.first().cloned().unwrap_or_default();
    json_response(
        200,
        json!({
            "name": "cycle",
            "models": virtual_models.cycle,
            "available": available,
            "current": current,
        }),
    )
}

pub async fn set_cycle(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    let user = match target_user(access, request) {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(user) = user else {
        return error(403, "an account is required");
    };
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let models: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if models.len() > 64 {
        return field_error(400, "models", "At most 64 models may be in the cycle");
    }
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let resolver = snapshot.resolver_for(Some(&user));
    for model in &models {
        if model == "cycle" || resolver.resolve(model).is_err() {
            return field_error(
                400,
                "models",
                "Every cycle model must resolve for this account",
            );
        }
    }
    let mut prefs = snapshot
        .routing_prefs
        .get(&user)
        .cloned()
        .unwrap_or_default();
    prefs.cycle_models = models.clone();
    if let Err(err) = gnvipi_store::set_routing_prefs(state.db, &user, &prefs).await {
        return error(500, err.to_string());
    }
    json_response(200, json!({"name": "cycle", "models": models}))
}

pub async fn get_search(state: &AdminState<'_>) -> Response {
    let snapshot = match load_snapshot(state).await {
        Ok(snapshot) => snapshot,
        Err(response) => return response,
    };
    let url = snapshot
        .settings
        .search()
        .and_then(|value| value.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    json_response(200, json!({"url": url}))
}

pub async fn set_search(state: &AdminState<'_>, access: &Access, request: &Request) -> Response {
    if !access.is_admin() {
        return error(403, "admin role required");
    }
    let body = match request.json() {
        Ok(body) => body,
        Err(response) => return response,
    };
    let url = body.get("url").and_then(Value::as_str).unwrap_or("").trim();
    if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
        return field_error(400, "url", "Search URL must be http(s)");
    }
    if let Err(err) = gnvipi_store::set_setting(state.db, "search", &json!({"url": url})).await {
        return error(500, err.to_string());
    }
    json_response(200, json!({"url": url}))
}
