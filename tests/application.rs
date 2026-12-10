//! Exercise application use cases without any transport or concrete LLM adapter.
use futures_util::{StreamExt, future::BoxFuture};
use llm_proxy::{
    accounts::Store,
    application::Application,
    config::{AutoReviewConfig, Config, ModelPolicy},
    domain::{
        account::{
            AccountCatalog, AccountIdentity, AccountSnapshot, AccountStatus, SelectionError,
        },
        error::{FailureKind, ProxyError},
        *,
    },
    ports::{
        account_repository::InferenceAccountRepository,
        llm_provider::{Provider, ProviderRegistry},
        request_routing::RequestRoute,
        token_estimator::TokenEstimator,
    },
};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Semaphore;

struct SelectionGate {
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

struct MemoryAccounts {
    account: AccountSnapshot,
    gate: Option<Arc<SelectionGate>>,
}
impl MemoryAccounts {
    fn new(gate: Option<Arc<SelectionGate>>) -> Self {
        Self {
            account: AccountSnapshot {
                provider: "fake".into(),
                id: "synthetic-id".into(),
                name: "synthetic".into(),
                subject: "synthetic-user".into(),
                workspace: "synthetic-workspace".into(),
                generation: "synthetic-generation".into(),
                status: AccountStatus::Available,
                usage: None,
                usage_observation: None,
                status_revision: 0,
            },
            gate,
        }
    }
}
impl InferenceAccountRepository for MemoryAccounts {
    fn list(&self) -> anyhow::Result<AccountCatalog> {
        Ok(AccountCatalog {
            accounts: vec![self.account.clone()],
            active: BTreeMap::from([("fake".into(), self.account.id.clone())]),
        })
    }
    fn select_for_provider_at(
        &self,
        provider: &str,
        excluded: &HashSet<String>,
        _time: u64,
    ) -> Result<AccountSnapshot, SelectionError> {
        if let Some(gate) = &self.gate {
            if let Some(sender) = gate.entered.lock().unwrap().take() {
                sender.send(()).unwrap();
            }
            gate.release.lock().unwrap().recv().unwrap();
        }
        if provider != self.account.provider || excluded.contains(&self.account.id) {
            return Err(SelectionError::NoAccounts);
        }
        Ok(self.account.clone())
    }
    fn record_usage(
        &self,
        _id: &str,
        _generation: &str,
        _usage: serde_json::Value,
    ) -> anyhow::Result<()> {
        anyhow::bail!("Unexpected usage mutation in repository probe")
    }
    fn mark_quota_at(
        &self,
        _id: &str,
        _generation: &str,
        _reset: u64,
        _time: u64,
    ) -> anyhow::Result<()> {
        anyhow::bail!("Unexpected quota mutation in repository probe")
    }
    fn mark_needs_login(&self, _id: &str, _generation: &str) -> anyhow::Result<()> {
        anyhow::bail!("Unexpected login mutation in repository probe")
    }
}

struct FixedEstimator(Arc<AtomicUsize>);
impl TokenEstimator for FixedEstimator {
    fn estimate(&self, _request: &GenerationRequest) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst);
        42
    }
}
#[derive(Clone)]
struct Seen {
    model: String,
    session: Option<String>,
    purpose: RequestPurpose,
    tool_result: Option<String>,
}
struct FakeProvider(Arc<Mutex<Vec<Seen>>>, &'static str);
impl Provider for FakeProvider {
    fn name(&self) -> &'static str {
        self.1
    }
    fn generate(
        &self,
        request: Arc<GenerationRequest>,
        route: Arc<RequestRoute>,
        account: AccountIdentity,
        context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        assert_eq!(account.provider, self.1);
        assert_eq!(route.provider, self.1);
        self.0.lock().unwrap().push(Seen {
            model: route.model.clone(),
            session: context.session_id,
            purpose: request.purpose,
            tool_result: latest_result(&request).map(str::to_owned),
        });
        Box::pin(async move {
            Ok(futures_util::stream::iter([
                Ok(GenerationEvent::Start {
                    id: "synthetic".into(),
                    model: request.model.clone(),
                    input_tokens: 1,
                }),
                Ok(GenerationEvent::Finish {
                    usage: Usage::default(),
                    reason: StopReason::EndTurn,
                }),
            ])
            .boxed())
        })
    }
}
fn request(purpose: RequestPurpose) -> GenerationRequest {
    GenerationRequest {
        transcript: None,
        purpose,
        model: "sonnet".into(),
        system: "synthetic".into(),
        messages: vec![],
        tools: vec![],
        tool_choice: ToolChoice::None,
        parallel_tools: false,
        effort: Some(ReasoningEffort::High),
        thinking: false,
        max_output_tokens: None,
        output_format: None,
        stream: true,
        compact: false,
    }
}
fn latest_result(request: &GenerationRequest) -> Option<&str> {
    let block = request.messages.last()?.content.last()?;
    if let Content::ToolResult { content, .. } = block
        && let [Content::Text(text)] = content.as_slice()
    {
        return Some(text);
    }
    None
}

