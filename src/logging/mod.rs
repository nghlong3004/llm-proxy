//! Bounded metadata logging. Never attach request bodies or credential values.
mod format;
mod rotation;
pub use rotation::RotatingFile;

use crate::domain::{
    StopReason, Usage,
    error::{FailureKind, ProxyError},
};
use anyhow::{Context, Result};
use std::{
    io::{self, Write},
    path::Path,
    time::Instant,
};
use tracing_appender::non_blocking::{NonBlockingBuilder, WorkerGuard};

/// File I/O runs on tracing-appender's worker; the guard flushes on shutdown.
pub fn initialize(state_dir: &Path, level: &str) -> Result<WorkerGuard> {
    let level: tracing::level_filters::LevelFilter = level.parse().context("Invalid log_level")?;
    let writer = RotatingFile::new(&state_dir.join("logs"), 10 * 1024 * 1024)?;
    let (writer, guard) = NonBlockingBuilder::default()
        .buffered_lines_limit(1024)
        .lossy(true)
        .thread_name("proxy-log-writer")
        .finish(ConsoleAndFile(writer));
    tracing_subscriber::fmt()
        .with_ansi(false)
        .event_format(format::JsonLog)
        .with_env_filter(format!("off,llm_proxy={level}"))
        .with_writer(writer)
        .try_init()
        .map_err(|_| anyhow::anyhow!("Cannot initialize proxy logging"))?;
    Ok(guard)
}

// Both sinks run on the background worker, including stderr when redirected to disk.
struct ConsoleAndFile(RotatingFile);
impl Write for ConsoleAndFile {
    fn write(&mut self, record: &[u8]) -> io::Result<usize> {
        let file_result = self.0.write_all(record);
        let console_result = std::io::stderr().write_all(record);
        file_result?;
        console_result?;
        Ok(record.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        std::io::stderr().flush()?;
        self.0.flush()
    }
}

pub(crate) struct RequestLog {
    pub id: String,
    started: Instant,
    finished: bool,
    route: &'static str,
    first_semantic_ms: Option<u64>,
    pub client: &'static str,
    pub client_version: Option<String>,
    pub model: Option<String>,
    pub stage: &'static str,
}

impl RequestLog {
    pub fn for_route(id: String, route: &'static str) -> Self {
        Self {
            id,
            started: Instant::now(),
            finished: false,
            route,
            first_semantic_ms: None,
            client: "unknown",
            client_version: None,
            model: None,
            stage: "admission",
        }
    }

    pub fn commit(&mut self) {
        self.first_semantic_ms
            .get_or_insert_with(|| self.started.elapsed().as_millis() as u64);
    }

    pub fn finish(&mut self, usage: &Usage, reason: &StopReason) {
        if self.finished {
            return;
        }
        self.finished = true;
        tracing::info!(
            request_id = %self.id,
            route = self.route,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            first_semantic_ms = self.first_semantic_ms,
            committed = self.first_semantic_ms.is_some(),
            client = self.client,
            client_version = self.client_version.as_deref(),
            model = self.model.as_deref(),
            input_tokens = usage.input,
            output_tokens = usage.output,
            cached_tokens = usage.cached,
            reasoning_tokens = usage.reasoning,
            event = if reason.incomplete() { "request_incomplete" } else { "request_completed" }
        );
    }

    pub fn warmed(&mut self) {
        self.finished = true;
        tracing::info!(
            request_id = %self.id,
            route = self.route,
            client = self.client,
            client_version = self.client_version.as_deref(),
            model = self.model.as_deref(),
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            event = "websocket_warmup"
        );
    }

    pub fn counted(&mut self, tokens: u64) {
        self.finished = true;
        tracing::info!(
            request_id = %self.id,
            route = self.route,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            input_tokens = tokens,
            event = "request_completed"
        );
    }

    pub fn fail(&mut self, error: &ProxyError) {
        if self.finished {
            return;
        }
        self.finished = true;
        let detail = error.diagnostic.as_deref();
        let stage = match (error.upstream_status, error.code) {
            (Some(_), _) => "upstream_response",
            (_, "unknown_model") => "model_routing",
            (_, "upstream_transport_error") => "upstream_transport",
            _ => self.stage,
        };
        let validation =
            error.kind == FailureKind::InvalidRequest && error.upstream_status.is_none();
        let message = detail
            .map(|d| d.message)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| failure_message(error));
        let field = detail
            .map(|d| d.field.as_str())
            .filter(|s| !s.is_empty())
            .or(error.upstream_parameter)
            .or_else(|| (error.code == "unknown_model").then_some("model"));
        tracing::warn!(
            request_id = %self.id,
            route = self.route,
            client = self.client,
            client_version = self.client_version.as_deref(),
            model = self.model.as_deref(),
            stage,
            first_semantic_ms = self.first_semantic_ms,
            committed = self.first_semantic_ms.is_some(),
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            kind = ?error.kind,
            error_code = error.code,
            error_message = message,
            error_field = field,
            error_received = detail.and_then(|d| d.received),
            error_supported = detail.filter(|d| !d.supported.is_empty()).map(|d| d.supported.join(",")),
            status = error.status,
            retry_after = error.retry_after,
            upstream_status = error.upstream_status,
            upstream_parameter = error.upstream_parameter,
            event = if validation { "request_validation_failed" } else { "request_failed" }
        );
    }
}

