//! OpenAI Responses client boundary. No account or upstream transport selection.
mod request;
mod stream;

use crate::{
    domain::{
        GenerationEvent, GenerationOutput, GenerationRequest,
        error::{FailureKind, ProxyError},
    },
    ports::protocol_adapter::{Frames, ProtocolAdapter, StreamEncoder},
};
use serde_json::{Value, json};
use std::sync::Arc;

pub struct Responses;

impl ProtocolAdapter for Responses {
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

pub(super) fn valid_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}
