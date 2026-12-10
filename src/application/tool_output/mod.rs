//! Bounded, provider-neutral preparation of supplied tool results.
use crate::tool_output::{COMPACTION_MARKER, dispatch};
use crate::{
    config::ToolResultCompactionConfig,
    domain::{Content, GenerationRequest, RequestPurpose, Role},
};
use std::collections::{HashMap, HashSet};

const MAX_BLOCKS: usize = 4096;
const MAX_ID_BYTES: usize = 256;
const MAX_COMMAND_BYTES: usize = 1024;
const MAX_WORDS: usize = 64;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_RESULT_LINES: usize = 2048;
const SCAN_BUDGET: usize = 512 * 1024;
const MIN_RESULT_BYTES: usize = 128;

struct Call<'a> {
    message: usize,
    name: &'a str,
    arguments: &'a serde_json::Value,
}

pub(super) fn prepare(
    mut request: GenerationRequest,
    config: ToolResultCompactionConfig,
) -> GenerationRequest {
    if !config.enabled
        || request.transcript.is_some()
        || request.purpose == RequestPurpose::ActionReview
    {
        return request;
    }
    for (message, block, replacement) in replacements(&request, config.previews) {
        if let Content::ToolResult { content, .. } = &mut request.messages[message].content[block]
            && let [Content::Text(text)] = content.as_mut_slice()
        {
            *text = replacement;
        }
    }
    request
}

fn replacements(request: &GenerationRequest, previews: bool) -> Vec<(usize, usize, String)> {
    // Index IDs for the entire bounded transcript before editing any block: a
    // later duplicate can make even a correctly ordered pair ambiguous.
    let mut calls = HashMap::new();
    let mut result_ids = HashSet::new();
    let mut ambiguous = HashSet::new();
    let mut remaining_blocks = MAX_BLOCKS;
    if request.messages.len() > MAX_BLOCKS {
        return Vec::new();
    }
    for (message, item) in request.messages.iter().enumerate() {
        let Some(remaining) = remaining_blocks.checked_sub(item.content.len()) else {
            return Vec::new();
        };
        remaining_blocks = remaining;
        for block in &item.content {
            match block {
                Content::Thinking {
                    signature: Some(_), ..
                } => return Vec::new(),
                Content::ToolCall {
                    id,
                    name,
                    arguments,
                } if eligible_id(id) => {
                    if item.role != Role::Assistant
                        || calls
                            .insert(
                                id.as_str(),
                                Call {
                                    message,
                                    name,
                                    arguments,
                                },
                            )
                            .is_some()
                    {
                        ambiguous.insert(id.as_str());
                    }
                }
                Content::ToolResult { id, .. }
                    if eligible_id(id)
                        && (item.role != Role::User || !result_ids.insert(id.as_str())) =>
                {
                    ambiguous.insert(id.as_str());
                }
                _ => {}
            }
        }
    }

    let mut remaining_bytes = SCAN_BUDGET;
    let mut edits = Vec::new();
    for (message, item) in request.messages.iter().enumerate() {
        for (block, content) in item.content.iter().enumerate() {
            let Content::ToolResult {
                id,
                content,
                is_error,
            } = content
            else {
                continue;
            };
            let [Content::Text(text)] = content.as_slice() else {
                continue;
            };
            if !eligible_id(id) || ambiguous.contains(id.as_str()) {
                continue;
            }
            let Some(call) = calls.get(id.as_str()).filter(|call| call.message < message) else {
                continue;
            };
            if !(MIN_RESULT_BYTES..=MAX_RESULT_BYTES).contains(&text.len()) {
                continue;
            }
            let Some(remaining) = remaining_bytes.checked_sub(text.len()) else {
                return edits;
            };
            remaining_bytes = remaining;
            if text.lines().take(MAX_RESULT_LINES + 1).count() > MAX_RESULT_LINES
                || text.contains('\0')
                || text.starts_with(COMPACTION_MARKER)
                || structured(text)
                || text.lines().any(|line| {
                    let line = line.trim_start();
                    [
                        "[output truncated",
                        "[truncated",
                        "... [truncated",
                        "<persisted-output>",
                    ]
                    .iter()
                    .any(|prefix| line.starts_with(prefix))
                })
            {
                continue;
            }
            if let Some(replacement) =
                compact(call, text, *is_error, previews).filter(|replacement| {
                    !replacement.trim().is_empty()
                        && replacement.len().saturating_add(COMPACTION_MARKER.len()) < text.len()
                        && !structured(replacement)
                })
            {
                edits.push((message, block, format!("{COMPACTION_MARKER}{replacement}")));
            }
        }
    }
    edits
}

