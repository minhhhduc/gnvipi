//! Port of `internal/auth/csrf.go`: the double-submit CSRF token and the
//! Origin / Fetch-Metadata checks used by cookie-authenticated writes.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use subtle::ConstantTimeEq;
use url::{Host, Url};

/// Name of the CSRF cookie (double-submit value).
pub const CSRF_COOKIE_NAME: &str = "gw_csrf";
/// Header carrying the CSRF token on cookie-authenticated writes.
pub const CSRF_HEADER_NAME: &str = "X-CSRF-Token";

/// CSRF token generation failed (no randomness available).
#[derive(Debug, Clone, Copy)]
pub struct CsrfError;

impl std::fmt::Display for CsrfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("auth: could not read random bytes")
    }
}

impl std::error::Error for CsrfError {}

/// Returns 32 random bytes as base64url (no padding).
pub fn new_csrf_token() -> Result<String, CsrfError> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).map_err(|_| CsrfError)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// True when the header and cookie carry the same non-empty value, compared
/// in constant time.
pub fn valid_double_submit(cookie: &str, header: &str) -> bool {
    if cookie.is_empty() || header.is_empty() || cookie.len() != header.len() {
        return false;
    }
    cookie.as_bytes().ct_eq(header.as_bytes()).into()
}

/// Canonicalizes an origin to `scheme://host:port`, rejecting anything that is
/// not a bare http(s) origin.
pub fn normalize_origin(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    // Go rejects any path, query or fragment: only scheme://authority is valid.
    if rest.is_empty() || rest.contains(['/', '?', '#']) {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let port = url.port_or_known_default()?;
    let host = match url.host()? {
        Host::Ipv4(addr) => addr.to_string(),
        Host::Ipv6(addr) => format!("[{addr}]"),
        Host::Domain(domain) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            if domain.is_empty() || domain.contains('%') {
                return None;
            }
            domain
        }
    };
    Some(format!("{scheme}://{host}:{port}"))
}

/// Accepts a cookie-authenticated write only when it carries an Origin equal
/// to `allowed_origin` or, absent Origin, a same-origin `Sec-Fetch-Site`.
/// Repeated or conflicting signals fail closed.
pub fn check_origin(sec_fetch_site: &[&str], origin: &[&str], allowed_origin: &str) -> bool {
    let Some(want) = normalize_origin(allowed_origin) else {
        return false;
    };
    let has_site = !sec_fetch_site.is_empty();
    if has_site
        && (sec_fetch_site.len() != 1 || !sec_fetch_site[0].eq_ignore_ascii_case("same-origin"))
    {
        return false;
    }
    if !origin.is_empty() {
        if origin.len() != 1 {
            return false;
        }
        return normalize_origin(origin[0]).is_some_and(|got| got == want);
    }
    has_site
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_url_safe_and_unique() {
        let a = new_csrf_token().expect("token");
        let b = new_csrf_token().expect("token");
        assert_eq!(a.len(), 43); // 32 bytes -> 43 base64url chars
        assert_ne!(a, b);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn double_submit_requires_an_exact_non_empty_match() {
        assert!(valid_double_submit("abc", "abc"));
        assert!(!valid_double_submit("abc", "abd"));
        assert!(!valid_double_submit("abc", "ab"));
        assert!(!valid_double_submit("", ""));
    }

    #[test]
    fn normalizes_bare_origins_and_rejects_extras() {
        assert_eq!(
            normalize_origin("https://Example.COM"),
            Some("https://example.com:443".into())
        );
        assert_eq!(
            normalize_origin("http://127.0.0.1"),
            Some("http://127.0.0.1:80".into())
        );
        assert_eq!(
            normalize_origin("https://example.com:8443"),
            Some("https://example.com:8443".into())
        );
        assert_eq!(
            normalize_origin("https://[::1]:9000"),
            Some("https://[::1]:9000".into())
        );
        for raw in [
            "https://example.com/",
            "https://example.com/path",
            "https://example.com?x=1",
            "https://example.com#f",
            "https://user@example.com",
            "ftp://example.com",
            "example.com",
        ] {
            assert_eq!(normalize_origin(raw), None, "{raw}");
        }
    }

    #[test]
    fn origin_and_fetch_metadata_must_corroborate() {
        let allowed = "https://gnvipi.example.com";
        assert!(check_origin(&[], &[allowed], allowed));
        assert!(check_origin(&["same-origin"], &[allowed], allowed));
        assert!(!check_origin(
            &["same-origin"],
            &["https://evil.example.com"],
            allowed
        ));
        assert!(!check_origin(&["cross-site"], &[allowed], allowed));
        assert!(!check_origin(
            &["same-origin", "same-origin"],
            &[allowed],
            allowed
        ));
        assert!(!check_origin(&[], &[], allowed));
        assert!(check_origin(&["same-origin"], &[], allowed));
        assert!(!check_origin(&[], &[allowed], "not-an-origin"));
    }
}
