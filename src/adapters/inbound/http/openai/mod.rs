//! OpenAI Responses client boundary. No account or upstream transport selection.
mod normalize;
mod request;
mod stream;
mod websocket;

use super::{AppState, Wire, body_error, decode_request, generation, log_model};
use axum::{
    Router,
    body::Bytes,
    extract::{FromRequest, Request, State},
    response::Response,
    routing::post,
};

use crate::{
    application::WorkPermit,
    domain::{
        GenerationEvent, GenerationOutput, GenerationRequest,
        error::{FailureKind, ProxyError},
    },
    logging::RequestLog,
    ports::protocol_adapter::{Frames, ProtocolAdapter, StreamEncoder},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/v1/responses", post(responses).get(websocket::upgrade))
}

async fn responses(State(state): State<AppState>, request: Request) -> Response {
    generation(state, request, Wire::Responses).await
}

pub struct Responses;

impl ProtocolAdapter for Responses {
    fn normalize(&self, request: GenerationRequest) -> Result<GenerationRequest, ProxyError> {
        normalize::translate(request)
    }
    fn decode(&self, value: Value) -> Result<GenerationRequest, ProxyError> {
        request::decode(value)
    }

    fn stream_encoder(self: Arc<Self>, request: &GenerationRequest) -> Box<dyn StreamEncoder> {
        Box::new(stream::Encoder::new(request.model.clone()))
    }

    fn encode_event(&self, _event: GenerationEvent) -> Frames {
        Vec::new()
    }

    fn encode_response(&self, output: GenerationOutput) -> Value {
        stream::buffered(output, crate::domain::time::now())
    }

    fn encode_error(&self, error: &ProxyError) -> Value {
        json!({"error": error_details(error)})
    }

    fn encode_stream_error(&self, error: &ProxyError) -> Frames {
        vec![("error".into(), self.encode_error(error))]
    }
}

fn error_details(error: &ProxyError) -> Value {
    let kind = match error.kind {
        FailureKind::InvalidRequest => "invalid_request_error",
        FailureKind::Authentication => "authentication_error",
        FailureKind::Permission => "permission_error",
        FailureKind::RateLimit | FailureKind::Quota { .. } => "rate_limit_error",
        _ => "server_error",
    };
    json!({"type":kind,"code":error.code,"message":error.message,"param":null})
}

pub(super) async fn read_responses(
    request: Request,
    adapter: Arc<dyn ProtocolAdapter>,
    permit: WorkPermit,
    config: Arc<crate::application::request_routing::ConfiguredRequestRoutingPolicy>,
    log: &mut RequestLog,
) -> Result<GenerationRequest, ProxyError> {
    if request
        .headers()
        .get_all("content-encoding")
        .iter()
        .any(|value| {
            !value
                .to_str()
                .is_ok_and(|s| s.eq_ignore_ascii_case("identity"))
        })
    {
        return Err(ProxyError::new(
            415,
            FailureKind::InvalidRequest,
            "Only identity content encoding is supported",
        )
        .with_code("unsupported_content_encoding"));
    }
    if !request
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(ProxyError::new(
            415,
            FailureKind::InvalidRequest,
            "Expected application/json",
        )
        .describe("Expected Content-Type application/json")
        .at("content-type"));
    }
    let bytes = tokio::time::timeout(Duration::from_secs(30), Bytes::from_request(request, &()))
        .await
        .map_err(|_| {
            ProxyError::new(408, FailureKind::InvalidRequest, "Request body timeout")
                .with_code("request_body_timeout")
        })?
        .map_err(|error| body_error(error.status()))?;
    let (model, decoded) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let value = serde_json::from_slice(&bytes).map_err(|_| {
            ProxyError::validation("Expected a valid application/json request body")
        })?;
        let model = log_model(&config, &value);
        Ok::<_, ProxyError>((model, decode_request(adapter.as_ref(), value)))
    })
    .await
    .map_err(|_| ProxyError::protocol("Request decoding task failed"))??;
    log.model = model;
    log.stage = "request_translation";
    decoded
}