fn eligible_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES
}

fn structured(text: &str) -> bool {
    let start = text.trim_start();
    start.starts_with(['{', '"']) || serde_json::from_str::<serde_json::Value>(start).is_ok()
}

fn compact(call: &Call<'_>, text: &str, is_error: bool, previews: bool) -> Option<String> {
    let words = match call.name {
        "Bash" => command_words(call.arguments.get("command")?.as_str()?)?,
        "Read" if previews => {
            let object = call
                .arguments
                .as_object()
                .filter(|object| object.len() == 1)?;
            let path = object.get("file_path")?.as_str()?;
            if path.len() > MAX_COMMAND_BYTES {
                return None;
            }
            return dispatch("Read", &[path], text, is_error, true);
        }
        _ => return None,
    };
    let (executable, args) = words.split_first()?;
    dispatch(executable, args, text, is_error, previews)
}

fn command_words(command: &str) -> Option<Vec<&str>> {
    // This is intentionally not a shell parser. Reject quoting, shell expansion,
    // assignments, comments, grouping, line continuations and compound commands.
    if command.len() > MAX_COMMAND_BYTES
        || !command
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" _-./:=+@,%".contains(&byte))
    {
        return None;
    }
    let words: Vec<_> = command
        .split_ascii_whitespace()
        .take(MAX_WORDS + 1)
        .collect();
    if words.is_empty() || words.len() > MAX_WORDS {
        return None;
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::domain::{Message, ToolChoice};

    fn transcript() -> GenerationRequest {
        let output = format!(
            "running 16 tests\n{}\ntest result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n",
            (0..16)
                .map(|i| format!("test fixture::case_{i} ... ok\n"))
                .collect::<String>(),
        );
        GenerationRequest {
            transcript: None,
            purpose: RequestPurpose::Conversation,
            model: "synthetic".into(),
            system: String::new(),
            messages: vec![
                Message {
                    role: Role::Assistant,
                    content: vec![Content::ToolCall {
                        id: "id".into(),
                        name: "Bash".into(),
                        arguments: serde_json::json!({"command": "cargo test"}),
                    }],
                },
                Message {
                    role: Role::User,
                    content: vec![Content::ToolResult {
                        id: "id".into(),
                        content: vec![Content::Text(output)],
                        is_error: false,
                    }],
                },
            ],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            parallel_tools: false,
            effort: None,
            thinking: false,
            max_output_tokens: None,
            output_format: None,
            stream: false,
            compact: false,
        }
    }

    #[test]
    fn ambiguous_or_replay_sensitive_transcripts_are_unchanged() {
        let request = transcript();
        assert_eq!(replacements(&request, false).len(), 1);

        let mut duplicate = request.clone();
        duplicate.messages.push(request.messages[0].clone());
        assert!(replacements(&duplicate, false).is_empty());

        let mut out_of_order = request.clone();
        out_of_order.messages.reverse();
        assert!(replacements(&out_of_order, false).is_empty());

        let mut wrong_role = request.clone();
        wrong_role.messages[1].role = Role::Assistant;
        assert!(replacements(&wrong_role, false).is_empty());

        let mut replay = request.clone();
        replay.messages[0].content.push(Content::Thinking {
            summary: String::new(),
            signature: Some("synthetic".into()),
        });
        assert!(replacements(&replay, false).is_empty());
    }

    #[test]
    fn tool_result_is_smaller_and_identical_on_one_hundred_repetitions() {
        let request = transcript();
        let Content::ToolResult { content, .. } = &request.messages[1].content[0] else {
            panic!("missing fixture result");
        };
        let [Content::Text(raw)] = content.as_slice() else {
            panic!("missing fixture text");
        };
        let first = replacements(&request, false);
        assert_eq!(first.len(), 1);
        let compacted = &first[0].2;
        assert!(compacted.len() < raw.len());
        assert!(compacted.contains("16 passed"));
        for _ in 1..100 {
            assert_eq!(replacements(&request, false), first);
        }
        eprintln!(
            "synthetic Cargo output: {} -> {} bytes, 100 identical renders",
            raw.len(),
            compacted.len()
        );
    }

    #[test]
    fn appending_another_tool_exchange_preserves_earlier_replacements() {
        let mut request = transcript();
        let first = replacements(&request, false);
        assert_eq!(first.len(), 1);

        let mut next = transcript();
        for block in next
            .messages
            .iter_mut()
            .flat_map(|message| &mut message.content)
        {
            match block {
                Content::ToolCall { id, .. } | Content::ToolResult { id, .. } => {
                    *id = "next-id".into();
                }
                _ => panic!("unexpected fixture block"),
            }
        }
        request.messages.extend(next.messages);
        let extended = replacements(&request, false);
        assert_eq!(extended.len(), 2);
        assert_eq!(&extended[..first.len()], first.as_slice());
    }

    #[test]
    fn compacted_output_is_not_compacted_again() {
        let config = ToolResultCompactionConfig {
            enabled: true,
            previews: false,
        };
        let prepared = prepare(transcript(), config);
        let Content::ToolResult { content, .. } = &prepared.messages[1].content[0] else {
            panic!("missing result");
        };
        assert!(
            matches!(content.as_slice(), [Content::Text(text)] if text.starts_with(COMPACTION_MARKER))
        );
        assert!(replacements(&prepared, false).is_empty());
    }

    #[test]
    fn incomplete_structured_and_excluded_results_do_not_dispatch() {
        let mut request = transcript();
        let Content::ToolResult { content, .. } = &mut request.messages[1].content[0] else {
            panic!("missing result");
        };
        let original = content[0].clone();
        let Content::Text(text) = &mut content[0] else {
            panic!("missing text");
        };
        text.push_str("[output truncated]\n");
        assert!(replacements(&request, false).is_empty());

        let Content::ToolResult { content, .. } = &mut request.messages[1].content[0] else {
            panic!("missing result");
        };
        content[0] = original;
        let Content::ToolCall { arguments, .. } = &mut request.messages[0].content[0] else {
            panic!("missing call");
        };
        *arguments = serde_json::json!({"command": "cargo test --message-format=json"});
        assert!(replacements(&request, false).is_empty());

        let Content::ToolCall { arguments, .. } = &mut request.messages[0].content[0] else {
            panic!("missing call");
        };
        *arguments = serde_json::json!({"command": "ctest"});
        assert!(replacements(&request, false).is_empty());
    }

    #[test]
    fn command_words_only_accepts_simple_unquoted_commands() {
        assert_eq!(
            command_words("cargo test --locked"),
            Some(vec!["cargo", "test", "--locked"])
        );
        for command in [
            "cargo test && cargo check",
            "cargo test | rg failed",
            "cargo test\ncargo check",
            "cargo test $(ls)",
            "cargo test > output.txt",
            "cargo test # text",
            "cargo test 'name'",
            "",
        ] {
            assert_eq!(command_words(command), None, "{command:?}");
        }
    }

    #[test]
    fn structured_data_is_distinct_from_progress_lines() {
        for text in [r#"{"test":"ok"}"#, r#"[1,2,3]"#, "true", "123"] {
            assert!(structured(text));
        }
        assert!(!structured("[1/4] Resolving packages…"));
    }
}
