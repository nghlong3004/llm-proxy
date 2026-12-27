//! Local estimates for normalized Messages, independent of the inference provider.
use crate::{
    domain::{Content, GenerationRequest, Tool},
    ports::token_estimator::TokenEstimator,
};
use serde_json::Value;

pub struct LocalTokenEstimator;

impl TokenEstimator for LocalTokenEstimator {
    fn estimate(&self, request: &GenerationRequest) -> u64 {
        let mut total = 16 + text_tokens(&request.system);
        for message in &request.messages {
            total += 4 + message.content.iter().map(content_tokens).sum::<u64>();
        }
        for tool in &request.tools {
            total += match tool {
                Tool::Function {
                    namespace,
                    name,
                    description,
                    parameters,
                } => {
                    16 + namespace.as_deref().map_or(0, text_tokens)
                        + text_tokens(name)
                        + text_tokens(description)
                        + json_tokens(parameters)
                }
                Tool::WebSearch { .. } => 64,
            };
        }
        total
    }
}

// Byte lengths avoid scanning large strings. Framing and image costs are approximate.
pub(super) fn text_tokens(text: &str) -> u64 {
    text.len().div_ceil(4) as u64
}

fn content_tokens(content: &Content) -> u64 {
    match content {
        Content::Item(_) => 0,
        Content::Text(text) => text_tokens(text),
        Content::Image { .. } => 4096,
        Content::Thinking { summary, signature } => {
            text_tokens(summary) + signature.as_deref().map_or(0, text_tokens)
        }
        Content::ToolCall {
            name, arguments, ..
        } => 8 + text_tokens(name) + json_tokens(arguments),
        Content::ToolResult { content, .. } => 8 + content.iter().map(content_tokens).sum::<u64>(),
        Content::HostedCall { input, .. } => json_tokens(input),
        Content::HostedResult { results, .. } => json_tokens(results),
    }
}

// Walk the parsed schema or arguments without serializing a second copy.
fn json_tokens(value: &Value) -> u64 {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => 1,
        Value::String(text) => 1 + text_tokens(text),
        Value::Array(items) => 1 + items.iter().map(json_tokens).sum::<u64>(),
        Value::Object(fields) => {
            1 + fields
                .iter()
                .map(|(key, value)| 1 + text_tokens(key) + json_tokens(value))
                .sum::<u64>()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_results_count_utf8_bytes_and_apply_a_fixed_image_cost() {
        let result = Content::ToolResult {
            id: "call".into(),
            is_error: false,
            content: vec![
                Content::Text("xin chào".into()),
                Content::Image {
                    media_type: "image/png".into(),
                    data: "a".repeat(8000),
                },
            ],
        };
        assert_eq!(content_tokens(&result), 8 + 3 + 4096);
    }

    #[test]
    fn nested_json_counts_string_values() {
        let small = json!({"items": [{"name": "a"}]});
        let large = json!({"items": [{"name": "a".repeat(401)}]});
        assert_eq!(json_tokens(&large), json_tokens(&small) + 100);
    }
}
