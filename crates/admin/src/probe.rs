//! Provider reachability probe used by the "test" endpoints.
//!
//! The transport is injected: the worker supplies a fetch-based prober, native
//! hosts and tests can use a TCP or a fake implementation.

#[derive(Debug, Clone, PartialEq)]
pub struct ProbeResult {
    pub ok: bool,
    /// `success`, `auth_failure`, `connect_failure` or `error`.
    pub status: String,
    pub status_code: Option<u16>,
    pub latency_ms: Option<u64>,
    pub message: Option<String>,
    pub error: Option<String>,
}

impl ProbeResult {
    pub fn success(status: u16, latency_ms: u64) -> Self {
        Self {
            ok: true,
            status: "success".into(),
            status_code: Some(status),
            latency_ms: Some(latency_ms),
            message: None,
            error: None,
        }
    }

    pub fn connect_failure(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: "connect_failure".into(),
            status_code: None,
            latency_ms: None,
            message: None,
            error: Some(message.into()),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::json!({"ok": self.ok, "status": self.status});
        if let Some(object) = value.as_object_mut() {
            if let Some(code) = self.status_code {
                object.insert("status_code".into(), code.into());
            }
            if let Some(latency) = self.latency_ms {
                object.insert("latency_ms".into(), latency.into());
            }
            if let Some(message) = &self.message {
                object.insert("message".into(), message.clone().into());
            }
            if let Some(error) = &self.error {
                object.insert("error".into(), error.clone().into());
            }
        }
        value
    }
}

#[async_trait::async_trait(?Send)]
pub trait Prober {
    async fn probe(&self, url: &str, headers: &[(String, String)]) -> ProbeResult;
}

/// Reports that no transport is wired (headless build); callers surface it as a
/// failed probe rather than a success.
pub struct NoProber;

#[async_trait::async_trait(?Send)]
impl Prober for NoProber {
    async fn probe(&self, _url: &str, _headers: &[(String, String)]) -> ProbeResult {
        ProbeResult::connect_failure("provider probe transport is not configured")
    }
}

/// Deterministic prober for tests.
pub struct FakeProber(pub ProbeResult);

#[async_trait::async_trait(?Send)]
impl Prober for FakeProber {
    async fn probe(&self, _url: &str, _headers: &[(String, String)]) -> ProbeResult {
        self.0.clone()
    }
}
