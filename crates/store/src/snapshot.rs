//! Routing snapshot: database rows converted once, then read lock-free.

use std::collections::BTreeMap;

use gnvipi_dispatch::{ModelMapping, Provider, Resolver, Route, VirtualModels};

use crate::model::{KeyRecord, ModelState, ProviderRecord, RoutingPrefs, Settings};

/// Consistent view of everything routing needs.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub version: i64,
    pub providers: Vec<ProviderRecord>,
    pub keys: Vec<KeyRecord>,
    pub settings: Settings,
    pub model_state: BTreeMap<String, ModelState>,
    pub routing_prefs: BTreeMap<String, RoutingPrefs>,
}

impl Snapshot {
    /// Resolver scoped to one account: shared keys plus that account's keys.
    /// Disabled providers/keys and deleted models are excluded; global hidden
    /// state is merged into the mapping.
    pub fn resolver_for(&self, owner: Option<&str>) -> Resolver {
        let mut providers: Vec<Provider> = Vec::new();
        for provider in self.providers.iter().filter(|provider| provider.enabled) {
            let mut models: Vec<ModelMapping> = Vec::new();
            for key in self
                .keys
                .iter()
                .filter(|key| key.provider_id == provider.id && key.enabled)
                .filter(|key| match owner {
                    Some(owner) => key.owner_id.as_deref() == Some(owner) || key.owner_id.is_none(),
                    None => key.owner_id.is_none(),
                })
            {
                for model in &key.models {
                    let state = self
                        .model_state
                        .get(&model.alias)
                        .copied()
                        .unwrap_or_default();
                    if state.deleted {
                        continue;
                    }
                    models.push(ModelMapping {
                        alias: model.alias.clone(),
                        upstream_model: model.upstream_model.clone(),
                        hidden: model.hidden || state.hidden,
                        fallbacks: model.fallbacks.clone(),
                        fallback_statuses: model.fallback_statuses.clone(),
                        allow_shadow: model.allow_shadow,
                    });
                }
            }
            if !models.is_empty() {
                providers.push(Provider::new(provider.id.clone(), models));
            }
        }
        Resolver::new(providers)
    }

    /// Visible catalog for one account.
    pub fn catalog(&self, owner: Option<&str>) -> Vec<Route> {
        self.resolver_for(owner).catalog()
    }

    /// `automode`/`cycle` configuration: per-account preferences win, then the
    /// process-wide settings rows.
    pub fn virtual_models(&self, owner: Option<&str>) -> VirtualModels {
        let prefs = owner.and_then(|owner| self.routing_prefs.get(owner));
        let automode = prefs
            .map(|prefs| prefs.auto_model.clone())
            .filter(|model| !model.is_empty())
            .or_else(|| self.settings.automode_model().map(str::to_owned));
        let cycle = prefs
            .filter(|prefs| !prefs.cycle_models.is_empty())
            .map(|prefs| prefs.cycle_models.clone())
            .unwrap_or_else(|| self.settings.cycle_models());
        VirtualModels { automode, cycle }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ModelRecord;
    use serde_json::json;

    fn provider(id: &str, enabled: bool) -> ProviderRecord {
        ProviderRecord {
            enabled,
            ..ProviderRecord::new(id, id, "openai-chat", "https://example.test")
        }
    }

    fn key(id: &str, provider: &str, owner: Option<&str>, alias: &str) -> KeyRecord {
        let mut key = KeyRecord::new(id, provider, owner.map(str::to_owned), "k", "none");
        key.models
            .push(ModelRecord::new(alias, format!("{alias}-up")));
        key
    }

    fn sample() -> Snapshot {
        let mut settings = Settings::default();
        settings.values.insert(
            "automode".into(),
            json!({"model": "global-auto", "chat_responses": true}),
        );
        settings
            .values
            .insert("cycle".into(), json!({"models": ["global-a", "global-b"]}));
        let mut routing_prefs = BTreeMap::new();
        routing_prefs.insert(
            "user-1".into(),
            RoutingPrefs {
                auto_model: "user-auto".into(),
                cycle_models: vec!["user-a".into()],
            },
        );
        Snapshot {
            version: 3,
            providers: vec![provider("p", true), provider("off", false)],
            keys: vec![
                key("shared", "p", None, "shared-model"),
                key("mine", "p", Some("user-1"), "my-model"),
                key("theirs", "p", Some("user-2"), "their-model"),
                key("disabled-provider", "off", None, "off-model"),
            ],
            settings,
            model_state: BTreeMap::from([(
                "my-model".to_owned(),
                ModelState {
                    hidden: true,
                    deleted: false,
                },
            )]),
            routing_prefs,
        }
    }

    #[test]
    fn resolver_scopes_keys_to_the_account() {
        let snapshot = sample();
        let anonymous = snapshot.resolver_for(None);
        let aliases: Vec<String> = anonymous
            .catalog()
            .into_iter()
            .map(|route| route.alias)
            .collect();
        assert_eq!(aliases, vec!["shared-model"]);

        let user = snapshot.resolver_for(Some("user-1"));
        assert!(user.resolve("shared-model").is_ok());
        assert!(user.resolve("my-model").is_ok());
        assert!(user.resolve("their-model").is_err());
        assert!(user.resolve("off-model").is_err());
        // Hidden through model_state: routes but leaves the catalog.
        assert!(user.resolve("my-model").unwrap().hidden);
        let visible: Vec<String> = user.catalog().into_iter().map(|r| r.alias).collect();
        assert_eq!(visible, vec!["shared-model"]);
    }

    #[test]
    fn deleted_models_disappear_and_disabled_keys_do_not_route() {
        let mut snapshot = sample();
        snapshot.model_state.insert(
            "shared-model".into(),
            ModelState {
                hidden: false,
                deleted: true,
            },
        );
        let resolver = snapshot.resolver_for(None);
        assert!(resolver.resolve("shared-model").is_err());

        snapshot.keys.iter_mut().for_each(|key| key.enabled = false);
        assert!(snapshot
            .resolver_for(Some("user-1"))
            .resolve("my-model")
            .is_err());
    }

    #[test]
    fn virtual_models_prefer_account_prefs_then_settings() {
        let snapshot = sample();
        let user = snapshot.virtual_models(Some("user-1"));
        assert_eq!(user.automode.as_deref(), Some("user-auto"));
        assert_eq!(user.cycle, vec!["user-a"]);

        let other = snapshot.virtual_models(Some("user-2"));
        assert_eq!(other.automode.as_deref(), Some("global-auto"));
        assert_eq!(other.cycle, vec!["global-a", "global-b"]);

        // A user row with an empty auto model falls back to global settings.
        let mut snapshot = sample();
        if let Some(prefs) = snapshot.routing_prefs.get_mut("user-2") {
            prefs.auto_model.clear();
            prefs.cycle_models.clear();
        }
        let fallback = snapshot.virtual_models(Some("user-2"));
        assert_eq!(fallback.automode.as_deref(), Some("global-auto"));
        assert_eq!(fallback.cycle, vec!["global-a", "global-b"]);
    }

    #[test]
    fn settings_helpers_reject_empty_and_malformed_values() {
        let mut settings = Settings::default();
        settings
            .values
            .insert("automode".into(), json!({"model": ""}));
        settings
            .values
            .insert("cycle".into(), json!({"models": "x"}));
        assert_eq!(settings.automode_model(), None);
        assert!(settings.cycle_models().is_empty());
        assert!(settings.search().is_none());
    }
}
