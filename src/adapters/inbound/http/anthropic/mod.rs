//! Anthropic Messages adapter. Client-specific field names stop at this boundary.
use crate::ports::protocol_adapter::ProtocolAdapter;
use crate::{
    domain::error::{FailureKind, ProxyError},
    domain::*,
};
use serde_json::{Value, json};
pub struct Anthropic;
impl ProtocolAdapter for Anthropic {
    fn request_purpose(&self, value: &Value) -> RequestPurpose {
        const PREFIX: &str = "You are a security monitor for autonomous AI coding agents.";
        if !matches!(value.get("stream"), None | Some(Value::Bool(false))) {
            return RequestPurpose::Conversation;
        }
        match value.get("tools") {
            None => {}
            Some(Value::Array(tools)) if tools.is_empty() => {}
            _ => return RequestPurpose::Conversation,
        }
        let is_review = match value.get("system") {
            Some(Value::String(text)) => text.starts_with(PREFIX),
            Some(Value::Array(blocks)) => blocks.iter().any(|block| {
                block.get("type").and_then(Value::as_str) == Some("text")
                    && block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.starts_with(PREFIX))
            }),
            _ => false,
        };
        if is_review {
            RequestPurpose::ActionReview
        } else {
            RequestPurpose::Conversation
        }
    }
    fn decode(&self, value: Value) -> Result<GenerationRequest, ProxyError> {
        let object = value
            .as_object()
            .ok_or_else(|| ProxyError::validation("Request body must be a JSON object"))?;
        let model = required_str(&value, "model")?.to_owned();
        if model.len() > 256 {
            return Err(ProxyError::validation("Model identifier is too long").at("model"));
        }
        let raw_messages = object
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| ProxyError::validation("messages must be an array").at("messages"))?;
        if raw_messages.is_empty() {
            return Err(ProxyError::validation("messages cannot be empty").at("messages"));
        }
        let mut messages = vec![];
        for (index, message) in raw_messages.iter().enumerate() {
            let role =
                match required_str(message, "role").map_err(|e| e.at_index("messages", index))? {
                    "system" => Role::System,
                    "user" => Role::User,
                    "assistant" => Role::Assistant,
                    _ => {
                        return Err(ProxyError::validation(
                            "Message role must be system, user or assistant",
                        )
                        .with_code("invalid_message_role")
                        .at("role")
                        .at_index("messages", index)
                        .choices(None, &["system", "user", "assistant"]));
                    }
                };
            let content = parse_content(
                message.get("content").ok_or_else(|| {
                    ProxyError::validation("Message content is required")
                        .at("content")
                        .at_index("messages", index)
                })?,
                false,
            )
            .map_err(|e| e.at_index("messages", index))?;
            if role == Role::System
                && let Some(block) = content
                    .iter()
                    .position(|part| !matches!(part, Content::Text(_)))
            {
                return Err(ProxyError::validation(
                    "System message content must contain only text",
                )
                .with_code("unsupported_system_content")
                .at("type")
                .at_index("content", block)
                .at_index("messages", index)
                .choices(None, &["text"]));
            }
            messages.push(Message { role, content });
        }
        let system = match value.get("system") {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(blocks)) => blocks
                .iter()
                .enumerate()
                .map(|(i, block)| {
                    required_str(block, "text")
                        .map(str::to_owned)
                        .map_err(|e| e.at_index("system", i))
                })
                .collect::<Result<Vec<_>, _>>()?
                .join("\n\n"),
            _ => {
                return Err(ProxyError::validation(
                    "system must be text or an array of text blocks",
                )
                .at("system"));
            }
        };
        let mut tools = vec![];
        if let Some(raw_tools) = value.get("tools") {
            for (index, tool) in raw_tools
                .as_array()
                .ok_or_else(|| ProxyError::validation("tools must be an array").at("tools"))?
                .iter()
                .enumerate()
            {
                let name = required_str(tool, "name")
                    .map_err(|e| e.at_index("tools", index))?
                    .to_owned();
                let kind = tool.get("type").and_then(Value::as_str).unwrap_or("custom");
                if kind.starts_with("web_search_") {
                    tools.push(Tool::WebSearch {
                        name,
                        allowed_domains: strings(tool.get("allowed_domains"))
                            .map_err(|e| e.at("allowed_domains").at_index("tools", index))?,
                        blocked_domains: strings(tool.get("blocked_domains"))
                            .map_err(|e| e.at("blocked_domains").at_index("tools", index))?,
                    });
                } else if matches!(kind, "custom" | "function")
                    || kind.starts_with("bash_")
                    || kind.starts_with("text_editor_")
                {
                    let parameters = tool
                        .get("input_schema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type":"object","properties":{}}));
                    if !parameters.is_object() {
                        return Err(
                            ProxyError::validation("Tool input_schema must be an object")
                                .at("input_schema")
                                .at_index("tools", index),
                        );
                    }
                    tools.push(Tool::Function {
                        name,
                        description: tool
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into(),
                        parameters,
                    });
                } else {
                    return Err(ProxyError::invalid(format!(
                        "Unsupported hosted tool type '{kind}'"
                    ))
                    .with_code("unsupported_hosted_tool")
                    .describe("Unsupported hosted tool type")
                    .at("type")
                    .at_index("tools", index)
                    .choices(
                        None,
                        &[
                            "custom",
                            "function",
                            "web_search_*",
                            "bash_*",
                            "text_editor_*",
                        ],
                    ));
                }
            }
        }
        let choice = value.get("tool_choice");
        let tool_choice = match choice
            .and_then(|c| c.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("auto")
        {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "any" => ToolChoice::Required,
            "tool" => ToolChoice::Named(
                required_str(choice.unwrap_or(&Value::Null), "name")
                    .map_err(|e| e.at("tool_choice"))?
                    .into(),
            ),
            _ => {
                return Err(ProxyError::validation("Unsupported tool_choice")
                    .at("tool_choice.type")
                    .choices(None, &["auto", "none", "any", "tool"]));
            }
        };
        if let ToolChoice::Named(name) = &tool_choice
            && !tools.iter().any(|tool| match tool {
                Tool::Function { name: n, .. } | Tool::WebSearch { name: n, .. } => n == name,
            })
        {
            return Err(
                ProxyError::validation("tool_choice names an unregistered tool")
                    .at("tool_choice.name"),
            );
        }
        let parallel_tools = !choice
            .and_then(|c| c.get("disable_parallel_tool_use"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let effort = value
            .pointer("/output_config/effort")
            .or_else(|| value.get("reasoning_effort"))
            .map(|effort| {
                effort
                    .as_str()
                    .ok_or_else(|| {
                        ProxyError::validation("Reasoning effort must be a string")
                            .with_code("invalid_reasoning_effort")
                    })?
                    .parse::<ReasoningEffort>()
            })
            .transpose()
            .map_err(|e| {
                e.at(if value.pointer("/output_config/effort").is_some() {
                    "output_config.effort"
                } else {
                    "reasoning_effort"
                })
            })?;
        let output_format = value
            .pointer("/output_config/format")
            .or_else(|| value.get("output_format"))
            .cloned();
        let compact = value
            .get("metadata")
            .and_then(|m| m.get("is_compaction"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Normal Claude Code instructions also discuss summaries and the context window.
        let compact = compact || system.contains("You are a helpful AI assistant tasked with summarizing conversations")
            || messages.last().is_some_and(|message| message.role == Role::User && message.content.iter().any(|part| matches!(part, Content::Text(text) if text.contains("CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.") && text.contains("Your task is to create a detailed summary of the conversation so far"))));
        if let Some(stream) = value.get("stream")
            && !stream.is_boolean()
        {
            return Err(ProxyError::validation("stream must be a boolean").at("stream"));
        }
        let max_output_tokens = value
            .get("max_tokens")
            .map(|limit| {
                limit
                    .as_u64()
                    .and_then(|limit| u32::try_from(limit).ok())
                    .filter(|&limit| limit > 0)
                    .ok_or_else(|| {
                        ProxyError::validation("max_tokens must be a positive integer")
                            .at("max_tokens")
                    })
            })
            .transpose()?;
        Ok(GenerationRequest {
            transcript: None,
            purpose: RequestPurpose::Conversation,
            model,
            system,
            messages,
            tools,
            tool_choice,
            parallel_tools,
            effort,
            thinking: matches!(
                value.pointer("/thinking/type").and_then(Value::as_str),
                Some("enabled" | "adaptive")
            ),
            max_output_tokens,
            output_format,
            stream: value
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            compact,
        })
    }
    fn encode_event(&self, event: GenerationEvent) -> Vec<(String, Value)> {
        let (name, value) = match event {
            GenerationEvent::Start {
                id,
                model,
                input_tokens,
            } => (
                "message_start",
                json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant","model":model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":input_tokens,"output_tokens":0}}}),
            ),
            GenerationEvent::BlockStart { index, block } => (
                "content_block_start",
                json!({"type":"content_block_start","index":index,"content_block":content_json(&block)}),
            ),
            GenerationEvent::TextDelta { index, text } => (
                "content_block_delta",
                json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":text}}),
            ),
            GenerationEvent::ThinkingDelta { index, text } => (
                "content_block_delta",
                json!({"type":"content_block_delta","index":index,"delta":{"type":"thinking_delta","thinking":text}}),
            ),
            GenerationEvent::Signature { index, signature } => (
                "content_block_delta",
                json!({"type":"content_block_delta","index":index,"delta":{"type":"signature_delta","signature":signature}}),
            ),
            GenerationEvent::ToolArgumentsDelta {
                index,
                json: partial,
            } => (
                "content_block_delta",
                json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":partial}}),
            ),
            GenerationEvent::BlockEnd { index } => (
                "content_block_stop",
                json!({"type":"content_block_stop","index":index}),
            ),
            GenerationEvent::Finish { usage, reason } => {
                return vec![
                    (
                        "message_delta".into(),
                        json!({"type":"message_delta","delta":{"stop_reason":stop_reason(reason),"stop_sequence":null},"usage":usage_json(&usage)}),
                    ),
                    ("message_stop".into(), json!({"type":"message_stop"})),
                ];
            }
            GenerationEvent::Ping => ("ping", json!({"type":"ping"})),
            GenerationEvent::NativeFrame(_)
            | GenerationEvent::QuotaSnapshot(_)
            | GenerationEvent::ItemDelta { .. }
            | GenerationEvent::ItemCitation { .. }
            | GenerationEvent::HostedWebSearchAction { .. }
            | GenerationEvent::ItemPhase { .. }
            | GenerationEvent::NativeMetadata { .. } => return vec![],
        };
        vec![(name.into(), value)]
    }
    fn encode_response(&self, response: GenerationOutput) -> Value {
        json!({"id":response.id,"type":"message","role":"assistant","model":response.model,"content":response.content.iter().map(content_json).collect::<Vec<_>>(),"stop_reason":stop_reason(response.reason),"stop_sequence":null,"usage":usage_json(&response.usage)})
    }
    fn encode_error(&self, error: &ProxyError) -> Value {
        let kind = match error.kind {
            FailureKind::Quota { .. } | FailureKind::RateLimit => "rate_limit_error",
            FailureKind::Authentication => "authentication_error",
            FailureKind::Permission => "permission_error",
            FailureKind::InvalidRequest => "invalid_request_error",
            FailureKind::NoAccounts => "overloaded_error",
            _ => "api_error",
        };
        json!({"type":"error","error":{"type":kind,"message":error.message}})
    }
    fn encode_stream_error(&self, error: &ProxyError) -> Vec<(String, Value)> {
        vec![("error".into(), self.encode_error(error))]
    }
}
pub fn usage_json(usage: &Usage) -> Value {
    json!({"input_tokens":usage.input.saturating_sub(usage.cached),"output_tokens":usage.output,"cache_creation_input_tokens":0,"cache_read_input_tokens":usage.cached,"output_tokens_details":{"reasoning_tokens":usage.reasoning,"thinking_tokens":usage.reasoning}})
}
fn stop_reason(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "max_tokens",
        StopReason::PauseTurn | StopReason::Incomplete => "pause_turn",
        StopReason::ContentFiltered => "refusal",
        StopReason::Refusal => "refusal",
        StopReason::ModelContextWindowExceeded => "model_context_window_exceeded",
    }
}
pub fn content_json(content: &Content) -> Value {
    match content {
        Content::Item(_) => Value::Null,
        Content::Text(text) => json!({"type":"text","text":text}),
        Content::Image { media_type, data } => {
            json!({"type":"image","source":{"type":"base64","media_type":media_type,"data":data}})
        }
        Content::ToolCall {
            id,
            name,
            arguments,
        } => json!({"type":"tool_use","id":id,"name":name,"input":arguments}),
        Content::ToolResult {
            id,
            content,
            is_error,
        } => {
            json!({"type":"tool_result","tool_use_id":id,"content":content.iter().map(content_json).collect::<Vec<_>>(),"is_error":is_error})
        }
        Content::Thinking { summary, signature } => {
            json!({"type":"thinking","thinking":summary,"signature":signature.as_deref().unwrap_or("")})
        }
        Content::HostedCall { id, name, input } => {
            json!({"type":"server_tool_use","id":id,"name":name,"input":input})
        }
        Content::HostedResult { id, results } => {
            json!({"type":"web_search_tool_result","tool_use_id":id,"content":results})
        }
    }
}
fn required_str<'a>(value: &'a Value, field: &'static str) -> Result<&'a str, ProxyError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ProxyError::invalid(format!("'{field}' must be a nonempty string"))
                .describe("Expected a nonempty string")
                .at(field)
        })
}
fn strings(value: Option<&Value>) -> Result<Vec<String>, ProxyError> {
    match value {
        None => Ok(vec![]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ProxyError::validation("Expected an array of strings"))
            })
            .collect(),
        _ => Err(ProxyError::validation("Expected an array of strings")),
    }
}
fn parse_content(value: &Value, in_result: bool) -> Result<Vec<Content>, ProxyError> {
    if let Some(text) = value.as_str() {
        return Ok(vec![Content::Text(text.into())]);
    }
    let array = value
        .as_array()
        .ok_or_else(|| ProxyError::validation("Content must be text or an array").at("content"))?;
    array
        .iter()
        .enumerate()
        .map(|(index, block)| {
            parse_block(block, in_result).map_err(|e| e.at_index("content", index))
        })
        .collect()
}

