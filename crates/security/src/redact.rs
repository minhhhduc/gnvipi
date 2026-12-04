//! Port of `internal/gateway/redact`: filters configured credentials and
//! common authentication forms before diagnostics, errors or statistics
//! reach a sink.
//!
//! Parity notes: the Go package also wraps `io.Writer`; the Worker writes
//! through its own sink, so the writer wrapper is not ported. The JSON
//! variant of a configured key uses Go's `json.Marshal` escaping (including
//! `<`, `>` and `&`), while `serde_json` does not escape those characters.

use std::collections::BTreeSet;
use std::sync::{LazyLock, RwLock};

use regex::Regex;
use serde_json::{Map, Value};

fn auth_pattern() -> &'static Regex {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)((?:authorization|proxy-authorization|x-api-key|api[_-]?key)\s*["']?\s*[:=]\s*["']?\s*)"#,
            r#"(?:bearer\s+|basic\s+)?(?:\[redacted\]|[^\s"'\\,;\]}&]+)"#,
        ))
        .expect("auth pattern")
    });
    &RE
}

fn key_pattern() -> &'static Regex {
    static RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\bsk-[A-Za-z0-9_-]+").expect("sk- pattern"));
    &RE
}

fn userinfo_pattern() -> &'static Regex {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)((?:https?|socks5h?)://)[^/@\s"'?#]+@"#).expect("userinfo pattern")
    });
    &RE
}

const DEFAULT_MASK: &str = "[redacted]";
const MASK_CANDIDATES: [&str; 3] = ["[redacted]", "***", ""];

#[derive(Debug, Clone)]
struct State {
    raw: BTreeSet<String>,
    /// Replacement pairs ordered longest-first, then lexicographically.
    variants: Vec<String>,
    mask: String,
}

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~')
}

fn percent_escape(value: &str, space_as_plus: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b' ' if space_as_plus => out.push('+'),
            b' ' => out.push_str("%20"),
            b if is_unreserved(b) => out.push(char::from(b)),
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Go's `json.Marshal` escaping for a string, without the surrounding quotes.
fn go_json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn build_state(keys: &BTreeSet<String>) -> State {
    let mut variants = BTreeSet::new();
    for key in keys {
        for variant in [
            key.clone(),
            percent_escape(key, true),
            percent_escape(key, false),
            go_json_escape(key),
        ] {
            if !variant.is_empty() {
                variants.insert(variant);
            }
        }
    }
    let mask = MASK_CANDIDATES
        .iter()
        .find(|candidate| !variants.iter().any(|variant| candidate.contains(variant)))
        .copied()
        .unwrap_or(DEFAULT_MASK)
        .to_owned();
    let mut ordered: Vec<String> = variants.into_iter().collect();
    ordered.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    State {
        raw: keys.clone(),
        variants: ordered,
        mask,
    }
}

fn render(text: &str, state: Option<&State>) -> String {
    let mask = state.map_or(DEFAULT_MASK, |state| state.mask.as_str());

    let mut out = userinfo_pattern()
        .replace_all(text, format!("${{1}}{mask}@").as_str())
        .into_owned();
    out = auth_pattern()
        .replace_all(&out, format!("${{1}}{mask}").as_str())
        .into_owned();
    out = key_pattern().replace_all(&out, mask).into_owned();
    if let Some(state) = state {
        for variant in &state.variants {
            if out.contains(variant) {
                out = out.replace(variant.as_str(), mask);
            }
        }
    }
    out
}

/// Thread-safe replacement table (the Go `Redactor`). `update` retains
/// previous credentials so a rotation cannot expose an in-flight key.
#[derive(Debug, Default)]
pub struct Redactor {
    current: RwLock<Option<State>>,
}

impl Redactor {
    pub const fn new() -> Self {
        Self {
            current: RwLock::new(None),
        }
    }

    pub fn update<S: AsRef<str>>(&self, keys: &[S]) {
        let mut guard = self.current.write().expect("redactor lock");
        let mut raw = guard.as_ref().map_or_else(BTreeSet::new, |s| s.raw.clone());
        let mut changed = false;
        for key in keys {
            if !key.as_ref().is_empty() && raw.insert(key.as_ref().to_owned()) {
                changed = true;
            }
        }
        if changed {
            *guard = Some(build_state(&raw));
        }
    }

    pub fn text(&self, text: &str) -> String {
        let guard = self.current.read().expect("redactor lock");
        render(text, guard.as_ref())
    }

    /// Retains authentication context when filtering header values.
    pub fn header_value(&self, name: &str, value: &str) -> String {
        let guard = self.current.read().expect("redactor lock");
        if is_auth_property(name) {
            return guard
                .as_ref()
                .map_or_else(|| DEFAULT_MASK.to_owned(), |state| state.mask.clone());
        }
        render(value, guard.as_ref())
    }

    /// Adds request-scoped credentials without mutating the global set.
    pub fn text_with_secrets(&self, text: &str, keys: &[&str]) -> String {
        let guard = self.current.read().expect("redactor lock");
        let extras: Vec<&str> = keys.iter().copied().filter(|key| !key.is_empty()).collect();
        if extras.is_empty() {
            return render(text, guard.as_ref());
        }
        let mut raw = guard.as_ref().map_or_else(BTreeSet::new, |s| s.raw.clone());
        raw.extend(extras.into_iter().map(str::to_owned));
        render(text, Some(&build_state(&raw)))
    }

    /// Preserves JSON value types and escaping while filtering data strings.
    /// Non-JSON bodies are filtered as text in their original format.
    pub fn json(&self, raw: &[u8]) -> Vec<u8> {
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            return self.text(&String::from_utf8_lossy(raw)).into_bytes();
        };
        let guard = self.current.read().expect("redactor lock");
        let (clean, changed) = scrub_value(value, guard.as_ref(), false);
        if changed {
            serde_json::to_vec(&clean).unwrap_or_else(|_| raw.to_vec())
        } else {
            raw.to_vec()
        }
    }
}

