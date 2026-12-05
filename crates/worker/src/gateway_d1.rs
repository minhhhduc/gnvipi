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
    /// Status codes the route maps to a failover (empty means the dispatcher
    /// default: 408, 429, 5xx).
    pub fallback_statuses: Vec<u16>,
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

/// Ordered candidates for `model`: the resolved route followed by its
/// transitive fallbacks, each mapped to a concrete upstream. A candidate that
/// cannot be built (missing/undecryptable credential) is skipped so the rest of
/// the chain still serves traffic; if nothing builds, the first error wins.
pub async fn resolve_candidates(
    env: &Env,
    db: &D1Db,
    owner: Option<&str>,
    model: &str,
) -> Result<Vec<Upstream>, String> {
    let snapshot = gnvipi_store::snapshot(db)
        .await
        .map_err(|error| error.to_string())?;
    let mut upstreams = Vec::new();
    let mut first_error: Option<String> = None;
    for route in candidate_routes(&snapshot, owner, model) {
        match upstream_for(env, &snapshot, &route, owner) {
            Ok(upstream) => upstreams.push(upstream),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    match first_error {
        Some(error) if upstreams.is_empty() => Err(error),
        _ => Ok(upstreams),
    }
}

/// First candidate: the historical single-upstream behaviour.
pub async fn resolve(
    env: &Env,
    db: &D1Db,
    owner: Option<&str>,
    model: &str,
) -> Result<Option<Upstream>, String> {
    Ok(resolve_candidates(env, db, owner, model)
        .await?
        .into_iter()
        .next())
}

/// Route plus its transitive fallbacks, in dispatcher order.
fn candidate_routes(
    snapshot: &gnvipi_store::Snapshot,
    owner: Option<&str>,
    model: &str,
) -> Vec<gnvipi_dispatch::Route> {
    let resolver = snapshot.resolver_for(owner);
    let Ok(route) = resolver.resolve(model) else {
        return Vec::new();
    };
    gnvipi_dispatch::chain(&resolver, &route)
}

fn upstream_for(
    env: &Env,
    snapshot: &gnvipi_store::Snapshot,
    route: &gnvipi_dispatch::Route,
    owner: Option<&str>,
) -> Result<Upstream, String> {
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
    Ok(Upstream {
        url,
        headers,
        protocol: provider.protocol.clone(),
        model: route.upstream_model.clone(),
        extra_body: provider.extra_body.clone(),
        fallback_statuses: route.fallback_statuses.clone(),
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_store::{KeyRecord, ModelRecord, ProviderRecord, Snapshot};

    fn two_provider_snapshot() -> Snapshot {
        let mut snapshot = Snapshot::default();
        snapshot.providers.push(ProviderRecord::new(
            "p1",
            "primary",
            "openai-chat",
            "https://primary.test/v1",
        ));
        snapshot.providers.push(ProviderRecord::new(
            "p2",
            "backup",
            "anthropic-messages",
            "https://backup.test",
        ));

        let mut primary = KeyRecord::new("k1", "p1", None, "primary", "none");
        let mut mapping = ModelRecord::new("a", "a-up");
        mapping.fallbacks = vec!["b".into()];
        mapping.fallback_statuses = vec![503];
        primary.models.push(mapping);

        let mut backup = KeyRecord::new("k2", "p2", None, "backup", "none");
        backup.models.push(ModelRecord::new("b", "b-up"));

        snapshot.keys.push(primary);
        snapshot.keys.push(backup);
        snapshot
    }

    #[test]
    fn candidates_follow_the_fallback_chain_in_order() {
        let snapshot = two_provider_snapshot();
        let routes = candidate_routes(&snapshot, None, "a");
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].alias, "a");
        assert_eq!(routes[0].provider, "p1");
        assert_eq!(routes[0].upstream_model, "a-up");
        assert_eq!(routes[0].fallback_statuses, vec![503]);
        assert_eq!(routes[1].alias, "b");
        assert_eq!(routes[1].provider, "p2");
        assert_eq!(routes[1].upstream_model, "b-up");
        assert!(routes[1].fallback_statuses.is_empty());
    }

    #[test]
    fn unknown_model_yields_no_candidates() {
        let snapshot = two_provider_snapshot();
        assert!(candidate_routes(&snapshot, None, "missing").is_empty());
        assert!(candidate_routes(&snapshot, None, "").is_empty());
    }
}
