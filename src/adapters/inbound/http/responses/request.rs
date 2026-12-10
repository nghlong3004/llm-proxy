use crate::domain::{error::ProxyError, *};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

const MAX_ITEMS: usize = 4096;
const MAX_TOOL_INPUT: usize = 1024 * 1024;
const MAX_REASONING_ENVELOPE: usize = 12 * 1024 * 1024;

pub(super) fn decode(value: Value) -> Result<GenerationRequest, ProxyError> {
    fields(
        &value,
        &[
            "model",
            "input",
            "instructions",
            "stream",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "reasoning",
            "include",
            "text",
            "store",
            "max_output_tokens",
            "prompt_cache_key",
            "client_metadata",
        ],
    )?;
    if boolean(&value, "store", false)? {
        return Err(ProxyError::invalid("Stored Responses are not supported"));
    }
    // Codex sends advisory client metadata. Never forward it or use it as identity.
    if let Some(metadata) = value.get("client_metadata")
        && !metadata.is_null()
        && !metadata.as_object().is_some_and(|m| m.len() <= 32)
    {
        return Err(ProxyError::invalid("Invalid client metadata"));
    }
    let model = required(&value, "model")?;
    let system = optional(&value, "instructions")?.unwrap_or_default();
    let input = value
        .get("input")
        .ok_or_else(|| ProxyError::invalid("input is required"))?;
    let messages = match input {
        Value::String(text) => vec![Message {
            role: Role::User,
            content: vec![Content::Text(text.clone())],
        }],
        _ => decode_items(array(input)?)?,
    };
    let (tools, types) = decode_tools(value.get("tools"))?;
    let tool_choice = match value.get("tool_choice") {
        None | Some(Value::Null) => ToolChoice::Auto,
        Some(Value::String(s)) => match s.as_str() {
            "auto" => ToolChoice::Auto,
            "none" => ToolChoice::None,
            "required" => ToolChoice::Required,
            _ => return Err(ProxyError::invalid("Unsupported tool choice")),
        },
        Some(choice) => {
            fields(choice, &["type", "name"])?;
            let name = required(choice, "name")?;
            let kind = required(choice, "type")?;
            if types.get(name.as_str()).copied() != Some(kind.as_str()) {
                return Err(ProxyError::invalid(
                    "Tool choice does not match a declaration",
                ));
            }
            ToolChoice::Named(name)
        }
    };
    if tool_choice == ToolChoice::Required && tools.is_empty() {
        return Err(ProxyError::invalid(
            "Required tool choice needs at least one tool",
        ));
    }
    let mut options = TranscriptOptions::default();
    if let Some(include) = value.get("include").filter(|v| !v.is_null()) {
        for item in array(include)? {
            if item.as_str() != Some("reasoning.encrypted_content") {
                return Err(ProxyError::invalid("Unsupported include value"));
            }
            options.encrypted_reasoning = true;
        }
    }
    options.cache_key = optional(&value, "prompt_cache_key")?;
    if options
        .cache_key
        .as_ref()
        .is_some_and(|s| !super::valid_identifier(s))
    {
        return Err(ProxyError::invalid("Invalid prompt_cache_key"));
    }
    let mut effort = None;
    if let Some(reasoning) = value.get("reasoning").filter(|v| !v.is_null()) {
        fields(reasoning, &["effort", "summary"])?;
        effort = optional(reasoning, "effort")?
            .map(|e| e.parse())
            .transpose()?;
        options.reasoning_summary = choice(reasoning, "summary", &["auto", "concise", "detailed"])?;
    }
    let mut output_format = None;
    if let Some(text) = value.get("text").filter(|v| !v.is_null()) {
        fields(text, &["format", "verbosity"])?;
        options.verbosity = choice(text, "verbosity", &["low", "medium", "high"])?;
        if let Some(format) = text.get("format").filter(|v| !v.is_null()) {
            match format.get("type").and_then(Value::as_str) {
                Some("text") => {
                    fields(format, &["type"])?;
                }
                Some("json_schema") => {
                    fields(format, &["type", "name", "description", "schema", "strict"])?;
                    required(format, "name")?;
                    optional(format, "description")?;
                    boolean(format, "strict", false)?;
                    if !format.get("schema").is_some_and(Value::is_object) {
                        return Err(ProxyError::invalid(
                            "Structured output requires a schema object",
                        ));
                    }
                    output_format = Some(format.clone());
                }
                _ => return Err(ProxyError::invalid("Unsupported text format")),
            }
        }
    }
    let max_output_tokens = value
        .get("max_output_tokens")
        .filter(|v| !v.is_null())
        .map(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| ProxyError::invalid("max_output_tokens must be a positive integer"))
        })
        .transpose()?;
    Ok(GenerationRequest {
        purpose: RequestPurpose::Conversation,
        transcript: Some(options),
        model,
        system,
        messages,
        tools,
        tool_choice,
        parallel_tools: boolean(&value, "parallel_tool_calls", true)?,
        stream: boolean(&value, "stream", false)?,
        effort,
        thinking: false,
        max_output_tokens,
        output_format,
        compact: false,
    })
}

