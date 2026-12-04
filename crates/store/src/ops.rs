//! Store operations over [`Database`].

use std::collections::BTreeMap;

use serde_json::Value;

use gnvipi_security::keyring::{Keyring, KeyringError};

use crate::model::{
    KeyRecord, ModelRecord, ModelState, ProviderRecord, RoutingPrefs, SecretCipher, Settings,
};
use crate::snapshot::Snapshot;
use crate::sql::{boolean, integer, opt_text, text, Database, DbError, Row, SqlValue};

/// Consistent routing snapshot.
pub async fn snapshot(db: &dyn Database) -> Result<Snapshot, DbError> {
    let version_rows = db
        .query("SELECT version FROM config_state WHERE id = 1", &[])
        .await?;
    let version = version_rows
        .first()
        .map(|row| integer(row, "version"))
        .unwrap_or(1);

    let mut providers = Vec::new();
    for row in db
        .query(
            "SELECT id, name, protocol, base_url, proxy_url, enabled, tls,
                    endpoint_paths, forward_headers, headers, extra_body,
                    extensions, max_concurrency, queue_timeout, timeouts
             FROM providers ORDER BY id",
            &[],
        )
        .await?
    {
        providers.push(ProviderRecord {
            id: text(&row, "id"),
            name: text(&row, "name"),
            protocol: text(&row, "protocol"),
            base_url: text(&row, "base_url"),
            proxy_url: text(&row, "proxy_url"),
            enabled: boolean(&row, "enabled"),
            tls: text(&row, "tls"),
            endpoint_paths: json(&row, "endpoint_paths"),
            forward_headers: json(&row, "forward_headers"),
            headers: json(&row, "headers"),
            extra_body: json(&row, "extra_body"),
            extensions: json(&row, "extensions"),
            max_concurrency: integer(&row, "max_concurrency").max(0) as u32,
            queue_timeout_ns: integer(&row, "queue_timeout"),
            timeouts: json(&row, "timeouts"),
        });
    }

    let mut models: BTreeMap<String, Vec<ModelRecord>> = BTreeMap::new();
    for row in db
        .query(
            "SELECT key_id, alias, upstream_model, hidden, fallbacks,
                    fallback_statuses, allow_shadow, legacy_position
             FROM key_models ORDER BY key_id, legacy_position, alias",
            &[],
        )
        .await?
    {
        let model = ModelRecord {
            alias: text(&row, "alias"),
            upstream_model: text(&row, "upstream_model"),
            hidden: boolean(&row, "hidden"),
            fallbacks: string_list(&row, "fallbacks"),
            fallback_statuses: statuses(&row, "fallback_statuses"),
            allow_shadow: boolean(&row, "allow_shadow"),
            legacy_position: integer(&row, "legacy_position") as i32,
        };
        models.entry(text(&row, "key_id")).or_default().push(model);
    }

    let mut keys = Vec::new();
    for row in db
        .query(
            "SELECT id, provider_id, owner_id, name, enabled, auth_scheme,
                    auth_header_name, key_env, key_ref,
                    secret_enc, secret_nonce, secret_kver, secret_last4,
                    created_at, updated_at
             FROM provider_keys ORDER BY provider_id, id",
            &[],
        )
        .await?
    {
        let id = text(&row, "id");
        let secret = match (
            opt_text(&row, "secret_enc"),
            opt_text(&row, "secret_nonce"),
            row.get("secret_kver").and_then(Value::as_i64),
        ) {
            (Some(ciphertext), Some(nonce), Some(key_version)) => Some(SecretCipher {
                ciphertext: unhex(&ciphertext),
                nonce: unhex(&nonce),
                key_version: key_version as i32,
                last4: text(&row, "secret_last4"),
            }),
            _ => None,
        };
        keys.push(KeyRecord {
            id: id.clone(),
            provider_id: text(&row, "provider_id"),
            owner_id: opt_text(&row, "owner_id"),
            name: text(&row, "name"),
            enabled: boolean(&row, "enabled"),
            auth_scheme: text(&row, "auth_scheme"),
            auth_header_name: opt_text(&row, "auth_header_name"),
            key_env: opt_text(&row, "key_env"),
            key_ref: opt_text(&row, "key_ref"),
            secret,
            models: models.remove(&id).unwrap_or_default(),
            created_at: opt_text(&row, "created_at"),
            updated_at: opt_text(&row, "updated_at"),
        });
    }

    let mut settings = Settings::default();
    for row in db.query("SELECT key, value FROM settings", &[]).await? {
        settings
            .values
            .insert(text(&row, "key"), json(&row, "value"));
    }

    let mut model_state = BTreeMap::new();
    for row in db
        .query(
            "SELECT model_id, hidden, (deleted_at IS NOT NULL) AS deleted FROM model_state",
            &[],
        )
        .await?
    {
        model_state.insert(
            text(&row, "model_id"),
            ModelState {
                hidden: boolean(&row, "hidden"),
                deleted: boolean(&row, "deleted"),
            },
        );
    }

    let mut routing_prefs = BTreeMap::new();
    for row in db
        .query(
            "SELECT user_id, auto_model, cycle_models FROM user_routing_prefs",
            &[],
        )
        .await?
    {
        routing_prefs.insert(
            text(&row, "user_id"),
            RoutingPrefs {
                auto_model: text(&row, "auto_model"),
                cycle_models: string_list(&row, "cycle_models"),
            },
        );
    }

    Ok(Snapshot {
        version,
        providers,
        keys,
        settings,
        model_state,
        routing_prefs,
    })
}

