//! Public request metadata. Unknown JSON fields never reach a log consumer.
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub event: String,
    #[serde(default)]
    pub request_id: String,
    pub client: Option<String>,
    pub client_version: Option<String>,
    pub route: Option<String>,
    pub provider: Option<String>,
    #[serde(alias = "model")]
    pub requested_model: Option<String>,
    pub actual_model: Option<String>,
    pub account_id: Option<String>,
    #[serde(skip_deserializing)]
    pub account_name: Option<String>,
    pub request_purpose: Option<String>,
    pub endpoint: Option<String>,
    pub transport: Option<String>,
    pub reasoning_effort: Option<String>,
    pub elapsed_ms: Option<u64>,
    pub first_semantic_ms: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub status: Option<u16>,
    pub upstream_status: Option<u16>,
    pub committed: Option<bool>,
    pub websocket_close_code: Option<u16>,
    pub stage: Option<String>,
    pub error: Option<LogError>,
    #[serde(skip_deserializing)]
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LogError {
    pub code: String,
    pub field: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Attempt {
    pub account_id: String,
    #[serde(skip_deserializing)]
    pub account_name: Option<String>,
    pub outcome: String,
    pub kind: Option<String>,
    pub error_code: Option<String>,
    pub upstream_status: Option<u16>,
    pub elapsed_ms: Option<u64>,
    pub selection: Option<u64>,
    pub attempt_dispatches: Option<u64>,
}

/// Intermediate events are joined by request ID before applying filters.
pub enum LogEvent {
    Dispatch {
        request_id: String,
        account_id: String,
        provider: String,
        actual_model: Option<String>,
        endpoint: Option<String>,
        transport: Option<String>,
        reasoning_effort: Option<String>,
        request_purpose: Option<String>,
    },
    Attempt {
        request_id: String,
        provider: String,
        attempt: Attempt,
    },
    Terminal(Box<LogEntry>),
}

#[derive(Default)]
pub struct LogFilter {
    pub since: Option<i64>,
    pub client: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub account: Option<String>,
    pub request_id: Option<String>,
    pub errors: bool,
}
