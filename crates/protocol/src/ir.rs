//! Port of `internal/gateway/ir` (protocol-neutral request model).
//!
//! Covers the request half of the Go package plus the reasoning mapping:
//! protocols, roles, content blocks, images (URL/base64 forms), tools,
//! sampling, response formats and the `Request` envelope. Response/stream
//! shapes are ported with the adapters that use them.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// One of the wire protocols the gateway speaks inbound and outbound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    AnthropicMessages,
    OpenAIChat,
    OpenAIResponses,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "anthropic-messages",
            Self::OpenAIChat => "openai-chat",
            Self::OpenAIResponses => "openai-responses",
        }
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Unknown protocol value; mirrors Go's `UnknownProtocolError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownProtocolError {
    pub protocol: String,
}

impl fmt::Display for UnknownProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ir: unknown protocol {:?} (want one of anthropic-messages, openai-chat, openai-responses)",
            self.protocol
        )
    }
}

impl std::error::Error for UnknownProtocolError {}

/// Parses a raw protocol string, rejecting unknown values with a typed error.
pub fn parse_protocol(raw: &str) -> Result<Protocol, UnknownProtocolError> {
    match raw {
        "anthropic-messages" => Ok(Protocol::AnthropicMessages),
        "openai-chat" => Ok(Protocol::OpenAIChat),
        "openai-responses" => Ok(Protocol::OpenAIResponses),
        other => Err(UnknownProtocolError {
            protocol: other.to_owned(),
        }),
    }
}

/// Author role of a conversation message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    User,
    Assistant,
    Tool,
    System,
    Developer,
}

/// Role of an out-of-band instruction (system prompt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionRole {
    System,
    Developer,
}

/// Content block kinds that can appear in a message or a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BlockType {
    #[default]
    Text,
    Image,
    ToolUse,
    ToolResult,
    Reasoning,
}

/// One image content part in exactly one of its two wire forms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Image {
    pub url: String,
    pub base64: String,
    /// Alias for `base64` (Anthropic `source.data` naming).
    pub data: String,
    pub media_type: String,
}

impl Image {
    /// Base64 payload, preferring `data` then `base64`.
    pub fn base64_data(&self) -> &str {
        if !self.data.is_empty() {
            &self.data
        } else {
            &self.base64
        }
    }

    pub fn is_url(&self) -> bool {
        !self.url.is_empty() && !self.url.starts_with("data:")
    }

    pub fn is_base64(&self) -> bool {
        !self.base64.is_empty() || !self.data.is_empty() || self.url.starts_with("data:")
    }

    /// `data:<media_type>;base64,<data>` representation.
    pub fn data_url(&self) -> String {
        if self.url.starts_with("data:") {
            return self.url.clone();
        }
        let data = self.base64_data();
        if data.is_empty() {
            return String::new();
        }
        let media_type = if self.media_type.is_empty() {
            "image/jpeg"
        } else {
            self.media_type.as_str()
        };
        format!("data:{media_type};base64,{data}")
    }

    /// Parses `data:<media_type>;base64,<data>`.
    pub fn parse_data_url(raw: &str) -> Option<(String, String)> {
        let rest = raw.strip_prefix("data:")?;
        let (meta, data) = rest.split_once(";base64,")?;
        let media_type = meta.split(';').next().unwrap_or("").trim().to_owned();
        Some((media_type, data.to_owned()))
    }
}

#[derive(Deserialize)]
struct RawImage {
    #[serde(default)]
    url: String,
    #[serde(default)]
    base64: String,
    #[serde(default)]
    data: String,
    #[serde(default)]
    media_type: String,
}

impl<'de> Deserialize<'de> for Image {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawImage::deserialize(deserializer)?;
        let mut image = Image {
            url: raw.url,
            base64: raw.base64,
            data: raw.data,
            media_type: raw.media_type,
        };
        // Go normalizes the two aliases so either field can be read.
        if !image.data.is_empty() && image.base64.is_empty() {
            image.base64 = image.data.clone();
        } else if !image.base64.is_empty() && image.data.is_empty() {
            image.data = image.base64.clone();
        }
        Ok(image)
    }
}