const CONTENT_TYPES: &[&str] = &[
    "text",
    "image",
    "tool_use",
    "tool_result",
    "thinking",
    "redacted_thinking",
    "server_tool_use",
    "web_search_tool_result",
];

fn parse_block(block: &Value, in_result: bool) -> Result<Content, ProxyError> {
    const RESULT_TYPES: &[&str] = &["text", "image", "tool_reference"];
    let kind = required_str(block, "type")?;
    let supported = if in_result {
        RESULT_TYPES
    } else {
        CONTENT_TYPES
    };
    if !supported.contains(&kind) {
        return Err(unsupported_block(kind, supported));
    }
    match kind {
        "tool_reference" => {
            // Claude Code supplies the actual tool declarations separately. The
            // reference is a local search result, never a new executable tool.
            let name = required_str(block, "tool_name")?;
            if !super::valid_identifier(name) {
                return Err(ProxyError::validation("Invalid tool reference name").at("tool_name"));
            }
            Ok(Content::Text(
                json!({"type":"tool_reference","tool_name":name}).to_string(),
            ))
        }
        "text" => Ok(Content::Text(
            block
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| ProxyError::validation("Missing text").at("text"))?
                .into(),
        )),
        "image" => {
            let source = block
                .get("source")
                .ok_or_else(|| ProxyError::validation("Missing image source").at("source"))?;
            if source.get("type").and_then(Value::as_str) != Some("base64") {
                return Err(
                    ProxyError::validation("Only base64 image sources are supported")
                        .at("source.type")
                        .choices(None, &["base64"]),
                );
            }
            let media_type = required_str(source, "media_type")
                .map_err(|e| e.at("source"))?
                .to_owned();
            if !["image/png", "image/jpeg", "image/webp", "image/gif"]
                .contains(&media_type.as_str())
            {
                return Err(
                    ProxyError::validation("Unsupported image media_type").at("source.media_type")
                );
            }
            Ok(Content::Image {
                media_type,
                data: required_str(source, "data")
                    .map_err(|e| e.at("source"))?
                    .into(),
            })
        }
        "tool_use" => Ok(Content::ToolCall {
            id: required_str(block, "id")?.into(),
            name: required_str(block, "name")?.into(),
            arguments: block
                .get("input")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| {
                    ProxyError::validation("Tool input must be an object").at("input")
                })?,
        }),
        "tool_result" => Ok(Content::ToolResult {
            id: required_str(block, "tool_use_id")?.into(),
            content: parse_content(
                block
                    .get("content")
                    .unwrap_or(&Value::String(String::new())),
                true,
            )?,
            is_error: block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "thinking" => Ok(Content::Thinking {
            summary: block
                .get("thinking")
                .and_then(Value::as_str)
                .unwrap_or("")
                .into(),
            signature: block
                .get("signature")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }),
        "redacted_thinking" => Ok(Content::Thinking {
            summary: String::new(),
            signature: None,
        }),
        "server_tool_use" => Ok(Content::HostedCall {
            id: required_str(block, "id")?.into(),
            name: required_str(block, "name")?.into(),
            input: block.get("input").cloned().unwrap_or(Value::Null),
        }),
        "web_search_tool_result" => Ok(Content::HostedResult {
            id: required_str(block, "tool_use_id")?.into(),
            results: block.get("content").cloned().unwrap_or(Value::Null),
        }),
        other => Err(unsupported_block(other, supported)),
    }
}

fn unsupported_block(other: &str, supported: &'static [&'static str]) -> ProxyError {
    // Never reflect arbitrary client strings into diagnostics.
    let received = [
        "tool_reference",
        "document",
        "search_result",
        "container_upload",
        "code_execution_tool_result",
        "web_fetch_tool_result",
        "mcp_tool_use",
        "mcp_tool_result",
        "tool_search_tool_result",
        "input_text",
        "output_text",
    ]
    .into_iter()
    .find(|&label| label == other)
    .unwrap_or("unknown");
    ProxyError::invalid(format!("Unsupported content block '{other}'"))
        .with_code("unsupported_content_type")
        .describe("Unsupported Anthropic content block type")
        .at("type")
        .choices(Some(received), supported)
}
