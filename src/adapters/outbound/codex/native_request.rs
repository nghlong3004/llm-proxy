//! Translate the ordered neutral transcript without applying legacy Anthropic normalizations.
use super::reasoning::ReasoningSigner;
use crate::{
    domain::{error::ProxyError, *},
    ports::request_routing::{RequestRoute, RouteOptions},
};
use serde_json::{Value, json};

pub(super) fn validate(
    request: &GenerationRequest,
    route: &RequestRoute,
) -> Result<(), ProxyError> {
    if request.transcript.is_none() {
        return Ok(());
    }
    if !matches!(&route.options, RouteOptions::Codex(options) if !options.responses_lite) {
        return Err(
            ProxyError::invalid("Responses requires a non-Lite Codex model")
                .with_code("unsupported_model_capability"),
        );
    }
    if request.max_output_tokens.is_some() {
        return Err(
            ProxyError::invalid("The Codex backend does not support max_output_tokens")
                .with_code("unsupported_parameter"),
        );
    }
    Ok(())
}

pub(super) fn translate(
    request: &GenerationRequest,
    route: &RequestRoute,
    account: &str,
    generation: &str,
    signer: &ReasoningSigner,
    session: Option<&str>,
) -> Result<Value, ProxyError> {
    validate(request, route)?;
    let options = request
        .transcript
        .as_ref()
        .ok_or_else(|| ProxyError::protocol("Missing transcript options"))?;
    let mut input = Vec::new();
    for message in &request.messages {
        let role = match message.role {
            Role::System => "system",
            Role::Developer => "developer",
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        for block in &message.content {
            match block {
                Content::Text(text) => input.push(json!({"type":"message","role":role,"content":[{"type":"input_text","text":text}]})),
                Content::Item(item) => match item.as_ref() {
                    TranscriptItem::Message { id, parts } => {
                        let mut item = json!({"type":"message","role":role,"content":parts.iter().map(|part| match part {
                            MessagePart::Text(text) if role == "assistant" => json!({"type":"output_text","text":text,"annotations":[]}),
                            MessagePart::Text(text) => json!({"type":"input_text","text":text}),
                            MessagePart::Refusal(refusal) => json!({"type":"refusal","refusal":refusal}),
                        }).collect::<Vec<_>>()});
                        if let Some(id) = id { item["id"] = json!(id); }
                        input.push(item);
                    }
                    TranscriptItem::Call { item_id, call_id, name, input: arguments } => {
                        let mut item = match arguments {
                            ToolInput::Function(args) => json!({"type":"function_call","call_id":call_id,"name":name,"arguments":args}),
                            ToolInput::Custom(text) => json!({"type":"custom_tool_call","call_id":call_id,"name":name,"input":text}),
                        };
                        if let Some(id) = item_id { item["id"] = json!(id); }
                        input.push(item);
                    }
                    TranscriptItem::Result { item_id, call_id, custom, output } => {
                        let kind = if *custom { "custom_tool_call_output" } else { "function_call_output" };
                        let mut item = json!({"type":kind,"call_id":call_id,"output":output});
                        if let Some(id) = item_id { item["id"] = json!(id); }
                        input.push(item);
                    }
                    TranscriptItem::Reasoning { id, summary, signature } => {
                        let mut item = json!({"type":"reasoning","summary":summary.iter().map(|text| json!({"type":"summary_text","text":text})).collect::<Vec<_>>()});
                        if let Some(id) = id { item["id"] = json!(id); }
                        if let Some(signature) = signature {
                            let replay = signer.verify(signature, account, generation, &route.model)
                                .filter(|replay| Some(&replay.id) == id.as_ref())
                                .ok_or_else(|| ProxyError::invalid("Reasoning state does not belong to the selected model and login; resend without encrypted reasoning")
                                    .with_code("incompatible_reasoning_state"))?;
                            item["encrypted_content"] = json!(replay.encrypted_content);
                        } else if summary.is_empty() {
                            continue;
                        }
                        input.push(item);
                    }
                },
                _ => return Err(ProxyError::invalid("Unsupported ordered transcript content")),
            }
        }
    }
    let mut tools = Vec::with_capacity(request.tools.len());
    let mut named_type = None;
    for tool in &request.tools {
        let (kind, name, value) = match tool {
            Tool::FunctionSpec {
                name,
                description,
                parameters,
                strict,
            } => {
                let mut value = json!({"type":"function","name":name});
                if let Some(description) = description {
                    value["description"] = json!(description);
                }
                if let Some(parameters) = parameters {
                    value["parameters"] = parameters.clone();
                }
                if let Some(strict) = strict {
                    value["strict"] = json!(strict);
                }
                ("function", name, value)
            }
            Tool::Custom {
                name,
                description,
                grammar,
            } => {
                let mut value = json!({"type":"custom","name":name});
                if let Some(description) = description {
                    value["description"] = json!(description);
                }
                if let Some(grammar) = grammar {
                    value["format"] = json!({"type":"grammar","syntax":grammar.syntax,"definition":grammar.definition});
                }
                ("custom", name, value)
            }
            _ => {
                return Err(ProxyError::invalid(
                    "Unsupported tool in ordered transcript",
                ));
            }
        };
        if matches!(&request.tool_choice, ToolChoice::Named(selected) if selected == name) {
            named_type = Some(kind);
        }
        tools.push(value);
    }
    let choice = match &request.tool_choice {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::None => json!("none"),
        ToolChoice::Required => json!("required"),
        ToolChoice::Named(name) => {
            json!({"type": named_type.ok_or_else(|| ProxyError::invalid("Missing named tool"))?, "name":name})
        }
    };
    let mut body = json!({
        "model":route.model,"input":input,"instructions":request.system,"tools":tools,
        "tool_choice":choice,"stream":true,"store":false,"parallel_tool_calls":request.parallel_tools,
    });
    if let Some(cache_key) = options.cache_key.as_deref().or(session) {
        body["prompt_cache_key"] = json!(cache_key);
    }
    if request.effort.is_some() || options.reasoning_summary.is_some() {
        let mut reasoning = json!({});
        if let Some(effort) = request.effort {
            reasoning["effort"] = json!(effort.as_str());
        }
        if let Some(summary) = &options.reasoning_summary {
            reasoning["summary"] = json!(summary);
        }
        body["reasoning"] = reasoning;
    }
    if options.encrypted_reasoning {
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
    if let Some(verbosity) = &options.verbosity {
        body["text"]["verbosity"] = json!(verbosity);
    }
    if let Some(format) = &request.output_format {
        body["text"]["format"] = format.clone();
    }
    if let RouteOptions::Codex(options) = &route.options
        && let Some(tier) = &options.service_tier
    {
        body["service_tier"] = json!(tier.as_str());
    }
    Ok(body)
}
