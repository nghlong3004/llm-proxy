//! Shared completion state for JSON messages and SSE deltas.
use crate::domain::{GenerationEvent as Event, ItemDeltaKind as Kind, error::ProxyError, *};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub(super) struct Translator {
    namespaces: super::request::Namespaces,
    ordered: bool,
    reasoning: bool,
    pub(super) reported_usage: Option<Usage>,
    estimated_input: u64,
    text_bytes: usize,
    reason: Option<StopReason>,
    refusal: bool,
    active: Option<Kind>,
    index: usize,
    bytes: usize,
    calls: BTreeMap<usize, Call>,
}

fn invalid() -> ProxyError {
    ProxyError::protocol("Invalid Chat Completions response")
}

fn parse_usage(value: &Value) -> Result<Usage, ProxyError> {
    let detail = |group: &str, key: &str| {
        let details = &value[group];
        if !details.is_null() && !details.is_object() {
            return Err(invalid());
        }
        match &details[key] {
            Value::Null => Ok(0),
            count => count.as_u64().ok_or_else(invalid),
        }
    };
    let usage = Usage {
        input: value["prompt_tokens"].as_u64().ok_or_else(invalid)?,
        output: value["completion_tokens"].as_u64().ok_or_else(invalid)?,
        cached: detail("prompt_tokens_details", "cached_tokens")?,
        reasoning: detail("completion_tokens_details", "reasoning_tokens")?,
    };
    let total = usage.input.checked_add(usage.output).ok_or_else(invalid)?;
    if usage.cached > usage.input
        || usage.reasoning > usage.output
        || (!value["total_tokens"].is_null() && value["total_tokens"].as_u64() != Some(total))
    {
        return Err(invalid());
    }
    Ok(usage)
}

impl Translator {
    pub fn new(
        ordered: bool,
        reasoning: bool,
        estimate: u64,
        namespaces: super::request::Namespaces,
    ) -> Self {
        Self {
            namespaces,
            ordered,
            reasoning,
            estimated_input: estimate,
            ..Self::default()
        }
    }
    pub fn start(&self, model: String) -> Event {
        Event::Start {
            id: format!("resp_{}", uuid::Uuid::new_v4().simple()),
            model,
            input_tokens: self
                .reported_usage
                .as_ref()
                .map_or(self.estimated_input, |usage| {
                    usage.input.saturating_sub(usage.cached)
                }),
        }
    }

