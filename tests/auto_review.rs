//! Client-side review routing uses the same Provider contract as conversation generation.
mod support;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use futures_util::{StreamExt, future::BoxFuture};
use http_body_util::BodyExt;
use llm_proxy::{
    adapters::inbound::http::anthropic::Messages,
    adapters::inbound::http::{AppState, router},
    adapters::outbound::accounts::Store,
    config::{AutoReviewConfig, Config},
    domain::account::Credential,
    domain::{error::ProxyError, *},
    ports::llm_provider::{Provider, ProviderRegistry},
    ports::protocol_adapter::ProtocolAdapter,
    ports::request_routing::{RequestRoute, RequestRoutingPolicy},
};
use llm_proxy::{domain::account::AccountIdentity, ports::request_routing::RouteOptions};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const PREFIX: &str = "You are a security monitor for autonomous AI coding agents.";
struct Seen {
    provider: &'static str,
    model: String,
    purpose: RequestPurpose,
    session: Option<String>,
    route: Arc<RequestRoute>,
    client_model: String,
}
struct RecordingProvider {
    name: &'static str,
    seen: Arc<Mutex<Vec<Seen>>>,
}
impl Provider for RecordingProvider {
    fn name(&self) -> &'static str {
        self.name
    }
    fn generate(
        &self,
        request: Arc<GenerationRequest>,
        route: Arc<llm_proxy::ports::request_routing::RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        assert_eq!(account.provider, self.name);
        self.seen.lock().unwrap().push(Seen {
            provider: self.name,
            model: route.model.clone(),
            purpose: request.purpose,
            session: context.session_id,
            route,
            client_model: request.model.clone(),
        });
        Box::pin(async move {
            Ok(futures_util::stream::iter(vec![
                Ok(GenerationEvent::Start {
                    id: "synthetic-id".into(),
                    model: request.model.clone(),
                    input_tokens: 1,
                }),
                Ok(GenerationEvent::BlockStart {
                    index: 0,
                    block: Content::Text("opaque synthetic review result".into()),
                }),
                Ok(GenerationEvent::BlockEnd { index: 0 }),
                Ok(GenerationEvent::Finish {
                    usage: Usage::default(),
                    reason: StopReason::EndTurn,
                }),
            ])
            .boxed())
        })
    }
}
fn fixture(config: Config) -> (tempfile::TempDir, AppState, Arc<Mutex<Vec<Seen>>>, Store) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let seen = Arc::new(Mutex::new(vec![]));
    let mut providers = ProviderRegistry::default();
    for provider in ["codex", "review-test"] {
        store
            .login_for(
                provider,
                provider,
                Credential {
                    access_token: "synthetic-access".into(),
                    refresh_token: "synthetic-refresh".into(),
                    id_token: None,
                    expires_at: u64::MAX,
                    subject: provider.into(),
                    account_id: "synthetic-workspace".into(),
                    generation: String::new(),
                },
            )
            .unwrap();
        providers.register(Arc::new(RecordingProvider {
            name: provider,
            seen: seen.clone(),
        }));
    }
    (
        directory,
        llm_proxy::bootstrap::http_state(store.clone(), config, providers),
        seen,
        store,
    )
}
fn config() -> Config {
    Config {
        providers: support::mapped("codex", &[("sonnet", "gpt-6.1-sol")]),
        auto_review: AutoReviewConfig {
            provider: Some("review-test".into()),
            model: Some("gpt-5.5-fast".into()),
        },
        ..Default::default()
    }
}
fn payload(review: bool) -> Value {
    json!({"model":"sonnet", "system": if review { PREFIX } else { "ordinary instructions" },
        "stream":false, "output_config":{"effort":"high"},
        "messages":[{"role":"user", "content":"synthetic request"}]})
}
fn request(route: &str, value: Value) -> Request<Body> {
    Request::post(route)
        .header("content-type", "application/json")
        .header("x-claude-code-session-id", "synthetic-session")
        .body(Body::from(value.to_string()))
        .unwrap()
}
async fn body(response: axum::response::Response) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}
#[tokio::test]
async fn review_route_is_isolated_from_conversation_and_preserves_response_model() {
    let (_directory, state, seen, _store) = fixture(config());
    let app = router(state);
    for review in [false, true, false, true] {
        let response = app
            .clone()
            .oneshot(request("/v1/messages", payload(review)))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let output = body(response).await;
        assert_eq!(output["model"], "sonnet");
        assert_eq!(
            output["content"][0]["text"],
            "opaque synthetic review result"
        );
    }
    let seen = seen.lock().unwrap();
    for (index, item) in seen.iter().enumerate() {
        if index % 2 == 0 {
            assert_eq!(item.provider, "codex");
            assert_eq!(item.model, "gpt-6.1-sol");
            assert_eq!(item.purpose, RequestPurpose::Conversation);
            assert_eq!(item.session.as_deref(), Some("synthetic-session"));
        } else {
            assert_eq!(item.provider, "review-test");
            assert_eq!(item.model, "gpt-5.5-fast");
            assert_eq!(item.purpose, RequestPurpose::ActionReview);
            assert!(item.session.is_none());
        }
    }
}
#[tokio::test]
async fn unknown_review_provider_does_not_fall_back_to_conversation() {
    let mut config = config();
    config.auto_review.provider = Some("not-registered".into());
    let (_directory, state, seen, _store) = fixture(config);
    let app = router(state);
    let response = app
        .clone()
        .oneshot(request("/v1/messages", payload(true)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(seen.lock().unwrap().is_empty());
    let response = app
        .oneshot(request("/v1/messages", payload(false)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}
#[test]
fn omitted_review_model_defaults_to_luna_without_changing_conversation() {
    for input in [
        "providers.codex.models.sonnet = 'gpt-6.1-sol'",
        "providers.codex.models.sonnet = 'gpt-6.1-sol'\n[auto_review]",
        "providers.codex.models.sonnet = 'gpt-6.1-sol'\n[auto_review]\nprovider = 'codex'",
    ] {
        let config: Config = toml::from_str(input).unwrap();
        config.validate().unwrap();
        assert!(config.auto_review.model.is_none());
        let policy = config.routing();
        let mut request = Messages.decode(payload(false)).unwrap();
        assert_eq!(policy.route(&request).unwrap().model, "gpt-6.1-sol");
        request.purpose = RequestPurpose::ActionReview;
        assert_eq!(policy.route(&request).unwrap().model, "gpt-6-luna");
    }
}

#[test]
fn configured_policy_inherits_each_override_independently_and_keeps_model_tiers() {
    for provider in [None, Some("review-test")] {
        for model in [None, Some("gpt-5.5-ultrafast")] {
            let config = Config {
                providers: llm_proxy::config::Providers {
                    codex: support::mapped("codex", &[("sonnet", "gpt-6.1-sol")]).codex,
                    ..support::mapped("review-test", &[("classifier", "test-classifier")])
                },
                auto_review: AutoReviewConfig {
                    provider: provider.map(str::to_owned),
                    model: model.map(str::to_owned),
                },
                ..Default::default()
            };
            config.validate().unwrap();
            let policy = config.routing();
            let mut request = Messages.decode(payload(false)).unwrap();
            let conversation = policy.route(&request).unwrap();
            assert_eq!(conversation.provider, "codex");
            assert_eq!(conversation.model, "gpt-6.1-sol");
            request.purpose = RequestPurpose::ActionReview;
            let review = policy.route(&request).unwrap();
            assert_eq!(review.provider, provider.unwrap_or("codex"));
            assert_eq!(
                review.model,
                if provider.is_some() {
                    model.unwrap_or("test-classifier")
                } else {
                    model.map(|_| "gpt-5.5").unwrap_or("gpt-6-luna")
                }
            );
        }
    }
}
#[test]
fn review_config_rejects_blank_unknown_and_unregistered_models() {
    for snippet in [
        "[auto_review]\nmodel = ''",
        "[auto_review]\nprovider = ' '",
        "[auto_review]\nmodel = 'not-registered'",
        "[auto_review]\nmodel_typo = 'gpt-5.5'",
    ] {
        let invalid = match toml::from_str::<Config>(snippet) {
            Ok(config) => config.validate().is_err(),
            Err(_) => true,
        };
        assert!(invalid, "accepted {snippet}");
    }
    let config: Config =
        toml::from_str("[auto_review]\nmodel = 'custom-review'\n[providers.codex.models]\ncustom-review='custom-review'\n").unwrap();
    config.validate().unwrap();
}
struct InjectedPolicy(std::sync::atomic::AtomicUsize);
impl RequestRoutingPolicy for InjectedPolicy {
    fn route(&self, _: &GenerationRequest) -> Result<RequestRoute, ProxyError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(RequestRoute {
            provider: "review-test".into(),
            model: "gpt-5.5".into(),
            options: RouteOptions::Standard,
        })
    }
}
#[tokio::test]
async fn injected_policy_is_replaceable_and_token_count_does_not_call_it() {
    let (_directory, mut state, seen, _store) = fixture(config());
    let policy = Arc::new(InjectedPolicy(std::sync::atomic::AtomicUsize::new(0)));
    state.application.request_policy = policy.clone();
    let app = router(state);
    let response = app
        .clone()
        .oneshot(request("/v1/messages/count_tokens", payload(true)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body(response).await["input_tokens"].as_u64().unwrap() > 0);
    assert_eq!(policy.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(seen.lock().unwrap().is_empty());
    let response = app
        .oneshot(request("/v1/messages", payload(false)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["model"], "sonnet");
    assert_eq!(policy.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(seen.lock().unwrap()[0].provider, "review-test");
}
struct QuotaThenReview {
    inner: RecordingProvider,
    calls: std::sync::atomic::AtomicUsize,
}
impl Provider for QuotaThenReview {
    fn name(&self) -> &'static str {
        self.inner.name
    }
    fn generate(
        &self,
        request: Arc<GenerationRequest>,
        route: Arc<llm_proxy::ports::request_routing::RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        let events = self.inner.generate(request, route, account, context);
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            Box::pin(async {
                Err(ProxyError::new(
                    429,
                    llm_proxy::domain::error::FailureKind::Quota {
                        reset_at: llm_proxy::domain::time::now() + 60,
                    },
                    "synthetic quota",
                ))
            })
        } else {
            events
        }
    }
}
#[tokio::test]
async fn quota_retry_stays_with_review_provider_and_preserves_conversation_active_account() {
    let (_directory, mut state, seen, _store) = fixture(config());
    _store
        .login_for(
            "review-test",
            "second-review",
            Credential {
                access_token: "synthetic-second-access".into(),
                refresh_token: "synthetic-second-refresh".into(),
                id_token: None,
                expires_at: u64::MAX,
                subject: "second-review-user".into(),
                account_id: "synthetic-workspace".into(),
                generation: String::new(),
            },
        )
        .unwrap();
    state
        .application
        .providers
        .register(Arc::new(QuotaThenReview {
            inner: RecordingProvider {
                name: "review-test",
                seen: seen.clone(),
            },
            calls: std::sync::atomic::AtomicUsize::new(0),
        }));
    let store = _store.clone();
    let before = store.list().unwrap().active.get("codex").cloned();
    let response = router(state)
        .oneshot(request("/v1/messages", payload(true)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body(response).await["content"][0]["text"],
        "opaque synthetic review result"
    );
    let records = seen.lock().unwrap();
    assert_eq!(records.len(), 2);
    assert!(Arc::ptr_eq(&records[0].route, &records[1].route));
    assert!(records.iter().all(|record| record.client_model == "sonnet"));
    assert!(
        records
            .iter()
            .all(|record| record.provider == "review-test" && record.model == "gpt-5.5-fast")
    );
    assert_eq!(store.list().unwrap().active.get("codex").cloned(), before);
}

#[tokio::test]
async fn original_unknown_model_is_rejected_even_with_review_override() {
    let (_directory, state, seen, _store) = fixture(config());
    let mut value = payload(true);
    value["model"] = json!("not-registered");
    let response = router(state)
        .oneshot(request("/v1/messages", value))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn native_default_classifier_codex_fast_route_is_frozen_across_account_failover() {
    use llm_proxy::ports::request_routing::ServiceTier;
    let config = Config {
        default_provider: "test-provider".into(),
        providers: support::mapped("test-provider", &[("sonnet", "claude-sonnet-4-6")]),
        auto_review: AutoReviewConfig {
            provider: Some("codex".into()),
            model: Some("gpt-5.5-fast".into()),
        },
        ..Default::default()
    };
    let (_directory, mut state, seen, store) = fixture(config);
    store
        .login(
            "second-codex",
            Credential {
                access_token: "synthetic-access".into(),
                refresh_token: "synthetic-refresh".into(),
                id_token: None,
                expires_at: u64::MAX,
                subject: "second-codex-user".into(),
                account_id: "synthetic-workspace".into(),
                generation: String::new(),
            },
        )
        .unwrap();
    state
        .application
        .providers
        .register(Arc::new(QuotaThenReview {
            inner: RecordingProvider {
                name: "codex",
                seen: seen.clone(),
            },
            calls: std::sync::atomic::AtomicUsize::new(0),
        }));
    let response = router(state)
        .oneshot(request("/v1/messages", payload(true)))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["model"], "sonnet");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(Arc::ptr_eq(&seen[0].route, &seen[1].route));
    for record in seen.iter() {
        assert_eq!(record.client_model, "sonnet");
        assert_eq!(record.route.provider, "codex");
        assert_eq!(record.route.model, "gpt-5.5");
        assert!(
            matches!(&record.route.options, RouteOptions::Codex(options) if options.service_tier == Some(ServiceTier::Priority))
        );
    }
}