fn decode_items(items: &[Value]) -> Result<Vec<Message>, ProxyError> {
    let mut item_ids = HashSet::new();
    let mut pending = HashMap::new();
    let mut call_ids = HashSet::new();
    let mut messages = Vec::with_capacity(items.len());
    for item in items {
        let id = optional(item, "id")?;
        if let Some(id) = id.as_deref()
            && (!super::valid_identifier(id) || !item_ids.insert(required_ref(item, "id")?))
        {
            return Err(ProxyError::invalid("Invalid or duplicate item ID"));
        }
        choice(item, "status", &["completed"])?;
        let (role, body) = match item
            .get("type")
            .map(|_| required_ref(item, "type"))
            .transpose()?
            .unwrap_or("message")
        {
            "message" => {
                fields(item, &["type", "id", "role", "content", "status"])?;
                let role = match required_ref(item, "role")? {
                    "system" => Role::System,
                    "developer" => Role::Developer,
                    "user" => Role::User,
                    "assistant" => Role::Assistant,
                    _ => return Err(ProxyError::invalid("Unsupported message role")),
                };
                let content = item
                    .get("content")
                    .ok_or_else(|| ProxyError::invalid("Missing message content"))?;
                let parts = if let Some(text) = content.as_str() {
                    vec![MessagePart::Text(text.to_owned())]
                } else {
                    array(content)?.iter().map(|part| match required_ref(part, "type")? {
                        "input_text" if role != Role::Assistant => {
                            fields(part, &["type", "text"])?;
                            Ok(MessagePart::Text(string(part, "text")?))
                        }
                        "output_text" if role == Role::Assistant => {
                            fields(part, &["type", "text", "annotations", "logprobs"])?;
                            for name in ["annotations", "logprobs"] {
                                if let Some(v) = part.get(name) && !v.is_null() && !array(v)?.is_empty() {
                                    return Err(ProxyError::invalid("Nonempty historical annotations or logprobs are unsupported"));
                                }
                            }
                            Ok(MessagePart::Text(string(part, "text")?))
                        }
                        "refusal" if role == Role::Assistant => {
                            fields(part, &["type", "refusal"])?;
                            Ok(MessagePart::Refusal(string(part, "refusal")?))
                        }
                        _ => Err(ProxyError::invalid("Unsupported message content for role")),
                    }).collect::<Result<Vec<_>, _>>()?
                };
                (role, TranscriptItem::Message { id, parts })
            }
            kind @ ("custom_tool_call" | "function_call") => {
                let custom = kind == "custom_tool_call";
                let field = if custom { "input" } else { "arguments" };
                fields(item, &["type", "id", "call_id", "name", field, "status"])?;
                let key = checked_id(item, "call_id")?;
                if !call_ids.insert(key) {
                    return Err(ProxyError::invalid("Duplicate tool call ID"));
                }
                pending.insert(key, custom);
                let name = tool_name(item)?;
                let raw = required(item, field)?;
                if raw.len() > MAX_TOOL_INPUT {
                    return Err(ProxyError::invalid("Tool input exceeds 1 MiB"));
                }
                let input = if custom {
                    ToolInput::Custom(raw)
                } else {
                    if !serde_json::from_str::<Value>(&raw).is_ok_and(|v| v.is_object()) {
                        return Err(ProxyError::invalid(
                            "Function arguments must be a JSON object",
                        ));
                    }
                    ToolInput::Function(raw)
                };
                (
                    Role::Assistant,
                    TranscriptItem::Call {
                        item_id: id,
                        call_id: key.to_owned(),
                        name,
                        input,
                    },
                )
            }
            kind @ ("custom_tool_call_output" | "function_call_output") => {
                fields(item, &["type", "id", "call_id", "output", "status"])?;
                let custom = kind == "custom_tool_call_output";
                let key = checked_id(item, "call_id")?;
                if pending.remove(key) != Some(custom) {
                    return Err(ProxyError::invalid(
                        "Tool output does not match a prior call",
                    ));
                }
                let output = string(item, "output")?;
                (
                    Role::User,
                    TranscriptItem::Result {
                        item_id: id,
                        call_id: key.to_owned(),
                        custom,
                        output,
                    },
                )
            }
            "reasoning" => {
                fields(
                    item,
                    &[
                        "type",
                        "id",
                        "summary",
                        "encrypted_content",
                        "content",
                        "status",
                    ],
                )?;
                // Codex serializes the unpopulated private-content field as JSON null.
                if item
                    .get("content")
                    .is_some_and(|content| !content.is_null())
                {
                    return Err(ProxyError::invalid(
                        "Plain private reasoning is unsupported",
                    ));
                }
                let mut summary = Vec::new();
                if let Some(parts) = item.get("summary") {
                    for part in array(parts)? {
                        fields(part, &["type", "text"])?;
                        if required_ref(part, "type")? != "summary_text" {
                            return Err(ProxyError::invalid("Unsupported reasoning summary part"));
                        }
                        summary.push(string(part, "text")?);
                    }
                }
                let signature = optional(item, "encrypted_content")?;
                if signature
                    .as_ref()
                    .is_some_and(|s| id.is_none() || s.len() > MAX_REASONING_ENVELOPE)
                {
                    return Err(ProxyError::invalid("Invalid reasoning envelope"));
                }
                (
                    Role::Assistant,
                    TranscriptItem::Reasoning {
                        id,
                        summary,
                        signature,
                    },
                )
            }
            _ => return Err(ProxyError::invalid("Unsupported input item type")),
        };
        messages.push(Message {
            role,
            content: vec![Content::Item(Box::new(body))],
        });
    }
    Ok(messages)
}

