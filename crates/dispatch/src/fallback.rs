//! Fallback policy: default status triggers, TTFB boundary, chain flattening.

use crate::registry::{Resolver, Route};

/// Upstream failure as seen by the dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub status: Option<u16>,
    /// Dial/TLS/connection reset before any response byte.
    pub network: bool,
}

impl Failure {
    pub fn status(status: u16) -> Self {
        Self {
            status: Some(status),
            network: false,
        }
    }

    pub fn network() -> Self {
        Self {
            status: None,
            network: true,
        }
    }

    pub fn is_network(&self) -> bool {
        self.network
    }
}

/// Whether the client stream has started; failover is only safe before this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitState {
    NotCommitted,
    Committed,
}

/// Failover trigger. An explicit `fallback_statuses` list replaces the default
/// set entirely; network failures always trigger.
pub fn triggers_fallback(failure: &Failure, fallback_statuses: &[u16]) -> bool {
    match failure.status {
        None => failure.network,
        Some(status) => {
            if fallback_statuses.is_empty() {
                status == 408 || status == 429 || (500..=599).contains(&status)
            } else {
                fallback_statuses.contains(&status)
            }
        }
    }
}

/// Failover is allowed only before the first byte is committed to the client.
pub fn may_failover(failure: &Failure, committed: CommitState, fallback_statuses: &[u16]) -> bool {
    committed == CommitState::NotCommitted && triggers_fallback(failure, fallback_statuses)
}

/// Flattens a route and its transitive fallbacks into ordered candidates,
/// visiting each alias at most once so cycles and diamonds terminate.
pub fn chain(resolver: &Resolver, start: &Route) -> Vec<Route> {
    fn visit(
        resolver: &Resolver,
        alias: &str,
        visited: &mut Vec<String>,
        candidates: &mut Vec<Route>,
    ) {
        if visited.iter().any(|seen| seen == alias) {
            return;
        }
        let Ok(route) = resolver.resolve(alias) else {
            // Unknown fallback aliases are configuration errors; skip them so
            // the rest of the chain still works.
            return;
        };
        visited.push(alias.to_owned());
        candidates.push(route.clone());
        for fallback in &route.fallbacks {
            visit(resolver, fallback, visited, candidates);
        }
    }

    let mut candidates = vec![start.clone()];
    let mut visited = vec![start.alias.clone()];
    for fallback in &start.fallbacks {
        visit(resolver, fallback, &mut visited, &mut candidates);
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{ModelMapping, Provider};

    #[test]
    fn default_statuses_follow_the_documented_set() {
        let none: &[u16] = &[];
        assert!(triggers_fallback(&Failure::status(408), none));
        assert!(triggers_fallback(&Failure::status(429), none));
        for status in [500, 502, 503, 504, 599] {
            assert!(triggers_fallback(&Failure::status(status), none));
        }
        for status in [400, 401, 403, 404, 410, 422, 499] {
            assert!(
                !triggers_fallback(&Failure::status(status), none),
                "{status}"
            );
        }
        assert!(triggers_fallback(&Failure::network(), none));
    }

    #[test]
    fn explicit_statuses_replace_the_default_set() {
        let explicit = [404u16, 410];
        assert!(triggers_fallback(&Failure::status(404), &explicit));
        assert!(triggers_fallback(&Failure::status(410), &explicit));
        assert!(!triggers_fallback(&Failure::status(429), &explicit));
        assert!(!triggers_fallback(&Failure::status(500), &explicit));
        // Network failures are not status-coded and always fail over.
        assert!(triggers_fallback(&Failure::network(), &explicit));
    }

    #[test]
    fn committed_streams_never_fail_over() {
        let failure = Failure::status(503);
        assert!(may_failover(&failure, CommitState::NotCommitted, &[]));
        assert!(!may_failover(&failure, CommitState::Committed, &[]));
    }

    fn resolver() -> Resolver {
        Resolver::new([Provider::new(
            "p",
            vec![
                ModelMapping::new("a", "a-up").fallbacks(["b", "c"]),
                ModelMapping::new("b", "b-up").fallbacks(["d"]),
                ModelMapping::new("c", "c-up").fallbacks(["a", "d"]),
                ModelMapping::new("d", "d-up"),
            ],
        )])
    }

    #[test]
    fn chain_flattens_transitively_and_stops_cycles() {
        let resolver = resolver();
        let start = resolver.resolve("a").unwrap();
        let aliases: Vec<String> = chain(&resolver, &start)
            .into_iter()
            .map(|route| route.alias)
            .collect();
        assert_eq!(aliases, vec!["a", "b", "d", "c"]);
    }

    #[test]
    fn chain_skips_unresolvable_fallbacks() {
        let resolver = Resolver::new([Provider::new(
            "p",
            vec![
                ModelMapping::new("a", "a-up").fallbacks(["missing", "b"]),
                ModelMapping::new("b", "b-up"),
            ],
        )]);
        let start = resolver.resolve("a").unwrap();
        let aliases: Vec<String> = chain(&resolver, &start)
            .into_iter()
            .map(|route| route.alias)
            .collect();
        assert_eq!(aliases, vec!["a", "b"]);
    }

    #[test]
    fn chain_of_a_cycle_terminates() {
        let resolver = Resolver::new([Provider::new(
            "p",
            vec![
                ModelMapping::new("x", "x-up").fallbacks(["y"]),
                ModelMapping::new("y", "y-up").fallbacks(["x"]),
            ],
        )]);
        let start = resolver.resolve("x").unwrap();
        assert_eq!(chain(&resolver, &start).len(), 2);
    }
}
