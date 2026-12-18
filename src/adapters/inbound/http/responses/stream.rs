use super::error_details;
use crate::{
    domain::{accumulator::Accumulator, error::ProxyError, *},
    ports::protocol_adapter::{Frames, StreamEncoder},
};
use serde_json::{Value, json};

#[derive(PartialEq, Eq)]
enum Lifecycle {
    Initial,
    Native,
    Normalized,
    Terminal,
}

pub(super) struct Encoder {
    id: String,
    model: String,
    lifecycle: Lifecycle,
    created_at: u64,
    sequence: u64,
    output: Accumulator,
}

impl Encoder {
    pub(super) fn new(model: String) -> Self {
        Self {
            id: format!("resp_{}", uuid::Uuid::new_v4().simple()),
            model,
            lifecycle: Lifecycle::Initial,
            created_at: crate::domain::time::now(),
            sequence: 0,
            output: Accumulator::default(),
        }
    }

    fn frame(&mut self, name: &'static str, mut value: Value) -> (String, Value) {
        value["type"] = json!(name);
        value["sequence_number"] = json!(self.sequence);
        self.sequence += 1;
        (name.into(), value)
    }

    fn item(&self, index: usize) -> Result<&TranscriptItem, ProxyError> {
        match self.output.block(index) {
            Some(Content::Item(item)) => Ok(item),
            _ => Err(ProxyError::protocol("Expected an ordered response item")),
        }
    }

    fn item_id(&self, index: usize, item: &TranscriptItem) -> String {
        item_id(&self.id, index, item)
    }
}

