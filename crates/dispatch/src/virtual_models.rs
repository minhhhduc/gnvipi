//! Virtual models: `automode`, `cycle` and prior-response pinning.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::registry::{Resolver, Route, RouteError};

pub const AUTOMODE: &str = "automode";
pub const CYCLE: &str = "cycle";

/// Account/process scope for `automode`: the target alias.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VirtualModels {
    pub automode: Option<String>,
    pub cycle: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomodeError {
    NotConfigured,
    NotFound(RouteError),
    /// The configured target is hidden (disabled for clients).
    TargetHidden(String),
}

impl fmt::Display for AutomodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured => f.write_str("automode target is not configured"),
            Self::NotFound(error) => write!(f, "automode target: {error}"),
            Self::TargetHidden(target) => write!(f, "automode target {target:?} is hidden"),
        }
    }
}

impl std::error::Error for AutomodeError {}

impl VirtualModels {
    /// Resolves `automode` to its configured real model. Requests are forwarded
    /// unchanged to that model; hidden targets are refused.
    pub fn automode_route(&self, resolver: &Resolver) -> Result<Route, AutomodeError> {
        let target = self
            .automode
            .as_deref()
            .ok_or(AutomodeError::NotConfigured)?;
        let route = resolver.resolve(target).map_err(AutomodeError::NotFound)?;
        if route.hidden {
            return Err(AutomodeError::TargetHidden(target.to_owned()));
        }
        Ok(route)
    }
}

/// Statuses that advance `cycle` to the next model.
pub fn cycle_status(status: u16) -> bool {
    status == 404
        || status == 408
        || status == 410
        || status == 429
        || (500..=599).contains(&status)
}

/// Ordered round-robin over configured models. The position advances only on
/// a cycle-triggering failure and survives successes ("keeps that model
/// active"). A new `Cycle` starts at the first model.
#[derive(Debug)]
pub struct Cycle {
    routes: Vec<Route>,
    position: AtomicUsize,
}

impl Cycle {
    pub fn new(routes: Vec<Route>) -> Self {
        Self {
            routes,
            position: AtomicUsize::new(0),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn position(&self) -> usize {
        self.position.load(Ordering::Acquire)
    }

    pub fn current(&self) -> Option<&Route> {
        if self.routes.is_empty() {
            return None;
        }
        self.routes.get(self.position())
    }

    /// Advances after a cycle-triggering failure and yields the new current
    /// route. Returns `None` when the status is not cycle-triggering or the
    /// cycle is empty.
    pub fn advance_on(&self, status: u16) -> Option<&Route> {
        if self.routes.is_empty() || !cycle_status(status) {
            return None;
        }
        let next = (self.position() + 1) % self.routes.len();
        self.position.store(next, Ordering::Release);
        self.current()
    }

    /// Resets to the first model (restart or configuration change).
    pub fn reset(&self) {
        self.position.store(0, Ordering::Release);
    }
}

/// Pins a request that carries `previous_response_id` to the provider/model
/// that produced the prior response, so upstream-side state resolves.
pub fn pin_prior_response<'a>(
    candidates: &'a [Route],
    previous_response_id: &str,
    prior: Option<&'a Route>,
) -> Option<&'a Route> {
    if previous_response_id.is_empty() {
        return candidates.first();
    }
    let Some(prior) = prior else {
        return candidates.first();
    };
    candidates
        .iter()
        .find(|route| {
            route.provider == prior.provider && route.upstream_model == prior.upstream_model
        })
        .or(Some(prior))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{ModelMapping, Provider};

    fn resolver() -> Resolver {
        Resolver::new([
            Provider::new(
                "p",
                vec![
                    ModelMapping::new("a", "a-up"),
                    ModelMapping::new("b", "b-up"),
                    ModelMapping::new("hidden", "h-up").hidden(true),
                ],
            ),
            Provider::new("q", vec![ModelMapping::new("q-model", "q-up")]),
        ])
    }

