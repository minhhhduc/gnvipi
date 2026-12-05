//! Port of `internal/gateway/provider/url_validation.go`: the SSRF policy for
//! provider base URLs and outbound requests.
//!
//! Local/LAN services are permitted by default; link-local and cloud-metadata
//! targets are always blocked, and `deny_private` additionally blocks private,
//! loopback, unspecified and multicast addresses. Hostname resolution happens
//! before the dial in Go; the Worker cannot resolve names itself, so the
//! resolved-IP checks apply to literal IP hosts here.

use std::net::{IpAddr, Ipv6Addr};

use url::Url;

/// Cloud metadata host name blocked in every mode.
const METADATA_HOST: &str = "metadata.google.internal";
/// AWS IPv6 instance-metadata address.
const AWS_IPV6_METADATA: Ipv6Addr = Ipv6Addr::new(0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254);

/// Provider URL policy. `deny_private` is stronger than `allow_unsafe` when
/// both are set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UrlPolicy {
    pub allow_unsafe: bool,
    pub deny_private: bool,
}

impl UrlPolicy {
    /// Validates a configured base URL (no query, no fragment).
    pub fn validate(&self, raw: &str) -> Result<(), String> {
        let url = Url::parse(raw).map_err(|_| "must be a valid URL".to_owned())?;
        self.validate_parsed(&url, true)
    }

    /// Validates a request URL; `base` forbids query and fragment.
    pub fn validate_parsed(&self, url: &Url, base: bool) -> Result<(), String> {
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err("must use http or https".into());
        }
        let host = url.host_str().unwrap_or("");
        if host.is_empty() || host.trim_end_matches('.').is_empty() {
            return Err("must include a host".into());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("must not contain userinfo".into());
        }
        if base && (url.query().is_some() || url.fragment().is_some()) {
            return Err("must not include a query or fragment".into());
        }
        if has_empty_port(url.as_str()) {
            return Err("must include a valid port".into());
        }
        self.check_host(host)
    }

    /// Checks a hostname or literal IP.
    pub fn check_host(&self, host: &str) -> Result<(), String> {
        let normalized = host.trim_end_matches('.');
        if normalized.eq_ignore_ascii_case(METADATA_HOST)
            && (!self.allow_unsafe || self.deny_private)
        {
            return Err("cloud metadata upstream is forbidden".into());
        }
        if self.deny_private {
            let lower = normalized.to_ascii_lowercase();
            if lower == "localhost" || lower.ends_with(".localhost") {
                return Err("private upstream is forbidden".into());
            }
        }
        if let Ok(addr) = normalized.parse::<IpAddr>() {
            return self.check_ip(addr);
        }
        Ok(())
    }

    /// Checks one resolved address.
    pub fn check_ip(&self, addr: IpAddr) -> Result<(), String> {
        let addr = unmap(addr);
        let local = is_link_local(addr) || addr == IpAddr::V6(AWS_IPV6_METADATA);
        if local && (!self.allow_unsafe || self.deny_private) {
            return Err("link-local or metadata upstream is forbidden".into());
        }
        if self.deny_private && is_private(addr) {
            return Err("private upstream is forbidden".into());
        }
        Ok(())
    }
}

fn has_empty_port(raw: &str) -> bool {
    // `https://host:` parses as a URL with no port; Go rejects the empty port.
    raw.split_once("://").is_some_and(|(_, rest)| {
        rest.split(['/', '?', '#'])
            .next()
            .is_some_and(|authority| authority.ends_with(':'))
    })
}

fn unmap(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

fn is_link_local(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn is_private(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            v4.is_private() || v4.is_loopback() || v4.is_unspecified() || v4.is_multicast()
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn accepts_http_and_https_base_urls() {
        let policy = UrlPolicy::default();
        assert!(policy.validate("https://api.example.com/v1").is_ok());
        assert!(policy.validate("http://127.0.0.1:8080").is_ok());
    }

    #[test]
    fn rejects_malformed_and_unsafe_urls() {
        let policy = UrlPolicy::default();
        assert!(policy.validate("ftp://example.com").is_err());
        assert!(policy.validate("https://user:pass@example.com").is_err());
        assert!(policy.validate("https://example.com?q=1").is_err());
        assert!(policy.validate("https://example.com/#x").is_err());
        assert!(policy.validate("https://:8080").is_err());
    }

    #[test]
    fn blocks_metadata_and_link_local_always() {
        let policy = UrlPolicy::default();
        assert!(policy.check_host("metadata.google.internal").is_err());
        assert!(policy.check_ip("169.254.169.254".parse().unwrap()).is_err());
        assert!(policy.check_ip("fd00:ec2::254".parse().unwrap()).is_err());
        assert!(policy.check_ip("fe80::1".parse().unwrap()).is_err());
    }

    #[test]
    fn deny_private_blocks_private_and_loopback() {
        let policy = UrlPolicy {
            allow_unsafe: false,
            deny_private: true,
        };
        for host in [
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "127.0.0.1",
            "::1",
            "fc00::1",
        ] {
            assert!(policy.check_host(host).is_err(), "{host}");
        }
        assert!(policy.check_host("localhost").is_err());
        assert!(policy.check_host("app.localhost").is_err());
        assert!(policy.check_host("api.example.com").is_ok());
        assert!(policy.check_host("8.8.8.8").is_ok());
    }

    #[test]
    fn allow_unsafe_permits_private_and_link_local_unless_deny_private() {
        let policy = UrlPolicy {
            allow_unsafe: true,
            deny_private: false,
        };
        assert!(policy.check_host("10.0.0.1").is_ok());
        assert!(policy.check_host("127.0.0.1").is_ok());
        // Go parity: allow_unsafe lifts the link-local ban too.
        assert!(policy.check_host("169.254.169.254").is_ok());
        let deny_private = UrlPolicy {
            allow_unsafe: true,
            deny_private: true,
        };
        assert!(deny_private.check_host("169.254.169.254").is_err());
    }

    #[test]
    fn helpers_match_go_classification() {
        assert!(is_private(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 1))));
        assert!(is_private(IpAddr::V6("fc00::1".parse().unwrap())));
        assert!(!is_private(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    }
}