impl Serialize for Image {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireImage<'a> {
            #[serde(skip_serializing_if = "str::is_empty")]
            url: &'a str,
            #[serde(skip_serializing_if = "str::is_empty")]
            base64: &'a str,
            #[serde(skip_serializing_if = "str::is_empty")]
            media_type: &'a str,
        }
        let base64 = if self.base64.is_empty() {
            self.data.as_str()
        } else {
            self.base64.as_str()
        };
        WireImage {
            url: &self.url,
            base64,
            media_type: &self.media_type,
        }
        .serialize(serializer)
    }
}

/// Model request to invoke a tool. `input` is kept raw because providers
/// disagree on argument encoding.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
}

/// Outcome of a [`ToolUse`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_use_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Block>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
}

/// Model reasoning ("thinking") content.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReasoningBlock {
    pub content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub signature: String,
}

/// Plain text content with optional reasoning and thinking signature.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TextBlock {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thinking_signature: String,
}

/// One content part of a message, response or tool result. `block_type`
/// selects which payload field is meaningful; the constructors keep the two
/// in agreement.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Block {
    #[serde(rename = "type")]
    pub block_type: BlockType,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub index: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Image>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use: Option<ToolUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<ToolResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningBlock>,
}

fn is_zero(value: &i32) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Block {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            block_type: BlockType::Text,
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn image_url(url: impl Into<String>) -> Self {
        let url = url.into();
        if let Some((media_type, data)) = Image::parse_data_url(&url) {
            return Self::image_base64(media_type, data);
        }
        Self {
            block_type: BlockType::Image,
            image: Some(Image {
                url,
                ..Image::default()
            }),
            ..Self::default()
        }
    }

    pub fn image_base64(media_type: impl Into<String>, base64: impl Into<String>) -> Self {
        let base64 = base64.into();
        Self {
            block_type: BlockType::Image,
            image: Some(Image {
                base64: base64.clone(),
                data: base64,
                media_type: media_type.into(),
                ..Image::default()
            }),
            ..Self::default()
        }
    }

    pub fn tool_use(id: impl Into<String>, name: impl Into<String>, input: Option<Value>) -> Self {
        Self {
            block_type: BlockType::ToolUse,
            tool_use: Some(ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }),
            ..Self::default()
        }
    }

    pub fn tool_result(
        tool_use_id: impl Into<String>,
        content: Vec<Block>,
        is_error: bool,
    ) -> Self {
        Self {
            block_type: BlockType::ToolResult,
            tool_result: Some(ToolResult {
                tool_use_id: tool_use_id.into(),
                content,
                is_error,
            }),
            ..Self::default()
        }
    }

    pub fn reasoning(content: impl Into<String>, signature: impl Into<String>) -> Self {
        Self {
            block_type: BlockType::Reasoning,
            reasoning: Some(ReasoningBlock {
                content: content.into(),
                signature: signature.into(),
            }),
            ..Self::default()
        }
    }
}

/// One conversational turn.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Message {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Block>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thinking_signature: String,
}

/// Out-of-band system/developer prompt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instruction {
    pub role: InstructionRole,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Block>,
}

/// One callable tool; the schema is kept raw so provider dialects survive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

/// Requested tool-calling policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolChoiceMode {
    #[default]
    Auto,
    None,
    Any,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolChoice {
    pub mode: ToolChoiceMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_parallel_tool_use: Option<bool>,
}

/// Optional sampling parameters. Absent fields stay absent on the wire.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sampling {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<i32>,
}

/// Requested output structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseFormatType {
    Text,
    JsonObject,
    JsonSchema,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonSchema {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub strict: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseFormat {
    #[serde(rename = "type")]
    pub format_type: ResponseFormatType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_schema: Option<JsonSchema>,
}

impl ResponseFormat {
    pub fn schema(&self) -> Option<&Value> {
        self.json_schema.as_ref().and_then(|s| s.schema.as_ref())
    }

    pub fn name(&self) -> &str {
        self.json_schema
            .as_ref()
            .map_or("", |schema| schema.name.as_str())
    }

    pub fn strict(&self) -> bool {
        self.json_schema
            .as_ref()
            .is_some_and(|schema| schema.strict)
    }
}

/// Reasoning budget level. Go keeps arbitrary strings, so this stays a
/// string with the documented levels as constants.
pub type ReasoningEffort = String;

pub const REASONING_EFFORT_LOW: &str = "low";
pub const REASONING_EFFORT_MEDIUM: &str = "medium";
pub const REASONING_EFFORT_HIGH: &str = "high";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReasoningConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: ReasoningEffort,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_id: String,
}