// Never log ProxyError.message, even for unclassified client or upstream errors.
fn failure_message(error: &ProxyError) -> &'static str {
    match error.code {
        "unknown_model" => return "Unknown model. Check [aliases] and GET /v1/models",
        "token_preparation_capacity" => return "Provider request preparation is at capacity",
        "inference_dispatch_limit" => return "Inference dispatch limit reached",
        "account_selection_limit" => return "Account selection limit reached",
        "request_body_timeout" => return "Request body upload timed out",
        "unsupported_content_encoding" => return "Only identity content encoding is supported",
        "recovery_deadline_exceeded" => return "Inference exceeded the pre-output deadline",
        "proxy_shutting_down" => return "Proxy is shutting down",
        _ => {}
    }
    match error.kind {
        FailureKind::InvalidRequest => "Request failed validation",
        FailureKind::NoAccounts => "No eligible account. Check llm-proxy accounts status",
        FailureKind::Authentication => "Provider rejected the account credentials",
        FailureKind::AccountChanged => "Account changed during request preparation",
        FailureKind::Quota { .. } => "Subscription quota exhausted",
        FailureKind::RateLimit => "Provider rate limit reached",
        FailureKind::Permission => "Provider denied access to this model or operation",
        FailureKind::Upstream => match error.upstream_status {
            Some(504) => "Provider gateway timed out waiting for the origin server",
            Some(520) => "Provider gateway received an unexpected origin response",
            _ => "Provider returned an error",
        },
        FailureKind::Transport => "Provider connection failed",
        FailureKind::Protocol => "Could not process the provider response",
        FailureKind::Storage => "Cannot access account storage",
    }
}

impl Drop for RequestLog {
    fn drop(&mut self) {
        if !self.finished {
            tracing::info!(
                request_id = %self.id,
                route = self.route,
                first_semantic_ms = self.first_semantic_ms,
                committed = self.first_semantic_ms.is_some(),
                elapsed_ms = self.started.elapsed().as_millis() as u64,
                event = "request_cancelled"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn request_logs_contain_metadata_and_one_terminal_event_without_error_payloads() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer = Capture(bytes.clone());
        let subscriber = tracing_subscriber::fmt()
            .event_format(format::JsonLog)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let mut completed = RequestLog::for_route("completed-id".into(), "test");
            completed.finish(
                &Usage {
                    input: 9,
                    output: 3,
                    ..Default::default()
                },
                &StopReason::EndTurn,
            );
            let mut failed = RequestLog::for_route("failed-id".into(), "test");
            failed.fail(&ProxyError::invalid("PROMPT_TOKEN_REASONING_SECRET"));
            let _cancelled = RequestLog::for_route("cancelled-id".into(), "test");
            let error = crate::adapters::outbound::codex::quota::classify(
                422,
                &serde_json::json!({"error": {
                    "code":"invalid_function_parameters",
                    "param":"tools[0].PROMPT_TOKEN_REASONING_SECRET",
                    "message":"PROMPT_TOKEN_REASONING_SECRET"
                }}),
                &Default::default(),
                0,
            )
            .unwrap();
            let mut upstream = RequestLog::for_route("provider-id".into(), "test");
            upstream.fail(&error);
            upstream.fail(&error);
        });
        let text = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(!text.contains("PROMPT_TOKEN_REASONING_SECRET"));
        let values: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(values.len(), 4);
        assert_eq!(values[0]["fields"]["event"], "request_completed");
        assert_eq!(values[0]["fields"]["output_tokens"], 3);
        assert_eq!(values[1]["event"], "request_validation_failed");
        assert_eq!(values[1]["kind"], "InvalidRequest");
        assert_eq!(values[1]["error"]["code"], "invalid_request");
        assert_eq!(values[2]["event"], "request_failed");
        assert_eq!(values[2]["status"], 400);
        assert_eq!(values[2]["upstream_status"], 422);
        assert_eq!(values[2]["stage"], "upstream_response");
        assert_eq!(values[2]["error"]["field"], "tools");
        assert_eq!(values[2]["error"]["code"], "upstream_invalid_tool_schema");
        assert_eq!(values[3]["fields"]["event"], "request_cancelled");
    }
}
