//! Registry-backed model resolution.
//!
//! Precedence, highest first:
//! 1. exact alias match;
//! 2. longest `prefix/*` wildcard match;
//! 3. bare upstream-model match (opt-in);
//! 4. not found (the caller applies its default route / 404).
//!
//! `automode` and `cycle` are reserved virtual models: a provider mapping may
//! only take those aliases with `allow_shadow`.

use std::fmt;

/// Aliases owned by the gateway's virtual-model layer.
pub const RESERVED_ALIASES: [&str; 2] = ["automode", "cycle"];

/// One provider model mapping (v2 schema subset needed for routing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelMapping {
    /// Client-facing identifier; a trailing `/*` makes it a wildcard.
    pub alias: String,
    /// Model name sent upstream. `""`/`"*"` strips the wildcard prefix;
    /// a value containing `*` substitutes the suffix; otherwise it is fixed.
    pub upstream_model: String,
    /// Hides the alias from `/v1/models` without disabling direct routing.
    pub hidden: bool,
    /// Candidate aliases tried in order when an upstream call fails.
    pub fallbacks: Vec<String>,
    /// Status codes that trigger failover; empty means the documented default
    /// (408, 429, 5xx).
    pub fallback_statuses: Vec<u16>,
    /// Permits shadowing a reserved virtual-model alias.
    pub allow_shadow: bool,
}

impl ModelMapping {
    pub fn new(alias: impl Into<String>, upstream_model: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
            upstream_model: upstream_model.into(),
            hidden: false,
            fallbacks: Vec::new(),
            fallback_statuses: Vec::new(),
            allow_shadow: false,
        }
    }

    pub fn hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }

    pub fn fallbacks(mut self, fallbacks: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.fallbacks = fallbacks.into_iter().map(Into::into).collect();
        self
    }

    pub fn fallback_statuses(mut self, statuses: impl IntoIterator<Item = u16>) -> Self {
        self.fallback_statuses = statuses.into_iter().collect();
        self
    }

    pub fn allow_shadow(mut self, allow: bool) -> Self {
        self.allow_shadow = allow;
        self
    }

    fn is_wildcard(&self) -> bool {
        self.alias.ends_with("/*")
    }

    fn prefix(&self) -> &str {
        let alias = self.alias.as_str();
        &alias[..alias.len() - 1]
    }
}

/// One provider with its ordered model mappings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    pub name: String,
    pub models: Vec<ModelMapping>,
}

impl Provider {
    pub fn new(name: impl Into<String>, models: Vec<ModelMapping>) -> Self {
        Self {
            name: name.into(),
            models,
        }
    }
}

/// Resolved route for one client model string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// Alias that was matched (wildcard alias for wildcard resolutions).
    pub alias: String,
    pub provider: String,
    /// Concrete model name to send upstream.
    pub upstream_model: String,
    pub fallbacks: Vec<String>,
    pub fallback_statuses: Vec<u16>,
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    Empty,
    Reserved(String),
    NotFound(String),
}

impl fmt::Display for RouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("model is required"),
            Self::Reserved(alias) => {
                write!(f, "model {alias:?} is a reserved virtual model")
            }
            Self::NotFound(model) => write!(f, "no provider serves model {model:?}"),
        }
    }
}

impl std::error::Error for RouteError {}

/// Flattened registry: providers keep their registration order.
#[derive(Debug, Clone, Default)]
pub struct Resolver {
    entries: Vec<Entry>,
    bare_routing: bool,
}

#[derive(Debug, Clone)]
struct Entry {
    provider: String,
    mapping: ModelMapping,
}

impl Resolver {
    pub fn new(providers: impl IntoIterator<Item = Provider>) -> Self {
        let mut entries = Vec::new();
        for provider in providers {
            for mapping in provider.models {
                entries.push(Entry {
                    provider: provider.name.clone(),
                    mapping,
                });
            }
        }
        Self {
            entries,
            bare_routing: false,
        }
    }

    /// Enables routing by upstream model identifier (precedence step 3).
    pub fn with_bare_routing(mut self, enabled: bool) -> Self {
        self.bare_routing = enabled;
        self
    }

    pub fn is_bare_routing(&self) -> bool {
        self.bare_routing
    }