fn decode_tools(value: Option<&Value>) -> Result<(Vec<Tool>, HashMap<&str, &str>), ProxyError> {
    let mut types = HashMap::new();
    let mut tools = Vec::new();
    if let Some(value) = value.filter(|v| !v.is_null()) {
        for tool in array(value)? {
            let kind = required_ref(tool, "type")?;
            let name = tool_name(tool)?;
            if types.insert(required_ref(tool, "name")?, kind).is_some() {
                return Err(ProxyError::invalid("Conflicting tool declarations"));
            }
            let description = optional(tool, "description")?;
            tools.push(match kind {
                "function" => {
                    fields(
                        tool,
                        &["type", "name", "description", "parameters", "strict"],
                    )?;
                    let parameters = tool.get("parameters").filter(|v| !v.is_null()).cloned();
                    if parameters.as_ref().is_some_and(|v| !v.is_object()) {
                        return Err(ProxyError::invalid(
                            "Function parameters must be a schema object",
                        ));
                    }
                    let strict = tool
                        .get("strict")
                        .filter(|v| !v.is_null())
                        .map(|_| boolean(tool, "strict", false))
                        .transpose()?;
                    Tool::FunctionSpec {
                        name,
                        description,
                        parameters,
                        strict,
                    }
                }
                "custom" => {
                    fields(tool, &["type", "name", "description", "format"])?;
                    let grammar = match tool.get("format").filter(|v| !v.is_null()) {
                        None => None,
                        Some(format) => match required_ref(format, "type")? {
                            "text" => {
                                fields(format, &["type"])?;
                                None
                            }
                            "grammar" => {
                                fields(format, &["type", "syntax", "definition"])?;
                                let syntax = choice(format, "syntax", &["lark", "regex"])?
                                    .ok_or_else(|| ProxyError::invalid("Missing grammar syntax"))?;
                                let definition = required(format, "definition")?;
                                if definition.len() > MAX_TOOL_INPUT {
                                    return Err(ProxyError::invalid("Tool grammar exceeds 1 MiB"));
                                }
                                Some(Grammar { syntax, definition })
                            }
                            _ => return Err(ProxyError::invalid("Unsupported custom tool format")),
                        },
                    };
                    Tool::Custom {
                        name,
                        description,
                        grammar,
                    }
                }
                _ => return Err(ProxyError::invalid("Unsupported tool declaration type")),
            });
        }
    }
    Ok((tools, types))
}

