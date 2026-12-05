//! Row types shared by the store, the snapshot and the admin API.

use std::collections::BTreeMap;

use serde_json::Value;

use gnvipi_security::keyring::{Keyring, KeyringError, ZERO_SCOPE_OWNER};

/// One `providers` row (v2 admin schema).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderRecord {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub proxy_url: String,
    pub enabled: bool,
    pub tls: String,
    pub endpoint_paths: Value,
    pub forward_headers: Value,
    pub headers: Value,
    pub extra_body: Value,
    pub extensions: Value,
    pub max_concurrency: u32,
    /// Queue wait deadline in nanoseconds (Go duration storage).
    pub queue_timeout_ns: i64,
    pub timeouts: Value,
}

impl ProviderRecord {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        protocol: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            protocol: protocol.into(),
            base_url: base_url.into(),
            proxy_url: String::new(),
            enabled: true,
            tls: "default".into(),
            endpoint_paths: Value::Object(Default::default()),
            forward_headers: Value::Array(Vec::new()),
            headers: Value::Object(Default::default()),
            extra_body: Value::Object(Default::default()),
            extensions: Value::Object(Default::default()),
            max_concurrency: 0,
            queue_timeout_ns: 0,
            timeouts: Value::Object(Default::default()),
        }
    }
}

/// One `key_models` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRecord {
    pub alias: String,
    pub upstream_model: String,
    pub hidden: bool,
    pub fallbacks: Vec<String>,
    pub fallback_statuses: Vec<u16>,
    pub allow_shadow: bool,
    pub legacy_position: i32,
}

impl ModelRecord {
    pub fn new(alias: impl Into<String>, upstream_model: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
            upstream_model: upstream_model.into(),
            hidden: false,
            fallbacks: Vec::new(),
            fallback_statuses: Vec::new(),
            allow_shadow: false,
            legacy_position: 0,
        }
    }
}

/// Global `model_state` override.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelState {
    pub hidden: bool,
    pub deleted: bool,
}

/// Sealed credential columns of a `provider_keys` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretCipher {
    pub ciphertext: Vec<u8>,
    pub nonce: Vec<u8>,
    pub key_version: i32,
    pub last4: String,
}

/// One `provider_keys` row plus its mapped models.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyRecord {
    pub id: String,
    pub provider_id: String,
    pub owner_id: Option<String>,
    pub name: String,
    pub enabled: bool,
    pub auth_scheme: String,
    pub auth_header_name: Option<String>,
    pub key_env: Option<String>,
    pub key_ref: Option<String>,
    pub secret: Option<SecretCipher>,
    pub models: Vec<ModelRecord>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

impl KeyRecord {
    pub fn new(
        id: impl Into<String>,
        provider_id: impl Into<String>,
        owner_id: Option<String>,
        name: impl Into<String>,
        auth_scheme: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            provider_id: provider_id.into(),
            owner_id,
            name: name.into(),
            enabled: true,
            auth_scheme: auth_scheme.into(),
            auth_header_name: None,
            key_env: None,
            key_ref: None,
            secret: None,
            models: Vec::new(),
            created_at: None,
            updated_at: None,
        }
    }

    pub fn scope_owner(&self) -> &str {
        self.owner_id.as_deref().unwrap_or(ZERO_SCOPE_OWNER)
    }

    /// Opens the stored credential. `Ok(None)` means the row has no sealed
    /// secret (env/ref schemes).
    pub fn decrypt_secret(&self, keyring: &Keyring) -> Result<Option<String>, KeyringError> {
        let Some(secret) = &self.secret else {
            return Ok(None);
        };
        let plaintext = keyring.decrypt(
            &secret.ciphertext,
            &secret.nonce,
            &self.id,
            self.scope_owner(),
            &self.auth_scheme,
            secret.key_version,
        )?;
        String::from_utf8(plaintext)
            .map(Some)
            .map_err(|_| KeyringError::InvalidCiphertext)
    }
}

/// Global `settings` rows (`automode`, `cycle`, `search`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub values: BTreeMap<String, Value>,
}

impl Settings {
    pub fn automode_model(&self) -> Option<&str> {
        self.values
            .get("automode")
            .and_then(|value| value.get("model"))
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
    }

    pub fn cycle_models(&self) -> Vec<String> {
        self.values
            .get("cycle")
            .and_then(|value| value.get("models"))
            .and_then(Value::as_array)
            .map(|models| {
                models
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn search(&self) -> Option<&Value> {
        self.values.get("search")
    }
}

/// One `user_routing_prefs` row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoutingPrefs {
    pub auto_model: String,
    pub cycle_models: Vec<String>,
}