pub async fn upsert_provider(db: &dyn Database, provider: &ProviderRecord) -> Result<(), DbError> {
    if provider.id.is_empty() || provider.base_url.is_empty() {
        return Err(DbError::new("provider id and base_url are required"));
    }
    db.execute(
        "INSERT INTO providers
            (id, name, protocol, base_url, proxy_url, enabled, tls,
             endpoint_paths, forward_headers, headers, extra_body,
             extensions, max_concurrency, queue_timeout, timeouts)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
         ON CONFLICT (id) DO UPDATE SET
            name = excluded.name, protocol = excluded.protocol,
            base_url = excluded.base_url, proxy_url = excluded.proxy_url,
            enabled = excluded.enabled, tls = excluded.tls,
            endpoint_paths = excluded.endpoint_paths,
            forward_headers = excluded.forward_headers,
            headers = excluded.headers, extra_body = excluded.extra_body,
            extensions = excluded.extensions,
            max_concurrency = excluded.max_concurrency,
            queue_timeout = excluded.queue_timeout,
            timeouts = excluded.timeouts",
        &[
            provider.id.clone().into(),
            provider.name.clone().into(),
            provider.protocol.clone().into(),
            provider.base_url.clone().into(),
            provider.proxy_url.clone().into(),
            provider.enabled.into(),
            provider.tls.clone().into(),
            to_json(&provider.endpoint_paths),
            to_json(&provider.forward_headers),
            to_json(&provider.headers),
            to_json(&provider.extra_body),
            to_json(&provider.extensions),
            SqlValue::Integer(provider.max_concurrency.into()),
            SqlValue::Integer(provider.queue_timeout_ns),
            to_json(&provider.timeouts),
        ],
    )
    .await?;
    Ok(())
}

pub async fn delete_provider(db: &dyn Database, id: &str) -> Result<bool, DbError> {
    Ok(db
        .execute("DELETE FROM providers WHERE id = ?1", &[id.into()])
        .await?
        > 0)
}

/// Inserts or updates a key. `Some(secret)` seals and replaces the stored
/// credential; `None` leaves an existing secret untouched.
pub async fn upsert_key(
    db: &dyn Database,
    key: &KeyRecord,
    secret: Option<&str>,
    keyring: &Keyring,
) -> Result<(), DbError> {
    if key.id.is_empty() || key.provider_id.is_empty() {
        return Err(DbError::new("key id and provider_id are required"));
    }
    let mut params: Vec<SqlValue> = vec![
        key.id.clone().into(),
        key.provider_id.clone().into(),
        key.owner_id.clone().into(),
        key.name.clone().into(),
        key.enabled.into(),
        key.auth_scheme.clone().into(),
        key.auth_header_name.clone().into(),
        key.key_env.clone().into(),
        key.key_ref.clone().into(),
    ];
    let (sql, update): (&str, &str) = match secret {
        Some(secret) => {
            let (ciphertext, nonce, key_version) = keyring.encrypt(
                secret.as_bytes(),
                &key.id,
                key.scope_owner(),
                &key.auth_scheme,
            )?;
            params.push(hex(&ciphertext).into());
            params.push(hex(&nonce).into());
            params.push(SqlValue::Integer(key_version.into()));
            params.push(last4(secret).into());
            (
                "INSERT INTO provider_keys
                    (id, provider_id, owner_id, name, enabled, auth_scheme,
                     auth_header_name, key_env, key_ref,
                     secret_enc, secret_nonce, secret_kver, secret_last4)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
                 ON CONFLICT (id) DO UPDATE SET
                    name = excluded.name, enabled = excluded.enabled,
                    auth_scheme = excluded.auth_scheme,
                    auth_header_name = excluded.auth_header_name,
                    key_env = excluded.key_env, key_ref = excluded.key_ref,
                    secret_enc = excluded.secret_enc,
                    secret_nonce = excluded.secret_nonce,
                    secret_kver = excluded.secret_kver,
                    secret_last4 = excluded.secret_last4",
                "",
            )
        }
        None => (
            "INSERT INTO provider_keys
                (id, provider_id, owner_id, name, enabled, auth_scheme,
                 auth_header_name, key_env, key_ref)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)
             ON CONFLICT (id) DO UPDATE SET
                name = excluded.name, enabled = excluded.enabled,
                auth_scheme = excluded.auth_scheme,
                auth_header_name = excluded.auth_header_name,
                key_env = excluded.key_env, key_ref = excluded.key_ref",
            "",
        ),
    };
    let _ = update;
    db.execute(sql, &params).await?;
    Ok(())
}

