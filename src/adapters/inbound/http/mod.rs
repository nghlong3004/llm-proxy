//! Inbound HTTP adapter: parsing, admission, delivery and cancellation ownership.
pub mod anthropic;
pub mod responses;
mod websocket;

const MAX_BODY: usize = 32 * 1024 * 1024;
use crate::{
    application::{Application, WorkPermit},
    domain::{
        GenerationEvent, GenerationRequest, RequestContext,
        accumulator::Accumulator,
        error::{FailureKind, ProxyError},
    },
    logging::RequestLog,
    ports::protocol_adapter::ProtocolAdapter,
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRequest, Request, State, rejection::JsonRejection},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct AppState {
    pub application: Application,
    pub protocol: Arc<dyn ProtocolAdapter>,
    responses: Option<Arc<dyn ProtocolAdapter>>,
    permits: Arc<Semaphore>,
    sockets: Arc<Semaphore>,
}
impl AppState {
    pub fn new(application: Application, protocol: Arc<dyn ProtocolAdapter>) -> Self {
        Self {
            application,
            protocol,
            responses: None,
            permits: Arc::new(Semaphore::new(32)),
            sockets: Arc::new(Semaphore::new(8)),
        }
    }
    pub fn with_responses(mut self, protocol: Arc<dyn ProtocolAdapter>) -> Self {
        self.responses = Some(protocol);
        self
    }
    pub fn shutdown(&self) {
        self.application.shutdown();
    }
}
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/v1/messages", post(messages))
        .route(
            "/v1/responses",
            post(responses_handler).get(websocket::upgrade),
        )
        .route("/v1/messages/count_tokens", post(count_tokens))
        .route("/v1/models", get(models))
        .route("/health", get(health))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wire {
    Messages,
    Responses,
}

impl Wire {
    fn name(self) -> &'static str {
        match self {
            Self::Messages => "anthropic_messages",
            Self::Responses => "openai_responses",
        }
    }

    fn session(self, headers: &axum::http::HeaderMap) -> Option<String> {
        let names: &[&str] = match self {
            Self::Messages => &["x-claude-code-session-id"],
            Self::Responses => &["thread-id", "thread_id", "session-id", "session_id"],
        };
        names.iter().find_map(|&name| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .filter(|id| valid_identifier(id))
                .map(str::to_owned)
        })
    }
}

async fn messages(State(state): State<AppState>, request: Request) -> Response {
    let protocol = state.protocol.clone();
    generation(state, request, protocol, Wire::Messages).await
}

async fn responses_handler(State(state): State<AppState>, request: Request) -> Response {
    let Some(protocol) = state.responses.clone() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    generation(state, request, protocol, Wire::Responses).await
}

fn request_log(id: &str, route: &'static str, headers: &axum::http::HeaderMap) -> RequestLog {
    let mut log = RequestLog::for_route(id.to_owned(), route);
    let product = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_ascii_whitespace().next())
        .and_then(|v| v.split_once('/'));
    let (name, version) = match product {
        Some(("claude-cli" | "claude-code", version)) => ("claude_code", version),
        Some(("codex_exec" | "codex_tui" | "codex_cli_rs" | "codex-cli" | "codex", version)) => {
            ("codex_cli", version)
        }
        _ if headers.contains_key("x-claude-code-session-id") => ("claude_code", ""),
        _ => ("unknown", ""),
    };
    log.client = name;
    if version.len() <= 24
        && version.split('.').count() == 3
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        log.client_version = Some(version.to_owned());
    }
    log
}

fn log_model(config: &crate::config::Config, body: &Value) -> Option<String> {
    let model = body.get("model")?.as_str()?;
    config.diagnostic_model(model).map(str::to_owned)
}

async fn generation(
    state: AppState,
    request: Request,
    protocol: Arc<dyn ProtocolAdapter>,
    wire: Wire,
) -> Response {
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut log = Some(request_log(&request_id, wire.name(), request.headers()));
    let response = match generate_response(
        state,
        request,
        &request_id,
        &mut log,
        protocol.clone(),
        wire,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            if let Some(log) = log.as_mut() {
                log.fail(&error);
            }
            error_response(protocol.as_ref(), error)
        }
    };
    tag_response(response, &request_id)
}

