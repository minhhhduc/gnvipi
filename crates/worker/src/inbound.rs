//! Inbound protocol routes and cross-protocol proxying.

use serde_json::Value;
use worker::wasm_bindgen::JsValue;
use worker::ByteStream;
use worker::{Fetch, Method, Request, RequestInit, Response, Result};

use gnvipi_adapters::{anthropic, openaichat, responses};
use gnvipi_dispatch::{translate_response, triggers_fallback, Failure, FrameTranslator};
use gnvipi_protocol::gwerr::{kind_from_http_status, Error as GwError};
use gnvipi_protocol::gwerr_encode;
use gnvipi_protocol::ir::{Protocol, Request as IrRequest};

use crate::d1::D1Db;
use crate::gateway_d1;
use crate::GatewayConfig;

/// Body cap shared with the rest of the gateway.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

pub fn protocol_for_path(path: &str) -> Option<Protocol> {
    match path {
        "/v1/chat/completions" => Some(Protocol::OpenAIChat),
        "/v1/messages" => Some(Protocol::AnthropicMessages),
        "/v1/responses" => Some(Protocol::OpenAIResponses),
        _ => None,
    }
}

fn error_response(protocol: Protocol, status: u16, message: impl Into<String>) -> Result<Response> {
    let error = GwError {
        status,
        kind: kind_from_http_status(status),
        message: message.into(),
        ..GwError::default()
    };
    let (body, status) = gwerr_encode::encode_status(protocol, &error);
    let mut response = Response::from_bytes(body)?.with_status(status);
    response
        .headers_mut()
        .set("content-type", "application/json")?;
    Ok(response)
}

fn decode_request(protocol: Protocol, payload: &Value) -> Result<IrRequest, String> {
    match protocol {
        Protocol::OpenAIChat => openaichat::decode_request(payload),
        Protocol::AnthropicMessages => anthropic::decode_request(payload),
        Protocol::OpenAIResponses => responses::decode_request(payload),
    }
    .map_err(|error| error.to_string())
}

fn encode_request(protocol: Protocol, request: &IrRequest) -> Value {
    match protocol {
        Protocol::OpenAIChat => openaichat::encode_request(request),
        Protocol::AnthropicMessages => anthropic::encode_request(request),
        Protocol::OpenAIResponses => responses::encode_request(request),
    }
}

