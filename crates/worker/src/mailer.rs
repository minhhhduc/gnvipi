//! HTTP mail transport for the token-reveal OTP.

use gnvipi_admin::Mailer;
use worker::{Fetch, Method, Request, RequestInit};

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
            "subject": "gnvipi token reveal code",
            "text": format!("Your verification code is {code}. It expires in five minutes."),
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