    pub fn accept(&mut self, value: Value, stream: bool) -> Result<Vec<Event>, ProxyError> {
        if !value["error"].is_null() {
            // Some gateways return HTTP 200 with a validation error as the
            // first SSE event. Only keep the recognized code, never the body.
            let code = &value["error"]["code"];
            let status = code.as_u64().or_else(|| code.as_str()?.parse().ok());
            if let Some(status @ (400 | 401 | 403 | 422 | 429 | 500..=599)) = status {
                let mut error = super::status_error(status as u16);
                error.message =
                    format!("Chat Completions upstream rejected the request (code {status})");
                return Err(error);
            }
            return Err(ProxyError::protocol(
                "Upstream reported a Chat Completions error",
            ));
        }
        let usage = &value["usage"];
        if !usage.is_null() {
            self.reported_usage = Some(parse_usage(usage)?);
        }
        let mut events = Vec::new();
        let choices = value["choices"].as_array().ok_or_else(invalid)?;
        if choices.is_empty() && stream && usage.is_object() {
            return Ok(events);
        }
        let [choice] = choices.as_slice() else {
            return Err(invalid());
        };
        if self.reason.is_some() || choice.get("index").is_some_and(|i| i != 0) {
            return Err(invalid());
        }
        let delta = &choice[if stream { "delta" } else { "message" }];
        if !delta.is_object()
            || (!delta["role"].is_null() && delta["role"] != "assistant")
            || !delta["function_call"].is_null()
        {
            return Err(invalid());
        }
        self.bytes = self.bytes.saturating_add(json_retained_bytes(delta)?);
        if self.bytes > MAX_GENERATED_BYTES {
            return Err(ProxyError::protocol("Chat deltas exceed 16 MiB"));
        }
        // Count text once across SSE fragments. Keep private reasoning out of events.
        for text in [
            delta["content"].as_str(),
            delta["refusal"].as_str(),
            delta["reasoning_content"]
                .as_str()
                .or_else(|| delta["reasoning"].as_str()),
        ]
        .into_iter()
        .flatten()
        {
            self.text_bytes += text.len();
        }
        for (field, kind) in [
            ("reasoning_content", Kind::Summary),
            ("content", Kind::Text),
            ("refusal", Kind::Refusal),
        ] {
            if delta[field].is_null() || (kind == Kind::Summary && !self.reasoning) {
                continue;
            }
            let text = delta[field].as_str().ok_or_else(invalid)?;
            if text.is_empty() {
                continue;
            }
            if !self.calls.is_empty() {
                return Err(invalid());
            }
            self.refusal |= kind == Kind::Refusal;
            if self.active != Some(kind) {
                self.close(&mut events);
                self.open(&mut events, kind, None)?;
            }
            events.push(self.delta(kind, text.to_owned()));
        }
        if !delta["tool_calls"].is_null() {
            for (position, tool) in delta["tool_calls"]
                .as_array()
                .ok_or_else(invalid)?
                .iter()
                .enumerate()
            {
                let i = if stream {
                    tool["index"]
                        .as_u64()
                        .filter(|i| *i < 128)
                        .ok_or_else(invalid)? as usize
                } else {
                    position
                };
                if i >= 128
                    || !tool.is_object()
                    || (!tool["type"].is_null() && tool["type"] != "function")
                {
                    return Err(invalid());
                }
                let call = self.calls.entry(i).or_default();
                let function = &tool["function"];
                for (target, field) in [
                    (&mut call.id, &tool["id"]),
                    (&mut call.name, &function["name"]),
                ] {
                    if !field.is_null() {
                        let part = field.as_str().ok_or_else(invalid)?;
                        if !target.is_empty() && !part.is_empty() && target != part {
                            return Err(invalid());
                        }
                        if target.is_empty() {
                            target.push_str(part);
                        }
                    }
                }
                let args = if function["arguments"].is_null() {
                    ""
                } else {
                    function["arguments"].as_str().ok_or_else(invalid)?
                };
                call.arguments.push_str(args);
                if i == 0 {
                    if self.active != Some(Kind::Function)
                        && !call.id.is_empty()
                        && !call.name.is_empty()
                    {
                        let (id, name, args) =
                            (call.id.clone(), call.name.clone(), call.arguments.clone());
                        self.close(&mut events);
                        self.open(&mut events, Kind::Function, Some((id, name)))?;
                        if !args.is_empty() {
                            events.push(self.delta(Kind::Function, args));
                        }
                    } else if self.active == Some(Kind::Function) && !args.is_empty() {
                        events.push(self.delta(Kind::Function, args.into()));
                    }
                }
            }
        }
        if !choice["finish_reason"].is_null() {
            self.reason = Some(match choice["finish_reason"].as_str() {
                // Some backends finish forced function calls with "stop".
                // finish() still validates every call before reporting success.
                Some("stop") if !self.calls.is_empty() && !self.refusal => StopReason::ToolUse,
                Some("stop") if self.calls.is_empty() => {
                    if self.refusal {
                        StopReason::Refusal
                    } else {
                        StopReason::EndTurn
                    }
                }
                Some("tool_calls") if !self.calls.is_empty() && !self.refusal => {
                    StopReason::ToolUse
                }
                Some("length") => StopReason::MaxTokens,
                Some("content_filter") => StopReason::ContentFiltered,
                _ => return Err(invalid()),
            });
        }
        Ok(events)
    }