/// Protocol-neutral form of one completion request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instructions: Vec<Instruction>,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    #[serde(default, skip_serializing_if = "Sampling::is_default")]
    pub sampling: Sampling,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningConfig>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_effort: ReasoningEffort,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<i32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stream_include_usage: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub previous_response_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extensions: BTreeMap<String, Value>,
}

impl Sampling {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Request {
    /// Reasoning effort from the explicit field, the reasoning config, or
    /// mapped from the budget tokens.
    pub fn reasoning_effort(&self) -> ReasoningEffort {
        if self.reasoning_disabled() {
            return String::new();
        }
        if !self.reasoning_effort.is_empty() {
            return normalize_reasoning_effort(&self.reasoning_effort);
        }
        if let Some(reasoning) = &self.reasoning {
            if !reasoning.effort.is_empty() {
                return normalize_reasoning_effort(&reasoning.effort);
            }
        }
        if let Some(budget) = self.budget_tokens() {
            return budget_to_effort(budget).to_owned();
        }
        String::new()
    }

    /// Thinking budget from the explicit field, the reasoning config, or
    /// mapped from the effort.
    pub fn budget_tokens(&self) -> Option<i32> {
        if self.reasoning_disabled() {
            return None;
        }
        if self.budget_tokens.is_some() {
            return self.budget_tokens;
        }
        if let Some(reasoning) = &self.reasoning {
            if reasoning.max_tokens.is_some() {
                return reasoning.max_tokens;
            }
            if !reasoning.effort.is_empty() {
                return Some(effort_to_budget(&reasoning.effort));
            }
        }
        if !self.reasoning_effort.is_empty() {
            return Some(effort_to_budget(&self.reasoning_effort));
        }
        None
    }

