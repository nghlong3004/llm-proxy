//! Shared Codex authentication, dispatch budgets, recovery and transport.
use super::{
    auth::{AuthClient, RefreshError},
    config::CodexConfig,
    messages::{request, search, stream::Translator},
    quota,
    reasoning::ReasoningSigner,
    responses::{request as native_request, stream::NativeRelay, websocket},
};
use crate::adapters::outbound::http::{Frame, SseDecoder, encode_bounded, read_bounded};
use crate::{
    adapters::outbound::{accounts::Store, token_estimator::LocalTokenEstimator},
    domain::account::{AccountIdentity, Credential},
    domain::error::{FailureKind, ProxyError},
    domain::time::now,
    domain::*,
    ports::llm_provider::{DispatchBudget, Provider},
    ports::request_routing::{RequestRoute, RouteOptions},
    ports::token_estimator::TokenEstimator,
};
use axum::{
    body::Bytes,
    http::{HeaderMap, HeaderValue},
};
use futures_util::{StreamExt, future::BoxFuture};
use serde_json::Value;
use std::{collections::BTreeSet, sync::Arc, time::Duration};
enum InferenceBody {
    Encoded(Bytes),
    Messages(Value),
}

#[derive(Clone)]
pub struct Codex {
    store: Store,
    config: CodexConfig,
    auth: AuthClient,
    http: reqwest::Client,
    signer: ReasoningSigner,
    preparation: Arc<tokio::sync::Semaphore>,
    socket: Option<websocket::Session>,
    log_models: Arc<BTreeSet<String>>,
}
impl Codex {
    pub fn new(store: Store, config: CodexConfig) -> anyhow::Result<Self> {
        Self::with_auth(store, config, AuthClient::new()?)
    }
    /// Supply an OAuth client explicitly for integration tests or another issuer.
    pub fn with_auth(store: Store, config: CodexConfig, auth: AuthClient) -> anyhow::Result<Self> {
        crate::adapters::outbound::http::validate_endpoint(&config.endpoint)?;
        let signer = ReasoningSigner::new(store.reasoning_key()?);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(300))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            store,
            config,
            auth,
            http,
            signer,
            socket: None,
            log_models: Arc::default(),
            preparation: Arc::new(tokio::sync::Semaphore::new(32)),
        })
    }
    /// Only configured models and their derived wire IDs are safe to record.
    pub(crate) fn with_log_models(mut self, models: BTreeSet<String>) -> Self {
        self.log_models = Arc::new(models);
        self
    }

    async fn send(
        &self,
        url: &str,
        body: &InferenceBody,
        headers: HeaderMap,
        budget: &DispatchBudget,
        request_id: &str,
    ) -> Result<reqwest::Response, ProxyError> {
        let request = self.http.post(url).headers(headers);
        let request = match body {
            InferenceBody::Encoded(bytes) => request.body(bytes.clone()),
            InferenceBody::Messages(value) => request.json(value),
        }
        .build()
        .map_err(|_| ProxyError::transport())?;
        budget.spend()?;
        let started = std::time::Instant::now();
        let response = tokio::time::timeout(Duration::from_secs(300), self.http.execute(request))
            .await
            .map_err(|_| {
                ProxyError::transport().describe("Timed out waiting for provider headers")
            })?
            .map_err(|error| {
                let reason = if error.is_timeout() {
                    "Provider connection timed out"
                } else if error.is_connect() {
                    "Could not connect to provider"
                } else {
                    "Failed to send request or receive provider headers"
                };
                ProxyError::transport().describe(reason)
            })?;
        tracing::info!(
            event = "upstream_response_headers",
            request_id,
            provider = "codex",
            dispatch = budget.used(),
            upstream_status = response.status().as_u16(),
            headers_ms = started.elapsed().as_millis() as u64,
        );
        Ok(response)
    }
    async fn start(
        self,
        request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
        budget: DispatchBudget,
    ) -> Result<EventStream, ProxyError> {
        self.validate_request(&request, &route)?;
        if account.provider != "codex" {
            return Err(ProxyError::invalid("Codex requires a Codex account"));
        }
        let RouteOptions::Codex(options) = &route.options else {
            return Err(ProxyError::invalid("Codex requires Codex route options")
                .with_code("invalid_request_route"));
        };
        let preparation = self.preparation.clone().try_acquire_owned().map_err(|_| {
            ProxyError::new(
                503,
                FailureKind::Upstream,
                "Token preparation capacity reached",
            )
            .with_code("token_preparation_capacity")
        })?;
        let count_request = request.clone();
        let native_route = route.clone();
        let selected = account.clone();
        let signer = self.signer.clone();
        let session = context.session_id.clone();
        let (estimated, prepared_native) = tokio::task::spawn_blocking(move || {
            // Provider futures may be dropped while an uncancellable blocking job runs.
            let _permit = preparation;
            // Native usage comes from the backend; the Anthropic lane retains its local estimate.
            let estimated = if count_request.transcript.is_none() {
                LocalTokenEstimator.estimate(&count_request)
            } else {
                0
            };
            let native = count_request
                .transcript
                .as_ref()
                .map(|native| {
                    let value = native_request::prepare(
                        &count_request,
                        &native_route,
                        &selected.id,
                        &selected.generation,
                        &signer,
                        session.as_deref(),
                    )?;
                    let effort = value
                        .pointer("/reasoning/effort")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let encoded = encode_bounded(&value, 32 * 1024 * 1024).ok_or_else(|| {
                        ProxyError::new(
                            413,
                            FailureKind::InvalidRequest,
                            "Encoded upstream request exceeds 32 MiB",
                        )
                    })?;
                    Ok::<_, ProxyError>((
                        Bytes::from(encoded),
                        effort,
                        native_request::uses_lite(native),
                    ))
                })
                .transpose()?;
            Ok::<_, ProxyError>((estimated, native))
        })
        .await
        .map_err(|_| ProxyError::protocol("Request preparation failed"))??;
        // Validate the selected login after async preparation, before any upstream dispatch.
        let mut credential = self
            .auth
            .refresh_for_generation(&self.store, &account.id, &account.generation, None)
            .await
            .map_err(auth_error)?;
        if credential.generation != account.generation {
            return Err(account_changed());
        }
        let native = request.transcript.as_ref();
        let query = if native.is_none() {
            search::query(&request)
        } else {
            None
        };
        let (body, actual_model, lite, effort) =
            if let Some((bytes, effort, mut lite)) = prepared_native {
                // Incremental turns usually contain only the tool output. The
                // upstream protocol was selected during the socket handshake.
                if let Some(session) = &self.socket
                    && let Some(previous) = native
                        .and_then(|n| n.body.get("previous_response_id"))
                        .and_then(Value::as_str)
                {
                    lite = session.continuation_lite(previous).await?;
                }
                (
                    InferenceBody::Encoded(bytes),
                    route.model.clone(),
                    lite,
                    effort,
                )
            } else {
                let value = if let Some(query) = &query {
                    search::request_body(
                        &request,
                        &options.search_model,
                        context.session_id.as_deref(),
                        query,
                    )
                } else {
                    request::translate(
                        &request,
                        &route,
                        &account.id,
                        &credential.generation,
                        &self.signer,
                        context.session_id.as_deref(),
                    )?
                };
                let model = value
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or(&route.model)
                    .to_owned();
                let effort = value
                    .pointer("/reasoning/effort")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                (InferenceBody::Messages(value), model, false, effort)
            };
        let url = if query.is_some() {
            format!(
                "{}/alpha/search",
                self.config
                    .endpoint
                    .trim_end_matches('/')
                    .strip_suffix("/responses")
                    .unwrap_or(self.config.endpoint.trim_end_matches('/'))
            )
        } else {
            self.config.endpoint.clone()
        };
        tracing::info!(
            request_id = %context.request_id,
            account_id = %account.id,
            provider = "codex",
            actual_model = self.log_models.get(&actual_model).map(String::as_str),
            endpoint = if query.is_some() { "search" } else { "responses" },
            request_purpose = request.purpose.as_str(),
            reasoning_effort = effort.as_deref().filter(|s| s.parse::<ReasoningEffort>().is_ok()),
            transport = if self.socket.is_some() { "websocket" } else { "http" },
            responses_lite = lite,
            event = "upstream_attempt"
        );
        let upstream_headers = |credential: &Credential| {
            let mut headers = headers(credential, &context, lite, query.is_some())?;
            if native.is_some() {
                // Derive ordinary identity headers from the same validated hint as affinity.
                // Raw turn metadata and unsupported capability advertisements stay local.
                headers.remove("x-codex-beta-features");
                if let Some(thread) = headers.get("session-id").cloned() {
                    headers.insert("thread-id", thread);
                }
            }
            Ok::<_, ProxyError>(headers)
        };
        enum Upstream {
            Http(reqwest::Response),
            Socket(Box<websocket::Connection>),
        }
        let connect = async |credential: &Credential| {
            let headers = upstream_headers(credential)?;
            if let Some(session) = &self.socket {
                let binding = websocket::Binding {
                    account: account.id.clone(),
                    generation: account.generation.clone(),
                    model: actual_model.clone(),
                    requested_model: request.model.clone(),
                    lite,
                };
                let previous = native
                    .and_then(|n| n.body.get("previous_response_id"))
                    .and_then(Value::as_str);
                let connection = session
                    .checkout(&url, headers, binding, previous, &context.request_id)
                    .await?;
                return Ok(Upstream::Socket(Box::new(connection)));
            }
            let response = self
                .send(&url, &body, headers, &budget, &context.request_id)
                .await?;
            if response.status().as_u16() == 401 {
                return Err(
                    quota::classify(401, &Value::Null, response.headers(), now())
                        .unwrap_or_else(|| ProxyError::protocol("Unexpected credential rejection")),
                );
            }
            Ok(Upstream::Http(response))
        };
        let rejected =
            |result: &Result<Upstream, ProxyError>| result.as_ref().is_err_and(|e| e.status == 401);
        let mut upstream = connect(&credential).await;
        if rejected(&upstream) {
            // Only retry definite HTTP rejection, never a submitted WebSocket frame.
            budget.check_available()?;
            tracing::debug!(request_id = %context.request_id, event = "refresh_wait_after_401");
            credential = self
                .auth
                .refresh_for_generation(
                    &self.store,
                    &account.id,
                    &account.generation,
                    Some(&credential.access_token),
                )
                .await
                .map_err(auth_error)?;
            if credential.generation != account.generation {
                return Err(account_changed());
            }
            upstream = connect(&credential).await;
            if rejected(&upstream) {
                let store = self.store.clone();
                let id = account.id.clone();
                let generation = credential.generation.clone();
                tokio::task::spawn_blocking(move || store.mark_needs_login(&id, &generation))
                    .await
                    .map_err(|_| ProxyError::storage())?
                    .map_err(|_| ProxyError::storage())?;
            }
        }
        let relay = || {
            NativeRelay::new(
                request.model.clone(),
                actual_model.clone(),
                account.id.clone(),
                account.generation.clone(),
                self.signer.clone(),
                estimated,
                native.is_some_and(native_request::encrypted_reasoning),
            )
        };
        let response = match upstream? {
            Upstream::Socket(connection) => {
                let (Some(session), InferenceBody::Encoded(bytes)) = (self.socket.clone(), body)
                else {
                    return Err(ProxyError::protocol("WebSocket requires native Responses"));
                };
                return session
                    .submit(*connection, bytes, relay(), budget, self.preparation)
                    .await;
            }
            Upstream::Http(response) => response,
        };
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        if status >= 400 {
            let bytes = read_bounded(response, 1024 * 1024).await?;
            let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Err(quota::classify(status, &value, &response_headers, now())
                .unwrap_or_else(|| ProxyError::protocol("Unexpected upstream error response")));
        }
        if let Some(query) = query {
            let bytes = read_bounded(response, 8 * 1024 * 1024).await?;
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|_| ProxyError::protocol("Invalid search response JSON"))?;
            if let Some(error) = quota::classify(status, &value, &response_headers, now()) {
                return Err(error);
            }
            let events = search::events(value, &request, &query, estimated)?;
            return Ok(futures_util::stream::iter(events.into_iter().map(Ok)).boxed());
        }
        enum Translation {
            Messages(Translator),
            Native(NativeRelay),
        }
        let mut translator = if native.is_some() {
            Translation::Native(relay())
        } else {
            Translation::Messages(Translator::new(
                request.model.clone(),
                actual_model,
                account.id,
                credential.generation,
                self.signer,
                estimated,
            ))
        };
        let finished = |translator: &Translation| match translator {
            Translation::Messages(translator) => translator.finished(),
            Translation::Native(translator) => translator.finished(),
        };
        let preparation = self.preparation;
        let mut first_byte = true;
        let body_wait_started = std::time::Instant::now();
        let request_id = context.request_id;
        let mut decoder = SseDecoder::default();
        let mut stream = response.bytes_stream();
        Ok(async_stream::try_stream! {
            while let Some(chunk) = tokio::time::timeout(Duration::from_secs(300), stream.next())
                .await.map_err(|_| ProxyError::transport().describe("Provider stream idle timeout"))?
            {
                let chunk = chunk.map_err(|_| ProxyError::transport().describe("Provider stream interrupted"))?;
                if first_byte && !chunk.is_empty() {
                    first_byte = false;
                    tracing::debug!(
                        request_id,
                        body_first_byte_after_headers_ms = body_wait_started.elapsed().as_millis() as u64,
                        event = "upstream_body_started"
                    );
                }
                let mut bytes = chunk.as_ref();
                while let Some(frame) = decoder.next_frame(&mut bytes)? {
                    let Frame::Json(event) = frame else { continue };
                    let events = match translator {
                        Translation::Messages(ref mut messages) => {
                            if let Some(error) = quota::classify(status, &event, &response_headers, now()) {
                                Err(error)?;
                            }
                            messages.accept(&event)?
                        }
                        Translation::Native(mut relay) if matches!(event["type"].as_str(),
                            Some("response.output_item.done" | "response.completed" | "response.incomplete")) => {
                            // Signatures and terminal snapshots can be
                            // multi-MiB. Keep the job bounded even if the stream is dropped.
                            let permit = preparation.clone().acquire_owned().await
                                .map_err(|_| ProxyError::protocol("Response processing closed"))?;
                            let headers = response_headers.clone();
                            let (relay, events) = tokio::task::spawn_blocking(move || {
                                let _permit = permit;
                                let events = relay.accept_with_headers(event, &headers);
                                (relay, events)
                            }).await.map_err(|_| ProxyError::protocol("Response processing failed"))?;
                            translator = Translation::Native(relay);
                            events?
                        }
                        Translation::Native(ref mut relay) => {
                            relay.accept_with_headers(event, &response_headers)?
                        }
                    };
                    for event in events { yield event; }
                    if finished(&translator) { break; }
                }
                if finished(&translator) { break; }
            }
            if !finished(&translator) {
                decoder.finish()?;
                Err(ProxyError::protocol("Codex stream ended without a completion event"))?;
            }
        }
        .boxed())
    }
}
impl Provider for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }
    fn websocket_session(&self) -> Option<Arc<dyn Provider>> {
        Some(Arc::new(Self {
            socket: Some(websocket::Session::default()),
            ..self.clone()
        }))
    }
    fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.auth.shutdown())
    }
    fn validate_request(
        &self,
        _request: &GenerationRequest,
        route: &RequestRoute,
    ) -> Result<(), ProxyError> {
        if route.provider != "codex" || !matches!(route.options, RouteOptions::Codex(_)) {
            return Err(ProxyError::invalid("Codex route provider/options mismatch")
                .with_code("invalid_request_route"));
        }
        Ok(())
    }
    fn generate(
        &self,
        request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        self.generate_budgeted(request, route, account, context, DispatchBudget::default())
    }

    fn generate_budgeted(
        &self,
        request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
        budget: DispatchBudget,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        let this = self.clone();
        Box::pin(async move { this.start(request, route, account, context, budget).await })
    }
}
fn auth_error(error: RefreshError) -> ProxyError {
    match error {
        RefreshError::AccountChanged => account_changed(),
        RefreshError::Storage(_) => ProxyError::storage(),
        RefreshError::Revoked => ProxyError::new(
            401,
            FailureKind::Authentication,
            "Account session revoked; sign in again",
        ),
        RefreshError::Other(_) => ProxyError::new(
            502,
            FailureKind::Transport,
            "Unable to renew the account session; no request was replayed",
        ),
    }
}
fn account_changed() -> ProxyError {
    ProxyError::new(
        409,
        FailureKind::AccountChanged,
        "Account changed before dispatch; reselect its current generation",
    )
}
pub fn headers(
    credential: &Credential,
    context: &RequestContext,
    lite: bool,
    search: bool,
) -> Result<HeaderMap, ProxyError> {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("content-type", "application/json".to_owned()),
        (
            "accept",
            if search {
                "application/json"
            } else {
                "text/event-stream"
            }
            .into(),
        ),
        (
            "authorization",
            format!("Bearer {}", credential.access_token),
        ),
        ("chatgpt-account-id", credential.account_id.clone()),
        (
            "originator",
            if lite || search {
                "codex_cli_rs"
            } else {
                "llm-proxy"
            }
            .into(),
        ),
        ("openai-beta", "responses=experimental".into()),
        ("x-codex-beta-features", "remote_compaction_v2".into()),
        (
            "user-agent",
            if lite || search {
                "codex_cli_rs".into()
            } else {
                format!("llm-proxy/{}", env!("CARGO_PKG_VERSION"))
            },
        ),
    ] {
        let mut value = HeaderValue::from_str(&value)
            .map_err(|_| ProxyError::invalid("Invalid upstream header value"))?;
        if name == "authorization" {
            value.set_sensitive(true);
        }
        headers.insert(name, value);
    }
    if lite {
        headers.insert(
            "x-openai-internal-codex-responses-lite",
            HeaderValue::from_static("true"),
        );
    }
    if let Some(session) = &context.session_id {
        headers.insert(
            "x-codex-window-id",
            HeaderValue::from_str(&format!("{session}:0"))
                .map_err(|_| ProxyError::invalid("Invalid session ID"))?,
        );
        for name in ["session-id", "x-client-request-id"] {
            headers.insert(
                name,
                HeaderValue::from_str(session)
                    .map_err(|_| ProxyError::invalid("Invalid session ID"))?,
            );
        }
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::protocol_adapter::ProtocolAdapter;

    fn fixture() -> (tempfile::TempDir, Codex, AccountIdentity) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let account = store
            .login(
                "synthetic",
                Credential {
                    access_token: "synthetic-access".into(),
                    refresh_token: "synthetic-refresh".into(),
                    id_token: None,
                    expires_at: u64::MAX,
                    subject: "synthetic-subject".into(),
                    account_id: "synthetic-workspace".into(),
                    generation: String::new(),
                },
            )
            .unwrap();
        let config = CodexConfig {
            endpoint: "http://127.0.0.1:1/responses".into(),
            ..Default::default()
        };
        let auth = AuthClient::with_issuer("http://127.0.0.1:1".into()).unwrap();
        (
            directory,
            Codex::with_auth(store, config, auth).unwrap(),
            account.identity(),
        )
    }
    fn request() -> Arc<GenerationRequest> {
        Arc::new(
            crate::adapters::inbound::http::anthropic::Messages
                .decode(serde_json::json!({
                    "model": "sonnet", "messages": [{"role":"user", "content":"synthetic"}],
                }))
                .unwrap(),
        )
    }
    fn context() -> RequestContext {
        RequestContext {
            request_id: "synthetic".into(),
            session_id: None,
        }
    }
    #[tokio::test]
    async fn provider_preparation_capacity_rejects_without_network_dispatch() {
        let (_directory, provider, account) = fixture();
        let _held = provider
            .preparation
            .clone()
            .acquire_many_owned(32)
            .await
            .unwrap();
        let result = provider
            .clone()
            .generate(
                request(),
                Arc::new((super::super::models::RULES.resolve)("gpt-5.5", None)),
                account,
                context(),
            )
            .await;
        assert!(matches!(result, Err(error) if error.code == "token_preparation_capacity"));
    }
    #[test]
    fn cancelled_provider_keeps_capacity_until_preparation_finishes() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (_directory, provider, account) = fixture();
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
            started_rx.await.unwrap();
            let mut pending = Box::pin(provider.clone().generate(
                request(),
                Arc::new((super::super::models::RULES.resolve)("gpt-5.5", None)),
                account,
                context(),
            ));
            assert!(futures_util::poll!(pending.as_mut()).is_pending());
            drop(pending);
            let retained = provider.preparation.available_permits();
            release_tx.send(()).unwrap();
            blocker.await.unwrap();
            assert_eq!(retained, 31);
            tokio::time::timeout(Duration::from_secs(10), async {
                while provider.preparation.available_permits() != 32 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
        });
    }
}