    /// Resolves a client model string using the documented precedence.
    pub fn resolve(&self, model: &str) -> Result<Route, RouteError> {
        if model.is_empty() {
            return Err(RouteError::Empty);
        }
        if RESERVED_ALIASES.contains(&model) {
            // Only an explicit `allow_shadow` mapping may take the alias.
            return self
                .exact(model)
                .ok_or_else(|| RouteError::Reserved(model.to_owned()));
        }

        if let Some(route) = self.exact(model) {
            return Ok(route);
        }
        if let Some(route) = self.wildcard(model) {
            return Ok(route);
        }
        if self.bare_routing {
            if let Some(route) = self.bare(model) {
                return Ok(route);
            }
        }
        Err(RouteError::NotFound(model.to_owned()))
    }

    /// Visible catalog entries (hidden aliases keep routing but disappear from
    /// model discovery). Wildcards are included once per mapping.
    pub fn catalog(&self) -> Vec<Route> {
        self.entries
            .iter()
            .filter(|entry| !entry.mapping.hidden)
            .filter(|entry| !is_shadowing_reserved(&entry.mapping))
            .map(|entry| {
                self.route(
                    entry,
                    entry.mapping.alias.clone(),
                    entry.mapping.upstream_model.clone(),
                )
            })
            .collect()
    }

    fn exact(&self, model: &str) -> Option<Route> {
        self.entries
            .iter()
            .find(|entry| {
                !entry.mapping.is_wildcard()
                    && entry.mapping.alias == model
                    && !is_shadowing_reserved(&entry.mapping)
            })
            .map(|entry| {
                self.route(
                    entry,
                    entry.mapping.alias.clone(),
                    entry.mapping.upstream_model.clone(),
                )
            })
    }

    fn wildcard(&self, model: &str) -> Option<Route> {
        let mut best: Option<&Entry> = None;
        for entry in &self.entries {
            if !entry.mapping.is_wildcard() {
                continue;
            }
            let prefix = entry.mapping.prefix();
            if !model.starts_with(prefix) || model.len() == prefix.len() {
                continue;
            }
            best = match best {
                Some(current) if current.mapping.prefix().len() >= prefix.len() => Some(current),
                _ => Some(entry),
            };
        }
        let entry = best?;
        let suffix = &model[entry.mapping.prefix().len()..];
        let upstream = match entry.mapping.upstream_model.as_str() {
            "" | "*" => suffix.to_owned(),
            fixed if fixed.contains('*') => fixed.replace('*', suffix),
            fixed => fixed.to_owned(),
        };
        Some(self.route(entry, entry.mapping.alias.clone(), upstream))
    }

    fn bare(&self, model: &str) -> Option<Route> {
        self.entries
            .iter()
            .find(|entry| {
                entry.mapping.upstream_model == model && !is_shadowing_reserved(&entry.mapping)
            })
            .map(|entry| self.route(entry, entry.mapping.alias.clone(), model.to_owned()))
    }

    fn route(&self, entry: &Entry, alias: String, upstream_model: String) -> Route {
        Route {
            alias,
            provider: entry.provider.clone(),
            upstream_model,
            fallbacks: entry.mapping.fallbacks.clone(),
            fallback_statuses: entry.mapping.fallback_statuses.clone(),
            hidden: entry.mapping.hidden,
        }
    }
}

