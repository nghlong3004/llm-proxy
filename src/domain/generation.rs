//! Agent- and provider-neutral messages/events exchanged by protocol and provider strategies.
use crate::domain::error::ProxyError;
use serde_json::{Map, Value};
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}
#[derive(Clone, Debug)]
pub enum Content {
    Text(String),
    Image {
        media_type: String,
        data: String,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolResult {
        id: String,
        content: Vec<Content>,
        is_error: bool,
    },
    Thinking {
        summary: String,
        signature: Option<String>,
    },
    HostedCall {
        id: String,
        name: String,
        input: Value,
    },
    HostedResult {
        id: String,
        results: Value,
    },
    Item(Box<TranscriptItem>),
}

/// An ordered transcript item whose identity cannot be reduced to an individual content block.
#[derive(Clone, Debug)]
pub enum TranscriptItem {
    Message {
        id: Option<String>,
        parts: Vec<MessagePart>,
        phase: Option<String>,
    },
    Call {
        item_id: Option<String>,
        call_id: String,
        name: String,
        input: ToolInput,
        namespace: Option<String>,
    },
    Result {
        item_id: Option<String>,
        call_id: String,
        custom: bool,
        output: Value,
        name: Option<String>,
        namespace: Option<String>,
    },
    Reasoning {
        id: Option<String>,
        summary: Vec<String>,
        signature: Option<String>,
    },
    HostedWebSearch {
        id: String,
        action: Option<Value>,
    },
    Extension {
        id: Option<String>,
        payload: Value,
    },
}

#[derive(Clone, Debug)]
pub enum MessagePart {
    Text {
        text: String,
        citations: Vec<UrlCitation>,
    },
    Refusal(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlCitation {
    pub url: String,
    pub title: String,
    pub start_index: usize,
    pub end_index: usize,
}

impl UrlCitation {
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.url.capacity() + self.title.capacity()
    }
}

#[derive(Clone, Debug)]
pub enum ToolInput {
    Function(String),
    Custom(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemDeltaKind {
    Text,
    Refusal,
    Summary,
    Function,
    Custom,
}

pub(crate) const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_GENERATED_BYTES: usize = 16 * 1024 * 1024;

impl Content {
    pub(crate) fn retained_bytes(&self) -> Result<usize, ProxyError> {
        self.retained_bytes_at_depth(0)
    }

    fn retained_bytes_at_depth(&self, depth: usize) -> Result<usize, ProxyError> {
        if depth >= 128 {
            return Err(ProxyError::protocol(
                "Response content is too deeply nested",
            ));
        }
        let mut bytes = std::mem::size_of::<Self>();
        match self {
            Self::Text(text) => bytes = bytes.saturating_add(text.capacity()),
            Self::Image { media_type, data } => {
                bytes = bytes
                    .saturating_add(media_type.capacity())
                    .saturating_add(data.capacity());
            }
            Self::ToolCall {
                id,
                name,
                arguments,
            }
            | Self::HostedCall {
                id,
                name,
                input: arguments,
            } => {
                bytes = bytes
                    .saturating_add(id.capacity())
                    .saturating_add(name.capacity())
                    .saturating_add(json_retained_bytes(arguments)?);
            }
            Self::ToolResult { id, content, .. } => {
                bytes = bytes.saturating_add(id.capacity());
                for block in content {
                    bytes = bytes.saturating_add(block.retained_bytes_at_depth(depth + 1)?);
                    check_retained_bytes(bytes)?;
                }
            }
            Self::Thinking { summary, signature } => {
                bytes = bytes
                    .saturating_add(summary.capacity())
                    .saturating_add(signature.as_ref().map_or(0, String::capacity));
            }
            Self::Item(item) => bytes = bytes.saturating_add(item.retained_bytes()?),
            Self::HostedResult { id, results } => {
                bytes = bytes
                    .saturating_add(id.capacity())
                    .saturating_add(json_retained_bytes(results)?);
            }
        }
        check_retained_bytes(bytes)
    }
}

impl TranscriptItem {
    fn retained_bytes(&self) -> Result<usize, ProxyError> {
        let optional = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
        let payload = match self {
            Self::Message { id, parts, phase } => parts.iter().fold(
                optional(id).saturating_add(optional(phase)),
                |bytes, part| {
                    let payload = match part {
                        MessagePart::Text { text, citations } => {
                            citations.iter().fold(text.capacity(), |bytes, citation| {
                                bytes.saturating_add(citation.retained_bytes())
                            })
                        }
                        MessagePart::Refusal(text) => text.capacity(),
                    };
                    bytes
                        .saturating_add(std::mem::size_of::<MessagePart>())
                        .saturating_add(payload)
                },
            ),
            Self::Call {
                item_id,
                call_id,
                name,
                input,
                namespace,
            } => {
                let (ToolInput::Function(text) | ToolInput::Custom(text)) = input;
                optional(item_id)
                    .saturating_add(call_id.capacity())
                    .saturating_add(name.capacity())
                    .saturating_add(text.capacity())
                    .saturating_add(optional(namespace))
            }
            Self::Result {
                item_id,
                call_id,
                output,
                name,
                namespace,
                ..
            } => optional(item_id)
                .saturating_add(call_id.capacity())
                .saturating_add(optional(name))
                .saturating_add(optional(namespace))
                .saturating_add(json_retained_bytes(output)?),
            Self::Reasoning {
                id,
                summary,
                signature,
            } => summary.iter().fold(
                optional(id).saturating_add(optional(signature)),
                |bytes, text| {
                    bytes
                        .saturating_add(std::mem::size_of::<String>())
                        .saturating_add(text.capacity())
                },
            ),
            Self::HostedWebSearch { id, action } => id
                .capacity()
                .saturating_add(action.as_ref().map_or(Ok(0), json_retained_bytes)?),
            Self::Extension { id, payload } => {
                optional(id).saturating_add(json_retained_bytes(payload)?)
            }
        };
        Ok(std::mem::size_of::<Self>().saturating_add(payload))
    }

    pub(crate) fn append_delta(
        &mut self,
        part: usize,
        kind: ItemDeltaKind,
        text: &str,
    ) -> Result<(), ProxyError> {
        let invalid = || ProxyError::protocol("Item delta does not match its content");
        let value = match (self, kind) {
            (Self::Message { parts, .. }, ItemDeltaKind::Text | ItemDeltaKind::Refusal) => {
                if part == parts.len() && part < 4096 {
                    parts.push(if kind == ItemDeltaKind::Text {
                        MessagePart::Text {
                            text: String::new(),
                            citations: Vec::new(),
                        }
                    } else {
                        MessagePart::Refusal(String::new())
                    });
                }
                match (parts.get_mut(part), kind) {
                    (Some(MessagePart::Text { text: value, .. }), ItemDeltaKind::Text)
                    | (Some(MessagePart::Refusal(value)), ItemDeltaKind::Refusal) => value,
                    _ => return Err(invalid()),
                }
            }
            (Self::Reasoning { summary, .. }, ItemDeltaKind::Summary) => {
                if part == summary.len() && part < 4096 {
                    summary.push(String::new());
                }
                summary.get_mut(part).ok_or_else(invalid)?
            }
            (
                Self::Call {
                    input: ToolInput::Function(value),
                    ..
                },
                ItemDeltaKind::Function,
            )
            | (
                Self::Call {
                    input: ToolInput::Custom(value),
                    ..
                },
                ItemDeltaKind::Custom,
            ) if part == 0 => value,
            _ => return Err(invalid()),
        };
        value.push_str(text);
        Ok(())
    }

    pub(crate) fn validate_output(&self) -> Result<(), ProxyError> {
        match self {
            Self::Call {
                input: ToolInput::Function(value),
                ..
            } => {
                json_argument_bytes(value)?;
                if !serde_json::from_str::<Value>(value).is_ok_and(|v| v.is_object()) {
                    return Err(ProxyError::protocol("Invalid function arguments"));
                }
            }
            Self::Call {
                input: ToolInput::Custom(value),
                ..
            } if value.is_empty() => {
                return Err(ProxyError::protocol("Missing custom tool input"));
            }
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn json_argument_bytes(json: &str) -> Result<usize, ProxyError> {
    let mut bytes = json.len().saturating_add(std::mem::size_of::<Value>());
    let mut quoted = false;
    let mut escaped = false;
    // Bound the eventual tree before deserializing, without allocating a second tree to count it.
    for byte in json.bytes() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else {
            bytes = bytes.saturating_add(match byte {
                b'"' => {
                    quoted = true;
                    0
                }
                b'[' | b'{' | b',' => std::mem::size_of::<Value>(),
                b':' => std::mem::size_of::<Value>() + std::mem::size_of::<String>(),
                _ => 0,
            });
            check_retained_bytes(bytes)?;
        }
    }
    check_retained_bytes(bytes)
}

pub(crate) fn json_retained_bytes(value: &Value) -> Result<usize, ProxyError> {
    json_retained_bytes_at_depth(value, 0)
}

fn json_retained_bytes_at_depth(value: &Value, depth: usize) -> Result<usize, ProxyError> {
    if depth >= 128 {
        return Err(ProxyError::protocol("Response JSON is too deeply nested"));
    }
    // Count nodes as well as strings: a small JSON array of nulls can retain much more memory.
    let mut bytes = std::mem::size_of::<Value>();
    match value {
        Value::String(text) => bytes = bytes.saturating_add(text.capacity()),
        Value::Array(values) => {
            for value in values {
                bytes = bytes.saturating_add(json_retained_bytes_at_depth(value, depth + 1)?);
                check_retained_bytes(bytes)?;
            }
        }
        Value::Object(values) => {
            for (key, value) in values {
                bytes = bytes
                    .saturating_add(std::mem::size_of::<String>())
                    .saturating_add(key.capacity())
                    .saturating_add(json_retained_bytes_at_depth(value, depth + 1)?);
                check_retained_bytes(bytes)?;
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
    check_retained_bytes(bytes)
}

fn check_retained_bytes(bytes: usize) -> Result<usize, ProxyError> {
    if bytes > MAX_GENERATED_BYTES {
        Err(ProxyError::protocol("Retained response exceeds 16 MiB"))
    } else {
        Ok(bytes)
    }
}

#[derive(Clone, Debug)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Content>,
}
#[derive(Clone, Debug)]
pub enum Tool {
    Function {
        namespace: Option<String>,
        name: String,
        description: String,
        parameters: Value,
    },
    WebSearch {
        name: String,
        allowed_domains: Vec<String>,
        blocked_domains: Vec<String>,
    },
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ToolChoice {
    #[default]
    Auto,
    None,
    Required,
    Named(String),
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RequestPurpose {
    #[default]
    Conversation,
    ActionReview,
}
impl RequestPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::ActionReview => "action_review",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningEffort {
    None,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}
impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}
impl std::str::FromStr for ReasoningEffort {
    type Err = ProxyError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "none" => Ok(Self::None),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            _ => Err(ProxyError::validation("Unsupported reasoning effort")
                .with_code("invalid_reasoning_effort")),
        }
    }
}
/// Native Responses envelope, kept separate from normalized cross-protocol fields.
#[derive(Clone, Default)]
pub struct NativeRequest {
    pub body: Map<String, Value>,
}

impl std::fmt::Debug for NativeRequest {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("NativeRequest").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default)]
pub struct SamplingControls {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u64>,
    pub stop_sequences: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct GenerationRequest {
    pub transcript: Option<NativeRequest>,
    pub purpose: RequestPurpose,
    pub model: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    pub tool_choice: ToolChoice,
    pub parallel_tools: bool,
    pub effort: Option<ReasoningEffort>,
    pub thinking: bool,
    pub max_output_tokens: Option<u32>,
    pub sampling: SamplingControls,
    pub output_format: Option<Value>,
    pub stream: bool,
    pub compact: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub reasoning: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    PauseTurn,
    Refusal,
    ModelContextWindowExceeded,
    Incomplete,
    ContentFiltered,
}

impl StopReason {
    pub fn incomplete(&self) -> bool {
        matches!(
            self,
            Self::MaxTokens
                | Self::ModelContextWindowExceeded
                | Self::Incomplete
                | Self::ContentFiltered
        )
    }
}
/// A validated public native frame. Its payload can contain tool data and signed
/// replay state; never expose it through diagnostic formatting.
#[derive(Clone)]
pub struct NativeFrame {
    pub(crate) payload: Value,
    pub(crate) completion: Option<(Usage, StopReason)>,
}

impl std::fmt::Debug for NativeFrame {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("NativeFrame").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub enum GenerationEvent {
    NativeFrame(NativeFrame),
    Start {
        id: String,
        model: String,
        input_tokens: u64,
    },
    BlockStart {
        index: usize,
        block: Content,
    },
    TextDelta {
        index: usize,
        text: String,
    },
    ThinkingDelta {
        index: usize,
        text: String,
    },
    Signature {
        index: usize,
        signature: String,
    },
    ToolArgumentsDelta {
        index: usize,
        json: String,
    },
    ItemDelta {
        index: usize,
        part: usize,
        kind: ItemDeltaKind,
        text: String,
    },
    ItemCitation {
        index: usize,
        part: usize,
        citation: UrlCitation,
    },
    HostedWebSearchAction {
        index: usize,
        action: Value,
    },
    ItemPhase {
        index: usize,
        phase: String,
    },
    NativeMetadata {
        end_turn: bool,
    },
    BlockEnd {
        index: usize,
    },
    Finish {
        usage: Usage,
        reason: StopReason,
    },
    QuotaSnapshot(Value),
    Ping,
}
impl GenerationEvent {
    /// Both normalized and native providers report completion to the same
    /// failover, affinity and request-accounting paths.
    pub(crate) fn completion(&self) -> Option<(&Usage, &StopReason)> {
        match self {
            Self::Finish { usage, reason } => Some((usage, reason)),
            Self::NativeFrame(frame) => frame.completion.as_ref().map(|(u, r)| (u, r)),
            _ => None,
        }
    }

    /// Providers may map handshake metadata to Ping, but all generation events commit.
    pub fn commits_generation(&self) -> bool {
        !matches!(self, Self::Ping | Self::QuotaSnapshot(_))
    }
}

#[derive(Clone)]
pub struct RequestContext {
    pub request_id: String,
    pub session_id: Option<String>,
}
#[derive(Clone)]
pub struct GenerationOutput {
    pub id: String,
    pub model: String,
    pub content: Vec<Content>,
    pub unfinished: std::collections::BTreeSet<usize>,
    pub native_end_turn: Option<bool>,
    pub usage: Usage,
    pub reason: StopReason,
}
/// The stream is lazy: dropping it must cancel its upstream work.
pub type EventStream =
    futures_util::stream::BoxStream<'static, Result<GenerationEvent, ProxyError>>;