struct ResultLengthEstimator;
impl TokenEstimator for ResultLengthEstimator {
    fn estimate(&self, request: &GenerationRequest) -> u64 {
        latest_result(request).map_or(0, |text| text.len() as u64)
    }
}

#[tokio::test]
async fn compaction_shares_prepared_tool_result_between_inference_and_counting() {
    let raw = format!(
        "running 16 tests\n{}\ntest result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n",
        (0..16)
            .map(|i| format!("test suite::check_{i} ... ok\n"))
            .collect::<String>(),
    );
    for (enabled, purpose) in [
        (true, RequestPurpose::Conversation),
        (false, RequestPurpose::Conversation),
        (true, RequestPurpose::ActionReview),
    ] {
        let seen = Arc::new(Mutex::new(vec![]));
        let mut providers = ProviderRegistry::default();
        providers.register(Arc::new(FakeProvider(seen.clone(), "fake")));
        let config = Config {
            default_provider: "fake".into(),
            default_model: Some("main-model".into()),
            tool_result_compaction: llm_proxy::config::ToolResultCompactionConfig {
                enabled,
                previews: false,
            },
            ..Default::default()
        };
        let app = Application::new(
            MemoryAccounts::new(None),
            config,
            providers,
            Arc::new(ResultLengthEstimator),
        );
        let mut request = request(purpose);
        request.messages = vec![
            Message {
                role: Role::Assistant,
                content: vec![Content::ToolCall {
                    id: "synthetic-tool".into(),
                    name: "Bash".into(),
                    arguments: serde_json::json!({"command": "cargo test"}),
                }],
            },
            Message {
                role: Role::User,
                content: vec![Content::ToolResult {
                    id: "synthetic-tool".into(),
                    content: vec![Content::Text(raw.clone())],
                    is_error: false,
                }],
            },
        ];
        let unprepared = request.clone();
        let permits = Arc::new(Semaphore::new(1));
        let permit = Arc::new(permits.clone().acquire_owned().await.unwrap());
        let count = app.count_tokens(request.clone(), permit).await.unwrap();
        let permit = Arc::new(permits.acquire_owned().await.unwrap());
        let context = RequestContext {
            request_id: "synthetic".into(),
            session_id: None,
        };
        let mut response = app.generate(request, context, permit).await.unwrap();
        assert!(response.next().await.unwrap().is_ok());
        let records = seen.lock().unwrap();
        let effective = records[0].tool_result.as_deref().unwrap();
        assert_eq!(count, effective.len() as u64);
        if enabled && purpose == RequestPurpose::Conversation {
            assert!(effective.len() < raw.len());
            assert!(effective.contains("16 passed"));
            let mut prepared = unprepared.clone();
            let Content::ToolResult { content, .. } = &mut prepared.messages[1].content[0] else {
                panic!("missing fixture tool result");
            };
            content[0] = Content::Text(effective.into());
            let estimator = llm_proxy::adapters::outbound::codex::CodexTokenEstimator;
            let before = estimator.estimate(&unprepared);
            let after = estimator.estimate(&prepared);
            assert!(after < before);
            eprintln!("synthetic Cargo fixture: {before} -> {after} estimated input tokens");
        } else {
            assert_eq!(effective, raw);
        }
    }
}

