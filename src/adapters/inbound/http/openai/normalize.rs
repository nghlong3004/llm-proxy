//! Stateless full-history subset. Native relay never enters this decoder.
use crate::domain::{error::ProxyError, *};
use serde_json::{Value, json};

fn unsupported(message: &'static str) -> ProxyError {
    ProxyError::validation(message).with_code("unsupported_feature")
}

fn required<'a>(item: &'a Value, key: &'static str) -> Result<&'a str, ProxyError> {
    item[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProxyError::validation("Expected nonempty text").at(key))
}

fn parts(value: &mut Value) -> Result<Vec<Content>, ProxyError> {
    if let Value::String(text) = value {
        return Ok(vec![Content::Text(std::mem::take(text))]);
    }
    value
        .as_array_mut()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| ProxyError::validation("Expected text or content parts"))?
        .iter_mut()
        .map(|part| match part["type"].as_str() {
            Some("input_text" | "output_text" | "text") => match part.get_mut("text") {
                Some(Value::String(text)) if !text.is_empty() => {
                    Ok(Content::Text(std::mem::take(text)))
                }
                _ => Err(ProxyError::validation("Expected nonempty text").at("text")),
            },
            Some("refusal") => Ok(Content::Text(required(part, "refusal")?.into())),
            Some("input_image") => {
                let (media_type, data) = required(part, "image_url")?
                    .strip_prefix("data:")
                    .and_then(|s| s.split_once(";base64,"))
                    .filter(|(mime, data)| {
                        matches!(
                            *mime,
                            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                        ) && !data.is_empty()
                    })
                    .ok_or_else(|| unsupported("Use a base64 image data URL"))?;
                Ok(Content::Image {
                    media_type: media_type.into(),
                    data: data.into(),
                })
            }
            _ => Err(unsupported(
                "Unsupported Responses content part. Use text or inline images",
            )),
        })
        .collect()
}

fn history(input: &mut Value) -> Result<Vec<Message>, ProxyError> {
    if input.is_string() {
        return Ok(vec![Message {
            role: Role::User,
            content: parts(input)?,
        }]);
    }
    let mut messages: Vec<Message> = vec![];
    for item in input
        .as_array_mut()
        .ok_or_else(|| ProxyError::validation("Expected input array"))?
    {
        if !item["namespace"].is_null() && item["type"] != "function_call" {
            return Err(unsupported("Only function calls can carry a namespace"));
        }
        if item["status"] == "incomplete" || item["status"] == "in_progress" {
            return Err(unsupported("Supply completed history items"));
        }
        let message = match item
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("message")
        {
            "message" => {
                let role = match required(item, "role")? {
                    "system" | "developer" => Role::System,
                    "user" => Role::User,
                    "assistant" => Role::Assistant,
                    _ => return Err(unsupported("Unsupported Responses message role")),
                };
                Message {
                    role,
                    content: parts(
                        item.get_mut("content")
                            .ok_or_else(|| ProxyError::validation("Missing message content"))?,
                    )?,
                }
            }
            "function_call" => {
                let args = required(item, "arguments")?;
                json_argument_bytes(args)
                    .map_err(|_| ProxyError::validation("Function arguments too large"))?;
                let arguments = serde_json::from_str::<Value>(args)
                    .ok().filter(Value::is_object)
                    .ok_or_else(|| unsupported("Expected JSON object arguments. Use native Responses for raw custom tools"))?;
                let id = required(item, "call_id")?.into();
                let name = required(item, "name")?.into();
                let call = if item["namespace"].is_null() {
                    Content::ToolCall {
                        id,
                        name,
                        arguments,
                    }
                } else {
                    Content::Item(Box::new(TranscriptItem::Call {
                        item_id: None,
                        call_id: id,
                        name,
                        input: ToolInput::Function(args.into()),
                        namespace: Some(required(item, "namespace")?.into()),
                    }))
                };
                if let Some(last) = messages.last_mut()
                    && last.role == Role::Assistant
                {
                    last.content.push(call);
                    continue;
                }
                Message {
                    role: Role::Assistant,
                    content: vec![call],
                }
            }
            "function_call_output" => Message {
                role: Role::User,
                content: vec![Content::ToolResult {
                    id: required(item, "call_id")?.into(),
                    content: parts(
                        item.get_mut("output")
                            .ok_or_else(|| ProxyError::validation("Missing function output"))?,
                    )?,
                    is_error: false,
                }],
            },
            // Reasoning is private replay metadata. Never transmit it to another provider.
            "reasoning" => continue,
            "compaction" => {
                return Err(unsupported(
                    "Compaction requires native Responses. Send full history",
                ));
            }
            _ => {
                return Err(unsupported(
                    "Custom tools, hosted tools and extension items require native Responses",
                ));
            }
        };
        messages.push(message);
    }
    if messages.is_empty() {
        return Err(unsupported("Supply full message history"));
    }
    Ok(messages)
}