impl StreamEncoder for Encoder {
    fn event(&mut self, event: GenerationEvent) -> Result<Frames, ProxyError> {
        if !event.commits_generation() {
            return Ok(Vec::new());
        }
        if let GenerationEvent::NativeFrame(frame) = event {
            let mut payload = frame.payload;
            let name = payload["type"]
                .as_str()
                .filter(|name| {
                    name.starts_with("response.")
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                })
                .ok_or_else(|| ProxyError::protocol("Invalid native event name"))?
                .to_owned();
            match (&self.lifecycle, name.as_str()) {
                (Lifecycle::Initial, "response.created") => {
                    self.id = payload["response"]["id"]
                        .as_str()
                        .ok_or_else(|| ProxyError::protocol("Missing native response ID"))?
                        .into();
                    self.created_at = payload["response"]["created_at"]
                        .as_u64()
                        .unwrap_or(self.created_at);
                    self.lifecycle = Lifecycle::Native;
                }
                (Lifecycle::Native, "response.completed" | "response.incomplete")
                    if frame.completion.is_some() =>
                {
                    self.lifecycle = Lifecycle::Terminal;
                }
                (Lifecycle::Native, ty)
                    if !matches!(
                        ty,
                        "response.created" | "response.completed" | "response.incomplete"
                    ) && frame.completion.is_none() => {}
                _ => return Err(ProxyError::protocol("Invalid native response lifecycle")),
            }
            // Control events are private and terminal-only outputs may add item frames.
            // Number the public stream, including a possible local response.failed.
            payload["sequence_number"] = json!(self.sequence);
            self.sequence += 1;
            return Ok(vec![(name, payload)]);
        }
        let expected = if matches!(event, GenerationEvent::Start { .. }) {
            Lifecycle::Initial
        } else {
            Lifecycle::Normalized
        };
        if self.lifecycle != expected {
            return Err(ProxyError::protocol("Invalid response stream lifecycle"));
        }
        let mut frames = Vec::new();
        match &event {
            GenerationEvent::Start { id, model, .. } => {
                self.output.accept(event.clone())?;
                self.id.clone_from(id);
                self.model.clone_from(model);
                self.lifecycle = Lifecycle::Normalized;
                let response = envelope(
                    &self.id,
                    &self.model,
                    self.created_at,
                    "in_progress",
                    Vec::new(),
                );
                frames.push(self.frame("response.created", json!({"response":response})));
                frames.push(self.frame("response.in_progress", json!({"response":response})));
            }
            GenerationEvent::BlockStart { index, .. } => {
                let index = *index;
                self.output.accept(event)?;
                let item = self.item(index)?;
                if !matches!(item, TranscriptItem::Extension { .. }) {
                    let value = item_json(&self.item_id(index, item), item, "in_progress");
                    frames.push(self.frame(
                        "response.output_item.added",
                        json!({"output_index":index,"item":value}),
                    ));
                }
            }
            GenerationEvent::ItemDelta {
                index,
                part,
                kind,
                text,
            } => {
                let item = self.item(*index)?;
                let id = self.item_id(*index, item);
                let added = match item {
                    TranscriptItem::Message { parts, .. } => *part == parts.len(),
                    TranscriptItem::Reasoning { summary, .. } => *part == summary.len(),
                    _ => false,
                };
                let mut value = json!({"item_id":id,"output_index":index,"delta":text});
                let name = match kind {
                    ItemDeltaKind::Text | ItemDeltaKind::Refusal => {
                        value["content_index"] = json!(part);
                        if added {
                            let initial = if *kind == ItemDeltaKind::Text {
                                json!({"type":"output_text","text":"","annotations":[]})
                            } else {
                                part_json(&MessagePart::Refusal(String::new()))
                            };
                            frames.push(self.frame("response.content_part.added", json!({
                                "item_id":id,"output_index":index,"content_index":part,"part": initial,
                            })));
                        }
                        if *kind == ItemDeltaKind::Text {
                            "response.output_text.delta"
                        } else {
                            "response.refusal.delta"
                        }
                    }
                    ItemDeltaKind::Summary => {
                        value["summary_index"] = json!(part);
                        if added {
                            frames.push(self.frame("response.reasoning_summary_part.added", json!({
                                "item_id":id,"output_index":index,"summary_index":part,"part": summary_part(""),
                            })));
                        }
                        "response.reasoning_summary_text.delta"
                    }
                    ItemDeltaKind::Function => "response.function_call_arguments.delta",
                    ItemDeltaKind::Custom => "response.custom_tool_call_input.delta",
                };
                self.output.accept(event)?;
                frames.push(self.frame(name, value));
            }
            GenerationEvent::ItemCitation {
                index,
                part,
                citation,
            } => {
                let item = self.item(*index)?;
                let TranscriptItem::Message { parts, .. } = item else {
                    return Err(ProxyError::protocol("Expected a message for URL citation"));
                };
                let Some(MessagePart::Text { citations, .. }) = parts.get(*part) else {
                    return Err(ProxyError::protocol(
                        "Expected an output text part for URL citation",
                    ));
                };
                let frame = json!({
                    "item_id":self.item_id(*index, item),"output_index":index,
                    "content_index":part,"annotation_index":citations.len(),
                    "annotation":citation_json(citation),
                });
                self.output.accept(event)?;
                frames.push(self.frame("response.output_text.annotation.added", frame));
            }
            GenerationEvent::Signature { .. }
            | GenerationEvent::HostedWebSearchAction { .. }
            | GenerationEvent::ItemPhase { .. }
            | GenerationEvent::NativeMetadata { .. } => self.output.accept(event)?,
            GenerationEvent::BlockEnd { index } => {
                let index = *index;
                self.output.accept(event)?;
                let item = self.item(index)?;
                let id = self.item_id(index, item);
                let mut done = Vec::new();
                match item {
                    TranscriptItem::Message { parts, .. } => {
                        for (part, content) in parts.iter().enumerate() {
                            let mut value =
                                json!({"item_id":id,"output_index":index,"content_index":part});
                            let name = match content {
                                MessagePart::Text { text, .. } => {
                                    value["text"] = json!(text);
                                    "response.output_text.done"
                                }
                                MessagePart::Refusal(text) => {
                                    value["refusal"] = json!(text);
                                    "response.refusal.done"
                                }
                            };
                            done.push((name, value));
                            done.push(("response.content_part.done", json!({
                                "item_id":id,"output_index":index,"content_index":part,"part":part_json(content),
                            })));
                        }
                    }
                    TranscriptItem::Reasoning { summary, .. } => {
                        for (part, text) in summary.iter().enumerate() {
                            done.push(("response.reasoning_summary_text.done", json!({
                                "item_id":id,"output_index":index,"summary_index":part,"text":text,
                            })));
                            done.push(("response.reasoning_summary_part.done", json!({
                                "item_id":id,"output_index":index,"summary_index":part,"part":summary_part(text),
                            })));
                        }
                    }
                    TranscriptItem::Call { input, name, .. } => match input {
                        ToolInput::Function(args) => done.push((
                            "response.function_call_arguments.done",
                            json!({
                                "item_id":id,"output_index":index,"arguments":args,"name":name,
                            }),
                        )),
                        ToolInput::Custom(input) => done.push((
                            "response.custom_tool_call_input.done",
                            json!({
                                "item_id":id,"output_index":index,"input":input,
                            }),
                        )),
                    },
                    TranscriptItem::Result { .. }
                    | TranscriptItem::HostedWebSearch { .. }
                    | TranscriptItem::Extension { .. } => {}
                }
                done.push((
                    "response.output_item.done",
                    json!({
                        "output_index":index,"item":item_json(&id,item,"completed"),
                    }),
                ));
                frames.extend(
                    done.into_iter()
                        .map(|(name, value)| self.frame(name, value)),
                );
            }
            GenerationEvent::Finish { reason, .. } => {
                let name = if reason.incomplete() {
                    "response.incomplete"
                } else {
                    "response.completed"
                };
                self.output.accept(event)?;
                let output = std::mem::take(&mut self.output).finish()?;
                let response = buffered(output, self.created_at);
                self.lifecycle = Lifecycle::Terminal;
                frames.push(self.frame(name, json!({"response":response})));
            }
            _ => {
                return Err(ProxyError::protocol(
                    "Upstream emitted incompatible Responses content",
                ));
            }
        }
        Ok(frames)
    }

