//! Postgres implementation over the v2 admin schema.

use std::collections::BTreeMap;
use std::fmt;

use postgres::types::ToSql;
use postgres::{Client, NoTls, Transaction};
use serde_json::Value;

use gnvipi_security::keyring::{Keyring, KeyringError};

use crate::migrations::{run_migrations, MigrationError};
use crate::model::{
    KeyRecord, ModelRecord, ModelState, ProviderRecord, RoutingPrefs, SecretCipher, Settings,
};
use crate::snapshot::Snapshot;

#[derive(Debug)]
pub enum StoreError {
    Postgres(postgres::Error),
    Migration(MigrationError),
    Json(serde_json::Error),
    Keyring(KeyringError),
    Invalid(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Postgres(error) => write!(f, "store: {error}"),
            Self::Migration(error) => write!(f, "store: {error}"),
            Self::Json(error) => write!(f, "store: {error}"),
            Self::Keyring(error) => write!(f, "store: {error}"),
            Self::Invalid(message) => write!(f, "store: {message}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<postgres::Error> for StoreError {
    fn from(error: postgres::Error) -> Self {
        Self::Postgres(error)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<KeyringError> for StoreError {
    fn from(error: KeyringError) -> Self {
        Self::Keyring(error)
    }
}

impl From<MigrationError> for StoreError {
    fn from(error: MigrationError) -> Self {
        Self::Migration(error)
    }
}

/// Blocking Postgres store. Each write bumps `config_state.version` so the
/// snapshot cache can invalidate without polling every table.
pub struct PgStore {
    client: Client,
}

impl PgStore {
    pub fn connect(url: &str) -> Result<Self, StoreError> {
        Ok(Self {
            client: Client::connect(url, NoTls)?,
        })
    }

    pub fn from_client(client: Client) -> Self {
        Self { client }
    }

    pub fn migrate(&mut self) -> Result<usize, StoreError> {
        Ok(run_migrations(&mut self.client)?)
    }

    pub fn config_version(&mut self) -> Result<i64, StoreError> {
        let row = self
            .client
            .query_one("SELECT version FROM config_state WHERE id", &[])?;
        Ok(row.get(0))
    }

    pub fn snapshot(&mut self) -> Result<Snapshot, StoreError> {
        let version = self.config_version()?;

        let mut providers = Vec::new();
        for row in self.client.query(
            "SELECT id, name, protocol, base_url, proxy_url, enabled, tls,
                    endpoint_paths, forward_headers, headers, extra_body,
                    extensions, max_concurrency, queue_timeout, timeouts
             FROM providers ORDER BY id",
            &[],
        )? {
            providers.push(ProviderRecord {
                id: row.get(0),
                name: row.get(1),
                protocol: row.get(2),
                base_url: row.get(3),
                proxy_url: row.get(4),
                enabled: row.get(5),
                tls: row.get(6),
                endpoint_paths: row.get(7),
                forward_headers: row.get(8),
                headers: row.get(9),
                extra_body: row.get(10),
                extensions: row.get(11),
                max_concurrency: row.get::<_, i32>(12).max(0) as u32,
                queue_timeout_ns: row.get(13),
                timeouts: row.get(14),
            });
        }

        let mut models: BTreeMap<String, Vec<ModelRecord>> = BTreeMap::new();
        for row in self.client.query(
            "SELECT key_id::text, alias, upstream_model, hidden, fallbacks,
                    fallback_statuses, allow_shadow, legacy_position
             FROM key_models ORDER BY key_id, legacy_position, alias",
            &[],
        )? {
            let fallbacks: Value = row.get(4);
            let statuses: Value = row.get(5);
            let model = ModelRecord {
                alias: row.get(1),
                upstream_model: row.get(2),
                hidden: row.get(3),
                fallbacks: serde_json::from_value(fallbacks).unwrap_or_default(),
                fallback_statuses: serde_json::from_value::<Vec<i64>>(statuses)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|status| u16::try_from(status).ok())
                    .collect(),
                allow_shadow: row.get(6),
                legacy_position: row.get(7),
            };
            models.entry(row.get(0)).or_default().push(model);
        }

        let mut keys = Vec::new();
        for row in self.client.query(
            "SELECT id::text, provider_id, owner_id::text, name, enabled,
                    auth_scheme, auth_header_name, key_env, key_ref,
                    secret_enc, secret_nonce, secret_kver, secret_last4
             FROM provider_keys ORDER BY provider_id, id",
            &[],
        )? {
            let id: String = row.get(0);
            let ciphertext: Option<Vec<u8>> = row.get(9);
            let nonce: Option<Vec<u8>> = row.get(10);
            let key_version: Option<i32> = row.get(11);
            let last4: Option<String> = row.get(12);
            let secret = match (ciphertext, nonce, key_version) {
                (Some(ciphertext), Some(nonce), Some(key_version)) => Some(SecretCipher {
                    ciphertext,
                    nonce,
                    key_version,
                    last4: last4.unwrap_or_default(),
                }),
                _ => None,
            };
            keys.push(KeyRecord {
                id: id.clone(),
                provider_id: row.get(1),
                owner_id: row.get(2),
                name: row.get(3),
                enabled: row.get(4),
                auth_scheme: row.get(5),
                auth_header_name: row.get(6),
                key_env: row.get(7),
                key_ref: row.get(8),
                secret,
                models: models.remove(&id).unwrap_or_default(),
            });
        }

        let mut settings = Settings::default();
        for row in self.client.query("SELECT key, value FROM settings", &[])? {
            settings.values.insert(row.get(0), row.get(1));
        }

        let mut model_state = BTreeMap::new();
        for row in self.client.query(
            "SELECT model_id, hidden, deleted_at IS NOT NULL FROM model_state",
            &[],
        )? {
            model_state.insert(
                row.get(0),
                ModelState {
                    hidden: row.get(1),
                    deleted: row.get(2),
                },
            );
        }

        let mut routing_prefs = BTreeMap::new();
        for row in self.client.query(
            "SELECT user_id::text, auto_model, cycle_models FROM user_routing_prefs",
            &[],
        )? {
            let cycle_models: Value = row.get(2);
            routing_prefs.insert(
                row.get(0),
                RoutingPrefs {
                    auto_model: row.get(1),
                    cycle_models: serde_json::from_value(cycle_models).unwrap_or_default(),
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

    pub fn upsert_provider(&mut self, provider: &ProviderRecord) -> Result<(), StoreError> {
        if provider.id.is_empty() || provider.base_url.is_empty() {
            return Err(StoreError::Invalid(
                "provider id and base_url are required".into(),
            ));
        }
        let mut tx = self.client.transaction()?;
        tx.execute(
            "INSERT INTO providers
                (id, name, protocol, base_url, proxy_url, enabled, tls,
                 endpoint_paths, forward_headers, headers, extra_body,
                 extensions, max_concurrency, queue_timeout, timeouts)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)
             ON CONFLICT (id) DO UPDATE SET
                name = EXCLUDED.name, protocol = EXCLUDED.protocol,
                base_url = EXCLUDED.base_url, proxy_url = EXCLUDED.proxy_url,
                enabled = EXCLUDED.enabled, tls = EXCLUDED.tls,
                endpoint_paths = EXCLUDED.endpoint_paths,
                forward_headers = EXCLUDED.forward_headers,
                headers = EXCLUDED.headers, extra_body = EXCLUDED.extra_body,
                extensions = EXCLUDED.extensions,
                max_concurrency = EXCLUDED.max_concurrency,
                queue_timeout = EXCLUDED.queue_timeout,
                timeouts = EXCLUDED.timeouts",
            &[
                &provider.id,
                &provider.name,
                &provider.protocol,
                &provider.base_url,
                &provider.proxy_url,
                &provider.enabled,
                &provider.tls,
                &provider.endpoint_paths,
                &provider.forward_headers,
                &provider.headers,
                &provider.extra_body,
                &provider.extensions,
                &(provider.max_concurrency as i32),
                &provider.queue_timeout_ns,
                &provider.timeouts,
            ],
        )?;
        bump(&mut tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_provider(&mut self, id: &str) -> Result<bool, StoreError> {
        let mut tx = self.client.transaction()?;
        let deleted = tx.execute("DELETE FROM providers WHERE id = $1", &[&id])? > 0;
        if deleted {
            bump(&mut tx)?;
        }
        tx.commit()?;
        Ok(deleted)
    }

    /// Inserts or updates one provider key. `Some(secret)` seals and replaces
    /// the credential; `None` leaves any stored secret untouched.
    pub fn upsert_key(
        &mut self,
        key: &KeyRecord,
        secret: Option<&str>,
        keyring: &Keyring,
    ) -> Result<(), StoreError> {
        if key.id.is_empty() || key.provider_id.is_empty() {
            return Err(StoreError::Invalid(
                "key id and provider_id are required".into(),
            ));
        }
        let owner = key.owner_id.as_deref();
        let mut tx = self.client.transaction()?;
        if let Some(secret) = secret {
            let (ciphertext, nonce, key_version) = keyring.encrypt(
                secret.as_bytes(),
                &key.id,
                key.scope_owner(),
                &key.auth_scheme,
            )?;
            let last4 = last4(secret);
            tx.execute(
                "INSERT INTO provider_keys
                    (id, provider_id, owner_id, name, enabled, auth_scheme,
                     auth_header_name, key_env, key_ref,
                     secret_enc, secret_nonce, secret_kver, secret_last4)
                 VALUES ($1::text::uuid,$2,$3::text::uuid,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
                 ON CONFLICT (id) DO UPDATE SET
                    provider_id = EXCLUDED.provider_id,
                    owner_id = EXCLUDED.owner_id, name = EXCLUDED.name,
                    enabled = EXCLUDED.enabled, auth_scheme = EXCLUDED.auth_scheme,
                    auth_header_name = EXCLUDED.auth_header_name,
                    key_env = EXCLUDED.key_env, key_ref = EXCLUDED.key_ref,
                    secret_enc = EXCLUDED.secret_enc,
                    secret_nonce = EXCLUDED.secret_nonce,
                    secret_kver = EXCLUDED.secret_kver,
                    secret_last4 = EXCLUDED.secret_last4",
                &[
                    &key.id,
                    &key.provider_id,
                    &owner,
                    &key.name,
                    &key.enabled,
                    &key.auth_scheme,
                    &key.auth_header_name,
                    &key.key_env,
                    &key.key_ref,
                    &ciphertext,
                    &nonce.to_vec(),
                    &key_version,
                    &last4,
                ],
            )?;
        } else {
            tx.execute(
                "INSERT INTO provider_keys
                    (id, provider_id, owner_id, name, enabled, auth_scheme,
                     auth_header_name, key_env, key_ref)
                 VALUES ($1::text::uuid,$2,$3::text::uuid,$4,$5,$6,$7,$8,$9)
                 ON CONFLICT (id) DO UPDATE SET
                    provider_id = EXCLUDED.provider_id,
                    owner_id = EXCLUDED.owner_id, name = EXCLUDED.name,
                    enabled = EXCLUDED.enabled, auth_scheme = EXCLUDED.auth_scheme,
                    auth_header_name = EXCLUDED.auth_header_name,
                    key_env = EXCLUDED.key_env, key_ref = EXCLUDED.key_ref",
                &[
                    &key.id,
                    &key.provider_id,
                    &owner,
                    &key.name,
                    &key.enabled,
                    &key.auth_scheme,
                    &key.auth_header_name,
                    &key.key_env,
                    &key.key_ref,
                ],
            )?;
        }
        bump(&mut tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_model(&mut self, key_id: &str, model: &ModelRecord) -> Result<(), StoreError> {
        let mut tx = self.client.transaction()?;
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
        let inserted = tx.execute(
            "INSERT INTO key_models
                (key_id, provider_id, owner_id, alias, upstream_model, hidden,
                 fallbacks, fallback_statuses, allow_shadow, legacy_position)
             SELECT $1::text::uuid, provider_id, owner_id, $2, $3, $4, $5, $6, $7, $8
             FROM provider_keys WHERE id = $1::text::uuid
             ON CONFLICT (key_id, alias) DO UPDATE SET
                upstream_model = EXCLUDED.upstream_model,
                hidden = EXCLUDED.hidden, fallbacks = EXCLUDED.fallbacks,
                fallback_statuses = EXCLUDED.fallback_statuses,
                allow_shadow = EXCLUDED.allow_shadow,
                legacy_position = EXCLUDED.legacy_position",
            &[
                &key_id,
                &model.alias,
                &model.upstream_model,
                &model.hidden,
                &fallbacks,
                &statuses,
                &model.allow_shadow,
                &model.legacy_position,
            ],
        )?;
        if inserted == 0 {
            return Err(StoreError::Invalid(format!("unknown key {key_id}")));
        }
        bump(&mut tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_model(&mut self, key_id: &str, alias: &str) -> Result<bool, StoreError> {
        let mut tx = self.client.transaction()?;
        let deleted = tx.execute(
            "DELETE FROM key_models WHERE key_id = $1::text::uuid AND alias = $2",
            &[&key_id, &alias],
        )? > 0;
        if deleted {
            bump(&mut tx)?;
        }
        tx.commit()?;
        Ok(deleted)
    }

    pub fn set_setting(&mut self, key: &str, value: &Value) -> Result<(), StoreError> {
        if !matches!(key, "automode" | "cycle" | "search") {
            return Err(StoreError::Invalid(format!("unknown setting {key:?}")));
        }
        if !value.is_object() {
            return Err(StoreError::Invalid(
                "setting value must be an object".into(),
            ));
        }
        let mut tx = self.client.transaction()?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ($1, $2)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            &[&key, value],
        )?;
        bump(&mut tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_model_hidden(&mut self, model_id: &str, hidden: bool) -> Result<(), StoreError> {
        let mut tx = self.client.transaction()?;
        tx.execute(
            "INSERT INTO model_state (model_id, hidden) VALUES ($1, $2)
             ON CONFLICT (model_id) DO UPDATE SET hidden = EXCLUDED.hidden",
            &[&model_id, &hidden],
        )?;
        bump(&mut tx)?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_routing_prefs(
        &mut self,
        user_id: &str,
        prefs: &RoutingPrefs,
    ) -> Result<(), StoreError> {
        let cycle = Value::Array(
            prefs
                .cycle_models
                .iter()
                .map(|model| Value::String(model.clone()))
                .collect(),
        );
        let mut tx = self.client.transaction()?;
        tx.execute(
            "INSERT INTO user_routing_prefs (user_id, auto_model, cycle_models)
             VALUES ($1::text::uuid, $2, $3)
             ON CONFLICT (user_id) DO UPDATE SET
                auto_model = EXCLUDED.auto_model,
                cycle_models = EXCLUDED.cycle_models",
            &[&user_id, &prefs.auto_model, &cycle],
        )?;
        bump(&mut tx)?;
        tx.commit()?;
        Ok(())
    }
}

fn bump(tx: &mut Transaction<'_>) -> Result<i64, postgres::Error> {
    let row = tx.query_one(
        "UPDATE config_state SET version = version + 1 WHERE id RETURNING version",
        &[],
    )?;
    Ok(row.get(0))
}

fn last4(secret: &str) -> String {
    let characters: Vec<char> = secret.chars().collect();
    let start = characters.len().saturating_sub(4);
    characters[start..].iter().collect()
}

/// Keeps `ToSql` imported for the generic bounds above.
fn _assert_object_safe(_: &dyn ToSql) {}
