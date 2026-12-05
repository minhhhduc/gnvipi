//! Outbound mail used by the token-reveal flow.

/// A code handed to the mail transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentCode {
    pub to: String,
    pub code: String,
}

/// Transport for reveal codes. Implementations must not log the code.
#[async_trait::async_trait(?Send)]
pub trait Mailer {
    async fn send_code(&self, to: &str, code: &str) -> Result<(), String>;
}

/// Default transport: no mail configured. Callers surface 503 instead of
/// pretending the message was sent.
pub struct NoMailer;

#[async_trait::async_trait(?Send)]
impl Mailer for NoMailer {
    async fn send_code(&self, _to: &str, _code: &str) -> Result<(), String> {
        Err("mail transport is not configured".to_owned())
    }
}
