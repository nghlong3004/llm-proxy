//! Stateless Chat Completions transport. One private credential per registered instance.
mod config;
mod image;
mod metadata;
mod request;
mod response;
mod tokenize;

use super::http::{Frame, SseDecoder, encode_bounded, read_bounded};
use super::token_estimator::LocalTokenEstimator;
use crate::ports::token_estimator::TokenEstimator;
use crate::{
    domain::{
        error::{FailureKind, ProxyError},
        *,
    },
    ports::{
        llm_provider::{Authentication, DispatchBudget, Provider},
        request_routing::RequestRoute,
    },
};
use config::Options;
pub use config::Settings;
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    endpoint: String,
    authorization: HeaderValue,
    options: Arc<Options>,
    log_models: Arc<std::collections::BTreeSet<String>>,
}

impl Client {
    pub fn new(settings: Settings) -> anyhow::Result<Self> {
        Ok(Self {
            authorization: settings.authorization()?,
            endpoint: format!(
                "{}/chat/completions",
                settings.base_url.trim_end_matches('/')
            ),
            options: Arc::new(settings.options),
            log_models: Arc::new(settings.models.into_values().collect()),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(300))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()?,
        })
    }
}

impl Provider for Client {
    fn name(&self) -> &'static str {
        "openai_compatible"
    }
    fn authentication(&self) -> Authentication {
        Authentication::ApiKey
    }
    fn websocket_session(&self) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(self.clone()))
    }

    fn count_prompt(
        &self,
        request: Arc<GenerationRequest>,
        model: String,
        permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    ) -> futures_util::future::BoxFuture<'_, Result<Option<u64>, ProxyError>> {
        Box::pin(self.tokenize(request, model, permit))
    }
    fn generate_with_key(
        &self,
        request: GenerationRequest,
        route: Arc<RequestRoute>,
        request_id: String,
        ordered: bool,
        budget: DispatchBudget,
        permit: Arc<tokio::sync::OwnedSemaphorePermit>,
    ) -> EventStream {
        let client = self.clone();
        Box::pin(async_stream::try_stream! {
            let streaming = request.stream;
            let model = request.model.clone();
            let purpose = request.purpose;
            let options = client.options.clone();
            let destination = route.clone();
            let job = permit.clone();
            let translation_id = request_id.clone();
            let (body, estimate, effort, namespaces) = tokio::task::spawn_blocking(move || {
                let _permit = job;
                let translated = request::translate(&request, &destination.model, &options);
                let estimate = (!ordered).then(|| LocalTokenEstimator.estimate(&request));
                metadata::record(
                    &translation_id,
                    &request,
                    translated.as_ref().ok(),
                    options.single_system_message,
                    estimate,
                );
                // Release the normalized history before allocating the encoded body.
                drop(request);
                let request::Translation { body: mut value, namespaces, .. } = translated?;
                if streaming && options.stream_usage.unwrap_or(!ordered) {
                    value["stream_options"] = serde_json::json!({"include_usage": true});
                }
                let effort = value["reasoning_effort"].as_str()
                    .and_then(|level| level.parse::<ReasoningEffort>().ok());
                let body = encode_bounded(&value, MAX_REQUEST_BYTES)
                    .ok_or_else(|| ProxyError::invalid("Chat request exceeds 32 MiB"))?;
                let estimate = estimate.unwrap_or_default();
                Ok::<_, ProxyError>((body, estimate, effort, namespaces))
            }).await.map_err(|_| ProxyError::protocol("Request preparation failed"))??;
            let send = client.http.post(client.endpoint)
                .header(AUTHORIZATION, client.authorization)
                .header(CONTENT_TYPE, "application/json")
                .body(body);
            budget.spend()?;
            tracing::info!(
                %request_id,
                provider = %route.provider,
                actual_model = client.log_models.get(&route.model).map(String::as_str),
                endpoint = "chat_completions",
                request_purpose = purpose.as_str(),
                reasoning_effort = effort.map(ReasoningEffort::as_str),
                transport = "http",
                event = "upstream_attempt"
            );
            let response = send.send().await.map_err(|_| ProxyError::transport())?;
            let response = if response.status().is_success() {
                Ok(response)
            } else {
                Err(http_error(response, client.options.single_system_message).await)
            }?;
            let mut translator = response::Translator::new(
                ordered, client.options.reasoning_content, estimate, namespaces,
            );
            if streaming {
                let mut decoder = SseDecoder::default();
                let mut chunks = response.bytes_stream();
                yield translator.start(model);
                'frames: loop {
                    let chunk = chunks.next().await
                        .ok_or_else(|| ProxyError::protocol("Chat stream ended before [DONE]"))?
                        .map_err(|_| ProxyError::transport())?;
                    let mut bytes = chunk.as_ref();
                    while let Some(frame) = decoder.next_frame(&mut bytes)? {
                        match frame {
                            Frame::Done => break 'frames,
                            Frame::Json(value) => {
                                for event in translator.accept(value, true)? {
                                    yield event;
                                }
                            }
                        }
                    }
                }
            } else {
                let body = read_bounded(response, MAX_GENERATED_BYTES).await?;
                let job = permit.clone();
                let (state, events) = tokio::task::spawn_blocking(move || {
                    let _permit = job;
                    let value = serde_json::from_slice(&body)
                        .map_err(|_| ProxyError::protocol("Invalid Chat response JSON"))?;
                    let events = translator.accept(value, false)?;
                    Ok::<_, ProxyError>((translator, events))
                }).await.map_err(|_| ProxyError::protocol("Response decoding failed"))??;
                translator = state;
                yield translator.start(model);
                for event in events {
                    yield event;
                }
            }
            let reported = translator.reported_usage.is_some();
            let events = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                translator.finish()
            }).await.map_err(|_| ProxyError::protocol("Response validation failed"))??;
            if !ordered && let Some(GenerationEvent::Finish { usage, .. }) = events.last() {
                tracing::info!(
                    event = "chat_token_usage",
                    %request_id,
                    token_source = if reported { "upstream" } else { "local_estimate" },
                    estimated_input_tokens = estimate,
                    reported_input_tokens = reported.then_some(usage.input),
                    output_tokens = usage.output,
                    usage_reported = reported,
                );
            }
            for event in events {
                yield event;
            }
        })
    }
}

