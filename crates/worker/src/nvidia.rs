//! NVIDIA Playground catalog: fetch, parse, persist and serve.

use serde_json::{json, Value};
use worker::{Env, Fetch, Method, Request, RequestInit};

use crate::d1::D1Db;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub model: String,
    pub slug: String,
    pub namespace: String,
    pub function_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RescanResult {
    pub added: i64,
    pub updated: i64,
    pub removed: i64,
}

/// Parses the `build.nvidia.com/models` markdown catalog:
/// `- [Display Name](/namespace/slug.md) — description`.
pub fn parse_catalog(html: &str) -> Vec<CatalogEntry> {
    let mut entries: Vec<CatalogEntry> = Vec::new();
    for line in html.lines() {
        let Some(start) = line.find("](") else {
            continue;
        };
        let link = &line[start + 2..];
        let Some(end) = link.find(')') else { continue };
        let target = &link[..end];
        let Some(path) = target.strip_suffix(".md") else {
            continue;
        };
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        if parts.len() != 2 {
            continue;
        }
        let namespace = parts[0];
        let slug = parts[1];
        if namespace.is_empty() || slug.is_empty() {
            continue;
        }
        if entries.iter().any(|entry| entry.slug == slug) {
            continue;
        }
        entries.push(CatalogEntry {
            model: slug.to_owned(),
            slug: slug.to_owned(),
            namespace: namespace.to_owned(),
            // The public catalog page carries no function UUID; the slug is the
            // stable identifier this build persists.
            function_id: slug.to_owned(),
        });
    }
    entries
}

pub fn detect_challenge(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("hcaptcha") || lower.contains("cf-challenge") || lower.contains("captcha")
}

/// Operator-provided cookie for captcha-gated catalog sessions.
pub fn champion_cookie(raw: &str) -> Option<(String, String)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    Some(("cookie".to_owned(), raw.to_owned()))
}

/// Catalog source. The HTML page can be captcha-gated for datacenter IPs, so
/// the default is NVIDIA's plain markdown alternate, which is served without a
/// challenge and parses with the same link scanner.
pub fn catalog_url(configured: Option<String>) -> String {
    configured
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| "https://build.nvidia.com/models.md".to_owned())
}

pub async fn fetch_catalog(env: &Env) -> Result<String, String> {
    let url = catalog_url(
        env.var("GNVIPI_NVIDIA_CATALOG_URL")
            .map(|value| value.to_string())
            .ok(),
    );
    let mut init = RequestInit::new();
    init.with_method(Method::Get);
    let mut request = Request::new_with_init(&url, &init).map_err(|e| e.to_string())?;
    let headers = request.headers_mut().map_err(|e| e.to_string())?;
    headers
        .set("user-agent", "gnvipi-rust-gateway/0.1")
        .map_err(|e| e.to_string())?;
    if let Some((name, value)) = champion_cookie(
        &env.var("GNVIPI_CAPTCHA_CHAMPION")
            .map(|value| value.to_string())
            .unwrap_or_default(),
    ) {
        let _ = headers.set(&name, &value);
    }
    let mut response = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status_code() == 403 || response.status_code() == 429 {
        if !url.ends_with(".md") {
            if let Ok(markdown) = fetch_markdown(env, &format!("{url}.md")).await {
                if !detect_challenge(&markdown) {
                    return Ok(markdown);
                }
            }
        }
        if let Some(rendered) = browser_rendering(env, &url).await {
            if !detect_challenge(&rendered) {
                return Ok(rendered);
            }
        }
    }
    response.text().await.map_err(|e| e.to_string())
}

async fn fetch_markdown(env: &Env, url: &str) -> Result<String, String> {
    let mut init = RequestInit::new();
    init.with_method(Method::Get);
    let mut request = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    let headers = request.headers_mut().map_err(|e| e.to_string())?;
    let _ = headers.set("user-agent", "gnvipi-rust-gateway/0.1");
    if let Some((name, value)) = champion_cookie(
        &env.var("GNVIPI_CAPTCHA_CHAMPION")
            .map(|value| value.to_string())
            .unwrap_or_default(),
    ) {
        let _ = headers.set(&name, &value);
    }
    let mut response = Fetch::Request(request)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if (200..300).contains(&response.status_code()) {
        response.text().await.map_err(|e| e.to_string())
    } else {
        Err(format!(
            "markdown alternate answered {}",
            response.status_code()
        ))
    }
}