/// The process-wide redactor used by the Go package as `redact.Default`.
pub static DEFAULT: LazyLock<Redactor> = LazyLock::new(Redactor::new);

fn is_auth_property(name: &str) -> bool {
    let normalized = name.trim().to_lowercase().replace('_', "-");
    matches!(
        normalized.as_str(),
        "authorization" | "proxy-authorization" | "x-api-key" | "api-key" | "apikey"
    )
}

fn scrub_value(value: Value, state: Option<&State>, sensitive: bool) -> (Value, bool) {
    match value {
        Value::String(text) => {
            let clean = if sensitive {
                state.map_or_else(|| DEFAULT_MASK.to_owned(), |s| s.mask.clone())
            } else {
                render(&text, state)
            };
            let changed = clean != text;
            (Value::String(clean), changed)
        }
        Value::Array(items) => {
            let mut changed = false;
            let mut clean_items = Vec::with_capacity(items.len());
            for item in items {
                let (clean, item_changed) = scrub_value(item, state, sensitive);
                changed |= item_changed;
                clean_items.push(clean);
            }
            (Value::Array(clean_items), changed)
        }
        Value::Object(map) => {
            let mut changed = false;
            let mut clean_map = Map::with_capacity(map.len());
            for (key, item) in map {
                let clean_key = render(&key, state);
                let (clean, item_changed) =
                    scrub_value(item, state, sensitive || is_auth_property(&key));
                changed |= item_changed || clean_key != key;
                clean_map.insert(clean_key, clean);
            }
            (Value::Object(clean_map), changed)
        }
        other => (other, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor(keys: &[&str]) -> Redactor {
        let redactor = Redactor::new();
        redactor.update(keys);
        redactor
    }

    #[test]
    fn redacts_common_auth_forms() {
        let r = Redactor::new();
        assert_eq!(
            r.text("Authorization: Bearer abc123"),
            "Authorization: [redacted]"
        );
        assert_eq!(r.text("x-api-key=secret"), "x-api-key=[redacted]");
        assert_eq!(r.text("token sk-live-abc"), "token [redacted]");
        assert_eq!(
            r.text("https://user:pass@example.com/x"),
            "https://[redacted]@example.com/x"
        );
    }

    #[test]
    fn redacts_every_encoded_variant_of_a_configured_key() {
        let r = redactor(&["s3cr3t token"]);
        for variant in [
            "s3cr3t token",
            "s3cr3t+token",
            "s3cr3t%20token",
            "s3cr3t token",
        ] {
            assert_eq!(r.text(&format!("x {variant} y")), "x [redacted] y");
        }
    }

    #[test]
    fn keeps_previous_credentials_after_rotation() {
        let r = redactor(&["old-key-123"]);
        r.update(&["new-key-456"]);
        assert_eq!(r.text("old-key-123"), "[redacted]");
        assert_eq!(r.text("new-key-456"), "[redacted]");
    }

    #[test]
    fn picks_a_mask_that_cannot_collide_with_a_key() {
        let r = redactor(&["***"]);
        assert_eq!(r.text("x *** y"), "x [redacted] y");
    }

    #[test]
    fn header_values_keep_the_auth_context() {
        let r = redactor(&["tok"]);
        assert_eq!(r.header_value("Authorization", "Bearer abc"), "[redacted]");
        assert_eq!(r.header_value("X-Api-Key", "abc"), "[redacted]");
        assert_eq!(r.header_value("User-Agent", "cli/1"), "cli/1");
    }

    #[test]
    fn text_with_secrets_does_not_mutate_the_global_set() {
        let r = Redactor::new();
        assert_eq!(r.text_with_secrets("one two", &["two"]), "one [redacted]");
        assert_eq!(r.text("two"), "two");
    }

    #[test]
    fn json_scrubs_sensitive_keys_and_inline_tokens() {
        let r = redactor(&["tok-1"]);
        let raw = br#"{"api_key":"v","nested":{"authorization":"Bearer x"},"arr":["sk-abc","safe"],"note":"tok-1 ok"}"#;
        let clean = r.json(raw);
        let value: Value = serde_json::from_slice(&clean).expect("json");
        assert_eq!(value["api_key"], "[redacted]");
        assert_eq!(value["nested"]["authorization"], "[redacted]");
        assert_eq!(value["arr"][0], "[redacted]");
        assert_eq!(value["arr"][1], "safe");
        assert_eq!(value["note"], "[redacted] ok");
    }

    #[test]
    fn invalid_json_falls_back_to_text() {
        let r = redactor(&["tok-1"]);
        let clean = r.json(b"Authorization: Bearer tok-1 {");
        assert_eq!(
            String::from_utf8(clean).expect("utf8"),
            "Authorization: [redacted] {"
        );
    }

    #[test]
    fn unchanged_json_is_returned_verbatim() {
        let r = Redactor::new();
        let raw = br#"{"note":"nothing to see"}"#;
        assert_eq!(r.json(raw), raw.to_vec());
    }
}
