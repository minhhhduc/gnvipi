//! Fetch-based provider probe for the admin "test" endpoints.

use gnvipi_admin::{ProbeResult, Prober};
use worker::{Date, Fetch, Method, Request, RequestInit};

pub struct FetchProber;

fn classify(status: u16) -> &'static str {
    match status {
        200..=299 => "success",
        401 | 403 => "auth_failure",
        _ => "error",
    }
}

#[async_trait::async_trait(?Send)]
impl Prober for FetchProber {
    async fn probe(&self, url: &str, headers: &[(String, String)]) -> ProbeResult {
        let started = Date::now().as_millis();
        let mut init = RequestInit::new();
        init.with_method(Method::Get);
        let mut request = match Request::new_with_init(url, &init) {
            Ok(request) => request,
            Err(error) => return ProbeResult::connect_failure(error.to_string()),
        };
        if let Ok(headers_mut) = request.headers_mut() {
            for (name, value) in headers {
                let _ = headers_mut.set(name, value);
            }
        }
        let response = match Fetch::Request(request).send().await {
            Ok(response) => response,
            Err(error) => return ProbeResult::connect_failure(error.to_string()),
        };
        let status = response.status_code();
        let latency = Date::now().as_millis().saturating_sub(started);
        let kind = classify(status);
        let ok = kind == "success";
        ProbeResult {
            ok,
            status: kind.to_owned(),
            status_code: Some(status),
            latency_ms: Some(latency),
            message: None,
            error: if ok {
                None
            } else {
                Some(format!("upstream answered {status}"))
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_probe_statuses() {
        assert_eq!(classify(200), "success");
        assert_eq!(classify(204), "success");
        assert_eq!(classify(401), "auth_failure");
        assert_eq!(classify(403), "auth_failure");
        assert_eq!(classify(500), "error");
    }
}
