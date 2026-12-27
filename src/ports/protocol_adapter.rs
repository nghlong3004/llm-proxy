//! Adapter pattern: translate a client protocol to/from the shared generation contract.
use crate::{
    domain::error::ProxyError,
    domain::{GenerationEvent, GenerationOutput, GenerationRequest, RequestPurpose},
};
use serde_json::Value;
use std::sync::Arc;

pub type Frames = Vec<(String, Value)>;

pub trait StreamEncoder: Send {
    fn event(&mut self, event: GenerationEvent) -> Result<Frames, ProxyError>;
    fn error(&mut self, error: &ProxyError) -> Frames;
}

struct Stateless<P: ?Sized>(Arc<P>);

impl<P: ProtocolAdapter + ?Sized> StreamEncoder for Stateless<P> {
    fn event(&mut self, event: GenerationEvent) -> Result<Frames, ProxyError> {
        Ok(self.0.encode_event(event))
    }

    fn error(&mut self, error: &ProxyError) -> Frames {
        self.0.encode_stream_error(error)
    }
}

pub trait ProtocolAdapter: Send + Sync + 'static {
    fn stream_encoder(self: Arc<Self>, _request: &GenerationRequest) -> Box<dyn StreamEncoder> {
        Box::new(Stateless(self))
    }
    fn request_purpose(&self, _value: &Value) -> RequestPurpose {
        RequestPurpose::Conversation
    }
    /// Convert a native envelope only when the selected provider needs normalized input.
    fn normalize(&self, request: GenerationRequest) -> Result<GenerationRequest, ProxyError> {
        if request.transcript.is_some() {
            return Err(ProxyError::validation(
                "Native request cannot be translated",
            ));
        }
        Ok(request)
    }
    fn decode(&self, value: Value) -> Result<GenerationRequest, ProxyError>;
    fn encode_event(&self, event: GenerationEvent) -> Vec<(String, Value)>;
    fn encode_response(&self, response: GenerationOutput) -> Value;
    fn encode_error(&self, error: &ProxyError) -> Value;
    fn encode_stream_error(&self, error: &ProxyError) -> Vec<(String, Value)>;
}