#[tokio::test]
async fn count_endpoint_keeps_review_history_even_without_current_tool_declarations() {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use llm_proxy::adapters::inbound::http::{AppState, anthropic::Anthropic, router};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let config = Config {
        default_model: Some("main-model".into()),
        tool_result_compaction: llm_proxy::config::ToolResultCompactionConfig {
            enabled: true,
            previews: false,
        },
        ..Default::default()
    };
    let app = Application::new(
        MemoryAccounts::new(None),
        config,
        ProviderRegistry::default(),
        Arc::new(ResultLengthEstimator),
    );
    let api = router(AppState::new(app, Arc::new(Anthropic)));
    let raw = format!(
        "running 20 tests\n{}\ntest result: ok. 20 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n",
        (0..20)
            .map(|i| format!("test item_{i} ... ok\n"))
            .collect::<String>(),
    );
    for (system, review) in [
        ("Ordinary conversation", false),
        (
            "You are a security monitor for autonomous AI coding agents.",
            true,
        ),
    ] {
        let payload = json!({
            "model": "sonnet",
            "system": system,
            "messages": [
                {"role": "assistant", "content": [{"type": "tool_use", "id": "call-1", "name": "Bash", "input": {"command":"cargo test"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call-1", "content": raw}]}
            ]
        });
        let request = Request::post("/v1/messages/count_tokens")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();
        let response = api.clone().oneshot(request).await.unwrap();
        assert!(response.status().is_success());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let decoded: Value = serde_json::from_slice(&bytes).unwrap();
        let input = decoded["input_tokens"].as_u64().unwrap();
        if review {
            assert_eq!(input, raw.len() as u64);
        } else {
            assert!(input < raw.len() as u64);
        }
    }
}

#[tokio::test]
async fn application_routes_reviews_and_counts_through_injected_ports_without_http() {
    let store = MemoryAccounts::new(None);
    let seen = Arc::new(Mutex::new(vec![]));
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(FakeProvider(seen.clone(), "fake")));
    let config = Config {
        default_provider: "fake".into(),
        default_model: Some("main-model".into()),
        auto_review: AutoReviewConfig {
            provider: None,
            model: Some("review-model".into()),
        },
        models: BTreeMap::from([("review-model".into(), ModelPolicy::default())]),
        ..Default::default()
    };
    let estimates = Arc::new(AtomicUsize::new(0));
    let app = Application::new(
        store,
        config,
        providers,
        Arc::new(FixedEstimator(estimates.clone())),
    );
    let permits = Arc::new(Semaphore::new(1));
    for purpose in [RequestPurpose::Conversation, RequestPurpose::ActionReview] {
        let permit = Arc::new(permits.clone().acquire_owned().await.unwrap());
        let context = RequestContext {
            request_id: "synthetic".into(),
            session_id: Some("session".into()),
        };
        let mut events = app
            .generate(request(purpose), context, permit)
            .await
            .unwrap();
        assert!(
            matches!(events.next().await, Some(Ok(GenerationEvent::Start { model, .. })) if model == "sonnet")
        );
        assert!(matches!(
            events.next().await,
            Some(Ok(GenerationEvent::Finish { .. }))
        ));
        assert!(events.next().await.is_none());
        drop(events);
        assert_eq!(permits.available_permits(), 1);
    }
    let permit = Arc::new(permits.clone().acquire_owned().await.unwrap());
    assert_eq!(
        app.count_tokens(request(RequestPurpose::ActionReview), permit)
            .await
            .unwrap(),
        42
    );
    assert_eq!(estimates.load(Ordering::SeqCst), 1);
    {
        let records = seen.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].model, "main-model");
        assert_eq!(records[0].session.as_deref(), Some("session"));
        assert_eq!(records[1].model, "review-model");
        assert_eq!(records[1].purpose, RequestPurpose::ActionReview);
        assert!(records[1].session.is_none());
    }
    let health = app.health().await.unwrap();
    assert!(health.ready);
    assert_eq!(health.provider, "fake");
    app.shutdown();
    let permit = Arc::new(permits.clone().acquire_owned().await.unwrap());
    let mut events = app
        .generate(
            request(RequestPurpose::Conversation),
            RequestContext {
                request_id: "shutdown".into(),
                session_id: None,
            },
            permit,
        )
        .await
        .unwrap();
    assert!(matches!(events.next().await, Some(Err(error)) if error.kind == FailureKind::Upstream));
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cancelled_selection_retains_admission_until_repository_work_finishes() {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let gate = Arc::new(SelectionGate {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
    });
    let seen = Arc::new(Mutex::new(vec![]));
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(FakeProvider(seen.clone(), "fake")));
    let app = Application::new(
        MemoryAccounts::new(Some(gate)),
        Config {
            default_provider: "fake".into(),
            default_model: Some("main-model".into()),
            ..Config::default()
        },
        providers,
        Arc::new(FixedEstimator(Arc::new(AtomicUsize::new(0)))),
    );
    let permits = Arc::new(Semaphore::new(1));
    let permit = Arc::new(permits.clone().acquire_owned().await.unwrap());
    let task = tokio::spawn(async move {
        app.generate(
            request(RequestPurpose::Conversation),
            RequestContext {
                request_id: "cancelled-selection".into(),
                session_id: None,
            },
            permit,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    let aborted = task.await;
    let retained = permits.available_permits();
    release_tx.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while permits.available_permits() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(aborted, Err(error) if error.is_cancelled()));
    assert_eq!(retained, 0);
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn live_switch_keeps_a_resolved_route_and_scopes_new_account_selection() {
    let seen = Arc::new(Mutex::new(vec![]));
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(FakeProvider(seen.clone(), "fake")));
    providers.register(Arc::new(FakeProvider(seen.clone(), "agy")));
    let config = Config {
        default_provider: "fake".into(),
        default_model: Some("initial-model".into()),
        model_mappings: BTreeMap::from([(
            "claude_code".into(),
            BTreeMap::from([(
                "sonnet".into(),
                BTreeMap::from([("agy".into(), "claude-sonnet-5-5".into())]),
            )]),
        )]),
        ..Config::default()
    };
    let app = Application::new(
        MemoryAccounts::new(None),
        config,
        providers,
        Arc::new(FixedEstimator(Arc::new(AtomicUsize::new(0)))),
    );
    let permits = Arc::new(Semaphore::new(2));
    let context = RequestContext {
        request_id: "synthetic".into(),
        session_id: None,
    };
    let mut original = app
        .generate(
            request(RequestPurpose::Conversation),
            context.clone(),
            Arc::new(permits.clone().acquire_owned().await.unwrap()),
        )
        .await
        .unwrap();
    app.select_provider("agy").unwrap();
    let new = app
        .generate(
            request(RequestPurpose::Conversation),
            context,
            Arc::new(permits.acquire_owned().await.unwrap()),
        )
        .await;
    assert!(matches!(new, Err(error) if error.kind == FailureKind::NoAccounts));
    assert!(matches!(
        original.next().await,
        Some(Ok(GenerationEvent::Start { .. }))
    ));
    assert!(matches!(
        original.next().await,
        Some(Ok(GenerationEvent::Finish { .. }))
    ));
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .map(|record| record.model.as_str())
            .collect::<Vec<_>>(),
        ["initial-model"]
    );
}

#[tokio::test]
async fn account_login_does_not_poll_authentication_before_name_validation_or_ticket() {
    use llm_proxy::application::account_commands;
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let polled = Arc::new(AtomicUsize::new(0));
    let probe = polled.clone();
    let authentication = async move {
        probe.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("synthetic authentication failure")
    };
    assert!(
        account_commands::login(store.clone(), " ".into(), authentication)
            .await
            .is_err()
    );
    assert_eq!(polled.load(Ordering::SeqCst), 0);
    let before = store.list().unwrap().operation_sequence;
    let copy = store.clone();
    let authentication = async move {
        assert!(copy.list().unwrap().operation_sequence > before);
        anyhow::bail!("synthetic authentication failure")
    };
    assert!(
        account_commands::login(store.clone(), "synthetic".into(), authentication)
            .await
            .is_err()
    );
    assert!(store.list().unwrap().accounts.is_empty());
}

#[derive(Clone, Copy)]
enum RecoveryBehavior {
    AccountChanged,
    PingAndStall,
    CommitAndFinishLate,
}

struct RecoveryProbe {
    behavior: RecoveryBehavior,
    calls: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

struct StreamDrop(Arc<AtomicUsize>);

impl Drop for StreamDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl Provider for RecoveryProbe {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn generate(
        &self,
        _request: Arc<GenerationRequest>,
        _route: Arc<RequestRoute>,
        _account: AccountIdentity,
        _context: RequestContext,
    ) -> BoxFuture<'static, Result<EventStream, ProxyError>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let behavior = self.behavior;
        let dropped = self.dropped.clone();
        Box::pin(async move {
            if matches!(behavior, RecoveryBehavior::AccountChanged) {
                return Err(ProxyError::new(
                    409,
                    FailureKind::AccountChanged,
                    "synthetic",
                ));
            }
            Ok(async_stream::stream! {
                let _dropped = StreamDrop(dropped);
                if matches!(behavior, RecoveryBehavior::PingAndStall) {
                    yield Ok(GenerationEvent::Ping);
                    std::future::pending::<()>().await;
                } else {
                    yield Ok(GenerationEvent::Start {
                        id: "synthetic".into(), model: "main-model".into(), input_tokens: 1,
                    });
                    yield Ok(GenerationEvent::TextDelta { index: 0, text: "synthetic".into() });
                    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
                    yield Ok(GenerationEvent::Finish {
                        usage: Usage::default(), reason: StopReason::EndTurn,
                    });
                }
            }
            .boxed())
        })
    }
}

async fn recovery_test_stream(
    behavior: RecoveryBehavior,
    recovery: llm_proxy::config::RecoveryConfig,
) -> (EventStream, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut providers = ProviderRegistry::default();
    providers.register(Arc::new(RecoveryProbe {
        behavior,
        calls: calls.clone(),
        dropped: dropped.clone(),
    }));
    let app = Application::new(
        MemoryAccounts::new(None),
        Config {
            default_provider: "fake".into(),
            default_model: Some("main-model".into()),
            recovery,
            ..Default::default()
        },
        providers,
        Arc::new(FixedEstimator(Arc::new(AtomicUsize::new(0)))),
    );
    let permits = Arc::new(Semaphore::new(1));
    let stream = app
        .generate(
            request(RequestPurpose::Conversation),
            RequestContext {
                request_id: "recovery-probe".into(),
                session_id: None,
            },
            Arc::new(permits.acquire_owned().await.unwrap()),
        )
        .await
        .unwrap();
    (stream, calls, dropped)
}

#[tokio::test]
async fn recovery_limits_account_changes_even_when_the_same_account_is_reselected() {
    let (mut stream, calls, _) = recovery_test_stream(
        RecoveryBehavior::AccountChanged,
        llm_proxy::config::RecoveryConfig::default(),
    )
    .await;
    assert_eq!(
        stream.next().await.unwrap().unwrap_err().code,
        "account_selection_limit"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 64);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn recovery_limits_dispatches_across_selections_with_legacy_provider_interface() {
    let (mut stream, calls, _) = recovery_test_stream(
        RecoveryBehavior::AccountChanged,
        llm_proxy::config::RecoveryConfig {
            max_inference_dispatches: 2,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        stream.next().await.unwrap().unwrap_err().code,
        "inference_dispatch_limit"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn recovery_deadline_ignores_ping_and_drops_the_provider_stream() {
    let (mut stream, calls, dropped) = recovery_test_stream(
        RecoveryBehavior::PingAndStall,
        llm_proxy::config::RecoveryConfig {
            pre_output_timeout_seconds: 1,
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(
        stream.next().await,
        Some(Ok(GenerationEvent::Ping))
    ));
    let error = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        (error.status, error.code),
        (504, "recovery_deadline_exceeded")
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn committed_stream_can_finish_after_the_recovery_deadline() {
    let (mut stream, calls, _) = recovery_test_stream(
        RecoveryBehavior::CommitAndFinishLate,
        llm_proxy::config::RecoveryConfig {
            pre_output_timeout_seconds: 1,
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(
        stream.next().await,
        Some(Ok(GenerationEvent::Start { .. }))
    ));
    assert!(matches!(
        stream.next().await,
        Some(Ok(GenerationEvent::TextDelta { .. }))
    ));
    assert!(matches!(
        stream.next().await,
        Some(Ok(GenerationEvent::Finish { .. }))
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}
