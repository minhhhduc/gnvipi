//! Mail transport for the token-reveal OTP.
//!
//! Two transports, chosen by configuration: a Resend API key wins when it is
//! set, otherwise the Cloudflare Email Service binding (`[[send_email]]` with
//! name `MAIL`) is used, so an account without a third-party provider still
//! sends codes. Neither being configured reports the error instead of
//! pretending a message was sent.

use gnvipi_admin::Mailer;
use worker::email::{SendEmail, SendEmailBuilder};
use worker::{Env, Fetch, Method, Request, RequestInit};

const REVEAL_SUBJECT: &str = "gnvipi token reveal code";

fn reveal_text(code: &str) -> String {
    format!("Your verification code is {code}. It expires in five minutes.")
}

/// Cloudflare Email Service binding (`[[send_email]] name = "MAIL"`). The
/// sender domain must be onboarded to Email Service; a Free-plan account only
/// delivers to verified destination addresses.
pub struct CloudflareMailer {
    pub binding: SendEmail,
    pub from: String,
}

#[async_trait::async_trait(?Send)]
impl Mailer for CloudflareMailer {
    async fn send_code(&self, to: &str, code: &str) -> Result<(), String> {
        if self.from.is_empty() {
            return Err("mail transport is not configured".to_owned());
        }
        let builder = SendEmailBuilder::new(&self.from, to, REVEAL_SUBJECT);
        builder.set_text(&reveal_text(code));
        self.binding
            .send_with_builder(&builder)
            .await
            .map(|_| ())
            .map_err(|error| format!("mail transport: {error:?}"))
    }
}

/// Resend-compatible transport; empty configuration reports the error instead
/// of pretending a message was sent.
pub struct ResendMailer {
    pub api_key: String,
    pub from: String,
}

#[async_trait::async_trait(?Send)]
impl Mailer for ResendMailer {
    async fn send_code(&self, to: &str, code: &str) -> Result<(), String> {
        if self.api_key.is_empty() || self.from.is_empty() {
            return Err("mail transport is not configured".to_owned());
        }
        let body = serde_json::json!({
            "from": self.from,
            "to": to,
            "subject": REVEAL_SUBJECT,
            "text": reveal_text(code),
        });
        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_body(Some(worker::wasm_bindgen::JsValue::from_str(
                &body.to_string(),
            )));
        let mut request = Request::new_with_init("https://api.resend.com/emails", &init)
            .map_err(|e| e.to_string())?;
        request
            .headers_mut()
            .map_err(|e| e.to_string())?
            .set("authorization", &format!("Bearer {}", self.api_key))
            .map_err(|e| e.to_string())?;
        request
            .headers_mut()
            .map_err(|e| e.to_string())?
            .set("content-type", "application/json")
            .map_err(|e| e.to_string())?;
        let response = Fetch::Request(request)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if (200..300).contains(&response.status_code()) {
            Ok(())
        } else {
            Err(format!(
                "mail transport answered {}",
                response.status_code()
            ))
        }
    }
}

/// Relay hosted on Cloudflare (`mail-worker/`): POST /send with a bearer
/// token, which speaks SMTP to a provider the Worker cannot reach on its own.
/// It carries its own sender, so `GNVIPI_MAIL_FROM` is unused here.
pub struct RelayMailer {
    pub url: String,
    pub token: String,
}

fn relay_request(url: &str, token: &str, to: &str, code: &str) -> Result<Request, String> {
    let body = serde_json::json!({
        "to": to,
        "subject": REVEAL_SUBJECT,
        "text": reveal_text(code),
    });
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(worker::wasm_bindgen::JsValue::from_str(
            &body.to_string(),
        )));
    let mut request = Request::new_with_init(url, &init).map_err(|e| e.to_string())?;
    {
        let headers = request.headers_mut().map_err(|e| e.to_string())?;
        if !token.is_empty() {
            headers
                .set("authorization", &format!("Bearer {token}"))
                .map_err(|e| e.to_string())?;
        }
        headers
            .set("content-type", "application/json")
            .map_err(|e| e.to_string())?;
    }
    Ok(request)
}

async fn expect_success(mut response: worker::Response) -> Result<(), String> {
    let status = response.status_code();
    if (200..300).contains(&status) {
        return Ok(());
    }
    let detail = response.text().await.unwrap_or_default();
    Err(format!("mail relay answered {status}: {detail}"))
}

#[async_trait::async_trait(?Send)]
impl Mailer for RelayMailer {
    async fn send_code(&self, to: &str, code: &str) -> Result<(), String> {
        if self.url.is_empty() || self.token.is_empty() {
            return Err("mail transport is not configured".to_owned());
        }
        let request = relay_request(&self.url, &self.token, to, code)?;
        let response = Fetch::Request(request)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        expect_success(response).await
    }
}

/// Same relay, reached over a service binding: the sender Worker has no public
/// hostname, so there is no Internet-facing endpoint to authenticate against.
pub struct BindingMailer {
    pub relay: worker::Fetcher,
    pub token: String,
}

#[async_trait::async_trait(?Send)]
impl Mailer for BindingMailer {
    async fn send_code(&self, to: &str, code: &str) -> Result<(), String> {
        let request = relay_request(RELAY_INTERNAL_URL, &self.token, to, code)?;
        let response = self
            .relay
            .fetch_request(request)
            .await
            .map_err(|e| e.to_string())?;
        expect_success(response).await
    }
}

const RELAY_INTERNAL_URL: &str = "https://gnvipi-mail.internal/send";

/// Picks the transport for this invocation: a configured Resend key first,
/// then the relay (service binding, then plain URL), otherwise the `MAIL`
/// Email Service binding.
/// `from` is `GNVIPI_MAIL_FROM`.
fn env_value(env: &Env, name: &str) -> Option<String> {
    env.var(name)
        .map(|value| value.to_string())
        .ok()
        .or_else(|| env.secret(name).ok().map(|secret| secret.to_string()))
}

pub fn transport(env: &Env, from: String) -> Box<dyn Mailer> {
    let api_key = env_value(env, "RESEND_API_KEY").unwrap_or_default();
    if !api_key.is_empty() {
        return Box::new(ResendMailer { api_key, from });
    }
    if let Ok(relay) = env.service("MAIL_RELAY") {
        let token = env_value(env, "GNVIPI_MAIL_WORKER_TOKEN").unwrap_or_default();
        return Box::new(BindingMailer { relay, token });
    }
    let relay_url = env_value(env, "GNVIPI_MAIL_WORKER_URL");
    let relay_token = env_value(env, "GNVIPI_MAIL_WORKER_TOKEN");
    if let (Some(url), Some(token)) = (relay_url, relay_token) {
        if !url.is_empty() && !token.is_empty() {
            return Box::new(RelayMailer { url, token });
        }
    }
    match env.send_email("MAIL") {
        Ok(binding) => Box::new(CloudflareMailer { binding, from }),
        Err(_) => Box::new(ResendMailer {
            api_key: String::new(),
            from,
        }),
    }
}