fn tag_response(mut response: Response, request_id: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(request_id) {
        response.headers_mut().insert("x-request-id", value);
    }
    response
}
fn admit(state: &AppState) -> Result<WorkPermit, ProxyError> {
    state
        .permits
        .clone()
        .try_acquire_owned()
        .map(Arc::new)
        .map_err(|_| {
            ProxyError::new(
                503,
                FailureKind::NoAccounts,
                "Proxy concurrency limit reached; retry shortly",
            )
            .describe("Proxy concurrency limit reached. Retry shortly")
        })
}
async fn read_json(state: &AppState, request: Request) -> Result<Value, ProxyError> {
    let Json(value) = tokio::time::timeout(
        Duration::from_secs(30),
        Json::<Value>::from_request(request, state),
    )
    .await
    .map_err(|_| {
        ProxyError::new(408, FailureKind::InvalidRequest, "Request body timeout")
            .with_code("request_body_timeout")
    })?
    .map_err(json_error)?;
    Ok(value)
}
fn retain_admission(response: Response, permit: WorkPermit) -> Response {
    response.map(|body| {
        Body::from_stream(async_stream::stream! {
            let _permit = permit;
            let mut chunks = body.into_data_stream();
            while let Some(chunk) = chunks.next().await {
                yield chunk;
            }
        })
    })
}
async fn generate_response(
    state: AppState,
    request: Request,
    request_id: &str,
    log: &mut Option<RequestLog>,
    adapter: Arc<dyn ProtocolAdapter>,
    wire: Wire,
) -> Result<Response, ProxyError> {
    let trace = log
        .as_mut()
        .ok_or_else(|| ProxyError::protocol("Missing request trace"))?;
    let permit = admit(&state)?;
    trace.stage = "request_body";
    let session_id = wire.session(request.headers());
    let request = if wire == Wire::Responses {
        read_responses(
            request,
            adapter.clone(),
            permit.clone(),
            state.application.config.clone(),
            trace,
        )
        .await?
    } else {
        let body = read_json(&state, request).await?;
        trace.stage = "request_translation";
        trace.model = log_model(&state.application.config, &body);
        decode_request(adapter.as_ref(), body)?
    };
    trace.stage = "generation_preflight";
    let stream = request.stream;
    let mut encoder = stream.then(|| adapter.clone().stream_encoder(&request));
    let context = RequestContext {
        request_id: request_id.to_owned(),
        session_id,
    };
    let mut events = state
        .application
        .generate(request, context, permit.clone())
        .await?;
    trace.stage = "inference";
    let response = if let Some(mut encoder) = encoder.take() {
        let mut initial = None;
        if wire == Wire::Responses {
            // Do not send headers or heartbeats until the same event that commits application
            // recovery can be encoded. Dropping this waiter drops the lazy inference stream.
            loop {
                let event = events.next().await.transpose()?.ok_or_else(|| {
                    ProxyError::protocol("Response ended before streaming started")
                })?;
                if event.commits_generation() {
                    let finished = event.completion().map(|(u, r)| (u.clone(), r.clone()));
                    let frames = encoder.event(event)?;
                    if frames.is_empty() {
                        return Err(ProxyError::protocol("No initial response frame"));
                    }
                    if let Some(log) = log.as_mut() {
                        log.commit();
                    }
                    initial = Some((frames, finished));
                    break;
                }
            }
        }
        let mut log = log
            .take()
            .ok_or_else(|| ProxyError::protocol("Missing request trace"))?;
        let body = async_stream::stream! {
            if let Some((frames, terminal)) = initial {
                let finished = terminal.is_some();
                if let Some((usage, reason)) = terminal { log.finish(&usage, &reason); }
                for (name, value) in frames {
                    yield Ok::<Bytes, Infallible>(sse_frame(&name, &value));
                }
                if finished { return; }
            }
            let period = Duration::from_secs(15);
            let first = if wire == Wire::Messages { Duration::ZERO } else { period };
            let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + first, period);
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let event = tokio::select! {
                    event = events.next() => event,
                    _ = heartbeat.tick() => {
                        if wire == Wire::Responses {
                            yield Ok(Bytes::from_static(b": keepalive\n\n"));
                            continue;
                        }
                        Some(Ok(GenerationEvent::Ping))
                    },
                };
                let encoded = match event {
                    Some(Ok(event)) => {
                        if event.commits_generation() { log.commit(); }
                        let terminal = event.completion().map(|(u, r)| (u.clone(), r.clone()));
                        encoder.event(event).map(|frames| (frames, terminal))
                    }
                    Some(Err(error)) => Err(error),
                    None => Err(ProxyError::protocol("Stream ended without a terminal event")),
                };
                match encoded {
                    Ok((frames, terminal)) => {
                        let finished = terminal.is_some();
                        if let Some((usage, reason)) = terminal { log.finish(&usage, &reason); }
                        for (name, value) in frames { yield Ok(sse_frame(&name, &value)); }
                        if finished { break; }
                    }
                    Err(error) => {
                        log.fail(&error);
                        for (name, value) in encoder.error(&error) {
                            yield Ok(sse_frame(&name, &value));
                        }
                        break;
                    }
                }
            }
        };
        (
            [
                ("content-type", "text/event-stream"),
                ("cache-control", "no-cache"),
                ("x-accel-buffering", "no"),
            ],
            Body::from_stream(body),
        )
            .into_response()
    } else {
        let mut accumulator = Accumulator::default();
        while let Some(event) = events.next().await {
            let event = event?;
            if event.commits_generation()
                && let Some(log) = log.as_mut()
            {
                log.commit();
            }
            if let GenerationEvent::NativeFrame(frame) = event {
                if wire != Wire::Responses {
                    return Err(ProxyError::protocol("Unexpected native response frame"));
                }
                if let Some((usage, reason)) = frame.completion {
                    let mut payload = frame.payload;
                    let response = payload
                        .get_mut("response")
                        .filter(|v| v.is_object())
                        .ok_or_else(|| ProxyError::protocol("Missing native terminal response"))?;
                    let response = response.take();
                    let job_permit = permit.clone();
                    let response = tokio::task::spawn_blocking(move || {
                        let _permit = job_permit;
                        Json(response).into_response()
                    })
                    .await
                    .map_err(|_| ProxyError::protocol("Response encoding failed"))?;
                    if let Some(log) = log.as_mut() {
                        log.finish(&usage, &reason);
                    }
                    return Ok(retain_admission(response, permit));
                }
                continue;
            }
            accumulator.accept(event)?;
        }
        let output = accumulator.finish()?;
        if let Some(log) = log.as_mut() {
            log.finish(&output.usage, &output.reason);
        }
        Json(adapter.encode_response(output)).into_response()
    };
    Ok(retain_admission(response, permit))
}