pub async fn proxy(
    mut request: Request,
    env: &worker::Env,
    db: Option<&D1Db>,
    owner: Option<&str>,
    inbound: Protocol,
    config: Option<&GatewayConfig>,
) -> Result<Response> {
    let started_ms = worker::Date::now().as_millis() as i64;
    let body = request.bytes().await?;
    if body.len() > MAX_BODY_BYTES {
        return error_response(inbound, 413, "request body is too large");
    }
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(_) => return error_response(inbound, 400, "request body is not valid JSON"),
    };
    let mut ir = match decode_request(inbound, &payload) {
        Ok(ir) => ir,
        Err(message) => return error_response(inbound, 400, message),
    };
    if ir.model.is_empty() {
        return error_response(inbound, 400, "model is required");
    }
    let wants_stream = ir.stream;

    let candidates = if let Some(db) = db {
        match gateway_d1::resolve_candidates(env, db, owner, &ir.model).await {
            Ok(candidates) => candidates,
            Err(message) => return error_response(inbound, 503, message),
        }
    } else {
        Vec::new()
    };

    if candidates.is_empty() {
        // Environment providers keep the pre-D1 dev path for Chat only.
        if inbound == Protocol::OpenAIChat {
            if let Some(config) = config {
                if let Some(provider) = config.provider_for(&ir.model) {
                    return send_env_chat(body, provider).await;
                }
            }
        }
        return error_response(
            inbound,
            404,
            format!("no provider serves model {:?}", ir.model),
        );
    }

    let total = candidates.len();
    let mut last_failure: Option<(u16, String, Protocol)> = None;

    for (attempt, upstream) in candidates.iter().enumerate() {
        ir.model = upstream.model.clone();
        let upstream_protocol =
            gnvipi_protocol::ir::parse_protocol(&upstream.protocol).unwrap_or(Protocol::OpenAIChat);
        let mut outbound = encode_request(upstream_protocol, &ir);
        merge_extra_body(&mut outbound, &upstream.extra_body);
        let outbound_body = serde_json::to_vec(&outbound)
            .map_err(|error| worker::Error::RustError(error.to_string()))?;

        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_body(Some(JsValue::from_str(&String::from_utf8_lossy(
                &outbound_body,
            ))));
        let mut upstream_request = Request::new_with_init(&upstream.url, &init)?;
        upstream_request
            .headers_mut()?
            .set("content-type", "application/json")?;
        for (name, value) in &upstream.headers {
            upstream_request.headers_mut()?.set(name, value)?;
        }

        let mut response = match Fetch::Request(upstream_request).send().await {
            Ok(response) => response,
            Err(error) => {
                // A transport failure always triggers failover while a
                // candidate remains.
                let message = error.to_string();
                record_event(
                    db,
                    &ir.model,
                    None,
                    started_ms,
                    None,
                    wants_stream,
                    Some(message.clone()),
                )
                .await;
                last_failure = Some((502, message, upstream_protocol));
                if attempt + 1 < total {
                    continue;
                }
                break;
            }
        };
        let status = response.status_code();
        let content_type = response.headers().get("content-type").ok().flatten();

        if status >= 400 {
            let text = response.text().await.unwrap_or_default();
            let message = upstream_error_message(&text);
            record_event(
                db,
                &ir.model,
                None,
                started_ms,
                None,
                wants_stream,
                Some(message.clone()),
            )
            .await;
            last_failure = Some((status, message, upstream_protocol));
            if should_try_next(status, &upstream.fallback_statuses, attempt, total) {
                continue;
            }
            break;
        }

        // The upstream accepted the request: from here on there is no failover.
        if wants_stream
            && content_type
                .as_deref()
                .map(|value| value.starts_with("text/event-stream"))
                .unwrap_or(false)
        {
            if upstream_protocol == inbound {
                let mut out = Response::from_stream(response.stream()?)?.with_status(status);
                out.headers_mut().set("content-type", "text/event-stream")?;
                out.headers_mut().set("cache-control", "no-store")?;
                out.headers_mut().set("x-accel-buffering", "no")?;
                return Ok(out);
            }
            let stats = StreamStats {
                // The D1 handle must outlive this request's borrows because the
                // translator records the terminal event while streaming.
                db: if db.is_some() {
                    env.d1("DB").ok().map(D1Db::new)
                } else {
                    None
                },
                model: ir.model.clone(),
                started_ms,
            };
            return translated_stream(response.stream()?, upstream_protocol, inbound, stats);
        }

        let bytes = response.bytes().await?;
        if upstream_protocol == inbound {
            let usage = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|value| usage_of(inbound, &value));
            record_event(db, &ir.model, usage, started_ms, None, false, None).await;
            let mut out = Response::from_bytes(bytes)?.with_status(status);
            if let Some(content_type) = content_type {
                out.headers_mut().set("content-type", &content_type)?;
            }
            return Ok(out);
        }
        let source: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return error_response(inbound, 502, "upstream body is not JSON"),
        };
        let usage = usage_of(upstream_protocol, &source);
        return match translate_response(upstream_protocol, inbound, &source) {
            Ok(translated) => {
                record_event(db, &ir.model, usage, started_ms, None, false, None).await;
                let mut out =
                    Response::from_bytes(translated.to_string().into_bytes())?.with_status(status);
                out.headers_mut().set("content-type", "application/json")?;
                Ok(out)
            }
            Err(error) => error_response(inbound, 502, error.to_string()),
        };
    }

    let (status, message, last_protocol) = last_failure.unwrap_or_else(|| {
        (
            502,
            "upstream request failed".to_owned(),
            Protocol::OpenAIChat,
        )
    });
    if wants_stream && inbound != last_protocol {
        let error = GwError {
            status,
            kind: kind_from_http_status(status),
            message,
            ..GwError::default()
        };
        let bytes = gwerr_encode::encode_sse_error(inbound, &error, "translated");
        let mut out = Response::from_bytes(bytes)?.with_status(200);
        out.headers_mut().set("content-type", "text/event-stream")?;
        return Ok(out);
    }
    error_response(inbound, status, message)
}

async fn send_env_chat(body: Vec<u8>, provider: &crate::ProviderConfig) -> Result<Response> {
    let text = String::from_utf8(body)
        .map_err(|_| worker::Error::RustError("body is not UTF-8".to_owned()))?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(JsValue::from_str(&text)));
    let mut upstream = Request::new_with_init(&provider.chat_url(), &init)?;
    upstream
        .headers_mut()?
        .set("content-type", "application/json")?;
    upstream
        .headers_mut()?
        .set("authorization", &format!("Bearer {}", provider.api_key))?;
    let mut response = match Fetch::Request(upstream).send().await {
        Ok(response) => response,
        Err(error) => return error_response(Protocol::OpenAIChat, 502, error.to_string()),
    };
    let status = response.status_code();
    let content_type = response.headers().get("content-type").ok().flatten();
    if content_type
        .as_deref()
        .map(|value| value.starts_with("text/event-stream"))
        .unwrap_or(false)
    {
        let mut out = Response::from_stream(response.stream()?)?.with_status(status);
        out.headers_mut().set("content-type", "text/event-stream")?;
        out.headers_mut().set("cache-control", "no-store")?;
        out.headers_mut().set("x-accel-buffering", "no")?;
        return Ok(out);
    }
    let bytes = response.bytes().await?;
    let mut out = Response::from_bytes(bytes)?.with_status(status);
    if let Some(content_type) = content_type {
        out.headers_mut().set("content-type", &content_type)?;
    }
    Ok(out)
}

