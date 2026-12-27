//! Decode just the envelope used by the local listener. Tool and item schemas
//! belong to the upstream Responses implementation.
use crate::domain::{
    GenerationRequest, NativeRequest, RequestPurpose, ToolChoice, error::ProxyError,
};
use serde_json::Value;

pub(super) fn decode(value: Value) -> Result<GenerationRequest, ProxyError> {
    let Value::Object(body) = value else {
        return Err(ProxyError::validation("Expected a JSON object"));
    };
    if body.get("store").is_some_and(|v| v != false) {
        return Err(ProxyError::validation("Stored Responses are not supported").at("store"));
    }
    // The socket adapter extracts these fields before calling this decoder.
    for key in [
        "type",
        "generate",
        "previous_response_id",
        "conversation",
        "background",
    ] {
        if body
            .get(key)
            .is_some_and(|v| !v.is_null() && !(key == "background" && v == false))
        {
            return Err(
                ProxyError::validation("Unsupported Responses transport or session field").at(key),
            );
        }
    }
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
        .ok_or_else(|| ProxyError::validation("Invalid model ID").at("model"))?
        .to_owned();
    let stream = match body.get("stream") {
        None => false,
        Some(Value::Bool(stream)) => *stream,
        _ => return Err(ProxyError::validation("Expected a boolean").at("stream")),
    };
    match body.get("input") {
        Some(Value::String(_)) => {}
        Some(Value::Array(items)) if items.len() <= 4096 => {}
        Some(Value::Array(_)) => {
            return Err(ProxyError::validation("Too many input items").at("input"));
        }
        _ => return Err(ProxyError::validation("Expected input text or an array").at("input")),
    }
    Ok(GenerationRequest {
        purpose: RequestPurpose::Conversation,
        transcript: Some(NativeRequest { body }),
        model,
        system: String::new(),
        messages: Vec::new(),
        tools: Vec::new(),
        tool_choice: ToolChoice::Auto,
        parallel_tools: false,
        stream,
        effort: None,
        thinking: false,
        max_output_tokens: None,
        sampling: Default::default(),
        output_format: None,
        compact: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_extensions_without_interpreting_tool_arguments() {
        let body = json!({
            "model":"alias", "future_option":{"a":1},
            "input":[{"type":"new_item","content":[{"type":"future_part"}]},
                     {"type":"function_call","arguments":"opaque"}],
            "tools":[{"type":"future_tool","format":{"syntax":"v2"}}],
            "include":["future_field"]
        });
        assert_eq!(
            decode(body.clone()).unwrap().transcript.unwrap().body,
            *body.as_object().unwrap()
        );
    }

    #[test]
    fn rejects_unsafe_storage_or_transport_overrides() {
        for (field, value) in [
            ("model", json!("")),
            ("store", json!(true)),
            ("input", json!({})),
            ("stream", json!(1)),
            ("generate", json!(false)),
            ("type", json!("response.create")),
            ("previous_response_id", json!("prior")),
            ("conversation", json!("other")),
            ("background", json!(true)),
        ] {
            let mut body = json!({"model":"alias","input":[]});
            body[field] = value;
            assert!(decode(body).is_err(), "{field}");
        }
    }
}