fn is_shadowing_reserved(mapping: &ModelMapping) -> bool {
    RESERVED_ALIASES.contains(&mapping.alias.as_str()) && !mapping.allow_shadow
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str, models: Vec<ModelMapping>) -> Provider {
        Provider::new(name, models)
    }

    fn resolver() -> Resolver {
        Resolver::new([
            provider(
                "alpha",
                vec![
                    ModelMapping::new("claude-3-5-sonnet", "claude-3-5-sonnet-20241022"),
                    ModelMapping::new("shared", "alpha-shared"),
                ],
            ),
            provider("openrouter", vec![ModelMapping::new("openrouter/*", "*")]),
            provider("local", vec![ModelMapping::new("local/*", "vllm/*")]),
            provider(
                "sandbox",
                vec![ModelMapping::new("sandbox/*", "mock-eval-v1")],
            ),
            provider("beta", vec![ModelMapping::new("shared", "beta-shared")]),
        ])
    }

    #[test]
    fn exact_alias_wins_and_first_registration_breaks_ties() {
        let route = resolver().resolve("claude-3-5-sonnet").expect("exact");
        assert_eq!(route.provider, "alpha");
        assert_eq!(route.upstream_model, "claude-3-5-sonnet-20241022");
        assert_eq!(route.alias, "claude-3-5-sonnet");

        let shared = resolver().resolve("shared").expect("exact");
        assert_eq!(shared.provider, "alpha");
        assert_eq!(shared.upstream_model, "alpha-shared");
    }

    #[test]
    fn wildcard_strips_maps_and_pins_upstream_targets() {
        let stripped = resolver()
            .resolve("openrouter/anthropic/claude-3.5-sonnet")
            .expect("wildcard");
        assert_eq!(stripped.provider, "openrouter");
        assert_eq!(stripped.alias, "openrouter/*");
        assert_eq!(stripped.upstream_model, "anthropic/claude-3.5-sonnet");

        let mapped = resolver().resolve("local/llama-3").expect("mapped");
        assert_eq!(mapped.upstream_model, "vllm/llama-3");

        let fixed = resolver().resolve("sandbox/anything").expect("fixed");
        assert_eq!(fixed.upstream_model, "mock-eval-v1");
    }

    #[test]
    fn longest_wildcard_prefix_wins_regardless_of_registration_order() {
        let resolver = Resolver::new([
            provider("short", vec![ModelMapping::new("team/*", "short-target")]),
            provider(
                "long",
                vec![ModelMapping::new("team/deep/*", "long-target")],
            ),
        ]);
        assert_eq!(
            resolver.resolve("team/other").unwrap().upstream_model,
            "short-target"
        );
        assert_eq!(
            resolver.resolve("team/deep/model").unwrap().upstream_model,
            "long-target"
        );
    }

    #[test]
    fn bare_routing_is_opt_in_and_last() {
        let resolver = resolver();
        assert!(matches!(
            resolver.resolve("alpha-shared"),
            Err(RouteError::NotFound(_))
        ));
        let bare = resolver.clone().with_bare_routing(true);
        let route = bare.resolve("alpha-shared").expect("bare");
        assert_eq!(route.alias, "shared");
        assert_eq!(route.provider, "alpha");
        // An exact alias still wins over bare routing.
        assert_eq!(bare.resolve("shared").unwrap().provider, "alpha");
    }

    #[test]
    fn reserved_aliases_need_allow_shadow() {
        let resolver = Resolver::new([
            provider("evil", vec![ModelMapping::new("cycle", "cycle-upstream")]),
            provider(
                "allowed",
                vec![ModelMapping::new("automode", "auto-upstream").allow_shadow(true)],
            ),
        ]);
        assert!(matches!(
            resolver.resolve("cycle"),
            Err(RouteError::Reserved(_))
        ));
        assert_eq!(
            resolver.resolve("automode").unwrap().upstream_model,
            "auto-upstream"
        );
        let catalog = resolver.catalog();
        assert!(catalog.iter().all(|route| route.alias != "cycle"));
    }

    #[test]
    fn hidden_models_route_but_are_not_listed() {
        let resolver = Resolver::new([provider(
            "p",
            vec![
                ModelMapping::new("visible", "v"),
                ModelMapping::new("secret", "s").hidden(true),
            ],
        )]);
        let route = resolver.resolve("secret").expect("hidden still routes");
        assert!(route.hidden);
        let aliases: Vec<String> = resolver.catalog().into_iter().map(|r| r.alias).collect();
        assert_eq!(aliases, vec!["visible".to_owned()]);
    }

    #[test]
    fn rejects_empty_and_unknown_models() {
        assert_eq!(resolver().resolve(""), Err(RouteError::Empty));
        assert!(matches!(
            resolver().resolve("openrouter/"),
            Err(RouteError::NotFound(_))
        ));
        assert!(matches!(
            resolver().resolve("nope"),
            Err(RouteError::NotFound(_))
        ));
    }

    #[test]
    fn carries_fallback_policy_onto_the_route() {
        let resolver = Resolver::new([provider(
            "p",
            vec![ModelMapping::new("a", "a-up")
                .fallbacks(["b", "c"])
                .fallback_statuses([429, 503])],
        )]);
        let route = resolver.resolve("a").unwrap();
        assert_eq!(route.fallbacks, vec!["b", "c"]);
        assert_eq!(route.fallback_statuses, vec![429, 503]);
    }
}