    fn error(&mut self, error: &ProxyError) -> Frames {
        if self.lifecycle == Lifecycle::Terminal {
            return Vec::new();
        }
        self.lifecycle = Lifecycle::Terminal;
        let output = self
            .output
            .blocks()
            .filter_map(|(i, block, done)| {
                let Content::Item(item) = block else {
                    return None;
                };
                Some(item_json(
                    &self.item_id(i, item),
                    item,
                    if done { "completed" } else { "incomplete" },
                ))
            })
            .collect();
        let mut response = envelope(&self.id, &self.model, self.created_at, "failed", output);
        response["error"] = error_details(error);
        vec![self.frame("response.failed", json!({"response":response}))]
    }
}

pub(super) fn buffered(output: GenerationOutput, created: u64) -> Value {
    let status = if output.reason.incomplete() {
        "incomplete"
    } else {
        "completed"
    };
    let items = output
        .content
        .iter()
        .enumerate()
        .filter_map(|(i, block)| {
            let Content::Item(item) = block else {
                return None;
            };
            let status = if output.unfinished.contains(&i) {
                "incomplete"
            } else {
                "completed"
            };
            Some(item_json(&item_id(&output.id, i, item), item, status))
        })
        .collect();
    let mut response = envelope(&output.id, &output.model, created, status, items);
    response["usage"] = usage(&output.usage);
    if let Some(end_turn) = output.native_end_turn {
        response["end_turn"] = json!(end_turn);
    }
    if output.reason.incomplete() {
        response["incomplete_details"] = match output.reason {
            StopReason::MaxTokens => json!({"reason":"max_output_tokens"}),
            StopReason::ContentFiltered => json!({"reason":"content_filter"}),
            StopReason::ModelContextWindowExceeded => {
                json!({"reason":"model_context_window_exceeded"})
            }
            _ => Value::Null,
        };
    }
    response
}

fn envelope(id: &str, model: &str, created: u64, status: &str, output: Vec<Value>) -> Value {
    json!({
        "id":id,"object":"response","created_at":created,"model":model,"status":status,
        "error":null,"incomplete_details":null,"output":output,"usage":null,"store":false,
    })
}

fn item_id(response: &str, index: usize, item: &TranscriptItem) -> String {
    let (id, prefix) = match item {
        TranscriptItem::Message { id, .. } => (id, "msg"),
        TranscriptItem::Reasoning { id, .. } => (id, "rs"),
        TranscriptItem::Call { item_id, input, .. } => (
            item_id,
            match input {
                ToolInput::Function(_) => "fc",
                ToolInput::Custom(_) => "ctc",
            },
        ),
        TranscriptItem::Result { item_id, .. } => (item_id, "out"),
        TranscriptItem::HostedWebSearch { id, .. } => return id.clone(),
        TranscriptItem::Extension { id, .. } => (id, "ts"),
    };
    id.clone()
        .unwrap_or_else(|| format!("{prefix}_{response}_{index}"))
}

