use super::{Options, image::History};
use crate::domain::{error::ProxyError, *};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

// Decode only names declared on this request. A plain tool may itself contain "__".
pub(super) type Namespaces = BTreeMap<String, (String, String)>;

fn qualified(namespace: &str, name: &str) -> Result<String, ProxyError> {
    let key = format!("{namespace}__{name}");
    if key.len() > 64
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(ProxyError::validation(
            "Qualified function names require at most 64 letters, digits, underscores or hyphens",
        ));
    }
    Ok(key)
}

fn image_part(media_type: &str, data: &str) -> Value {
    json!({
        "type": "image_url",
        "image_url": {"url": format!("data:{media_type};base64,{data}")}
    })
}

// Chat accepts only text in tool messages. Keep a numbered reference at
// each image's original position and attach the corresponding labeled image
// to the next user turn, after the entire parallel call group has results.
struct ToolImages<'a> {
    history: History<'a>,
    parts: Vec<Value>,
}

impl ToolImages<'_> {
    fn result_text(&mut self, content: &[Content], is_error: bool) -> Result<String, ProxyError> {
        let mut text = String::new();
        if is_error {
            text.push_str("Tool execution failed:");
        }
        for (index, part) in content.iter().enumerate() {
            if index > 0 || is_error {
                text.push('\n');
            }
            match part {
                Content::Text(value) => text.push_str(value),
                Content::Image { media_type, data } => {
                    let data = self.history.next(media_type, data)?;
                    let label = format!("[Tool image {}]", self.history.number);
                    text.push_str(&label);
                    self.parts.push(json!({"type":"text","text":label}));
                    self.parts.push(image_part(media_type, &data));
                }
                _ => return Err(ProxyError::validation("Unsupported Chat tool result block")),
            }
        }
        Ok(text)
    }
}

pub(super) struct Translation {
    pub body: Value,
    pub namespaces: Namespaces,
    pub resized: usize,
}