    fn open(
        &mut self,
        events: &mut Vec<Event>,
        kind: Kind,
        call: Option<(String, String)>,
    ) -> Result<(), ProxyError> {
        if self.index >= 4096 {
            return Err(invalid());
        }
        let block = if self.ordered {
            Content::Item(Box::new(match call {
                Some((call_id, name)) => {
                    let (namespace, name) = match self.namespaces.get(&name) {
                        Some((ns, member)) => (Some(ns.clone()), member.clone()),
                        None => (None, name),
                    };
                    TranscriptItem::Call {
                        item_id: None,
                        call_id,
                        name,
                        input: ToolInput::Function(String::new()),
                        namespace,
                    }
                }
                None if kind == Kind::Summary => TranscriptItem::Reasoning {
                    id: None,
                    summary: vec![],
                    signature: None,
                },
                None => TranscriptItem::Message {
                    id: None,
                    parts: vec![],
                    phase: None,
                },
            }))
        } else {
            match call {
                Some((id, name)) => Content::ToolCall {
                    id,
                    name,
                    arguments: json!({}),
                },
                None if kind == Kind::Summary => Content::Thinking {
                    summary: String::new(),
                    signature: None,
                },
                None => Content::Text(String::new()),
            }
        };
        self.active = Some(kind);
        events.push(Event::BlockStart {
            index: self.index,
            block,
        });
        Ok(())
    }

    fn delta(&self, kind: Kind, text: String) -> Event {
        let index = self.index;
        if self.ordered {
            return Event::ItemDelta {
                index,
                part: 0,
                kind,
                text,
            };
        }
        match kind {
            Kind::Summary => Event::ThinkingDelta { index, text },
            Kind::Function => Event::ToolArgumentsDelta { index, json: text },
            _ => Event::TextDelta { index, text },
        }
    }

    fn close(&mut self, events: &mut Vec<Event>) {
        if self.active.take().is_some() {
            events.push(Event::BlockEnd { index: self.index });
            self.index += 1;
        }
    }

