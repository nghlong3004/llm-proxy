use crate::{
    adapters::outbound::sse::{Decoder, Frame},
    domain::{
        Content, EventStream, GenerationEvent as Event, StopReason, Usage, error::ProxyError,
    },
};
use futures_util::StreamExt;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

const MAX_STREAM_BYTES: usize = 16 * 1024 * 1024;
const MAX_BLOCKS: usize = 4096;

pub(super) fn translate(
    response: reqwest::Response,
    id: Uuid,
    model: String,
    model_requested: bool,
    streaming: bool,
) -> EventStream {
    Box::pin(async_stream::try_stream! {
        let mut upstream = response.bytes_stream();
        let mut decoder = Decoder::default();
        let mut messages = Messages::default();
        let mut raw = Raw::default();
        let mut bytes = 0usize;
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(300), upstream.next())
            .await
            .map_err(|_| ProxyError::transport())?
        {
            let chunk = chunk.map_err(|_| ProxyError::transport())?;
            bytes = bytes.saturating_add(chunk.len());
            if bytes > MAX_STREAM_BYTES {
                Err(ProxyError::protocol("Claude Web stream exceeds 16 MiB"))?;
            }
            let mut remaining = chunk.as_ref();
            while let Some(frame) = decoder.next_frame(&mut remaining)? {
                let frame = match frame {
                    Frame::Json(frame) => frame,
                    Frame::Done if !streaming => {
                        for event in raw.finish()? {
                            yield event;
                        }
                        return;
                    }
                    Frame::Done => Err(ProxyError::protocol("Claude Web sent DONE before message_stop"))?,
                };
                if frame["type"] == "error" || frame.get("error").is_some_and(|value| !value.is_null()) {
                    Err(ProxyError::protocol("Claude Web reported a stream error"))?;
                }
                if model_requested
                    && (frame["type"] == "model_fallback"
                        || frame["type"] == "model_update"
                            && frame["model"].as_str().is_some_and(|actual| actual != model))
                {
                    Err(ProxyError::protocol("Claude Web substituted a different model"))?;
                }
                let events = if streaming {
                    messages.frame(frame, id, &model)?
                } else {
                    raw.frame(frame, id, &model)?
                };
                for event in events {
                    let finished = matches!(event, Event::Finish { .. });
                    yield event;
                    if finished {
                        return;
                    }
                }
            }
        }
        decoder.finish()?;
        if streaming {
            Err(ProxyError::protocol("Claude Web stream ended before message_stop"))?;
        }
        for event in raw.finish()? {
            yield event;
        }
    })
}

#[derive(Default)]
struct Raw {
    started: bool,
    usage: Usage,
    reason: Option<StopReason>,
}

impl Raw {
    fn frame(&mut self, frame: Value, id: Uuid, model: &str) -> Result<Vec<Event>, ProxyError> {
        update_usage(&mut self.usage, &frame["usage"]);
        if let Some(reason) = stop_reason(&frame["stop_reason"])? {
            self.reason = Some(reason);
        }
        let Some(text) = frame["completion"].as_str() else {
            return Ok(vec![]);
        };
        let mut events = Vec::new();
        if !self.started {
            self.started = true;
            events.push(start(id, model, &self.usage));
            events.push(Event::BlockStart {
                index: 0,
                block: Content::Text(String::new()),
            });
        }
        if !text.is_empty() {
            events.push(Event::TextDelta {
                index: 0,
                text: text.to_owned(),
            });
        }
        Ok(events)
    }

    fn finish(self) -> Result<[Event; 2], ProxyError> {
        if !self.started {
            return Err(ProxyError::protocol(
                "Claude Web stream did not contain a completion",
            ));
        }
        Ok([
            Event::BlockEnd { index: 0 },
            Event::Finish {
                usage: self.usage,
                reason: self.reason.unwrap_or(StopReason::EndTurn),
            },
        ])
    }
}

enum Block {
    Text,
    Thinking,
}

#[derive(Default)]
struct Messages {
    started: bool,
    open: Option<(u64, Block)>,
    last_index: Option<u64>,
    index: usize,
    reason: Option<StopReason>,
    usage: Usage,
}

