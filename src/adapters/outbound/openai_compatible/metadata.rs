//! Compare normalized requests with Chat JSON without recording client data.
use crate::domain::{Content, GenerationRequest, Role, Tool, TranscriptItem};
use serde_json::Value;

#[derive(Default, Debug, PartialEq)]
struct Counts {
    systems: usize,
    tools: usize,
    mcp: usize,
    calls: usize,
    results: usize,
    images: usize,
}

#[derive(Default)]
struct Input {
    counts: Counts,
    tool_images: usize,
    thinking: usize,
}

impl Input {
    fn collect(request: &GenerationRequest) -> Self {
        let mut input = Self::default();
        let counts = &mut input.counts;
        counts.systems = usize::from(!request.system.is_empty());
        counts.tools = request.tools.len();
        for tool in &request.tools {
            if matches!(tool, Tool::Function { name, namespace: None, .. } if name.starts_with("mcp__"))
            {
                counts.mcp += 1;
            }
        }
        for message in &request.messages {
            counts.systems += usize::from(message.role == Role::System);
            for part in &message.content {
                match part {
                    Content::Image { .. } => counts.images += 1,
                    Content::Thinking { .. } => input.thinking += 1,
                    Content::ToolCall { .. } => counts.calls += 1,
                    Content::Item(item) if matches!(**item, TranscriptItem::Call { .. }) => {
                        counts.calls += 1;
                    }
                    Content::ToolResult { content, .. } => {
                        counts.results += 1;
                        input.tool_images += content
                            .iter()
                            .filter(|p| matches!(p, Content::Image { .. }))
                            .count();
                    }
                    _ => {}
                }
            }
        }
        counts.images += input.tool_images;
        input
    }
}

impl Counts {
    fn chat(body: &Value) -> Self {
        let mut counts = Self::default();
        for tool in body["tools"].as_array().into_iter().flatten() {
            counts.tools += 1;
            if tool["function"]["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("mcp__"))
            {
                counts.mcp += 1;
            }
        }
        for message in body["messages"].as_array().into_iter().flatten() {
            counts.systems += usize::from(message["role"] == "system");
            counts.results += usize::from(message["role"] == "tool");
            counts.calls += message["tool_calls"].as_array().map_or(0, Vec::len);
            counts.images += message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == "image_url")
                .count();
        }
        counts
    }
}

pub(super) fn record(
    request_id: &str,
    request: &GenerationRequest,
    translation: Option<&super::request::Translation>,
    merge_system: bool,
    estimated_input_tokens: Option<u64>,
) {
    let input = Input::collect(request);
    let mut expected = input.counts;
    let systems_in = expected.systems;
    if merge_system {
        expected.systems = expected.systems.min(1);
    }
    let output = translation.map(|t| Counts::chat(&t.body));
    let status = match &output {
        None => "rejected",
        Some(actual) if actual == &expected => "matched",
        Some(_) => "mismatch",
    };
    let out = output.as_ref();
    tracing::info!(
        event = "chat_translation",
        request_id,
        status,
        estimated_input_tokens,
        systems_in,
        systems_out = out.map(|c| c.systems),
        tools_in = expected.tools,
        tools_out = out.map(|c| c.tools),
        mcp_in = expected.mcp,
        mcp_out = out.map(|c| c.mcp),
        calls_in = expected.calls,
        calls_out = out.map(|c| c.calls),
        results_in = expected.results,
        results_out = out.map(|c| c.results),
        images_in = expected.images,
        images_out = out.map(|c| c.images),
        tool_images_in = input.tool_images,
        tool_images_resized = translation.map(|t| t.resized),
        thinking_blocks_omitted = input.thinking,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::outbound::openai_compatible::{Options, request::translate};
    use crate::domain::Message;
    use serde_json::json;

    #[test]
    fn logs_counts_for_merge_missing_tool_screenshot_and_orphan_result() {
        let mut request = GenerationRequest {
            transcript: None,
            purpose: Default::default(),
            model: "private-model".into(),
            system: "private-instructions".into(),
            messages: vec![
                Message {
                    role: Role::System,
                    content: vec![Content::Text("private-text".into())],
                },
                Message {
                    role: Role::Assistant,
                    content: vec![Content::ToolCall {
                        id: "private-id".into(),
                        name: "mcp__private-tool".into(),
                        arguments: json!({"private-argument": true}),
                    }],
                },
                Message {
                    role: Role::User,
                    content: vec![Content::ToolResult {
                        id: "private-id".into(),
                        is_error: false,
                        content: vec![Content::Text("private-output".into())],
                    }],
                },
            ],
            tools: vec![Tool::Function {
                name: "mcp__private-tool".into(),
                namespace: None,
                description: "private-description".into(),
                parameters: json!({"type":"object"}),
            }],
            tool_choice: Default::default(),
            parallel_tools: true,
            effort: None,
            thinking: false,
            max_output_tokens: None,
            sampling: Default::default(),
            output_format: None,
            stream: true,
            compact: false,
        };
        let options = Options {
            single_system_message: true,
            ..Default::default()
        };
        let file = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(file.as_file().try_clone().unwrap())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let mut translated = translate(&request, "mock", &options).unwrap();
            record("ok", &request, Some(&translated), true, Some(123));
            translated.body["tools"] = json!([]);
            record("missing", &request, Some(&translated), true, Some(123));
            let Content::ToolResult { content, .. } = &mut request.messages[2].content[0] else {
                panic!()
            };
            content.push(Content::Image {
                media_type: "image/png".into(),
                data: "private-image".into(),
            });
            let translated = translate(&request, "mock", &options).unwrap();
            record("image", &request, Some(&translated), true, Some(4219));
            request.messages.remove(1);
            assert!(translate(&request, "mock", &options).is_err());
            record("orphan", &request, None, true, Some(4219));
        });
        let log = std::fs::read_to_string(file.path()).unwrap();
        assert!(!log.contains("private-"));
        let fields: Vec<_> = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].take())
            .collect();
        assert_eq!(fields[0]["status"], "matched");
        assert_eq!(fields[0]["systems_in"], 2);
        assert_eq!(fields[0]["systems_out"], 1);
        assert_eq!(fields[0]["calls_out"], 1);
        assert_eq!(fields[0]["results_out"], 1);
        assert_eq!(fields[1]["status"], "mismatch");
        assert_eq!(fields[1]["mcp_in"], 1);
        assert_eq!(fields[1]["mcp_out"], 0);
        assert_eq!(fields[2]["status"], "matched");
        assert_eq!(fields[2]["tool_images_in"], 1);
        assert_eq!(fields[2]["images_out"], 1);
        assert_eq!(fields[2]["tool_images_resized"], 0);
        assert_eq!(fields[3]["status"], "rejected");
        assert!(fields[3].get("images_out").is_none());
    }
}