async fn read_responses(
    request: Request,
    adapter: Arc<dyn ProtocolAdapter>,
    permit: WorkPermit,
    config: Arc<crate::config::Config>,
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

fn sse_frame(name: &str, value: &Value) -> Bytes {
    // JSON string escaping ensures that payload newlines remain inside one SSE data field.
    Bytes::from(format!("event: {name}\ndata: {value}\n\n"))
}

async fn count_tokens(State(state): State<AppState>, request: Request) -> Response {
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut log = request_log(&request_id, "anthropic_count_tokens", request.headers());
    let response = match token_count(&state, request, &mut log).await {
        Ok(count) => {
            log.counted(count);
            Json(json!({"input_tokens":count})).into_response()
        }
        Err(error) => {
            log.fail(&error);
            error_response(state.protocol.as_ref(), error)
        }
    };
    tag_response(response, &request_id)
}
async fn token_count(
    state: &AppState,
    request: Request,
    log: &mut RequestLog,
) -> Result<u64, ProxyError> {
    let permit = admit(state)?;
    log.stage = "request_body";
    let value = read_json(state, request).await?;
    log.stage = "request_translation";
    log.model = log_model(&state.application.config, &value);
    let request = decode_request(state.protocol.as_ref(), value)?;
    log.stage = "token_count";
    state.application.count_tokens(request, permit).await
}

fn decode_request(
    protocol: &dyn ProtocolAdapter,
    value: Value,
) -> Result<GenerationRequest, ProxyError> {
    let purpose = protocol.request_purpose(&value);
    let mut request = protocol.decode(value)?;
    request.purpose = purpose;
    Ok(request)
}
async fn models(State(state): State<AppState>) -> Json<Value> {
    let models = state
        .application
        .config
        .catalog()
        .into_iter()
        .map(|id| json!({ "id": id, "object": "model", "created": 0, "owned_by": "llm-proxy" }))
        .collect::<Vec<_>>();
    Json(json!({ "object": "list", "data": models }))
}
async fn health(State(state): State<AppState>) -> Response {
    match state.application.health().await {
        Ok(status) => Json(status).into_response(),
        Err(error) => error_response(state.protocol.as_ref(), error),
    }
}
fn json_error(error: JsonRejection) -> ProxyError {
    body_error(error.status())
}
fn body_error(status: StatusCode) -> ProxyError {
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        ProxyError::new(
            413,
            FailureKind::InvalidRequest,
            "Request body exceeds 32 MiB",
        )
        .describe("Request body exceeds 32 MiB")
    } else if status == StatusCode::UNSUPPORTED_MEDIA_TYPE {
        ProxyError::invalid("Expected a valid application/json request body")
            .describe("Expected Content-Type application/json")
            .at("content-type")
    } else {
        ProxyError::validation("Expected a valid application/json request body")
    }
}
fn error_response(protocol: &dyn ProtocolAdapter, error: ProxyError) -> Response {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = (status, Json(protocol.encode_error(&error))).into_response();
    if let Some(value) = error
        .retry_after
        .and_then(|seconds| HeaderValue::from_str(&seconds.to_string()).ok())
    {
        response.headers_mut().insert("retry-after", value);
    }
    response
}

fn valid_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}