    #[test]
    fn automode_needs_a_target_and_refuses_hidden_targets() {
        let resolver = resolver();
        let empty = VirtualModels::default();
        assert_eq!(
            empty.automode_route(&resolver),
            Err(AutomodeError::NotConfigured)
        );

        let hidden = VirtualModels {
            automode: Some("hidden".into()),
            ..VirtualModels::default()
        };
        assert_eq!(
            hidden.automode_route(&resolver),
            Err(AutomodeError::TargetHidden("hidden".into()))
        );

        let missing = VirtualModels {
            automode: Some("nope".into()),
            ..VirtualModels::default()
        };
        assert!(matches!(
            missing.automode_route(&resolver),
            Err(AutomodeError::NotFound(_))
        ));

        let good = VirtualModels {
            automode: Some("a".into()),
            ..VirtualModels::default()
        };
        assert_eq!(
            good.automode_route(&resolver).unwrap().upstream_model,
            "a-up"
        );
    }

    #[test]
    fn cycle_status_matches_the_documented_set() {
        for status in [404, 408, 410, 429, 500, 502, 503, 504, 599] {
            assert!(cycle_status(status), "{status}");
        }
        for status in [200, 400, 401, 403, 422, 499] {
            assert!(!cycle_status(status), "{status}");
        }
    }

    fn cycle(routes: Vec<Route>) -> Cycle {
        Cycle::new(routes)
    }

    #[test]
    fn cycle_starts_first_advances_on_triggers_and_wraps() {
        let resolver = resolver();
        let routes = vec![
            resolver.resolve("a").unwrap(),
            resolver.resolve("b").unwrap(),
            resolver.resolve("q-model").unwrap(),
        ];
        let cycle = cycle(routes);
        assert_eq!(cycle.current().unwrap().alias, "a");
        assert_eq!(cycle.advance_on(200), None);
        assert_eq!(cycle.current().unwrap().alias, "a");
        assert_eq!(cycle.advance_on(503).unwrap().alias, "b");
        // Successes keep the active model.
        assert_eq!(cycle.advance_on(200), None);
        assert_eq!(cycle.current().unwrap().alias, "b");
        assert_eq!(cycle.advance_on(429).unwrap().alias, "q-model");
        assert_eq!(cycle.advance_on(404).unwrap().alias, "a");
        cycle.reset();
        assert_eq!(cycle.position(), 0);
        assert_eq!(cycle.current().unwrap().alias, "a");
    }

    #[test]
    fn empty_cycle_has_no_current_route() {
        let cycle = cycle(Vec::new());
        assert!(cycle.is_empty());
        assert!(cycle.current().is_none());
        assert!(cycle.advance_on(503).is_none());
    }

    #[test]
    fn prior_response_pins_the_original_provider() {
        let resolver = resolver();
        let a = resolver.resolve("a").unwrap();
        let b = resolver.resolve("b").unwrap();
        let q = resolver.resolve("q-model").unwrap();
        let candidates = [a.clone(), b.clone(), q.clone()];

        // No prior id: first candidate.
        assert_eq!(
            pin_prior_response(&candidates, "", Some(&q)).unwrap().alias,
            "a"
        );
        // Prior on the same provider: that provider's candidate is chosen.
        assert_eq!(
            pin_prior_response(&candidates, "resp_1", Some(&b))
                .unwrap()
                .alias,
            "b"
        );
        // Prior route is not among candidates: it is still returned.
        let other = Route {
            alias: "other".into(),
            provider: "other".into(),
            upstream_model: "o-up".into(),
            fallbacks: Vec::new(),
            fallback_statuses: Vec::new(),
            hidden: false,
        };
        assert_eq!(
            pin_prior_response(&candidates, "resp_1", Some(&other))
                .unwrap()
                .alias,
            "other"
        );
        // No prior route at all: first candidate.
        assert_eq!(
            pin_prior_response(&candidates, "resp_1", None)
                .unwrap()
                .alias,
            "a"
        );
    }
}