fn merge_extra_body(payload: &mut Value, extra: &Value) {
    let (Some(payload), Value::Object(extra)) = (payload.as_object_mut(), extra) else {
        return;
    };
    for (key, value) in extra {
        if key != "model" && key != "stream" {
            payload.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

fn usage_of(protocol: Protocol, body: &Value) -> Option<gnvipi_protocol::ir::Usage> {
    let response = match protocol {
        Protocol::OpenAIChat => openaichat::parse_response(body),
        Protocol::AnthropicMessages => anthropic::parse_response(body),
        Protocol::OpenAIResponses => responses::parse_response(body),
    }
    .ok()?;
    Some(response.usage)
}

/// Failover decision for one attempt: only while a candidate remains and the
/// failure is one this route triggers on (empty `statuses` means the dispatcher
/// default: 408, 429, 5xx).
fn should_try_next(status: u16, statuses: &[u16], attempt: usize, total: usize) -> bool {
    attempt + 1 < total && triggers_fallback(&Failure::status(status), statuses)
}

async fn record_event(
    db: Option<&D1Db>,
    model: &str,
    usage: Option<gnvipi_protocol::ir::Usage>,
    started_ms: i64,
    first_byte_ms: Option<i64>,
    streamed: bool,
    error: Option<String>,
) {
    let Some(db) = db else { return };
    let now = worker::Date::now().as_millis() as i64;
    let usage = usage.unwrap_or_default();
    let ms = now.saturating_sub(started_ms);
    let ttfb_ms = first_byte_ms
        .map(|first| first.saturating_sub(started_ms))
        .unwrap_or(ms);
    let _ = gnvipi_store::record_stats(
        db,
        &gnvipi_store::StatsEvent {
            ts_ms: now,
            ts: gnvipi_store::iso_from_ms(now),
            model: model.to_owned(),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            ms,
            ttfb_ms,
            streamed,
            error,
        },
    )
    .await;
}

fn upstream_error_message(text: &str) -> String {
    let parsed: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return "upstream request failed".to_owned(),
    };
    parsed
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .or_else(|| parsed.get("message").and_then(Value::as_str))
        .unwrap_or("upstream request failed")
        .to_owned()
}

// --- translated streaming ---------------------------------------------------

/// Stats carried into the translated stream so the terminal event is recorded
/// once the relay ends. `db` is taken when recorded, so a stream that fails and
/// then drains its tail cannot double count.
struct StreamStats {
    db: Option<D1Db>,
    model: String,
    started_ms: i64,
}

fn translated_stream(
    upstream: ByteStream,
    source: Protocol,
    inbound: Protocol,
    stats: StreamStats,
) -> Result<Response> {
    use futures_util::StreamExt;

    struct State {
        upstream: ByteStream,
        translator: FrameTranslator,
        buffer: Vec<u8>,
        ended: bool,
        stats: StreamStats,
        first_byte_ms: Option<i64>,
    }

    impl State {
        fn mark_first_byte(&mut self) {
            self.first_byte_ms
                .get_or_insert_with(|| worker::Date::now().as_millis() as i64);
        }

        async fn record_terminal(&mut self, error: Option<String>) {
            let Some(db) = self.stats.db.take() else {
                return;
            };
            record_event(
                Some(&db),
                &self.stats.model,
                self.translator.last_usage(),
                self.stats.started_ms,
                self.first_byte_ms,
                true,
                error,
            )
            .await;
        }
    }

    let state = State {
        upstream,
        translator: FrameTranslator::new(inbound),
        buffer: Vec::new(),
        ended: false,
        stats,
        first_byte_ms: None,
    };
    let stream = futures_util::stream::unfold(state, move |mut state| async move {
        loop {
            if let Some(frame) = take_frame(&mut state.buffer) {
                match state.translator.push_frame(source, &frame) {
                    Ok(out) if !out.is_empty() => {
                        state.mark_first_byte();
                        return Some((Ok(out), state));
                    }
                    Ok(_) => continue,
                    Err(error) => {
                        let message = error.to_string();
                        state.record_terminal(Some(message.clone())).await;
                        return Some((Err(worker::Error::RustError(message)), state));
                    }
                }
            }
            if state.ended {
                let tail = state.translator.finish();
                if !tail.is_empty() {
                    state.mark_first_byte();
                    return Some((Ok(tail), state));
                }
                state.record_terminal(None).await;
                return None;
            }
            match state.upstream.next().await {
                Some(Ok(chunk)) => state.buffer.extend_from_slice(&chunk),
                Some(Err(error)) => {
                    state.ended = true;
                    let message = error.to_string();
                    state.record_terminal(Some(message.clone())).await;
                    return Some((Err(error), state));
                }
                None => state.ended = true,
            }
        }
    });
    Response::from_stream(stream)
}

fn take_frame(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    let index = find(buffer, b"\n\n")?;
    Some(buffer.drain(..index + 2).collect())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Playground chat: proxies a Chat request for the signed-in account.
pub async fn playground_chat(
    body: Vec<u8>,
    env: &worker::Env,
    db: &D1Db,
    owner: &str,
    model: &str,
) -> Result<Response> {
    let upstream = match gateway_d1::resolve(env, db, Some(owner), model).await {
        Ok(Some(upstream)) => upstream,
        Ok(None) => return error_response(Protocol::OpenAIChat, 404, "model not found"),
        Err(message) => return error_response(Protocol::OpenAIChat, 503, message),
    };
    if upstream.protocol != "openai-chat" {
        return error_response(
            Protocol::OpenAIChat,
            502,
            "playground requires an openai-chat provider",
        );
    }
    let mut payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(_) => return error_response(Protocol::OpenAIChat, 400, "invalid JSON body"),
    };
    if let Some(object) = payload.as_object_mut() {
        object.insert("model".into(), Value::String(upstream.model.clone()));
    }
    merge_extra_body(&mut payload, &upstream.extra_body);
    let outbound = serde_json::to_vec(&payload)
        .map_err(|error| worker::Error::RustError(error.to_string()))?;
    send_raw(outbound, &upstream.url, &upstream.headers).await
}

async fn send_raw(body: Vec<u8>, url: &str, headers: &[(String, String)]) -> Result<Response> {
    let text = String::from_utf8(body)
        .map_err(|_| worker::Error::RustError("body is not UTF-8".to_owned()))?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_body(Some(JsValue::from_str(&text)));
    let mut upstream = Request::new_with_init(url, &init)?;
    upstream
        .headers_mut()?
        .set("content-type", "application/json")?;
    for (name, value) in headers {
        upstream.headers_mut()?.set(name, value)?;
    }
    let mut response = match Fetch::Request(upstream).send().await {
        Ok(response) => response,
        Err(error) => return error_response(Protocol::OpenAIChat, 502, error.to_string()),
    };
    let status = response.status_code();
    let content_type = response.headers().get("content-type").ok().flatten();
    if content_type
        .as_deref()
        .map(|value| value.starts_with("text/event-stream"))
        .unwrap_or(false)
    {
        let mut out = Response::from_stream(response.stream()?)?.with_status(status);
        out.headers_mut().set("content-type", "text/event-stream")?;
        out.headers_mut().set("cache-control", "no-store")?;
        return Ok(out);
    }
    let bytes = response.bytes().await?;
    let mut out = Response::from_bytes(bytes)?.with_status(status);
    if let Some(content_type) = content_type {
        out.headers_mut().set("content-type", &content_type)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_paths_to_inbound_protocols() {
        assert_eq!(
            protocol_for_path("/v1/chat/completions"),
            Some(Protocol::OpenAIChat)
        );
        assert_eq!(
            protocol_for_path("/v1/messages"),
            Some(Protocol::AnthropicMessages)
        );
        assert_eq!(
            protocol_for_path("/v1/responses"),
            Some(Protocol::OpenAIResponses)
        );
        assert_eq!(protocol_for_path("/v1/models"), None);
    }

    #[test]
    fn splits_only_complete_frames() {
        let mut buffer = b"data: a\n\ndata: b\n\npartial".to_vec();
        assert_eq!(take_frame(&mut buffer), Some(b"data: a\n\n".to_vec()));
        assert_eq!(take_frame(&mut buffer), Some(b"data: b\n\n".to_vec()));
        assert_eq!(take_frame(&mut buffer), None);
        assert_eq!(buffer, b"partial");
    }

    #[test]
    fn tries_the_next_candidate_only_before_the_commit_and_on_trigger() {
        // A later candidate exists and the status is a default trigger.
        assert!(should_try_next(503, &[], 0, 2));
        assert!(should_try_next(429, &[], 0, 3));
        assert!(should_try_next(408, &[], 0, 3));
        // Default triggers do not cover client errors.
        assert!(!should_try_next(400, &[], 0, 2));
        assert!(!should_try_next(401, &[], 0, 2));
        // No candidate left.
        assert!(!should_try_next(503, &[], 1, 2));
        assert!(!should_try_next(503, &[], 0, 1));
        // An explicit list replaces the default set entirely.
        assert!(!should_try_next(503, &[429], 0, 2));
        assert!(should_try_next(429, &[429], 0, 2));
        assert!(!should_try_next(429, &[503], 0, 2));
    }
}