impl Messages {
    fn frame(&mut self, frame: Value, id: Uuid, model: &str) -> Result<Vec<Event>, ProxyError> {
        let events = match frame["type"].as_str() {
            Some("message_start") if !self.started => {
                self.started = true;
                update_usage(&mut self.usage, &frame["message"]["usage"]);
                vec![start(id, model, &self.usage)]
            }
            Some("content_block_start")
                if self.started && self.open.is_none() && self.reason.is_none() =>
            {
                let index = upstream_index(&frame)?;
                if self.index >= MAX_BLOCKS || self.last_index.is_some_and(|last| index <= last) {
                    return Err(invalid_sequence());
                }
                let content = &frame["content_block"];
                let (kind, block) = match content["type"].as_str() {
                    Some("text") => (
                        Block::Text,
                        Content::Text(content["text"].as_str().unwrap_or_default().to_owned()),
                    ),
                    Some("thinking") => (
                        Block::Thinking,
                        Content::Thinking {
                            summary: content["thinking"].as_str().unwrap_or_default().to_owned(),
                            signature: None,
                        },
                    ),
                    _ => return Err(ProxyError::protocol("Unsupported Claude Web content block")),
                };
                self.open = Some((index, kind));
                self.last_index = Some(index);
                vec![Event::BlockStart {
                    index: self.index,
                    block,
                }]
            }
            Some("content_block_delta") => {
                let Some((upstream, block)) = &self.open else {
                    return Err(invalid_sequence());
                };
                if upstream_index(&frame)? != *upstream {
                    return Err(invalid_sequence());
                }
                let index = self.index;
                let delta = &frame["delta"];
                match (block, delta["type"].as_str()) {
                    (Block::Text, Some("text_delta")) => vec![Event::TextDelta {
                        index,
                        text: string(&delta["text"])?,
                    }],
                    (Block::Thinking, Some("thinking_delta")) => vec![Event::ThinkingDelta {
                        index,
                        text: string(&delta["thinking"])?,
                    }],
                    (Block::Thinking, Some("thinking_summary_delta")) => {
                        vec![Event::ThinkingDelta {
                            index,
                            text: string(&delta["summary"]["text"])?,
                        }]
                    }
                    (Block::Thinking, Some("signature_delta")) => vec![],
                    _ => return Err(invalid_sequence()),
                }
            }
            Some("content_block_stop") => {
                if self.open.take().map(|(index, _)| index) != Some(upstream_index(&frame)?) {
                    return Err(invalid_sequence());
                }
                let index = self.index;
                self.index += 1;
                vec![Event::BlockEnd { index }]
            }
            Some("message_delta") if self.started && self.open.is_none() => {
                update_usage(&mut self.usage, &frame["usage"]);
                if let Some(reason) = stop_reason(&frame["delta"]["stop_reason"])?
                    && self.reason.replace(reason).is_some()
                {
                    return Err(invalid_sequence());
                }
                vec![]
            }
            Some("message_stop") if self.started && self.open.is_none() => vec![Event::Finish {
                usage: self.usage.clone(),
                reason: self.reason.clone().unwrap_or(StopReason::EndTurn),
            }],
            Some(
                "ping" | "completion" | "message_limit" | "compaction_status"
                | "conversation_ready" | "cache_performance" | "model_update" | "model_fallback",
            ) => vec![],
            _ => return Err(invalid_sequence()),
        };
        Ok(events)
    }
}

fn start(id: Uuid, model: &str, usage: &Usage) -> Event {
    Event::Start {
        id: format!("msg_{id}"),
        model: model.to_owned(),
        input_tokens: usage.input.saturating_sub(usage.cached),
    }
}

fn update_usage(usage: &mut Usage, value: &Value) {
    let uncached = value["input_tokens"]
        .as_u64()
        .unwrap_or_else(|| usage.input.saturating_sub(usage.cached));
    usage.cached = value["cache_read_input_tokens"]
        .as_u64()
        .unwrap_or(usage.cached);
    usage.input = uncached.saturating_add(usage.cached);
    if let Some(tokens) = value["output_tokens"].as_u64() {
        usage.output = tokens;
    }
}

fn stop_reason(value: &Value) -> Result<Option<StopReason>, ProxyError> {
    match value.as_str() {
        Some("end_turn" | "stop_sequence" | "stop") => Ok(Some(StopReason::EndTurn)),
        Some("max_tokens" | "length") => Ok(Some(StopReason::MaxTokens)),
        Some("pause_turn") => Ok(Some(StopReason::PauseTurn)),
        Some("refusal") => Ok(Some(StopReason::Refusal)),
        Some("model_context_window_exceeded") => Ok(Some(StopReason::ModelContextWindowExceeded)),
        None if value.is_null() => Ok(None),
        _ => Err(ProxyError::protocol("Unsupported Claude Web stop reason")),
    }
}

fn upstream_index(frame: &Value) -> Result<u64, ProxyError> {
    frame["index"].as_u64().ok_or_else(invalid_sequence)
}

fn string(value: &Value) -> Result<String, ProxyError> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(invalid_sequence)
}

fn invalid_sequence() -> ProxyError {
    ProxyError::protocol("Invalid Claude Web SSE event sequence")
}