fn fields<'a>(value: &'a Value, supported: &[&str]) -> Result<&'a Map<String, Value>, ProxyError> {
    let object = value
        .as_object()
        .ok_or_else(|| ProxyError::invalid("Expected a JSON object"))?;
    if object.keys().any(|key| !supported.contains(&key.as_str())) {
        return Err(ProxyError::invalid("Request contains an unsupported field")
            .with_code("unsupported_parameter"));
    }
    Ok(object)
}

fn array(value: &Value) -> Result<&[Value], ProxyError> {
    value
        .as_array()
        .filter(|v| v.len() <= MAX_ITEMS)
        .map(Vec::as_slice)
        .ok_or_else(|| ProxyError::invalid("Expected an array with at most 4096 entries"))
}

fn optional(value: &Value, field: &str) -> Result<Option<String>, ProxyError> {
    value
        .get(field)
        .filter(|v| !v.is_null())
        .map(|_| string(value, field))
        .transpose()
}

fn boolean(value: &Value, field: &str, default: bool) -> Result<bool, ProxyError> {
    value
        .get(field)
        .filter(|v| !v.is_null())
        .map_or(Ok(default), |v| {
            v.as_bool()
                .ok_or_else(|| ProxyError::invalid(format!("{field} must be a boolean")))
        })
}

fn choice(value: &Value, field: &str, allowed: &[&str]) -> Result<Option<String>, ProxyError> {
    let value = optional(value, field)?;
    if value.as_deref().is_some_and(|v| !allowed.contains(&v)) {
        return Err(ProxyError::invalid(format!("Unsupported {field} value")));
    }
    Ok(value)
}

fn string(value: &Value, field: &str) -> Result<String, ProxyError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ProxyError::invalid(format!("{field} must be a string")))
}

fn required_ref<'a>(value: &'a Value, field: &str) -> Result<&'a str, ProxyError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProxyError::invalid(format!("{field} must be a nonempty string")))
}

fn required(value: &Value, field: &str) -> Result<String, ProxyError> {
    required_ref(value, field).map(str::to_owned)
}

fn checked_id<'a>(value: &'a Value, field: &str) -> Result<&'a str, ProxyError> {
    let id = required_ref(value, field)?;
    if !super::valid_identifier(id) {
        return Err(ProxyError::invalid("Invalid item or call identifier"));
    }
    Ok(id)
}

fn tool_name(value: &Value) -> Result<String, ProxyError> {
    let name = required_ref(value, "name")?;
    if name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(ProxyError::invalid("Invalid tool name"));
    }
    Ok(name.to_owned())
}