    pub fn finish(mut self) -> Result<Vec<Event>, ProxyError> {
        let reason = self
            .reason
            .take()
            .ok_or_else(|| ProxyError::protocol("Missing Chat finish_reason"))?;
        let mut events = Vec::new();
        if !self.calls.is_empty() && reason != StopReason::ToolUse {
            return Err(ProxyError::protocol(
                "Chat ended with incomplete tool calls",
            ));
        }
        let mut ids = BTreeSet::new();
        // Only index zero streams immediately. Serialize other calls in wire index order
        // after validation, so clients never see nested tool blocks.
        for (expected, (i, call)) in std::mem::take(&mut self.calls).into_iter().enumerate() {
            if i != expected
                || call.id.is_empty()
                || !ids.insert(call.id.clone())
                || call.name.is_empty()
            {
                return Err(invalid());
            }
            self.text_bytes += call.name.len() + call.arguments.len();
            json_argument_bytes(&call.arguments)?;
            if !serde_json::from_str::<Value>(&call.arguments).is_ok_and(|v| v.is_object()) {
                return Err(ProxyError::protocol(
                    "Incomplete or invalid Chat function arguments",
                ));
            }
            if i != 0 {
                self.close(&mut events);
                self.open(&mut events, Kind::Function, Some((call.id, call.name)))?;
                events.push(self.delta(Kind::Function, call.arguments));
            }
        }
        self.close(&mut events);
        if self.index == 0 && !reason.incomplete() {
            return Err(ProxyError::protocol("Empty Chat response"));
        }
        let usage = self.reported_usage.unwrap_or_else(|| Usage {
            input: self.estimated_input,
            output: if self.ordered {
                0
            } else {
                self.text_bytes.div_ceil(4) as u64
            },
            ..Usage::default()
        });
        events.push(Event::Finish { usage, reason });
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages() -> Translator {
        Translator::new(false, false, 100, Default::default())
    }

    fn finish(translator: Translator) -> Usage {
        let Some(Event::Finish { usage, .. }) = translator.finish().unwrap().pop() else {
            panic!("expected final usage");
        };
        usage
    }

    #[test]
    fn usage_after_stream_finish_overrides_estimate_even_when_zero() {
        let mut translator = messages();
        translator
            .accept(
                json!({
                    "choices": [{"delta":{"content":"hello"}, "finish_reason":"stop"}],
                    "usage": null
                }),
                true,
            )
            .unwrap();
        assert!(translator.reported_usage.is_none());
        translator
            .accept(
                json!({
                    "choices": [],
                    "usage": {"prompt_tokens":0, "completion_tokens":0, "total_tokens":0}
                }),
                true,
            )
            .unwrap();
        assert!(translator.reported_usage.is_some());
        let usage = finish(translator);
        assert_eq!((usage.input, usage.output), (0, 0));
    }

    #[test]
    fn buffered_usage_includes_cache_and_reasoning_exactly_once() {
        let mut translator = messages();
        translator
            .accept(
                json!({
                    "choices": [{"message":{"content":"ok"}, "finish_reason":"stop"}],
                    "usage": {
                        "prompt_tokens": 12, "completion_tokens": 7, "total_tokens": 19,
                        "prompt_tokens_details": {"cached_tokens": 4},
                        "completion_tokens_details": {"reasoning_tokens": 3}
                    }
                }),
                false,
            )
            .unwrap();
        assert!(matches!(
            translator.start("mock".into()),
            Event::Start {
                input_tokens: 8,
                ..
            }
        ));
        let usage = finish(translator);
        assert_eq!((usage.input, usage.cached), (12, 4));
        assert_eq!((usage.output, usage.reasoning), (7, 3));
    }

    #[test]
    fn estimates_are_independent_of_stream_chunk_boundaries() {
        let mut buffered = messages();
        let frame = json!({
            "choices": [{
                "message": {"content": "héllo", "reasoning_content": "abc"},
                "finish_reason": "stop"
            }]
        });
        buffered.accept(frame, false).unwrap();
        let mut stream = messages();
        for delta in [
            json!({"reasoning_content":"abc"}),
            json!({"content":"h"}),
            json!({"content":"é"}),
            json!({"content":"ll"}),
            json!({"content":"o"}),
        ] {
            stream
                .accept(json!({"choices":[{"delta":delta}]}), true)
                .unwrap();
        }
        stream
            .accept(
                json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
                true,
            )
            .unwrap();
        for translator in [buffered, stream] {
            let usage = finish(translator);
            assert_eq!((usage.input, usage.output), (100, 3));
        }
    }

    #[test]
    fn tool_only_completions_count_names_and_arguments_once() {
        let mut translator = messages();
        for args in ["{", "}"] {
            let call = json!({
                "index": 0, "id": "a",
                "function": {"name": "read", "arguments": args}
            });
            let frame = json!({"choices": [{"delta": {"tool_calls": [call]}}]});
            translator.accept(frame, true).unwrap();
        }
        translator
            .accept(
                json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
                true,
            )
            .unwrap();
        assert_eq!(finish(translator).output, 2);
    }

    #[test]
    fn malformed_usage_is_never_treated_as_absent() {
        for usage in [
            json!({"prompt_tokens":3}),
            json!({"prompt_tokens":3,"completion_tokens":2,"total_tokens":6}),
            json!({
                "prompt_tokens": 3, "completion_tokens": 2,
                "prompt_tokens_details": {"cached_tokens": 4}
            }),
            json!({
                "prompt_tokens": 3, "completion_tokens": 2,
                "completion_tokens_details": {"reasoning_tokens": -1}
            }),
            json!({
                "prompt_tokens": 3, "completion_tokens": 2,
                "completion_tokens_details": {"reasoning_tokens": 3}
            }),
            json!({"prompt_tokens":u64::MAX,"completion_tokens":1}),
        ] {
            assert!(
                messages()
                    .accept(json!({"choices":[], "usage":usage}), true)
                    .is_err()
            );
        }
    }

    #[test]
    fn embedded_rate_limits_keep_the_status_without_echoing_private_details() {
        let frame = json!({"error": {"code": "429", "message": "private details"}});
        let error = messages().accept(frame, true).unwrap_err();
        assert_eq!(error.upstream_status, Some(429));
        assert!(matches!(
            error.kind,
            crate::domain::error::FailureKind::RateLimit
        ));
        assert!(!error.message.contains("private"));
    }

    #[test]
    fn refusal_never_authorizes_a_tool_call() {
        for reason in ["stop", "tool_calls"] {
            let frame = json!({"choices":[{
                "message":{"refusal":"no","tool_calls":[{
                    "id":"a","function":{"name":"read","arguments":"{}"}
                }]},
                "finish_reason":reason
            }]});
            assert!(messages().accept(frame, false).is_err());
        }
    }
}