pub(super) fn translate(
    r: &GenerationRequest,
    model: &str,
    options: &Options,
) -> Result<Translation, ProxyError> {
    let mut namespaces = Namespaces::new();
    let mut tools = Vec::with_capacity(r.tools.len());
    for tool in &r.tools {
        let Tool::Function {
            namespace,
            name,
            description,
            parameters,
        } = tool
        else {
            return Err(ProxyError::validation(
                "Hosted web search is unavailable on Chat routes",
            ));
        };
        let key = if let Some(ns) = namespace {
            let key = qualified(ns, name)?;
            if namespaces
                .insert(key.clone(), (ns.clone(), name.clone()))
                .is_some()
            {
                return Err(ProxyError::validation("Ambiguous namespaced function name"));
            }
            key
        } else {
            name.clone()
        };
        tools.push(json!({
            "type": "function",
            "function": {"name": key, "description": description, "parameters": parameters}
        }));
    }
    if !namespaces.is_empty() && r.tools.iter().any(|t| {
        matches!(t, Tool::Function { name, namespace: None, .. } if namespaces.contains_key(name))
    }) {
        return Err(ProxyError::validation("A plain function conflicts with a qualified function name"));
    }
    let mut messages = Vec::with_capacity(r.messages.len());
    // Some chat templates accept only one leading system message. Keep the
    // order of instructions relative to each other, never promote user text.
    let mut instructions = Vec::new();
    if !r.system.is_empty() {
        instructions.push(r.system.as_str());
    }
    if options.single_system_message {
        for message in r.messages.iter().filter(|m| m.role == Role::System) {
            for block in &message.content {
                let Content::Text(text) = block else {
                    return Err(ProxyError::validation("System instructions require text"));
                };
                instructions.push(text.as_str());
            }
        }
    }
    if !instructions.is_empty() {
        messages.push(json!({"role":"system","content":instructions.join("\n\n")}));
    }
    let mut pending = BTreeSet::new();
    let mut images = ToolImages {
        history: History::new(r, &options.image_history),
        parts: Vec::new(),
    };
    for message in &r.messages {
        let role = match message.role {
            Role::System if options.single_system_message => continue,
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        // Chat groups text and calls separately. Only calls opened in this
        // assistant turn may coexist with more text or parallel calls.
        let assistant_turn = role == "assistant" && pending.is_empty();
        let mut assistant_text = None;
        let mut parts = Vec::new();
        let mut calls = Vec::new();
        for block in &message.content {
            match block {
                Content::Thinking { .. } => continue,
                Content::ToolResult {
                    id,
                    content,
                    is_error,
                } if role == "user" && parts.is_empty() => {
                    if !pending.remove(id.as_str()) {
                        return Err(ProxyError::validation(
                            "Tool result requires a matching call in full history",
                        ));
                    }
                    let text = images.result_text(content, *is_error)?;
                    let mut result = json!({"role":"tool","tool_call_id":id});
                    result["content"] = Value::String(text);
                    messages.push(result);
                    if pending.is_empty() {
                        parts = std::mem::take(&mut images.parts);
                    }
                }
                Content::ToolCall {
                    id,
                    name,
                    arguments,
                } if assistant_turn
                    && !namespaces.contains_key(name)
                    && arguments.is_object()
                    && pending.insert(id.as_str()) =>
                {
                    calls.push(json!({
                        "id": id, "type": "function",
                        "function": {"name": name, "arguments": arguments.to_string()}
                    }));
                }
                Content::Item(item) if assistant_turn => {
                    let TranscriptItem::Call {
                        call_id,
                        name,
                        namespace: Some(ns),
                        input: ToolInput::Function(args),
                        ..
                    } = item.as_ref()
                    else {
                        return Err(ProxyError::validation(
                            "Expected a namespaced JSON function call",
                        ));
                    };
                    let key = qualified(ns, name)?;
                    if !namespaces
                        .get(&key)
                        .is_some_and(|(n, f)| n == ns && f == name)
                        || !pending.insert(call_id.as_str())
                    {
                        return Err(ProxyError::validation(
                            "Resend matching namespace declarations and unique function call IDs",
                        ));
                    }
                    calls.push(json!({
                        "id": call_id, "type": "function",
                        "function": {"name": key, "arguments": args}
                    }));
                }
                Content::Text(text) if assistant_turn => {
                    assistant_text
                        .get_or_insert_with(String::new)
                        .push_str(text);
                }
                Content::Text(text) if pending.is_empty() => {
                    parts.push(json!({"type":"text","text":text}))
                }
                Content::Image { media_type, data } if role == "user" && pending.is_empty() => {
                    parts.push(image_part(media_type, data));
                }
                _ => {
                    return Err(ProxyError::validation(
                        "Unsupported Chat history or misplaced block. Supply function calls followed by matching results",
                    ));
                }
            }
        }
        if assistant_text.is_some() || !parts.is_empty() || !calls.is_empty() {
            let content = match (assistant_text, parts.len()) {
                (Some(text), _) => Value::String(text),
                (None, 0) => Value::Null,
                (None, 1) if parts[0]["type"] == "text" => parts[0]["text"].take(),
                _ => Value::Array(parts),
            };
            let mut item = json!({"role":role});
            item["content"] = content;
            if !calls.is_empty() {
                item["tool_calls"] = Value::Array(calls);
            }
            messages.push(item);
        }
    }
    if !pending.is_empty() || messages.is_empty() {
        return Err(ProxyError::validation(
            "Chat requires full history with all function results",
        ));
    }
    // json! serializes embedded Values by reference. Move the completed history
    // into the envelope to avoid cloning all text, arguments and tool results.
    let mut body = json!({"model":model,"stream":r.stream});
    body["messages"] = Value::Array(messages);
    if r.sampling.top_k.is_some() {
        return Err(ProxyError::validation("Chat Completions does not support top_k").at("top_k"));
    }
    if let Some(temperature) = r.sampling.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(top_p) = r.sampling.top_p {
        body["top_p"] = json!(top_p);
    }
    let stops = &r.sampling.stop_sequences;
    if stops.len() > 4 || stops.iter().any(String::is_empty) {
        return Err(
            ProxyError::validation("Chat accepts up to four nonempty stop sequences")
                .at("stop_sequences"),
        );
    }
    if !stops.is_empty() {
        body["stop"] = json!(stops);
    }
    if let Some(max) = r.max_output_tokens {
        body[if options.max_completion_tokens {
            "max_completion_tokens"
        } else {
            "max_tokens"
        }] = json!(max);
    }
    if let Some(effort) = r.effort
        && options.reasoning_effort
    {
        let level = effort.as_str();
        let mapped = options.effort_map.get(model).and_then(|map| map.get(level));
        body["reasoning_effort"] = json!(mapped.map_or(level, String::as_str));
    }
    if let Some(format) = &r.output_format {
        if !options.structured_output {
            return Err(ProxyError::validation(
                "Enable structured_output for this provider or remove the output format",
            ));
        }
        body["response_format"] = match format["type"].as_str() {
            Some("json_object") => json!({"type":"json_object"}),
            Some("json_schema") if format["schema"].is_object() => {
                let mut schema = json!({"name":format["name"].as_str().unwrap_or("response"),"schema":format["schema"]});
                if let Some(strict) = format["strict"].as_bool() {
                    schema["strict"] = json!(strict);
                }
                json!({"type":"json_schema","json_schema":schema})
            }
            _ => {
                return Err(ProxyError::validation(
                    "Expected json_schema or json_object output format",
                ));
            }
        };
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
        body["tool_choice"] = match &r.tool_choice {
            ToolChoice::Auto => json!("auto"),
            ToolChoice::Required => json!("required"),
            ToolChoice::None => json!("none"),
            ToolChoice::Named(name) => json!({"type":"function","function":{"name":name}}),
        };
        if options.parallel_tool_calls {
            body["parallel_tool_calls"] = json!(r.parallel_tools);
        } else if !r.parallel_tools {
            return Err(ProxyError::validation(
                "Cannot enforce serial tools without parallel_tool_calls support",
            ));
        }
    } else if matches!(r.tool_choice, ToolChoice::Required | ToolChoice::Named(_)) {
        return Err(ProxyError::validation(
            "Tool choice requires function definitions",
        ));
    }
    Ok(Translation {
        body,
        namespaces,
        resized: images.history.resized,
    })
}
