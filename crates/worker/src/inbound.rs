//! Inbound protocol routes and cross-protocol proxying.

use serde_json::Value;
use worker::wasm_bindgen::JsValue;
use worker::ByteStream;
use worker::{Fetch, Method, Request, RequestInit, Response, Result};

use gnvipi_adapters::{anthropic, openaichat, responses};
use gnvipi_dispatch::{translate_response, FrameTranslator};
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

    let upstream = if let Some(db) = db {
        match gateway_d1::resolve(env, db, owner, &ir.model).await {
            Ok(upstream) => upstream,
            Err(message) => return error_response(inbound, 503, message),
        }
    } else {
        None
    };

    let Some(upstream) = upstream else {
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
    };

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
            record_event(
                db,
                &ir.model,
                None,
                started_ms,
                wants_stream,
                Some(error.to_string()),
            )
            .await;
            return error_response(inbound, 502, error.to_string());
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
            wants_stream,
            Some(message.clone()),
        )
        .await;
        if wants_stream && inbound != upstream_protocol {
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
        return error_response(inbound, status, message);
    }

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
        return translated_stream(response.stream()?, upstream_protocol, inbound);
    }

    let bytes = response.bytes().await?;
    if upstream_protocol == inbound {
        let usage = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| usage_of(inbound, &value));
        record_event(db, &ir.model, usage, started_ms, false, None).await;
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
    match translate_response(upstream_protocol, inbound, &source) {
        Ok(translated) => {
            record_event(db, &ir.model, usage, started_ms, false, None).await;
            let mut out =
                Response::from_bytes(translated.to_string().into_bytes())?.with_status(status);
            out.headers_mut().set("content-type", "application/json")?;
            Ok(out)
        }
        Err(error) => error_response(inbound, 502, error.to_string()),
    }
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

async fn record_event(
    db: Option<&D1Db>,
    model: &str,
    usage: Option<gnvipi_protocol::ir::Usage>,
    started_ms: i64,
    streamed: bool,
    error: Option<String>,
) {
    let Some(db) = db else { return };
    let now = worker::Date::now().as_millis() as i64;
    let usage = usage.unwrap_or_default();
    let _ = gnvipi_store::record_stats(
        db,
        &gnvipi_store::StatsEvent {
            ts_ms: now,
            ts: gnvipi_store::iso_from_ms(now),
            model: model.to_owned(),
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            ms: now.saturating_sub(started_ms),
            ttfb_ms: now.saturating_sub(started_ms),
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

fn translated_stream(
    upstream: ByteStream,
    source: Protocol,
    inbound: Protocol,
) -> Result<Response> {
    use futures_util::StreamExt;

    let state = (
        upstream,
        FrameTranslator::new(inbound),
        Vec::<u8>::new(),
        false,
    );
    let stream = futures_util::stream::unfold(
        state,
        move |(mut upstream, mut translator, mut buffer, mut ended)| async move {
            loop {
                if let Some(frame) = take_frame(&mut buffer) {
                    match translator.push_frame(source, &frame) {
                        Ok(out) if !out.is_empty() => {
                            return Some((Ok(out), (upstream, translator, buffer, ended)))
                        }
                        Ok(_) => continue,
                        Err(error) => {
                            return Some((
                                Err(worker::Error::RustError(error.to_string())),
                                (upstream, translator, buffer, ended),
                            ))
                        }
                    }
                }
                if ended {
                    let tail = translator.finish();
                    if !tail.is_empty() {
                        ended = false;
                        return Some((Ok(tail), (upstream, translator, buffer, ended)));
                    }
                    return None;
                }
                match upstream.next().await {
                    Some(Ok(chunk)) => buffer.extend_from_slice(&chunk),
                    Some(Err(error)) => {
                        return Some((Err(error), (upstream, translator, buffer, true)))
                    }
                    None => ended = true,
                }
            }
        },
    );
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
}
