//! Anthropic Messages adapter. Client-specific field names stop at this boundary.
mod request;

use super::{
    AppState, Wire, admit, decode_request, error_response, generation, log_model, read_json,
    request_log, tag_response,
};
use crate::{
    domain::error::{FailureKind, ProxyError},
    domain::*,
    logging::RequestLog,
    ports::protocol_adapter::ProtocolAdapter,
};
use axum::{
    Json, Router,
    extract::{Request, State},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/messages", post(messages))
        .route("/v1/messages/count_tokens", post(count_tokens))
}

async fn messages(State(state): State<AppState>, request: Request) -> Response {
    generation(state, request, Wire::Messages).await
}

pub struct Messages;

impl ProtocolAdapter for Messages {
    fn request_purpose(&self, value: &Value) -> RequestPurpose {
        request::purpose(value)
    }

    fn decode(&self, value: Value) -> Result<GenerationRequest, ProxyError> {
        request::decode(value)
    }

    fn encode_event(&self, event: GenerationEvent) -> Vec<(String, Value)> {
        let (name, value) = match event {
            GenerationEvent::Start {
                id,
                model,
                input_tokens,
            } => (
                "message_start",
                json!({
                    "type": "message_start",
                    "message": {
                        "id": id, "type": "message", "role": "assistant", "model": model,
                        "content": [], "stop_reason": null, "stop_sequence": null,
                        "usage": {"input_tokens": input_tokens, "output_tokens": 0}
                    }
                }),
            ),
            GenerationEvent::BlockStart { index, block } => (
                "content_block_start",
                json!({
                    "type": "content_block_start", "index": index,
                    "content_block": content_json(&block)
                }),
            ),
            GenerationEvent::TextDelta { index, text } => (
                "content_block_delta",
                json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "text_delta", "text": text}
                }),
            ),
            GenerationEvent::ThinkingDelta { index, text } => (
                "content_block_delta",
                json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "thinking_delta", "thinking": text}
                }),
            ),
            GenerationEvent::Signature { index, signature } => (
                "content_block_delta",
                json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "signature_delta", "signature": signature}
                }),
            ),
            GenerationEvent::ToolArgumentsDelta {
                index,
                json: partial,
            } => (
                "content_block_delta",
                json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "input_json_delta", "partial_json": partial}
                }),
            ),
            GenerationEvent::BlockEnd { index } => (
                "content_block_stop",
                json!({"type":"content_block_stop","index":index}),
            ),
            GenerationEvent::Finish { usage, reason } => {
                return vec![
                    (
                        "message_delta".into(),
                        json!({
                            "type": "message_delta",
                            "delta": {"stop_reason": stop_reason(reason), "stop_sequence": null},
                            "usage": usage_json(&usage)
                        }),
                    ),
                    ("message_stop".into(), json!({"type":"message_stop"})),
                ];
            }
            GenerationEvent::Ping => ("ping", json!({"type":"ping"})),
            GenerationEvent::NativeFrame(_)
            | GenerationEvent::QuotaSnapshot(_)
            | GenerationEvent::ItemDelta { .. }
            | GenerationEvent::ItemCitation { .. }
            | GenerationEvent::HostedWebSearchAction { .. }
            | GenerationEvent::ItemPhase { .. }
            | GenerationEvent::NativeMetadata { .. } => return vec![],
        };
        vec![(name.into(), value)]
    }
    fn encode_response(&self, response: GenerationOutput) -> Value {
        json!({
            "id": response.id, "type": "message", "role": "assistant", "model": response.model,
            "content": response.content.iter().map(content_json).collect::<Vec<_>>(),
            "stop_reason": stop_reason(response.reason), "stop_sequence": null,
            "usage": usage_json(&response.usage)
        })
    }
    fn encode_error(&self, error: &ProxyError) -> Value {
        let kind = match error.kind {
            FailureKind::Quota { .. } | FailureKind::RateLimit => "rate_limit_error",
            FailureKind::Authentication => "authentication_error",
            FailureKind::Permission => "permission_error",
            FailureKind::InvalidRequest => "invalid_request_error",
            FailureKind::NoAccounts => "overloaded_error",
            _ => "api_error",
        };
        json!({"type":"error","error":{"type":kind,"message":error.message}})
    }
    fn encode_stream_error(&self, error: &ProxyError) -> Vec<(String, Value)> {
        vec![("error".into(), self.encode_error(error))]
    }
}
fn usage_json(usage: &Usage) -> Value {
    json!({
        "input_tokens": usage.input.saturating_sub(usage.cached),
        "output_tokens": usage.output,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": usage.cached,
        "output_tokens_details": {
            "reasoning_tokens": usage.reasoning, "thinking_tokens": usage.reasoning
        }
    })
}
fn stop_reason(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "max_tokens",
        StopReason::PauseTurn | StopReason::Incomplete => "pause_turn",
        StopReason::ContentFiltered | StopReason::Refusal => "refusal",
        StopReason::ModelContextWindowExceeded => "model_context_window_exceeded",
    }
}
fn content_json(content: &Content) -> Value {
    match content {
        Content::Item(_) => Value::Null,
        Content::Text(text) => json!({"type":"text","text":text}),
        Content::Image { media_type, data } => {
            json!({"type":"image","source":{"type":"base64","media_type":media_type,"data":data}})
        }
        Content::ToolCall {
            id,
            name,
            arguments,
        } => json!({"type":"tool_use","id":id,"name":name,"input":arguments}),
        Content::ToolResult {
            id,
            content,
            is_error,
        } => {
            json!({
                "type": "tool_result", "tool_use_id": id,
                "content": content.iter().map(content_json).collect::<Vec<_>>(),
                "is_error": is_error
            })
        }
        Content::Thinking { summary, signature } => {
            json!({
                "type": "thinking", "thinking": summary,
                "signature": signature.as_deref().unwrap_or("")
            })
        }
        Content::HostedCall { id, name, input } => {
            json!({"type":"server_tool_use","id":id,"name":name,"input":input})
        }
        Content::HostedResult { id, results } => {
            json!({"type":"web_search_tool_result","tool_use_id":id,"content":results})
        }
    }
}

async fn count_tokens(State(state): State<AppState>, request: Request) -> Response {
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut log = request_log(&request_id, "anthropic_count_tokens", request.headers());
    let response = match token_count(&state, request, &mut log).await {
        Ok((count, source)) => {
            log.counted(count, source);
            Json(json!({"input_tokens":count})).into_response()
        }
        Err(error) => {
            log.fail(&error);
            error_response(state.messages.as_ref(), error)
        }
    };
    tag_response(response, &request_id)
}
async fn token_count(
    state: &AppState,
    request: Request,
    log: &mut RequestLog,
) -> Result<(u64, &'static str), ProxyError> {
    let permit = admit(state)?;
    let mut state = state.clone();
    log.stage = "request_body";
    let value = read_json(&state, request).await?;
    log.stage = "request_translation";
    state
        .application
        .refresh_routing(Some(permit.clone()), state.messages.request_purpose(&value))
        .await?;
    log.model = log_model(&state.application.routing, &value);
    let request = decode_request(state.messages.as_ref(), value)?;
    log.stage = "token_count";
    state.application.count_with_source(request, permit).await
}