    fn reasoning_disabled(&self) -> bool {
        self.reasoning
            .as_ref()
            .and_then(|reasoning| reasoning.enabled)
            == Some(false)
    }
}

/// Normalizes an effort string into a [`ReasoningEffort`].
pub fn normalize_reasoning_effort(effort: &str) -> ReasoningEffort {
    match effort.trim().to_lowercase().as_str() {
        "low" | "minimal" => REASONING_EFFORT_LOW.to_owned(),
        "medium" => REASONING_EFFORT_MEDIUM.to_owned(),
        "high" | "xhigh" | "max" => REASONING_EFFORT_HIGH.to_owned(),
        // "none"/"off"/"disabled" turn reasoning off by name.
        "none" | "off" | "disabled" => String::new(),
        _ => effort.to_owned(),
    }
}

/// Converts an effort level to a token budget (medium when unknown).
pub fn effort_to_budget(effort: &str) -> i32 {
    match normalize_reasoning_effort(effort).as_str() {
        REASONING_EFFORT_LOW => 1024,
        REASONING_EFFORT_MEDIUM => 4096,
        REASONING_EFFORT_HIGH => 16384,
        _ => 4096,
    }
}

/// Converts a token budget to the nearest effort level.
pub fn budget_to_effort(budget: i32) -> &'static str {
    if budget <= 2048 {
        REASONING_EFFORT_LOW
    } else if budget <= 8192 {
        REASONING_EFFORT_MEDIUM
    } else {
        REASONING_EFFORT_HIGH
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_known_protocols_and_rejects_others() {
        assert_eq!(parse_protocol("openai-chat").unwrap(), Protocol::OpenAIChat);
        let err = parse_protocol("grpc").unwrap_err();
        assert_eq!(err.protocol, "grpc");
        assert!(err.to_string().contains("unknown protocol"));
    }

    #[test]
    fn image_parses_and_normalizes_both_payload_fields() {
        let image: Image = serde_json::from_value(json!({
            "url": "https://x/y.png"
        }))
        .unwrap();
        assert!(image.is_url());
        assert!(!image.is_base64());

        let image: Image = serde_json::from_value(json!({
            "data": "AAAA", "media_type": "image/png"
        }))
        .unwrap();
        assert_eq!(image.base64, "AAAA");
        assert_eq!(image.base64_data(), "AAAA");
        assert_eq!(image.data_url(), "data:image/png;base64,AAAA");

        let image: Image = serde_json::from_value(json!({
            "base64": "BBBB", "media_type": "image/jpeg"
        }))
        .unwrap();
        assert_eq!(image.data, "BBBB");
    }

    #[test]
    fn image_serializes_base64_without_the_data_alias() {
        let image = Image {
            base64: String::new(),
            data: "DDDD".into(),
            media_type: "image/png".into(),
            ..Image::default()
        };
        assert_eq!(
            serde_json::to_value(&image).unwrap(),
            json!({"base64": "DDDD", "media_type": "image/png"})
        );
    }

    #[test]
    fn parses_data_urls() {
        assert_eq!(
            Image::parse_data_url("data:image/png;base64,AAAA"),
            Some(("image/png".into(), "AAAA".into()))
        );
        assert_eq!(Image::parse_data_url("https://x/y.png"), None);
        assert_eq!(Image::parse_data_url("data:image/png,AAAA"), None);
    }

    #[test]
    fn block_constructors_keep_type_and_payload_in_agreement() {
        assert_eq!(Block::text("hi").block_type, BlockType::Text);
        let image = Block::image_url("data:image/png;base64,AAAA");
        assert_eq!(image.block_type, BlockType::Image);
        assert!(image.image.as_ref().unwrap().is_base64());
        let tool = Block::tool_use("call_1", "lookup", Some(json!({"q": "x"})));
        assert_eq!(tool.block_type, BlockType::ToolUse);
        assert_eq!(tool.tool_use.unwrap().id, "call_1");
        let result = Block::tool_result("call_1", vec![Block::text("ok")], false);
        assert_eq!(result.block_type, BlockType::ToolResult);
        assert!(!result.tool_result.unwrap().is_error);
    }

    #[test]
    fn request_serializes_go_wire_names_and_skips_absent_fields() {
        let request = Request {
            model: "m".into(),
            messages: vec![Message {
                role: Role::User,
                content: vec![Block::text("hi")],
                ..Message::default()
            }],
            stream: true,
            ..Request::default()
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(
            value,
            json!({
                "model": "m",
                "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
                "stream": true
            })
        );
    }

    #[test]
    fn normalizes_efforts_and_budgets() {
        assert_eq!(normalize_reasoning_effort(" MINIMAL "), "low");
        assert_eq!(normalize_reasoning_effort("xhigh"), "high");
        assert_eq!(normalize_reasoning_effort("disabled"), "");
        assert_eq!(normalize_reasoning_effort("weird"), "weird");
        assert_eq!(effort_to_budget("low"), 1024);
        assert_eq!(effort_to_budget("weird"), 4096);
        assert_eq!(budget_to_effort(2048), "low");
        assert_eq!(budget_to_effort(4096), "medium");
        assert_eq!(budget_to_effort(9000), "high");
    }

    #[test]
    fn request_prefers_explicit_effort_then_budget() {
        let explicit = Request {
            reasoning_effort: "minimal".into(),
            budget_tokens: Some(9000),
            ..Request::default()
        };
        assert_eq!(explicit.reasoning_effort(), "low");
        assert_eq!(explicit.budget_tokens(), Some(9000));

        let budget_only = Request {
            budget_tokens: Some(4096),
            ..Request::default()
        };
        assert_eq!(budget_only.reasoning_effort(), "medium");

        let disabled = Request {
            reasoning: Some(ReasoningConfig {
                enabled: Some(false),
                effort: "high".into(),
                max_tokens: Some(9000),
            }),
            budget_tokens: Some(1024),
            ..Request::default()
        };
        assert_eq!(disabled.reasoning_effort(), "");
        assert_eq!(disabled.budget_tokens(), None);
    }
}

// --- responses --------------------------------------------------------------

/// Token accounting shared by responses and stream terminals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_tokens: i64,
    #[serde(default)]
    pub cache_write_tokens: i64,
    #[serde(default)]
    pub reasoning_tokens: i64,
}

/// Protocol-neutral completion response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Response {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<Block>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stop_reason: String,
    #[serde(default, skip_serializing_if = "Usage::is_default")]
    pub usage: Usage,
}

impl Usage {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Convenience: the first text block's content, if any.
impl Response {
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter(|block| block.block_type == BlockType::Text)
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>()
            .join("")
    }
}