fn function(tool: &Value, namespace: Option<&str>, group: &str) -> Result<Tool, ProxyError> {
    if tool["type"] != "function"
        || !tool["namespace"].is_null()
        || tool["strict"] == true
        || tool["defer_loading"] == true
    {
        return Err(unsupported(
            "Use JSON function tools. Custom, strict, deferred and hosted tools require native Responses",
        ));
    }
    let parameters = match &tool["parameters"] {
        Value::Null => json!({"type":"object","properties":{}}),
        schema if schema.is_object() => schema.clone(),
        _ => return Err(ProxyError::validation("Expected function parameter schema")),
    };
    let description = tool["description"].as_str().unwrap_or_default();
    Ok(Tool::Function {
        namespace: namespace.map(str::to_owned),
        name: required(tool, "name")?.into(),
        description: if group.is_empty() {
            description.into()
        } else {
            format!("{group}\n\n{description}")
        },
        parameters,
    })
}

pub(super) fn translate(mut request: GenerationRequest) -> Result<GenerationRequest, ProxyError> {
    let mut body = Value::Object(
        request
            .transcript
            .take()
            .ok_or_else(|| ProxyError::validation("Missing Responses input"))?
            .body,
    );
    if !body["previous_response_id"].is_null() {
        return Err(unsupported(
            "Previous response IDs require native Responses. Resend the full history",
        ));
    }
    if body["generate"] == false {
        return Err(unsupported(
            "Socket warmup requires native Responses. Send a full response.create",
        ));
    }
    // Only explicitly recognized transport fields and optional metadata can be omitted.
    for (key, value) in body
        .as_object()
        .ok_or_else(|| ProxyError::validation("Expected envelope"))?
    {
        if !value.is_null()
            && !matches!(
                key.as_str(),
                "type"
                    | "generate"
                    | "model"
                    | "stream"
                    | "input"
                    | "instructions"
                    | "tools"
                    | "tool_choice"
                    | "parallel_tool_calls"
                    | "max_output_tokens"
                    | "text"
                    | "reasoning"
                    | "truncation"
                    | "store"
                    | "background"
                    | "include"
                    | "metadata"
                    | "client_metadata"
                    | "service_tier"
                    | "user"
                    | "prompt_cache_key"
                    | "prompt_cache_retention"
                    | "safety_identifier"
                    | "stream_options"
            )
        {
            return Err(unsupported("Unmapped Responses field. Send full history with plain function tools and no extensions or sampling controls")
                .with_code("unmapped_field"));
        }
    }
    if !body["text"].is_null() && !body["text"].is_object()
        || !body["reasoning"].is_null() && !body["reasoning"].is_object()
    {
        return Err(ProxyError::validation(
            "Expected text and reasoning options to be objects",
        ));
    }
    if !body["truncation"].is_null() && body["truncation"] != "disabled" {
        return Err(unsupported(
            "Automatic truncation requires native Responses",
        ));
    }
    request.system = match &body["instructions"] {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        _ => return Err(unsupported("Use text instructions")),
    };
    request.messages = history(
        body.get_mut("input")
            .ok_or_else(|| ProxyError::validation("Missing input"))?,
    )?;
    if !body["tools"].is_null() {
        let mut expanded = 0usize;
        for tool in body["tools"]
            .as_array()
            .ok_or_else(|| ProxyError::validation("Expected tools array"))?
        {
            if tool["type"] != "namespace" {
                request.tools.push(function(tool, None, "")?);
                continue;
            }
            if tool["defer_loading"] == true
                || tool["strict"] == true
                || !tool["namespace"].is_null()
            {
                return Err(unsupported(
                    "Deferred, strict or nested namespaces require native Responses",
                ));
            }
            let namespace = required(tool, "name")?;
            let group = tool["description"].as_str().unwrap_or_default();
            let members = tool["tools"]
                .as_array()
                .filter(|items| !items.is_empty())
                .ok_or_else(|| unsupported("Expected a namespace of JSON functions"))?;
            expanded = expanded
                .saturating_add((namespace.len() + group.len()).saturating_mul(members.len()));
            if expanded > MAX_GENERATED_BYTES {
                return Err(unsupported("Expanded tool namespaces exceed 16 MiB"));
            }
            for member in members {
                request
                    .tools
                    .push(function(member, Some(namespace), group)?);
            }
        }
    }
    request.tool_choice =
        match &body["tool_choice"] {
            Value::Null => ToolChoice::Auto,
            v if v == "auto" => ToolChoice::Auto,
            v if v == "none" => ToolChoice::None,
            v if v == "required" => ToolChoice::Required,
            v if v["type"] == "function" && v["namespace"].is_null() => {
                let name = required(v, "name")?;
                if !request.tools.iter().any(
                    |t| matches!(t, Tool::Function { name: n, namespace: None, .. } if n == name),
                ) {
                    return Err(ProxyError::validation("Unknown function choice"));
                }
                ToolChoice::Named(name.into())
            }
            _ => return Err(unsupported("Unsupported Responses tool_choice")),
        };
    request.parallel_tools = match body["parallel_tool_calls"] {
        Value::Null => true,
        Value::Bool(b) => b,
        _ => {
            return Err(ProxyError::validation(
                "Expected boolean parallel_tool_calls",
            ));
        }
    };
    if !body["max_output_tokens"].is_null() {
        request.max_output_tokens = Some(
            body["max_output_tokens"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| ProxyError::validation("Invalid max_output_tokens"))?,
        );
    }
    if !body["reasoning"]["effort"].is_null() {
        request.effort = Some(required(&body["reasoning"], "effort")?.parse()?);
    }
    let format = &body["text"]["format"];
    if !format.is_null() && format["type"] != "text" {
        request.output_format = Some(format.clone());
    }
    Ok(request)
}