async fn browser_rendering(env: &Env, url: &str) -> Option<String> {
    let account = env.var("CLOUDFLARE_ACCOUNT_ID").ok()?.to_string();
    let token = env.secret("CLOUDFLARE_API_TOKEN").ok()?.to_string();
    let endpoint = format!(
        "https://api.cloudflare.com/client/v4/accounts/{account}/browser-rendering/content"
    );
    let body = json!({"url": url});
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(worker::wasm_bindgen::JsValue::from_str(
            &body.to_string(),
        )));
    let mut request = Request::new_with_init(&endpoint, &init).ok()?;
    let headers = request.headers_mut().ok()?;
    let _ = headers.set("authorization", &format!("Bearer {token}"));
    let _ = headers.set("content-type", "application/json");
    if let Some((name, value)) = champion_cookie(
        &env.var("GNVIPI_CAPTCHA_CHAMPION")
            .map(|value| value.to_string())
            .unwrap_or_default(),
    ) {
        let _ = headers.set(&name, &value);
    }
    let mut response = Fetch::Request(request).send().await.ok()?;
    let value: Value = serde_json::from_str(&response.text().await.ok()?).ok()?;
    value
        .get("result")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub async fn rescan(db: &D1Db, entries: &[CatalogEntry]) -> Result<RescanResult, String> {
    use gnvipi_store::{Database, SqlValue};

    let existing = db
        .query("SELECT model FROM nvidia_models", &[])
        .await
        .map_err(|e| e.to_string())?;
    let previous: Vec<String> = existing
        .iter()
        .filter_map(|row| row.get("model").and_then(Value::as_str).map(str::to_owned))
        .collect();

    let mut added = 0i64;
    let mut updated = 0i64;
    for entry in entries {
        let is_new = !previous.iter().any(|model| model == &entry.model);
        db.execute(
            "INSERT INTO nvidia_models (model, slug, namespace, function_id)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (model) DO UPDATE SET
                slug = excluded.slug, namespace = excluded.namespace,
                function_id = excluded.function_id",
            &[
                entry.model.clone().into(),
                entry.slug.clone().into(),
                entry.namespace.clone().into(),
                entry.function_id.clone().into(),
            ],
        )
        .await
        .map_err(|e| e.to_string())?;
        if is_new {
            added += 1;
        } else {
            updated += 1;
        }
    }
    let mut removed = 0i64;
    for model in &previous {
        if !entries.iter().any(|entry| &entry.model == model) {
            db.execute(
                "DELETE FROM nvidia_models WHERE model = ?1",
                &[SqlValue::Text(model.clone())],
            )
            .await
            .map_err(|e| e.to_string())?;
            removed += 1;
        }
    }
    Ok(RescanResult {
        added,
        updated,
        removed,
    })
}

pub async fn playground_models(
    db: &dyn gnvipi_store::Database,
    owner: Option<&str>,
) -> Result<Vec<Value>, String> {
    let snapshot = gnvipi_store::snapshot(db)
        .await
        .map_err(|error| error.to_string())?;
    let mut models: Vec<Value> = Vec::new();
    for provider in &snapshot.providers {
        for key in snapshot
            .keys
            .iter()
            .filter(|key| key.provider_id == provider.id && key.enabled)
            .filter(|key| match owner {
                Some(owner) => key.owner_id.as_deref() == Some(owner) || key.owner_id.is_none(),
                None => key.owner_id.is_none(),
            })
        {
            for model in &key.models {
                let state = snapshot
                    .model_state
                    .get(&model.alias)
                    .copied()
                    .unwrap_or_default();
                if state.deleted || model.hidden || state.hidden {
                    continue;
                }
                models.push(json!({
                    "provider": provider.id,
                    "alias": model.alias,
                    "upstream_model": model.upstream_model,
                    "source": "key",
                }));
            }
        }
    }
    let rows = db
        .query(
            "SELECT model, namespace FROM nvidia_models ORDER BY model",
            &[],
        )
        .await
        .map_err(|error| error.to_string())?;
    for row in rows {
        let Some(id) = row.get("model").and_then(Value::as_str) else {
            continue;
        };
        let state = snapshot.model_state.get(id).copied().unwrap_or_default();
        if state.deleted || state.hidden {
            continue;
        }
        models.push(json!({
            "provider": row.get("namespace").and_then(Value::as_str).unwrap_or("nvidia"),
            "alias": id,
            "upstream_model": id,
            "source": "nvidia",
        }));
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_catalog_links_and_skips_extras() {
        let html = "# Models\n- [Boltz-2](/qc69jvmznzxy/boltz2.md) — Predict structures.\n- [FLUX.1-dev](/qc69jvmznzxy/flux_1-dev.md) — Images.\n- [No link](https://example.com)\n";
        let entries = parse_catalog(html);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].slug, "boltz2");
        assert_eq!(entries[0].namespace, "qc69jvmznzxy");
        assert_eq!(entries[1].model, "flux_1-dev");
    }

    #[test]
    fn default_catalog_uses_the_markdown_alternate() {
        assert_eq!(catalog_url(None), "https://build.nvidia.com/models.md");
        assert_eq!(
            catalog_url(Some("https://example.test/models".into())),
            "https://example.test/models"
        );
    }

    #[test]
    fn champion_cookie_is_optional_and_passed_verbatim() {
        assert_eq!(champion_cookie("  "), None);
        assert_eq!(
            champion_cookie("cf_clearance=abc"),
            Some(("cookie".into(), "cf_clearance=abc".into()))
        );
    }

    #[test]
    fn detects_captcha_challenges() {
        assert!(detect_challenge("<div class=\"hcaptcha\"></div>"));
        assert!(detect_challenge("cf-challenge running"));
        assert!(!detect_challenge("<h1>Models</h1>"));
    }
}
