//! D1-backed gateway routing for tokens, catalog and upstream selection.

use gnvipi_security::keyring::{decode_master_key, Keyring};
use serde_json::Value;
use worker::Env;

use crate::D1Db;

pub struct Upstream {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub protocol: String,
    pub model: String,
    pub extra_body: Value,
}

fn env_value(env: &Env, name: &str) -> Option<String> {
    env.var(name)
        .map(|value| value.to_string())
        .ok()
        .or_else(|| env.secret(name).ok().map(|secret| secret.to_string()))
}

pub fn keyring(env: &Env) -> Option<Keyring> {
    let raw = env_value(env, "GNVIPI_MASTER_KEY")?;
    let current = decode_master_key(&raw).ok()?;
    let version = env_value(env, "GNVIPI_MASTER_KEY_VERSION")
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(1);
    let previous: Vec<(i32, Vec<u8>)> = env_value(env, "GNVIPI_MASTER_KEY_PREVIOUS")
        .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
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
    Keyring::new(version, &current, &previous).ok()
}

/// Looks up an active gateway token by its SHA-256 hex digest.
pub async fn token_user(db: &D1Db, token: &str, now_ms: i64) -> Option<gnvipi_store::TokenRecord> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(token.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    gnvipi_store::token_by_hash(db, &hex, now_ms)
        .await
        .ok()
        .flatten()
        .filter(|record| record.kind == "gateway")
}

pub async fn resolve(
    env: &Env,
    db: &D1Db,
    owner: Option<&str>,
    model: &str,
) -> Result<Option<Upstream>, String> {
    let snapshot = gnvipi_store::snapshot(db)
        .await
        .map_err(|error| error.to_string())?;
    let resolver = snapshot.resolver_for(owner);
    let route = match resolver.resolve(model) {
        Ok(route) => route,
        Err(_) => return Ok(None),
    };
    let provider = snapshot
        .providers
        .iter()
        .find(|provider| provider.id == route.provider)
        .ok_or_else(|| "provider disappeared".to_owned())?;

    let key = snapshot
        .keys
        .iter()
        .filter(|key| key.provider_id == route.provider && key.enabled)
        .filter(|key| match owner {
            Some(owner) => key.owner_id.as_deref() == Some(owner) || key.owner_id.is_none(),
            None => key.owner_id.is_none(),
        })
        .find(|key| {
            key.models.iter().any(|mapping| {
                mapping.alias == route.alias || mapping.upstream_model == route.upstream_model
            })
        })
        .ok_or_else(|| "no usable credential for this model".to_owned())?;

    let mut headers: Vec<(String, String)> = Vec::new();
    let secret = if key.auth_scheme == "none" {
        None
    } else if let Some(cipher) = &key.secret {
        let keyring = keyring(env).ok_or_else(|| "master key is not configured".to_owned())?;
        let decrypted = keyring
            .decrypt(
                &cipher.ciphertext,
                &cipher.nonce,
                &key.id,
                key.scope_owner(),
                &key.auth_scheme,
                cipher.key_version,
            )
            .map_err(|error| error.to_string())?;
        Some(String::from_utf8(decrypted).map_err(|_| "credential is not UTF-8".to_owned())?)
    } else if let Some(env_name) = &key.key_env {
        env_value(env, env_name)
    } else {
        None
    };
    if let Some(secret) = secret {
        match key.auth_scheme.as_str() {
            "bearer" => headers.push(("authorization".into(), format!("Bearer {secret}"))),
            "header" => headers.push((
                key.auth_header_name
                    .clone()
                    .unwrap_or_else(|| "x-api-key".into()),
                secret,
            )),
            "basic" => headers.push(("authorization".into(), format!("Basic {secret}"))),
            _ => {}
        }
    }
    if let Value::Object(map) = &provider.headers {
        for (name, value) in map {
            if let Some(value) = value.as_str() {
                headers.push((name.to_lowercase(), value.to_owned()));
            }
        }
    }

    let endpoint = provider
        .endpoint_paths
        .get(provider.protocol.as_str())
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| default_path(&provider.protocol));
    let url = format!("{}{}", provider.base_url.trim_end_matches('/'), endpoint);
    Ok(Some(Upstream {
        url,
        headers,
        protocol: provider.protocol.clone(),
        model: route.upstream_model.clone(),
        extra_body: provider.extra_body.clone(),
    }))
}

/// Visible catalog in `/v1/models` shape.
pub async fn catalog(db: &D1Db, owner: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let snapshot = gnvipi_store::snapshot(db)
        .await
        .map_err(|error| error.to_string())?;
    Ok(snapshot
        .catalog(owner)
        .into_iter()
        .map(|route| (route.alias, route.provider))
        .collect())
}

fn default_path(protocol: &str) -> String {
    match protocol {
        "anthropic-messages" => "/messages".into(),
        "openai-responses" => "/responses".into(),
        _ => "/chat/completions".into(),
    }
}