fn item_json(id: &str, item: &TranscriptItem, status: &str) -> Value {
    let mut result = match item {
        TranscriptItem::Message { parts, phase, .. } => {
            let mut item = json!({
                "type": "message", "id": id, "role": "assistant",
                "content": parts.iter().map(part_json).collect::<Vec<_>>(),
            });
            set_optional(&mut item, "phase", phase.as_deref());
            item
        }
        TranscriptItem::Reasoning {
            summary, signature, ..
        } => {
            let mut item = json!({"type":"reasoning","id":id,"summary":summary.iter().map(|s| summary_part(s)).collect::<Vec<_>>()});
            if let Some(signature) = signature {
                item["encrypted_content"] = json!(signature);
            }
            item
        }
        TranscriptItem::Call {
            call_id,
            name,
            input,
            namespace,
            ..
        } => {
            let mut item = match input {
                ToolInput::Function(args) => json!({
                    "type": "function_call", "id": id, "call_id": call_id,
                    "name": name, "arguments": args,
                }),
                ToolInput::Custom(input) => json!({
                    "type": "custom_tool_call", "id": id, "call_id": call_id,
                    "name": name, "input": input,
                }),
            };
            set_optional(&mut item, "namespace", namespace.as_deref());
            item
        }
        TranscriptItem::Result {
            call_id,
            custom,
            output,
            name,
            namespace,
            ..
        } => {
            let mut item = json!({
                "type": if *custom { "custom_tool_call_output" } else { "function_call_output" },
                "id": id, "call_id": call_id, "output": output,
            });
            set_optional(&mut item, "name", name.as_deref());
            set_optional(&mut item, "namespace", namespace.as_deref());
            item
        }
        TranscriptItem::HostedWebSearch { action, .. } => {
            let mut item = json!({"type":"web_search_call","id":id});
            if let Some(action) = action {
                item["action"] = action.clone();
            }
            item
        }
        TranscriptItem::Extension { id, payload } => {
            let mut item = payload.clone();
            set_optional(&mut item, "id", id.as_deref());
            item
        }
    };
    result["status"] = json!(status);
    result
}

fn set_optional(item: &mut Value, field: &str, value: Option<&str>) {
    if let Some(value) = value {
        item[field] = json!(value);
    }
}

fn part_json(part: &MessagePart) -> Value {
    match part {
        MessagePart::Text { text, citations } => json!({
            "type":"output_text","text":text,
            "annotations":citations.iter().map(citation_json).collect::<Vec<_>>(),
        }),
        MessagePart::Refusal(text) => json!({"type":"refusal","refusal":text}),
    }
}

fn citation_json(citation: &UrlCitation) -> Value {
    json!({
        "type":"url_citation","url":citation.url,"title":citation.title,
        "start_index":citation.start_index,"end_index":citation.end_index,
    })
}

fn summary_part(text: &str) -> Value {
    json!({"type":"summary_text","text":text})
}

fn usage(usage: &Usage) -> Value {
    json!({
        "input_tokens":usage.input,"output_tokens":usage.output,"total_tokens":usage.input.saturating_add(usage.output),
        "input_tokens_details":{"cached_tokens":usage.cached},"output_tokens_details":{"reasoning_tokens":usage.reasoning},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_search_and_url_citation_match_sse_and_buffered_terminal_output() {
        let mut encoder = Encoder::new("model".into());
        let mut accumulator = Accumulator::default();
        let mut frames = Vec::new();
        let action = json!({"type":"search", "query":"example"});
        let citation = UrlCitation {
            url: "https://example.invalid".into(),
            title: "Source".into(),
            start_index: 0,
            end_index: 6,
        };
        for event in [
            GenerationEvent::Start {
                id: "resp_fixture".into(),
                model: "model".into(),
                input_tokens: 0,
            },
            GenerationEvent::BlockStart {
                index: 0,
                block: Content::Item(Box::new(TranscriptItem::HostedWebSearch {
                    id: "ws_fixture".into(),
                    action: None,
                })),
            },
            GenerationEvent::HostedWebSearchAction {
                index: 0,
                action: action.clone(),
            },
            GenerationEvent::BlockEnd { index: 0 },
            GenerationEvent::BlockStart {
                index: 1,
                block: Content::Item(Box::new(TranscriptItem::Message {
                    id: Some("msg_fixture".into()),
                    phase: None,
                    parts: Vec::new(),
                })),
            },
            GenerationEvent::ItemDelta {
                index: 1,
                part: 0,
                kind: ItemDeltaKind::Text,
                text: "Source".into(),
            },
            GenerationEvent::ItemCitation {
                index: 1,
                part: 0,
                citation: citation.clone(),
            },
            GenerationEvent::BlockEnd { index: 1 },
            GenerationEvent::Finish {
                usage: Usage::default(),
                reason: StopReason::EndTurn,
            },
        ] {
            accumulator.accept(event.clone()).unwrap();
            frames.extend(encoder.event(event).unwrap());
        }
        let last = &frames.last().unwrap().1["response"];
        assert_eq!(
            *last,
            buffered(accumulator.finish().unwrap(), encoder.created_at)
        );
        assert_eq!(last["output"][0]["action"], action);
        assert_eq!(
            last["output"][1]["content"][0]["annotations"],
            json!([citation_json(&citation)])
        );
        assert!(
            frames
                .iter()
                .any(|(name, value)| name == "response.output_item.added"
                    && value["item"]["id"] == "ws_fixture"
                    && value["item"]["action"].is_null())
        );
        assert!(frames.iter().any(
            |(name, value)| name == "response.output_text.annotation.added"
                && value["annotation_index"] == 0
                && value["annotation"] == citation_json(&citation)
        ));
    }
}