fn status_error(status: u16) -> ProxyError {
    let kind = match status {
        400 | 422 => FailureKind::InvalidRequest,
        401 => FailureKind::Authentication,
        403 => FailureKind::Permission,
        429 => FailureKind::RateLimit,
        _ => FailureKind::Upstream,
    };
    let mut error = ProxyError::new(
        if status < 400 { 502 } else { status },
        kind,
        format!("Chat Completions upstream returned HTTP {status}"),
    );
    error.upstream_status = Some(status);
    error
}

async fn http_error(response: reqwest::Response, single_system_message: bool) -> ProxyError {
    let status = response.status().as_u16();
    let mut error = status_error(status);
    // Validation bodies can echo prompts and tool arguments. Only report a
    // recognized constraint, and retain the HTTP status if reading fails.
    if matches!(status, 400 | 422)
        && !single_system_message
        && let Ok(Ok(body)) =
            tokio::time::timeout(Duration::from_secs(1), read_bounded(response, 16 * 1024)).await
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body)
        && [
            "/detail/reason",
            "/detail/message",
            "/error/message",
            "/detail",
            "/message",
        ]
        .iter()
        .filter_map(|path| value.pointer(path)?.as_str())
        .any(|text| {
            text.to_ascii_lowercase()
                .contains("system message must be at the beginning")
        })
    {
        const HINT: &str = "Upstream requires a leading system message. Enable single_system_message in the provider options";
        error.message = HINT.into();
        error.upstream_parameter = Some("messages");
        error = error.describe(HINT).with_code("system_message_position");
    }
    error
}