pub async fn upsert_model(
    db: &dyn Database,
    key_id: &str,
    model: &ModelRecord,
) -> Result<(), DbError> {
    let key_rows = db
        .query(
            "SELECT provider_id, owner_id FROM provider_keys WHERE id = ?1",
            &[key_id.into()],
        )
        .await?;
    let key = key_rows
        .first()
        .ok_or_else(|| DbError::new(format!("unknown key {key_id}")))?;
    let fallbacks = Value::Array(
        model
            .fallbacks
            .iter()
            .map(|alias| Value::String(alias.clone()))
            .collect(),
    );
    let statuses = Value::Array(
        model
            .fallback_statuses
            .iter()
            .map(|status| Value::from(*status))
            .collect(),
    );
    db.execute(
        "INSERT INTO key_models
            (key_id, provider_id, owner_id, alias, upstream_model, hidden,
             fallbacks, fallback_statuses, allow_shadow, legacy_position)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
         ON CONFLICT (key_id, alias) DO UPDATE SET
            upstream_model = excluded.upstream_model,
            hidden = excluded.hidden, fallbacks = excluded.fallbacks,
            fallback_statuses = excluded.fallback_statuses,
            allow_shadow = excluded.allow_shadow,
            legacy_position = excluded.legacy_position",
        &[
            key_id.into(),
            text(key, "provider_id").into(),
            opt_text(key, "owner_id").into(),
            model.alias.clone().into(),
            model.upstream_model.clone().into(),
            model.hidden.into(),
            to_json(&fallbacks),
            to_json(&statuses),
            model.allow_shadow.into(),
            SqlValue::Integer(model.legacy_position.into()),
        ],
    )
    .await?;
    Ok(())
}

pub async fn delete_model(db: &dyn Database, key_id: &str, alias: &str) -> Result<bool, DbError> {
    Ok(db
        .execute(
            "DELETE FROM key_models WHERE key_id = ?1 AND alias = ?2",
            &[key_id.into(), alias.into()],
        )
        .await?
        > 0)
}

pub async fn set_setting(db: &dyn Database, key: &str, value: &Value) -> Result<(), DbError> {
    if !matches!(key, "automode" | "cycle" | "search") {
        return Err(DbError::new(format!("unknown setting {key:?}")));
    }
    if !value.is_object() {
        return Err(DbError::new("setting value must be an object"));
    }
    db.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        &[key.into(), to_json(value)],
    )
    .await?;
    Ok(())
}

pub async fn set_model_hidden(
    db: &dyn Database,
    model_id: &str,
    hidden: bool,
) -> Result<(), DbError> {
    db.execute(
        "INSERT INTO model_state (model_id, hidden) VALUES (?1, ?2)
         ON CONFLICT (model_id) DO UPDATE SET hidden = excluded.hidden",
        &[model_id.into(), hidden.into()],
    )
    .await?;
    Ok(())
}

pub async fn set_routing_prefs(
    db: &dyn Database,
    user_id: &str,
    prefs: &RoutingPrefs,
) -> Result<(), DbError> {
    let cycle = Value::Array(
        prefs
            .cycle_models
            .iter()
            .map(|model| Value::String(model.clone()))
            .collect(),
    );
    db.execute(
        "INSERT INTO user_routing_prefs (user_id, auto_model, cycle_models)
         VALUES (?1, ?2, ?3)
         ON CONFLICT (user_id) DO UPDATE SET
            auto_model = excluded.auto_model,
            cycle_models = excluded.cycle_models",
        &[
            user_id.into(),
            prefs.auto_model.clone().into(),
            to_json(&cycle),
        ],
    )
    .await?;
    Ok(())
}

pub async fn config_version(db: &dyn Database) -> Result<i64, DbError> {
    let rows = db
        .query("SELECT version FROM config_state WHERE id = 1", &[])
        .await?;
    Ok(rows.first().map(|row| integer(row, "version")).unwrap_or(1))
}

fn json(row: &Row, column: &str) -> Value {
    row.get(column)
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or(Value::Object(Default::default()))
}

fn to_json(value: &Value) -> SqlValue {
    SqlValue::Text(value.to_string())
}

fn string_list(row: &Row, column: &str) -> Vec<String> {
    row.get(column)
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default()
}

fn statuses(row: &Row, column: &str) -> Vec<u16> {
    row.get(column)
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Vec<i64>>(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|status| u16::try_from(status).ok())
        .collect()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn unhex(text: &str) -> Vec<u8> {
    fn nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0;
    while index + 1 < bytes.len() {
        let Some(high) = nibble(bytes[index]) else {
            break;
        };
        let Some(low) = nibble(bytes[index + 1]) else {
            break;
        };
        out.push(high << 4 | low);
        index += 2;
    }
    out
}

fn last4(secret: &str) -> String {
    let characters: Vec<char> = secret.chars().collect();
    let start = characters.len().saturating_sub(4);
    characters[start..].iter().collect()
}

impl From<KeyringError> for DbError {
    fn from(error: KeyringError) -> Self {
        DbError::new(error.to_string())
    }
}
